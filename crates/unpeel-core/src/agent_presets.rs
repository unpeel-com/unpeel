//! Agent inventory and the saved command list.
//!
//! Commands are the saved `presets` array: its order is the display order
//! and each row's `enabled` is its only on/off switch. Older builds layered
//! generated agent defaults, App presets, `plugin_order`, and
//! `plugin_activation` over that list; [`migrate_to_saved_commands`] folds
//! all of it into the saved array once, so nothing a user saw disappears.

use serde_json::{json, Map, Value};

/// Id prefix of the generated agent rows older builds projected. Migrated
/// rows keep it, so a released Controller editing by id still finds them.
pub const AGENT_DEFAULT_PREFIX: &str = "__agent_default__:";
/// Id prefix of the retired App presets; migration drops these rows.
const APP_PRESET_PREFIX: &str = "__app__:";
/// Activation id older builds used for a non-agent command.
const CUSTOM_PLUGIN_PREFIX: &str = "preset:";
/// app-state marker: the one-time migration has run for this workspace.
const MIGRATION_KEY: &str = "commands_migrated";

/// All supported agents, resolved against this Host's executable search path.
pub fn agents_wire() -> Value {
    agents_wire_in_dirs(&crate::setup::search_dirs())
}

pub(crate) fn agents_wire_in_dirs(dirs: &[std::path::PathBuf]) -> Value {
    Value::Array(
        crate::runtime_catalog::builtin_runtime_catalog()
            .current_platform_descriptors()
            .filter(|runtime| runtime.display.kind == crate::runtime_catalog::RuntimeKind::Agent)
            .map(|runtime| {
                let command = runtime
                    .detection
                    .command_aliases
                    .first()
                    .cloned()
                    .unwrap_or_default();
                let installed = runtime
                    .detection
                    .command_aliases
                    .iter()
                    .any(|alias| crate::setup::find_command_path(alias, dirs).is_some());
                let install_command = runtime.install.as_ref().and_then(|install| {
                    if installed {
                        install.update_command.as_ref().or(install.command.as_ref())
                    } else {
                        install.command.as_ref()
                    }
                });
                let integration = crate::integrations::install::status(&runtime.legacy_slug);
                let shim = crate::integrations::install::mcp_shim_path();
                let shim = shim.to_string_lossy();
                json!({
                    "id": runtime.id, "name": runtime.label, "command": command,
                    "installed": installed,
                    "installCommand": install_command,
                    "websiteURL": runtime.install.as_ref().map(|install| &install.official_url),
                    // The runtime's Unpeel integration (hooks + MCP registration)
                    // on this Host: whether one exists, and whether the user
                    // installed it. Controllers offer `integrations.install`.
                    "integrationInstallable": integration.as_ref().is_some_and(|status| status.installable),
                    "integrationInstalled": integration.as_ref().is_some_and(|status| status.installed),
                    "integrationSummary": runtime.integration.as_ref().map(|info| info.summary.as_str()),
                    "integrationManualCommand": runtime.integration.as_ref()
                        .and_then(|info| info.manual_command.as_deref())
                        .map(|command| command.replace("{shim}", &shim)),
                })
            })
            .collect(),
    )
}

/// The runtime a command launches, by its executable's basename.
fn command_runtime(command: &str) -> Option<String> {
    let head = command.split_whitespace().next()?.trim_matches(['\'', '"']);
    let executable = std::path::Path::new(head).file_name()?.to_str()?;
    crate::runtime_catalog::builtin_runtime_catalog()
        .by_command_alias_for_current_platform(executable)
        .map(|runtime| runtime.id.clone())
}

/// Mark each CLI's default: the topmost enabled global row per runtime (or
/// per custom command). Reordering is choosing the default; turning a
/// command off passes the default to the next one down.
pub fn mark_defaults(wire: &mut [Value]) {
    let mut defaults = std::collections::HashSet::new();
    for row in wire.iter_mut() {
        let key = command_runtime(row["command"].as_str().unwrap_or_default())
            .unwrap_or_else(|| format!("preset:{}", row["id"].as_str().unwrap_or_default()));
        let enabled = row["enabled"].as_bool() != Some(false);
        row["isDefault"] =
            (enabled && row["projectID"].as_str().is_none() && defaults.insert(key)).into();
    }
}

fn saved_global_runtimes(presets: &[Value]) -> std::collections::HashSet<String> {
    presets
        .iter()
        .filter(|row| {
            row.get("project_id")
                .or_else(|| row.get("projectID"))
                .and_then(Value::as_str)
                .is_none()
        })
        .filter_map(|row| command_runtime(row["command"].as_str().unwrap_or_default()))
        .collect()
}

