//
//  BrowserProfilesSection.swift
//  UnpeelNative
//
//  Settings ▸ Browser ▸ Profiles: named browser profiles, the workspace
//  default, per-project overrides, and "Open to sign in".
//

import SwiftUI

/// Profiles are saved browser identities (cookies, logins, site data) that
/// belong to this workspace. The Host resolves each Session's profile as
/// project override → workspace default → legacy browser scope
/// (state.rs `BrowserSettings::profile_choice`).
struct BrowserProfilesSection: View {
    @ObservedObject var store: UnpeelStore

    @State private var info: [String: BrowserProfileInfo] = [:]
    @State private var newProfileName = ""
    @State private var showingNewProfile = false
    @State private var renaming: BrowserProfile?
    @State private var renameDraft = ""
    @State private var deleting: BrowserProfile?
    @State private var busyRoot: String?
    @State private var message: String?

    private var settings: BrowserSettings { store.browserSettings }

    var body: some View {
        Group {
            defaultSection
            profilesSection
            overridesSection
        }
        .task(id: settings.profiles.map(\.root)) { await refreshInfo() }
        .alert("New browser profile", isPresented: $showingNewProfile) {
            TextField("Name, e.g. Work", text: $newProfileName)
            Button("Create") {
                store.createBrowserProfile(named: newProfileName)
                newProfileName = ""
            }
            Button("Cancel", role: .cancel) { newProfileName = "" }
        } message: {
            Text("A separate browser with its own logins. Assign it as the workspace default "
                + "or to individual projects.")
        }
        .alert("Rename profile", isPresented: Binding(
            get: { renaming != nil },
            set: { if !$0 { renaming = nil } }
        )) {
            TextField("Name", text: $renameDraft)
            Button("Rename") {
                if let renaming { store.renameBrowserProfile(renaming.id, to: renameDraft) }
                renaming = nil
            }
            Button("Cancel", role: .cancel) { renaming = nil }
        }
        .confirmationDialog(
            "Delete \u{201C}\(deleting?.name ?? "")\u{201D}?",
            isPresented: Binding(get: { deleting != nil }, set: { if !$0 { deleting = nil } }),
            titleVisibility: .visible
        ) {
            Button("Delete Profile", role: .destructive) {
                guard let profile = deleting else { return }
                deleting = nil
                Task {
                    busyRoot = profile.root
                    message = await store.deleteBrowserProfile(profile)
                    busyRoot = nil
                }
            }
        } message: {
            Text("Its cookies, logins, and site data are deleted. Projects that use it switch "
                + "to the workspace default.")
        }
    }

    // MARK: Default

