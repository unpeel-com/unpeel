import Foundation
import Testing
@testable import UnpeelShared

/// Workspace settings and preset DTOs after Plugins were retired: the agent
/// inventory stays (integration status per command), plugin order and
/// activation are gone, and fields older Hosts still send decode harmlessly.
struct WorkspaceSettingsProtocolTests {
    private let legacySettings = Data(#"{"autoStopArchiveMinutes":120,"sidebarStoppedLimit":5,"browserDefaultAccess":"on","mcpNonchildWriteAccess":"ask","computerAccess":"ask","mcpWorktreeAccess":false,"mcpAutoAddBrowserScreenshots":true}"#.utf8)

    @Test func legacyPresetScopeSurvivesRoundTripAndMissingScopeStaysGlobal() throws {
        let scoped = RemotePresetSummary(id: "shared", label: "Project", command: "claude --plan", projectID: "project")
        let global = RemotePresetSummary(id: "shared", label: "Global", command: "claude")
        let data = try JSONEncoder().encode([scoped, global])
        #expect(try JSONDecoder().decode([RemotePresetSummary].self, from: data) == [scoped, global])
    }

    @Test func olderHostsStillDecodeWithoutAgentInventory() throws {
        let settings = try JSONDecoder().decode(RemoteWorkspaceSettings.self, from: legacySettings)
        #expect(settings.availableAgents == nil)
    }

    @Test func retiredPluginFieldsFromOlderHostsAreIgnored() throws {
        var object = try #require(JSONSerialization.jsonObject(with: legacySettings) as? [String: Any])
        object["pluginActivation"] = ["com.openai.codex": false]
        object["pluginOrder"] = ["com.openai.codex"]
        object["availableAgents"] = [["id": "com.openai.codex", "name": "Codex", "command": "codex", "installed": true,
                                      "integrationInstallable": true, "integrationInstalled": false]]
        let settings = try JSONDecoder().decode(RemoteWorkspaceSettings.self, from: JSONSerialization.data(withJSONObject: object))
        #expect(settings.availableAgents?.first?.integrationInstallable == true)
        #expect(settings.availableAgents?.first?.integrationInstalled == false)
        #expect(try JSONDecoder().decode(RemoteWorkspaceSettings.self, from: JSONEncoder().encode(settings)) == settings)
    }

    @Test func settingsPatchNeverEncodesPluginKeys() throws {
        let patch = RemoteWorkspaceSettingsPatch(sidebarStoppedLimit: 5)
        #expect(!patch.isEmpty)
        let object = try #require(JSONSerialization.jsonObject(with: JSONEncoder().encode(patch)) as? [String: Any])
        #expect(Set(object.keys) == ["sidebarStoppedLimit"])
        #expect(RemoteWorkspaceSettingsPatch().isEmpty)
    }

    /// `enabled` rides `settings.presets.set` only when set; an omitted
    /// field leaves the Host's value alone, and `settings.presets.enabled`
    /// is the capability that says the Host honors it.
    @Test func presetPatchEncodesEnabledOnlyWhenSet() throws {
        let off = try #require(JSONSerialization.jsonObject(
            with: JSONEncoder().encode(RemotePresetPatch(presetID: "p1", enabled: false))
        ) as? [String: Any])
        #expect(Set(off.keys) == ["presetID", "enabled"])
        #expect(off["enabled"] as? Bool == false)
        let star = try #require(JSONSerialization.jsonObject(
            with: JSONEncoder().encode(RemotePresetPatch(presetID: "p1", quickLaunch: true))
        ) as? [String: Any])
        #expect(star["enabled"] == nil)
        #expect(RemoteControlProtocol.presetsEnabledCapability == "settings.presets.enabled")
    }

    @Test func disabledPresetsDecodeAsOff() throws {
        let preset = try JSONDecoder().decode(RemotePresetSummary.self, from: Data(
            #"{"id":"p","label":"htop","command":"htop","enabled":false,"quickLaunch":false,"isDefault":false}"#.utf8
        ))
        #expect(!preset.enabled)
    }
}
