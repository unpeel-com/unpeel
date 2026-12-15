//! Status reporting for long-running MCP tool calls.
//!
//! Like [`crate::mcp_cancel`], the caller of a tool installs a sink in a
//! thread-local before dispatch. A long call (today `request_takeover`)
//! reports each change of state as a short human-readable message; the sink
//! turns it into whatever the client negotiated: an MCP task's
//! `statusMessage`, `notifications/progress` on the request's progress
//! token, or nothing at all.

use std::cell::RefCell;
use std::sync::Arc;

/// Receives status messages from the running tool call.
pub(crate) type ProgressSink = Arc<dyn Fn(&str) + Send + Sync>;

thread_local! {
    static CURRENT: RefCell<Option<ProgressSink>> = const { RefCell::new(None) };
}

/// Install `sink` for the current thread until the guard drops.
pub(crate) fn install(sink: ProgressSink) -> InstallGuard {
    CURRENT.with(|current| *current.borrow_mut() = Some(sink));
    InstallGuard
}

pub(crate) struct InstallGuard;

impl Drop for InstallGuard {
    fn drop(&mut self) {
        CURRENT.with(|current| *current.borrow_mut() = None);
    }
}

/// Report a change of state to whoever is listening (a no-op otherwise).
pub(crate) fn report(message: &str) {
    let sink = CURRENT.with(|current| current.borrow().clone());
    if let Some(sink) = sink {
        sink(message);
    }
}
