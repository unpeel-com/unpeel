//! Browser Live: watch and steer a Session's agent browser from a Controller.
//!
//! The pinned `agent-browser` native daemon streams its pinned tab over a
//! loopback WebSocket (`<socket-dir>/unpeel-<session>.stream` holds the port)
//! and accepts pointer/keyboard input on the same socket. This module bridges
//! that socket into request/response `/mobile/browser-live/*` routes so the
//! one shipped Host contract carries it over every transport (Direct, SSH
//! stdio, Link) without a push channel:
//!
//! - `GET  /mobile/browser-live/frame` long-polls for the newest frame after
//!   `after_seq`. Latest-frame semantics are the backpressure: a slow
//!   Controller simply skips intermediate frames, never input.
//! - `POST /mobile/browser-takeover` / `-end` take and return the Session's
//!   single control lease. While a lease is live, every Browser MCP page tool
//!   (reads included) refuses with `blocked: human_takeover` (see
//!   `takeover_blocks_agent`).
//! - Both the frame and state replies carry `url`: the active tab's
//!   top-level URL from the engine's own navigation messages (never page
//!   content), userinfo stripped, so a person sees which site they type into.
//! - `POST /mobile/browser-live/input` forwards a bounded, typed event list,
//!   only for the lease holder.
//!
//! Frames are credential-bearing ephemera: they live only in this process's
//! memory and the response body, never on disk, in logs, or on the state bus.
//! Controllers never see the engine port, its message names, or CDP.
//!
//! The engine socket has no authentication of its own; same-user code can
//! already reach it. The lease is a product-level single-driver rule, not a
//! security boundary (same caveat as Browser MCP).

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::controller_api::{ControllerPrincipal, ControllerRequest, ControllerResponse};

/// Longest a frame long-poll may wait.
pub const MAX_FRAME_WAIT_MS: u64 = 25_000;
/// Viewers that stop polling for this long release the engine connection
/// (unless a lease is live).
const VIEWER_IDLE: Duration = Duration::from_secs(30);
/// Default and maximum control lease lifetimes.
pub const DEFAULT_LEASE_SECS: u64 = 600;
pub const MAX_LEASE_SECS: u64 = 1_800;
/// Bounds on one input request.
pub const MAX_INPUT_EVENTS: usize = 64;
const MAX_TEXT_CHARS: usize = 2_048;
/// Bound on engine messages one input request may translate into.
pub const MAX_INPUT_MESSAGES: usize = 4_096;
/// Longest a write to the engine socket may block (a hung renderer must not
/// wedge the Host's Browser Live routes).
const ENGINE_WRITE_TIMEOUT: Duration = Duration::from_secs(2);

/// Largest engine frame the Host keeps (base64). Direct viewers receive it
/// as is; relay viewers get a compact copy that fits the Relay's cap.
const MAX_FRAME_JPEG_BASE64: usize = 3 * 1024 * 1024;
/// Largest engine WebSocket message accepted.
const MAX_ENGINE_MESSAGE: usize = 4 * 1024 * 1024;
const LEASE_FILE: &str = "browser-takeover.json";
/// An agent's open request for a person to take over (written by Browser
/// MCP's `browser_request_takeover`, removed when that call returns).
const REQUEST_FILE: &str = "browser-takeover-request.json";
const REQUEST_MAX_AGE_MS: u64 = 31 * 60 * 1000;

mod input;
pub use input::{
    clear_input_request, input_request_pending_in, input_request_still_open, input_request_summary,
    open_input_request, take_input_answer, write_input_request, InputKind, InputRequest,
    DEFAULT_INPUT_REASON,
};

// ---------------------------------------------------------------------------
// Routing
// ---------------------------------------------------------------------------

/// The shared router hook (called from `controller_api::route_uncached`).
pub fn route(request: &ControllerRequest) -> Option<ControllerResponse> {
    route_in(&Env::host(), request)
}

/// Filesystem locations, injectable for tests.
#[derive(Clone)]
pub(crate) struct Env {
    socket_dir: PathBuf,
    sessions_dir: PathBuf,
    /// Unpeel home whose engine may switch a running daemon's stream on and
    /// off. `None` (tests) never runs the engine.
    engine_home: Option<PathBuf>,
}

impl Env {
    fn host() -> Self {
        let home = crate::app_paths::unpeel_home();
        Self {
            socket_dir: home.join("browser").join("sockets"),
            sessions_dir: crate::session_host::session_dir("x")
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| home.join("app-sessions")),
            engine_home: Some(home),
        }
    }

    fn session_dir(&self, session_id: &str) -> PathBuf {
        self.sessions_dir.join(session_id)
    }
}

pub(crate) fn route_in(env: &Env, request: &ControllerRequest) -> Option<ControllerResponse> {
    let result = match (request.method.as_str(), request.path.as_str()) {
        ("GET", "/mobile/browser-live/state") => query_session(request).and_then(|id| {
            note_holder_seen(env, &id, &request.principal);
            state(env, &id)
        }),
        ("GET", "/mobile/browser-live/frame") => query_session(request).and_then(|id| {
            let after = request
                .query
                .get("after_seq")
                .map(|raw| {
                    raw.parse::<u64>()
                        .map_err(|_| fail(400, "invalid after_seq"))
                })
                .transpose()?
                .unwrap_or(0);
            let wait_ms = request
                .query
                .get("wait_ms")
                .map(|raw| raw.parse::<u64>().map_err(|_| fail(400, "invalid wait_ms")))
                .transpose()?
                .unwrap_or(0)
                .min(MAX_FRAME_WAIT_MS);
            // Relay viewers get compact frames: the Relay carries one
            // request at a time with a 512 KiB cap, so smaller frames are
            // both faster and guaranteed to fit. `profile` overrides.
            let compact = match request.query.get("profile").map(String::as_str) {
                Some("compact") => true,
                Some("full") => false,
                Some(_) => return Err(fail(400, "profile must be compact or full")),
                None => request
                    .id
                    .as_deref()
                    .is_some_and(|id| id.starts_with("relay:")),
            };
            note_holder_seen(env, &id, &request.principal);
            let reply = frame(env, &id, after, Duration::from_millis(wait_ms), compact);
            note_holder_seen(env, &id, &request.principal);
            reply
        }),
        ("POST", "/mobile/browser-takeover") => body_session(request).and_then(|id| {
            let seconds = match request.body.get("leaseSeconds") {
                None | Some(Value::Null) => DEFAULT_LEASE_SECS,
                Some(value) => value
                    .as_u64()
                    .filter(|value| *value > 0)
                    .ok_or_else(|| fail(400, "leaseSeconds must be a positive integer"))?
                    .min(MAX_LEASE_SECS),
            };
            // `force`: take control from another of the owner's
            // Controllers (a phone that died holding it, or simply the
            // device the person is now using). Every paired Controller is
            // owner-equivalent today; the previous holder's next input is
            // refused with "control ended".
            let force = request.body.get("force").and_then(Value::as_bool) == Some(true);
            begin_takeover(env, &id, &request.principal, seconds, force)
        }),
        ("POST", "/mobile/browser-takeover-end") => body_session(request).and_then(|id| {
            let lease = request.body.get("leaseID").and_then(Value::as_str);
            end_takeover(env, &id, &request.principal, lease)
        }),
        ("POST", "/mobile/browser-live/input") => body_session(request).and_then(|id| {
            let lease = request
                .body
                .get("leaseID")
                .and_then(Value::as_str)
                .ok_or_else(|| fail(400, "leaseID required"))?;
            let events = request
                .body
                .get("events")
                .and_then(Value::as_array)
                .ok_or_else(|| fail(400, "events must be an array"))?;
            input(env, &id, &request.principal, lease, events)
        }),
        ("POST", "/mobile/browser-takeover-dismiss") => body_session(request).and_then(|id| {
            require_session(env, &id)?;
            let request_id = request.body.get("requestID").and_then(Value::as_str);
            let dismissed = dismiss_takeover_request_in(&env.session_dir(&id), request_id);
            Ok(json!({ "dismissed": dismissed }))
        }),
        ("POST", "/mobile/browser-input") => body_session(request).and_then(|id| {
            require_session(env, &id)?;
            let request_id = request
                .body
                .get("requestID")
                .and_then(Value::as_str)
                .ok_or_else(|| fail(400, "requestID required"))?;
            let value = request
                .body
                .get("value")
                .and_then(Value::as_str)
                .ok_or_else(|| fail(400, "value must be a string"))?;
            input::answer_in(&env.session_dir(&id), request_id, value)
        }),
        ("POST", "/mobile/browser-input-dismiss") => body_session(request).and_then(|id| {
            require_session(env, &id)?;
            let request_id = request.body.get("requestID").and_then(Value::as_str);
            let dismissed = input::dismiss_in(&env.session_dir(&id), request_id);
            Ok(json!({ "dismissed": dismissed }))
        }),
        ("POST", "/mobile/browser-live/copy") => body_session(request).and_then(|id| {
            let lease = request
                .body
                .get("leaseID")
                .and_then(Value::as_str)
                .ok_or_else(|| fail(400, "leaseID required"))?;
            copy_selection(env, &id, &request.principal, lease)
        }),
        _ => return None,
    };
    let (status, body) = match result {
        Ok(body) => (200, body),
        Err((status, body)) => (status, body),
    };
    Some(ControllerResponse {
        id: request.id.clone(),
        status,
        body,
    })
}

type Failure = (u16, Value);

fn fail(status: u16, message: impl Into<String>) -> Failure {
    (status, json!({ "error": message.into() }))
}

fn fail_code(status: u16, code: &str, message: impl Into<String>) -> Failure {
    (status, json!({ "error": message.into(), "code": code }))
}

