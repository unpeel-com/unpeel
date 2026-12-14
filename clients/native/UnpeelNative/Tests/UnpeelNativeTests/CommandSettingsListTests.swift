import Foundation
import Testing
import UnpeelShared
@testable import UnpeelNative

struct CommandSettingsListTests {
    private func snapshot(presets: [RemotePresetSummary], agents: [RemoteAgentSummary]) throws -> RemoteBootstrapSnapshot {
        let object: [String: Any] = [
            "protocolVersion": 1, "folders": [], "projects": [], "sessions": [], "capturedAtUnixMs": 1,
            "presets": try JSONSerialization.jsonObject(with: JSONEncoder().encode(presets)),
            "workspaceSettings": [
                "sidebarStoppedLimit": 5, "browserDefaultAccess": "on", "mcpNonchildWriteAccess": "ask",
                "computerAccess": "ask", "mcpWorktreeAccess": false, "mcpAutoAddBrowserScreenshots": true,
                "availableAgents": try JSONSerialization.jsonObject(with: JSONEncoder().encode(agents)),
            ],
        ]
        return try JSONDecoder().decode(
            RemoteBootstrapSnapshot.self, from: JSONSerialization.data(withJSONObject: object)
        )
    }

    private func agent(_ id: String, command: String, installable: Bool, installed: Bool) throws -> RemoteAgentSummary {
        try JSONDecoder().decode(RemoteAgentSummary.self, from: JSONSerialization.data(withJSONObject: [
            "id": id, "name": id, "command": command, "installed": true,
            "integrationInstallable": installable, "integrationInstalled": installed,
            "integrationSummary": "Edits \(command)'s config",
        ]))
    }

    @Test func listsEveryGlobalCommandInHostOrderAndMatchesAgentsByExecutable() throws {
        let snap = try snapshot(
            presets: [
                RemotePresetSummary(id: "a", label: "Codex", command: "/opt/bin/codex --yolo"),
                RemotePresetSummary(id: "b", label: "htop", command: "htop", enabled: false),
                RemotePresetSummary(id: "c", label: "Claude", command: "'claude'", quickLaunch: true),
                RemotePresetSummary(id: "p", label: "Project", command: "make", projectID: "proj"),
            ],
            agents: [
                try agent("codex", command: "codex", installable: true, installed: false),
                try agent("claude", command: "claude", installable: true, installed: true),
            ]
        )
        let items = CommandSettingsList.items(in: snap)
        // Disabled commands stay listed (shown off); project-scoped ones do not.
        #expect(items.map(\.id) == ["a", "b", "c"])
        #expect(items[0].agent?.id == "codex")
        #expect(items[0].offersIntegrationInstall)
        #expect(items[1].agent == nil)
        #expect(!items[1].offersIntegrationInstall)
        #expect(items[2].agent?.id == "claude")
        #expect(items[2].integrationInstalled)
        #expect(!items[2].offersIntegrationInstall)
    }

    @Test func executableNameIsTheUnquotedBasename() {
        #expect(CommandSettingsList.executableName("/usr/local/bin/claude --resume") == "claude")
        #expect(CommandSettingsList.executableName("  'gemini' --yolo") == "gemini")
        #expect(CommandSettingsList.executableName("") == "")
    }

    @Test func aDragResolvesToOneSortOrderPatch() {
        let old = ["a", "b", "c", "d"]
        #expect(CommandSettingsList.move(from: old, to: ["b", "c", "a", "d"])! == ("a", 2))
        #expect(CommandSettingsList.move(from: old, to: ["d", "a", "b", "c"])! == ("d", 0))
        #expect(CommandSettingsList.move(from: old, to: ["a", "c", "b", "d"]) != nil)
        #expect(CommandSettingsList.move(from: old, to: old) == nil)
        #expect(CommandSettingsList.move(from: old, to: ["b", "a", "d", "c"]) == nil)
    }

    @Test func generatedAgentDefaultsCannotBeRemoved() {
        #expect(!CommandSettingsList.isRemovable(RemotePresetSummary(id: "__agent_default__:codex", label: "Codex", command: "codex")))
        #expect(CommandSettingsList.isRemovable(RemotePresetSummary(id: "p1", label: "htop", command: "htop")))
    }

    @Test func launchersNeverOfferDisabledCommands() {
        let presets = [
            Preset(id: "on", label: "Claude", command: "claude", enabled: true, quickLaunch: true),
            Preset(id: "off", label: "Codex", command: "codex", enabled: false, quickLaunch: true),
        ]
        #expect(collectQuickPresetGroups(presets).flatMap(\.presets).map(\.id) == ["on"])
    }
}
