//
//  AgentAccessSettingsPanel.swift
//  UnpeelNative
//
//  Settings ▸ Agent access: what agents may do through Unpeel's tools.
//

import SwiftUI

/// The Sessions domain's policies (open reads, approval-controlled writes,
/// worktrees, gallery, remembered pairs). The Browser domain has its own
/// Settings ▸ Browser tab. Follows the `sessionsMcp` feature gate.
struct AgentAccessSettingsPanel: View {
    @ObservedObject var store: UnpeelStore

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            Form {
                Section {} header: {
                    SettingsPaneHeader(
                        title: "Agent access",
                        description: "What connected agents may do through Unpeel's tools: read and "
                            + "type into your other sessions, prepare "
                            + "worktrees, and publish to the gallery. Reads are open; every write "
                            + "follows the policies here. This is a cooperative policy for agents "
                            + "using Unpeel's tools, not a sandbox."
                    )
                    .padding(.bottom, 4)
                }

                if UnpeelFeatureFlags.isEnabled(.sessionsMcp) {
                    SessionsAccessSections(store: store)
                }
                if !UnpeelFeatureFlags.isEnabled(.sessionsMcp) {
                    Section {
                        Text("Turn on Sessions use under Features to configure agent access.")
                            .font(.system(size: 13))
                            .foregroundStyle(Theme.mutedForeground)
                    }
                }
            }
            .formStyle(.grouped)
            .scrollContentBackground(.hidden)
        }
    }
}

/// Settings ▸ Browser: the agent browser — who may use it, which browser
/// profile it uses (per Session, per project, or shared across this
/// workspace), site rules, and saved logins.
struct BrowserSettingsPanel: View {
    @ObservedObject var store: UnpeelStore

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            Form {
                Section {} header: {
                    SettingsPaneHeader(
                        title: "Browser",
                        description: "A real browser your agents can use, isolated from your own "
                            + "browser. Choose which agents may use it, how logins are shared, and "
                            + "which sites it may open. You can watch it and take over from the "
                            + "terminal's browser button. This is a cooperative policy for agents "
                            + "using Unpeel's tools, not a sandbox."
                    )
                    .padding(.bottom, 4)
                }
                BrowserAccessSections(store: store)
            }
            .formStyle(.grouped)
            .scrollContentBackground(.hidden)
        }
    }
}