fn valid_session_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
        && !id.contains("..")
}

fn query_session(request: &ControllerRequest) -> Result<String, Failure> {
    let raw = request
        .query
        .get("session_id")
        .or_else(|| request.query.get("sessionID"))
        .map(|value| value.trim())
        .unwrap_or_default();
    valid_session_id(raw)
        .then(|| raw.to_owned())
        .ok_or_else(|| fail(400, "invalid session id"))
}

fn body_session(request: &ControllerRequest) -> Result<String, Failure> {
    let raw = request
        .body
        .get("sessionID")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default();
    valid_session_id(raw)
        .then(|| raw.to_owned())
        .ok_or_else(|| fail(400, "invalid session id"))
}

fn require_session(env: &Env, session_id: &str) -> Result<(), Failure> {
    if env.session_dir(session_id).join("manifest.json").is_file() {
        Ok(())
    } else {
        Err(fail(404, "unknown session"))
    }
}

// ---------------------------------------------------------------------------
// Routes
// ---------------------------------------------------------------------------

fn state(env: &Env, session_id: &str) -> Result<Value, Failure> {
    require_session(env, session_id)?;
    let available = daemon_pid(env, session_id).is_some();
    let lease = live_lease(env, session_id);
    let viewer = hub_viewer(session_id);
    let viewport = viewer.as_ref().map(|viewer| viewer.viewport());
    let url = viewer.as_ref().and_then(|viewer| viewer.url());
    Ok(json!({
        "sessionID": session_id,
        "available": available,
        "takeover": lease.as_ref().map(Lease::public_json),
        "takeoverRequest": read_request(&env.session_dir(session_id)),
        "inputRequest": input::input_wire(&env.session_dir(session_id)),
        "viewport": viewport.map(|(w, h)| json!({ "width": w, "height": h })),
        // The active tab's top-level URL as the engine reports it (never
        // page content); null until the engine has said.
        "url": url,
    }))
}

fn frame(
    env: &Env,
    session_id: &str,
    after_seq: u64,
    wait: Duration,
    compact: bool,
) -> Result<Value, Failure> {
    require_session(env, session_id)?;
    mark_viewing(&env.session_dir(session_id));
    let deadline = Instant::now() + wait;
    let mut attempts = 0;
    let viewer = loop {
        attempts += 1;
        let viewer = ensure_viewer(env, session_id)?;
        viewer.touch();
        let remaining = deadline.saturating_duration_since(Instant::now());
        let retry = {
            let shared = viewer.shared.lock().unwrap_or_else(|p| p.into_inner());
            let (shared, _) = viewer
                .changed
                .wait_timeout_while(shared, remaining, |state| {
                    state.closed.is_none()
                        && state
                            .latest
                            .as_ref()
                            .is_none_or(|frame| frame.seq <= after_seq)
                        && Instant::now() < deadline
                })
                .unwrap_or_else(|p| p.into_inner());
            shared.restarting && shared.latest.is_none() && attempts < 3
        };
        // The Host restarted the stream for a first frame: wait on the new one.
        if retry {
            drop_viewer(session_id, &viewer);
            // Give the restarted stream a moment to publish its new port.
            thread::sleep(Duration::from_millis(200));
            continue;
        }
        break viewer;
    };
    let shared = viewer.shared.lock().unwrap_or_else(|p| p.into_inner());
    let lease = live_lease(env, session_id);
    let takeover = lease.as_ref().map(Lease::public_json);
    let request = read_request(&env.session_dir(session_id));
    let input_request = input::input_wire(&env.session_dir(session_id));
    if let Some(reason) = shared.closed.clone() {
        if shared.latest.is_none() {
            drop(shared);
            drop_viewer(session_id, &viewer);
            return Err(fail_code(410, "browser_closed", reason));
        }
    }
    let url = shared.url.clone();
    match shared.latest.as_ref() {
        Some(frame) if frame.seq > after_seq => {
            let (seq, width, height) = (frame.seq, frame.width, frame.height);
            // Every stored frame was validated on arrival (JPEG magic and
            // bounded header dimensions), so this is never raw engine bytes.
            let original = frame.jpeg_base64.clone();
            drop(shared);
            let (jpeg, compacted) = match compact.then(|| compact_for(&viewer, seq, &original)) {
                Some(Some(data)) => (data, true),
                _ => (original, false),
            };
            Ok(json!({
                "sessionID": session_id,
                "seq": seq,
                "jpegBase64": jpeg,
                // Always the page's size, so input maps in page space even
                // when the image itself is compact.
                "width": width,
                "height": height,
                "compact": compacted,
                "takeover": takeover,
                "takeoverRequest": request,
                "inputRequest": input_request,
                "url": url,
            }))
        }
        latest => Ok(json!({
            "sessionID": session_id,
            "seq": latest.map_or(after_seq, |frame| frame.seq),
            "unchanged": true,
            "takeover": takeover,
            "takeoverRequest": request,
            "inputRequest": input_request,
            "url": url,
        })),
    }
}

/// The compact copy of frame `seq`, computed once and shared by every
/// compact viewer: a second viewer arriving while it is being encoded waits
/// (bounded) for that result instead of decoding the same frame again.
fn compact_for(viewer: &Viewer, seq: u64, original: &str) -> Option<String> {
    let mut shared = viewer.shared.lock().unwrap_or_else(|p| p.into_inner());
    let wait_until = Instant::now() + Duration::from_secs(3);
    loop {
        if let Some((cached_seq, data)) = &shared.compact {
            if *cached_seq == seq {
                return Some(data.clone());
            }
        }
        if shared.compact_failed == Some(seq) {
            return None;
        }
        if shared.compacting != Some(seq) {
            break;
        }
        let now = Instant::now();
        if now >= wait_until {
            return None;
        }
        shared = viewer
            .changed
            .wait_timeout(shared, wait_until - now)
            .unwrap_or_else(|p| p.into_inner())
            .0;
    }
    shared.compacting = Some(seq);
    drop(shared);
    // Encode outside the lock so the pump keeps receiving.
    let data = compact::compact_base64(original);
    let mut shared = viewer.shared.lock().unwrap_or_else(|p| p.into_inner());
    if shared.compacting == Some(seq) {
        shared.compacting = None;
    }
    if shared.latest.as_ref().is_some_and(|f| f.seq == seq) {
        match &data {
            Some(data) => shared.compact = Some((seq, data.clone())),
            None => shared.compact_failed = Some(seq),
        }
    }
    drop(shared);
    viewer.changed.notify_all();
    data
}

fn begin_takeover(
    env: &Env,
    session_id: &str,
    principal: &ControllerPrincipal,
    seconds: u64,
    force: bool,
) -> Result<Value, Failure> {
    require_session(env, session_id)?;
    if engine_stream_port(env, session_id).is_none() {
        return Err(fail_code(
            409,
            "no_browser",
            "this Session has no live browser",
        ));
    }
    let holder = principal_key(principal);
    let _guard = lease_lock();
    let now = unix_ms();
    let lease = match live_lease(env, session_id) {
        Some(existing) if existing.holder != holder && force => Lease {
            lease_id: new_lease_id(),
            holder,
            started_at_ms: now,
            expires_at_ms: now + seconds * 1000,
            last_seen_ms: now,
        },
        Some(existing) if existing.holder != holder => {
            return Err(fail_code(
                409,
                "control_held",
                "another Controller has control of this browser",
            ));
        }
        Some(mut existing) => {
            existing.expires_at_ms = now + seconds * 1000;
            existing.last_seen_ms = now;
            existing
        }
        None => Lease {
            lease_id: new_lease_id(),
            holder,
            started_at_ms: now,
            expires_at_ms: now + seconds * 1000,
            last_seen_ms: now,
        },
    };
    write_lease(env, session_id, &lease).map_err(|_| fail(500, "could not record takeover"))?;
    // Connect now so the first input does not wait on the handshake.
    let _ = ensure_viewer(env, session_id).map(|viewer| viewer.touch());
    Ok(lease.public_json())
}

fn end_takeover(
    env: &Env,
    session_id: &str,
    principal: &ControllerPrincipal,
    lease_id: Option<&str>,
) -> Result<Value, Failure> {
    if !valid_session_id(session_id) {
        return Err(fail(400, "invalid session id"));
    }
    let holder = principal_key(principal);
    let _guard = lease_lock();
    if let Some(existing) = read_lease(env, session_id) {
        let matches = lease_id.map_or(existing.holder == holder, |id| id == existing.lease_id);
        if !matches {
            return Err(fail_code(
                409,
                "control_held",
                "another Controller has control of this browser",
            ));
        }
        let _ = std::fs::remove_file(env.session_dir(session_id).join(LEASE_FILE));
    }
    Ok(json!({ "ended": true }))
}

