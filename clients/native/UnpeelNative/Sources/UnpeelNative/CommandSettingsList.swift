import Foundation
import UnpeelShared

/// One row of Settings ▸ Commands: a Host preset (global scope), plus the
/// Host's agent record when the command runs a CLI whose Unpeel integration
/// the Host knows about.
struct CommandSettingsItem: Identifiable, Equatable {
    let preset: RemotePresetSummary
    let agent: RemoteAgentSummary?

    var id: String { preset.id }

    /// The Host can install this agent's integration and the user has not.
    var offersIntegrationInstall: Bool {
        guard let agent else { return false }
        return agent.integrationInstallable == true && agent.integrationInstalled != true
    }

    var integrationInstalled: Bool {
        agent?.integrationInstallable == true && agent?.integrationInstalled == true
    }
}

enum CommandSettingsList {
    /// Every global command in the Host's saved order — the launch order —
    /// disabled ones included, so the user can switch them back on.
    static func items(in snapshot: RemoteBootstrapSnapshot?) -> [CommandSettingsItem] {
        guard let snapshot else { return [] }
        let agents = snapshot.workspaceSettings?.availableAgents ?? []
        return snapshot.presets.filter { $0.projectID == nil }.map { preset in
            let executable = executableName(preset.command)
            let agent = executable.isEmpty ? nil : agents.first { $0.command == executable }
            return CommandSettingsItem(preset: preset, agent: agent)
        }
    }

    /// The basename of a command's first word, unquoted: `"/opt/bin/codex" --x`
    /// → `codex`.
    static func executableName(_ command: String) -> String {
        let head = command.trimmingCharacters(in: .whitespacesAndNewlines)
            .split(separator: " ").first.map(String.init) ?? ""
        let unquoted = head.trimmingCharacters(in: CharacterSet(charactersIn: "'\""))
        guard !unquoted.isEmpty else { return "" }
        return URL(fileURLWithPath: unquoted).lastPathComponent
    }

    /// The single row a drag moved: its id and its new index in `new`, which
    /// is its `sortOrder` (an index over every global row). Nil when the
    /// orders are equal or differ by more than one move.
    static func move(from old: [String], to new: [String]) -> (id: String, index: Int)? {
        guard old.count == new.count, old != new, Set(old) == Set(new) else { return nil }
        guard let first = zip(old, new).enumerated().first(where: { $0.element.0 != $0.element.1 })?.offset
        else { return nil }
        for candidate in [old[first], new[first]] {
            if old.filter({ $0 != candidate }) == new.filter({ $0 != candidate }),
               let index = new.firstIndex(of: candidate) {
                return (candidate, index)
            }
        }
        return nil
    }

    /// Generated per-agent defaults stand in for an agent with no saved
    /// command; there is nothing to remove, only to turn off.
    static func isRemovable(_ preset: RemotePresetSummary) -> Bool {
        !preset.id.hasPrefix("__agent_default__:")
    }
}
