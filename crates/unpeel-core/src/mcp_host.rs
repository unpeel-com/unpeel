//! Unified Unpeel MCP: `unpeel-host __mcp__` speaks MCP (JSON-RPC 2.0 over
//! stdio) and exposes small capability domains for terminal Sessions,
//! recognized agent occupants, workspace setup, artifacts,
//! and browser automation.
//!
//! The process is spawned by provider CLIs (Claude via `--mcp-config`, Codex via
//! the wrapper's `-c mcp_servers...` overrides) and inherits the session env, so
//! `UNPEEL_SESSION_ID` identifies the calling session without any handshake.
//! Session control goes directly through the per-session control socket
//! (`~/.unpeel/app-sessions/<id>/session.sock`); no running desktop app is
//! required beyond the hosts themselves.

use crate::session_host::{self, HostedSessionManifest, HostedSessionState, SessionHostCommand};
use crate::session_input::sanitize_paste_text;
#[cfg(test)]
use crate::session_input::{encode_bracketed_paste, looks_like_it_contains_a_path};
use crate::state::{current_timestamp_ms, McpGrant, McpRole, McpScope};
#[cfg(test)]
use crate::transcripts::transcript_provider_for_command;
use crate::transcripts::{
    format_transcript_markdown, load_transcript_settings, provider_label_for_command,
    read_transcript_snapshot, transcript_status_hint,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{BufRead, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

pub const MCP_HOST_ARG: &str = "__mcp__";

/// Registration-scoped upper bound on the domains this MCP process may
/// advertise or call. The Session manifest remains the normal grant source;
/// persistent environment-gated registrations use this additional mask so a
/// runtime cannot inherit a domain its config never registered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct McpDomainMask {
    pub sessions: bool,
    pub agents: bool,
    pub workspace: bool,
    pub artifacts: bool,
    pub browser: bool,
    pub computer: bool,
}

impl McpDomainMask {
    pub const ALL: Self = Self {
        sessions: true,
        agents: true,
        workspace: true,
        artifacts: true,
        browser: true,
        computer: false,
    };

    fn allows_tool(self, name: &str) -> bool {
        match name {
            SESSIONS_TOOL => self.sessions,
            AGENTS_TOOL => self.agents,
            WORKSPACE_TOOL => self.workspace,
            ARTIFACTS_TOOL => self.artifacts,
            BROWSER_TOOL => self.browser,
            COMPUTER_TOOL => false,
            name if name.strip_prefix("browser_").is_some_and(is_browser_action) => self.browser,
            "start_session" | "delegate_task" | "delegate_batch" => self.sessions,
            name if legacy_sessions_action(name).is_some() => match legacy_tool_owner(name) {
                Some(LegacyToolOwner::Sessions) => self.sessions,
                Some(LegacyToolOwner::Agents) => self.agents,
                Some(LegacyToolOwner::Workspace) => self.workspace,
                Some(LegacyToolOwner::Artifacts) => self.artifacts,
                None => false,
            },
            _ => false,
        }
    }

    /// The `sessions` domain accepts the former mixed action names only for
    /// cached clients. Keep registration masking aligned with each action's
    /// new owner so a narrow mask cannot regain transcripts/workspace effects
    /// merely by using the compatibility spelling.
    fn allows_sessions_action(self, action: &str) -> bool {
        if action == "help" || SESSIONS_ACTIONS.iter().any(|(name, _)| *name == action) {
            return self.sessions;
        }
        let legacy_name = LEGACY_SESSIONS_ACTIONS
            .iter()
            .find(|(name, _)| *name == action)
            .map(|(_, legacy)| *legacy)
            .or(match action {
                "list_children" => Some("list_children"),
                "report_to_parent" => Some("report_to_parent"),
                _ => None,
            });
        match legacy_name.and_then(legacy_tool_owner) {
            Some(LegacyToolOwner::Sessions) => self.sessions,
            Some(LegacyToolOwner::Agents) => self.agents,
            Some(LegacyToolOwner::Workspace) => self.workspace,
            Some(LegacyToolOwner::Artifacts) => self.artifacts,
            None => self.sessions,
        }
    }
}

const PROTOCOL_VERSION_FALLBACK: &str = "2025-06-18";
pub(crate) const MODERN_PROTOCOL_VERSION: &str = "2026-07-28";
// The unified Unpeel MCP server: one tool per capability domain (`sessions`,
// `agents`, `workspace`, `artifacts`, `browser`), each taking an `action` parameter,
// instead of one server per domain with a dozen tools each. Keeps the
// per-request context cost flat as domains are added; full per-action docs
// load lazily through `action: "help"`.
// Renamed from `unpeel-mcp` 2026-07-25; the old name survives only as pruned
// legacy config entries and the pre-rename config-file names (kept stable so
// restart commands recorded by older sessions keep resolving).
const SERVER_NAME: &str = "unpeel";
const KEY_DELAY_DEFAULT_MS: u64 = 60;
const KEY_DELAY_MAX_MS: u64 = 1_000;
const MAX_KEYS_PER_CALL: usize = 40;
const START_MESSAGE_TIMEOUT_MS: u64 = 20_000;
const START_MESSAGE_POLL_MS: u64 = 100;
const READ_OUTPUT_DEFAULT_TAIL_BYTES: usize = 16 * 1024;
const READ_OUTPUT_MAX_TAIL_BYTES: usize = 256 * 1024;
const READ_SCREEN_MAX_ROWS: u16 = 500;
const READ_TRANSCRIPT_DEFAULT_ENTRIES: usize = 5;
const READ_TRANSCRIPT_MAX_ENTRIES: usize = 100;
const INSPECT_SCREEN_ROWS: u16 = 12;
const INSPECT_LINE_MAX_CHARS: usize = 240;
const WAIT_DEFAULT_TIMEOUT_MS: u64 = 30_000;
const WAIT_MIN_TIMEOUT_MS: u64 = 1_000;
const WAIT_MAX_TIMEOUT_MS: u64 = 120_000;
const WAIT_POLL_INTERVAL_MS: u64 = 250;
/// How much of the final screen a wait_for_text timeout reports back, so the
/// caller can see what the session was actually showing.
const WAIT_TIMEOUT_REPORT_LINES: usize = 12;
#[derive(Debug, Clone, Default, Deserialize)]
struct ActivityStateFile {
    #[serde(default)]
    sessions: HashMap<String, ActivityStateEntry>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub(crate) struct ActivityStateEntry {
    #[serde(default)]
    activity_status: Option<String>,
    #[serde(default)]
    raw_status: Option<String>,
    #[serde(default)]
    unread: bool,
    #[serde(default)]
    completed: bool,
}

pub fn run_stdio() -> Result<(), String> {
    run_stdio_with_domains(McpDomainMask::ALL)
}

/// Execute one tool call in-process for a client that is not an MCP stdio
/// peer — the `unpeel` CLI. Identical to what the stdio server does for
/// `tools/call` under the full registration mask: the same caller identity
/// (`self_session_id`), the same per-call manifest gates, and the same
/// cooperative write policy with its approval prompt. Returns the tool's
/// text result or its error text.
pub fn call_tool(name: &str, arguments: &Value) -> Result<String, String> {
    let params = json!({ "name": name, "arguments": arguments });
    match tools_call_with_domains(&params, McpDomainMask::ALL) {
        Ok(result) => {
            let text = result["content"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|item| item.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("\n");
            if result["isError"].as_bool().unwrap_or(false) {
                Err(text)
            } else {
                Ok(text)
            }
        }
        Err(error) => Err(error["message"]
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| error.to_string())),
    }
}

/// The tool names the unified server exposes, in the order tools/list
/// returns them, for clients that render their own help.
pub fn tool_names() -> Vec<&'static str> {
    vec![
        SESSIONS_TOOL,
        AGENTS_TOOL,
        WORKSPACE_TOOL,
        ARTIFACTS_TOOL,
        BROWSER_TOOL,
    ]
}

/// A `tools/call` handed from the stdio reader to the tool worker.
struct QueuedToolCall {
    message: Value,
    key: String,
    token: crate::mcp_cancel::CancelToken,
}

type ToolCallQueue = (Mutex<VecDeque<QueuedToolCall>>, Condvar);

pub fn run_stdio_with_domains(domains: McpDomainMask) -> Result<(), String> {
    trace(&format!(
        "start self={} pid={}",
        self_session_id().unwrap_or_else(|| "-".into()),
        std::process::id()
    ));

    // Reader/worker split. Tool calls still execute strictly in submission
    // order on one worker thread — pipelined callers depend on that ordering,
    // and one caller's verbs must never race each other — but the reader stays
    // live while a call blocks, so it can answer fast protocol methods and
    // observe `notifications/cancelled` for the queued or in-flight call.
    let queue: Arc<ToolCallQueue> = Arc::new((Mutex::new(VecDeque::new()), Condvar::new()));
    let tokens: Arc<Mutex<HashMap<String, crate::mcp_cancel::CancelToken>>> = Arc::default();
    let shutdown = Arc::new(AtomicBool::new(false));
    let worker = {
        let queue = Arc::clone(&queue);
        let tokens = Arc::clone(&tokens);
        let shutdown = Arc::clone(&shutdown);
        thread::spawn(move || tool_call_worker(&queue, &tokens, &shutdown, domains))
    };

    let stdin = std::io::stdin();
    for line in stdin.lock().lines() {
        let line = line.map_err(|e| format!("Failed to read MCP stdin: {e}"))?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(message) = serde_json::from_str::<Value>(trimmed) else {
            // Without a parseable id there is no valid JSON-RPC error to send.
            trace("dropped unparseable message");
            continue;
        };
        let method = message.get("method").and_then(Value::as_str);
        let has_id = matches!(message.get("id"), Some(id) if !id.is_null());
        if method == Some("notifications/cancelled") && !has_id {
            cancel_inflight_request(&message, &tokens);
            continue;
        }
        if has_id && crate::mcp_tasks_wire::is_tasks_method(method) {
            crate::mcp_tasks_wire::answer_tasks_method(message, Arc::new(write_stdio_value));
            continue;
        }
        if method == Some("tools/call")
            && has_id
            && crate::mcp_tasks_wire::task_mode(&message).is_some()
        {
            crate::mcp_tasks_wire::start_task(message, domains, Arc::new(write_stdio_value));
            continue;
        }
        if method == Some("tools/call") && has_id {
            let key = request_token_key(&message["id"]);
            let token = crate::mcp_cancel::CancelToken::default();
            tokens.lock().unwrap().insert(key.clone(), token.clone());
            let (calls, ready) = &*queue;
            calls.lock().unwrap().push_back(QueuedToolCall {
                message,
                key,
                token,
            });
            ready.notify_one();
            continue;
        }
        if let Some(response) = handle_message_with_domains(&message, domains) {
            write_stdio_response(&response)?;
        }
    }
    // EOF drains the queue exactly like the old sequential loop did: every
    // piped request still runs to completion before exit, nothing is
    // implicitly cancelled.
    trace("stdin closed, draining tool worker");
    shutdown.store(true, Ordering::SeqCst);
    queue.1.notify_one();
    let _ = worker.join();
    trace("tool worker drained, exiting");
    Ok(())
}

fn tool_call_worker(
    queue: &ToolCallQueue,
    tokens: &Mutex<HashMap<String, crate::mcp_cancel::CancelToken>>,
    shutdown: &AtomicBool,
    domains: McpDomainMask,
) {
    let (calls, ready) = queue;
    loop {
        let call = {
            let mut calls = calls.lock().unwrap();
            loop {
                if let Some(call) = calls.pop_front() {
                    break Some(call);
                }
                if shutdown.load(Ordering::SeqCst) {
                    break None;
                }
                calls = ready.wait(calls).unwrap();
            }
        };
        let Some(call) = call else {
            return;
        };
        let response = if call.token.is_cancelled() {
            trace(&format!("skipped cancelled request {}", call.key));
            None
        } else {
            let _guard = crate::mcp_cancel::install(call.token.clone());
            let _progress = crate::mcp_tasks_wire::progress_token(&call.message).map(|token| {
                crate::mcp_progress::install(crate::mcp_tasks_wire::progress_notifier(
                    token,
                    Arc::new(write_stdio_value),
                ))
            });
            handle_message_with_domains(&call.message, domains)
        };
        tokens.lock().unwrap().remove(&call.key);
        if call.token.is_cancelled() {
            // Per spec, a cancelled request gets no response.
            trace(&format!(
                "dropped response for cancelled request {}",
                call.key
            ));
            continue;
        }
        if let Some(response) = response {
            if let Err(error) = write_stdio_response(&response) {
                trace(&error);
                return;
            }
        }
    }
}

fn cancel_inflight_request(
    message: &Value,
    tokens: &Mutex<HashMap<String, crate::mcp_cancel::CancelToken>>,
) {
    let Some(request_id) = message
        .get("params")
        .and_then(|params| params.get("requestId"))
    else {
        trace("notifications/cancelled without params.requestId ignored");
        return;
    };
    let key = request_token_key(request_id);
    match tokens.lock().unwrap().get(&key) {
        Some(token) => {
            token.cancel();
            trace(&format!("cancelled in-flight request {key}"));
        }
        // Already finished (or never seen) — the spec says to ignore.
        None => trace(&format!("cancel for unknown request {key} ignored")),
    }
}

/// Registry key for a JSON-RPC id. Serialization keeps numeric and string ids
/// distinct (`2` vs `"2"`).
fn request_token_key(id: &Value) -> String {
    serde_json::to_string(id).unwrap_or_default()
}

/// [`write_stdio_response`] for callers that can only log a failure.
fn write_stdio_value(message: &Value) {
    if let Err(error) = write_stdio_response(message) {
        trace(&error);
    }
}

fn write_stdio_response(response: &Value) -> Result<(), String> {
    let body = serde_json::to_string(response)
        .map_err(|e| format!("Failed to encode MCP response: {e}"))?;
    let stdout = std::io::stdout();
    // One lock scope per line keeps reader- and worker-written responses from
    // interleaving.
    let mut out = stdout.lock();
    out.write_all(body.as_bytes())
        .and_then(|_| out.write_all(b"\n"))
        .and_then(|_| out.flush())
        .map_err(|e| format!("Failed to write MCP response: {e}"))
}

#[cfg(test)]
fn handle_message(message: &Value) -> Option<Value> {
    handle_message_with_domains(message, McpDomainMask::ALL)
}

pub(crate) fn handle_message_with_domains(
    message: &Value,
    domains: McpDomainMask,
) -> Option<Value> {
    let method = message.get("method").and_then(Value::as_str)?;
    let id = match message.get("id") {
        Some(id) if !id.is_null() => id.clone(),
        // Notifications (initialized, cancelled, ...) need no reply.
        _ => return None,
    };
    let params = message.get("params").cloned().unwrap_or(Value::Null);
    let modern = request_uses_modern_meta(&params) || method == "server/discover";

    if modern {
        if let Err(error) = validate_modern_request_meta(&params) {
            return Some(json!({ "jsonrpc": "2.0", "id": id, "error": error }));
        }
    }

    let outcome = match method {
        "initialize" if !modern => Ok(initialize_result(&params)),
        "server/discover" => Ok(discover_result()),
        "ping" => Ok(json!({})),
        "tools/list" => {
            let mut result = json!({ "tools": tool_definitions_with_domains(domains) });
            if modern {
                result["ttlMs"] = json!(0);
                result["cacheScope"] = json!("private");
            }
            Ok(result)
        }
        "tools/call" => tools_call_with_domains(&params, domains),
        _ => Err(json!({
            "code": -32601,
            "message": format!("Method not found: {method}"),
        })),
    };

    Some(match outcome {
        Ok(result) => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": if modern { modern_result_for_server(result, SERVER_NAME) } else { result },
        }),
        Err(error) => json!({ "jsonrpc": "2.0", "id": id, "error": error }),
    })
}

pub(crate) fn request_uses_modern_meta(params: &Value) -> bool {
    params
        .get("_meta")
        .and_then(Value::as_object)
        .is_some_and(|meta| {
            meta.contains_key("io.modelcontextprotocol/protocolVersion")
                || meta.contains_key("io.modelcontextprotocol/clientCapabilities")
                || meta.contains_key("io.modelcontextprotocol/clientInfo")
        })
}

pub(crate) fn validate_modern_request_meta(params: &Value) -> Result<(), Value> {
    let meta = params
        .get("_meta")
        .and_then(Value::as_object)
        .ok_or_else(|| {
            json!({
                "code": -32602,
                "message": "Modern MCP requests require params._meta",
            })
        })?;
    let version = meta
        .get("io.modelcontextprotocol/protocolVersion")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            json!({
                "code": -32602,
                "message": "Missing io.modelcontextprotocol/protocolVersion in params._meta",
            })
        })?;
    if version != MODERN_PROTOCOL_VERSION {
        return Err(json!({
            "code": -32022,
            "message": "Unsupported protocol version",
            "data": {
                "supported": [MODERN_PROTOCOL_VERSION],
                "requested": version,
            }
        }));
    }
    if !meta
        .get("io.modelcontextprotocol/clientCapabilities")
        .is_some_and(Value::is_object)
    {
        return Err(json!({
            "code": -32602,
            "message": "Missing io.modelcontextprotocol/clientCapabilities object in params._meta",
        }));
    }
    if meta
        .get("io.modelcontextprotocol/clientInfo")
        .is_some_and(|value| !value.is_object())
    {
        return Err(json!({
            "code": -32602,
            "message": "io.modelcontextprotocol/clientInfo must be an object",
        }));
    }
    Ok(())
}

fn server_info_meta(server_name: &str) -> Value {
    json!({
        "io.modelcontextprotocol/serverInfo": {
            "name": server_name,
            "version": env!("CARGO_PKG_VERSION"),
        }
    })
}

pub(crate) fn modern_result_for_server(mut result: Value, server_name: &str) -> Value {
    let Some(object) = result.as_object_mut() else {
        return json!({
            "resultType": "complete",
            "value": result,
            "_meta": server_info_meta(server_name),
        });
    };
    object
        .entry("resultType")
        .or_insert_with(|| json!("complete"));
    let meta = object.entry("_meta").or_insert_with(|| json!({}));
    if let Some(meta) = meta.as_object_mut() {
        meta.entry("io.modelcontextprotocol/serverInfo")
            .or_insert_with(|| {
                server_info_meta(server_name)["io.modelcontextprotocol/serverInfo"].clone()
            });
    }
    result
}

fn discover_result() -> Value {
    let initialized = initialize_result(&Value::Null);
    json!({
        "supportedVersions": [MODERN_PROTOCOL_VERSION],
        "capabilities": {
            "tools": {},
            "extensions": { (crate::mcp_tasks::TASKS_EXTENSION): {} },
        },
        "_meta": server_info_meta(SERVER_NAME),
        "instructions": initialized["instructions"],
        "ttlMs": 0,
        "cacheScope": "private",
    })
}

fn initialize_result(params: &Value) -> Value {
    let protocol_version = params
        .get("protocolVersion")
        .and_then(Value::as_str)
        .unwrap_or(PROTOCOL_VERSION_FALLBACK);
    json!({
        "protocolVersion": protocol_version,
        "capabilities": {
            "tools": {},
            // 2025-11-25 tasks: a long call (request_takeover) can run as a
            // task the client polls instead of one blocking request.
            "tasks": {
                "list": {},
                "cancel": {},
                "requests": { "tools": { "call": {} } },
            },
        },
        "serverInfo": {
            "name": SERVER_NAME,
            "version": env!("CARGO_PKG_VERSION"),
        },
        "instructions": "Unpeel capabilities for this session, one tool per domain; every tool \
    takes an 'action' plus parameters, and {\"action\":\"help\"} returns full per-action docs \
    (add help_for for one action). \
    'sessions' inspects and controls terminal containers (shells or agents); use \
    'agents' for recognized runtime occupants, transcripts, and activity waits. Agent actions \
    return occurrence-bound agent_ref values: reuse them so a replacement process cannot be \
    mistaken for the same agent. Reading is \
    open: any session can read any other. Writing (send_text/send_keys) follows the user's \
    app-wide policy for every other session; by default the first write to each target asks \
    for approval — the call blocks (up to ~2 minutes) on an \
    in-session prompt, and an approved pair is remembered. Do not retry in a loop if declined. \
    You can never write into your own session. Creating and closing sessions stays with the \
    user unless they granted your session the Create & remove role; then sessions create/close \
    work, and close only removes sessions you created. Sidebar groups are organizational only. \
    Preferred terminal flow: sessions list → inspect → small reads. After writing to an agent, \
    use agents wait with status 'idle' (also matches 'done'), or sessions wait_for_text for a \
    specific terminal result. Spatial words from the user such as left, right, above, below, or \
    next to me are relative to your own pane: call sessions current to resolve its direct \
    neighbors, then use sessions read_screen on the returned Session id. Use \
    sessions report for a structured terminal message. 'workspace' owns presets and \
    worktrees; 'artifacts' publishes review artifacts (images, videos, 3D models, documents) to the session's \
    Artifacts panel. \
    'browser' (when present) operates a real browser isolated to this session (own profile and \
    window, closed with the session). Core loop: open a URL, snapshot for element refs like \
    @e1, act by ref (click/fill), re-snapshot after navigation or DOM changes — refs go stale. \
    Prefer refs over CSS selectors. Use wait after actions that trigger loads; screenshot saves \
    into this session's artifact folder and returns the file path; check console when a page \
    misbehaves; call {\"action\":\"context\"} if browser tools seem unavailable. Do not paste \
    cookies, tokens, passwords, or downloaded private files into the conversation unless the \
    user explicitly asks.",
    })
}

fn tools_call_with_domains(params: &Value, domains: McpDomainMask) -> Result<Value, Value> {
    let name = params.get("name").and_then(Value::as_str).ok_or(json!({
        "code": -32602,
        "message": "tools/call requires a string 'name'",
    }))?;
    let arguments = params.get("arguments").cloned().unwrap_or(json!({}));

    // Gating happens per domain inside run_tool: sessions and browser have
    // different access models, and help/context actions must stay reachable
    // so an agent can discover *why* a domain is refusing.
    let action_mask_allows = if name == SESSIONS_TOOL {
        arguments
            .get("action")
            .and_then(Value::as_str)
            .map(|action| domains.allows_sessions_action(action.trim()))
            // Let the normal dispatcher return its useful missing-action
            // diagnostic when the Sessions domain itself is enabled.
            .unwrap_or(domains.sessions)
    } else {
        true
    };
    let outcome = if domains.allows_tool(name) && action_mask_allows {
        run_tool(name, &arguments)
    } else {
        Err(format!(
            "The '{name}' tool is not enabled for this MCP registration."
        ))
    };

    match outcome {
        Ok(text) => {
            trace(&format!("tool={name} ok"));
            Ok(json!({
                "content": [{ "type": "text", "text": text }],
                "isError": false,
            }))
        }
        Err(error) => {
            trace(&format!("tool={name} error={error}"));
            Ok(json!({
                "content": [{ "type": "text", "text": error }],
                "isError": true,
            }))
        }
    }
}

fn run_tool(name: &str, arguments: &Value) -> Result<String, String> {
    match name {
        SESSIONS_TOOL => {
            let action = required_action(arguments, sessions_action_names())?;
            run_sessions_action(&action, arguments)
        }
        AGENTS_TOOL => {
            let action = required_action(arguments, agents_action_names())?;
            run_agents_action(&action, arguments)
        }
        WORKSPACE_TOOL => {
            let action = required_action(arguments, workspace_action_names())?;
            run_workspace_action(&action, arguments)
        }
        ARTIFACTS_TOOL => {
            let action = required_action(arguments, artifacts_action_names())?;
            run_artifacts_action(&action, arguments)
        }
        BROWSER_TOOL => {
            let action = required_action(arguments, browser_action_names())?;
            run_browser_action(&action, arguments)
        }
        COMPUTER_TOOL => {
            Err("Unpeel computer use has been retired. Configure desktop tools in your agent or environment.".into())
        }
        APPS_TOOL | SKILLS_TOOL => {
            Err("Unpeel Apps and skills have been removed. Use sessions and workspace instead.".into())
        }
        // Legacy per-capability tool names: stale clients from before the
        // unified surface (a live session whose CLI reconnects its MCP server
        // onto an updated binary) keep working, unadvertised.
        name if name.strip_prefix("browser_").is_some_and(is_browser_action) => {
            run_browser_action(name.strip_prefix("browser_").unwrap(), arguments)
        }
        // Session creation is a user-only action in Unpeel — agents never spawn
        // sessions. These tools are no longer advertised; refuse them explicitly
        // in case a stale client still calls one.
        "start_session" | "delegate_task" | "delegate_batch" => Err(creation_disabled_message()),
        name if legacy_sessions_action(name).is_some() => {
            sessions_gate()?;
            run_sessions_tool(name, arguments)
        }
        _ => Err(format!(
            "Unknown tool: {name}. This server exposes one tool per domain ('agents', \
'sessions', 'workspace', 'artifacts', 'browser') taking an 'action' parameter; call \
{{\"action\":\"help\"}} on a tool for docs."
        )),
    }
}

