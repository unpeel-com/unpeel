//! An agent asking the person for one value it cannot get itself: a
//! two-factor code sent to their phone, an SMS code, a CAPTCHA answer
//! (Browser MCP's `browser_request_input`).
//!
//! The agent's waiting call writes a request file beside the takeover
//! request; any paired Controller answers it (`POST /mobile/browser-input`,
//! capability `browser.input`) or declines it
//! (`POST /mobile/browser-input-dismiss`). The answer is written once to a
//! private (0600) file the waiting call consumes and deletes at once. The
//! value is never logged, never put in a reply, and never kept anywhere
//! else; when the agent named a field, Unpeel types it there and the agent
//! is told only that it was entered.

use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use serde_json::{json, Value};

use super::{
    fail, sanitize_takeover_reason, unix_ms, valid_request_id, valid_session_id, Failure,
    REQUEST_MAX_AGE_MS,
};

/// The agent's open request (no value in it, ever).
pub(super) const INPUT_REQUEST_FILE: &str = "browser-input-request.json";
/// The person's answer, until the waiting call consumes it.
pub(super) const INPUT_ANSWER_FILE: &str = "browser-input-answer.json";
/// Longest value a person may send.
const MAX_VALUE_CHARS: usize = 512;

pub const DEFAULT_INPUT_REASON: &str = "The agent needs a value from you.";

/// What the agent asks for; decides the keyboard a Controller shows and
/// whether the value may go back to the agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputKind {
    /// A one-time code (number pad, SMS autofill). Spaces are dropped.
    Code,
    /// Any short text.
    Text,
    /// Masked on screen and never returned to the agent: only typed into
    /// the field the agent named.
    Secret,
}

impl InputKind {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "code" => Some(Self::Code),
            "text" => Some(Self::Text),
            "secret" => Some(Self::Secret),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Code => "code",
            Self::Text => "text",
            Self::Secret => "secret",
        }
    }
}

/// An agent's open request for a value.
#[derive(Debug, Clone, PartialEq)]
pub struct InputRequest {
    pub request_id: String,
    /// Already sanitized.
    pub reason: String,
    pub kind: InputKind,
    pub requested_at_ms: u64,
}

impl InputRequest {
    /// The wire form: `{requestID, reason, kind, requestedAtUnixMs}`.
    pub fn wire(&self) -> Value {
        json!({
            "requestID": self.request_id,
            "reason": self.reason,
            "kind": self.kind.as_str(),
            "requestedAtUnixMs": self.requested_at_ms,
        })
    }
}

/// The open request, if fresh and well formed (an agent can write the file
/// directly, so it is re-validated on every read).
pub(super) fn read_input_record(session_dir: &Path) -> Option<InputRequest> {
    let raw = std::fs::read(session_dir.join(INPUT_REQUEST_FILE)).ok()?;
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
    let kind = InputKind::parse(value.get("kind")?.as_str()?)?;
    let mut reason = sanitize_takeover_reason(value.get("reason")?.as_str()?);
    if reason.is_empty() {
        reason = DEFAULT_INPUT_REASON.to_owned();
    }
    Some(InputRequest {
        request_id: request_id.to_owned(),
        reason,
        kind,
        requested_at_ms: at,
    })
}

pub(super) fn input_wire(session_dir: &Path) -> Option<Value> {
    read_input_record(session_dir).map(|request| request.wire())
}

/// Whether the Session has an open, fresh input request: the agent is
/// waiting on a person, so the Host shows the row as blocked.
pub fn input_request_pending_in(session_dir: &Path) -> bool {
    read_input_record(session_dir).is_some()
}

pub fn open_input_request(session_id: &str) -> Option<InputRequest> {
    if !valid_session_id(session_id) {
        return None;
    }
    read_input_record(&crate::session_host::session_dir(session_id))
}

/// Published as the Session summary's additive `browserInputRequest`
/// (`{requestID, reason, kind, requestedAtUnixMs}`).
pub fn input_request_summary(session_id: &str) -> Option<Value> {
    open_input_request(session_id).map(|request| request.wire())
}

/// Atomically write `bytes` as `name` in `dir`, readable by the owner only.
fn write_private(dir: &Path, name: &str, bytes: &[u8]) -> io::Result<()> {
    let tmp = dir.join(format!(".{name}.{}", uuid::Uuid::new_v4().simple()));
    let result = (|| {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        std::fs::rename(&tmp, dir.join(name))
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// Record an agent's request for a value. Returns the request id, which
/// `take_input_answer` and `clear_input_request` need. Any answer left from
/// an earlier request is discarded.
pub fn write_input_request(session_id: &str, reason: &str, kind: InputKind) -> io::Result<String> {
    if !valid_session_id(session_id) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid session id",
        ));
    }
    write_input_request_in(&crate::session_host::session_dir(session_id), reason, kind)
}