fn input(
    env: &Env,
    session_id: &str,
    principal: &ControllerPrincipal,
    lease_id: &str,
    events: &[Value],
) -> Result<Value, Failure> {
    require_session(env, session_id)?;
    let Some(lease) = live_lease(env, session_id) else {
        return Err(fail_code(409, "control_not_held", "take control first"));
    };
    if lease.lease_id != lease_id || lease.holder != principal_key(principal) {
        return Err(fail_code(409, "control_not_held", "take control first"));
    }
    note_holder_seen(env, session_id, principal);
    if events.len() > MAX_INPUT_EVENTS {
        return Err(fail(400, "too many events"));
    }
    let messages = translate_events(events).map_err(|message| fail(400, message))?;
    let viewer = ensure_viewer(env, session_id)?;
    viewer.touch();
    if viewer.send_all(&messages).is_err() {
        // A failed or timed-out write may have left a partial WebSocket
        // frame on the socket: retire this connection.
        viewer.close("the browser connection failed");
        drop_viewer(session_id, &viewer);
        return Err(fail_code(
            410,
            "browser_closed",
            "the browser connection closed",
        ));
    }
    // After a click, say what has focus so a phone can raise its keyboard
    // for a text field (and only then). Checked after the release, never
    // between press and release: a pause there turns a click into a slow
    // press and stalls a drag-to-select.
    let clicked = messages
        .iter()
        .any(|m| m.get("eventType").and_then(Value::as_str) == Some("mouseReleased"));
    if clicked {
        thread::sleep(Duration::from_millis(60));
        let focus = engine_eval(env, session_id, FOCUS_SCRIPT)
            .and_then(|out| parse_eval_string(&out))
            .filter(|f| matches!(f.as_str(), "editable" | "frame" | "none"))
            .unwrap_or_else(|| "unknown".to_owned());
        return Ok(json!({ "accepted": events.len(), "focus": focus }));
    }
    Ok(json!({ "accepted": events.len() }))
}

/// What has keyboard focus in this Session's browser page: `editable`,
/// `frame` (an embedded, possibly cross-origin frame such as a sign-in
/// widget), or `none`; `None` when it cannot be asked.
pub fn focused_element_kind(session_id: &str) -> Option<String> {
    if !valid_session_id(session_id) {
        return None;
    }
    engine_eval(&Env::host(), session_id, FOCUS_SCRIPT)
        .and_then(|out| parse_eval_string(&out))
        .filter(|f| matches!(f.as_str(), "editable" | "frame" | "none"))
}

/// Whether a focus answer means typing would land in a field.
pub fn focus_accepts_typing(focus: &str) -> bool {
    matches!(focus, "editable" | "frame")
}

/// What has keyboard focus: a text field (`editable`), an embedded frame
/// whose contents the page cannot see (`frame`), or nothing typeable.
const FOCUS_SCRIPT: &str = "(() => { const a = document.activeElement; \
    if (!a || a === document.body) return 'none'; \
    if (a.tagName === 'IFRAME' || a.tagName === 'FRAME') return 'frame'; \
    if (a.isContentEditable || a.tagName === 'TEXTAREA') return 'editable'; \
    if (a.tagName === 'INPUT') return ['button','checkbox','radio','submit','reset','file','image','range','color','hidden'] \
        .includes((a.type || '').toLowerCase()) ? 'none' : 'editable'; \
    return 'none'; })()";

/// Forces one repaint (a 1px, nearly transparent element for two frames)
/// so the screencast sends a frame of a still page.
const REPAINT_SCRIPT: &str = "(() => { const d = document.createElement('div'); \
    d.style.cssText = 'position:fixed;left:0;top:0;width:1px;height:1px;opacity:0.01;pointer-events:none'; \
    document.documentElement.appendChild(d); \
    requestAnimationFrame(() => requestAnimationFrame(() => d.remove())); return 1; })()";

/// The least time between two Host restarts of one Session's stream.
const RESTART_SPACING: Duration = Duration::from_secs(30);

/// Whether the Host may restart this Session's stream now (and, if so,
/// records that it did).
fn restart_allowed(session_id: &str) -> bool {
    static LAST: OnceLock<Mutex<HashMap<String, Instant>>> = OnceLock::new();
    let mut last = LAST
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    let now = Instant::now();
    if last
        .get(session_id)
        .is_some_and(|at| now.duration_since(*at) < RESTART_SPACING)
    {
        return false;
    }
    last.insert(session_id.to_owned(), now);
    true
}

/// How long a viewer on an already-running stream waits for a first frame
/// before the Host restarts the screencast.
const FIRST_FRAME_GRACE: Duration = Duration::from_millis(1_500);

/// The most text one copy returns, in characters.
const MAX_COPY_CHARS: usize = 65_536;

/// The page's selected text, or the focused field's selection; never a
/// password field's. Runs in the page's main frame.
const COPY_SELECTION_SCRIPT: &str = "(() => { const a = document.activeElement; \
    if (a && (a.tagName === 'INPUT' || a.tagName === 'TEXTAREA') && a.type !== 'password' \
        && typeof a.selectionStart === 'number' && a.selectionEnd > a.selectionStart) \
        return a.value.substring(a.selectionStart, a.selectionEnd); \
    return String(window.getSelection() || ''); })()";

/// `POST /mobile/browser-live/copy` (capability `browser.copy`): the text
/// the person in control selected, for their own clipboard. Lease holder
/// only, like input.
fn copy_selection(
    env: &Env,
    session_id: &str,
    principal: &ControllerPrincipal,
    lease_id: &str,
) -> Result<Value, Failure> {
    require_session(env, session_id)?;
    let Some(lease) = live_lease(env, session_id) else {
        return Err(fail_code(409, "control_not_held", "take control first"));
    };
    if lease.lease_id != lease_id || lease.holder != principal_key(principal) {
        return Err(fail_code(409, "control_not_held", "take control first"));
    }
    let out = engine_eval(env, session_id, COPY_SELECTION_SCRIPT)
        .ok_or_else(|| fail_code(503, "browser_unreachable", "couldn't read the selection"))?;
    let text = parse_eval_string(&out).unwrap_or_default();
    let text: String = text.chars().take(MAX_COPY_CHARS).collect();
    Ok(json!({ "text": text }))
}

/// The engine prints an `eval` string result JSON-quoted.
fn parse_eval_string(out: &str) -> Option<String> {
    let trimmed = out.trim();
    serde_json::from_str::<String>(trimmed)
        .ok()
        .or_else(|| (!trimmed.is_empty()).then(|| trimmed.to_owned()))
}

// ---------------------------------------------------------------------------
// Input translation (Controller events → engine dashboard messages)
// ---------------------------------------------------------------------------

fn clamp_coord(value: Option<&Value>) -> Result<f64, String> {
    let v = value
        .and_then(Value::as_f64)
        .ok_or_else(|| "pointer events need numeric x and y".to_string())?;
    if !v.is_finite() {
        return Err("pointer coordinates must be finite".into());
    }
    Ok(v.clamp(0.0, 16_384.0).round())
}

fn mods(event: &Value) -> u64 {
    event.get("mods").and_then(Value::as_u64).unwrap_or(0) & 0b1111
}

fn bounded_str<'a>(event: &'a Value, key: &str, max: usize) -> Result<&'a str, String> {
    let value = event.get(key).and_then(Value::as_str).unwrap_or("");
    if value.chars().count() > max {
        return Err(format!("{key} is too long"));
    }
    Ok(value)
}

/// Translate one input request, bounded to `MAX_INPUT_MESSAGES` engine
/// messages in total (text expands to two messages per character).
pub(crate) fn translate_events(events: &[Value]) -> Result<Vec<Value>, String> {
    let mut messages = Vec::new();
    for event in events {
        messages.extend(translate_event(event)?);
        if messages.len() > MAX_INPUT_MESSAGES {
            return Err("too much input in one request".into());
        }
    }
    Ok(messages)
}

pub(crate) fn translate_event(event: &Value) -> Result<Vec<Value>, String> {
    let kind = event.get("kind").and_then(Value::as_str).unwrap_or("");
    let action = event.get("action").and_then(Value::as_str).unwrap_or("");
    match kind {
        "pointer" => {
            let x = clamp_coord(event.get("x"))?;
            let y = clamp_coord(event.get("y"))?;
            let event_type = match action {
                "move" => "mouseMoved",
                "down" => "mousePressed",
                "up" => "mouseReleased",
                "wheel" => "mouseWheel",
                _ => return Err("pointer action must be move, down, up, or wheel".into()),
            };
            let button = match event.get("button").and_then(Value::as_str) {
                None => {
                    if matches!(action, "down" | "up") {
                        "left"
                    } else {
                        "none"
                    }
                }
                Some(b @ ("left" | "middle" | "right" | "none")) => b,
                Some(_) => return Err("unknown pointer button".into()),
            };
            let clicks = if matches!(action, "down" | "up") {
                event
                    .get("clicks")
                    .and_then(Value::as_u64)
                    .unwrap_or(1)
                    .clamp(1, 3)
            } else {
                0
            };
            let mut message = json!({
                "type": "input_mouse",
                "eventType": event_type,
                "x": x,
                "y": y,
                "button": button,
                "clickCount": clicks,
                "modifiers": mods(event),
            });
            if action == "wheel" {
                let delta = |key: &str| {
                    event
                        .get(key)
                        .and_then(Value::as_f64)
                        .filter(|v| v.is_finite())
                        .unwrap_or(0.0)
                        .clamp(-10_000.0, 10_000.0)
                };
                message["deltaX"] = json!(delta("dx"));
                message["deltaY"] = json!(delta("dy"));
            }
            Ok(vec![message])
        }
        "key" => {
            let event_type = match action {
                "down" => "keyDown",
                "up" => "keyUp",
                _ => return Err("key action must be down or up".into()),
            };
            let key = bounded_str(event, "key", 32)?;
            if key.is_empty() {
                return Err("key events need a key".into());
            }
            let code = bounded_str(event, "code", 32)?;
            let text = bounded_str(event, "text", 8)?;
            let virtual_key = event
                .get("keyCode")
                .and_then(Value::as_u64)
                .unwrap_or_else(|| default_key_code(key))
                .min(255);
            let mut message = json!({
                "type": "input_keyboard",
                "eventType": event_type,
                "key": key,
                "code": code,
                "windowsVirtualKeyCode": virtual_key,
                "modifiers": mods(event),
            });
            if action == "down" && !text.is_empty() {
                message["text"] = json!(text);
            }
            Ok(vec![message])
        }
        "text" => {
            let value = bounded_str(event, "value", MAX_TEXT_CHARS)?;
            let mut messages = Vec::new();
            for ch in value.chars() {
                if ch.is_control() && ch != '\n' {
                    continue;
                }
                let (key, text) = if ch == '\n' {
                    ("Enter".to_string(), "\r".to_string())
                } else {
                    (ch.to_string(), ch.to_string())
                };
                let code = default_key_code(&key);
                messages.push(json!({
                    "type": "input_keyboard", "eventType": "keyDown", "key": key,
                    "code": "", "text": text, "windowsVirtualKeyCode": code, "modifiers": 0,
                }));
                messages.push(json!({
                    "type": "input_keyboard", "eventType": "keyUp", "key": key,
                    "code": "", "windowsVirtualKeyCode": code, "modifiers": 0,
                }));
            }
            Ok(messages)
        }
        _ => Err("event kind must be pointer, key, or text".into()),
    }
}

