//! MCP tasks for long-running tool calls (today only `request_takeover`).
//!
//! Two wire shapes over one store:
//! - **2025-11-25** (classic `initialize` sessions): the client opts in per
//!   call with `params.task`; the server answers `{task: Task}` at once and
//!   serves `tasks/get`, `tasks/result` (blocks until terminal), `tasks/list`
//!   and `tasks/cancel`.
//! - **2026-07-28** (stateless requests, the `io.modelcontextprotocol/tasks`
//!   extension): when a request declares the extension the server may answer
//!   with `resultType: "task"`; the client polls `tasks/get`, whose terminal
//!   answer carries the result, and may `tasks/cancel`.
//!
//! Tasks live in memory for this server process: they end with it, which is
//! also when the agent that asked for them goes away.

use std::collections::HashMap;
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Map, Value};

use crate::mcp_cancel::CancelToken;

/// The 2026-07-28 extension identifier.
pub(crate) const TASKS_EXTENSION: &str = "io.modelcontextprotocol/tasks";
/// `_meta` key tying a 2025-11-25 `tasks/result` to its task.
pub(crate) const RELATED_TASK_META: &str = "io.modelcontextprotocol/related-task";
/// How often clients should poll.
pub(crate) const POLL_INTERVAL_MS: u64 = 2_000;
/// Kept this long after creation (longer than the longest takeover wait).
pub(crate) const TASK_TTL_MS: u64 = 30 * 60 * 1_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TaskStatus {
    Working,
    Completed,
    Failed,
    Cancelled,
}

impl TaskStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Working => "working",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    pub(crate) fn is_terminal(self) -> bool {
        self != Self::Working
    }
}

#[derive(Clone)]
pub(crate) struct TaskEntry {
    pub(crate) task_id: String,
    pub(crate) status: TaskStatus,
    pub(crate) status_message: Option<String>,
    created_ms: u64,
    updated_ms: u64,
    created_at: Instant,
    /// The tool's `CallToolResult` (completed) or JSON-RPC error (failed).
    pub(crate) outcome: Option<Result<Value, Value>>,
    pub(crate) cancel: CancelToken,
}

impl TaskEntry {
    fn base_fields(&self) -> Map<String, Value> {
        let mut task = Map::new();
        task.insert("taskId".into(), json!(self.task_id));
        task.insert("status".into(), json!(self.status.as_str()));
        if let Some(message) = &self.status_message {
            task.insert("statusMessage".into(), json!(message));
        }
        task.insert("createdAt".into(), json!(iso8601(self.created_ms)));
        task.insert("lastUpdatedAt".into(), json!(iso8601(self.updated_ms)));
        task
    }

    /// The 2025-11-25 `Task` (flat).
    pub(crate) fn json_2025(&self) -> Value {
        let mut task = self.base_fields();
        task.insert("ttl".into(), json!(TASK_TTL_MS));
        task.insert("pollInterval".into(), json!(POLL_INTERVAL_MS));
        Value::Object(task)
    }

    /// The 2026-07-28 `DetailedTask`: terminal states inline the result or
    /// error.
    pub(crate) fn json_2026(&self) -> Value {
        let mut task = self.base_fields();
        task.insert("ttlMs".into(), json!(TASK_TTL_MS));
        task.insert("pollIntervalMs".into(), json!(POLL_INTERVAL_MS));
        match (&self.status, &self.outcome) {
            (TaskStatus::Completed, Some(Ok(result))) => {
                task.insert("result".into(), result.clone());
            }
            (TaskStatus::Failed, Some(Err(error))) => {
                task.insert("error".into(), error.clone());
            }
            _ => {}
        }
        Value::Object(task)
    }
}

type Store = (Mutex<HashMap<String, TaskEntry>>, Condvar);

fn store() -> &'static Store {
    static STORE: OnceLock<Store> = OnceLock::new();
    STORE.get_or_init(|| (Mutex::new(HashMap::new()), Condvar::new()))
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Create a working task. It exists (and `tasks/get` resolves) before this
/// returns, as the spec requires of a `CreateTaskResult`.
pub(crate) fn create(status_message: &str) -> TaskEntry {
    let (tasks, _) = store();
    let mut tasks = tasks.lock().unwrap_or_else(|p| p.into_inner());
    // Forget tasks past their TTL.
    tasks.retain(|_, task| task.created_at.elapsed() < Duration::from_millis(TASK_TTL_MS));
    let now = now_ms();
    let entry = TaskEntry {
        task_id: uuid::Uuid::new_v4().to_string(),
        status: TaskStatus::Working,
        status_message: Some(status_message.to_owned()),
        created_ms: now,
        updated_ms: now,
        created_at: Instant::now(),
        outcome: None,
        cancel: CancelToken::default(),
    };
    tasks.insert(entry.task_id.clone(), entry.clone());
    entry
}