pub(super) fn write_input_request_in(
    dir: &Path,
    reason: &str,
    kind: InputKind,
) -> io::Result<String> {
    let _ = std::fs::remove_file(dir.join(INPUT_ANSWER_FILE));
    let request_id = uuid::Uuid::new_v4().to_string();
    let mut reason = sanitize_takeover_reason(reason);
    if reason.is_empty() {
        reason = DEFAULT_INPUT_REASON.to_owned();
    }
    let body = json!({
        "requestID": request_id,
        "reason": reason,
        "kind": kind.as_str(),
        "requestedAtUnixMs": unix_ms(),
    });
    write_private(dir, INPUT_REQUEST_FILE, &serde_json::to_vec(&body)?)?;
    Ok(request_id)
}

/// Remove the request (and any unconsumed answer) if still this caller's.
pub fn clear_input_request(session_id: &str, request_id: &str) {
    if valid_session_id(session_id) {
        clear_input_request_in(&crate::session_host::session_dir(session_id), request_id);
    }
}

pub(super) fn clear_input_request_in(dir: &Path, request_id: &str) {
    let current = read_input_record(dir).map(|request| request.request_id);
    if current.as_deref() == Some(request_id) || current.is_none() {
        let _ = std::fs::remove_file(dir.join(INPUT_REQUEST_FILE));
    }
    if answer_request_id(dir).as_deref() == Some(request_id) {
        let _ = std::fs::remove_file(dir.join(INPUT_ANSWER_FILE));
    }
}

fn answer_request_id(dir: &Path) -> Option<String> {
    let raw = std::fs::read(dir.join(INPUT_ANSWER_FILE)).ok()?;
    let value: Value = serde_json::from_slice(&raw).ok()?;
    value
        .get("requestID")
        .and_then(Value::as_str)
        .map(str::to_owned)
}

/// The person's answer to `request_id`, consumed: the file is deleted
/// before the value is returned, whatever happens next.
pub fn take_input_answer(session_id: &str, request_id: &str) -> Option<String> {
    if !valid_session_id(session_id) {
        return None;
    }
    take_input_answer_in(&crate::session_host::session_dir(session_id), request_id)
}

pub(super) fn take_input_answer_in(dir: &Path, request_id: &str) -> Option<String> {
    let path = dir.join(INPUT_ANSWER_FILE);
    let raw = std::fs::read(&path).ok()?;
    let value: Value = serde_json::from_slice(&raw).ok()?;
    if value.get("requestID").and_then(Value::as_str) != Some(request_id) {
        return None;
    }
    let _ = std::fs::remove_file(&path);
    value
        .get("value")
        .and_then(Value::as_str)
        .map(str::to_owned)
}

/// Whether the agent's request `request_id` is still open (not answered,
/// declined, or replaced).
pub fn input_request_still_open(session_id: &str, request_id: &str) -> bool {
    valid_session_id(session_id)
        && read_input_record(&crate::session_host::session_dir(session_id))
            .is_some_and(|request| request.request_id == request_id)
}

/// The value as a person sent it, cleaned for its kind; `Err` when it
/// cannot be one.
fn clean_value(kind: InputKind, raw: &str) -> Result<String, Failure> {
    let mut value = raw.trim().to_owned();
    if kind == InputKind::Code {
        value.retain(|c| !c.is_whitespace() && c != '-');
    }
    if value.is_empty() {
        return Err(fail(400, "value is empty"));
    }
    if value.chars().count() > MAX_VALUE_CHARS {
        return Err(fail(400, "value is too long"));
    }
    if value.chars().any(char::is_control) {
        return Err(fail(400, "value has control characters"));
    }
    Ok(value)
}

/// `POST /mobile/browser-input` {sessionID, requestID, value}: answer the
/// agent's open request. The reply never echoes the value.
pub(super) fn answer_in(dir: &Path, request_id: &str, raw: &str) -> Result<Value, Failure> {
    let Some(request) = read_input_record(dir) else {
        return Err(super::fail_code(
            409,
            "no_request",
            "the agent is no longer asking for a value",
        ));
    };
    if request.request_id != request_id {
        return Err(super::fail_code(
            409,
            "stale_request",
            "the agent asked for a different value since",
        ));
    }
    let value = clean_value(request.kind, raw)?;
    let body = json!({ "requestID": request_id, "value": value });
    let bytes = serde_json::to_vec(&body).map_err(|_| fail(500, "could not record the value"))?;
    write_private(dir, INPUT_ANSWER_FILE, &bytes)
        .map_err(|_| fail(500, "could not record the value"))?;
    // Answered: the request stops showing; the waiting call finds the
    // answer before it notices the request is gone.
    let _ = std::fs::remove_file(dir.join(INPUT_REQUEST_FILE));
    Ok(json!({ "accepted": true }))
}

/// `POST /mobile/browser-input-dismiss` {sessionID, requestID?}: a person
/// declined. With a `request_id`, only that request.
pub(super) fn dismiss_in(dir: &Path, request_id: Option<&str>) -> bool {
    let Some(current) = read_input_record(dir) else {
        return false;
    };
    if request_id.is_some_and(|id| id != current.request_id) {
        return false;
    }
    std::fs::remove_file(dir.join(INPUT_REQUEST_FILE)).is_ok()
}