fn default_key_code(key: &str) -> u64 {
    match key {
        "Backspace" => 8,
        "Tab" => 9,
        "Enter" => 13,
        "Shift" => 16,
        "Control" => 17,
        "Alt" => 18,
        "Escape" => 27,
        " " => 32,
        "PageUp" => 33,
        "PageDown" => 34,
        "End" => 35,
        "Home" => 36,
        "ArrowLeft" => 37,
        "ArrowUp" => 38,
        "ArrowRight" => 39,
        "ArrowDown" => 40,
        "Delete" => 46,
        "Meta" => 91,
        other => {
            let mut chars = other.chars();
            match (chars.next(), chars.next()) {
                (Some(c), None) if c.is_ascii_alphabetic() => c.to_ascii_uppercase() as u64,
                (Some(c), None) if c.is_ascii_digit() => c as u64,
                _ => 0,
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Takeover lease (on disk so the Browser MCP process can honor it)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
struct Lease {
    lease_id: String,
    holder: String,
    started_at_ms: u64,
    expires_at_ms: u64,
    /// When the holder last polled a frame or sent input. A holder that
    /// went away (an app quit, a sheet closed mid-request, a phone that
    /// lost its connection) stops being seen, and its lease ends after
    /// `HOLDER_SILENT_MS` instead of blocking the agent until it expires.
    last_seen_ms: u64,
}

/// A lease whose holder has not been seen for this long has ended. Holders
/// long-poll frames (each at most `MAX_FRAME_WAIT_MS`) and are seen at both
/// ends of every poll, so a live viewer is never silent this long.
const HOLDER_SILENT_MS: u64 = 30_000;
/// The holder's last-seen time is written at most this often.
const HOLDER_SEEN_WRITE_MS: u64 = 10_000;

/// Whether `lease` still holds control at `now`: not expired, and its
/// holder seen recently.
fn lease_alive_at(lease: &Lease, now: u64) -> bool {
    lease.expires_at_ms > now && now.saturating_sub(lease.last_seen_ms) <= HOLDER_SILENT_MS
}

/// Record that `principal` (if it holds this Session's live lease) is still
/// there. Throttled; a no-op for anyone else.
fn note_holder_seen(env: &Env, session_id: &str, principal: &ControllerPrincipal) {
    let now = unix_ms();
    let Some(lease) = live_lease(env, session_id) else {
        return;
    };
    if now.saturating_sub(lease.last_seen_ms) < HOLDER_SEEN_WRITE_MS
        || lease.holder != principal_key(principal)
    {
        return;
    }
    let _guard = lease_lock();
    if let Some(mut current) = live_lease(env, session_id) {
        if current.lease_id == lease.lease_id {
            current.last_seen_ms = now;
            let _ = write_lease(env, session_id, &current);
        }
    }
}

impl Lease {
    fn public_json(&self) -> Value {
        json!({
            "leaseID": self.lease_id,
            "startedAtUnixMs": self.started_at_ms,
            "expiresAtUnixMs": self.expires_at_ms,
        })
    }
}

fn lease_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|p| p.into_inner())
}

fn read_lease(env: &Env, session_id: &str) -> Option<Lease> {
    read_lease_at(&env.session_dir(session_id).join(LEASE_FILE))
}

fn read_lease_at(path: &Path) -> Option<Lease> {
    let value: Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    Some(Lease {
        lease_id: value.get("leaseID")?.as_str()?.to_owned(),
        holder: value.get("holder")?.as_str()?.to_owned(),
        started_at_ms: value.get("startedAtUnixMs")?.as_u64()?,
        expires_at_ms: value.get("expiresAtUnixMs")?.as_u64()?,
        // Leases written before this field count from their start.
        last_seen_ms: value
            .get("lastSeenAtUnixMs")
            .and_then(Value::as_u64)
            .or_else(|| value.get("startedAtUnixMs")?.as_u64())?,
    })
}

/// The Session's lease, if it still holds control. One whose holder went
/// silent is removed, so the agent and every Controller see it as ended.
fn live_lease(env: &Env, session_id: &str) -> Option<Lease> {
    let lease = read_lease(env, session_id)?;
    let now = unix_ms();
    if lease_alive_at(&lease, now) {
        return Some(lease);
    }
    if lease.expires_at_ms > now {
        remove_lease_if(
            &env.session_dir(session_id).join(LEASE_FILE),
            &lease.lease_id,
        );
    }
    None
}

/// Remove the lease file if it still holds `lease_id` (a newer lease
/// written meanwhile stays).
fn remove_lease_if(path: &Path, lease_id: &str) {
    if read_lease_at(path).is_some_and(|current| current.lease_id == lease_id) {
        let _ = std::fs::remove_file(path);
    }
}

fn write_lease(env: &Env, session_id: &str, lease: &Lease) -> io::Result<()> {
    let dir = env.session_dir(session_id);
    let path = dir.join(LEASE_FILE);
    let tmp = dir.join(format!(".{LEASE_FILE}.{}", std::process::id()));
    let body = json!({
        "leaseID": lease.lease_id,
        "holder": lease.holder,
        "startedAtUnixMs": lease.started_at_ms,
        "expiresAtUnixMs": lease.expires_at_ms,
        "lastSeenAtUnixMs": lease.last_seen_ms,
    });
    std::fs::write(&tmp, body.to_string())?;
    std::fs::rename(&tmp, &path)
}

/// Longest takeover reason shown to a person, in characters.
pub const TAKEOVER_REASON_MAX_CHARS: usize = 280;
/// Shown when an agent's reason sanitizes to nothing.
pub const DEFAULT_TAKEOVER_REASON: &str = "The agent needs a person in its browser.";

/// Unicode general category Cf (format) characters: invisible controls such
/// as bidi overrides/isolates and zero-width joiners that can make a reason
/// render differently from what it says.
fn is_format_char(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{0600}'..='\u{0605}'
            | '\u{061C}'
            | '\u{06DD}'
            | '\u{070F}'
            | '\u{0890}'..='\u{0891}'
            | '\u{08E2}'
            | '\u{180E}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{206F}'
            | '\u{FEFF}'
            | '\u{FFF9}'..='\u{FFFB}'
            | '\u{110BD}'
            | '\u{110CD}'
            | '\u{13430}'..='\u{1343F}'
            | '\u{1BCA0}'..='\u{1BCA3}'
            | '\u{1D173}'..='\u{1D17A}'
            | '\u{E0001}'
            | '\u{E0020}'..='\u{E007F}'
    )
}

/// The one sanitizer for an agent-written takeover reason, applied wherever
/// a reason enters or leaves the Host (MCP tool, hook route, request file
/// read): line and paragraph breaks and other whitespace become spaces,
/// control (Cc) and format (Cf, including bidi overrides/isolates and
/// zero-width characters) are dropped, runs of whitespace collapse, and the
/// result is trimmed and capped at `TAKEOVER_REASON_MAX_CHARS`.
pub fn sanitize_takeover_reason(raw: &str) -> String {
    let mut out = String::new();
    let mut count = 0;
    let mut pending_space = false;
    for c in raw.chars() {
        if c.is_whitespace() {
            pending_space = !out.is_empty();
            continue;
        }
        if c.is_control() || is_format_char(c) {
            continue;
        }
        if pending_space {
            if count + 1 >= TAKEOVER_REASON_MAX_CHARS {
                break;
            }
            out.push(' ');
            count += 1;
            pending_space = false;
        }
        if count >= TAKEOVER_REASON_MAX_CHARS {
            break;
        }
        out.push(c);
        count += 1;
    }
    out
}

/// Longest page URL reported to Controllers, in characters.
const MAX_PAGE_URL_CHARS: usize = 2_048;

/// A page URL as the engine reported it, made safe to show: userinfo
/// (`user:pass@`) is removed, control/format characters are dropped, and the
/// result is capped. `None` for an empty URL.
pub(crate) fn sanitize_page_url(raw: &str) -> Option<String> {
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|c| !c.is_control() && !is_format_char(*c))
        .collect();
    let without_userinfo = match cleaned.find("://") {
        Some(scheme_end)
            if cleaned[..scheme_end]
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
                && scheme_end > 0 =>
        {
            let authority_start = scheme_end + 3;
            let rest = &cleaned[authority_start..];
            let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
            match rest[..authority_end].rfind('@') {
                Some(at) => format!("{}{}", &cleaned[..authority_start], &rest[at + 1..]),
                None => cleaned,
            }
        }
        _ => cleaned,
    };
    let capped: String = without_userinfo.chars().take(MAX_PAGE_URL_CHARS).collect();
    (!capped.is_empty()).then_some(capped)
}