/// A working task's new status message.
pub(crate) fn set_message(task_id: &str, message: &str) {
    let (tasks, changed) = store();
    let mut tasks = tasks.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(task) = tasks.get_mut(task_id) {
        if !task.status.is_terminal() {
            task.status_message = Some(message.to_owned());
            task.updated_ms = now_ms();
        }
    }
    changed.notify_all();
}

/// Record the call's outcome. A cancelled task stays cancelled.
pub(crate) fn finish(task_id: &str, outcome: Result<Value, Value>) {
    let (tasks, changed) = store();
    let mut tasks = tasks.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(task) = tasks.get_mut(task_id) {
        if !task.status.is_terminal() {
            task.status = if outcome.is_ok() {
                TaskStatus::Completed
            } else {
                TaskStatus::Failed
            };
            task.status_message = Some(
                match &outcome {
                    Ok(_) => "Finished",
                    Err(_) => "Failed",
                }
                .to_owned(),
            );
            task.outcome = Some(outcome);
            task.updated_ms = now_ms();
        }
    }
    changed.notify_all();
}

pub(crate) fn get(task_id: &str) -> Option<TaskEntry> {
    let (tasks, _) = store();
    tasks
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get(task_id)
        .cloned()
}

pub(crate) fn list() -> Vec<TaskEntry> {
    let (tasks, _) = store();
    let mut all: Vec<TaskEntry> = tasks
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .values()
        .cloned()
        .collect();
    all.sort_by_key(|task| task.created_ms);
    all
}

/// Cancel a working task: it is `cancelled` before this returns and the
/// running call stops within one poll. `Err` when unknown or already
/// terminal.
pub(crate) fn cancel(task_id: &str) -> Result<TaskEntry, &'static str> {
    let (tasks, changed) = store();
    let mut tasks = tasks.lock().unwrap_or_else(|p| p.into_inner());
    let task = tasks.get_mut(task_id).ok_or("Task not found")?;
    if task.status.is_terminal() {
        return Err("Task is already finished");
    }
    task.status = TaskStatus::Cancelled;
    task.status_message = Some("Cancelled by the client".into());
    task.updated_ms = now_ms();
    task.cancel.cancel();
    let snapshot = task.clone();
    drop(tasks);
    changed.notify_all();
    Ok(snapshot)
}

/// Block until the task is terminal (or gone). `None` when unknown.
pub(crate) fn wait_terminal(task_id: &str) -> Option<TaskEntry> {
    let (tasks, changed) = store();
    let mut guard = tasks.lock().unwrap_or_else(|p| p.into_inner());
    loop {
        let task = guard.get(task_id)?;
        if task.status.is_terminal() {
            return Some(task.clone());
        }
        guard = changed
            .wait_timeout(guard, Duration::from_secs(5))
            .unwrap_or_else(|p| p.into_inner())
            .0;
    }
}

/// `YYYY-MM-DDTHH:MM:SS.mmmZ` for a Unix time in milliseconds.
pub(crate) fn iso8601(ms: u64) -> String {
    let secs = ms / 1_000;
    let (days, rem) = (secs / 86_400, secs % 86_400);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        rem / 3_600,
        rem % 3_600 / 60,
        rem % 60,
        ms % 1_000
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso8601_formats_utc() {
        assert_eq!(iso8601(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(iso8601(1_764_066_600_123), "2025-11-25T10:30:00.123Z");
        assert_eq!(iso8601(951_782_400_000), "2000-02-29T00:00:00.000Z");
    }

    #[test]
    fn a_task_moves_from_working_to_one_terminal_state() {
        let task = create("Waiting");
        assert_eq!(get(&task.task_id).unwrap().status, TaskStatus::Working);
        set_message(&task.task_id, "A person has control");
        assert_eq!(
            get(&task.task_id).unwrap().json_2026()["statusMessage"],
            "A person has control"
        );
        finish(&task.task_id, Ok(json!({"content": [], "isError": false})));
        let done = wait_terminal(&task.task_id).unwrap();
        assert_eq!(done.status, TaskStatus::Completed);
        assert_eq!(done.json_2026()["result"]["isError"], false);
        assert!(
            done.json_2025().get("result").is_none(),
            "2025 tasks/get has no result"
        );
        // Terminal is final: no cancel, no second outcome.
        assert!(cancel(&task.task_id).is_err());
        finish(
            &task.task_id,
            Err(json!({"code": -32603, "message": "late"})),
        );
        assert_eq!(get(&task.task_id).unwrap().status, TaskStatus::Completed);
    }

    #[test]
    fn cancelling_flips_the_token_and_wins_over_a_late_outcome() {
        let task = create("Waiting");
        let cancelled = cancel(&task.task_id).unwrap();
        assert_eq!(cancelled.status, TaskStatus::Cancelled);
        assert!(task.cancel.is_cancelled());
        finish(&task.task_id, Ok(json!({})));
        assert_eq!(get(&task.task_id).unwrap().status, TaskStatus::Cancelled);
        assert_eq!(cancel("no-such-task").err(), Some("Task not found"));
    }
}