/// One-time fold of the retired plugin layer into the saved command list:
/// every generated agent default an older build showed becomes a saved row
/// (same id), App presets are dropped, `plugin_activation: false` becomes
/// `enabled: false`, and `plugin_order` becomes the array order. Returns
/// whether it changed anything. The legacy keys stay for older builds that
/// share the home.
pub fn migrate_to_saved_commands(
    object: &mut Map<String, Value>,
    agents: &Value,
) -> Result<bool, String> {
    if object.get(MIGRATION_KEY).and_then(Value::as_bool) == Some(true) {
        return Ok(false);
    }
    let mut presets: Vec<Value> = match object.get("presets") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(rows)) => rows.clone(),
        Some(_) => return Err("presets is not an array".into()),
    };
    presets.retain(|row| {
        !row["id"]
            .as_str()
            .is_some_and(|id| id.starts_with(APP_PRESET_PREFIX))
    });
    let covered = saved_global_runtimes(&presets);
    for agent in agents.as_array().into_iter().flatten() {
        let Some(id) = agent["id"].as_str() else {
            continue;
        };
        if agent["installed"] != true || covered.contains(id) {
            continue;
        }
        let Some(command) = agent["command"].as_str().filter(|c| !c.is_empty()) else {
            continue;
        };
        presets.push(json!({"id": format!("{AGENT_DEFAULT_PREFIX}{id}"),
            "label": agent["name"].clone(), "command": command,
            "enabled": true, "quick_launch": false, "project_id": null}));
    }
    let activation_id = |row: &Value| {
        command_runtime(row["command"].as_str().unwrap_or_default()).unwrap_or_else(|| {
            format!(
                "{CUSTOM_PLUGIN_PREFIX}{}",
                row["id"].as_str().unwrap_or_default()
            )
        })
    };
    let activation = object
        .get("plugin_activation")
        .cloned()
        .unwrap_or(Value::Null);
    for row in presets.iter_mut() {
        if activation.get(activation_id(row)).and_then(Value::as_bool) == Some(false) {
            row["enabled"] = false.into();
        }
    }
    let order: Vec<String> = object
        .get("plugin_order")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    if !order.is_empty() {
        presets.sort_by_key(|row| {
            let id = activation_id(row);
            order
                .iter()
                .position(|entry| *entry == id)
                .unwrap_or(usize::MAX)
        });
    }
    object.insert("presets".into(), Value::Array(presets));
    object.insert(MIGRATION_KEY.into(), true.into());
    Ok(true)
}

/// Run the migration against this workspace's app-state under its lock.
/// An already-migrated home costs one read: no PATH probe, no write.
pub fn migrate_workspace() -> Result<bool, String> {
    let migrated = crate::app_state::load()
        .ok()
        .and_then(|state| state.get(MIGRATION_KEY).and_then(Value::as_bool))
        == Some(true);
    if migrated {
        return Ok(false);
    }
    let agents = agents_wire();
    let mut changed = false;
    crate::app_state::edit(|object| {
        changed = migrate_to_saved_commands(object, &agents)?;
        Ok(())
    })?;
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agents() -> Value {
        json!([
            {"id":"com.anthropic.claude-code","name":"Claude","command":"claude","installed":true},
            {"id":"com.openai.codex","name":"Codex","command":"codex","installed":true},
            {"id":"com.google.gemini-cli","name":"Gemini","command":"gemini","installed":false}
        ])
    }

    fn migrate(state: Value) -> Value {
        let mut object = state.as_object().unwrap().clone();
        migrate_to_saved_commands(&mut object, &agents()).unwrap();
        Value::Object(object)
    }

    #[test]
    fn generated_defaults_become_saved_rows_with_their_old_ids() {
        let state = migrate(json!({"presets":[{"id":"mine","label":"Claude plan",
            "command":"claude --plan","enabled":true,"project_id":null}], "future":42}));
        let presets = state["presets"].as_array().unwrap();
        assert_eq!(
            presets.len(),
            2,
            "claude is covered; codex materializes; gemini is not installed"
        );
        assert_eq!(presets[1]["id"], "__agent_default__:com.openai.codex");
        assert_eq!(presets[1]["command"], "codex");
        assert_eq!(state["future"], 42);
        assert_eq!(state["commands_migrated"], true);
    }

    #[test]
    fn activation_and_order_fold_into_the_saved_list() {
        let state = migrate(json!({
            "presets":[
                {"id":"tool","command":"my-tool","enabled":true},
                {"id":"app","command":"unpeel-markdown","enabled":true},
                {"id":"__app__:unpeel.app.markdown","command":"unpeel-markdown","enabled":true}
            ],
            "plugin_activation":{"com.openai.codex":false,"preset:tool":false},
            "plugin_order":["com.openai.codex","preset:tool","com.anthropic.claude-code"]
        }));
        let ids: Vec<&str> = state["presets"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["id"].as_str().unwrap())
            .collect();
        assert_eq!(
            ids,
            [
                "__agent_default__:com.openai.codex",
                "tool",
                "__agent_default__:com.anthropic.claude-code",
                "app"
            ]
        );
        assert_eq!(state["presets"][0]["enabled"], false);
        assert_eq!(state["presets"][1]["enabled"], false);
        assert_eq!(state["presets"][2]["enabled"], true);
        assert_eq!(
            state["plugin_order"][0], "com.openai.codex",
            "legacy keys stay for older builds"
        );
    }

    #[test]
    fn migration_runs_once_so_a_removed_command_stays_removed() {
        let mut state = migrate(json!({"presets":[]}));
        state["presets"] = json!([]);
        let mut object = state.as_object().unwrap().clone();
        assert!(!migrate_to_saved_commands(&mut object, &agents()).unwrap());
        assert_eq!(object["presets"], json!([]));
    }

    #[test]
    fn defaults_are_the_topmost_global_row_per_runtime() {
        let mut wire = vec![
            json!({"id":"p","command":"claude --project","projectID":"x"}),
            json!({"id":"a","command":"claude --plan"}),
            json!({"id":"b","command":"claude"}),
            json!({"id":"c","command":"my-tool"}),
        ];
        mark_defaults(&mut wire);
        let defaults: Vec<bool> = wire.iter().map(|row| row["isDefault"] == true).collect();
        assert_eq!(defaults, [false, true, false, true]);
    }

    #[test]
    fn malformed_presets_fail_closed() {
        let mut object = json!({"presets":"nope"}).as_object().unwrap().clone();
        assert!(migrate_to_saved_commands(&mut object, &agents()).is_err());
        assert!(object.get("commands_migrated").is_none());
    }
}