/// An agent's open takeover request.
#[derive(Debug, Clone, PartialEq)]
pub struct TakeoverRequest {
    pub request_id: String,
    /// Already sanitized (`sanitize_takeover_reason`).
    pub reason: String,
    pub requested_at_ms: u64,
}

fn valid_request_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// The open takeover request, if fresh. A stale file (its writer died) or a
/// malformed one reads as none; the reason is re-sanitized on every read
/// because an agent can write the file directly.
fn read_request_record(session_dir: &Path) -> Option<TakeoverRequest> {
    let raw = std::fs::read(session_dir.join(REQUEST_FILE)).ok()?;
    if raw.len() > 64 * 1024 {
        return None;
    }
    let value: Value = serde_json::from_slice(&raw).ok()?;
    let at = value.get("requestedAtUnixMs")?.as_u64()?;
    if unix_ms().saturating_sub(at) > REQUEST_MAX_AGE_MS {
        return None;
    }
    let request_id = value.get("requestID")?.as_str()?;
    if !valid_request_id(request_id) {
        return None;
    }
    let mut reason = sanitize_takeover_reason(value.get("reason")?.as_str()?);
    if reason.is_empty() {
        reason = DEFAULT_TAKEOVER_REASON.to_owned();
    }
    Some(TakeoverRequest {
        request_id: request_id.to_owned(),
        reason,
        requested_at_ms: at,
    })
}

/// The wire form: `{requestID, reason, requestedAtUnixMs}`.
fn read_request(session_dir: &Path) -> Option<Value> {
    read_request_record(session_dir).map(|request| {
        json!({
            "requestID": request.request_id,
            "reason": request.reason,
            "requestedAtUnixMs": request.requested_at_ms,
        })
    })
}

/// The Session's open, fresh takeover request (sanitized), if any. The
/// worker's notification route reads this instead of trusting a POST body.
/// Whether the Session whose directory this is has an open, fresh takeover
/// request: the agent is waiting on a person, so the Host shows the row as
/// blocked (attention) whatever the program or hooks report.
pub fn takeover_request_pending_in(session_dir: &Path) -> bool {
    read_request_record(session_dir).is_some()
}

pub fn open_takeover_request(session_id: &str) -> Option<TakeoverRequest> {
    if !valid_session_id(session_id) {
        return None;
    }
    read_request_record(&crate::session_host::session_dir(session_id))
}

/// Record an agent's request for a person to take over its browser.
/// Returns the request id, which `clear_takeover_request` needs.
pub fn write_takeover_request(session_id: &str, reason: &str) -> io::Result<String> {
    if !valid_session_id(session_id) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid session id",
        ));
    }
    let dir = crate::session_host::session_dir(session_id);
    let request_id = uuid::Uuid::new_v4().to_string();
    let mut reason = sanitize_takeover_reason(reason);
    if reason.is_empty() {
        reason = DEFAULT_TAKEOVER_REASON.to_owned();
    }
    let body = json!({
        "requestID": request_id,
        "reason": reason,
        "requestedAtUnixMs": unix_ms(),
    });
    let tmp = dir.join(format!(".{REQUEST_FILE}.{}", std::process::id()));
    std::fs::write(&tmp, serde_json::to_vec(&body)?)?;
    std::fs::rename(&tmp, dir.join(REQUEST_FILE))?;
    Ok(request_id)
}

/// Remove the request only if it is still this caller's.
pub fn clear_takeover_request(session_id: &str, request_id: &str) {
    if !valid_session_id(session_id) {
        return;
    }
    let dir = crate::session_host::session_dir(session_id);
    let current =
        read_request(&dir).and_then(|value| value.get("requestID")?.as_str().map(str::to_owned));
    if current.as_deref() == Some(request_id) || current.is_none() {
        let _ = std::fs::remove_file(dir.join(REQUEST_FILE));
    }
}

/// A person declined the agent's request (`POST
/// /mobile/browser-takeover-dismiss`, capability `browser.takeover.dismiss`).
/// With a `request_id`, only that request; returns whether one was removed.
fn dismiss_takeover_request_in(dir: &Path, request_id: Option<&str>) -> bool {
    let Some(current) = read_request(dir) else {
        return false;
    };
    let current_id = current.get("requestID").and_then(Value::as_str);
    if request_id.is_some() && request_id != current_id {
        return false;
    }
    std::fs::remove_file(dir.join(REQUEST_FILE)).is_ok()
}

/// Whether the agent's request `request_id` is still open (not dismissed by
/// a person, not replaced).
pub fn takeover_request_still_open(session_id: &str, request_id: &str) -> bool {
    valid_session_id(session_id)
        && read_request(&crate::session_host::session_dir(session_id))
            .and_then(|value| value.get("requestID")?.as_str().map(str::to_owned))
            .as_deref()
            == Some(request_id)
}

/// A live control lease taken at or after `since_ms` (a takeover answering
/// a request, not a leftover lease from before it).
pub fn takeover_held_since(session_id: &str, since_ms: u64) -> bool {
    valid_session_id(session_id)
        && read_lease_at(&crate::session_host::session_dir(session_id).join(LEASE_FILE))
            .is_some_and(|lease| {
                lease_alive_at(&lease, unix_ms()) && lease.started_at_ms >= since_ms
            })
}

/// Milliseconds since the Unix epoch.
pub fn now_unix_ms() -> u64 {
    unix_ms()
}

/// Browser MCP's write gate: true while a person holds a live control lease
/// on this Session's browser.
pub fn takeover_blocks_agent(session_id: &str) -> bool {
    if !valid_session_id(session_id) {
        return false;
    }
    let path = crate::session_host::session_dir(session_id).join(LEASE_FILE);
    let Some(lease) = read_lease_at(&path) else {
        return false;
    };
    let now = unix_ms();
    if lease_alive_at(&lease, now) {
        return true;
    }
    if lease.expires_at_ms > now {
        // The holder went away: control returns to the agent.
        remove_lease_if(&path, &lease.lease_id);
    }
    false
}

fn principal_key(principal: &ControllerPrincipal) -> String {
    let identity = match principal {
        ControllerPrincipal::PairedDevice { device_id, .. } => {
            json!({ "kind": "paired_device", "deviceID": device_id })
        }
        ControllerPrincipal::OwnerTransport {
            transport, subject, ..
        } => json!({ "kind": "owner_transport", "transport": transport, "subject": subject }),
    };
    format!("{:x}", Sha256::digest(identity.to_string().as_bytes()))
}

fn new_lease_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// Engine discovery
// ---------------------------------------------------------------------------

/// The engine daemon's stream port, read from its sidecar. Never runs the
/// engine: `stream status` on a missing session would spawn a daemon.
fn engine_stream_port(env: &Env, session_id: &str) -> Option<u16> {
    daemon_pid(env, session_id)?;
    std::fs::read_to_string(env.socket_dir.join(format!("unpeel-{session_id}.stream")))
        .ok()?
        .trim()
        .parse::<u16>()
        .ok()
        .filter(|port| *port > 0)
}

/// The Session's live engine daemon pid, from its sidecar.
fn daemon_pid(env: &Env, session_id: &str) -> Option<i32> {
    let pid: i32 = std::fs::read_to_string(env.socket_dir.join(format!("unpeel-{session_id}.pid")))
        .ok()?
        .trim()
        .parse()
        .ok()?;
    (pid > 0 && process_alive(pid)).then_some(pid)
}

/// True while this Session's agent browser daemon is running. Published as
/// the Session summary's additive `browserOpen`, so a Controller can offer
/// the live view without polling. Reads the pid sidecar and probes liveness
/// only; it never runs the engine (which could spawn a daemon).
pub fn browser_open(session_id: &str) -> bool {
    valid_session_id(session_id) && daemon_pid(&Env::host(), session_id).is_some()
}

/// Marker touched on every agent browser action (`browser-active`).
const ACTIVE_MARKER: &str = "browser-active";

/// How long after its last action the agent still counts as browsing.
const BROWSING_WINDOW: Duration = Duration::from_secs(12);

/// Record that the agent just acted in its browser.
pub fn note_agent_browsing(session_id: &str) {
    if valid_session_id(session_id) {
        let _ = std::fs::write(
            crate::session_host::session_dir(session_id).join(ACTIVE_MARKER),
            unix_ms().to_string(),
        );
    }
}

/// The agent acted in its browser within the last few seconds. Published as
/// the Session summary's additive `browserBusy` (Controllers animate their
/// browser button).
pub fn agent_browsing(session_id: &str) -> bool {
    valid_session_id(session_id)
        && std::fs::read_to_string(crate::session_host::session_dir(session_id).join(ACTIVE_MARKER))
            .ok()
            .and_then(|text| text.trim().parse::<u64>().ok())
            .is_some_and(|at| unix_ms().saturating_sub(at) < BROWSING_WINDOW.as_millis() as u64)
}

/// The agent's open takeover request reason, if one is pending and fresh.
/// Published as the Session summary's additive `browserTakeoverReason`.
pub fn takeover_request_reason(session_id: &str) -> Option<String> {
    if !valid_session_id(session_id) {
        return None;
    }
    open_takeover_request(session_id).map(|request| request.reason)
}

/// Marker Browser MCP reads so it leaves the stream on while someone is
/// watching (it switches streaming off when it starts a browser).
pub const VIEWING_MARKER: &str = "browser-live-viewing";
/// How long a viewing marker counts as fresh.
pub const VIEWING_FRESH: Duration = Duration::from_secs(45);

