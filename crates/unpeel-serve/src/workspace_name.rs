//! The name this Host advertises to Controllers: an isolated workspace's
//! registered name, the default workspace's rename, or the machine's name.

use std::path::{Path, PathBuf};

use crate::overlay::NativeOverlay;

#[derive(Clone, Debug, PartialEq, Eq)]
struct WorkspaceContext {
    id: Option<String>,
    name: String,
}

/// The name Controllers should show for THIS Host when it serves an isolated
/// workspace (`UNPEEL_HOME` other than the real `~/.unpeel`): the registered
/// workspace name — exactly what the desktop's workspace picker shows — so a
/// phone paired to two workspaces on one Mac can tell them apart instead of
/// seeing the hostname twice. `None` for the default workspace, which keeps
/// naming itself after the Mac.
pub(crate) fn isolated_workspace_name() -> Option<String> {
    let explicit_home = std::env::var_os("UNPEEL_HOME")
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())?;
    let real_unpeel = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".unpeel");
    isolated_workspace_name_at(&explicit_home, &real_unpeel)
}

/// The name this Host advertises to Controllers: pairing invitations,
/// bootstrap `macName`, and the Bonjour service a Nearby list shows. It is
/// the workspace's own name — a registered workspace's picker name, or the
/// default workspace's rename — and only an unnamed default workspace falls
/// back to the machine's user-facing name. Never the raw DNS hostname.
pub(crate) fn advertised_host_name(overlay: Option<&NativeOverlay>) -> String {
    isolated_workspace_name()
        .or_else(|| {
            overlay
                .and_then(|overlay| overlay.default_workspace_name.clone())
                .filter(|name| valid_wire_text(name, 1024))
        })
        .unwrap_or_else(unpeel_core::host_name::machine_display_name)
}

fn isolated_workspace_name_at(explicit_home: &Path, real_unpeel: &Path) -> Option<String> {
    if normalized_path(explicit_home) == normalized_path(real_unpeel) {
        return None;
    }
    Some(workspace_at(Some(explicit_home), real_unpeel, None).name)
}

fn workspace_at(
    explicit_home: Option<&Path>,
    real_unpeel: &Path,
    overlay: Option<&NativeOverlay>,
) -> WorkspaceContext {
    let Some(explicit_home) = explicit_home else {
        return WorkspaceContext {
            id: Some("default".to_string()),
            name: overlay
                .and_then(|overlay| overlay.default_workspace_name.clone())
                .filter(|name| valid_wire_text(name, 1024))
                .unwrap_or_else(|| "Personal".to_string()),
        };
    };
    let target = normalized_path(explicit_home);
    if let Some(record) = unpeel_core::app_paths::read_workspace_registry(real_unpeel)
        .into_iter()
        .find(|record| normalized_path(&record.home) == target)
    {
        if valid_wire_text(&record.name, 1024) {
            return WorkspaceContext {
                id: valid_wire_text(&record.id, 256).then_some(record.id),
                name: record.name,
            };
        }
    }
    let name = explicit_home
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| valid_wire_text(name, 1024))
        .unwrap_or("Workspace")
        .to_string();
    WorkspaceContext { id: None, name }
}

fn normalized_path(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn valid_wire_text(value: &str, maximum_bytes: usize) -> bool {
    !value.is_empty()
        && value.len() <= maximum_bytes
        && value.trim() == value
        && !value.chars().any(char::is_control)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_resolution_uses_registry_and_default_overlay_names() {
        let root =
            std::env::temp_dir().join(format!("unpeel-app-context-{}", uuid::Uuid::new_v4()));
        let scoped = root.join("profiles/work");
        std::fs::create_dir_all(&scoped).unwrap();
        std::fs::write(
            root.join("profiles.json"),
            serde_json::json!({
                "version": 1,
                "profiles": [{"id":"workspace-1","name":"Work","home":scoped}]
            })
            .to_string(),
        )
        .unwrap();
        assert_eq!(
            workspace_at(Some(&scoped), &root, None),
            WorkspaceContext {
                id: Some("workspace-1".into()),
                name: "Work".into(),
            }
        );
        // The Controller-facing Host name follows the same registry: a
        // registered workspace is named like the desktop picker names it,
        // an unregistered home falls back to its folder, and the default
        // workspace keeps the hostname (None here).
        assert_eq!(
            isolated_workspace_name_at(&scoped, &root).as_deref(),
            Some("Work")
        );
        let unregistered = root.join("profiles/scratch");
        std::fs::create_dir_all(&unregistered).unwrap();
        assert_eq!(
            isolated_workspace_name_at(&unregistered, &root).as_deref(),
            Some("scratch")
        );
        assert_eq!(isolated_workspace_name_at(&root, &root), None);

        let overlay = NativeOverlay {
            default_workspace_name: Some("Personal renamed".into()),
            ..NativeOverlay::default()
        };
        assert_eq!(
            workspace_at(None, &root, Some(&overlay)),
            WorkspaceContext {
                id: Some("default".into()),
                name: "Personal renamed".into(),
            }
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn advertised_host_name_prefers_the_workspace_rename_over_the_machine() {
        let overlay = NativeOverlay {
            default_workspace_name: Some("Unpeel".into()),
            ..NativeOverlay::default()
        };
        // A default-home worker (no UNPEEL_HOME in this test process) names
        // itself after the renamed default workspace.
        if std::env::var_os("UNPEEL_HOME").is_none_or(|home| home.is_empty()) {
            assert_eq!(advertised_host_name(Some(&overlay)), "Unpeel");
        }
        let machine = advertised_host_name(None);
        assert!(!machine.is_empty());
        assert!(
            !machine.ends_with(".lan") && !machine.ends_with(".local"),
            "{machine}"
        );
        let blank = NativeOverlay {
            default_workspace_name: Some("   ".into()),
            ..NativeOverlay::default()
        };
        assert_eq!(advertised_host_name(Some(&blank)), machine);
    }
}
