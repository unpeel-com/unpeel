//! The JSON-RPC side of MCP tasks and progress for the stdio server: which
//! `tools/call` requests become tasks, the `tasks/*` methods, and
//! `notifications/progress`. State lives in [`crate::mcp_tasks`].

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;

use serde_json::{json, Value};

use crate::mcp_host::{
    handle_message_with_domains, modern_result_for_server, request_uses_modern_meta,
    validate_modern_request_meta, McpDomainMask,
};
use crate::mcp_tasks::{self, TaskEntry, TaskStatus, RELATED_TASK_META, TASKS_EXTENSION};

/// Writes one JSON-RPC message (a response or a notification) to the client.
pub(crate) type Writer = Arc<dyn Fn(&Value) + Send + Sync>;

const SERVER_NAME: &str = "unpeel";

/// Which tasks wire shape a request speaks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TaskMode {
    /// 2025-11-25: the client asked with `params.task`.
    Classic,
    /// 2026-07-28: the request declares the tasks extension and the server
    /// chose to run it as a task.
    Modern,
}

fn is_request_takeover(params: &Value) -> bool {
    params.get("name").and_then(Value::as_str) == Some("browser")
        && params
            .pointer("/arguments/action")
            .and_then(Value::as_str)
            .map(str::trim)
            .is_some_and(|action| matches!(action, "request_takeover" | "request_input"))
}

fn declares_tasks_extension(params: &Value) -> bool {
    params
        .pointer("/_meta/io.modelcontextprotocol~1clientCapabilities/extensions")
        .and_then(Value::as_object)
        .is_some_and(|extensions| extensions.contains_key(TASKS_EXTENSION))
}

/// Whether this `tools/call` runs as a task, and in which shape.
pub(crate) fn task_mode(message: &Value) -> Option<TaskMode> {
    let params = message.get("params")?;
    if request_uses_modern_meta(params) {
        // The server decides; only the one call that waits on a person.
        return (declares_tasks_extension(params) && is_request_takeover(params))
            .then_some(TaskMode::Modern);
    }
    params
        .get("task")
        .is_some_and(Value::is_object)
        .then_some(TaskMode::Classic)
}

/// The request's `_meta.progressToken`, when it asked for progress.
pub(crate) fn progress_token(message: &Value) -> Option<Value> {
    message
        .pointer("/params/_meta/progressToken")
        .filter(|token| token.is_string() || token.is_number())
        .cloned()
}

/// A sink that sends each status as `notifications/progress` (progress
/// counts up, total unknown).
pub(crate) fn progress_notifier(token: Value, write: Writer) -> crate::mcp_progress::ProgressSink {
    let step = Arc::new(AtomicU64::new(0));
    Arc::new(move |message: &str| {
        let progress = step.fetch_add(1, Ordering::SeqCst) + 1;
        write(&json!({
            "jsonrpc": "2.0",
            "method": "notifications/progress",
            "params": {
                "progressToken": token,
                "progress": progress,
                "message": message,
            },
        }));
    })
}