    private var defaultSection: some View {
        Section {
            LabeledContent {
                Picker(
                    "",
                    selection: Binding(
                        get: { settings.defaultProfileChoice },
                        set: { choice in
                            store.updateBrowserSettings { $0.setDefaultProfileChoice(choice) }
                        }
                    )
                ) {
                    builtInChoices(includeDefault: false)
                }
                .labelsHidden()
                .pickerStyle(.menu)
                .fixedSize()
            } label: {
                VStack(alignment: .leading, spacing: 1) {
                    Text("Default profile")
                        .font(.system(size: 13))
                        .foregroundStyle(Theme.foreground)
                    Text(Self.choiceDescription(settings.defaultProfileChoice, settings: settings))
                        .font(.system(size: 11))
                        .foregroundStyle(Theme.mutedForeground)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
        } header: {
            SettingsSectionHeader(
                title: "Browser profile",
                description: "Which saved browser (cookies, logins, site data) agents in this "
                    + "workspace use. Sessions that share a profile share one window, each "
                    + "with its own tab."
            )
        }
    }

    // MARK: Profiles

    private var profilesSection: some View {
        Section {
            if settings.profiles.isEmpty {
                Text("No named profiles yet. Create one to keep separate logins, such as "
                    + "Work and Personal, and assign it to projects.")
                    .font(.system(size: 12))
                    .foregroundStyle(Theme.mutedForeground)
                    .fixedSize(horizontal: false, vertical: true)
            }
            ForEach(settings.profiles) { profile in
                profileRow(profile)
            }
            HStack {
                Button("New Profile…") { showingNewProfile = true }
                    .controlSize(.small)
                Spacer()
                if let message {
                    Text(message)
                        .font(.system(size: 11))
                        .foregroundStyle(Theme.mutedForeground)
                        .lineLimit(2)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
        } header: {
            SettingsSectionHeader(
                title: "Profiles",
                description: "Open a profile to sign in to your accounts once by hand; agents "
                    + "using it start out signed in. You can also sign in by taking over the "
                    + "agent's browser, from here or your phone."
            )
        }
    }

    private func profileRow(_ profile: BrowserProfile) -> some View {
        let details = info[profile.root]
        return LabeledContent {
            HStack(spacing: 6) {
                if busyRoot == profile.root {
                    ProgressView().controlSize(.small)
                }
                Button("Open to Sign In") {
                    Task {
                        busyRoot = profile.root
                        message = await store.openBrowserProfileForSignIn(profile.root)
                            ?? "\u{201C}\(profile.name)\u{201D} is open in a browser window."
                        busyRoot = nil
                        await refreshInfo()
                    }
                }
                .controlSize(.small)
                .disabled(busyRoot != nil)
                Menu {
                    Button("Rename…") {
                        renameDraft = profile.name
                        renaming = profile
                    }
                    Button("Delete…", role: .destructive) { deleting = profile }
                } label: {
                    Image(systemName: "ellipsis")
                }
                .menuStyle(.borderlessButton)
                .menuIndicator(.hidden)
                .fixedSize()
            }
        } label: {
            VStack(alignment: .leading, spacing: 1) {
                HStack(spacing: 6) {
                    Text(profile.name)
                        .font(.system(size: 13))
                        .foregroundStyle(Theme.foreground)
                    if details?.running == true {
                        Text("Open")
                            .font(.system(size: 10, weight: .medium))
                            .foregroundStyle(Theme.mutedForeground)
                            .padding(.horizontal, 5)
                            .padding(.vertical, 1)
                            .background(Capsule().fill(Theme.mutedForeground.opacity(0.15)))
                    }
                }
                Text(Self.profileSummary(profile, details: details, settings: settings,
                                         projects: store.browserProfileProjects))
                    .font(.system(size: 11))
                    .foregroundStyle(Theme.mutedForeground)
                    .fixedSize(horizontal: false, vertical: true)
            }
        }
    }

    // MARK: Project overrides

    private var overridesSection: some View {
        Section {
            let projects = store.browserProfileProjects
            if projects.isEmpty {
                Text("Add a project to choose a profile for it.")
                    .font(.system(size: 12))
                    .foregroundStyle(Theme.mutedForeground)
            }
            ForEach(projects) { project in
                LabeledContent {
                    Picker(
                        "",
                        selection: Binding(
                            get: { overrideChoice(for: project.id) },
                            set: { store.setProjectBrowserProfile(project.id, choice: $0) }
                        )
                    ) {
                        builtInChoices(includeDefault: true)
                    }
                    .labelsHidden()
                    .pickerStyle(.menu)
                    .fixedSize()
                } label: {
                    Text(project.name)
                        .font(.system(size: 13))
                        .foregroundStyle(Theme.foreground)
                        .lineLimit(1)
                }
            }
        } header: {
            SettingsSectionHeader(
                title: "Projects",
                description: "Give a project its own profile, for example a client's accounts. "
                    + "Its worktrees use the same one."
            )
        }
    }

    /// The stored override, or "" (workspace default) when it names a
    /// deleted profile.
    private func overrideChoice(for projectID: String) -> String {
        guard let value = settings.projectProfiles[projectID] else { return "" }
        if ["private", "project", "workspace"].contains(value) { return value }
        return settings.profiles.contains(where: { $0.id == value }) ? value : ""
    }

    @ViewBuilder
    private func builtInChoices(includeDefault: Bool) -> some View {
        if includeDefault {
            Text("Workspace default").tag("")
            Divider()
        }
        Text("Separate per project").tag("project")
        Text("Shared across this workspace").tag("workspace")
        Text("Private (fresh each session)").tag(includeDefault ? "private" : "session")
        if !settings.profiles.isEmpty {
            Divider()
            ForEach(settings.profiles) { profile in
                Text(profile.name).tag(profile.id)
            }
        }
    }

    private func refreshInfo() async {
        info = await store.browserProfileInfo(roots: settings.profiles.map(\.root))
    }

    // MARK: Copy

    static func choiceDescription(_ choice: String, settings: BrowserSettings) -> String {
        if let profile = settings.profiles.first(where: { $0.id == choice }) {
            return "Every project uses \u{201C}\(profile.name)\u{201D} unless it has its own "
                + "profile below."
        }
        return BrowserAccessSections.profileModeDescription(choice)
    }

    static func profileSummary(
        _ profile: BrowserProfile,
        details: BrowserProfileInfo?,
        settings: BrowserSettings,
        projects: [Project]
    ) -> String {
        var parts: [String] = []
        let users = projects.filter { settings.projectProfiles[$0.id] == profile.id }.map(\.name)
        if settings.defaultProfile == profile.id {
            parts.append(users.isEmpty ? "Workspace default" : "Workspace default, plus "
                + users.joined(separator: ", "))
        } else if !users.isEmpty {
            parts.append("Used by " + users.joined(separator: ", "))
        } else {
            parts.append("Not assigned")
        }
        if let sites = details?.sites, !sites.isEmpty {
            parts.append("Recent sites: " + sites.prefix(4).joined(separator: ", "))
        } else if details?.exists != true {
            parts.append("Not used yet")
        }
        return parts.joined(separator: " · ")
    }
}