fn mark_viewing(session_dir: &Path) {
    let path = session_dir.join(VIEWING_MARKER);
    let stale = std::fs::metadata(&path)
        .and_then(|meta| meta.modified())
        .map(|at| at.elapsed().unwrap_or_default() > Duration::from_secs(5))
        .unwrap_or(true);
    if stale {
        let _ = std::fs::write(&path, b"");
    }
}

/// True while a Controller polled this Session's live view recently.
pub fn being_watched(session_id: &str) -> bool {
    valid_session_id(session_id)
        && std::fs::metadata(crate::session_host::session_dir(session_id).join(VIEWING_MARKER))
            .and_then(|meta| meta.modified())
            .is_ok_and(|at| at.elapsed().unwrap_or_default() < VIEWING_FRESH)
}

/// Switch a running daemon's WebSocket stream on or off. Streaming is off
/// unless someone is watching, so the unauthenticated loopback socket only
/// exists while it is in use. Runs the engine only when the daemon's pid is
/// alive: a stream command for a missing session would spawn a daemon.
fn set_stream(env: &Env, session_id: &str, enable: bool) -> bool {
    let Some(home) = env.engine_home.as_ref() else {
        return false;
    };
    let Some(pid) = daemon_pid(env, session_id) else {
        return false;
    };
    let Ok(engine) = crate::browser_engine::resolve(home) else {
        return false;
    };
    let Ok(mut child) = std::process::Command::new(engine)
        .args(["stream", if enable { "enable" } else { "disable" }])
        .env("AGENT_BROWSER_NATIVE", "1")
        .env("AGENT_BROWSER_SESSION", format!("unpeel-{session_id}"))
        .env("AGENT_BROWSER_SOCKET_DIR", &env.socket_dir)
        .env("NO_COLOR", "1")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
    else {
        return false;
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    let ok = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.success(),
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(50)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break false;
            }
        }
    };
    ok && daemon_pid(env, session_id) == Some(pid)
}

fn process_alive(pid: i32) -> bool {
    // SAFETY: signal 0 performs only the existence/permission check.
    let rc = unsafe { libc::kill(pid, 0) };
    rc == 0 || io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

// ---------------------------------------------------------------------------
// Viewer hub: one engine connection per Session, shared by every poller
// ---------------------------------------------------------------------------

struct Frame {
    seq: u64,
    jpeg_base64: String,
    width: u64,
    height: u64,
}

#[derive(Default)]
struct Shared {
    latest: Option<Frame>,
    /// The latest frame compacted for relay viewers: (seq, base64 JPEG).
    /// Computed on first request and shared by every compact viewer.
    compact: Option<(u64, String)>,
    /// The seq whose compact copy a viewer is encoding right now.
    compacting: Option<u64>,
    /// The seq whose compaction failed (served as the validated original).
    compact_failed: Option<u64>,
    viewport: Option<(u64, u64)>,
    /// The page's real CSS viewport, measured from the engine when a frame's
    /// metadata disagrees with the JPEG's own shape (the engine reports its
    /// screencast cap, e.g. 1280x720, after the window was resized).
    page_size: Option<(u64, u64)>,
    /// A frame's metadata and pixels disagree: measure the page.
    measure_wanted: bool,
    measuring: bool,
    measured_at: Option<Instant>,
    /// The Host is restarting the engine's stream for a first frame: a
    /// close now is not the browser closing.
    restarting: bool,
    /// The active tab's CDP target when the stream was first seen. The
    /// engine's screencast stays on the tab it started on, so when the
    /// active tab changes (a page opened in a new tab, the old one closed)
    /// the Host restarts the stream to follow it.
    active_target: Option<String>,
    /// Set when the active tab moved; the pump restarts the stream.
    retarget_wanted: bool,
    /// The active tab's top-level URL, from the engine's own `url`/`tabs`
    /// messages (CDP navigation state), sanitized.
    url: Option<String>,
    closed: Option<String>,
}

struct Viewer {
    port: u16,
    shared: Mutex<Shared>,
    changed: Condvar,
    writer: Mutex<TcpStream>,
    /// A handle on the same socket, outside the writer lock, so `close` can
    /// shut it down (and unblock a stuck writer) without waiting on it.
    shutdown: TcpStream,
    last_used: Mutex<Instant>,
}

impl Viewer {
    fn new(port: u16, stream: TcpStream) -> io::Result<Self> {
        let shutdown = stream.try_clone()?;
        Ok(Self {
            port,
            shared: Mutex::new(Shared::default()),
            changed: Condvar::new(),
            writer: Mutex::new(stream),
            shutdown,
            last_used: Mutex::new(Instant::now()),
        })
    }

    fn touch(&self) {
        *self.last_used.lock().unwrap_or_else(|p| p.into_inner()) = Instant::now();
    }

    fn idle_for(&self) -> Duration {
        self.last_used
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .elapsed()
    }

    fn viewport(&self) -> (u64, u64) {
        self.shared
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .viewport
            .unwrap_or((0, 0))
    }

    fn url(&self) -> Option<String> {
        self.shared
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .url
            .clone()
    }

    fn closed_reason(&self) -> Option<String> {
        self.shared
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .closed
            .clone()
    }

    fn is_closed(&self) -> bool {
        self.shared
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .closed
            .is_some()
    }

    /// Writes every message as one buffered write under one lock hold. The
    /// socket's write timeout bounds how long a hung engine can hold it.
    fn send_all(&self, messages: &[Value]) -> io::Result<()> {
        let mut buffer = Vec::new();
        for message in messages {
            write_client_frame(&mut buffer, 0x1, message.to_string().as_bytes())?;
        }
        let mut writer = self.writer.lock().unwrap_or_else(|p| p.into_inner());
        writer.write_all(&buffer)
    }

    /// Never takes the writer lock: shutting the socket down through the
    /// separate handle also fails any write blocked on it.
    fn close(&self, reason: &str) {
        {
            let mut shared = self.shared.lock().unwrap_or_else(|p| p.into_inner());
            if shared.closed.is_none() {
                shared.closed = Some(reason.to_owned());
            }
        }
        self.changed.notify_all();
        let _ = self.shutdown.shutdown(Shutdown::Both);
    }
}

fn hub() -> &'static Mutex<HashMap<String, Arc<Viewer>>> {
    static HUB: OnceLock<Mutex<HashMap<String, Arc<Viewer>>>> = OnceLock::new();
    HUB.get_or_init(|| Mutex::new(HashMap::new()))
}

fn hub_viewer(session_id: &str) -> Option<Arc<Viewer>> {
    hub()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get(session_id)
        .cloned()
}

fn drop_viewer(session_id: &str, viewer: &Arc<Viewer>) {
    let mut hub = hub().lock().unwrap_or_else(|p| p.into_inner());
    if hub
        .get(session_id)
        .is_some_and(|current| Arc::ptr_eq(current, viewer))
    {
        hub.remove(session_id);
    }
}

/// The Session's usable viewer, if one is registered. A stale one (closed,
/// or on an old port) is unregistered and closed — outside the hub lock.
fn current_viewer(session_id: &str, port: u16) -> Option<Arc<Viewer>> {
    let stale = {
        let mut hub = hub().lock().unwrap_or_else(|p| p.into_inner());
        match hub.get(session_id) {
            Some(existing) if existing.port == port && !existing.is_closed() => {
                return Some(Arc::clone(existing));
            }
            Some(_) => hub.remove(session_id),
            None => None,
        }
    };
    if let Some(stale) = stale {
        stale.close("replaced");
    }
    None
}