const SESSIONS_TOOL: &str = "sessions";
const AGENTS_TOOL: &str = "agents";
const WORKSPACE_TOOL: &str = "workspace";
const ARTIFACTS_TOOL: &str = "artifacts";
const BROWSER_TOOL: &str = "browser";
const COMPUTER_TOOL: &str = "computer";
const APPS_TOOL: &str = "apps";
const SKILLS_TOOL: &str = "skills";

/// Compatibility table for the original all-in-one Sessions surface. These
/// spellings remain decode-only so a live agent with a cached schema keeps
/// working; newly advertised tools use the domain-specific tables below.
const LEGACY_SESSIONS_ACTIONS: &[(&str, &str)] = &[
    ("current", "get_current_session"),
    ("list", "list_sessions"),
    ("inspect", "inspect_session"),
    ("read_screen", "read_screen"),
    ("read_output", "read_output"),
    ("read_transcript", "read_transcript"),
    ("wait_for_text", "wait_for_text"),
    ("wait_for_status", "wait_for_status"),
    ("send_text", "send_text"),
    ("send_keys", "send_keys"),
    ("list_group", "list_group"),
    ("report_to_group", "report_to_group"),
    ("add_to_gallery", "add_to_gallery"),
    ("list_presets", "list_presets"),
    ("create_worktree", "create_worktree"),
    ("list_worktrees", "list_worktrees"),
    ("close", "close_session"),
];

const SESSIONS_ACTIONS: &[(&str, &str)] = &[
    ("current", "get_current_session"),
    ("list", "list_sessions"),
    ("inspect", "inspect_session"),
    ("read_screen", "read_screen"),
    ("read_output", "read_output"),
    ("wait_for_text", "wait_for_text"),
    ("send_text", "send_text"),
    ("send_keys", "send_keys"),
    ("report", "report_to_group"),
    ("create", "create_session"),
    ("close", "close_session"),
    ("schedule", "schedule_message"),
    ("schedules", "list_schedules"),
    ("unschedule", "remove_schedule"),
];

const AGENTS_ACTIONS: &[(&str, &str)] = &[
    ("list", "list_sessions"),
    ("get", "inspect_session"),
    ("read_transcript", "read_transcript"),
    ("wait", "wait_for_status"),
];

const WORKSPACE_ACTIONS: &[(&str, &str)] = &[
    ("list_presets", "list_presets"),
    ("create_worktree", "create_worktree"),
    ("list_worktrees", "list_worktrees"),
];

const ARTIFACTS_ACTIONS: &[(&str, &str)] = &[("add_to_gallery", "add_to_gallery")];

const BROWSER_ACTIONS: &[&str] = &[
    "open",
    "snapshot",
    "click",
    "fill",
    "type",
    "press",
    "get",
    "screenshot",
    "wait",
    "scroll",
    "console",
    "request_takeover",
    "request_input",
    "close",
    "context",
];

fn sessions_action_names() -> Vec<&'static str> {
    let mut names: Vec<&'static str> = SESSIONS_ACTIONS.iter().map(|(action, _)| *action).collect();
    names.push("help");
    names
}

fn agents_action_names() -> Vec<&'static str> {
    let mut names: Vec<&'static str> = AGENTS_ACTIONS.iter().map(|(action, _)| *action).collect();
    names.push("help");
    names
}

fn workspace_action_names() -> Vec<&'static str> {
    let mut names: Vec<&'static str> = WORKSPACE_ACTIONS
        .iter()
        .map(|(action, _)| *action)
        .collect();
    names.push("help");
    names
}

fn artifacts_action_names() -> Vec<&'static str> {
    let mut names: Vec<&'static str> = ARTIFACTS_ACTIONS
        .iter()
        .map(|(action, _)| *action)
        .collect();
    names.push("help");
    names
}

fn browser_action_names() -> Vec<&'static str> {
    let mut names: Vec<&'static str> = BROWSER_ACTIONS.to_vec();
    names.push("help");
    names
}

fn is_browser_action(action: &str) -> bool {
    BROWSER_ACTIONS.contains(&action)
}

fn legacy_sessions_action(legacy_name: &str) -> Option<&'static str> {
    SESSIONS_ACTIONS
        .iter()
        .find(|(_, legacy)| *legacy == legacy_name)
        .map(|(action, _)| *action)
        .or_else(|| {
            LEGACY_SESSIONS_ACTIONS
                .iter()
                .find(|(_, legacy)| *legacy == legacy_name)
                .map(|(action, _)| *action)
        })
        .or(match legacy_name {
            // Decode-only compatibility for live sessions whose provider
            // cached the pre-group tool names. No lineage is consulted.
            "list_children" => Some("list_group"),
            "report_to_parent" => Some("report_to_group"),
            _ => None,
        })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LegacyToolOwner {
    Sessions,
    Agents,
    Workspace,
    Artifacts,
}

fn legacy_tool_owner(legacy_name: &str) -> Option<LegacyToolOwner> {
    match legacy_sessions_action(legacy_name)? {
        "read_transcript" | "wait_for_status" => Some(LegacyToolOwner::Agents),
        "list_presets" | "create_worktree" | "list_worktrees" => Some(LegacyToolOwner::Workspace),
        "add_to_gallery" => Some(LegacyToolOwner::Artifacts),
        _ => Some(LegacyToolOwner::Sessions),
    }
}

fn required_action(arguments: &Value, valid: Vec<&'static str>) -> Result<String, String> {
    match arguments.get("action").and_then(Value::as_str) {
        Some(action) if !action.trim().is_empty() => Ok(action.trim().to_string()),
        _ => Err(format!(
            "Missing required parameter: action (one of: {}).",
            valid.join(", ")
        )),
    }
}

fn run_sessions_action(action: &str, arguments: &Value) -> Result<String, String> {
    if action == "help" {
        return Ok(sessions_help(optional_trimmed_str(arguments, "help_for")));
    }
    let normalized = match action {
        "list_children" => "list_group",
        "report_to_parent" => "report_to_group",
        _ => action,
    };
    let mapped = SESSIONS_ACTIONS
        .iter()
        .find(|(name, _)| *name == normalized)
        // Decode-only compatibility for the former mixed Sessions contract.
        .or_else(|| {
            LEGACY_SESSIONS_ACTIONS
                .iter()
                .find(|(name, _)| *name == normalized)
        });
    let Some((_, legacy)) = mapped else {
        return Err(format!(
            "Unknown sessions action: {action}. Valid actions: {}. Call {{\"action\":\"help\"}} \
for per-action docs.",
            sessions_action_names().join(", ")
        ));
    };
    sessions_gate()?;
    run_sessions_tool(legacy, arguments)
}

fn run_agents_action(action: &str, arguments: &Value) -> Result<String, String> {
    if action == "help" {
        return Ok(mapped_action_help(
            AGENTS_TOOL,
            AGENTS_ACTIONS,
            optional_trimmed_str(arguments, "help_for"),
        ));
    }
    sessions_gate()?;
    match action {
        "list" => tool_list_agents(arguments),
        "get" => tool_get_agent(arguments),
        "read_transcript" => tool_read_agent_transcript(arguments),
        "wait" => tool_wait_for_agent(arguments),
        _ => {
            let Some((_, legacy)) = AGENTS_ACTIONS.iter().find(|(name, _)| *name == action) else {
                return Err(format!(
                    "Unknown agents action: {action}. Valid actions: {}. Call \
{{\"action\":\"help\"}} for per-action docs.",
                    agents_action_names().join(", ")
                ));
            };
            run_sessions_tool(legacy, arguments)
        }
    }
}

fn run_workspace_action(action: &str, arguments: &Value) -> Result<String, String> {
    if action == "help" {
        return Ok(mapped_action_help(
            WORKSPACE_TOOL,
            WORKSPACE_ACTIONS,
            optional_trimmed_str(arguments, "help_for"),
        ));
    }
    let Some((_, legacy)) = WORKSPACE_ACTIONS.iter().find(|(name, _)| *name == action) else {
        return Err(format!(
            "Unknown workspace action: {action}. Valid actions: {}. Call \
{{\"action\":\"help\"}} for per-action docs.",
            workspace_action_names().join(", ")
        ));
    };
    sessions_gate()?;
    run_sessions_tool(legacy, arguments)
}

fn run_artifacts_action(action: &str, arguments: &Value) -> Result<String, String> {
    if action == "help" {
        return Ok(mapped_action_help(
            ARTIFACTS_TOOL,
            ARTIFACTS_ACTIONS,
            optional_trimmed_str(arguments, "help_for"),
        ));
    }
    let Some((_, legacy)) = ARTIFACTS_ACTIONS.iter().find(|(name, _)| *name == action) else {
        return Err(format!(
            "Unknown artifacts action: {action}. Valid actions: {}. Call \
{{\"action\":\"help\"}} for per-action docs.",
            artifacts_action_names().join(", ")
        ));
    };
    sessions_gate()?;
    run_sessions_tool(legacy, arguments)
}

fn run_browser_action(action: &str, arguments: &Value) -> Result<String, String> {
    match action {
        "help" => Ok(browser_help(optional_trimmed_str(arguments, "help_for"))),
        // Context stays reachable regardless of access state so an agent can
        // discover *why* the browser tools are refusing.
        "context" => crate::browser_mcp::tool_browser_context(),
        action if is_browser_action(action) => {
            if let Some(reason) = crate::browser_mcp::caller_refusal_reason() {
                return Err(reason);
            }
            if let Some(manifest) = caller_manifest() {
                if !manifest.browser_mcp_enabled() {
                    return Err(
                        "Browser tools were not enabled when this terminal was configured. They \
apply after Browser access is turned on and the terminal is reloaded or resumed."
                            .into(),
                    );
                }
            }
            crate::browser_mcp::run_tool(&format!("browser_{action}"), arguments)
        }
        _ => Err(format!(
            "Unknown browser action: {action}. Valid actions: {}. Call {{\"action\":\"help\"}} \
for per-action docs.",
            browser_action_names().join(", ")
        )),
    }
}

/// The per-call sessions-domain gate: the shared caller checks plus the
/// launch-time domain grant. A session launched with the Sessions MCP disabled
/// can still reach this server through the unified config (injected when any
/// domain is enabled) or manual registration, so the manifest grant is
/// enforced here.
fn sessions_gate() -> Result<(), String> {
    if let Some(reason) = caller_refusal_reason() {
        return Err(reason);
    }
    if let Some(manifest) = caller_manifest() {
        if !manifest.sessions_mcp_enabled() {
            return Err(
                "Sessions tools were not enabled when this terminal was configured. They apply \
after Sessions MCP is enabled and the terminal is reloaded or resumed."
                    .into(),
            );
        }
    }
    Ok(())
}

fn run_sessions_tool(name: &str, arguments: &Value) -> Result<String, String> {
    match name {
        "get_current_session" => tool_get_current_session(arguments),
        "list_sessions" => tool_list_sessions(arguments),
        "inspect_session" => tool_inspect_session(arguments),
        "read_screen" => tool_read_screen(arguments),
        "read_output" => tool_read_output(arguments),
        "read_transcript" => tool_read_transcript(arguments),
        "wait_for_text" => tool_wait_for_text(arguments),
        "wait_for_status" => tool_wait_for_status(arguments),
        "send_text" => tool_send_text(arguments),
        "send_keys" => tool_send_keys(arguments),
        "list_group" | "list_children" => tool_list_group(arguments),
        "report_to_group" | "report_to_parent" => tool_report(arguments),
        "add_to_gallery" => tool_add_to_gallery(arguments),
        "list_presets" => tool_list_presets(arguments),
        "create_worktree" => tool_create_worktree(arguments),
        "list_worktrees" => tool_list_worktrees(arguments),
        "create_session" => tool_create_session(arguments),
        "close_session" => tool_close_session(arguments),
        "schedule_message" => tool_schedule_message(arguments),
        "list_schedules" => tool_list_schedules(arguments),
        "remove_schedule" => tool_remove_schedule(arguments),
        _ => Err(format!("Unknown tool: {name}")),
    }
}

/// Whether Settings ▸ Agent access allows sessions to create worktrees.
/// Parsed leniently from the app-state JSON (absent/malformed → false).
fn worktree_access_enabled(state: &Value) -> bool {
    state
        .get("mcp_worktree_access")
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

fn require_worktree_access() -> Result<(), String> {
    let path = crate::app_paths::unpeel_home().join("app-state.json");
    let state = std::fs::read(&path)
        .ok()
        .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
        .unwrap_or(Value::Null);
    if worktree_access_enabled(&state) {
        Ok(())
    } else {
        Err(
            "Creating worktrees from sessions is disabled. The user can enable it in \
Settings ▸ Agent access (\"Let sessions create worktrees\")."
                .into(),
        )
    }
}

/// Create (or adopt) an Unpeel-managed worktree of a project and register it
/// as a child project without launching a session. Users launch sessions from
/// the resulting child project after the worktree exists.
fn tool_create_worktree(args: &Value) -> Result<String, String> {
    require_worktree_access()?;
    let branch = required_str(args, "branch")?;
    let project_id = resolve_project_id(args)?;
    let mut payload = json!({
        "project_id": project_id,
        "branch": branch,
    });
    if let Some(name) = optional_trimmed_str(args, "name") {
        payload["name"] = json!(name);
    }
    if let Some(base_ref) = optional_trimmed_str(args, "base_ref") {
        payload["base_ref"] = json!(base_ref);
    }
    let response = app_request("/mcp/create-worktree", &payload)?;
    let path = response
        .get("path")
        .and_then(Value::as_str)
        .unwrap_or("(unknown path)");
    let child_project = response
        .get("project_id")
        .and_then(Value::as_str)
        .unwrap_or("(unknown)");
    let adopted = response.get("adopted").and_then(Value::as_bool) == Some(true);
    let mut message = format!(
        "{} worktree for branch '{branch}' at {path} (child project {child_project}).",
        if adopted {
            "Adopted existing"
        } else {
            "Created"
        }
    );
    message.push_str(
        " The user can launch sessions into it from the sidebar; you can point shell \
commands at the path.",
    );
    Ok(message)
}

/// List a project's Unpeel-managed worktree child projects.
fn tool_list_worktrees(args: &Value) -> Result<String, String> {
    require_worktree_access()?;
    let project_id = resolve_project_id(args)?;
    let response = app_request("/mcp/list-worktrees", &json!({ "project_id": project_id }))?;
    serde_json::to_string_pretty(&response)
        .map_err(|e| format!("Failed to render worktree list: {e}"))
}

/// The MCP security state read from `app-state.json`: the project records and
/// the per-session access overrides. The file is the source of truth shared
/// by all instances and reflects role/reach changes immediately.
struct McpSecurity {
    /// Per-session access overrides. Sessions absent from this map use
    /// `default_grant`.
    grants: HashMap<String, McpGrant>,
    /// The app-wide default grant for sessions without an explicit override.
    default_grant: McpGrant,
    /// App-wide policy for every write to another session: ask (default),
    /// deny, or allow. The persisted key keeps its historical `nonchild` name.
    write_access: crate::state::McpNonChildWriteAccess,
    /// User-approved write pairs, caller id → approved target ids.
    /// Written by the native app when the user answers the approval prompt.
    write_approvals: HashMap<String, Vec<String>>,
}

/// Read the security state leniently from the persisted app state. Each field
/// is extracted independently from the parsed JSON so a malformed override map
/// can never wipe the project list. An unparseable grant entry is dropped,
/// which falls back to the default grant rather than erroring.
fn load_security() -> McpSecurity {
    let path = crate::app_paths::unpeel_home().join("app-state.json");
    let value = std::fs::read(&path)
        .ok()
        .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
        .unwrap_or(Value::Null);
    let grants = value
        .get("mcp_orchestrators")
        .and_then(Value::as_object)
        .map(|map| {
            map.iter()
                .filter_map(|(id, raw)| {
                    let grant = serde_json::from_value::<McpGrant>(raw.clone()).ok()?;
                    Some((id.clone(), grant))
                })
                .collect()
        })
        .unwrap_or_default();
    let default_grant = value
        .get("mcp_default_access")
        .and_then(|raw| serde_json::from_value::<McpGrant>(raw.clone()).ok())
        .unwrap_or_default();
    let write_access = value
        .get("mcp_nonchild_write_access")
        .and_then(Value::as_str)
        .map(crate::state::McpNonChildWriteAccess::from_state_str)
        .unwrap_or_default();
    let write_approvals = value
        .get("mcp_write_approvals")
        .cloned()
        .and_then(|raw| serde_json::from_value::<HashMap<String, Vec<String>>>(raw).ok())
        .unwrap_or_default();
    McpSecurity {
        grants,
        default_grant,
        write_access,
        write_approvals,
    }
}

pub(crate) fn load_activity_state() -> HashMap<String, ActivityStateEntry> {
    std::fs::read_to_string(crate::app_paths::activity_state_path())
        .ok()
        .and_then(|raw| serde_json::from_str::<ActivityStateFile>(&raw).ok())
        .map(|file| file.sessions)
        .unwrap_or_default()
}

fn activity_entry_for<'a>(
    activity: &'a HashMap<String, ActivityStateEntry>,
    session_id: &str,
) -> Option<&'a ActivityStateEntry> {
    activity.get(session_id)
}

pub(crate) fn activity_status_for_manifest(
    activity: &HashMap<String, ActivityStateEntry>,
    manifest: &HostedSessionManifest,
) -> String {
    activity_entry_for(activity, &manifest.session.id)
        .and_then(|entry| entry.activity_status.as_deref())
        .filter(|status| valid_activity_status(status))
        .map(str::to_string)
        .unwrap_or_else(|| match manifest.state {
            HostedSessionState::Running => "idle".to_string(),
            HostedSessionState::Exited => "exited".to_string(),
        })
}

/// Whether the session's `current` activity status satisfies a `wait_for_status`
/// target. Exact match, plus one equivalence: **`done` and `idle` are the same
/// underlying settled state** — a session that finishes a turn is internally
/// idle, and the app reports it as `done` only while it's *unread* (settled
/// while the user isn't looking at it). A waiting agent can't control the
/// user's UI focus, so waiting for the "wrong" label would hang until timeout.
/// Treating them as one "the turn finished" target is what an agent driving a
/// session actually means.
fn status_matches(current: &str, desired: &str) -> bool {
    if current == desired {
        return true;
    }
    matches!((current, desired), ("done", "idle") | ("idle", "done"))
}

