//! Versioned Controller ↔ Host capability contract.
//!
//! The shipped `/mobile/*` DTO remains protocol version 1. This descriptor is
//! additive: old controllers ignore it, while new controllers use capability
//! presence instead of guessing from Host kind or treating a 404 as feature
//! discovery. The canonical cross-implementation ledger lives at
//! `protocol/host-capabilities-v1.json` and tests keep these constants aligned
//! with it.

use serde::{Deserialize, Serialize};

pub const HOST_PROTOCOL_MAJOR: u16 = 1;
pub const HOST_PROTOCOL_MINOR: u16 = 30;

pub const NATIVE_HOST_CAPABILITIES: &[&str] = &[
    "approval.answer",
    "approval.list",
    "artifact.delete",
    "artifact.list",
    "artifact.read",
    "artifact.request_screenshot",
    "artifact.upload",
    "artifact.upload.resumable",
    "host.bootstrap",
    "host.mobile.tls",
    "pairing.create",
    "pairing.invitation",
    "project.name.set",
    "project.organization.set",
    "project.pin.set",
    "push.register",
    "relay.credentials.recover",
    "session.create",
    "session.input.write",
    "session.mark_read",
    "session.metrics.read",
    "session.notify_when_done.set",
    "session.order.set",
    "session.output.read",
    "session.output.subscribe",
    "session.output.relay",
    "session.pin.set",
    "session.project.set",
    "session.remove",
    "session.resize",
    "session.resize_desktop",
    "session.restart",
    "session.runtime.resume",
    "session.stop",
    "session.reload",
    "session.title.set",
    "session.transcript.markdown",
    "settings.presets.set",
    "settings.presets.enabled",
    "settings.openers.set",
    "settings.workspace.set",
    "filesystem.directories.list",
    "filesystem.directories.create",
    "project.add",
    "filesystem.file.read",
    "artifact.upload.file",
    "integrations.install",
    "settings.git.read",
    "settings.git.set",
    "session.output.snapshot",
    "schedules.read",
    "schedules.set",
    "browser.live.read",
    "browser.takeover",
    "browser.takeover.dismiss",
    "browser.copy",
    "browser.input",
];

