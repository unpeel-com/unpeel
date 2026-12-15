//
//  SessionsAccessSections.swift
//  UnpeelNative
//
//  The Sessions half of Settings ▸ Agent access.
//

import SwiftUI

/// The Sessions-domain policies of the unified unpeel MCP server, rendered
/// as Form sections inside `AgentAccessSettingsPanel`. The compatibility
/// feature gate is still `sessionsMcp`; nothing here drives a restart.
struct SessionsAccessSections: View {
    @ObservedObject var store: UnpeelStore

    var body: some View {
        Group {
            accessModelSection
            writeAccessSection
            worktreeAccessSection
            gallerySection
            approvedPairsSection
        }
    }

    /// Explains the access model: reads are open everywhere and every write to
    /// another session goes through the policy below.
    private var accessModelSection: some View {
        Section {
            Text("Every session can read every other session. Writing to another session "
                + "follows the setting below — by default Unpeel asks you the first time and "
                + "remembers your answer per pair. Sidebar groups are organizational only, "
                + "and agents never create or close sessions unless you right-click one and "
                + "set its Agent access to Create & remove.")
                .font(.system(size: 13))
                .foregroundStyle(Theme.mutedForeground)
                .fixedSize(horizontal: false, vertical: true)
        } header: {
            SettingsSectionHeader(
                title: "Sessions",
                description: "How agent sessions can see and control each other. Reads are open; "
                    + "writes follow the policy below."
            )
        }
    }

    /// The app-wide inter-session write policy. Applied live — the host
    /// re-reads it on every write.
    /// Let sessions create Unpeel-managed worktrees (create_worktree/
    /// list_worktrees actions). Only rendered while the Worktrees
    /// experimental feature is on; session creation stays user-only either
    /// way — this grants checkout prep, not agent spawning.
    @ViewBuilder
    private var worktreeAccessSection: some View {
        if UnpeelFeatureFlags.isEnabled(.worktrees) {
            Section {
                LabeledContent {
                    Toggle(
                        "",
                        isOn: Binding(
                            get: { store.mcpWorktreeAccess },
                            set: { store.setMcpWorktreeAccess($0) }
                        )
                    )
                    .toggleStyle(.switch)
                    .labelsHidden()
                    .controlSize(.small)
                } label: {
                    VStack(alignment: .leading, spacing: 1) {
                        Text("Let sessions create worktrees")
                            .font(.system(size: 13))
                            .foregroundStyle(Theme.foreground)
                        Text("Agents can prepare isolated git worktrees as child projects "
                            + "in the sidebar. Launching sessions into them is still up to "
                            + "you. Applies immediately.")
                            .font(.system(size: 11))
                            .foregroundStyle(Theme.mutedForeground)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                }
            }
        }
    }

    private var writeAccessSection: some View {
        Section {
            LabeledContent {
                Picker(
                    "",
                    selection: Binding(
                        get: { store.mcpNonChildWriteAccess },
                        set: { store.setMcpNonChildWriteAccess($0) }
                    )
                ) {
                    ForEach(McpNonChildWriteAccess.allCases) { policy in
                        Text(policy.label).tag(policy)
                    }
                }
                .labelsHidden()
                .pickerStyle(.menu)
                .fixedSize()
            } label: {
                VStack(alignment: .leading, spacing: 1) {
                    Text("Writing to other sessions")
                        .font(.system(size: 13))
                        .foregroundStyle(Theme.foreground)
                    Text(store.mcpNonChildWriteAccess.detail)
                        .font(.system(size: 11))
                        .foregroundStyle(Theme.mutedForeground)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
        } header: {
            SettingsSectionHeader(
                title: "Write access",
                description: "What happens when a session writes to another session."
            )
        }
    }

    /// Browser screenshots have always landed in the gallery. Keep that as
    /// the default while letting users who take many diagnostic captures keep
    /// them private until an agent publishes a selected image with
    /// `add_to_gallery`.
    private var gallerySection: some View {
        Section {
            LabeledContent {
                Toggle(
                    "",
                    isOn: Binding(
                        get: { store.mcpAutoAddBrowserScreenshots },
                        set: { store.setMcpAutoAddBrowserScreenshots($0) }
                    )
                )
                .toggleStyle(.switch)
                .labelsHidden()
                .controlSize(.small)
            } label: {
                VStack(alignment: .leading, spacing: 1) {
                    Text("Add browser screenshots automatically")
                        .font(.system(size: 13))
                        .foregroundStyle(Theme.foreground)
                    Text(store.mcpAutoAddBrowserScreenshots
                        ? "Browser MCP screenshots appear in the current session's Artifacts."
                        : "Browser captures stay out of Artifacts until an agent adds a "
                            + "selected image with Sessions use. Explicit phone screenshot "
                            + "requests are still added.")
                        .font(.system(size: 11))
                        .foregroundStyle(Theme.mutedForeground)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
        } header: {
            SettingsSectionHeader(
                title: "Artifacts",
                description: "Choose whether Browser MCP captures are published as they are taken."
            )
        }
    }

    /// The remembered caller→target pairs the user has approved. Revoking a
    /// pair makes the next write ask again.
    private var approvedPairsSection: some View {
        Section {
            let pairs = approvedPairs
            if pairs.isEmpty {
                Text("No approved sessions. When you allow a write from the approval "
                    + "dialog, the pair appears here.")
                    .font(.system(size: 12))
                    .foregroundStyle(Theme.mutedForeground)
                    .fixedSize(horizontal: false, vertical: true)
            } else {
                ForEach(pairs, id: \.id) { pair in
                    LabeledContent {
                        Button("Revoke") {
                            store.revokeMcpWriteApproval(
                                caller: pair.caller, target: pair.target
                            )
                        }
                        .controlSize(.small)
                    } label: {
                        VStack(alignment: .leading, spacing: 1) {
                            Text("\(store.sessionDisplayName(pair.caller)) → "
                                + "\(store.sessionDisplayName(pair.target))")
                                .font(.system(size: 13))
                                .foregroundStyle(Theme.foreground)
                            Text("Can type into the session without asking.")
                                .font(.system(size: 11))
                                .foregroundStyle(Theme.mutedForeground)
                        }
                    }
                }
            }
        } header: {
            SettingsSectionHeader(
                title: "Approved sessions",
                description: "Write approvals you've granted. Each lives until either "
                    + "session is removed."
            )
        }
    }

    private var approvedPairs: [(id: String, caller: String, target: String)] {
        store.mcpWriteApprovals
            .flatMap { caller, targets in
                targets.map { (id: "\(caller)→\($0)", caller: caller, target: $0) }
            }
            .sorted { $0.id < $1.id }
    }

}