fn valid_activity_status(status: &str) -> bool {
    matches!(
        status,
        "starting" | "working" | "blocked" | "done" | "idle" | "exited" | "unknown"
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SessionWriteAccess {
    SelfDenied,
    Allowed,
    ApprovalRequired,
    Denied,
}

impl SessionWriteAccess {
    fn as_str(self) -> &'static str {
        match self {
            SessionWriteAccess::SelfDenied => "self",
            SessionWriteAccess::Allowed => "allowed",
            SessionWriteAccess::ApprovalRequired => "approval_required",
            SessionWriteAccess::Denied => "denied",
        }
    }
}

impl McpSecurity {
    /// The full grant (role + reach) the given caller is evaluated against. An
    /// unknown caller has no access (`Off`); a known caller absent from the
    /// override map gets the app-wide default grant.
    fn effective_grant(&self, caller: Option<&HostedSessionManifest>) -> McpGrant {
        match caller {
            None => McpGrant {
                role: McpRole::Off,
                reach: McpScope::Project,
            },
            Some(manifest) => self
                .grants
                .get(&manifest.session.id)
                .copied()
                .unwrap_or(self.default_grant),
        }
    }

    /// The capability role the given caller is evaluated against.
    fn effective_role(&self, caller: Option<&HostedSessionManifest>) -> McpRole {
        self.effective_grant(caller).role
    }

    /// Whether the caller may SEE and READ `target`. Reading is open across
    /// ALL sessions (2026-07-16 model change — visibility used to stop at the
    /// caller's project tree): any enabled caller reads everything. An unknown
    /// caller or one whose access is internally Off still sees nothing.
    fn permits_manifest(
        &self,
        caller: Option<&HostedSessionManifest>,
        target: &HostedSessionManifest,
    ) -> bool {
        let _ = target;
        caller.is_some() && self.effective_role(caller) != McpRole::Off
    }

    /// Whether the user already approved `caller` writing into `target`
    /// (the remembered answer to a previous approval prompt).
    fn write_pair_approved(&self, caller_id: &str, target_id: &str) -> bool {
        self.write_approvals
            .get(caller_id)
            .map(|targets| targets.iter().any(|id| id == target_id))
            .unwrap_or(false)
    }

    /// Resolve the live write policy for one explicit caller→target pair.
    /// Sidebar group membership is intentionally absent: groups organize the
    /// UI and never confer authority.
    fn session_write_access(&self, caller_id: &str, target_id: &str) -> SessionWriteAccess {
        if caller_id == target_id {
            return SessionWriteAccess::SelfDenied;
        }
        use crate::state::McpNonChildWriteAccess as WritePolicy;
        // A Write or Create & remove role (sidebar ▸ Agent access) answers
        // the Ask prompt up front; Never allow stays the master disable.
        let role = self
            .grants
            .get(caller_id)
            .copied()
            .unwrap_or(self.default_grant)
            .role;
        match self.write_access {
            WritePolicy::Allow => SessionWriteAccess::Allowed,
            WritePolicy::Deny => SessionWriteAccess::Denied,
            WritePolicy::Ask if role.writes_without_asking() => SessionWriteAccess::Allowed,
            WritePolicy::Ask if self.write_pair_approved(caller_id, target_id) => {
                SessionWriteAccess::Allowed
            }
            WritePolicy::Ask => SessionWriteAccess::ApprovalRequired,
        }
    }

    /// The non-interactive answer for a write the caller set up earlier
    /// (a schedule's delivery): the live policy with no prompt, so an Ask
    /// without a remembered approval is "no", and a caller whose Agent
    /// access is Off writes nothing.
    fn write_allowed_without_prompt(&self, caller_id: &str, target_id: &str) -> bool {
        let role = self
            .grants
            .get(caller_id)
            .copied()
            .unwrap_or(self.default_grant)
            .role;
        role != McpRole::Off
            && self.session_write_access(caller_id, target_id) == SessionWriteAccess::Allowed
    }
}

/// Whether `caller_id` may write into `target_id` right now under the
/// app-wide write policy, WITHOUT prompting (Ask without a remembered
/// approval answers false). Callable outside the MCP process — the Host's
/// schedule runner re-checks a cross-session schedule with it at delivery.
pub fn session_write_allowed_without_prompt(caller_id: &str, target_id: &str) -> bool {
    load_security().write_allowed_without_prompt(caller_id, target_id)
}

fn known_project_ids() -> HashSet<String> {
    let path = crate::app_paths::unpeel_home().join("app-state.json");
    std::fs::read(&path)
        .ok()
        .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
        .and_then(|value| value.get("projects").cloned())
        .and_then(|projects| projects.as_array().cloned())
        .map(|projects| {
            projects
                .into_iter()
                .filter_map(|project| project.get("id")?.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// The group a session currently renders in. A valid shared project override
/// moves a live session between plain groups without rewriting its immutable
/// launch manifest; stale overrides fall back to the manifest project, exactly
/// like the desktop and TUI sidebars.
fn effective_group_id(
    manifest: &HostedSessionManifest,
    known_projects: &HashSet<String>,
) -> String {
    crate::session_ops::project_override_marker(&manifest.session.id)
        .filter(|project_id| known_projects.contains(project_id))
        .unwrap_or_else(|| manifest.session.project_id.clone())
}

/// The only message channel today: terminal-to-terminal. Future channels
/// (Slack↔terminal — see the private "sessions-mcp-channels" design record) add their ids
/// alongside this one.
pub(crate) const MESSAGE_CHANNEL_TERMINAL: &str = "terminal";

/// Rendered provenance header for a message crossing into a session's
/// terminal: the receiving agent learns who sent it (the id is the reply
/// address for send_text) and over which channel.
fn message_envelope_header(from_session_id: &str, channel: &str) -> String {
    format!("[message from id:{from_session_id}, channel: {channel}]")
}

/// The envelope to prepend to a send_text body, or None when the send should
/// stay untouched. Every inter-session message is attributed so it cannot be
/// mistaken for the user typing; sidebar organization never changes provenance.
fn send_text_envelope(
    caller: Option<&HostedSessionManifest>,
    target: Option<&HostedSessionManifest>,
) -> Option<String> {
    let caller = caller?;
    let _ = target?;
    Some(message_envelope_header(
        &caller.session.id,
        MESSAGE_CHANNEL_TERMINAL,
    ))
}

/// The calling session's full manifest, used for identity and context checks.
fn caller_manifest() -> Option<HostedSessionManifest> {
    let self_id = self_session_id()?;
    load_manifest(&self_id)
}

/// Why the whole tool call should be refused regardless of target: the calling
/// session is unknown, or its Session Access is internally disabled.
/// Re-checked per call so a role/reach change applies immediately, even to
/// already-connected sessions.
fn caller_refusal_reason() -> Option<String> {
    let security = load_security();
    let manifest = caller_manifest();
    if manifest.is_none() {
        return Some(
            "The calling session is unknown, so Unpeel MCP can't authorize access. \
Run this from a hosted Unpeel session."
                .into(),
        );
    }
    if security.effective_role(manifest.as_ref()) == McpRole::Off {
        return Some(
            "This session's Sessions use access is disabled by a saved setting. \
Restart the session to use the session-control tools."
                .into(),
        );
    }
    None
}

/// Error returned when the caller cannot be identified. Reads are open to all
/// sessions for any known caller, so an unknown caller is the only read
/// refusal left.
fn read_denied_message() -> String {
    "The calling session is unknown, so Unpeel MCP can't authorize \
cross-session access. Run this from a hosted Unpeel session."
        .into()
}

/// Error returned when the user has set the write policy to Never allow.
fn write_denied_message() -> String {
    "The user set Settings ▸ Agent access ▸ Writing to other sessions to Never allow. Every \
session can still be read, but agents cannot send text or keys to another session unless the \
user changes that setting."
        .into()
}

/// Error returned when a caller without the Create & remove role tries to
/// create a session. Session lifecycle is the user's unless they grant it to
/// this one session.
fn creation_disabled_message() -> String {
    "This session cannot create sessions in Unpeel — session lifecycle stays with the user \
unless they grant this session the \"Create & remove\" role (right-click it in the sidebar ▸ \
Agent access). Ask the user to create the session or to grant that role; you can read any \
session immediately."
        .into()
}

/// Same rule as creation: only a Create & remove session may close, and only
/// the sessions it created.
fn close_disabled_message() -> String {
    "This session cannot close sessions in Unpeel — session lifecycle stays with the user \
unless they grant this session the \"Create & remove\" role (right-click it in the sidebar ▸ \
Agent access). Ask the user to close the session from an Unpeel Controller."
        .into()
}

/// The advertised surface: one action-enum tool per domain, computed per
/// caller. A domain the session launched without is absent entirely (zero
/// context cost); an unknown caller (dev testing via a raw pipe) sees both,
/// since visibility is not a grant — the per-call gates enforce access.
fn tool_definitions_with_domains(domains: McpDomainMask) -> Vec<Value> {
    let manifest = caller_manifest();
    tool_definitions_for_manifest(manifest.as_ref(), domains)
}

fn tool_definitions_for_manifest(
    manifest: Option<&HostedSessionManifest>,
    domains: McpDomainMask,
) -> Vec<Value> {
    let advertise_sessions =
        domains.sessions && manifest.is_none_or(HostedSessionManifest::sessions_mcp_enabled);
    let advertise_agents =
        domains.agents && manifest.is_none_or(HostedSessionManifest::sessions_mcp_enabled);
    let advertise_workspace =
        domains.workspace && manifest.is_none_or(HostedSessionManifest::sessions_mcp_enabled);
    let advertise_artifacts =
        domains.artifacts && manifest.is_none_or(HostedSessionManifest::sessions_mcp_enabled);
    let advertise_browser =
        domains.browser && manifest.is_none_or(HostedSessionManifest::browser_mcp_enabled);
    let mut tools = Vec::new();
    if advertise_agents {
        tools.push(agents_tool_definition());
    }
    if advertise_sessions {
        tools.push(sessions_tool_definition());
    }
    if advertise_workspace {
        tools.push(workspace_tool_definition());
    }
    if advertise_artifacts {
        tools.push(artifacts_tool_definition());
    }
    if advertise_browser {
        tools.push(browser_tool_definition());
    }
    tools
}

fn agents_tool_definition() -> Value {
    json!({
        "name": AGENTS_TOOL,
        "description": "Inspect recognized agent runtimes occupying Unpeel sessions. 'list' \
    returns occurrence-bound agent_ref values; use one with 'get', 'read_transcript', or \
    'wait' so a later occupant cannot be mistaken for the same agent. Every action targets one \
    explicit occurrence; use sessions list/current to choose peers or resolve neighboring panes. \
    {\"action\":\"help\"} returns full per-action docs.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "action": { "type": "string", "enum": agents_action_names(), "description": "What to do; see help" },
                "session_id": { "type": "string", "description": "Compatibility target; prefer agent_ref from list" },
                "agent_ref": {
                    "type": "object",
                    "description": "Occurrence-bound reference returned by list/get",
                    "properties": {
                        "session_id": { "type": "string" },
                        "runtime_id": { "type": "string" },
                        "pid": { "type": "integer" },
                        "pid_started_at": { "type": "integer" },
                        "runtime_launch_generation": { "type": "integer" }
                    },
                    "required": ["session_id", "runtime_id", "pid", "pid_started_at", "runtime_launch_generation"],
                    "additionalProperties": false
                },
                "status": { "type": "string", "description": "wait: idle (turn finished; also matches done), working, blocked, starting, exited" },
                "timeout_ms": { "type": "integer", "description": "wait budget (default 30000, max 120000)" },
                "entries": { "type": "integer", "description": "read_transcript: recent entries" },
                "include_tools": { "type": "boolean", "description": "read_transcript: include tool events" },
                "help_for": { "type": "string", "description": "help: docs for one action" }
            },
            "required": ["action"],
            "additionalProperties": false
        }
    })
}

fn sessions_tool_definition() -> Value {
    json!({
        "name": SESSIONS_TOOL,
        "description": "Inspect and control Unpeel terminal sessions as terminal containers, \
    whether they hold a shell or an agent. Use 'current' to identify yourself and resolve \
    direct left/right/up/down pane neighbors: each entry names the occupant (shell or which \
    agent runtime), its cwd, and activity. When the user uses spatial words like \
    left/right/above/below, START with 'current'. Flow for other \
    targets: 'list', 'inspect', then \
    small screen/output reads. Runtime conversations belong to 'agents'. Reads are open; every \
    write to another session follows the user's live policy and asks for approval by default. \
    'create' and 'close' work only when the user granted this session the Create & remove role; \
    'close' only removes sessions this session created. 'schedule' types a message into a \
    session (default: yours) later or on a repeat — use it, not cron/launchd. \
    {\"action\":\"help\"} returns full \
    per-action docs and required params.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": sessions_action_names(),
                    "description": "What to do; see the tool description and help"
                },
                "session_id": { "type": "string", "description": "Target session id (most actions; from action 'list')" },
                "text": { "type": "string", "description": "send_text: text to type; wait_for_text: substring to wait for" },
                "submit": { "type": "boolean", "description": "send_text/report: press Enter after (default true)" },
                "keys": { "type": "array", "items": { "type": "string" }, "description": "send_keys: keys in order, e.g. [\"down\",\"enter\"] (max 40)" },
                "delay_ms": { "type": "integer", "description": "send_keys: delay between keys in ms (default 60, max 1000)" },
                "timeout_ms": { "type": "integer", "description": "wait_for_text budget (default 30000, max 120000)" },
                "status": { "type": "string", "description": "report: update|done|blocked" },
                "rows": { "type": "integer", "description": "read_screen: rows to return (default terminal height, max 500)" },
                "scroll_offset_rows": { "type": "integer", "description": "read_screen: scroll up into scrollback (default 0)" },
                "tail_bytes": { "type": "integer", "description": "read_output: trailing bytes (default 16384, max 262144)" },
                "strip_ansi": { "type": "boolean", "description": "read_output: strip ANSI sequences (default true)" },
                "case_sensitive": { "type": "boolean", "description": "wait_for_text: match case-sensitively (default false)" },
                "summary": { "type": "string", "description": "report: concise result (required there)" },
                "details": { "type": "string", "description": "report: optional details" },
                "proof": { "type": "array", "items": { "type": "string" }, "description": "report: evidence" },
                "changed_paths": { "type": "array", "items": { "type": "string" }, "description": "report: changed files" },
                "artifacts": { "type": "array", "items": { "type": "string" }, "description": "report: artifact paths/URLs" },
                "blockers": { "type": "array", "items": { "type": "string" }, "description": "report: blocking issues" },
                "questions": { "type": "array", "items": { "type": "string" }, "description": "report: questions for the peer/user" },
                "next_steps": { "type": "array", "items": { "type": "string" }, "description": "report: suggested follow-ups" },
                "preset": { "type": "string", "description": "create: preset id or label" },
                "command": { "type": "string", "description": "create: command instead of a preset" },
                "cwd": { "type": "string", "description": "create: working directory (default: yours)" },
                "project_id": { "type": "string", "description": "create: sidebar project (default: yours)" },
                "label": { "type": "string", "description": "create: sidebar title" },
                "schedule_id": { "type": "string" },
                "time": { "type": "string", "description": "schedule: daily HH:MM" },
                "weekdays": { "type": "array", "items": { "type": "string" } },
                "every_minutes": { "type": "integer" },
                "at": { "type": "string" },
                "in_minutes": { "type": "integer" },
                "enabled": { "type": "boolean" },
                "help_for": { "type": "string", "description": "help: docs for one action only" },
            },
            "required": ["action"],
            "additionalProperties": false,
        },
    })
}

fn workspace_tool_definition() -> Value {
    json!({
        "name": WORKSPACE_TOOL,
        "description": "Read workspace launch presets and manage Unpeel worktrees without \
    creating sessions. {\"action\":\"help\"} returns full per-action docs.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "action": { "type": "string", "enum": workspace_action_names(), "description": "What to do; see help" },
                "project_id": { "type": "string", "description": "Project (default: caller's)" },
                "branch": { "type": "string", "description": "create_worktree: branch" },
                "name": { "type": "string", "description": "create_worktree: folder name" },
                "base_ref": { "type": "string", "description": "create_worktree: base ref" },
                "help_for": { "type": "string", "description": "help: docs for one action" }
            },
            "required": ["action"],
            "additionalProperties": false
        }
    })
}

fn artifacts_tool_definition() -> Value {
    json!({
        "name": ARTIFACTS_TOOL,
        "description": "Publish artifacts owned by the calling session. Today, \
    'add_to_gallery' copies a local image, video, 3D model, or document into the session's Artifacts \
    (pass replace to update an item it added before). \
    {\"action\":\"help\"} returns full docs.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "action": { "type": "string", "enum": artifacts_action_names(), "description": "What to do; see help" },
                "path": { "type": "string", "description": "add_to_gallery: PNG/JPEG/GIF/WebP image, MP4/MOV video, USDZ/OBJ/STL/PLY model, or Markdown/text/CSV/JSON/PDF document path" },
                "replace": { "type": "string", "description": "add_to_gallery: name of an item this session added before; the new file takes its place" },
                "help_for": { "type": "string", "description": "help: docs for one action" }
            },
            "required": ["action"],
            "additionalProperties": false
        }
    })
}

fn browser_tool_definition() -> Value {
    json!({
        "name": BROWSER_TOOL,
        // request_takeover can wait many minutes for a person: clients that
        // support tasks may run any browser call as one.
        "execution": { "taskSupport": "optional" },
        "description": "Operate a real browser isolated to this session. Core loop: action \
    'open' a URL, 'snapshot' for element refs like @e1, act by ref ('click'/'fill'), then \
    re-snapshot after navigation — refs go stale. 'screenshot' saves into this session's \
    artifacts and returns the file path. {\"action\":\"help\"} returns full per-action docs; \
    {\"action\":\"context\"} explains configuration if tools seem unavailable.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": browser_action_names(),
                    "description": "What to do; see the tool description and help"
                },
                "url": { "type": "string", "description": "open: URL to open" },
                "target": { "type": "string", "description": "click/fill/type/get/request_input: snapshot ref (@e1) or CSS selector; request_input also \"focused\"" },
                "text": { "type": "string", "description": "fill/type: text to enter" },
                "key": { "type": "string", "description": "press: key or combination (Enter, Tab, Control+a)" },
                "what": { "type": "string", "enum": ["text", "html", "value", "url", "title", "count"], "description": "get: what to read (element reads need target)" },
                "interactive": { "type": "boolean", "description": "snapshot: interactive elements only (default true)" },
                "compact": { "type": "boolean", "description": "snapshot: drop empty structural nodes (default true)" },
                "full": { "type": "boolean", "description": "screenshot: full page instead of viewport (default false)" },
                "annotate": { "type": "boolean", "description": "screenshot: numbered labels matching snapshot refs (default false)" },
                "gallery": { "type": "boolean", "description": "screenshot: add to gallery; omit for Settings default" },
                "selector": { "type": "string", "description": "wait: until this CSS selector exists" },
                "load": { "type": "string", "enum": ["load", "domcontentloaded", "networkidle"], "description": "wait: until this load state" },
                "ms": { "type": "integer", "description": "wait: fixed delay in ms (max 30000)" },
                "direction": { "type": "string", "enum": ["up", "down", "left", "right"], "description": "scroll: direction" },
                "pixels": { "type": "integer", "description": "scroll: distance in pixels" },
                "into_view": { "type": "string", "description": "scroll: instead, scroll this ref/selector into view" },
                "clear": { "type": "boolean", "description": "console: clear the log after reading (default false)" },
                "reason": { "type": "string", "description": "request_takeover/request_input: what the person should do or enter" },
                "kind": { "type": "string", "enum": ["code", "text", "secret"], "description": "request_input: code (default), text, or secret (needs target)" },
                "submit": { "type": "boolean", "description": "request_input: press Enter after typing into target" },
                "wait_seconds": { "type": "integer", "description": "request_takeover/request_input: how long to wait, 10-900 (default 300)" },
                "help_for": { "type": "string", "description": "help: docs for one action only" },
            },
            "required": ["action"],
            "additionalProperties": false,
        },
    })
}

fn sessions_help(help_for: Option<&str>) -> String {
    mapped_action_help(SESSIONS_TOOL, SESSIONS_ACTIONS, help_for)
}

fn mapped_action_help(
    tool: &str,
    actions: &[(&'static str, &'static str)],
    help_for: Option<&str>,
) -> String {
    let docs: Vec<(String, Value)> = legacy_sessions_tool_definitions()
        .into_iter()
        .filter_map(|definition| {
            let legacy = definition.get("name").and_then(Value::as_str)?;
            let action = actions
                .iter()
                .find(|(_, mapped)| *mapped == legacy)
                .map(|(action, _)| *action)?;
            Some((action.to_string(), definition))
        })
        .collect();
    let mut text = render_action_help(tool, &docs, help_for);
    // The legacy definitions cross-reference each other by old tool name;
    // rewrite those mentions to the action vocabulary agents actually use.
    for (action, legacy) in actions {
        if action != legacy {
            text = text.replace(legacy, action);
        }
    }
    text
}

fn browser_help(help_for: Option<&str>) -> String {
    let docs: Vec<(String, Value)> = crate::browser_mcp::tool_definitions()
        .into_iter()
        .filter_map(|definition| {
            let legacy = definition.get("name").and_then(Value::as_str)?;
            let action = legacy.strip_prefix("browser_")?;
            Some((action.to_string(), definition))
        })
        .collect();
    let mut text = render_action_help(BROWSER_TOOL, &docs, help_for);
    for action in browser_action_names() {
        text = text.replace(&format!("browser_{action}"), action);
    }
    text
}

/// Render per-action docs from the legacy tool definitions, which stay the
/// single source of truth for full descriptions and parameter contracts.
fn render_action_help(tool: &str, docs: &[(String, Value)], help_for: Option<&str>) -> String {
    let mut sections = Vec::new();
    for (action, definition) in docs {
        if help_for.is_some_and(|wanted| wanted != action) {
            continue;
        }
        let mut lines = vec![format!("### {action}")];
        if let Some(description) = definition.get("description").and_then(Value::as_str) {
            lines.push(collapse_whitespace(description));
        }
        let schema = definition
            .get("inputSchema")
            .cloned()
            .unwrap_or(Value::Null);
        let required: HashSet<&str> = schema
            .get("required")
            .and_then(Value::as_array)
            .map(|values| values.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        if let Some(properties) = schema.get("properties").and_then(Value::as_object) {
            if !properties.is_empty() {
                lines.push("Params:".into());
                for (key, prop) in properties {
                    let kind = prop.get("type").and_then(Value::as_str).unwrap_or("value");
                    let requirement = if required.contains(key.as_str()) {
                        ", required"
                    } else {
                        ""
                    };
                    let description = prop
                        .get("description")
                        .and_then(Value::as_str)
                        .map(collapse_whitespace)
                        .unwrap_or_default();
                    lines.push(format!("- {key} ({kind}{requirement}): {description}"));
                }
            }
        }
        sections.push(lines.join("\n"));
    }
    if sections.is_empty() {
        let known = docs
            .iter()
            .map(|(action, _)| action.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        return format!(
            "No such {tool} action: {}. Known actions: {known}.",
            help_for.unwrap_or("")
        );
    }
    format!(
        "'{tool}' actions — pass these as {{\"action\": ...}} with the listed params:\n\n{}",
        sections.join("\n\n")
    )
}

fn collapse_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The pre-unification per-tool definitions. No longer advertised; kept as
/// the doc source for `action: "help"` and the contract reference for the
/// legacy tool names that stale clients may still call.
pub(crate) fn legacy_sessions_tool_definitions() -> Vec<Value> {
    vec![
        json!({
            "name": "get_current_session",
            "description": "Return the calling session's own identity, activity, \
        Sessions MCP access, organizational sidebar group, and caller-relative direct pane neighbors. \
        Use this to answer questions like \"who am I\", \"what is on my left\", or \"which \
        sessions are near me\" without reading manifests from disk. \
        Neighbor entries identify agents (runtime id and name) and terminals with cwd, \
        activity, and the Session id to use with read_screen.",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false,
            },
        }),
        json!({
            "name": "list_sessions",
            "description": "List running Unpeel terminal sessions (agents and shells). \
        Use this only to choose a target, then call inspect_session before deeper reads. \
        The calling session is marked with \"self\": true and cannot be written to.",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false,
            },
        }),
        json!({
            "name": "inspect_session",
            "description": "Compact first look at one session: metadata, current screen tail, \
        tiny Claude/Codex transcript tail when available, and the next recommended tool. \
        Prefer this over read_screen/read_transcript when you are orienting and want low context.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string", "description": "Target session id from list_sessions" },
                },
                "required": ["session_id"],
                "additionalProperties": false,
            },
        }),
        json!({
            "name": "read_screen",
            "description": "Read the current rendered terminal screen of a session \
        (what a human looking at it sees, including TUI dialogs and permission prompts). \
        Use after inspect_session when you need more current UI detail; pass a small rows \
        value for minimal context. Use scroll_offset_rows to look back into scrollback.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string", "description": "Target session id from list_sessions" },
                    "rows": { "type": "integer", "description": "Number of rows to return (default: terminal height, max 500)" },
                    "scroll_offset_rows": { "type": "integer", "description": "Scroll this many rows up into scrollback (default 0)" },
                },
                "required": ["session_id"],
                "additionalProperties": false,
            },
        }),
        json!({
            "name": "read_output",
            "description": "Read the tail of a session's raw output log. Use as a fallback \
        when inspect_session, read_transcript, or read_screen cannot answer the question; \
        also works for exited sessions. ANSI escape sequences are stripped by default.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string", "description": "Target session id from list_sessions" },
                    "tail_bytes": { "type": "integer", "description": "How many bytes of trailing output to read (default 16384, max 262144)" },
                    "strip_ansi": { "type": "boolean", "description": "Strip ANSI escape sequences (default true)" },
                },
                "required": ["session_id"],
                "additionalProperties": false,
            },
        }),
        json!({
            "name": "read_transcript",
            "description": "Read a Claude/Codex conversation transcript as Markdown for a \
        session when available. This is better than read_screen for conversation \
        history because it includes user/assistant messages and concise tool events \
        even when the terminal TUI has redrawn over them. Content defaults come from \
        the user's Settings ▸ Transcripts options; the args below override \
        them. Use after inspect_session when you need more history.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string", "description": "Target session id from list_sessions" },
                    "entries": { "type": "integer", "description": "Number of most-recent transcript entries to return (max 100). Omit to use the Settings default." },
                    "include_tools": { "type": "boolean", "description": "Include concise tool call/result entries. Omit to use the Settings default." },
                },
                "required": ["session_id"],
                "additionalProperties": false,
            },
        }),
        json!({
            "name": "wait_for_text",
            "description": "Block until the given text appears on a session's rendered \
        screen, then return the matching line — much more reliable than polling read_screen \
        after send_text/send_keys. Matches a plain substring (case-insensitive by default). \
        Fails after timeout_ms with the session's final screen content.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string", "description": "Target session id from list_sessions" },
                    "text": { "type": "string", "description": "Substring to wait for on the rendered screen" },
                    "timeout_ms": { "type": "integer", "description": "How long to wait before failing (default 30000, max 120000)" },
                    "case_sensitive": { "type": "boolean", "description": "Match case-sensitively (default false)" },
                },
                "required": ["session_id", "text"],
                "additionalProperties": false,
            },
        }),
        json!({
            "name": "wait_for_status",
            "description": "Block until a session reaches a product activity status: \
        working, blocked, done, idle, starting, or exited. Works for every provider \
        (Claude, Codex, Gemini, …). To wait for an agent to **finish its turn**, wait for \
        'idle' — this also matches 'done' (they are the same settled state; a session reads \
        as 'done' only while you aren't looking at it). Wait for 'blocked' for a permission \
        prompt. Tip: this returns immediately if the session is already in the target state, \
        so if a turn might already be running, wait_for_text on an expected output is more \
        precise.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string", "description": "Target session id from list_sessions" },
                    "status": {
                        "type": "string",
                        "enum": ["starting", "working", "blocked", "done", "idle", "exited", "unknown"],
                        "description": "Activity status to wait for"
                    },
                    "timeout_ms": { "type": "integer", "description": "How long to wait before failing (default 30000, max 120000)" },
                },
                "required": ["session_id", "status"],
                "additionalProperties": false,
            },
        }),
        json!({
            "name": "send_text",
            "description": "Type text into another session's terminal as a bracketed \
        paste and (by default) press Enter to submit it. Use this to prompt an agent \
        running in that session or to run a shell command there. Check the session's \
        screen with read_screen first so you know what will receive the input. \
        To wait for the agent's reply, follow with wait_for_status status='idle' (the \
        finished-turn state; it also matches 'done'). Do NOT wait for 'working' to confirm \
        it started — a fast turn can finish before you poll, and 'working' would then never \
        match and hang until timeout; wait_for_text on an expected output is the precise \
        alternative. Writing to another session follows the user's live policy and asks for \
        approval by default — the call may block up to ~2 minutes on the dialog — and the \
        delivered text is prefixed with a provenance header, \
        '[message from id:<your session id>, channel: terminal]', so the receiving agent \
        knows who is talking and can reply to that id.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string", "description": "Target session id from list_sessions" },
                    "text": { "type": "string", "description": "Text to type into the session" },
                    "submit": { "type": "boolean", "description": "Press Enter after the text (default true)" },
                },
                "required": ["session_id", "text"],
                "additionalProperties": false,
            },
        }),
        json!({
            "name": "schedule_message",
            "description": "Schedule text to be typed into a session later, once or on a \
        repeat, so the agent there runs it as an ordinary turn (visible in the sidebar, \
        transcripted, notifying). Use this instead of OS schedulers (launchd, cron, systemd \
        timers) when the user asks for something recurring or later, e.g. 'every morning \
        check X' or 'remind me in 30 minutes'. The default target is your own session: the \
        text arrives in your conversation prefixed with '[scheduled message, id:<id>, <when>]' (text starting with '/' is \
        typed bare so a slash command runs; that is only allowed on your own session). In \
        another session it arrives as '[scheduled message from id:<your id>, id:<id>, <when>]'. \
        Write the text as a complete, self-contained instruction — when it arrives you may \
        have little context left. Give exactly one timing: time (daily \"HH:MM\", optionally \
        with weekdays), every_minutes (min 5), at (once, \"YYYY-MM-DD HH:MM\" local time), or \
        in_minutes (once). A due message waits while the target agent is busy (up to an hour), \
        is skipped while the session is stopped or its agent has quit (a schedule you set up \
        never restarts a session; only the user's own schedules resume one), and runs only \
        while the Unpeel Host is running. Targeting another session follows the same \
        approval policy as send_text, re-checked at every delivery without prompting: if \
        your write access is revoked the run is skipped. Pass schedule_id to update an existing schedule's text, \
        timing, or enabled (false pauses it). The user sees every schedule and can stop it.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "text": { "type": "string", "description": "The message to type (max 8 KiB)" },
                    "session_id": { "type": "string", "description": "Target session (default: your own)" },
                    "time": { "type": "string", "description": "Daily at local HH:MM" },
                    "weekdays": { "type": "array", "items": { "type": "string" }, "description": "With time: mon..sun, weekdays, weekends" },
                    "every_minutes": { "type": "integer", "description": "Repeat every N minutes (min 5)" },
                    "at": { "type": "string", "description": "Once at local YYYY-MM-DD HH:MM" },
                    "in_minutes": { "type": "integer", "description": "Once, N minutes from now" },
                    "schedule_id": { "type": "string", "description": "Update this schedule instead of creating one" },
                    "enabled": { "type": "boolean", "description": "Update: false pauses, true resumes" },
                },
                "additionalProperties": false,
            },
        }),
        json!({
            "name": "list_schedules",
            "description": "List this workspace's schedules: id, target session, text, when it \
        runs, next and last run, and the last result (delivered / skipped: … / failed: …).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string", "description": "Only schedules targeting this session" },
                },
                "additionalProperties": false,
            },
        }),
        json!({
            "name": "remove_schedule",
            "description": "Delete a schedule. Agents can remove schedules that target their own \
        session or that they created; others belong to the user.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "schedule_id": { "type": "string", "description": "Schedule id from schedules" },
                },
                "required": ["schedule_id"],
                "additionalProperties": false,
            },
        }),
        json!({
            "name": "send_keys",
            "description": "Send individual keystrokes to another session, e.g. to \
        answer an interactive prompt: [\"down\", \"enter\"] selects the second option of \
        a menu. Supported keys: enter, tab, shift+tab, space, esc, up, down, left, right, \
        home, end, pageup, pagedown, backspace, delete, ctrl+<letter>, or any single character. \
        Same approval rule as send_text: every target asks the user first unless that \
        caller-to-target pair was already approved or the live policy is Always allow.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string", "description": "Target session id from list_sessions" },
                    "keys": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Keys to send in order (max 40)",
                    },
                    "delay_ms": { "type": "integer", "description": "Delay between keys in milliseconds (default 60, max 1000)" },
                },
                "required": ["session_id", "keys"],
                "additionalProperties": false,
            },
        }),
        json!({
            "name": "list_group",
            "description": "Legacy organizational helper: list the other sessions filed in \
        your current sidebar group. Group membership does not grant write access; use \
        list_sessions to discover all readable sessions.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "include_exited": { "type": "boolean", "description": "Include exited group peers (default true)." },
                },
                "additionalProperties": false,
            },
        }),
        json!({
            "name": "report_to_group",
            "description": "Send a structured update or final result to another session. \
        The ordinary write policy applies, regardless of sidebar group.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string", "description": "Target session id from list_sessions." },
                    "status": {
                        "type": "string",
                        "enum": ["update", "done", "blocked"],
                        "description": "Report status (default update)."
                    },
                    "summary": { "type": "string", "description": "Concise result or status summary." },
                    "details": { "type": "string", "description": "Optional details the peer should know." },
                    "proof": { "type": "array", "items": { "type": "string" }, "description": "Commands, checks, screenshots, artifacts, or evidence." },
                    "changed_paths": { "type": "array", "items": { "type": "string" }, "description": "Files or artifacts changed by the reporting session." },
                    "artifacts": { "type": "array", "items": { "type": "string" }, "description": "Generated artifact paths, URLs, or identifiers." },
                    "blockers": { "type": "array", "items": { "type": "string" }, "description": "Blocking issues or missing approvals/context." },
                    "questions": { "type": "array", "items": { "type": "string" }, "description": "Questions that need peer/user input." },
                    "next_steps": { "type": "array", "items": { "type": "string" }, "description": "Suggested follow-up steps." },
                    "submit": { "type": "boolean", "description": "Press Enter after sending the report (default true)." },
                },
                "required": ["session_id", "summary"],
                "additionalProperties": false,
            },
        }),
        json!({
            "name": "add_to_gallery",
            "description": "Copy a local file into this session's Artifacts (the review panel \
        people see in the apps) and return its durable name and path: a PNG, JPEG, GIF, or WebP image (maximum 32 MiB), an \
        MP4 or MOV video, a USDZ, OBJ, STL, or PLY 3D model (a Blender scene can be exported \
        to USDZ or OBJ first), or a Markdown, text, CSV, JSON, or PDF document (maximum 512 MiB). Pass replace with the name of an item \
        this session added before to update it in place (same file type). Relative paths \
        resolve from the session's working directory. Publishes only to the calling session.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Local image, video, or 3D model path (absolute or relative to the session working directory)" },
                    "replace": { "type": "string", "description": "Name of an item this session added before; the new file takes its place" },
                },
                "required": ["path"],
                "additionalProperties": false,
            },
        }),
        json!({
            "name": "list_presets",
            "description": "List the launch presets configured in Unpeel (global and \
        project-scoped) so you can tell the user which presets exist when they ask. Defaults \
        to the calling session's project.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "project_id": { "type": "string", "description": "Project to list presets for (default: the calling session's project)" },
                },
                "additionalProperties": false,
            },
        }),
        json!({
            "name": "create_worktree",
            "description": "Create (or adopt) an Unpeel-managed git worktree of a project and \
        register it as a child project in the sidebar. Session creation remains user-only. \
        Requires the user's Settings ▸ Agent access permission.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "branch": { "type": "string", "description": "Branch to create or adopt" },
                    "project_id": { "type": "string", "description": "Project to branch from (default: the calling session's)" },
                    "name": { "type": "string", "description": "Worktree folder name (default: branch slug)" },
                    "base_ref": { "type": "string", "description": "Base ref for a new branch (default: the repo mainline)" },
                },
                "required": ["branch"],
                "additionalProperties": false,
            },
        }),
        json!({
            "name": "list_worktrees",
            "description": "List a project's Unpeel-managed worktree child projects (branch \
        and checkout path each).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "project_id": { "type": "string", "description": "Root project (default: the calling session's)" },
                },
                "additionalProperties": false,
            },
        }),
        json!({
            "name": "create_session",
            "description": "Start a new session. Requires the \"Create & remove\" role, which \
        the user grants per session (sidebar right-click ▸ Agent access); otherwise refused — ask \
        the user instead. Launches a workspace preset (by id or label, see the workspace tool's \
        list_presets), a raw command, or with neither a plain shell; it runs in the user's login \
        shell exactly as typed. Returns once the terminal is up — an agent CLI may still be \
        booting, so wait_for_text for its prompt before send_text.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "preset": { "type": "string", "description": "Preset id or label to launch" },
                    "command": { "type": "string", "description": "Command to run instead of a preset" },
                    "cwd": { "type": "string", "description": "Working directory (default: the calling session's)" },
                    "project_id": { "type": "string", "description": "Sidebar project (default: the calling session's)" },
                    "label": { "type": "string", "description": "Sidebar title (default: derived from the command)" },
                },
                "additionalProperties": false,
            },
        }),
        json!({
            "name": "close_session",
            "description": "Stop and remove a session this session created with create_session. \
        Requires the \"Create & remove\" role; sessions the user or another agent created are \
        never removable. Deletes Unpeel's copy of the terminal output.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string", "description": "Target session id from create_session or list_sessions" },
                },
                "required": ["session_id"],
                "additionalProperties": false,
            },
        }),
    ]
}