pub const HEADLESS_HOST_CAPABILITIES: &[&str] = &[
    "approval.answer",
    "approval.list",
    "artifact.delete",
    "artifact.list",
    "artifact.read",
    "artifact.request_screenshot",
    "artifact.upload.resumable",
    "host.bootstrap",
    "host.mobile.tls",
    "pairing.create",
    "pairing.invitation",
    "project.name.set",
    "project.organization.set",
    "project.pin.set",
    "session.create",
    "session.input.write",
    "session.mark_read",
    "session.metrics.read",
    "session.order.set",
    "session.output.read",
    "session.output.subscribe",
    "session.output.relay",
    "session.pin.set",
    "session.project.set",
    "session.remove",
    "session.resize",
    "session.resize_desktop",
    "session.restart",
    "session.runtime.resume",
    "session.stop",
    "session.reload",
    "session.title.set",
    "session.transcript.markdown",
    "settings.presets.set",
    "settings.presets.enabled",
    "settings.openers.set",
    "settings.workspace.set",
    "filesystem.directories.list",
    "filesystem.directories.create",
    "project.add",
    "filesystem.file.read",
    "artifact.upload.file",
    "integrations.install",
    "settings.git.read",
    "settings.git.set",
    "session.output.snapshot",
    "schedules.read",
    "schedules.set",
    "browser.live.read",
    "browser.takeover",
    "browser.takeover.dismiss",
    "browser.copy",
    "browser.input",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostProtocolDescriptor {
    pub major_version: u16,
    pub minor_version: u16,
    pub capabilities: Vec<String>,
}

/// Install one runtime's Unpeel integration (hooks + MCP registration) on
/// the Host: `POST /mobile/integrations/install` with `{"runtimeID": …}`.
pub const INTEGRATIONS_INSTALL_CAPABILITY: &str = "integrations.install";

impl HostProtocolDescriptor {
    /// The descriptor a native (Mac app) Host advertises in bootstrap.
    #[cfg(feature = "native-host")]
    pub fn native_v1() -> Self {
        Self::advertised_v1(NATIVE_HOST_CAPABILITIES)
    }

    /// The descriptor a headless (`unpeel serve`) Host advertises in bootstrap.
    #[cfg(feature = "native-host")]
    pub fn headless_v1() -> Self {
        Self::advertised_v1(HEADLESS_HOST_CAPABILITIES)
    }

    /// Build a protocol-1 descriptor from a capability set. Pure and
    /// portable: Hosts use [`Self::native_v1`] / [`Self::headless_v1`];
    /// Controllers and their tests build expected descriptors through this.
    pub fn advertised_v1(capabilities: &[&str]) -> Self {
        Self {
            major_version: HOST_PROTOCOL_MAJOR,
            minor_version: HOST_PROTOCOL_MINOR,
            capabilities: capabilities
                .iter()
                .map(|value| (*value).to_owned())
                .collect(),
        }
    }

    /// Major versions must match. Minor versions and unknown capability ids
    /// are additive; a controller checks the operation it needs explicitly.
    pub fn is_compatible_with(&self, controller_major: u16) -> bool {
        self.major_version == controller_major
    }

    pub fn supports(&self, capability: &str) -> bool {
        self.capabilities.iter().any(|value| value == capability)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Ledger {
        schema_version: u16,
        protocol: LedgerProtocol,
        capabilities: Vec<LedgerCapability>,
    }

    #[derive(Deserialize)]
    struct LedgerProtocol {
        major: u16,
        minor: u16,
    }

    #[derive(Deserialize)]
    struct LedgerCapability {
        id: String,
        native: bool,
        tui: bool,
    }

    fn ledger() -> Ledger {
        serde_json::from_str(include_str!("../../../protocol/host-capabilities-v1.json"))
            .expect("valid host capability ledger")
    }

    fn ledger_ids(ledger: Ledger, select: fn(&LedgerCapability) -> bool) -> Vec<String> {
        ledger
            .capabilities
            .into_iter()
            .filter(select)
            .map(|entry| entry.id)
            .collect()
    }

    #[test]
    fn ledger_protocol_version_matches_the_constants() {
        let ledger = ledger();
        assert_eq!(ledger.schema_version, 1);
        assert_eq!(ledger.protocol.major, HOST_PROTOCOL_MAJOR);
        assert_eq!(ledger.protocol.minor, HOST_PROTOCOL_MINOR);
    }

    #[test]
    fn headless_capability_set_matches_the_canonical_ledger() {
        let expected = ledger_ids(ledger(), |entry| entry.tui);
        let advertised =
            HostProtocolDescriptor::advertised_v1(HEADLESS_HOST_CAPABILITIES).capabilities;
        assert_eq!(advertised, expected);
    }

    #[test]
    fn native_capability_set_matches_the_canonical_ledger() {
        let expected = ledger_ids(ledger(), |entry| entry.native);
        let advertised =
            HostProtocolDescriptor::advertised_v1(NATIVE_HOST_CAPABILITIES).capabilities;
        assert_eq!(advertised, expected);
    }

    #[test]
    fn retired_app_and_plugin_verbs_are_never_advertised() {
        for set in [HEADLESS_HOST_CAPABILITIES, NATIVE_HOST_CAPABILITIES] {
            let descriptor = HostProtocolDescriptor::advertised_v1(set);
            for retired in [
                "apps.install",
                "apps.open",
                "settings.plugins.set",
                "settings.plugins.order",
                "settings.plugins.updates.read",
            ] {
                assert!(!descriptor.supports(retired), "{retired} is withdrawn");
            }
            assert!(descriptor.supports("settings.presets.enabled"));
        }
    }

    /// The ledger's `protocol.history` records which capability ids each
    /// additive minor introduced. The 0.6 openers and the `/mobile` TLS change
    /// ship together under minor 15; every id is advertised individually (a
    /// Controller checks ids, never the minor), so each must be in both
    /// capability sets and in the ledger's capability list.
    #[test]
    fn minor_history_capabilities_are_advertised_individually() {
        let raw: serde_json::Value =
            serde_json::from_str(include_str!("../../../protocol/host-capabilities-v1.json"))
                .expect("valid host capability ledger");
        let history = raw["protocol"]["history"]
            .as_array()
            .expect("protocol.history array");
        let latest = history
            .iter()
            .filter_map(|entry| entry["minor"].as_u64())
            .max()
            .expect("at least one history entry");
        assert_eq!(latest, u64::from(HOST_PROTOCOL_MINOR));

        let minor_15 = history
            .iter()
            .find(|entry| entry["minor"].as_u64() == Some(15))
            .expect("minor 15 history entry");
        let ids: Vec<&str> = minor_15["capabilities"]
            .as_array()
            .expect("capabilities array")
            .iter()
            .filter_map(|value| value.as_str())
            .collect();
        assert_eq!(
            ids,
            [
                "apps.install",
                "apps.open",
                "host.mobile.tls",
                "settings.openers.set"
            ]
        );
        // A later minor may withdraw an id (advertised by no Host; the
        // ledger may keep it with both flags off). Every other id a minor introduced stays advertised.
        let withdrawn: Vec<&str> = history
            .iter()
            .flat_map(|entry| entry["withdrawn"].as_array().into_iter().flatten())
            .filter_map(|value| value.as_str())
            .collect();
        let ledger_advertised = ledger_ids(ledger(), |entry| entry.native || entry.tui);
        for id in &withdrawn {
            assert!(
                !ledger_advertised.contains(&(*id).to_owned()),
                "withdrawn {id} must be advertised by no Host"
            );
        }
        let ledger_both = ledger_ids(ledger(), |entry| entry.native && entry.tui);
        for entry in history {
            for id in entry["capabilities"]
                .as_array()
                .expect("capabilities array")
                .iter()
                .filter_map(|value| value.as_str())
                .filter(|id| !withdrawn.contains(id))
            {
                assert!(
                    HEADLESS_HOST_CAPABILITIES.contains(&id),
                    "{id} missing from headless set"
                );
                assert!(
                    NATIVE_HOST_CAPABILITIES.contains(&id),
                    "{id} missing from native set"
                );
                assert!(
                    ledger_both.contains(&id.to_owned()),
                    "{id} missing from the canonical ledger"
                );
            }
        }
    }

    #[cfg(feature = "native-host")]
    #[test]
    fn host_descriptors_advertise_their_capability_sets() {
        assert_eq!(
            HostProtocolDescriptor::headless_v1(),
            HostProtocolDescriptor::advertised_v1(HEADLESS_HOST_CAPABILITIES)
        );
        assert_eq!(
            HostProtocolDescriptor::native_v1(),
            HostProtocolDescriptor::advertised_v1(NATIVE_HOST_CAPABILITIES)
        );
    }

    #[test]
    fn compatibility_is_major_version_only() {
        let descriptor = HostProtocolDescriptor::advertised_v1(HEADLESS_HOST_CAPABILITIES);
        assert!(descriptor.is_compatible_with(1));
        assert!(!descriptor.is_compatible_with(2));
        assert!(descriptor.supports("host.bootstrap"));
        assert!(!descriptor.supports("artifact.upload"));
        assert!(descriptor.supports("artifact.upload.resumable"));
        assert!(descriptor.supports("session.runtime.resume"));
        assert!(!descriptor.supports("session.runtime.restart"));
    }

    #[test]
    fn bootstrap_compatibility_fixture_covers_legacy_future_and_major_mismatch() {
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../../../protocol/host-bootstrap-compatibility-v1.json"
        ))
        .expect("valid compatibility fixture");
        let cases = fixture["cases"].as_array().expect("fixture cases");
        for case in cases {
            let bootstrap = case["bootstrap"].clone();
            let advertised = bootstrap.get("hostProtocol").cloned();
            let compatible = advertised
                .map(serde_json::from_value::<HostProtocolDescriptor>)
                .transpose()
                .expect("descriptor decodes")
                .map(|descriptor| descriptor.is_compatible_with(HOST_PROTOCOL_MAJOR));
            assert_eq!(
                compatible,
                case["compatible"].as_bool(),
                "case {}",
                case["id"]
            );
            let typed: crate::remote_session_backend::RemoteBootstrapSnapshot =
                serde_json::from_value(bootstrap).expect("bootstrap snapshot decodes");
            if case["id"] == "current-host" {
                assert_eq!(
                    typed.sessions[0].active_runtime_id.as_deref(),
                    Some("claude")
                );
                assert_eq!(typed.sessions[0].provider_id, None);
            }
        }
    }
}