fn reply(id: &Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn reply_error(id: &Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

fn create_task_result(task: &TaskEntry, mode: TaskMode) -> Value {
    match mode {
        TaskMode::Classic => json!({ "task": task.json_2025() }),
        TaskMode::Modern => {
            let mut result = task.json_2026();
            result["resultType"] = json!("task");
            modern_result_for_server(result, SERVER_NAME)
        }
    }
}

/// Answer a task-run `tools/call` with its task at once, then run the call
/// on its own thread. The task records the outcome; the client polls.
pub(crate) fn start_task(message: Value, domains: McpDomainMask, write: Writer) {
    let Some(mode) = task_mode(&message) else {
        return;
    };
    let id = message["id"].clone();
    let task = mcp_tasks::create("Working");
    write(&reply(&id, create_task_result(&task, mode)));

    let progress = match mode {
        // 2025-11-25: progress keeps the original token for the task's life.
        TaskMode::Classic => progress_token(&message),
        // 2026-07-28: no progress on tasks; the status message carries it.
        TaskMode::Modern => None,
    };
    thread::spawn(move || {
        let task_id = task.task_id.clone();
        let notify = progress.map(|token| progress_notifier(token, Arc::clone(&write)));
        let sink_task = task_id.clone();
        let _progress = crate::mcp_progress::install(Arc::new(move |status: &str| {
            mcp_tasks::set_message(&sink_task, status);
            if let Some(notify) = &notify {
                notify(status);
            }
        }));
        let _cancel = crate::mcp_cancel::install(task.cancel.clone());
        let mut call = message;
        if let Some(params) = call.get_mut("params").and_then(Value::as_object_mut) {
            params.remove("task");
        }
        let response = handle_message_with_domains(&call, domains).unwrap_or(Value::Null);
        let outcome = match response.get("error") {
            Some(error) => Err(error.clone()),
            None => Ok(response.get("result").cloned().unwrap_or(json!({}))),
        };
        mcp_tasks::finish(&task_id, outcome);
    });
}

pub(crate) fn is_tasks_method(method: Option<&str>) -> bool {
    matches!(
        method,
        Some("tasks/get" | "tasks/result" | "tasks/list" | "tasks/cancel")
    )
}

/// Answer a `tasks/*` request. `tasks/result` blocks until the task ends,
/// so every answer runs off the reader thread.
pub(crate) fn answer_tasks_method(message: Value, write: Writer) {
    thread::spawn(move || {
        if let Some(response) = tasks_method_response(&message) {
            write(&response);
        }
    });
}

pub(crate) fn tasks_method_response(message: &Value) -> Option<Value> {
    let id = message.get("id").filter(|id| !id.is_null())?.clone();
    let method = message.get("method").and_then(Value::as_str)?;
    let params = message.get("params").cloned().unwrap_or(Value::Null);
    let modern = request_uses_modern_meta(&params);
    if modern {
        if let Err(error) = validate_modern_request_meta(&params) {
            return Some(json!({ "jsonrpc": "2.0", "id": id, "error": error }));
        }
        if !declares_tasks_extension(&params) {
            return Some(json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": {
                    "code": -32021,
                    "message": "Missing required client capability",
                    "data": { "requiredCapabilities": { "extensions": { (TASKS_EXTENSION): {} } } },
                },
            }));
        }
    }
    let task_id = params.get("taskId").and_then(Value::as_str);
    let finish = |result: Value| {
        reply(
            &id,
            if modern {
                modern_result_for_server(result, SERVER_NAME)
            } else {
                result
            },
        )
    };
    Some(match (method, task_id) {
        ("tasks/list", _) if !modern => finish(json!({
            "tasks": mcp_tasks::list().iter().map(TaskEntry::json_2025).collect::<Vec<_>>(),
        })),
        ("tasks/get", Some(task_id)) => match mcp_tasks::get(task_id) {
            Some(task) if modern => finish(task.json_2026()),
            Some(task) => finish(task.json_2025()),
            None => reply_error(&id, -32602, "Failed to retrieve task: Task not found"),
        },
        ("tasks/result", Some(task_id)) if !modern => match mcp_tasks::wait_terminal(task_id) {
            None => reply_error(&id, -32602, "Failed to retrieve task: Task not found"),
            Some(task) => match (task.status, task.outcome) {
                (TaskStatus::Cancelled, _) | (_, None) => {
                    reply_error(&id, -32603, "The task was cancelled before it finished")
                }
                (_, Some(Err(error))) => json!({ "jsonrpc": "2.0", "id": id, "error": error }),
                (_, Some(Ok(mut result))) => {
                    if let Some(object) = result.as_object_mut() {
                        let meta = object.entry("_meta").or_insert_with(|| json!({}));
                        meta[RELATED_TASK_META] = json!({ "taskId": task.task_id });
                    }
                    reply(&id, result)
                }
            },
        },
        ("tasks/cancel", Some(task_id)) => match mcp_tasks::cancel(task_id) {
            Ok(_) if modern => finish(json!({})),
            Ok(task) => finish(task.json_2025()),
            Err(why) => reply_error(&id, -32602, why),
        },
        ("tasks/get" | "tasks/result" | "tasks/cancel", None) => {
            reply_error(&id, -32602, "taskId is required")
        }
        _ => reply_error(&id, -32601, &format!("Method not found: {method}")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn capture() -> (Writer, Arc<Mutex<Vec<Value>>>) {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&sent);
        (
            Arc::new(move |message: &Value| sink.lock().unwrap().push(message.clone())),
            sent,
        )
    }

    fn modern_meta(with_tasks: bool) -> Value {
        let extensions = if with_tasks {
            json!({ (TASKS_EXTENSION): {} })
        } else {
            json!({})
        };
        json!({
            "io.modelcontextprotocol/protocolVersion": crate::mcp_host::MODERN_PROTOCOL_VERSION,
            "io.modelcontextprotocol/clientCapabilities": { "extensions": extensions },
        })
    }

    #[test]
    fn only_opted_in_calls_become_tasks() {
        let takeover = json!({ "name": "browser", "arguments": { "action": "request_takeover" } });
        let plain =
            json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": takeover });
        assert_eq!(task_mode(&plain), None, "no opt-in, no task");

        let mut classic = plain.clone();
        classic["params"]["task"] = json!({ "ttl": 60_000 });
        assert_eq!(task_mode(&classic), Some(TaskMode::Classic));

        let mut modern = plain.clone();
        modern["params"]["_meta"] = modern_meta(true);
        assert_eq!(task_mode(&modern), Some(TaskMode::Modern));

        let mut undeclared = plain.clone();
        undeclared["params"]["_meta"] = modern_meta(false);
        assert_eq!(
            task_mode(&undeclared),
            None,
            "2026: never a task without the extension"
        );

        let mut quick = modern.clone();
        quick["params"]["arguments"]["action"] = json!("snapshot");
        assert_eq!(
            task_mode(&quick),
            None,
            "2026: the server keeps quick calls synchronous"
        );
    }

    #[test]
    fn a_classic_task_answers_at_once_and_its_result_arrives_through_tasks_result() {
        let (write, sent) = capture();
        // An unknown tool still runs (and fails as a tool result) on the task
        // thread, which is all this needs.
        let call = json!({
            "jsonrpc": "2.0", "id": 7, "method": "tools/call",
            "params": { "name": "no-such-tool", "arguments": {}, "task": {} },
        });
        start_task(call, McpDomainMask::ALL, write);
        let created = sent.lock().unwrap()[0].clone();
        assert_eq!(created["id"], 7);
        let task_id = created["result"]["task"]["taskId"]
            .as_str()
            .unwrap()
            .to_owned();
        assert_eq!(created["result"]["task"]["status"], "working");
        assert!(created["result"]["task"]["pollInterval"].is_number());

        let result = tasks_method_response(&json!({
            "jsonrpc": "2.0", "id": 8, "method": "tasks/result", "params": { "taskId": task_id },
        }))
        .unwrap();
        assert_eq!(result["id"], 8);
        assert_eq!(
            result["result"]["_meta"][RELATED_TASK_META]["taskId"],
            task_id
        );
        assert_eq!(result["result"]["isError"], true);

        let got = tasks_method_response(&json!({
            "jsonrpc": "2.0", "id": 9, "method": "tasks/get", "params": { "taskId": task_id },
        }))
        .unwrap();
        assert_eq!(got["result"]["status"], "completed");
        let listed = tasks_method_response(&json!({
            "jsonrpc": "2.0", "id": 10, "method": "tasks/list",
        }))
        .unwrap();
        assert!(listed["result"]["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|task| task["taskId"] == task_id));
    }

    #[test]
    fn a_modern_task_reports_through_tasks_get_and_can_be_cancelled() {
        let task = mcp_tasks::create("Waiting for a person");
        let get = |id: u64| {
            tasks_method_response(&json!({
                "jsonrpc": "2.0", "id": id, "method": "tasks/get",
                "params": { "taskId": task.task_id, "_meta": modern_meta(true) },
            }))
            .unwrap()
        };
        let working = get(1);
        assert_eq!(working["result"]["status"], "working");
        assert_eq!(working["result"]["resultType"], "complete");
        assert!(working["result"]["pollIntervalMs"].is_number());

        let refused = tasks_method_response(&json!({
            "jsonrpc": "2.0", "id": 2, "method": "tasks/get",
            "params": { "taskId": task.task_id, "_meta": modern_meta(false) },
        }))
        .unwrap();
        assert_eq!(refused["error"]["code"], -32021);

        let cancelled = tasks_method_response(&json!({
            "jsonrpc": "2.0", "id": 3, "method": "tasks/cancel",
            "params": { "taskId": task.task_id, "_meta": modern_meta(true) },
        }))
        .unwrap();
        assert_eq!(cancelled["result"]["resultType"], "complete");
        assert!(
            task.cancel.is_cancelled(),
            "the running call sees the cancel"
        );
        assert_eq!(get(4)["result"]["status"], "cancelled");

        let unknown = tasks_method_response(&json!({
            "jsonrpc": "2.0", "id": 5, "method": "tasks/get",
            "params": { "taskId": "nope", "_meta": modern_meta(true) },
        }))
        .unwrap();
        assert_eq!(unknown["error"]["code"], -32602);
    }

    #[test]
    fn progress_counts_up_on_the_request_token() {
        let (write, sent) = capture();
        let notify = progress_notifier(json!("tok"), write);
        notify("Waiting for a person");
        notify("A person has control");
        let sent = sent.lock().unwrap();
        assert_eq!(sent[0]["method"], "notifications/progress");
        assert_eq!(sent[0]["params"]["progressToken"], "tok");
        assert_eq!(sent[0]["params"]["progress"], 1);
        assert_eq!(sent[1]["params"]["progress"], 2);
        assert_eq!(sent[1]["params"]["message"], "A person has control");
    }
}