fn session_context_json(
    manifest: &HostedSessionManifest,
    activity: &HashMap<String, ActivityStateEntry>,
) -> Value {
    let session = &manifest.session;
    let activity_entry = activity_entry_for(activity, &session.id);
    let group_id = effective_group_id(manifest, &known_project_ids());
    json!({
        "id": session.id,
        "available": true,
        "label": session.label,
        "activity_status": activity_status_for_manifest(activity, manifest),
        "raw_status": activity_entry.and_then(|entry| entry.raw_status.as_deref()),
        "unread": activity_entry.map(|entry| entry.unread).unwrap_or(false),
        "completed": activity_entry.map(|entry| entry.completed).unwrap_or(false),
        "state": hosted_session_state_label(manifest.state),
        "command": session.command,
        "project_id": session.project_id,
        "group_id": group_id,
        "cwd": manifest.cwd,
        "worktree_branch": session.worktree_branch,
        "created_at": session.created_at,
        "spawned_by": session.spawned_by,
        "role": session.role,
        "task": session.task,
        "self": self_session_id().as_deref() == Some(session.id.as_str()),
    })
}

fn agent_ref_json(manifest: &HostedSessionManifest) -> Option<Value> {
    let observation = manifest.runtime.as_ref()?.current_observation.as_ref()?;
    let pid_started_at = observation.pid_started_at?;
    if manifest.state != HostedSessionState::Running
        || observation.runtime_id.is_empty()
        || observation.pid == 0
    {
        return None;
    }
    Some(json!({
        "session_id": manifest.session.id,
        "runtime_id": observation.runtime_id,
        "pid": observation.pid,
        "pid_started_at": pid_started_at,
        "runtime_launch_generation": manifest.runtime_launch_generation,
    }))
}

fn transcript_binding_json(manifest: &HostedSessionManifest) -> Value {
    let active_runtime = session_host::active_runtime_id(manifest);
    let launch_runtime = crate::integrations::runtime_for_command(&manifest.session.command)
        .map(|runtime| runtime.legacy_slug.to_string())
        // A blank launch binds to the runtime whose hooks captured the
        // conversation (a hand-typed agent), never to a bare observation.
        .or_else(|| {
            manifest
                .session
                .command
                .trim()
                .is_empty()
                .then(|| crate::session_ops::provider_session_runtime(&manifest.session.id))
                .flatten()
        });
    let bound = active_runtime.is_some() && active_runtime == launch_runtime.as_deref();
    json!({
        "status": if bound { transcript_status_hint(manifest) } else { "unbound" },
        "bound_to_active_agent": bound,
        "reason": if bound {
            Value::Null
        } else {
            json!("The current runtime occupant is not occurrence-bound to this Session's saved launch transcript.")
        }
    })
}

fn agent_context_json(
    manifest: &HostedSessionManifest,
    activity: &HashMap<String, ActivityStateEntry>,
) -> Option<Value> {
    let agent_ref = agent_ref_json(manifest)?;
    let observation = manifest.runtime.as_ref()?.current_observation.as_ref()?;
    let session = &manifest.session;
    Some(json!({
        "agent_ref": agent_ref,
        "runtime_id": observation.runtime_id,
        "label": session.label,
        "activity_status": activity_status_for_manifest(activity, manifest),
        "state": hosted_session_state_label(manifest.state),
        "transcript": transcript_binding_json(manifest),
        "project_id": session.project_id,
        "group_id": effective_group_id(manifest, &known_project_ids()),
        "cwd": manifest.cwd,
        "role": session.role,
        "task": session.task,
        "self": self_session_id().as_deref() == Some(session.id.as_str()),
    }))
}

fn required_active_agent(args: &Value) -> Result<HostedSessionManifest, String> {
    let reference = args.get("agent_ref").and_then(Value::as_object);
    let session_id = reference
        .and_then(|value| value.get("session_id"))
        .and_then(Value::as_str)
        .or_else(|| args.get("session_id").and_then(Value::as_str))
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| {
            "Missing required parameter: agent_ref (preferred) or session_id.".to_string()
        })?;
    require_session(session_id, WriteAccess::Read)?;
    let manifest = load_manifest(session_id)
        .ok_or_else(|| format!("Unknown session id '{session_id}'. Use agents list first."))?;
    let current = agent_ref_json(&manifest).ok_or_else(|| {
        format!(
            "Session '{session_id}' does not currently contain a recognized agent runtime. Use sessions for terminal-level operations."
        )
    })?;
    if let Some(expected) = reference {
        for field in [
            "runtime_id",
            "pid",
            "pid_started_at",
            "runtime_launch_generation",
        ] {
            if !expected.contains_key(field) || expected.get(field).is_some_and(Value::is_null) {
                return Err(format!(
                    "agent_ref is missing occurrence field '{field}'. Call agents list again and pass its complete agent_ref."
                ));
            }
        }
        for field in [
            "runtime_id",
            "pid",
            "pid_started_at",
            "runtime_launch_generation",
        ] {
            if let Some(value) = expected.get(field) {
                if !value.is_null() && current.get(field) != Some(value) {
                    return Err(format!(
                        "Agent occurrence changed in session '{session_id}' ({field} no longer matches). Call agents list again instead of acting on the replacement occupant."
                    ));
                }
            }
        }
    }
    Ok(manifest)
}

fn require_transcript_bound_to_agent(manifest: &HostedSessionManifest) -> Result<(), String> {
    let active_runtime = session_host::active_runtime_id(manifest).ok_or_else(|| {
        format!(
            "Session '{}' has no recognized active agent.",
            manifest.session.id
        )
    })?;
    let launch_runtime = crate::integrations::runtime_for_command(&manifest.session.command)
        .map(|runtime| runtime.legacy_slug.as_str());
    if launch_runtime != Some(active_runtime) {
        return Err(format!(
            "The active {active_runtime} agent in session '{}' is not bound to that Session's saved launch transcript. Refusing to return a possibly different agent's conversation; terminal reads remain available through sessions.",
            manifest.session.id
        ));
    }
    Ok(())
}

fn tool_list_agents(_args: &Value) -> Result<String, String> {
    let security = load_security();
    let caller = caller_manifest();
    let activity = load_activity_state();
    let mut manifests = session_host::list_manifests();
    manifests.retain(|manifest| {
        manifest.state == HostedSessionState::Running
            && security.permits_manifest(caller.as_ref(), manifest)
            && session_host::active_runtime_id(manifest).is_some()
    });
    manifests.sort_by(|a, b| b.session.created_at.cmp(&a.session.created_at));
    let agents = manifests
        .iter()
        .filter_map(|manifest| agent_context_json(manifest, &activity))
        .collect::<Vec<_>>();
    serde_json::to_string_pretty(&json!({ "agents": agents }))
        .map_err(|error| format!("Failed to encode agent list: {error}"))
}

fn tool_get_agent(args: &Value) -> Result<String, String> {
    let manifest = required_active_agent(args)?;
    let activity = load_activity_state();
    let agent = agent_context_json(&manifest, &activity)
        .ok_or_else(|| "The agent occupant changed while it was being inspected.".to_string())?;
    serde_json::to_string_pretty(&json!({ "agent": agent }))
        .map_err(|error| format!("Failed to encode agent context: {error}"))
}

fn pane_neighbor_context_json(
    session_id: &str,
    activity: &HashMap<String, ActivityStateEntry>,
) -> Value {
    let manifest = load_manifest(session_id);
    let runtime_id = manifest.as_ref().and_then(session_host::active_runtime_id);
    let role = manifest
        .as_ref()
        .and_then(|manifest| manifest.session.role.as_deref());
    let kind = if runtime_id.is_some() {
        "agent"
    } else if manifest.is_some() {
        "terminal"
    } else {
        "unknown"
    };
    // Observed runtime ids are legacy catalog slugs.
    let runtime_name = runtime_id.and_then(|runtime_id| {
        crate::runtime_catalog::builtin_runtime_catalog()
            .by_legacy_slug(runtime_id)
            .map(|runtime| runtime.label.as_str())
    });
    json!({
        "kind": kind,
        "session_id": session_id,
        "label": manifest.as_ref().map(|manifest| manifest.session.label.as_str()),
        "cwd": manifest.as_ref().map(|manifest| manifest.cwd.as_str()),
        "state": manifest.as_ref().map(|manifest| hosted_session_state_label(manifest.state)),
        "activity_status": manifest
            .as_ref()
            .map(|manifest| activity_status_for_manifest(activity, manifest)),
        "runtime_id": runtime_id,
        "runtime_name": runtime_name,
        "role": role,
    })
}

/// Fresh, read-only projection of the calling Session's direct spatial
/// neighbors. The layout remains Controller-owned; MCP consumes only enough
/// of the durable main/local tree to resolve user language such as "design
/// on the left" to an explicit, readable Session target.
fn caller_pane_context_json(
    caller_session_id: &str,
    activity: &HashMap<String, ActivityStateEntry>,
) -> Value {
    let self_context = pane_neighbor_context_json(caller_session_id, activity);
    match crate::pane_context::local_neighborhood(caller_session_id) {
        Ok(Some(neighborhood)) => {
            let describe = |session_id: Option<&String>| {
                session_id
                    .map(|session_id| pane_neighbor_context_json(session_id, activity))
                    .unwrap_or(Value::Null)
            };
            json!({
                "available": true,
                "in_multi_pane": true,
                "window_id": neighborhood.window_id,
                "scope_id": neighborhood.scope_id,
                "self": self_context,
                "neighbors": {
                    "left": describe(neighborhood.left.as_ref()),
                    "right": describe(neighborhood.right.as_ref()),
                    "up": describe(neighborhood.up.as_ref()),
                    "down": describe(neighborhood.down.as_ref()),
                },
                "semantics": "Directions are relative to the calling Session in the current durable Controller split tree; a Session pinned in the project sidebar has the main-area Session it is displayed beside on its left. Pane ratios, pixel geometry, focus, zoom, and transient visibility are not reported.",
            })
        }
        Ok(None) => json!({
            "available": true,
            "in_multi_pane": false,
            "self": self_context,
            "neighbors": { "left": null, "right": null, "up": null, "down": null },
            "semantics": "The calling Session is not in this Host's persisted main/local multi-pane layout.",
        }),
        Err(error) => json!({
            "available": false,
            "in_multi_pane": null,
            "self": self_context,
            "neighbors": { "left": null, "right": null, "up": null, "down": null },
            "reason": compact_one_line(&error, 240),
        }),
    }
}

fn current_session_access_json(security: &McpSecurity, caller: &HostedSessionManifest) -> Value {
    let role = security.effective_role(Some(caller));
    let write_policy = match security.write_access {
        crate::state::McpNonChildWriteAccess::Ask if role.writes_without_asking() => "allow",
        policy => policy.as_state_str(),
    };
    json!({
        "role": role.as_state_str(),
        "can_read_sessions": true,
        "can_create_sessions": role.manages_sessions(),
        // Only sessions this caller created (their spawned_by is its id).
        "can_close_sessions": role.manages_sessions(),
        "write_policy": write_policy,
    })
}

fn tool_get_current_session(_args: &Value) -> Result<String, String> {
    let caller = caller_manifest().ok_or_else(|| {
        "The calling session is unknown, so current-session context is unavailable.".to_string()
    })?;
    let security = load_security();
    let activity = load_activity_state();
    let known_projects = known_project_ids();
    let group_id = effective_group_id(&caller, &known_projects);
    let group_peer_count = session_host::list_manifests()
        .into_iter()
        .filter(|manifest| {
            manifest.session.id != caller.session.id
                && effective_group_id(manifest, &known_projects) == group_id
                && security.permits_manifest(Some(&caller), manifest)
        })
        .count();

    let result = json!({
        "current_session": session_context_json(&caller, &activity),
        "group": {
            "id": group_id,
            "peer_count": group_peer_count,
        },
        "access": current_session_access_json(&security, &caller),
        "pane_context": caller_pane_context_json(&caller.session.id, &activity),
    });

    serde_json::to_string_pretty(&result)
        .map_err(|e| format!("Failed to encode current-session context: {e}"))
}

fn tool_add_to_gallery(args: &Value) -> Result<String, String> {
    let caller = caller_manifest().ok_or_else(|| {
        "The calling session is unknown, so its Artifacts cannot be resolved.".to_string()
    })?;
    let raw_path = required_str(args, "path")?.trim();
    let source = std::path::PathBuf::from(raw_path);
    let source = if source.is_absolute() {
        source
    } else {
        std::path::Path::new(&caller.cwd).join(source)
    };
    let replace = args.get("replace").and_then(Value::as_str);
    let published =
        crate::session_artifacts::publish_local_media(&caller.session.id, &source, replace)?;
    Ok(format!(
        "{} {} in this session's Artifacts ({} bytes, {}): {}",
        if replace.is_some() {
            "Replaced"
        } else {
            "Added"
        },
        published.name,
        published.size,
        published.content_type,
        published.path.display()
    ))
}

fn tool_list_sessions(_args: &Value) -> Result<String, String> {
    let self_id = self_session_id();
    let security = load_security();
    let caller = caller_manifest();
    let activity = load_activity_state();
    let known_projects = known_project_ids();
    let caller_group = caller
        .as_ref()
        .map(|manifest| effective_group_id(manifest, &known_projects));
    let mut manifests = session_host::list_manifests();
    // Show every running session to an enabled, known caller. Write access is
    // reported separately per target and never inferred from sidebar groups.
    manifests.retain(|manifest| {
        manifest.state == HostedSessionState::Running
            && security.permits_manifest(caller.as_ref(), manifest)
    });
    manifests.sort_by(|a, b| b.session.created_at.cmp(&a.session.created_at));
    let sessions: Vec<Value> = manifests
        .iter()
        .map(|manifest| {
            let session = &manifest.session;
            let activity_entry = activity_entry_for(&activity, &session.id);
            let group_id = effective_group_id(manifest, &known_projects);
            let relation = if self_id.as_deref() == Some(session.id.as_str()) {
                "self"
            } else if caller_group.as_deref() == Some(group_id.as_str()) {
                "group"
            } else {
                "other"
            };
            json!({
                "id": session.id,
                "label": session.label,
                "activity_status": activity_status_for_manifest(&activity, manifest),
                "raw_status": activity_entry.and_then(|entry| entry.raw_status.as_deref()),
                "unread": activity_entry.map(|entry| entry.unread).unwrap_or(false),
                "completed": activity_entry.map(|entry| entry.completed).unwrap_or(false),
                "command": session.command,
                "project_id": session.project_id,
                "group_id": group_id,
                "cwd": manifest.cwd,
                "worktree_branch": session.worktree_branch,
                "relation_to_caller": relation,
                "write_access": caller.as_ref().map(|caller| {
                    security.session_write_access(&caller.session.id, &session.id).as_str()
                }).unwrap_or("denied"),
                "spawned_by": session.spawned_by,
                "role": session.role,
                "task": session.task,
                "created_at": session.created_at,
                "self": self_id.as_deref() == Some(session.id.as_str()),
            })
        })
        .collect();

    serde_json::to_string_pretty(&json!({ "sessions": sessions }))
        .map_err(|e| format!("Failed to encode session list: {e}"))
}

fn tool_inspect_session(args: &Value) -> Result<String, String> {
    let session_id = required_str(args, "session_id")?;
    require_session(session_id, WriteAccess::Read)?;
    let manifest = load_manifest(session_id).ok_or_else(|| {
        format!("Unknown session id '{session_id}'. Use list_sessions to find valid targets.")
    })?;
    let session = &manifest.session;
    let is_self = self_session_id().as_deref() == Some(session.id.as_str());
    let activity = load_activity_state();
    let activity_entry = activity_entry_for(&activity, &session.id);
    let activity_status = activity_status_for_manifest(&activity, &manifest);

    let mut out = Vec::new();
    out.push(format!(
        "session id={} state={} self={}",
        session.id,
        hosted_session_state_label(manifest.state),
        is_self
    ));
    out.push(format!(
        "activity={} raw_status={} unread={} completed={}",
        activity_status,
        activity_entry
            .and_then(|entry| entry.raw_status.as_deref())
            .unwrap_or("unknown"),
        activity_entry.map(|entry| entry.unread).unwrap_or(false),
        activity_entry.map(|entry| entry.completed).unwrap_or(false)
    ));
    out.push(format!(
        "label={} cwd={}",
        compact_one_line(&session.label, INSPECT_LINE_MAX_CHARS),
        manifest.cwd
    ));
    if let Some(branch) = session
        .worktree_branch
        .as_deref()
        .filter(|branch| !branch.trim().is_empty())
    {
        out.push(format!("worktree_branch={branch}"));
    }
    out.push(format!(
        "group_id={}",
        effective_group_id(&manifest, &known_project_ids())
    ));
    if session.spawned_by.is_some() || session.role.is_some() || session.task.is_some() {
        out.push(format!(
            "metadata spawned_by={} role={} task={}",
            session.spawned_by.as_deref().unwrap_or("none"),
            session.role.as_deref().unwrap_or("none"),
            compact_one_line(
                session.task.as_deref().unwrap_or("none"),
                INSPECT_LINE_MAX_CHARS
            )
        ));
    }

    let screen_tail = match session_host::request_current_viewport_snapshot(
        session_id,
        0,
        Some(INSPECT_SCREEN_ROWS),
    ) {
        Ok(snapshot) if snapshot.cols <= 2 && snapshot.rows <= 2 => {
            vec!["unavailable: older host cannot serve screen snapshots".to_string()]
        }
        Ok(snapshot) => {
            let text = snapshot_screen_text(&snapshot);
            compact_tail_lines(&text, INSPECT_SCREEN_ROWS as usize)
        }
        Err(error) => vec![format!("unavailable: {}", compact_one_line(&error, 180))],
    };

    out.push("screen_tail:".to_string());
    if screen_tail.is_empty() {
        out.push("(empty)".to_string());
    } else {
        out.extend(screen_tail);
    }

    out.push("next=read_screen rows=20 for more terminal detail; use agents get/read_transcript when a recognized agent occupies this Session".to_string());
    Ok(out.join("\n"))
}