fn ensure_viewer(env: &Env, session_id: &str) -> Result<Arc<Viewer>, Failure> {
    let mut reused_stream = true;
    let port = match engine_stream_port(env, session_id) {
        Some(port) => port,
        None if set_stream(env, session_id, true) => {
            reused_stream = false;
            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                if let Some(port) = engine_stream_port(env, session_id) {
                    break port;
                }
                if Instant::now() >= deadline {
                    return Err(fail_code(
                        503,
                        "browser_unreachable",
                        "the browser stream did not start",
                    ));
                }
                thread::sleep(Duration::from_millis(50));
            }
        }
        None => {
            return Err(fail_code(
                409,
                "no_browser",
                "this Session has no live browser",
            ))
        }
    };
    if let Some(existing) = current_viewer(session_id, port) {
        return Ok(existing);
    }
    // Connect without holding the hub lock (it is global across Sessions).
    // A stream switched on a moment ago can publish its port just before
    // it accepts connections; retry briefly.
    let mut attempt = 0;
    let stream = loop {
        match connect_engine(port) {
            Ok(stream) => break stream,
            Err(_) if attempt < 10 => {
                attempt += 1;
                thread::sleep(Duration::from_millis(100));
            }
            Err(_) => {
                return Err(fail_code(
                    503,
                    "browser_unreachable",
                    "the browser stream is unreachable",
                ))
            }
        }
    };
    let reader = stream
        .try_clone()
        .map_err(|_| fail(500, "browser stream setup failed"))?;
    let viewer =
        Arc::new(Viewer::new(port, stream).map_err(|_| fail(500, "browser stream setup failed"))?);
    {
        let mut hub = hub().lock().unwrap_or_else(|p| p.into_inner());
        if let Some(existing) = hub.get(session_id) {
            if existing.port == port && !existing.is_closed() {
                // Another request connected first: use its viewer.
                let existing = Arc::clone(existing);
                drop(hub);
                let _ = viewer.shutdown.shutdown(Shutdown::Both);
                return Ok(existing);
            }
        }
        if let Some(stale) = hub.insert(session_id.to_owned(), Arc::clone(&viewer)) {
            drop(hub);
            stale.close("replaced");
        }
    }

    let pump_viewer = Arc::clone(&viewer);
    let pump_session = session_id.to_owned();
    let pump_env = env.clone();
    let lease_path = env.session_dir(session_id).join(LEASE_FILE);
    let measure: Arc<dyn Fn() -> Option<(u64, u64)> + Send + Sync> = {
        let env = env.clone();
        let session_id = session_id.to_owned();
        Arc::new(move || measure_page_size(&env, &session_id))
    };
    // The active tab moved: restart the screencast on it. The pump sees the
    // old socket close and the next poll connects to the new stream.
    let retarget: Arc<dyn Fn() + Send + Sync> = {
        let env = env.clone();
        let session_id = session_id.to_owned();
        let viewer = Arc::clone(&viewer);
        Arc::new(move || {
            if !restart_allowed(&session_id) {
                return;
            }
            set_stream(&env, &session_id, false);
            set_stream(&env, &session_id, true);
            viewer.close("following the active tab");
            drop_viewer(&session_id, &viewer);
        })
    };
    // A stream left running (say, by a Host that restarted) already sent its
    // frames, and a static page sends no more: restart the screencast so this
    // viewer gets a first frame. The pump sees the old socket close and the
    // next poll connects to the new stream.
    // The engine's screencast only sends a frame when the page repaints,
    // so a still page (a sign-in form) can leave a new viewer black. With
    // no first frame after a moment, nudge a repaint (this also relaunches a
    // Chrome that died under a live daemon); only if that fails too,
    // restart the stream, at most once per RESTART_SPACING per Session so a
    // page that never paints cannot put the stream in a restart loop.
    {
        let kick_viewer = Arc::clone(&viewer);
        let kick_env = env.clone();
        let kick_session = session_id.to_owned();
        let _ = thread::Builder::new()
            .name("browser-live-kick".into())
            .spawn(move || {
                let waiting = |viewer: &Viewer| {
                    !viewer.is_closed()
                        && viewer
                            .shared
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .latest
                            .is_none()
                };
                thread::sleep(FIRST_FRAME_GRACE);
                if !waiting(&kick_viewer) {
                    return;
                }
                let _ = engine_eval(&kick_env, &kick_session, REPAINT_SCRIPT);
                thread::sleep(FIRST_FRAME_GRACE);
                if !reused_stream || !waiting(&kick_viewer) || !restart_allowed(&kick_session) {
                    return;
                }
                kick_viewer
                    .shared
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .restarting = true;
                set_stream(&kick_env, &kick_session, false);
                set_stream(&kick_env, &kick_session, true);
                kick_viewer.close("restarting the browser stream");
                drop_viewer(&kick_session, &kick_viewer);
            });
    }
    thread::Builder::new()
        .name(format!("browser-live-{session_id}"))
        .spawn(move || {
            pump(&pump_viewer, reader, &lease_path, &measure, &retarget);
            drop_viewer(&pump_session, &pump_viewer);
            // Nobody is watching any more: take the socket down.
            if pump_viewer.closed_reason().as_deref() == Some("idle")
                && hub_viewer(&pump_session).is_none()
            {
                let _ =
                    std::fs::remove_file(pump_env.session_dir(&pump_session).join(VIEWING_MARKER));
                set_stream(&pump_env, &pump_session, false);
            }
        })
        .map_err(|_| fail(500, "browser stream setup failed"))?;
    Ok(viewer)
}

/// Reads engine messages until the socket closes or every viewer has gone
/// idle with no live lease.
fn pump(
    viewer: &Arc<Viewer>,
    mut reader: TcpStream,
    lease_path: &Path,
    measure: &Arc<dyn Fn() -> Option<(u64, u64)> + Send + Sync>,
    retarget: &Arc<dyn Fn() + Send + Sync>,
) {
    let _ = reader.set_read_timeout(Some(Duration::from_secs(2)));
    let mut seq: u64 = 0;
    loop {
        let message = match read_server_frame(&mut reader) {
            Ok(message) => message,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                let leased =
                    read_lease_at(lease_path).is_some_and(|lease| lease.expires_at_ms > unix_ms());
                if viewer.idle_for() > VIEWER_IDLE && !leased {
                    viewer.close("idle");
                    return;
                }
                if viewer.is_closed() {
                    return;
                }
                continue;
            }
            Err(_) => {
                viewer.close("the browser closed");
                return;
            }
        };
        match message {
            ServerMessage::Ping(payload) => {
                let mut writer = viewer.writer.lock().unwrap_or_else(|p| p.into_inner());
                let _ = write_client_frame(&mut *writer, 0xA, &payload);
            }
            ServerMessage::Close => {
                viewer.close("the browser closed");
                return;
            }
            ServerMessage::Text(text) => {
                let Ok(value) = serde_json::from_slice::<Value>(&text) else {
                    continue;
                };
                apply_engine_message(viewer, &value, &mut seq);
                maybe_measure(viewer, measure);
                let retarget_now = {
                    let mut shared = viewer.shared.lock().unwrap_or_else(|p| p.into_inner());
                    let wanted = std::mem::take(&mut shared.retarget_wanted);
                    if wanted {
                        // Clients keep the last frame while the new
                        // stream starts.
                        shared.restarting = true;
                    }
                    wanted
                };
                if retarget_now {
                    let retarget = Arc::clone(retarget);
                    let _ = thread::Builder::new()
                        .name("browser-live-retarget".into())
                        .spawn(move || retarget());
                }
            }
            ServerMessage::Other => {}
        }
    }
}

/// Whether two sizes have the same shape (within 2%).
/// The next frame number. Numbers only grow, across stream restarts and
/// Host restarts (seeded from the clock), so a client polling "after seq N"
/// never misses the frames of a restarted stream.
fn next_frame_seq() -> u64 {
    static NEXT: std::sync::OnceLock<std::sync::atomic::AtomicU64> = std::sync::OnceLock::new();
    NEXT.get_or_init(|| std::sync::atomic::AtomicU64::new(unix_ms().saturating_mul(1_000)))
        .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
        + 1
}

fn same_aspect(a: (u64, u64), b: (u64, u64)) -> bool {
    if a.0 == 0 || a.1 == 0 || b.0 == 0 || b.1 == 0 {
        return false;
    }
    let ra = a.0 as f64 / a.1 as f64;
    let rb = b.0 as f64 / b.1 as f64;
    (ra / rb - 1.0).abs() < 0.02
}

/// The page-space size a frame covers, which Controllers map input into.
/// The engine's metadata is right until the window is resized; then it
/// keeps reporting its screencast cap while the JPEG shows the real page.
/// A disagreement asks the pump to measure the page; until a measurement
/// with the JPEG's shape lands, the JPEG's own size at least has the right
/// shape.
fn frame_page_size(reported: (u64, u64), jpeg: (u64, u64), shared: &mut Shared) -> (u64, u64) {
    if same_aspect(reported, jpeg) {
        return reported;
    }
    if let Some(measured) = shared.page_size.filter(|m| same_aspect(*m, jpeg)) {
        return measured;
    }
    shared.measure_wanted = true;
    jpeg
}

/// Measure the page's CSS viewport through the engine (`innerWidth` x
/// `innerHeight`).
fn measure_page_size(env: &Env, session_id: &str) -> Option<(u64, u64)> {
    parse_page_size(&engine_eval(
        env,
        session_id,
        "innerWidth + 'x' + innerHeight",
    )?)
}

/// Runs one `eval` in the Session's running browser, bounded to 10 s.
/// Never starts a daemon.
fn engine_eval(env: &Env, session_id: &str, script: &str) -> Option<String> {
    let home = env.engine_home.as_ref()?;
    daemon_pid(env, session_id)?;
    let engine = crate::browser_engine::resolve(home).ok()?;
    let mut child = std::process::Command::new(engine)
        .args(["eval", script])
        .env("AGENT_BROWSER_NATIVE", "1")
        .env("AGENT_BROWSER_SESSION", format!("unpeel-{session_id}"))
        .env("AGENT_BROWSER_SOCKET_DIR", &env.socket_dir)
        .env("NO_COLOR", "1")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    // Read on a thread so a large answer never blocks the child on a full pipe.
    let reader = thread::spawn(move || {
        let mut out = Vec::new();
        let _ = io::Read::take(&mut stdout, 1 << 20).read_to_end(&mut out);
        out
    });
    let deadline = Instant::now() + Duration::from_secs(10);
    let ok = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.success(),
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break false;
            }
        }
    };
    let out = reader.join().ok()?;
    ok.then(|| String::from_utf8_lossy(&out).into_owned())
}

/// Parses the engine's `eval` answer, e.g. `"1343x848"` (JSON-quoted).
fn parse_page_size(out: &str) -> Option<(u64, u64)> {
    let text = out.trim().trim_matches('"');
    let (w, h) = text.split_once('x')?;
    let (w, h) = (w.trim().parse::<u64>().ok()?, h.trim().parse::<u64>().ok()?);
    ((1..=16_384).contains(&w) && (1..=16_384).contains(&h)).then_some((w, h))
}