fn tool_read_screen(args: &Value) -> Result<String, String> {
    let session_id = required_str(args, "session_id")?;
    require_session(session_id, WriteAccess::Read)?;
    let scroll_offset_rows = args
        .get("scroll_offset_rows")
        .and_then(Value::as_u64)
        .unwrap_or(0) as u32;
    let rows = args
        .get("rows")
        .and_then(Value::as_u64)
        .map(|value| (value.min(READ_SCREEN_MAX_ROWS as u64)).max(1) as u16);

    let snapshot =
        session_host::request_current_viewport_snapshot(session_id, scroll_offset_rows, rows)?;
    if snapshot.cols <= 2 && snapshot.rows <= 2 {
        // Hosts spawned by older Unpeel builds treat cols=0/rows=0 as a real
        // resize instead of "keep current size" and end up with a 1x1 grid.
        return Err(format!(
            "Session '{session_id}' is hosted by an older Unpeel build that cannot \
serve screen snapshots. Use read_output for this session, or restart it from Unpeel."
        ));
    }

    let body = snapshot_screen_text(&snapshot);
    Ok(format!(
        "screen {}x{} cursor=({},{}) scrollback_rows={} scroll_offset={}\n{}\n{}",
        snapshot.cols,
        snapshot.rows,
        snapshot.cursor_row,
        snapshot.cursor_col,
        snapshot.scrollback_rows,
        snapshot.scroll_offset_rows,
        "-".repeat(40),
        body.trim_end(),
    ))
}

fn tool_read_output(args: &Value) -> Result<String, String> {
    let session_id = required_str(args, "session_id")?;
    require_session(session_id, WriteAccess::Read)?;
    let tail_bytes = args
        .get("tail_bytes")
        .and_then(Value::as_u64)
        .map(|value| value as usize)
        .unwrap_or(READ_OUTPUT_DEFAULT_TAIL_BYTES)
        .clamp(1, READ_OUTPUT_MAX_TAIL_BYTES);
    let strip = args
        .get("strip_ansi")
        .and_then(Value::as_bool)
        .unwrap_or(true);

    let chunk =
        session_host::read_output_chunk(session_id, None, Some(tail_bytes), Some(tail_bytes))?;
    let text = String::from_utf8_lossy(&chunk.data);
    let text = if strip {
        strip_ansi(&text)
    } else {
        text.to_string()
    };
    Ok(format!(
        "output tail ({} bytes read, session {}):\n{}",
        chunk.data.len(),
        if chunk.exited { "exited" } else { "running" },
        text
    ))
}

fn tool_read_transcript(args: &Value) -> Result<String, String> {
    let session_id = required_str(args, "session_id")?;
    require_session(session_id, WriteAccess::Read)?;
    // The app-wide transcript settings are the defaults; explicit tool args win.
    let mut opts = load_transcript_settings();
    if let Some(n) = args.get("entries").and_then(Value::as_u64) {
        opts.max_entries = (n as usize).clamp(1, READ_TRANSCRIPT_MAX_ENTRIES);
    } else if opts.max_entries == 0 || opts.max_entries > READ_TRANSCRIPT_MAX_ENTRIES {
        // Whole-conversation (or oversized) defaults are capped for MCP reads,
        // which are meant to be a compact tail rather than a full export.
        opts.max_entries = READ_TRANSCRIPT_DEFAULT_ENTRIES;
    }
    if let Some(include_tools) = args.get("include_tools").and_then(Value::as_bool) {
        opts.include_tools = include_tools;
    }
    let entries = opts.max_entries;
    let collect_tools = opts.include_tools
        || opts.include_reasoning
        || opts.include_file_changes
        || opts.include_plan_updates;
    let manifest = load_manifest(session_id).ok_or_else(|| {
        format!("Unknown session id '{session_id}'. Use list_sessions to find valid targets.")
    })?;
    let snapshot = read_transcript_snapshot(&manifest, entries, collect_tools, None)?;
    if snapshot.entries.is_empty() {
        return Err(format!(
            "Found {} transcript at {}, but no readable user/assistant entries were found.",
            snapshot.provider, snapshot.path
        ));
    }

    let body = format_transcript_markdown(&snapshot, &opts);
    Ok(format!(
        "transcript provider={} source={} session={} path={}\n{}\n{}",
        snapshot.provider,
        snapshot.source,
        snapshot.provider_session_id.as_deref().unwrap_or("unknown"),
        snapshot.path,
        "-".repeat(40),
        body.trim_end()
    ))
}

fn tool_read_agent_transcript(args: &Value) -> Result<String, String> {
    let manifest = required_active_agent(args)?;
    let expected_ref = agent_ref_json(&manifest)
        .ok_or_else(|| "The agent occupant changed before transcript resolution.".to_string())?;
    require_transcript_bound_to_agent(&manifest)?;
    let mut forwarded = args.clone();
    if let Some(object) = forwarded.as_object_mut() {
        object.insert("session_id".into(), json!(manifest.session.id));
    }
    let transcript = tool_read_transcript(&forwarded)?;
    let current_ref = load_manifest(&manifest.session.id)
        .as_ref()
        .and_then(agent_ref_json);
    if current_ref.as_ref() != Some(&expected_ref) {
        return Err(
            "The agent occurrence changed while its transcript was being read. Call agents list again; refusing to return a conversation under a stale reference."
                .into(),
        );
    }
    Ok(transcript)
}

fn tool_wait_for_agent(args: &Value) -> Result<String, String> {
    let initial = required_active_agent(args)?;
    let expected_ref = agent_ref_json(&initial)
        .ok_or_else(|| "The agent occupant changed before the wait began.".to_string())?;
    let session_id = initial.session.id.clone();
    let desired = required_str(args, "status")?;
    if !valid_activity_status(desired) {
        return Err(format!(
            "Unsupported status {desired:?}; expected one of starting, working, blocked, done, idle, exited, unknown"
        ));
    }
    let timeout_ms = args
        .get("timeout_ms")
        .and_then(Value::as_u64)
        .unwrap_or(WAIT_DEFAULT_TIMEOUT_MS)
        .clamp(WAIT_MIN_TIMEOUT_MS, WAIT_MAX_TIMEOUT_MS);
    let started = Instant::now();
    loop {
        crate::mcp_cancel::bail_if_cancelled()?;
        let manifest = load_manifest(&session_id);
        let current_ref = manifest.as_ref().and_then(agent_ref_json);
        if current_ref.as_ref() != Some(&expected_ref) {
            if desired == "exited" {
                return Ok(format!(
                    "Agent in session {session_id} exited after {}ms.",
                    started.elapsed().as_millis()
                ));
            }
            return Err(format!(
                "Agent occurrence in session '{session_id}' ended or was replaced while waiting for {desired:?}. Call agents list again."
            ));
        }
        let manifest = manifest.expect("a matching agent_ref requires a manifest");
        let activity = load_activity_state();
        let current = activity_status_for_manifest(&activity, &manifest);
        if status_matches(&current, desired) {
            return Ok(format!(
                "Agent in session {session_id} reached status {current:?} after {}ms.",
                started.elapsed().as_millis()
            ));
        }
        if started.elapsed().as_millis() as u64 >= timeout_ms {
            return Err(format!(
                "Timed out after {timeout_ms}ms waiting for agent in session {session_id} to reach {desired:?}; current status is {current:?}."
            ));
        }
        thread::sleep(Duration::from_millis(WAIT_POLL_INTERVAL_MS));
    }
}

fn hosted_session_state_label(state: HostedSessionState) -> &'static str {
    match state {
        HostedSessionState::Running => "running",
        HostedSessionState::Exited => "exited",
    }
}
fn truncate_text(text: &str, max_chars: usize) -> String {
    let collapsed = text.trim();
    if collapsed.chars().count() <= max_chars {
        return collapsed.to_string();
    }
    let mut out = collapsed
        .chars()
        .take(max_chars.saturating_sub(3))
        .collect::<String>();
    out.push_str("...");
    out
}

fn compact_one_line(text: &str, max_chars: usize) -> String {
    truncate_text(
        &text.split_whitespace().collect::<Vec<_>>().join(" "),
        max_chars,
    )
}

fn compact_tail_lines(text: &str, max_lines: usize) -> Vec<String> {
    let lines: Vec<String> = text
        .lines()
        .map(str::trim_end)
        .filter(|line| !line.trim().is_empty())
        .map(|line| truncate_text(line, INSPECT_LINE_MAX_CHARS))
        .collect();
    let start = lines.len().saturating_sub(max_lines);
    lines[start..].to_vec()
}

/// Render a viewport snapshot to the plain-text screen form shared by
/// read_screen and wait_for_text (right-trimmed rows, newline-joined).
fn snapshot_screen_text(snapshot: &crate::terminal_viewport::TerminalViewportSnapshot) -> String {
    let mut body = String::new();
    for row in &snapshot.viewport_rows {
        body.push_str(row.text.trim_end());
        body.push('\n');
    }
    body
}

/// First line of `screen` containing `needle` under the given case rule.
/// `needle` must already be lowercased when `case_sensitive` is false.
fn find_matching_line<'a>(screen: &'a str, needle: &str, case_sensitive: bool) -> Option<&'a str> {
    screen.lines().find(|line| {
        if case_sensitive {
            line.contains(needle)
        } else {
            line.to_lowercase().contains(needle)
        }
    })
}

fn tool_wait_for_text(args: &Value) -> Result<String, String> {
    let session_id = required_str(args, "session_id")?;
    let needle = required_str(args, "text")?;
    require_session(session_id, WriteAccess::Read)?;
    let case_sensitive = args
        .get("case_sensitive")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let timeout_ms = args
        .get("timeout_ms")
        .and_then(Value::as_u64)
        .unwrap_or(WAIT_DEFAULT_TIMEOUT_MS)
        .clamp(WAIT_MIN_TIMEOUT_MS, WAIT_MAX_TIMEOUT_MS);

    let needle_cmp = if case_sensitive {
        needle.to_string()
    } else {
        needle.to_lowercase()
    };

    let started = std::time::Instant::now();
    let mut last_screen = String::new();
    loop {
        crate::mcp_cancel::bail_if_cancelled()?;
        match session_host::request_current_viewport_snapshot(session_id, 0, None) {
            Ok(snapshot) => {
                let screen = snapshot_screen_text(&snapshot);
                if let Some(line) = find_matching_line(&screen, &needle_cmp, case_sensitive) {
                    return Ok(format!(
                        "Found {needle:?} after {}ms on session {session_id}:\n{}",
                        started.elapsed().as_millis(),
                        line.trim_end(),
                    ));
                }
                last_screen = screen;
            }
            Err(error) => {
                // A snapshot failure usually means the host died mid-wait;
                // report the exit instead of spinning out the full timeout.
                match load_manifest(session_id) {
                    Some(manifest) if manifest.state == HostedSessionState::Running => {
                        // Transient (e.g. socket busy) — keep waiting.
                    }
                    Some(_) => {
                        return Err(format!(
                            "Session '{session_id}' exited before {needle:?} appeared \
(waited {}ms).",
                            started.elapsed().as_millis()
                        ));
                    }
                    None => {
                        return Err(format!(
                            "Session '{session_id}' disappeared while waiting: {error}"
                        ));
                    }
                }
            }
        }

        if started.elapsed().as_millis() as u64 >= timeout_ms {
            let tail: Vec<&str> = {
                let lines: Vec<&str> = last_screen
                    .lines()
                    .filter(|line| !line.trim().is_empty())
                    .collect();
                let start = lines.len().saturating_sub(WAIT_TIMEOUT_REPORT_LINES);
                lines[start..].to_vec()
            };
            return Err(format!(
                "Timed out after {timeout_ms}ms waiting for {needle:?} on session \
{session_id}. Final screen tail:\n{}",
                tail.join("\n")
            ));
        }
        thread::sleep(Duration::from_millis(WAIT_POLL_INTERVAL_MS));
    }
}

fn tool_wait_for_status(args: &Value) -> Result<String, String> {
    let session_id = required_str(args, "session_id")?;
    let desired = required_str(args, "status")?;
    if !valid_activity_status(desired) {
        return Err(format!(
            "Unsupported status {desired:?}; expected one of starting, working, blocked, done, idle, exited, unknown"
        ));
    }
    require_session(session_id, WriteAccess::Read)?;
    let timeout_ms = args
        .get("timeout_ms")
        .and_then(Value::as_u64)
        .unwrap_or(WAIT_DEFAULT_TIMEOUT_MS)
        .clamp(WAIT_MIN_TIMEOUT_MS, WAIT_MAX_TIMEOUT_MS);

    let started = std::time::Instant::now();
    loop {
        crate::mcp_cancel::bail_if_cancelled()?;
        let manifest = load_manifest(session_id).ok_or_else(|| {
            format!("Session '{session_id}' disappeared while waiting for status {desired:?}")
        })?;
        let activity = load_activity_state();
        let current = activity_status_for_manifest(&activity, &manifest);
        if status_matches(&current, desired) {
            let entry = activity_entry_for(&activity, session_id);
            return Ok(format!(
                "Session {session_id} reached status {current:?} after {}ms (unread={}, completed={}).",
                started.elapsed().as_millis(),
                entry.map(|entry| entry.unread).unwrap_or(false),
                entry.map(|entry| entry.completed).unwrap_or(false)
            ));
        }

        if started.elapsed().as_millis() as u64 >= timeout_ms {
            return Err(format!(
                "Timed out after {timeout_ms}ms waiting for session {session_id} to reach status {desired:?}; current status is {current:?}."
            ));
        }
        thread::sleep(Duration::from_millis(WAIT_POLL_INTERVAL_MS));
    }
}

fn tool_send_text(args: &Value) -> Result<String, String> {
    let session_id = required_str(args, "session_id")?;
    let text = required_str(args, "text")?;
    let submit = args.get("submit").and_then(Value::as_bool).unwrap_or(true);
    require_session(session_id, WriteAccess::Write)?;
    let target = load_manifest(session_id);

    let sanitized = sanitize_paste_text(text);
    if sanitized.is_empty() && !submit {
        return Err("Nothing to send: text is empty after removing control characters".into());
    }

    let envelope = if sanitized.is_empty() {
        None
    } else {
        send_text_envelope(caller_manifest().as_ref(), target.as_ref())
    };
    let delivered = match envelope.as_deref() {
        Some(header) => format!("{header}\n{sanitized}"),
        None => sanitized.clone(),
    };
    deliver_text_to_terminal(session_id, &delivered, submit)?;
    Ok(format!(
        "Sent {} characters to session {}{}{}",
        sanitized.chars().count(),
        session_id,
        if submit { " and pressed Enter" } else { "" },
        if envelope.is_some() {
            " (prefixed with your sender envelope so the receiving agent knows who is talking)"
        } else {
            ""
        }
    ))
}

// MARK: - Session schedules (`crate::schedules`)

fn schedule_timing_spec(args: &Value) -> crate::schedules::TimingSpec {
    let weekdays = match args.get("weekdays") {
        Some(Value::Array(days)) => days
            .iter()
            .filter_map(|day| match day {
                Value::String(text) => Some(text.clone()),
                Value::Number(number) => Some(number.to_string()),
                _ => None,
            })
            .collect(),
        Some(Value::String(text)) => text.split(',').map(|day| day.trim().to_string()).collect(),
        _ => Vec::new(),
    };
    let minutes = |key: &str| {
        args.get(key)
            .and_then(Value::as_u64)
            .map(|value| value.min(u64::from(u32::MAX)) as u32)
    };
    crate::schedules::TimingSpec {
        time: optional_trimmed_str(args, "time").map(str::to_string),
        weekdays,
        every_minutes: minutes("every_minutes"),
        at: optional_trimmed_str(args, "at").map(str::to_string),
        in_minutes: minutes("in_minutes"),
    }
}

/// Agents manage schedules that target their own session or that they made;
/// everything else is the user's.
fn caller_may_manage_schedule(caller_id: &str, schedule: &crate::schedules::Schedule) -> bool {
    schedule.session_id == caller_id || schedule.created_by == format!("session:{caller_id}")
}

fn schedule_receipt(verb: &str, schedule: &crate::schedules::Schedule) -> String {
    let next = match (schedule.enabled, schedule.next_run_at_ms) {
        (true, Some(next)) => format!("next run {}", crate::schedules::format_local(next)),
        _ => "paused".to_string(),
    };
    format!(
        "{verb} schedule {} ({}) for session {}; {next}. When due, the Host types the text into \
that session prefixed with '{} …'. Manage it with schedules / schedule (schedule_id) / \
unschedule.",
        schedule.id,
        schedule.timing.describe(),
        schedule.session_id,
        crate::schedules::envelope(schedule),
    )
}

fn invalid_schedule_session_id(session_id: &str) -> String {
    format!("Invalid session id '{session_id}'. Use list_sessions to find valid targets.")
}

/// A slash command another agent schedules into a Session would be headered
/// (never executed); refuse it up front so the agent knows.
fn reject_cross_session_slash_command(text: &str) -> Result<(), String> {
    if crate::schedules::is_slash_command(text) {
        return Err(
            "A scheduled slash command can only target your own session: in another \
session it would arrive as plain text, not run as a command."
                .into(),
        );
    }
    Ok(())
}

/// An agent changing what (or when) its schedule types into ANOTHER session
/// re-checks the same live write policy as send_text (prompting on Ask).
/// Unlike `require_session(Write)` it does not demand a running target, so a
/// schedule for a stopped session can still be edited.
fn require_schedule_write(caller_id: &str, target_id: &str) -> Result<(), String> {
    if load_manifest(target_id).is_none() {
        return Err(format!(
            "Unknown session id '{target_id}'. Use list_sessions to find valid targets."
        ));
    }
    let security = load_security();
    let caller = caller_manifest();
    if security.effective_role(caller.as_ref()) == McpRole::Off {
        return Err(read_denied_message());
    }
    match security.session_write_access(caller_id, target_id) {
        SessionWriteAccess::SelfDenied | SessionWriteAccess::Allowed => Ok(()),
        SessionWriteAccess::Denied => Err(write_denied_message()),
        SessionWriteAccess::ApprovalRequired => {
            request_write_approval(caller_id, target_id)?;
            crate::mcp_cancel::bail_if_cancelled()
        }
    }
}

fn tool_schedule_message(args: &Value) -> Result<String, String> {
    let caller_id = caller_manifest()
        .map(|manifest| manifest.session.id)
        .ok_or_else(read_denied_message)?;
    let now = crate::schedules::now_ms();
    let spec = schedule_timing_spec(args);

    if let Some(schedule_id) = optional_trimmed_str(args, "schedule_id") {
        let text = match optional_trimmed_str(args, "text") {
            Some(text) => Some(crate::schedules::validate_text(text)?),
            None => None,
        };
        let timing = if spec.is_empty() {
            None
        } else {
            Some(spec.resolve(now)?)
        };
        let enabled = args.get("enabled").and_then(Value::as_bool);
        // Preflight outside the lock (an approval prompt can block for
        // minutes): an edit that changes what or when this agent's schedule
        // types into ANOTHER session — anything but a pause — re-checks the
        // live write policy, and a slash command there is refused.
        let current = crate::schedules::load()?
            .schedules
            .into_iter()
            .find(|schedule| schedule.id == schedule_id)
            .ok_or_else(|| format!("No schedule '{schedule_id}'. Use action 'schedules'."))?;
        if !caller_may_manage_schedule(&caller_id, &current) {
            return Err(
                "That schedule belongs to the user: this session neither is its \
target nor created it."
                    .into(),
            );
        }
        let only_pauses = text.is_none() && timing.is_none() && enabled != Some(true);
        if current.session_id != caller_id && !only_pauses {
            if !crate::schedules::session_id_is_valid(&current.session_id) {
                return Err(invalid_schedule_session_id(&current.session_id));
            }
            let new_text = text.as_deref().unwrap_or(&current.text);
            reject_cross_session_slash_command(new_text)?;
            require_schedule_write(&caller_id, &current.session_id)?;
        }
        let updated = crate::schedules::edit(|file| {
            let schedule = file
                .schedules
                .iter_mut()
                .find(|schedule| schedule.id == schedule_id)
                .ok_or_else(|| format!("No schedule '{schedule_id}'. Use action 'schedules'."))?;
            // Re-checked under the lock: the target and creator cannot
            // have moved since the preflight.
            if !caller_may_manage_schedule(&caller_id, schedule)
                || schedule.session_id != current.session_id
            {
                return Err(
                    "That schedule changed while it was being edited; list schedules \
and try again."
                        .into(),
                );
            }
            if let Some(text) = text {
                // The target agent rewriting a schedule another agent left
                // for it now owns its words: the header must not name the
                // other agent as their author.
                if schedule.session_id == caller_id {
                    schedule.created_by = format!("session:{caller_id}");
                }
                schedule.text = text;
            }
            let retimed = timing.is_some();
            if let Some(timing) = timing {
                schedule.timing = timing;
            }
            if let Some(enabled) = enabled {
                schedule.enabled = enabled;
            }
            if retimed || (enabled == Some(true)) {
                schedule.next_run_at_ms = schedule.timing.next_after(now);
                if schedule.next_run_at_ms.is_none() {
                    return Err("That time is already in the past.".into());
                }
            }
            Ok(schedule.clone())
        })?;
        return Ok(schedule_receipt("Updated", &updated));
    }

    let text = required_str(args, "text")?;
    let target = optional_trimmed_str(args, "session_id")
        .map(str::to_string)
        .unwrap_or_else(|| caller_id.clone());
    if !crate::schedules::session_id_is_valid(&target) {
        return Err(invalid_schedule_session_id(&target));
    }
    if target != caller_id {
        reject_cross_session_slash_command(text)?;
    }
    if target == caller_id {
        // Scheduling for yourself is a delayed, user-visible reminder, not a
        // self-write loop: allowed without a prompt.
    } else {
        // Another session: the same live write policy (and prompt) as send_text.
        require_session(&target, WriteAccess::Write)?;
    }
    if load_manifest(&target).is_none() {
        return Err(format!(
            "Unknown session id '{target}'. Use list_sessions to find valid targets."
        ));
    }
    crate::schedules::require_agent_session(&target)?;
    let timing = spec.resolve(now)?;
    let created = crate::schedules::edit(|file| {
        crate::schedules::insert(
            file,
            crate::schedules::NewSchedule {
                session_id: target.clone(),
                text: text.to_string(),
                timing,
                created_by: format!("session:{caller_id}"),
            },
            now,
        )
    })?;
    Ok(schedule_receipt("Created", &created))
}

fn tool_list_schedules(args: &Value) -> Result<String, String> {
    let filter = optional_trimmed_str(args, "session_id");
    let file = crate::schedules::load()?;
    let listed: Vec<Value> = file
        .schedules
        .iter()
        .filter(|schedule| filter.is_none_or(|id| schedule.session_id == id))
        .map(crate::schedules::summary_json)
        .collect();
    if listed.is_empty() {
        return Ok("No schedules.".into());
    }
    serde_json::to_string_pretty(&json!({ "schedules": listed })).map_err(|e| e.to_string())
}

fn tool_remove_schedule(args: &Value) -> Result<String, String> {
    let caller_id = caller_manifest()
        .map(|manifest| manifest.session.id)
        .ok_or_else(read_denied_message)?;
    let schedule_id = required_str(args, "schedule_id")?;
    crate::schedules::edit(|file| {
        let index = file
            .schedules
            .iter()
            .position(|schedule| schedule.id == schedule_id)
            .ok_or_else(|| format!("No schedule '{schedule_id}'. Use action 'schedules'."))?;
        if !caller_may_manage_schedule(&caller_id, &file.schedules[index]) {
            return Err(
                "That schedule belongs to the user: this session neither is its \
target nor created it."
                    .into(),
            );
        }
        file.schedules.remove(index);
        Ok(())
    })?;
    Ok(format!("Removed schedule {schedule_id}."))
}

fn tool_send_keys(args: &Value) -> Result<String, String> {
    let session_id = required_str(args, "session_id")?;
    let keys = args
        .get("keys")
        .and_then(Value::as_array)
        .ok_or("send_keys requires a 'keys' array")?;
    if keys.is_empty() {
        return Err("send_keys requires at least one key".into());
    }
    if keys.len() > MAX_KEYS_PER_CALL {
        return Err(format!(
            "send_keys accepts at most {MAX_KEYS_PER_CALL} keys per call"
        ));
    }
    let delay_ms = args
        .get("delay_ms")
        .and_then(Value::as_u64)
        .unwrap_or(KEY_DELAY_DEFAULT_MS)
        .min(KEY_DELAY_MAX_MS);

    let mut sequences = Vec::with_capacity(keys.len());
    for key in keys {
        let key = key
            .as_str()
            .ok_or("send_keys 'keys' entries must be strings")?;
        let sequence = key_sequence(key).ok_or_else(|| format!("Unsupported key: {key:?}"))?;
        sequences.push(sequence);
    }

    require_session(session_id, WriteAccess::Write)?;
    for (index, sequence) in sequences.iter().enumerate() {
        if index > 0 && delay_ms > 0 {
            thread::sleep(Duration::from_millis(delay_ms));
            // A cancelled caller stops typing between keys, never mid-sequence.
            crate::mcp_cancel::bail_if_cancelled()?;
        }
        write_to_session(session_id, sequence)?;
    }
    Ok(format!(
        "Sent {} keys to session {}",
        sequences.len(),
        session_id
    ))
}

fn tool_list_group(args: &Value) -> Result<String, String> {
    let include_exited = args
        .get("include_exited")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let peers = group_peer_manifests_for_caller(include_exited, None)?;
    let activity = load_activity_state();
    let sessions: Vec<Value> = peers
        .iter()
        .map(|manifest| group_peer_status_json(manifest, &activity))
        .collect();
    let caller = caller_manifest().ok_or_else(|| {
        "The calling session is unknown, so its group cannot be resolved.".to_string()
    })?;
    let group_id = effective_group_id(&caller, &known_project_ids());
    serde_json::to_string_pretty(&json!({ "group_id": group_id, "sessions": sessions }))
        .map_err(|e| format!("Failed to encode group list: {e}"))
}

fn tool_report(args: &Value) -> Result<String, String> {
    let caller = caller_manifest()
        .ok_or_else(|| "report requires the calling session to have a manifest.".to_string())?;
    let target_session_id = required_str(args, "session_id")?;
    let target = load_manifest(target_session_id)
        .ok_or_else(|| format!("Session '{target_session_id}' is no longer available."))?;
    require_session(target_session_id, WriteAccess::Write)?;
    let report = build_session_report(args, &caller, &target)?;
    let submit = args.get("submit").and_then(Value::as_bool).unwrap_or(true);
    send_initial_text_to_session(target_session_id, &report, submit)?;
    Ok(format!(
        "Reported {} characters to session {}{}",
        sanitize_paste_text(&report).chars().count(),
        target_session_id,
        if submit { " and pressed Enter" } else { "" }
    ))
}

fn tool_list_presets(args: &Value) -> Result<String, String> {
    let project_id = resolve_project_id(args)?;
    let response = app_request("/mcp/list-presets", &json!({ "project_id": project_id }))?;
    serde_json::to_string_pretty(&response)
        .map_err(|e| format!("Failed to encode preset list: {e}"))
}

/// The calling session, when the user granted it the Create & remove role.
/// Re-read per call, so granting or revoking from the sidebar applies to an
/// already-connected agent without a restart.
fn require_manage_caller(refusal: fn() -> String) -> Result<HostedSessionManifest, String> {
    let caller = caller_manifest().ok_or_else(read_denied_message)?;
    if load_security()
        .effective_role(Some(&caller))
        .manages_sessions()
    {
        Ok(caller)
    } else {
        Err(refusal())
    }
}

/// The command a create call launches: an enabled preset by id or label
/// (project-scoped presets only within their project), a raw command, or
/// a plain shell when neither is given.
fn resolve_create_command(
    args: &Value,
    project_id: &str,
) -> Result<(String, Option<String>), String> {
    let preset = optional_trimmed_str(args, "preset");
    let command = optional_trimmed_str(args, "command");
    match (preset, command) {
        (Some(_), Some(_)) => Err("Pass either preset or command, not both.".into()),
        (None, Some(command)) => Ok((command.to_string(), None)),
        (None, None) => Ok((String::new(), None)),
        (Some(wanted), None) => {
            let state = crate::app_state::load().unwrap_or(Value::Null);
            let presets: Vec<crate::state::Preset> = state
                .get("presets")
                .cloned()
                .and_then(|raw| serde_json::from_value(raw).ok())
                .unwrap_or_default();
            let usable = presets.iter().filter(|preset| {
                preset.enabled
                    && preset
                        .project_id
                        .as_deref()
                        .is_none_or(|scope| scope == project_id)
            });
            // Project-scoped rows first so an override wins over its global twin.
            let mut ordered: Vec<&crate::state::Preset> = usable.collect();
            ordered.sort_by_key(|preset| preset.project_id.is_none());
            ordered
                .iter()
                .find(|preset| preset.id == wanted)
                .or_else(|| {
                    ordered
                        .iter()
                        .find(|preset| preset.label.eq_ignore_ascii_case(wanted))
                })
                .map(|preset| (preset.command.clone(), Some(preset.id.clone())))
                .ok_or_else(|| {
                    let labels: Vec<&str> =
                        ordered.iter().map(|preset| preset.label.as_str()).collect();
                    format!(
                        "No enabled preset {wanted:?} in this project. Available: {}.",
                        if labels.is_empty() {
                            "none".to_string()
                        } else {
                            labels.join(", ")
                        }
                    )
                })
        }
    }
}

/// Start a new session for a caller holding the Create & remove role. The
/// new session is stamped `spawned_by = <caller id>`, which is the only
/// thing that lets the same caller remove it later.
fn tool_create_session(args: &Value) -> Result<String, String> {
    let caller = require_manage_caller(creation_disabled_message)?;
    // Like `unpeel new --project`: desktop-owned projects never appear in
    // app-state's project list, so an explicit id is taken as given.
    let project_id = optional_trimmed_str(args, "project_id")
        .map(str::to_string)
        .unwrap_or_else(|| caller.session.project_id.clone());
    let (command, source_preset_id) = resolve_create_command(args, &project_id)?;
    let cwd = optional_trimmed_str(args, "cwd")
        .map(str::to_string)
        .unwrap_or_else(|| caller.cwd.clone());
    if !std::path::Path::new(&cwd).is_dir() {
        return Err(format!("cwd '{cwd}' is not a directory."));
    }
    let (label, custom_title) = match optional_trimmed_str(args, "label") {
        Some(label) => (label.to_string(), true),
        None => (crate::state::initial_session_label(&command, &cwd), false),
    };
    // Same checkout as the caller: keep its worktree identity with it.
    let same_checkout = cwd == caller.cwd && project_id == caller.session.project_id;
    let session = crate::state::SessionInfo {
        id: String::new(),
        project_id: project_id.clone(),
        label: label.clone(),
        custom_title,
        command: command.clone(),
        created_at: current_timestamp_ms(),
        owner_principal_id: caller.session.owner_principal_id.clone(),
        created_by_device_id: None,
        source_preset_id,
        tag_id: None,
        worktree_path: same_checkout
            .then(|| caller.session.worktree_path.clone())
            .flatten(),
        worktree_branch: same_checkout
            .then(|| caller.session.worktree_branch.clone())
            .flatten(),
        parent_session_id: None,
        spawned_by: Some(caller.session.id.clone()),
        role: None,
        task: None,
    };
    let session_id = crate::session_ops::spawn_session(session, &cwd, None, 120, 32)?;
    let ready = session_host::wait_until_ready(&session_id, Duration::from_secs(15));
    serde_json::to_string_pretty(&json!({
        "session_id": session_id,
        "label": label,
        "command": command,
        "cwd": cwd,
        "project_id": project_id,
        "state": if ready.is_ok() { "running" } else { "starting" },
        "created_by": caller.session.id,
        "note": "Use wait_for_text for the program's prompt before send_text; close removes it.",
    }))
    .map_err(|e| format!("Failed to encode create result: {e}"))
}

/// Remove a session the caller created. Sessions the user or another agent
/// created stay user-owned even under Create & remove.
fn tool_close_session(args: &Value) -> Result<String, String> {
    let caller = require_manage_caller(close_disabled_message)?;
    let target_id = required_str(args, "session_id")?.trim();
    if target_id == caller.session.id {
        return Err("A session cannot close itself. Ask the user to close it.".into());
    }
    let target = load_manifest(target_id).ok_or_else(|| {
        format!("Unknown session id '{target_id}'. Use list to find valid targets.")
    })?;
    if target.session.spawned_by.as_deref() != Some(caller.session.id.as_str()) {
        return Err(format!(
            "Session '{target_id}' was not created by this session, so it stays user-owned. \
Ask the user to close it."
        ));
    }
    crate::session_ops::remove_session(target_id)?;
    Ok(format!("Removed session {target_id}."))
}

/// Project to operate on: explicit argument, else the calling session's own
/// project (resolved from its manifest).
fn resolve_project_id(args: &Value) -> Result<String, String> {
    if let Some(project_id) = args
        .get("project_id")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
    {
        return Ok(project_id.to_string());
    }
    caller_manifest()
        .map(|manifest| manifest.session.project_id)
        .ok_or_else(|| {
            "No project_id given and the calling session has no manifest; pass project_id \
explicitly"
                .to_string()
        })
}

fn build_session_report(
    args: &Value,
    caller: &HostedSessionManifest,
    target: &HostedSessionManifest,
) -> Result<String, String> {
    let summary = required_str(args, "summary")?.trim();
    let status = optional_trimmed_str(args, "status").unwrap_or("update");
    if !matches!(status, "update" | "done" | "blocked") {
        return Err("report status must be one of: update, done, blocked".into());
    }

    let proof = optional_string_list(args, "proof")?;
    let changed_paths = optional_string_list(args, "changed_paths")?;
    let artifacts = optional_string_list(args, "artifacts")?;
    let blockers = optional_string_list(args, "blockers")?;
    let questions = optional_string_list(args, "questions")?;
    let next_steps = optional_string_list(args, "next_steps")?;

    let mut out = Vec::new();
    out.push("Session report.".to_string());
    out.push(String::new());
    out.push(format!("Status: {status}"));
    out.push(format!("From session: {}", caller.session.id));
    out.push(format!("From label: {}", caller.session.label));
    out.push(format!("To session: {}", target.session.id));
    if let Some(role) = caller.session.role.as_deref() {
        out.push(format!("Role: {role}"));
    }
    if let Some(task) = caller.session.task.as_deref() {
        out.push(format!("Task: {task}"));
    }

    push_text_section(&mut out, "Summary", summary);
    if let Some(details) = optional_trimmed_str(args, "details") {
        push_text_section(&mut out, "Details", details);
    }
    push_list_section(&mut out, "Proof", &proof);
    push_list_section(&mut out, "Changed paths", &changed_paths);
    push_list_section(&mut out, "Artifacts", &artifacts);
    push_list_section(&mut out, "Blockers", &blockers);
    push_list_section(&mut out, "Questions", &questions);
    push_list_section(&mut out, "Next steps", &next_steps);
    Ok(out.join("\n"))
}

fn push_text_section(out: &mut Vec<String>, title: &str, body: &str) {
    out.push(String::new());
    out.push(format!("{title}:"));
    out.push(body.trim().to_string());
}

fn push_list_section(out: &mut Vec<String>, title: &str, items: &[String]) {
    if items.is_empty() {
        return;
    }
    out.push(String::new());
    out.push(format!("{title}:"));
    for item in items {
        out.push(format!("- {item}"));
    }
}

fn optional_string_list(args: &Value, key: &str) -> Result<Vec<String>, String> {
    let Some(value) = args.get(key) else {
        return Ok(Vec::new());
    };
    let items = value
        .as_array()
        .ok_or_else(|| format!("'{key}' must be an array of strings"))?;
    let mut result = Vec::new();
    for item in items {
        let text = item
            .as_str()
            .ok_or_else(|| format!("'{key}' entries must be strings"))?
            .trim();
        if !text.is_empty() {
            result.push(text.to_string());
        }
    }
    Ok(result)
}

fn group_peer_manifests_for_caller(
    include_exited: bool,
    only_ids: Option<&HashSet<String>>,
) -> Result<Vec<HostedSessionManifest>, String> {
    let self_id = self_session_id().ok_or_else(|| {
        "The calling session is unknown, so its group cannot be resolved.".to_string()
    })?;
    let security = load_security();
    let caller = caller_manifest().ok_or_else(|| {
        "The calling session is unknown, so its group cannot be resolved.".to_string()
    })?;
    let known_projects = known_project_ids();
    let caller_group = effective_group_id(&caller, &known_projects);
    let mut peers: Vec<HostedSessionManifest> = session_host::list_manifests()
        .into_iter()
        .filter(|manifest| {
            manifest.session.id != self_id
                && effective_group_id(manifest, &known_projects) == caller_group
                && (include_exited || manifest.state == HostedSessionState::Running)
                && only_ids
                    .map(|ids| ids.contains(&manifest.session.id))
                    .unwrap_or(true)
                && security.permits_manifest(Some(&caller), manifest)
        })
        .collect();
    peers.sort_by(|a, b| b.session.created_at.cmp(&a.session.created_at));

    if let Some(only_ids) = only_ids {
        let found: HashSet<String> = peers
            .iter()
            .map(|manifest| manifest.session.id.clone())
            .collect();
        let missing: Vec<String> = only_ids
            .iter()
            .filter(|id| !found.contains(*id))
            .cloned()
            .collect();
        if !missing.is_empty() {
            return Err(format!(
                "These session_ids are not peers in the caller's current group: {}",
                missing.join(", ")
            ));
        }
    }

    Ok(peers)
}

fn group_peer_status_json(
    manifest: &HostedSessionManifest,
    activity: &HashMap<String, ActivityStateEntry>,
) -> Value {
    let session = &manifest.session;
    let activity_entry = activity_entry_for(activity, &session.id);
    json!({
        "id": session.id,
        "label": session.label,
        // Launch-command metadata, not occurrence-bound occupant identity
        // (that is the agents domain). Standalone group clients — the
        // unpeel-design "Send to agent" bridge — pick their target peer by
        // this field; removing it silently breaks them.
        "provider": provider_label_for_command(&session.command),
        "activity_status": activity_status_for_manifest(activity, manifest),
        "raw_status": activity_entry.and_then(|entry| entry.raw_status.as_deref()),
        "unread": activity_entry.map(|entry| entry.unread).unwrap_or(false),
        "completed": activity_entry.map(|entry| entry.completed).unwrap_or(false),
        "state": hosted_session_state_label(manifest.state),
        "command": session.command,
        "project_id": session.project_id,
        "group_id": effective_group_id(manifest, &known_project_ids()),
        "cwd": manifest.cwd,
        "worktree_branch": session.worktree_branch,
        "created_at": session.created_at,
        "spawned_by": session.spawned_by,
        "role": session.role,
        "task": session.task,
    })
}

/// POST a JSON payload to the desktop app's local bridge and return the JSON
/// response body. Hand-rolled HTTP/1.1 to match the hand-rolled server.
fn app_request(path: &str, payload: &Value) -> Result<Value, String> {
    app_request_with_timeout(path, payload, Duration::from_secs(20))
}

/// [`app_request`] with an explicit read timeout, for routes that wait on the
/// user (the write-approval dialog) rather than on the app.
pub(crate) fn app_request_with_timeout(
    path: &str,
    payload: &Value,
    read_timeout: Duration,
) -> Result<Value, String> {
    let ports = candidate_app_ports();
    if ports.is_empty() {
        return Err(
            "Unpeel desktop app is not reachable (no UNPEEL_APP_PORT and no ~/.unpeel/app-ports)"
                .into(),
        );
    }
    // Mint the shared token if this home never had one: the worker only
    // verifies (and lazily creates) it when a request arrives, so a fresh
    // workspace home reached its first approval prompt with no file at all.
    let token = crate::mcp_auth::ensure_auth_token()
        .map_err(|e| format!("Failed to read MCP auth token: {e}"))?;
    bridge_request_over(
        &ports,
        path,
        &payload.to_string(),
        token.trim(),
        read_timeout,
    )
}

/// Try each candidate port in order until one serves the bridge route.
///
/// The session env can outlive an app restart, so the launch-time port may
/// be dead; fall back to the current instance's advertised port. A listener
/// that answers 404 is a client-only frontend that does not serve the bridge
/// at all, so keep looking for the Host.
fn bridge_request_over(
    ports: &[u16],
    path: &str,
    body: &str,
    token: &str,
    read_timeout: Duration,
) -> Result<Value, String> {
    use std::net::TcpStream;

    let mut last_error = String::new();
    let mut outcome = None;
    for candidate in ports {
        let stream = match TcpStream::connect(("127.0.0.1", *candidate)) {
            Ok(connected) => connected,
            Err(error) => {
                last_error =
                    format!("Unpeel desktop app is not reachable on port {candidate}: {error}");
                continue;
            }
        };
        let (status, response) =
            bridge_exchange(stream, *candidate, path, body, token, read_timeout)?;
        outcome = Some((status, response));
        if status == 404 {
            last_error = "Unpeel app rejected the request (404): not found".to_string();
            continue;
        }
        break;
    }
    let (status, response) = outcome.ok_or(last_error)?;

    if status != 200 {
        let message = response
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("bridge request failed");
        return Err(format!(
            "Unpeel app rejected the request ({status}): {message}"
        ));
    }
    Ok(response)
}

/// One bridge round trip on an already-connected loopback stream.
fn bridge_exchange(
    mut stream: std::net::TcpStream,
    port: u16,
    path: &str,
    body: &str,
    token: &str,
    read_timeout: Duration,
) -> Result<(u16, Value), String> {
    use std::io::{BufRead, BufReader, Read};

    stream
        .set_read_timeout(Some(read_timeout))
        .and_then(|_| stream.set_write_timeout(Some(Duration::from_secs(5))))
        .map_err(|e| format!("Failed to configure bridge connection: {e}"))?;

    let request = format!(
        "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\n{}: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        crate::mcp_auth::MCP_AUTH_HEADER,
        token,
        body.len(),
    );
    std::io::Write::write_all(&mut stream, request.as_bytes())
        .map_err(|e| format!("Failed to send bridge request: {e}"))?;

    let mut reader = BufReader::new(stream);
    let mut status_line = String::new();
    reader
        .read_line(&mut status_line)
        .map_err(|e| format!("Failed to read bridge response: {e}"))?;
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse().ok())
        .ok_or_else(|| format!("Invalid bridge response: {status_line:?}"))?;

    let mut content_length: Option<usize> = None;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).is_err() || line.trim().is_empty() {
            break;
        }
        if let Some(value) = line.to_lowercase().strip_prefix("content-length:") {
            content_length = value.trim().parse().ok();
        }
    }
    let mut body = Vec::new();
    match content_length {
        Some(length) => {
            body.resize(length, 0);
            reader
                .read_exact(&mut body)
                .map_err(|e| format!("Failed to read bridge response body: {e}"))?;
        }
        None => {
            let _ = reader.read_to_end(&mut body);
        }
    }
    let response: Value =
        serde_json::from_slice(&body).map_err(|e| format!("Invalid bridge response body: {e}"))?;
    Ok((status, response))
}

fn candidate_app_ports() -> Vec<u16> {
    let mut ports = Vec::new();
    // The workspace Host worker (`unpeel serve`) owns hooks, approvals, and
    // the `/mcp/*` bridge; a client-only app registers a loopback port in
    // `app-ports` too, but it serves none of those routes.
    if let Some(port) = serve_hook_port() {
        ports.push(port);
    }
    if let Ok(value) = std::env::var("UNPEEL_APP_PORT") {
        let trimmed = value.trim();
        if !trimmed.is_empty() && !trimmed.starts_with("${") {
            if let Ok(port) = trimmed.parse() {
                ports.push(port);
            }
        }
    }
    // The native app registers in the app-ports broadcast registry; try the
    // newest registration first.
    if let Ok(raw) = std::fs::read_to_string(crate::app_paths::unpeel_home().join("app-ports")) {
        for line in raw.lines().rev() {
            if let Ok(port) = line.trim().parse() {
                if !ports.contains(&port) {
                    ports.push(port);
                }
            }
        }
    }
    ports
}

/// Hook port of the workspace Host worker, from its `serve.json`.
fn serve_hook_port() -> Option<u16> {
    let raw = std::fs::read_to_string(crate::app_paths::unpeel_home().join("serve.json")).ok()?;
    let value: Value = serde_json::from_str(&raw).ok()?;
    let port = value.get("hookPort")?.as_u64()?;
    u16::try_from(port).ok().filter(|port| *port != 0)
}

#[derive(PartialEq)]
enum WriteAccess {
    Read,
    Write,
}

fn require_session(session_id: &str, access: WriteAccess) -> Result<(), String> {
    let manifest = load_manifest(session_id).ok_or_else(|| {
        format!("Unknown session id '{session_id}'. Use list_sessions to find valid targets.")
    })?;
    let security = load_security();
    let caller = caller_manifest();
    if !security.permits_manifest(caller.as_ref(), &manifest) {
        return Err(read_denied_message());
    }
    if access == WriteAccess::Write {
        // Checked before the approval path so a dead target never shows the
        // user an approval dialog for input that could not be delivered.
        if manifest.state != HostedSessionState::Running {
            return Err(format!(
                "Session '{session_id}' has exited and cannot receive input."
            ));
        }
        // Every write to another session consults the same app-wide policy.
        // Sidebar groups are organizational and never bypass approval.
        let caller_id = caller
            .as_ref()
            .map(|manifest| manifest.session.id.clone())
            .ok_or_else(read_denied_message)?;
        match security.session_write_access(&caller_id, session_id) {
            SessionWriteAccess::SelfDenied => {
                return Err("Refusing to write into the calling session's own terminal \
(that would type into the agent that issued this tool call). Target a different session."
                    .into());
            }
            SessionWriteAccess::Allowed => {}
            SessionWriteAccess::Denied => return Err(write_denied_message()),
            SessionWriteAccess::ApprovalRequired => {
                request_write_approval(&caller_id, session_id)?;
                // The dialog can outlive the agent's interest: an approval
                // that lands after the client cancelled this call must not
                // still type into the target.
                crate::mcp_cancel::bail_if_cancelled()?;
            }
        }
    }
    Ok(())
}

/// Ask the user — through the desktop app's approval dialog — to allow the
/// caller writing into another session. Blocks until the user answers
/// or the bridge times out (~2 minutes). On approval the app persists the
/// caller→target pair into `mcp_write_approvals`, so later writes to the same
/// pair pass without asking again.
fn request_write_approval(caller_id: &str, target_id: &str) -> Result<(), String> {
    let response = app_request_with_timeout(
        "/mcp/approve-write",
        &json!({
            "caller_session_id": caller_id,
            "target_session_id": target_id,
        }),
        Duration::from_secs(130),
    )
    .map_err(|error| {
        format!(
            "Writing to session '{target_id}' requires the user's approval, but the approval \
prompt did not complete: {error}. If the dialog is still open on the desktop, the user can \
answer it and you can retry once; otherwise ask the user to approve the write or to change \
Settings ▸ Agent access ▸ Writing to other sessions."
        )
    })?;
    if response.get("approved").and_then(Value::as_bool) == Some(true) {
        return Ok(());
    }
    if response.get("timedOut").and_then(Value::as_bool) == Some(true) {
        return Err(format!(
            "Nobody answered the approval prompt for writing to session '{target_id}' within \
2 minutes, so nothing was sent. The prompt appears in the Unpeel window on the target \
Session's pane and on a paired phone. Tell the user it is waiting for their approval, then \
retry once."
        ));
    }
    Err(
        "The user declined this write. Do not retry on your own — you can still read the \
session; ask the user if they want to approve future writes (or change Settings ▸ Agent access \
▸ Writing to other sessions)."
            .into(),
    )
}

fn load_manifest(session_id: &str) -> Option<HostedSessionManifest> {
    if session_id.is_empty()
        || session_id.contains('/')
        || session_id.contains("..")
        || session_id.contains('\\')
    {
        return None;
    }
    let raw = std::fs::read(session_host::manifest_path(session_id)).ok()?;
    serde_json::from_slice(&raw).ok()
}

fn write_to_session(session_id: &str, data: &str) -> Result<(), String> {
    session_host::send_command(
        session_id,
        &SessionHostCommand::Write {
            data: data.to_string(),
            write_id: None,
        },
    )
}

/// Single delivery choke point for typing an inter-session message into a
/// target session's terminal (the proven bracketed-paste + settle + double
/// Enter recipe). Terminal-to-terminal is today's only message channel; when
/// other channels exist (Slack↔terminal — see
/// the private "sessions-mcp-channels" design record), routing on the message's channel
/// happens above this function, and the sender/channel envelope is prepended
/// to `sanitized` before it reaches the paste. Callers pass already-sanitized
/// text (`sanitize_paste_text`) and must have passed the write gate.
fn deliver_text_to_terminal(session_id: &str, sanitized: &str, submit: bool) -> Result<(), String> {
    crate::session_input::deliver_sanitized_text(session_id, sanitized, submit)
}

fn send_initial_text_to_session(session_id: &str, text: &str, submit: bool) -> Result<(), String> {
    let sanitized = sanitize_paste_text(text);
    if sanitized.is_empty() && !submit {
        return Err("initial prompt is empty after removing control characters".into());
    }

    let started = Instant::now();
    loop {
        match require_session(session_id, WriteAccess::Write)
            .and_then(|_| deliver_text_to_terminal(session_id, &sanitized, submit))
        {
            Ok(()) => return Ok(()),
            Err(error) => {
                if started.elapsed().as_millis() as u64 >= START_MESSAGE_TIMEOUT_MS {
                    return Err(error);
                }
                thread::sleep(Duration::from_millis(START_MESSAGE_POLL_MS));
                crate::mcp_cancel::bail_if_cancelled()?;
            }
        }
    }
}

pub fn self_session_id() -> Option<String> {
    env_session_id().or_else(ancestral_session_id)
}

fn env_session_id() -> Option<String> {
    let value = std::env::var("UNPEEL_SESSION_ID").ok()?;
    let trimmed = value.trim();
    // An unexpanded "${UNPEEL_SESSION_ID}" literal means the launcher did not
    // substitute the variable; treat it as unknown rather than a real id.
    if trimmed.is_empty() || trimmed.starts_with("${") {
        return None;
    }
    Some(trimmed.to_string())
}