/// Starts one background measurement when a frame asked for it, at most
/// once a second.
fn maybe_measure(
    viewer: &Arc<Viewer>,
    measure: &Arc<dyn Fn() -> Option<(u64, u64)> + Send + Sync>,
) {
    {
        let mut shared = viewer.shared.lock().unwrap_or_else(|p| p.into_inner());
        let recent = shared
            .measured_at
            .is_some_and(|at| at.elapsed() < Duration::from_secs(1));
        if !shared.measure_wanted || shared.measuring || recent {
            return;
        }
        shared.measure_wanted = false;
        shared.measuring = true;
        shared.measured_at = Some(Instant::now());
    }
    let viewer = Arc::clone(viewer);
    let measure = Arc::clone(measure);
    let spawned = thread::Builder::new()
        .name("browser-live-measure".into())
        .spawn({
            let viewer = Arc::clone(&viewer);
            move || {
                let size = measure();
                let mut shared = viewer.shared.lock().unwrap_or_else(|p| p.into_inner());
                shared.measuring = false;
                if size.is_some() {
                    shared.page_size = size;
                    // Re-label the frame already served so a poller that
                    // has it maps input into the measured space too.
                    if let (Some(size), Some(latest)) = (size, shared.latest.as_mut()) {
                        if same_aspect(size, (latest.width, latest.height)) {
                            latest.width = size.0;
                            latest.height = size.1;
                            shared.viewport = Some(size);
                        }
                    }
                }
            }
        });
    if spawned.is_err() {
        viewer
            .shared
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .measuring = false;
    }
}

fn apply_engine_message(viewer: &Viewer, value: &Value, seq: &mut u64) {
    match value.get("type").and_then(Value::as_str) {
        Some("frame") => {
            let Some(data) = value.get("data").and_then(Value::as_str) else {
                return;
            };
            // Oversized frames are skipped (the next smaller one still
            // arrives); anything that is not a well-formed, bounded JPEG is
            // dropped here, so no viewer is ever served unvalidated bytes.
            if data.is_empty() || data.len() > MAX_FRAME_JPEG_BASE64 {
                return;
            }
            let Ok(jpeg) = base64::engine::general_purpose::STANDARD.decode(data) else {
                return;
            };
            let Some((jpeg_w, jpeg_h)) = compact::validate_jpeg(&jpeg) else {
                return;
            };
            let metadata = value.get("metadata");
            let dim = |key: &str| {
                metadata
                    .and_then(|m| m.get(key))
                    .and_then(Value::as_f64)
                    .filter(|v| v.is_finite())
                    .map(|v| v.clamp(0.0, 16_384.0) as u64)
                    .unwrap_or(0)
            };
            *seq = next_frame_seq();
            let mut shared = viewer.shared.lock().unwrap_or_else(|p| p.into_inner());
            let (width, height) = frame_page_size(
                (dim("deviceWidth"), dim("deviceHeight")),
                (jpeg_w as u64, jpeg_h as u64),
                &mut shared,
            );
            let frame = Frame {
                seq: *seq,
                jpeg_base64: data.to_owned(),
                width,
                height,
            };
            {
                if frame.width > 0 {
                    shared.viewport = Some((frame.width, frame.height));
                }
                shared.latest = Some(frame);
            }
            drop(shared);
            viewer.changed.notify_all();
        }
        Some("status") => {
            let w = value.get("viewportWidth").and_then(Value::as_u64);
            let h = value.get("viewportHeight").and_then(Value::as_u64);
            if let (Some(w), Some(h)) = (w, h) {
                let mut shared = viewer.shared.lock().unwrap_or_else(|p| p.into_inner());
                shared.viewport = Some((w.min(16_384), h.min(16_384)));
            }
        }
        // The engine reports main-frame navigations (`url`) and, on connect
        // and after each command, its tab list (`tabs`, with the active
        // tab's URL). Both come from the browser's own navigation state;
        // nothing on the page or in files the agent writes feeds them.
        Some("url") => {
            if let Some(url) = value.get("url").and_then(Value::as_str) {
                set_page_url(viewer, sanitize_page_url(url));
            }
        }
        Some("tabs") => {
            let Some(tabs) = value.get("tabs").and_then(Value::as_array) else {
                return;
            };
            let active = tabs
                .iter()
                .find(|tab| tab.get("active").and_then(Value::as_bool) == Some(true))
                .or_else(|| (tabs.len() == 1).then(|| &tabs[0]));
            let url = active
                .and_then(|tab| tab.get("url"))
                .and_then(Value::as_str)
                .and_then(sanitize_page_url);
            set_page_url(viewer, url);
            if let Some(target) = active
                .and_then(|tab| tab.get("targetId"))
                .and_then(Value::as_str)
            {
                let mut shared = viewer.shared.lock().unwrap_or_else(|p| p.into_inner());
                match shared.active_target.as_deref() {
                    Some(seen) if seen != target => shared.retarget_wanted = true,
                    Some(_) => {}
                    None => shared.active_target = Some(target.to_owned()),
                }
            }
        }
        _ => {}
    }
}

fn set_page_url(viewer: &Viewer, url: Option<String>) {
    viewer.shared.lock().unwrap_or_else(|p| p.into_inner()).url = url;
}

// ---------------------------------------------------------------------------
// Minimal RFC 6455 client over loopback TCP
// ---------------------------------------------------------------------------

fn connect_engine(port: u16) -> io::Result<TcpStream> {
    let address = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = TcpStream::connect_timeout(&address, Duration::from_secs(2))?;
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(Duration::from_secs(3)))?;
    stream.set_write_timeout(Some(ENGINE_WRITE_TIMEOUT))?;
    let mut nonce = [0u8; 16];
    nonce.copy_from_slice(&uuid::Uuid::new_v4().as_bytes()[..16]);
    let key = base64::engine::general_purpose::STANDARD.encode(nonce);
    write!(
        stream,
        "GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nUpgrade: websocket\r\n\
         Connection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n"
    )?;
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if head.len() > 8 * 1024 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "oversized handshake",
            ));
        }
        stream.read_exact(&mut byte)?;
        head.push(byte[0]);
    }
    let head = String::from_utf8_lossy(&head);
    if !head.starts_with("HTTP/1.1 101") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "upgrade refused",
        ));
    }
    let expected = {
        use sha1::Digest as _;
        let mut hasher = sha1::Sha1::new();
        hasher.update(key.as_bytes());
        hasher.update(b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
        base64::engine::general_purpose::STANDARD.encode(hasher.finalize())
    };
    let accepted = head.lines().any(|line| {
        line.split_once(':').is_some_and(|(name, value)| {
            name.trim().eq_ignore_ascii_case("sec-websocket-accept") && value.trim() == expected
        })
    });
    if !accepted {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "bad accept key"));
    }
    Ok(stream)
}

fn write_client_frame(stream: &mut impl Write, opcode: u8, payload: &[u8]) -> io::Result<()> {
    let mut frame = Vec::with_capacity(payload.len() + 14);
    frame.push(0x80 | opcode);
    let len = payload.len();
    if len < 126 {
        frame.push(0x80 | len as u8);
    } else if len <= u16::MAX as usize {
        frame.push(0x80 | 126);
        frame.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        frame.push(0x80 | 127);
        frame.extend_from_slice(&(len as u64).to_be_bytes());
    }
    let mask: [u8; 4] = uuid::Uuid::new_v4().as_bytes()[..4]
        .try_into()
        .unwrap_or([7, 3, 1, 9]);
    frame.extend_from_slice(&mask);
    frame.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
    stream.write_all(&frame)
}

enum ServerMessage {
    Text(Vec<u8>),
    Ping(Vec<u8>),
    Close,
    Other,
}

/// Reads one (possibly fragmented) server message. A timeout before the
/// first byte surfaces as WouldBlock/TimedOut; once a frame has started, the
/// rest is read to completion.
fn read_server_frame(stream: &mut TcpStream) -> io::Result<ServerMessage> {
    let mut message: Vec<u8> = Vec::new();
    let mut message_opcode = None;
    let mut first = true;
    loop {
        let mut head = [0u8; 2];
        if first {
            let n = stream.read(&mut head[..1])?;
            if n == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            read_fully(stream, &mut head[1..])?;
        } else {
            read_fully(stream, &mut head)?;
        }
        first = false;
        let fin = head[0] & 0x80 != 0;
        let opcode = head[0] & 0x0F;
        let masked = head[1] & 0x80 != 0;
        let mut len = (head[1] & 0x7F) as u64;
        if len == 126 {
            let mut ext = [0u8; 2];
            read_fully(stream, &mut ext)?;
            len = u16::from_be_bytes(ext) as u64;
        } else if len == 127 {
            let mut ext = [0u8; 8];
            read_fully(stream, &mut ext)?;
            len = u64::from_be_bytes(ext);
        }
        if len as usize > MAX_ENGINE_MESSAGE || message.len() + len as usize > MAX_ENGINE_MESSAGE {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "message too large",
            ));
        }
        let mut mask = [0u8; 4];
        if masked {
            read_fully(stream, &mut mask)?;
        }
        let mut payload = vec![0u8; len as usize];
        read_fully(stream, &mut payload)?;
        if masked {
            for (i, byte) in payload.iter_mut().enumerate() {
                *byte ^= mask[i % 4];
            }
        }
        match opcode {
            0x8 => return Ok(ServerMessage::Close),
            0x9 => return Ok(ServerMessage::Ping(payload)),
            0xA => return Ok(ServerMessage::Other),
            0x0..=0x2 => {
                if opcode != 0 {
                    message_opcode = Some(opcode);
                }
                message.extend_from_slice(&payload);
                if fin {
                    return Ok(match message_opcode {
                        Some(0x1) => ServerMessage::Text(message),
                        _ => ServerMessage::Other,
                    });
                }
            }
            _ => return Ok(ServerMessage::Other),
        }
    }
}

/// `read_exact` that keeps waiting through read timeouts once a frame began.
fn read_fully(stream: &mut TcpStream, buf: &mut [u8]) -> io::Result<()> {
    let mut filled = 0;
    let started = Instant::now();
    while filled < buf.len() {
        match stream.read(&mut buf[filled..]) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => filled += n,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) && started.elapsed() < Duration::from_secs(30) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

mod compact;

#[cfg(test)]
mod tests;