/// Some launchers (cursor-agent) spawn MCP stdio servers with a stripped
/// environment, so `UNPEEL_SESSION_ID` never reaches this process even though
/// the agent itself runs inside a hosted session. Recover the identity from
/// process ancestry instead: the hosted login shell (`manifest.pid`) is an
/// ancestor of every process the session's agent starts. Only a
/// `PidIdentity::Matches` ancestor counts — a recycled pid or an unverifiable
/// legacy manifest must never grant another session's identity.
fn ancestral_session_id() -> Option<String> {
    static RESOLVED: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    if let Some(id) = RESOLVED.get() {
        return Some(id.clone());
    }

    // Cache only a successful lookup. The hosted child can start cursor-agent
    // just before the Host replaces its preliminary manifest pid with the
    // child's pid; caching that brief miss would leave the MCP process
    // unauthorized for its entire lifetime.
    let manifests = running_manifests_unrefreshed();
    let found = session_for_ancestors(std::process::id(), parent_pid_of, &manifests)?;
    let id = RESOLVED.get_or_init(|| found).clone();
    trace(&format!(
        "recovered caller identity from process ancestry self={id} pid={}",
        std::process::id()
    ));
    Some(id)
}

/// Raw manifest scan without the health-refresh pass `list_manifests` runs —
/// identity resolution must not rewrite manifests as a side effect.
fn running_manifests_unrefreshed() -> Vec<HostedSessionManifest> {
    let Ok(entries) = std::fs::read_dir(crate::app_paths::app_sessions_root()) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| std::fs::read(entry.path().join("manifest.json")).ok())
        .filter_map(|raw| serde_json::from_slice::<HostedSessionManifest>(&raw).ok())
        .filter(|manifest| manifest.state == HostedSessionState::Running)
        .collect()
}

fn parent_pid_of(pid: u32) -> Option<u32> {
    let output = std::process::Command::new("ps")
        .args(["-p", &pid.to_string(), "-o", "ppid="])
        .output()
        .ok()?;
    String::from_utf8_lossy(&output.stdout).trim().parse().ok()
}

fn session_for_ancestors(
    start: u32,
    parent_of: impl Fn(u32) -> Option<u32>,
    manifests: &[HostedSessionManifest],
) -> Option<String> {
    const MAX_ANCESTOR_HOPS: u32 = 12;
    let by_pid: HashMap<u32, &HostedSessionManifest> = manifests
        .iter()
        .filter_map(|manifest| manifest.pid.map(|pid| (pid, manifest)))
        .collect();
    let mut current = start;
    for _ in 0..MAX_ANCESTOR_HOPS {
        if let Some(manifest) = by_pid.get(&current) {
            if session_host::manifest_pid_identity(manifest) == session_host::PidIdentity::Matches {
                return Some(manifest.session.id.clone());
            }
        }
        match parent_of(current) {
            Some(parent) if parent > 1 => current = parent,
            _ => return None,
        }
    }
    None
}

fn required_str<'a>(args: &'a Value, key: &str) -> Result<&'a str, String> {
    args.get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| format!("Missing required string argument '{key}'"))
}

fn optional_trimmed_str<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

fn key_sequence(key: &str) -> Option<String> {
    let normalized = key.trim().to_ascii_lowercase();
    let sequence = match normalized.as_str() {
        "enter" | "return" => "\r",
        "tab" => "\t",
        "shift+tab" | "backtab" => "\x1b[Z",
        "space" => " ",
        "esc" | "escape" => "\x1b",
        "up" => "\x1b[A",
        "down" => "\x1b[B",
        "right" => "\x1b[C",
        "left" => "\x1b[D",
        "home" => "\x1b[H",
        "end" => "\x1b[F",
        "pageup" | "page_up" => "\x1b[5~",
        "pagedown" | "page_down" => "\x1b[6~",
        "backspace" => "\x7f",
        "delete" | "del" => "\x1b[3~",
        _ => {
            if let Some(rest) = normalized.strip_prefix("ctrl+") {
                let mut chars = rest.chars();
                if let (Some(c), None) = (chars.next(), chars.next()) {
                    if c.is_ascii_lowercase() {
                        return Some(((c as u8 - b'a' + 1) as char).to_string());
                    }
                }
                return None;
            }
            let mut chars = key.chars();
            if let (Some(c), None) = (chars.next(), chars.next()) {
                if !c.is_control() {
                    return Some(c.to_string());
                }
            }
            return None;
        }
    };
    Some(sequence.to_string())
}

pub(crate) fn strip_ansi(text: &str) -> String {
    enum State {
        Ground,
        Escape,
        Csi,
        Osc,
        OscEscape,
    }

    let mut state = State::Ground;
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match state {
            State::Ground => match c {
                '\u{1b}' => state = State::Escape,
                '\r' => out.push('\n'),
                c if !c.is_control() || matches!(c, '\n' | '\t') => out.push(c),
                _ => {}
            },
            State::Escape => match c {
                '[' => state = State::Csi,
                // DCS, APC, SOS, PM are ST-terminated strings like OSC
                // (e.g. kitty-graphics probes: `ESC _ G ... ESC \`).
                ']' | 'P' | '_' | 'X' | '^' => state = State::Osc,
                _ => state = State::Ground,
            },
            State::Csi => {
                if ('\u{40}'..='\u{7e}').contains(&c) {
                    state = State::Ground;
                }
            }
            State::Osc => match c {
                '\u{07}' => state = State::Ground,
                '\u{1b}' => state = State::OscEscape,
                _ => {}
            },
            State::OscEscape => {
                state = if c == '\\' { State::Ground } else { State::Osc };
            }
        }
    }

    // TUI repaints leave long runs of blank lines once escapes are stripped.
    let mut collapsed = String::with_capacity(out.len());
    let mut blank_run = 0usize;
    for line in out.lines() {
        if line.trim().is_empty() {
            blank_run += 1;
            if blank_run > 2 {
                continue;
            }
        } else {
            blank_run = 0;
        }
        collapsed.push_str(line);
        collapsed.push('\n');
    }
    collapsed
}

fn trace(message: &str) {
    let path = crate::app_paths::unpeel_home()
        .join("hooks")
        .join("trace.log");
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(file, "{} mcp-host {}", current_timestamp_ms(), message);
    }
}

#[cfg(test)]
mod tests {
    /// One-shot loopback listener that answers every request with a fixed
    /// HTTP response; the join handle reports whether it was ever hit.
    fn bridge_stub(
        status: &'static str,
        body: &'static str,
    ) -> (u16, std::thread::JoinHandle<bool>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let port = listener.local_addr().expect("local addr").port();
        let handle = std::thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else {
                return false;
            };
            let mut request = [0u8; 4096];
            let _ = stream.read(&mut request);
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(response.as_bytes()).is_ok()
        });
        (port, handle)
    }

    #[test]
    fn bridge_skips_listeners_that_do_not_serve_the_route() {
        // A client-only app registers its loopback port in `app-ports` but
        // serves no `/mcp/*` routes; the Host worker behind it must still win.
        let (client_only, hit_client) = bridge_stub("404 Not Found", r#"{"error":"not found"}"#);
        let (host, hit_host) = bridge_stub("200 OK", r#"{"ok":true}"#);

        let response = super::bridge_request_over(
            &[client_only, host],
            "/mcp/approve-write",
            "{}",
            "token",
            std::time::Duration::from_secs(5),
        )
        .expect("the Host answers after the client-only listener 404s");

        assert_eq!(response["ok"], true);
        assert!(hit_client.join().expect("client stub thread"));
        assert!(hit_host.join().expect("host stub thread"));
    }

    #[test]
    fn bridge_reports_404_when_no_candidate_serves_the_route() {
        let (client_only, hit_client) = bridge_stub("404 Not Found", r#"{"error":"not found"}"#);

        let error = super::bridge_request_over(
            &[client_only],
            "/mcp/approve-write",
            "{}",
            "token",
            std::time::Duration::from_secs(5),
        )
        .expect_err("a lone 404 listener is still a failure");

        assert!(error.contains("404"), "{error}");
        assert!(hit_client.join().expect("client stub thread"));
    }

    use crate::state::SessionInfo;
    use crate::transcripts::{
        collect_transcript_entries, resume_id_from_command, TranscriptProvider,
    };
    use std::path::Path;

    use super::*;

    fn transcript_provider(slug: &str) -> TranscriptProvider {
        TranscriptProvider::for_legacy_slug(slug).expect("test provider is registered")
    }

    fn test_manifest(
        id: &str,
        project_id: &str,
        cwd: &Path,
        command: &str,
    ) -> HostedSessionManifest {
        HostedSessionManifest {
            session: SessionInfo {
                id: id.to_string(),
                project_id: project_id.to_string(),
                label: command.to_string(),
                custom_title: false,
                command: command.to_string(),
                created_at: 1,
                owner_principal_id: None,
                created_by_device_id: None,
                source_preset_id: None,
                tag_id: None,
                worktree_path: None,
                worktree_branch: None,
                parent_session_id: None,
                spawned_by: None,
                role: None,
                task: None,
            },
            cwd: cwd.to_string_lossy().to_string(),
            state: HostedSessionState::Running,
            pid: Some(42),
            pid_started_at: None,
            host_pid: None,
            host_pid_started_at: None,
            exit_code: None,
            host_build_id: None,
            host_protocol_version: None,
            has_been_written_to: true,
            provider_session_id: None,
            provider_transcript_path: None,
            managed_storage_path: None,
            resume_failure_markers: Vec::new(),
            runtime: None,
            runtime_launch_generation: 0,
            runtime_launch_pending: false,
            runtime_launched_at: None,
            agent_returned_to_shell_at: None,
            runtime_launch_output_offset: 0,
            mcp_enabled: None,
            browser_mcp_enabled: None,
            computer_mcp_enabled: None,
            mcp_client_registered: false,
            browser_client_registered: false,
            computer_client_registered: false,
            menu_prompt_active: false,
            screen_activity: None,
            program_status: None,
            terminal_modes: None,
            screen_changed_at: None,
            detected_local_urls: Vec::new(),
            heartbeat_at: 1,
            updated_at: 1,
        }
    }

    fn observed_agent_manifest(
        command: &str,
        runtime_id: &str,
        pid_started_at: Option<u64>,
    ) -> HostedSessionManifest {
        let mut manifest = test_manifest("agent", "project", Path::new("/tmp"), command);
        manifest.runtime = Some(session_host::HostedSessionRuntime {
            current_observation: Some(crate::runtime_observer::ActiveRuntimeObservation {
                runtime_id: runtime_id.to_string(),
                pid: 4242,
                pid_started_at,
                process_group_id: 4242,
                process_name: runtime_id.to_string(),
                argv: Some(vec![runtime_id.to_string()]),
            }),
        });
        manifest.runtime_launch_generation = 7;
        manifest
    }

    #[test]
    fn agent_refs_pin_the_complete_live_process_occurrence() {
        let manifest = observed_agent_manifest("claude", "claude", Some(12_345));
        let reference = agent_ref_json(&manifest).expect("modern observation is bindable");
        assert_eq!(reference["session_id"], "agent");
        assert_eq!(reference["runtime_id"], "claude");
        assert_eq!(reference["pid"], 4242);
        assert_eq!(reference["pid_started_at"], 12_345);
        assert_eq!(reference["runtime_launch_generation"], 7);

        let legacy = observed_agent_manifest("claude", "claude", None);
        assert!(agent_ref_json(&legacy).is_none());
        assert!(
            agent_context_json(&legacy, &HashMap::new()).is_none(),
            "an observation without process-start identity must remain a Session, not a falsely occurrence-bound agent"
        );
    }

    #[test]
    fn agent_transcripts_refuse_a_different_live_runtime_occupant() {
        let mismatch = observed_agent_manifest("claude", "codex", Some(12_345));
        let error = require_transcript_bound_to_agent(&mismatch).unwrap_err();
        assert!(error.contains("possibly different agent's conversation"));
        assert_eq!(
            transcript_binding_json(&mismatch)["bound_to_active_agent"],
            false
        );

        let bound = observed_agent_manifest("claude", "claude", Some(12_345));
        require_transcript_bound_to_agent(&bound).expect("matching launch/runtime is bound");
        assert_eq!(
            transcript_binding_json(&bound)["bound_to_active_agent"],
            true
        );
    }

    #[test]
    fn ancestry_fallback_identifies_start_time_verified_ancestor() {
        let self_pid = std::process::id();
        let mut manifest = test_manifest("ancestral", "p", Path::new("/tmp"), "cursor-agent");
        manifest.pid = Some(self_pid);
        manifest.pid_started_at = session_host::process_start_time_ms(self_pid);
        let found = session_for_ancestors(self_pid, |_| None, &[manifest]);
        assert_eq!(found.as_deref(), Some("ancestral"));
    }

    #[test]
    fn ancestry_fallback_walks_up_through_parents() {
        let self_pid = std::process::id();
        let mut manifest = test_manifest("ancestral", "p", Path::new("/tmp"), "cursor-agent");
        manifest.pid = Some(self_pid);
        manifest.pid_started_at = session_host::process_start_time_ms(self_pid);
        // Fake MCP-child pid whose only ancestor is this test process.
        let child_pid = u32::MAX;
        let found = session_for_ancestors(
            child_pid,
            |pid| (pid == child_pid).then_some(self_pid),
            &[manifest],
        );
        assert_eq!(found.as_deref(), Some("ancestral"));
    }

    #[test]
    fn ancestry_fallback_rejects_recycled_pid() {
        let self_pid = std::process::id();
        let mut manifest = test_manifest("recycled", "p", Path::new("/tmp"), "cursor-agent");
        manifest.pid = Some(self_pid);
        // A start time far from the live process's proves the recorded child
        // is gone and this pid was recycled; identity must not transfer.
        manifest.pid_started_at = session_host::process_start_time_ms(self_pid)
            .map(|started_at| started_at.saturating_add(3_600_000));
        let found = session_for_ancestors(self_pid, |_| None, &[manifest]);
        assert_eq!(found, None);
    }

    #[test]
    fn ancestry_fallback_fails_closed_on_unverifiable_legacy_manifest() {
        let self_pid = std::process::id();
        let mut manifest = test_manifest(
            "legacy-unverifiable-zz",
            "p",
            Path::new("/tmp"),
            "cursor-agent",
        );
        manifest.pid = Some(self_pid);
        manifest.pid_started_at = None;
        let found = session_for_ancestors(self_pid, |_| None, &[manifest]);
        assert_eq!(found, None);
    }

    #[test]
    fn initialize_echoes_protocol_version_and_advertises_tools() {
        let response = handle_message(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "protocolVersion": "2025-03-26" },
        }))
        .expect("initialize must produce a response");
        assert_eq!(response["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(response["result"]["serverInfo"]["name"], "unpeel");
        assert!(response["result"]["capabilities"]["tools"].is_object());
        assert!(response["result"].get("resultType").is_none());
    }

    fn modern_meta(version: &str) -> Value {
        json!({
            "io.modelcontextprotocol/protocolVersion": version,
            "io.modelcontextprotocol/clientInfo": {
                "name": "unpeel-test",
                "version": "1",
            },
            "io.modelcontextprotocol/clientCapabilities": {},
        })
    }

    #[test]
    fn modern_discovery_is_stateless_private_and_zero_ttl() {
        let response = handle_message(&json!({
            "jsonrpc": "2.0",
            "id": "discover",
            "method": "server/discover",
            "params": { "_meta": modern_meta(MODERN_PROTOCOL_VERSION) },
        }))
        .expect("discover response");
        assert_eq!(response["result"]["resultType"], "complete");
        assert_eq!(
            response["result"]["supportedVersions"],
            json!([MODERN_PROTOCOL_VERSION])
        );
        assert_eq!(response["result"]["ttlMs"], 0);
        assert_eq!(response["result"]["cacheScope"], "private");
        assert_eq!(
            response["result"]["_meta"]["io.modelcontextprotocol/serverInfo"]["name"],
            SERVER_NAME
        );
    }

    #[test]
    fn modern_requests_validate_version_and_required_capabilities() {
        let missing = handle_message(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "server/discover",
            "params": {},
        }))
        .unwrap();
        assert_eq!(missing["error"]["code"], -32602);

        let unsupported = handle_message(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/list",
            "params": { "_meta": modern_meta("2099-01-01") },
        }))
        .unwrap();
        assert_eq!(unsupported["error"]["code"], -32022);
        assert_eq!(unsupported["error"]["data"]["requested"], "2099-01-01");

        let modern = handle_message(&json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/list",
            "params": { "_meta": modern_meta(MODERN_PROTOCOL_VERSION) },
        }))
        .unwrap();
        assert_eq!(modern["result"]["resultType"], "complete");
        assert_eq!(modern["result"]["ttlMs"], 0);
        assert_eq!(modern["result"]["cacheScope"], "private");
    }

    #[test]
    fn notifications_get_no_response() {
        assert!(handle_message(&json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized",
        }))
        .is_none());
    }

    #[test]
    fn tools_list_exposes_one_action_tool_per_domain() {
        // tools/list output depends on the ambient caller's manifest (the
        // test process may itself run inside a hosted session), so assert
        // the advertised set is drawn from the domain tools…
        let response = handle_message(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/list",
        }))
        .expect("tools/list must produce a response");
        for tool in response["result"]["tools"].as_array().unwrap() {
            let name = tool["name"].as_str().unwrap();
            assert!(
                name == AGENTS_TOOL
                    || name == SESSIONS_TOOL
                    || name == WORKSPACE_TOOL
                    || name == ARTIFACTS_TOOL
                    || name == BROWSER_TOOL,
                "unexpected advertised tool {name}"
            );
        }

        // …and validate the domain tool shapes directly, environment-free.
        let tools = [
            agents_tool_definition(),
            sessions_tool_definition(),
            workspace_tool_definition(),
            artifacts_tool_definition(),
            browser_tool_definition(),
        ];
        for tool in &tools {
            assert!(tool["inputSchema"]["type"] == "object");
            assert!(tool["description"].as_str().unwrap().len() > 20);
            assert_eq!(tool["inputSchema"]["required"], json!(["action"]));
            let actions = tool["inputSchema"]["properties"]["action"]["enum"]
                .as_array()
                .expect("action enum");
            assert!(actions.iter().any(|action| action == "help"));
        }

        let agents = &tools[0];
        let actions = agents["inputSchema"]["properties"]["action"]["enum"]
            .as_array()
            .unwrap();
        for expected in ["list", "get", "read_transcript", "wait"] {
            assert!(
                actions.iter().any(|action| action == expected),
                "missing agents action {expected}"
            );
        }
        for removed in ["wait_group", "summarize_group"] {
            assert!(
                !actions.iter().any(|action| action == removed),
                "removed agents action {removed} is still advertised"
            );
        }

        let sessions = &tools[1];
        let actions = sessions["inputSchema"]["properties"]["action"]["enum"]
            .as_array()
            .unwrap();
        for expected in ["list", "inspect", "send_text", "report"] {
            assert!(
                actions.iter().any(|action| action == expected),
                "missing sessions action {expected}"
            );
        }
        // create/close are advertised to everyone so a role granted
        // mid-session works without a reconnect; the call-time gate refuses
        // them unless the user granted Create & remove.
        for expected in ["create", "close"] {
            assert!(actions.iter().any(|action| action == expected));
        }
        // Groups do not grant authority.
        for removed in [
            "list_group",
            "report_to_group",
            "start_session",
            "delegate_task",
        ] {
            assert!(
                !actions.iter().any(|action| action == removed),
                "removed sessions action {removed} is still advertised"
            );
        }
        assert!(sessions["inputSchema"]["properties"]["summary"].is_object());

        let workspace = &tools[2];
        let actions = workspace["inputSchema"]["properties"]["action"]["enum"]
            .as_array()
            .unwrap();
        for expected in ["list_presets", "create_worktree", "list_worktrees"] {
            assert!(actions.iter().any(|action| action == expected));
        }

        let artifacts = &tools[3];
        assert!(artifacts["inputSchema"]["properties"]["action"]["enum"]
            .as_array()
            .unwrap()
            .iter()
            .any(|action| action == "add_to_gallery"));

        let browser = &tools[4];
        let actions = browser["inputSchema"]["properties"]["action"]["enum"]
            .as_array()
            .unwrap();
        for expected in ["open", "snapshot", "click", "screenshot", "context"] {
            assert!(
                actions.iter().any(|action| action == expected),
                "missing browser action {expected}"
            );
        }
    }

    #[test]
    fn every_browser_action_parameter_is_declared_on_the_unified_tool() {
        // The unified `browser` schema is closed (additionalProperties:false),
        // so a strict client refuses any parameter it does not declare. Every
        // parameter of the per-action tool an action forwards to must be
        // listed, or that action is uncallable (request_takeover's `reason`
        // was missing in 0.8.0 before release).
        let unified = browser_tool_definition();
        let declared = unified["inputSchema"]["properties"].as_object().unwrap();
        let legacy = crate::browser_mcp::tool_definitions();
        for action in BROWSER_ACTIONS {
            let name = format!("browser_{action}");
            let Some(definition) = legacy.iter().find(|d| d["name"] == name.as_str()) else {
                panic!("browser action {action} has no {name} tool");
            };
            if let Some(properties) = definition["inputSchema"]["properties"].as_object() {
                for parameter in properties.keys() {
                    assert!(
                        declared.contains_key(parameter),
                        "browser action {action}: parameter {parameter} is not declared on the unified tool"
                    );
                }
            }
        }
    }

    #[test]
    fn advertised_schema_stays_within_the_context_budget() {
        // The point of the unified surface: the whole advertised schema must
        // stay small. Measured over every domain definition explicitly
        // (the registered tool list is caller-dependent and could hide domains in
        // the test environment). If this fails, trim descriptions or move
        // detail into `action: "help"` — do not raise the ceiling casually.
        // Reference: the two pre-unification servers alone cost ~15.8 KB.
        let all_domains = vec![
            agents_tool_definition(),
            sessions_tool_definition(),
            workspace_tool_definition(),
            artifacts_tool_definition(),
            browser_tool_definition(),
        ];
        let serialized = serde_json::to_string(&all_domains).unwrap();
        assert!(
            serialized.len() < 16 * 1024,
            "advertised tool schemas grew to {} bytes (~{} tokens); keep the surface terse",
            serialized.len(),
            serialized.len() / 4
        );

        // Each domain also stays individually lean.
        for definition in &all_domains {
            let size = serde_json::to_string(definition).unwrap().len();
            assert!(
                size < 4 * 1024,
                "{} schema grew to {size} bytes; move detail into help",
                definition["name"]
            );
        }
    }

    #[test]
    fn registration_domain_mask_overrides_broader_manifest_grants() {
        let mut manifest = test_manifest("masked", "project", Path::new("/tmp"), "kiro-cli");
        manifest.mcp_enabled = Some(true);
        manifest.browser_mcp_enabled = Some(true);
        manifest.computer_mcp_enabled = Some(true);
        let domains = McpDomainMask {
            sessions: true,
            agents: false,
            workspace: false,
            artifacts: false,
            browser: true,
            computer: false,
        };

        let names = tool_definitions_for_manifest(Some(&manifest), domains)
            .into_iter()
            .filter_map(|tool| tool["name"].as_str().map(str::to_string))
            .collect::<Vec<_>>();
        assert_eq!(names, vec![SESSIONS_TOOL, BROWSER_TOOL]);

        let denied = tools_call_with_domains(
            &json!({ "name": COMPUTER_TOOL, "arguments": { "action": "help" } }),
            domains,
        )
        .expect("domain denial is an MCP tool result");
        assert_eq!(denied["isError"], true);
        assert!(denied["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("not enabled for this MCP registration"));

        let denied = tools_call_with_domains(
            &json!({ "name": SKILLS_TOOL, "arguments": { "action": "help" } }),
            domains,
        )
        .expect("a retired domain is an MCP tool result");
        assert_eq!(denied["isError"], true);
        assert!(denied["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("not enabled for this MCP registration"));

        let denied = tools_call_with_domains(
            &json!({
                "name": SESSIONS_TOOL,
                "arguments": { "action": "read_transcript", "session_id": "cached" }
            }),
            domains,
        )
        .expect("decode-only mixed action is still an MCP tool result");
        assert_eq!(denied["isError"], true);
        assert!(denied["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("not enabled for this MCP registration"));
    }

    #[test]
    fn sessions_actions_route_to_the_legacy_handlers() {
        // Unknown action: helpful error naming the valid actions.
        let err = run_tool("sessions", &json!({ "action": "explode" }))
            .expect_err("unknown action must fail");
        assert!(err.contains("Unknown sessions action"));
        assert!(err.contains("help"));

        // Missing action: names the parameter and the options.
        let err = run_tool("sessions", &json!({})).expect_err("missing action must fail");
        assert!(err.contains("action"));

        // Every advertised action resolves to a handler or help.
        for (action, legacy) in SESSIONS_ACTIONS {
            assert!(
                legacy_sessions_action(legacy) == Some(*action),
                "round-trip failed for {action}"
            );
        }
    }

    #[test]
    fn worktree_access_parses_leniently() {
        assert!(worktree_access_enabled(
            &json!({ "mcp_worktree_access": true })
        ));
        assert!(!worktree_access_enabled(
            &json!({ "mcp_worktree_access": false })
        ));
        assert!(!worktree_access_enabled(&json!({})));
        assert!(!worktree_access_enabled(
            &json!({ "mcp_worktree_access": "yes" })
        ));
        assert!(!worktree_access_enabled(&Value::Null));
    }

    #[test]
    fn browser_action_validation_is_helpful() {
        let err = run_tool("browser", &json!({ "action": "teleport" }))
            .expect_err("unknown action must fail");
        assert!(err.contains("Unknown browser action"));
        assert!(err.contains("snapshot"));
    }

    #[test]
    fn help_actions_render_per_action_docs_without_a_caller_gate() {
        // help must work even with no session identity (that is the point:
        // discoverability before/despite gating).
        let sessions_help_text =
            run_tool("sessions", &json!({ "action": "help" })).expect("sessions help");
        for expected in ["send_text", "wait_for_status", "report"] {
            assert!(
                sessions_help_text.contains(expected),
                "sessions help missing {expected}"
            );
        }
        assert!(!sessions_help_text.contains("### list_group"));
        assert!(!sessions_help_text.contains("### report_to_group"));
        // Lifecycle actions are documented, including the role they need.
        assert!(sessions_help_text.contains("### create"));
        assert!(sessions_help_text.contains("### close"));
        assert!(sessions_help_text.contains("Create & remove"));

        let one = run_tool(
            "sessions",
            &json!({ "action": "help", "help_for": "send_keys" }),
        )
        .expect("scoped sessions help");
        assert!(one.contains("send_keys"));
        assert!(!one.contains("### report"));

        let agents_help_text =
            run_tool("agents", &json!({ "action": "help" })).expect("agents help");
        for expected in ["list", "get", "read_transcript", "wait"] {
            assert!(agents_help_text.contains(&format!("### {expected}")));
        }
        assert!(!agents_help_text.contains("wait_group"));
        assert!(!agents_help_text.contains("summarize_group"));

        let browser_help_text =
            run_tool("browser", &json!({ "action": "help" })).expect("browser help");
        for expected in ["open", "snapshot", "click", "screenshot"] {
            assert!(
                browser_help_text.contains(expected),
                "browser help missing {expected}"
            );
        }

        let missing = run_tool(
            "browser",
            &json!({ "action": "help", "help_for": "teleport" }),
        )
        .expect("help for unknown action still answers");
        assert!(missing.contains("No such browser action"));

        for retired in ["apps", "skills"] {
            let error = run_tool(retired, &json!({ "action": "help" }))
                .expect_err("retired domains answer with an error");
            assert!(error.contains("have been removed"), "{error}");
        }
    }

    #[test]
    fn legacy_tool_names_still_dispatch() {
        // Stale clients (sessions launched before the unified surface) call
        // the old names; every legacy name must still resolve to a handler.
        // No tool is invoked here: the test environment may itself be a
        // hosted Unpeel session, so a live call could really list sessions.
        for definition in legacy_sessions_tool_definitions() {
            let legacy = definition["name"].as_str().unwrap();
            assert!(
                legacy_sessions_action(legacy).is_some(),
                "legacy tool {legacy} lost its dispatch mapping"
            );
        }

        let err = run_tool("nonsense_tool", &json!({})).expect_err("unknown tool must fail");
        assert!(err.contains("Unknown tool"));
        assert!(err.contains("'sessions'"));

        // These group-wide aggregators never shipped, so they are removed
        // outright rather than kept as decode-only aliases.
        for removed in [
            "wait_for_group",
            "summarize_group",
            "wait_for_children",
            "summarize_children",
        ] {
            assert_eq!(legacy_sessions_action(removed), None);
            assert!(run_tool(removed, &json!({}))
                .expect_err("removed tool must not dispatch")
                .contains("Unknown tool"));
        }
    }

    #[test]
    fn creation_tools_are_refused_when_called_blind() {
        // Even if a stale client calls a removed creation tool by name, it is
        // refused rather than silently doing nothing.
        for name in ["start_session", "delegate_task", "delegate_batch"] {
            let err = run_tool(name, &json!({ "command": "claude" }))
                .expect_err("creation tool must be refused");
            assert!(
                err.contains("cannot create sessions"),
                "unexpected error for {name}: {err}"
            );
        }

        // No calling session at all: refused before any lookup.
        assert!(tool_close_session(&json!({ "session_id": "peer" })).is_err());
        assert!(tool_create_session(&json!({ "command": "true" })).is_err());
    }

    #[test]
    fn transcript_defaults_are_low_context() {
        assert_eq!(READ_TRANSCRIPT_DEFAULT_ENTRIES, 5);
        let tools = legacy_sessions_tool_definitions();
        let read_transcript = tools
            .iter()
            .find(|tool| tool["name"] == "read_transcript")
            .expect("read_transcript tool must exist");
        assert!(
            read_transcript["inputSchema"]["properties"]["include_tools"]["description"]
                .as_str()
                .unwrap()
                .contains("Settings default")
        );
        assert!(initialize_result(&json!({}))["instructions"]
            .as_str()
            .unwrap()
            .contains("Sidebar groups are organizational only"));
        assert!(initialize_result(&json!({}))["instructions"]
            .as_str()
            .unwrap()
            .contains("call sessions current"));
    }

    #[test]
    fn session_report_is_structured() {
        let mut caller = test_manifest("caller", "p", Path::new("/tmp/p"), "codex");
        caller.session.role = Some("Reviewer".to_string());
        caller.session.task = Some("Check the implementation".to_string());
        let target = test_manifest("target", "p", Path::new("/tmp/p"), "claude");

        let report = build_session_report(
            &json!({
                "status": "done",
                "summary": "Looks correct.",
                "proof": ["cargo test -p unpeel-core mcp_host"],
                "changed_paths": ["crates/unpeel-core/src/mcp_host.rs"],
            }),
            &caller,
            &target,
        )
        .expect("report must build");

        assert!(report.contains("Status: done"));
        assert!(report.contains("Role: Reviewer"));
        assert!(report.contains("Task: Check the implementation"));
        assert!(report.contains("Summary:"));
        assert!(report.contains("cargo test -p unpeel-core mcp_host"));
    }

    #[test]
    fn unknown_method_returns_method_not_found() {
        let response = handle_message(&json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "resources/list",
        }))
        .expect("unknown method must produce an error response");
        assert_eq!(response["error"]["code"], -32601);
    }

    #[test]
    fn unknown_tool_returns_tool_error_result() {
        let response = handle_message(&json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": { "name": "definitely_not_a_tool", "arguments": {} },
        }))
        .expect("tools/call must produce a response");
        assert_eq!(response["result"]["isError"], true);
    }

    #[test]
    fn key_sequences_cover_navigation_and_control_keys() {
        assert_eq!(key_sequence("enter").as_deref(), Some("\r"));
        assert_eq!(key_sequence("down").as_deref(), Some("\x1b[B"));
        assert_eq!(key_sequence("up").as_deref(), Some("\x1b[A"));
        assert_eq!(key_sequence("shift+tab").as_deref(), Some("\x1b[Z"));
        assert_eq!(key_sequence("ctrl+c").as_deref(), Some("\x03"));
        assert_eq!(key_sequence("ctrl+r").as_deref(), Some("\x12"));
        assert_eq!(key_sequence("esc").as_deref(), Some("\x1b"));
        assert_eq!(key_sequence("1").as_deref(), Some("1"));
        assert_eq!(key_sequence("Y").as_deref(), Some("Y"));
        assert_eq!(key_sequence("ctrl+shift+x"), None);
        assert_eq!(key_sequence("madeup"), None);
    }

    #[test]
    fn paste_text_is_sanitized_and_wrapped() {
        let sanitized = sanitize_paste_text("hi\r\nthere\x1b[31m end\x07");
        assert_eq!(sanitized, "hi\nthere[31m end");
        assert_eq!(encode_bracketed_paste("hello"), "\x1b[200~hello\x1b[201~");
    }

    #[test]
    fn strip_ansi_removes_escapes_and_collapses_blank_runs() {
        let stripped = strip_ansi("\x1b[2J\x1b[Ha\x1b]0;title\x07b\r\n\n\n\n\nc");
        assert_eq!(stripped, "ab\n\n\nc\n");
    }

    #[test]
    fn transcript_command_parsing_detects_provider_and_resume_ids() {
        assert_eq!(
            transcript_provider_for_command("claude --dangerously-skip-permissions"),
            Some(transcript_provider("claude"))
        );
        assert_eq!(
            transcript_provider_for_command("/tmp/bin/codex resume 019abc"),
            Some(transcript_provider("codex"))
        );
        assert_eq!(
            resume_id_from_command(transcript_provider("claude"), "claude --resume abc-123"),
            Some("abc-123".to_string())
        );
        assert_eq!(
            resume_id_from_command(transcript_provider("claude"), "claude --resume=abc-456"),
            Some("abc-456".to_string())
        );
        assert_eq!(
            resume_id_from_command(
                transcript_provider("codex"),
                "codex --dangerously-bypass-approvals-and-sandbox resume 019abc"
            ),
            Some("019abc".to_string())
        );
        assert_eq!(
            resume_id_from_command(transcript_provider("codex"), "codex resume --last"),
            None
        );
        assert_eq!(
            resume_id_from_command(
                transcript_provider("codex"),
                "codex --dangerously-bypass-approvals-and-sandbox resume --last"
            ),
            None
        );
    }

    #[test]
    fn codex_transcript_entries_are_compact_and_deduped() {
        let raw = r#"
{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"fix it"}]}}
{"type":"event_msg","payload":{"type":"user_message","message":"fix it"}}
{"type":"response_item","payload":{"type":"function_call","call_id":"c1","name":"exec_command","arguments":"{\"cmd\":\"cargo test\"}"}}
{"type":"response_item","payload":{"type":"function_call_output","call_id":"c1","output":"Process exited with code 0\nall good"}}
{"type":"event_msg","payload":{"type":"agent_message","message":"Done."}}
"#;
        let entries = collect_transcript_entries(transcript_provider("codex"), raw, true);
        assert_eq!(entries[0].role, "User");
        assert_eq!(entries[0].text, "fix it");
        assert!(entries
            .iter()
            .any(|entry| entry.text.contains("cargo test")));
        assert_eq!(entries.last().unwrap().text, "Done.");
        assert_eq!(
            entries
                .iter()
                .filter(|entry| entry.role == "User" && entry.text == "fix it")
                .count(),
            1
        );
    }

    #[test]
    fn codex_transcript_entries_drop_bootstrap_noise_and_hide_tools_by_default() {
        let raw = r##"
{"type":"event_msg","payload":{"type":"user_message","message":"# AGENTS.md instructions for /tmp/repo\nFollow these rules."}}
{"type":"event_msg","payload":{"type":"user_message","message":"<environment_context>\n  <cwd>/tmp/repo</cwd>\n</environment_context>"}}
{"type":"event_msg","payload":{"type":"user_message","message":"fix the broken prompt\n\n[sent from Unpeel session_id=\"caller-1\"]"}}
{"type":"response_item","payload":{"type":"function_call","call_id":"c1","name":"exec_command","arguments":"{\"cmd\":\"cargo test\"}"}}
{"type":"response_item","payload":{"type":"function_call_output","call_id":"c1","output":"test output"}}
{"type":"event_msg","payload":{"type":"agent_message","message":"Patched."}}
"##;

        let entries = collect_transcript_entries(transcript_provider("codex"), raw, false);
        assert_eq!(entries.len(), 2);
        assert_eq!(
            (entries[0].role, entries[0].text.as_str()),
            ("User", "fix the broken prompt")
        );
        assert_eq!(
            (entries[1].role, entries[1].text.as_str()),
            ("Assistant", "Patched.")
        );

        let entries_with_tools =
            collect_transcript_entries(transcript_provider("codex"), raw, true);
        assert!(entries_with_tools
            .iter()
            .any(|entry| entry.role == "Tool" && entry.text.contains("cargo test")));
        assert!(!entries_with_tools
            .iter()
            .any(|entry| entry.text.contains("AGENTS.md")));
    }

    #[test]
    fn claude_transcript_entries_skip_internal_user_wrappers() {
        let raw = r#"
{"type":"user","userType":"external","message":{"role":"user","content":[{"type":"text","text":"hello claude"}]}}
{"type":"user","message":{"role":"user","content":"<local-command-stdout>noise</local-command-stdout>"}}
{"type":"assistant","message":{"content":[{"type":"text","text":"hello back"},{"type":"tool_use","id":"t1","name":"Read","input":{"file_path":"src/main.rs"}}]}}
{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"file contents"}]}}
"#;
        let entries = collect_transcript_entries(transcript_provider("claude"), raw, true);
        assert!(entries.iter().any(|entry| entry.text == "hello claude"));
        assert!(!entries
            .iter()
            .any(|entry| entry.text.contains("local-command")));
        assert!(entries
            .iter()
            .any(|entry| entry.text.contains("src/main.rs")));
        assert!(entries
            .iter()
            .any(|entry| entry.text.contains("hello back")));
    }

    #[test]
    fn manifest_lookup_rejects_path_traversal() {
        assert!(load_manifest("../other").is_none());
        assert!(load_manifest("a/b").is_none());
        assert!(load_manifest("").is_none());
    }

    fn security(grants: HashMap<String, McpGrant>) -> McpSecurity {
        McpSecurity {
            grants,
            default_grant: McpGrant::default(),
            write_access: crate::state::McpNonChildWriteAccess::Ask,
            write_approvals: HashMap::new(),
        }
    }

    fn grant(role: McpRole, reach: McpScope) -> McpGrant {
        McpGrant { role, reach }
    }

    #[test]
    fn reads_are_open_across_all_sessions() {
        // The core of the model: any enabled caller reads ANY session — its
        // own project, another project, no relation at all. Only an unknown
        // caller (no manifest) reads nothing.
        let security = security(HashMap::new());
        let caller = test_manifest("caller", "p", Path::new("/tmp/p"), "claude");
        let same_project = test_manifest("same", "p", Path::new("/tmp/p"), "codex");
        let other_project = test_manifest("other", "q", Path::new("/tmp/q"), "codex");
        assert_eq!(security.effective_role(Some(&caller)), McpRole::Read);
        assert!(security.permits_manifest(Some(&caller), &same_project));
        assert!(security.permits_manifest(Some(&caller), &other_project));
        assert!(!security.permits_manifest(None, &same_project));
        assert_eq!(security.effective_role(None), McpRole::Off);
    }

    #[test]
    fn current_access_contract_has_no_group_capability() {
        let security = security(HashMap::new());
        let caller = test_manifest("caller", "p", Path::new("/tmp/p"), "claude");
        let access = current_session_access_json(&security, &caller);
        assert_eq!(access["role"], "read");
        assert_eq!(access["can_read_sessions"], true);
        assert_eq!(access["can_create_sessions"], false);
        assert_eq!(access["can_close_sessions"], false);
        assert_eq!(access["write_policy"], "ask");
        assert!(access.get("can_control_group").is_none());
        assert!(access.get("can_read_project_sessions").is_none());
    }

    #[test]
    fn current_access_reports_the_sidebar_role() {
        let caller = test_manifest("caller", "p", Path::new("/tmp/p"), "claude");
        let writer = security(HashMap::from([(
            "caller".to_string(),
            grant(McpRole::Write, McpScope::Project),
        )]));
        let access = current_session_access_json(&writer, &caller);
        assert_eq!(access["role"], "send");
        assert_eq!(access["write_policy"], "allow");
        assert_eq!(access["can_create_sessions"], false);

        let mut manager = security(HashMap::from([(
            "caller".to_string(),
            grant(McpRole::Manage, McpScope::Project),
        )]));
        let access = current_session_access_json(&manager, &caller);
        assert_eq!(access["role"], "manage");
        assert_eq!(access["can_create_sessions"], true);
        assert_eq!(access["can_close_sessions"], true);
        manager.write_access = crate::state::McpNonChildWriteAccess::Deny;
        let access = current_session_access_json(&manager, &caller);
        assert_eq!(access["write_policy"], "deny");
    }

    #[test]
    fn elevated_roles_skip_the_ask_prompt_but_not_never_allow() {
        let mut security = security(HashMap::from([
            (
                "writer".to_string(),
                grant(McpRole::Write, McpScope::Project),
            ),
            (
                "manager".to_string(),
                grant(McpRole::Manage, McpScope::Project),
            ),
        ]));
        for caller in ["writer", "manager"] {
            assert_eq!(
                security.session_write_access(caller, "peer"),
                SessionWriteAccess::Allowed
            );
            assert_eq!(
                security.session_write_access(caller, caller),
                SessionWriteAccess::SelfDenied
            );
        }
        assert_eq!(
            security.session_write_access("reader", "peer"),
            SessionWriteAccess::ApprovalRequired
        );
        security.write_access = crate::state::McpNonChildWriteAccess::Deny;
        assert_eq!(
            security.session_write_access("manager", "peer"),
            SessionWriteAccess::Denied,
            "Never allow stays the master disable"
        );
    }

    #[test]
    fn internal_off_grant_denies_a_caller() {
        // Off is internal now, but the gate still treats it as no access —
        // an explicit per-session Off override wins over the default grant.
        let security = security(HashMap::from([(
            "caller".to_string(),
            grant(McpRole::Off, McpScope::Project),
        )]));
        let caller = test_manifest("caller", "p", Path::new("/tmp/p"), "claude");
        let target = test_manifest("target", "p", Path::new("/tmp/p"), "codex");
        assert_eq!(security.effective_role(Some(&caller)), McpRole::Off);
        assert!(!security.permits_manifest(Some(&caller), &target));
    }

    #[test]
    fn scheduled_delivery_write_check_never_prompts() {
        let mut security = security(HashMap::new());
        // Ask with no remembered approval: a delivery is not allowed.
        assert!(!security.write_allowed_without_prompt("caller", "peer"));
        security.write_approvals =
            HashMap::from([("caller".to_string(), vec!["peer".to_string()])]);
        assert!(security.write_allowed_without_prompt("caller", "peer"));
        assert!(!security.write_allowed_without_prompt("caller", "other"));
        // Never allow wins over the remembered pair (re-granting resumes).
        security.write_access = crate::state::McpNonChildWriteAccess::Deny;
        assert!(!security.write_allowed_without_prompt("caller", "peer"));
        security.write_access = crate::state::McpNonChildWriteAccess::Allow;
        assert!(security.write_allowed_without_prompt("caller", "other"));
        // A caller whose access is Off writes nothing, even under Allow.
        security
            .grants
            .insert("caller".to_string(), grant(McpRole::Off, McpScope::Project));
        assert!(!security.write_allowed_without_prompt("caller", "other"));
    }

    #[test]
    fn cross_session_slash_command_schedules_are_refused() {
        assert!(reject_cross_session_slash_command("/compact").is_err());
        assert!(reject_cross_session_slash_command("  /loop 5m x").is_err());
        assert!(reject_cross_session_slash_command("check /var/log").is_ok());
    }

    #[test]
    fn write_access_is_group_agnostic_and_pair_scoped() {
        let mut security = security(HashMap::new());
        let caller = test_manifest("caller", "p", Path::new("/tmp/p"), "claude");
        let peer = test_manifest("peer", "p", Path::new("/tmp/p"), "codex");
        let other = test_manifest("other", "q", Path::new("/tmp/q"), "codex");
        assert!(security.permits_manifest(Some(&caller), &other));
        assert_eq!(
            security.session_write_access("caller", &peer.session.id),
            SessionWriteAccess::ApprovalRequired,
            "same-group peers must not bypass approval"
        );
        assert_eq!(
            security.session_write_access("caller", &other.session.id),
            SessionWriteAccess::ApprovalRequired
        );
        assert_eq!(
            security.session_write_access("caller", "caller"),
            SessionWriteAccess::SelfDenied
        );

        security.write_approvals =
            HashMap::from([("caller".to_string(), vec![peer.session.id.clone()])]);
        assert_eq!(
            security.session_write_access("caller", &peer.session.id),
            SessionWriteAccess::Allowed
        );
        assert_eq!(
            security.session_write_access("caller", &other.session.id),
            SessionWriteAccess::ApprovalRequired
        );

        security.write_access = crate::state::McpNonChildWriteAccess::Deny;
        assert_eq!(
            security.session_write_access("caller", &peer.session.id),
            SessionWriteAccess::Denied,
            "Never allow overrides remembered approvals"
        );
        security.write_access = crate::state::McpNonChildWriteAccess::Allow;
        assert_eq!(
            security.session_write_access("caller", &other.session.id),
            SessionWriteAccess::Allowed
        );
    }

    #[test]
    fn send_text_envelopes_every_inter_session_message() {
        let caller = test_manifest("caller", "p", Path::new("/tmp/p"), "claude");
        let peer = test_manifest("peer", "p", Path::new("/tmp/p"), "codex");
        let other = test_manifest("other", "q", Path::new("/tmp/q"), "codex");

        for target in [&peer, &other] {
            assert_eq!(
                send_text_envelope(Some(&caller), Some(target)).as_deref(),
                Some("[message from id:caller, channel: terminal]")
            );
        }
        // Unknown sender or target cannot be attributed.
        assert!(send_text_envelope(None, Some(&peer)).is_none());
        assert!(send_text_envelope(Some(&caller), None).is_none());
    }

    #[test]
    fn write_pair_approvals_are_directional_and_per_target() {
        let mut security = security(HashMap::new());
        security.write_approvals =
            HashMap::from([("caller".to_string(), vec!["target".to_string()])]);
        assert!(security.write_pair_approved("caller", "target"));
        // Approving caller→target does not approve the reverse direction…
        assert!(!security.write_pair_approved("target", "caller"));
        // …nor a different target for the same caller.
        assert!(!security.write_pair_approved("caller", "other"));
    }

    #[test]
    fn nonchild_write_access_parses_leniently_and_defaults_to_ask() {
        use crate::state::McpNonChildWriteAccess as Policy;
        assert_eq!(Policy::from_state_str("deny"), Policy::Deny);
        assert_eq!(Policy::from_state_str(" ALLOW "), Policy::Allow);
        assert_eq!(Policy::from_state_str("ask"), Policy::Ask);
        // Unknown/malformed values must never silently widen or lock access.
        assert_eq!(Policy::from_state_str("bogus"), Policy::Ask);
        assert_eq!(Policy::default(), Policy::Ask);
    }

    #[test]
    fn path_detection_drives_paste_settle_delay() {
        assert!(looks_like_it_contains_a_path("look at src/lib/foo.ts"));
        assert!(!looks_like_it_contains_a_path("fix the login bug"));
    }

    #[test]
    fn wait_matching_is_case_insensitive_by_default() {
        let screen = "❯ npm test\nAll Tests PASSED (42)\n";
        // Caller lowercases the needle for the insensitive path.
        assert_eq!(
            find_matching_line(screen, "tests passed", false),
            Some("All Tests PASSED (42)")
        );
        assert_eq!(find_matching_line(screen, "tests passed", true), None);
        assert_eq!(
            find_matching_line(screen, "Tests PASSED", true),
            Some("All Tests PASSED (42)")
        );
        assert_eq!(find_matching_line(screen, "no such text", false), None);
    }

    #[test]
    fn wait_for_text_validates_arguments_and_session() {
        // Missing text argument fails before touching any session.
        let result = tool_wait_for_text(&json!({ "session_id": "nope" }));
        assert!(result.unwrap_err().contains("'text'"));
        // Unknown session fails fast, not after the timeout.
        let result = tool_wait_for_text(&json!({
            "session_id": "definitely-not-a-session",
            "text": "ready",
        }));
        assert!(result.unwrap_err().contains("Unknown session id"));
    }

    #[test]
    fn done_and_idle_are_equivalent_settled_states() {
        // The core fix: a finished turn reads as `done` (unread) or `idle`
        // (observed) depending on UI focus the agent can't control, so waits
        // must treat them as one target — for every provider.
        assert!(status_matches("idle", "done"));
        assert!(status_matches("done", "idle"));
        assert!(status_matches("idle", "idle"));
        assert!(status_matches("done", "done"));
        assert!(status_matches("working", "working"));
        // Not equivalent to unrelated states.
        assert!(!status_matches("working", "idle"));
        assert!(!status_matches("blocked", "done"));
    }

    #[test]
    fn wait_for_status_validates_arguments_and_session() {
        let result = tool_wait_for_status(&json!({ "session_id": "nope" }));
        assert!(result.unwrap_err().contains("'status'"));

        let result = tool_wait_for_status(&json!({
            "session_id": "nope",
            "status": "busy",
        }));
        assert!(result.unwrap_err().contains("Unsupported status"));

        let result = tool_wait_for_status(&json!({
            "session_id": "definitely-not-a-session",
            "status": "done",
        }));
        assert!(result.unwrap_err().contains("Unknown session id"));
    }
}
