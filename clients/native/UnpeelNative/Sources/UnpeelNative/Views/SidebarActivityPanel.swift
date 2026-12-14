//
//  SidebarActivityPanel.swift
//  UnpeelNative
//
//  The sidebar's temporary Activity mode: toggled by the titlebar
//  spinner/bell, it replaces the project tree, footer, and workspace dots
//  with Active (blocked + working, every workspace), Unread (finished, not
//  yet viewed), and Recent (the Local activity log the "All recent" page
//  shows, one row per session). Active/Unread use the menu-bar dropdown's
//  data and rows (`GlobalActivityMenuModel` + `TitlebarActivityMenuRow`),
//  so the surfaces never drift. Toggling the button again returns to the
//  project tree.
//

import AppKit
import SwiftUI

struct SidebarActivityPanel: View {
    @ObservedObject var store: UnpeelStore
    @ObservedObject var model: GlobalActivityMenuModel
    /// Scheduled agent jobs outside Unpeel (LaunchAgents), Local only —
    /// the store's shared scan (the tree badges read it too).
    private var scheduled: ScheduledJobsModel { store.scheduledJobs }
    /// The schedule a Stop button asked to turn off, awaiting confirmation.
    @State private var pendingStop: ScheduledJob?

    private var activity: GlobalActivityMenuSessions { model.activity }

    var body: some View {
        ScrollView {
            LazyVStack(alignment: .leading, spacing: 2) {
                let recent = recentEntries
                if recentLoading && activity.rowCount == 0 {
                    // Nothing knowable yet: skeleton only, no empty-state flash.
                    sectionLabel("Recent")
                    SidebarRecentSkeleton()
                        .transition(.opacity)
                } else if activity.rowCount == 0 && recent.isEmpty && scheduledJobs.isEmpty {
                    emptyState
                } else {
                    // Attention is actionable, so blockers lead Active.
                    if !activity.blockers.isEmpty || !activity.jobs.isEmpty {
                        sectionLabel("Active")
                        rows(activity.blockers, blocked: true)
                        rows(activity.jobs, working: true)
                    }
                    if !activity.finished.isEmpty {
                        sectionLabel("Unread")
                        rows(activity.finished, unread: true)
                    }
                    if recentLoading {
                        sectionLabel("Recent")
                        SidebarRecentSkeleton()
                            .transition(.opacity)
                    } else if !recent.isEmpty {
                        sectionLabel("Recent")
                        ForEach(recent) { entry in
                            recentRow(entry).transition(.opacity)
                        }
                    }
                    if !scheduledJobs.isEmpty {
                        sectionLabel("Scheduled")
                        ForEach(scheduledJobs) { job in
                            scheduledRow(job).transition(.opacity)
                        }
                    }
                }
            }
            .padding(EdgeInsets(
                top: SidebarListPageMetrics.topInset, leading: 8,
                bottom: 12, trailing: 8
            ))
            .animation(
                SidebarMotion.reduceMotion ? nil : .easeOut(duration: 0.25),
                value: recentLoading
            )
        }
        .scrollIndicators(.hidden)
        .mask(SidebarListFadeMask())
        .onAppear {
            model.refreshWorkspaceMetadata()
            store.refreshScheduledJobs()
        }
        .confirmationDialog(
            "Stop this schedule?",
            isPresented: Binding(
                get: { pendingStop != nil },
                set: { if !$0 { pendingStop = nil } }
            ),
            titleVisibility: .visible,
            presenting: pendingStop
        ) { job in
            Button("Stop schedule", role: .destructive) {
                scheduled.stop(job, projects: projectList)
                pendingStop = nil
            }
            Button("Cancel", role: .cancel) { pendingStop = nil }
        } message: { job in
            Text("\(job.displayName) (\(job.schedule)) won't run again until you turn it back on. Its job file is kept.")
        }
        // Stop/Remove normally confirm inline on the tree row, which this
        // mode hides — confirm here instead.
        .confirmationDialog(
            "Stop this session?",
            isPresented: Binding(
                get: { store.confirmingStopSessionID != nil },
                set: { if !$0 { store.cancelStopConfirm() } }
            ),
            titleVisibility: .visible
        ) {
            Button("Stop", role: .destructive) {
                if let id = store.confirmingStopSessionID { store.confirmStopSession(id) }
            }
            Button("Cancel", role: .cancel) { store.cancelStopConfirm() }
        } message: {
            Text("The agent is working; stopping ends its turn. Resume continues the conversation.")
        }
        .confirmationDialog(
            "Remove this session?",
            isPresented: Binding(
                get: { store.confirmingRemoveSessionID != nil },
                set: { if !$0 { store.cancelRemoveConfirm() } }
            ),
            titleVisibility: .visible
        ) {
            Button("Remove", role: .destructive) {
                if let id = store.confirmingRemoveSessionID { store.confirmRemoveSession(id) }
            }
            Button("Cancel", role: .cancel) { store.cancelRemoveConfirm() }
        } message: {
            Text("Deletes Unpeel's terminal output and artifacts for it. The agent's own transcript stays.")
        }
    }

    /// Right-click menu for an Activity row: the tree row's session verbs
    /// that need no inline editor. Sessions outside the current workspace
    /// (Active/Unread rows from other workspaces) and removed sessions get
    /// only the id copy — the store's verbs act on the selected scope.
    @ViewBuilder
    private func sessionMenu(_ sessionID: String) -> some View {
        if let session = store.displaySessionsByID[sessionID] {
            Button("Open") { store.revealSessionInSidebar(sessionID) }
            Button("Show in workspace") {
                store.activitySidebarVisible = false
                store.revealSessionInSidebar(sessionID)
            }
            Divider()
            if store.sessionCanPin(sessionID) {
                let pinned = store.isPinned(sessionID: sessionID, projectID: session.projectID)
                Button(pinned ? "Unpin" : "Pin") {
                    if pinned {
                        store.unpinSession(projectID: session.projectID, sessionID: sessionID)
                    } else {
                        store.pinSession(projectID: session.projectID, sessionID: sessionID)
                    }
                }
            }
            if session.status == .attention, store.sessionCanClearAttention(sessionID) {
                Button("Clear attention") { store.clearAttention(sessionID) }
            }
            if session.status != .starting {
                switch sessionRowResumePresentation(
                    session: session,
                    canRestart: store.sessionCanRestart(sessionID),
                    canResumeAgent: store.sessionCanResumeAgent(sessionID)
                ) {
                case .resumeAgent:
                    Button("Resume Agent") { _ = store.resumeAgentOrSession(sessionID) }
                case .resumeSession:
                    Button("Resume") { _ = store.resumeAgentOrSession(sessionID) }
                default:
                    EmptyView()
                }
            }
            if store.sessionCanNotifyWhenDone(sessionID) {
                Toggle("Notify when done", isOn: Binding(
                    get: { store.notifyWhenDoneSessionIDs.contains(sessionID) },
                    set: { store.setNotifyWhenDone(sessionID, enabled: $0) }
                ))
            }
            Divider()
            if sessionRowShowsCopyTranscript(
                session: session,
                paneItems: store.paneSidebarItems(forRepresentative: sessionID)
            ) {
                Menu("Copy transcript") {
                    Button("Last 20 entries") { store.copyTranscriptMarkdown(sessionID, entries: 20) }
                    Button("Last 50 entries") { store.copyTranscriptMarkdown(sessionID, entries: 50) }
                    Button("Whole conversation") { store.copyTranscriptMarkdown(sessionID, entries: 0) }
                }
            }
            copySessionIDButton(sessionID)
            Divider()
            if store.sessionCanStop(sessionID) {
                Button("Stop") { store.requestStopSession(sessionID) }
            }
            Button(session.isLive ? "Remove session" : "Remove from list", role: .destructive) {
                store.requestRemoveSession(sessionID)
            }
        } else {
            copySessionIDButton(sessionID)
        }
    }

    private func copySessionIDButton(_ sessionID: String) -> some View {
        Button("Copy session ID") {
            NSPasteboard.general.clearContents()
            NSPasteboard.general.setString("Unpeel Session ID: \(sessionID)", forType: .string)
        }
    }

    /// Newest activity-log entry per session, minus sessions already shown
    /// under Active/Unread. The log is Local-only (like the Recent page).
    private var recentEntries: [ActivityLogEntry] {
        guard store.selectedHostScope == .local else { return [] }
        var seen = Set(
            (activity.blockers + activity.jobs + activity.finished).map(\.session.sessionID)
        )
        var result: [ActivityLogEntry] = []
        for entry in store.activityLogEntries.reversed()
        where seen.insert(entry.sessionID).inserted {
            result.append(entry)
            if result.count == Self.recentLimit { break }
        }
        return result
    }

    private static let recentLimit = 50

    private var projectList: [Project] { Array(store.displayProjectsByID.values) }

    private var scheduledJobs: [ScheduledJob] {
        store.selectedHostScope == .local ? scheduled.jobs : []
    }

    /// Active schedules keyed by the Session whose conversation names them.
    private var schedulesBySession: [String: [ScheduledJob]] {
        var result: [String: [ScheduledJob]] = [:]
        for job in scheduledJobs where !job.disabled {
            if let owner = scheduled.owners[job.label] { result[owner, default: []].append(job) }
        }
        return result
    }

    /// The live Session that set this job up, when its transcript says so.
    private func owningSession(_ job: ScheduledJob) -> SessionEntry? {
        scheduled.owners[job.label].flatMap { store.displaySessionsByID[$0] }
    }


    private func scheduledRow(_ job: ScheduledJob) -> some View {
        let owner = owningSession(job)
        var parts = [job.schedule]
        if let owner {
            parts.append("from \(owner.label.isEmpty ? "Untitled session" : owner.label)")
        } else if let projectID = job.projectID, store.displayProjectsByID[projectID] != nil {
            parts.append(store.activityProjectName(projectID))
        }
        if job.disabled {
            parts.append("Off")
        } else if job.running {
            parts.append("Running now")
        } else if let exit = job.lastExit, exit != "0", !exit.hasPrefix("(never") {
            parts.append("Last run failed (\(exit))")
        } else if let next = job.nextRun {
            parts.append("next \(Self.untilString(next))")
        }
        let command = job.agentCommand ?? ""
        let leading: AnyView = job.running
            ? AnyView(BrailleSpinner(color: Theme.toolSpinnerColor(forCommand: command)))
            : job.agentCommand == nil
                ? AnyView(Image(systemName: "clock")
                    .font(.system(size: 11, weight: .medium))
                    .foregroundStyle(Theme.mutedForeground))
                : AnyView(ToolIconView(command: command, size: SidebarRecentRow.iconSize))
        return SidebarRecentRow(
            title: job.displayName,
            subtitle: parts.joined(separator: " · "),
            command: command,
            alive: true,
            leading: leading,
            // The badge marks a Session that owns schedules; a row in the
            // Scheduled section needs no badge to say it's scheduled.
            scheduled: false,
            onStopSchedule: job.disabled ? nil : { pendingStop = job }
        ) {
            // Linked: open the Session that set it up. Otherwise its log.
            if let owner {
                store.revealSessionInSidebar(owner.id)
            } else {
                openScheduledOutput(job)
            }
        }
        .opacity(job.disabled ? 0.55 : 1)
        .help(job.label)
        .contextMenu {
            if job.disabled {
                Button("Turn on schedule") { scheduled.turnOn(job, projects: projectList) }
            } else {
                Button("Run now") { scheduled.runNow(job, projects: projectList) }
                    .disabled(job.running)
                Button("Stop schedule…") { pendingStop = job }
            }
            if let owner {
                Button("Open session that set it up") { store.revealSessionInSidebar(owner.id) }
            }
            if let log = job.logPath, FileManager.default.fileExists(atPath: log) {
                Button("Open log") { NSWorkspace.shared.open(URL(fileURLWithPath: log)) }
            }
            Divider()
            Button("Show script in Finder") {
                NSWorkspace.shared.activateFileViewerSelecting([URL(fileURLWithPath: job.program)])
            }
            Button("Show job file in Finder") {
                NSWorkspace.shared.activateFileViewerSelecting([URL(fileURLWithPath: job.plistPath)])
            }
            Button("Copy job label") {
                NSPasteboard.general.clearContents()
                NSPasteboard.general.setString(job.label, forType: .string)
            }
        }
    }

    /// Click: the run's log if it has one, else the job file in Finder.
    private func openScheduledOutput(_ job: ScheduledJob) {
        if let log = job.logPath, FileManager.default.fileExists(atPath: log) {
            NSWorkspace.shared.open(URL(fileURLWithPath: log))
        } else {
            NSWorkspace.shared.activateFileViewerSelecting([URL(fileURLWithPath: job.plistPath)])
        }
    }

    /// "in 5m / in 3h / in 2d".
    static func untilString(_ date: Date, now: Date = Date()) -> String {
        let minutes = max(0, Int(date.timeIntervalSince(now) / 60))
        if minutes < 1 { return "now" }
        if minutes < 60 { return "in \(minutes)m" }
        if minutes < 60 * 24 { return "in \(minutes / 60)h" }
        return "in \(minutes / (60 * 24))d"
    }

    /// Until the first Host snapshot lands, Recent rows have no live titles
    /// and every session would read as removed (dimmed) — show the skeleton
    /// instead of that misleading list.
    private var recentLoading: Bool {
        store.selectedHostScope == .local && !store.localHostProjectionReady
    }

    private func sectionLabel(_ title: String) -> some View {
        Text(title)
            .font(.system(size: 11, weight: .semibold))
            .foregroundStyle(Theme.mutedForeground)
            .padding(.horizontal, 8)
            .padding(.top, 10)
            .padding(.bottom, 2)
    }

    private func recentRow(_ entry: ActivityLogEntry) -> some View {
        // Live title while the session exists; the logged snapshot keeps
        // removed sessions renderable (dimmed, not clickable).
        let session = store.displaySessionsByID[entry.sessionID]
        let project = store.displayProjectsByID[entry.projectID] != nil
            ? store.activityProjectName(entry.projectID) : entry.projectName
        let event = RecentActivityView.kindLabel(
            entry.kind,
            message: entry.message,
            age: RecentActivityView.ageString(entry.date)
        )
        let schedules = schedulesBySession[entry.sessionID] ?? []
        return SidebarRecentRow(
            title: session?.label ?? entry.title,
            subtitle: project.isEmpty ? event : "\(project) · \(event)",
            command: entry.command,
            alive: session != nil,
            scheduled: !schedules.isEmpty,
            // One schedule: stop it from here. Several: the Scheduled
            // section below lists each with its own Stop.
            onStopSchedule: schedules.count == 1 ? { pendingStop = schedules[0] } : nil
        ) {
            store.revealSessionInSidebar(entry.sessionID)
        }
        .contextMenu { sessionMenu(entry.sessionID) }
    }

    @ViewBuilder
    private func rows(
        _ items: [GlobalActivityMenuItem],
        unread: Bool = false,
        working: Bool = false,
        blocked: Bool = false
    ) -> some View {
        if !items.isEmpty {
            ForEach(items) { item in
                TitlebarActivityMenuRow(
                    title: item.session.title,
                    command: item.session.command,
                    workspace: item.workspaceName,
                    workspaceTint: item.workspaceTint,
                    projectPath: item.session.projectPath,
                    status: item.session.status,
                    alertBody: item.session.alertBody,
                    unread: unread,
                    working: working,
                    blocked: blocked
                ) {
                    // Stay in Activity mode: open the session in the content
                    // pane; the toggle returns to the tree when the user wants.
                    store.revealGlobalActivitySession(
                        workspaceKey: item.workspaceKey,
                        sessionID: item.session.sessionID
                    )
                }
                .contextMenu { sessionMenu(item.session.sessionID) }
            }
        }
    }

    private var emptyState: some View {
        VStack(spacing: 6) {
            Text("No active sessions")
                .font(.system(size: 13, weight: .medium))
                .foregroundStyle(Theme.foreground)
            Text("Active, unread, and recent sessions show up here.")
                .font(.system(size: 11))
                .foregroundStyle(Theme.mutedForeground)
                .multilineTextAlignment(.center)
        }
        .padding(.horizontal, 16)
        .padding(.top, 40)
        .frame(maxWidth: .infinity)
    }
}

/// Placeholder Recent rows shaped like `SidebarRecentRow` (logo, title,
/// subtitle), fading down toward the bottom and pulsing gently while the
/// Host's first snapshot loads. Static under Reduce Motion.
private struct SidebarRecentSkeleton: View {
    private static let rowCount = 8
    /// Varied widths so the placeholder reads as text, not a grid.
    private static let titleWidths: [CGFloat] = [0.72, 0.55, 0.8, 0.62, 0.48, 0.7, 0.58, 0.66]
    private static let subtitleWidths: [CGFloat] = [0.45, 0.6, 0.38, 0.52, 0.42, 0.35, 0.5, 0.4]

    @State private var pulse = false

    var body: some View {
        VStack(alignment: .leading, spacing: 2) {
            ForEach(0..<Self.rowCount, id: \.self) { index in
                row(index)
                    // Fade down: each row dimmer than the one above.
                    .opacity(1 - Double(index) / Double(Self.rowCount))
            }
        }
        .opacity(pulse ? 0.55 : 1)
        .onAppear {
            guard !SidebarMotion.reduceMotion else { return }
            withAnimation(.easeInOut(duration: 0.9).repeatForever(autoreverses: true)) {
                pulse = true
            }
        }
        .accessibilityLabel("Loading recent sessions")
    }

    private func row(_ index: Int) -> some View {
        HStack(alignment: .top, spacing: 8) {
            RoundedRectangle(cornerRadius: 3, style: .continuous)
                .fill(Theme.mutedForeground.opacity(0.16))
                .frame(width: SidebarRecentRow.iconSize, height: SidebarRecentRow.iconSize)
                .frame(width: 16, height: SidebarRecentRow.titleLineHeight)
            GeometryReader { proxy in
                VStack(alignment: .leading, spacing: 6) {
                    bar(width: proxy.size.width * Self.titleWidths[index], height: 9)
                    bar(width: proxy.size.width * Self.subtitleWidths[index], height: 7)
                }
                .padding(.top, 3.5)
            }
        }
        .frame(height: 30)
        .padding(.horizontal, 8)
        .padding(.vertical, 3)
    }

    private func bar(width: CGFloat, height: CGFloat) -> some View {
        Capsule()
            .fill(Theme.mutedForeground.opacity(0.14))
            .frame(width: width, height: height)
    }
}

/// Two-line Recent row: CLI logo, title, then "project · Finished 3h ago".
private struct SidebarRecentRow: View {
    static let iconSize: CGFloat = 12
    static let titleLineHeight: CGFloat = 16
    let title: String
    let subtitle: String
    let command: String
    let alive: Bool
    /// Replaces the CLI logo in the leading column (spinner, clock).
    var leading: AnyView? = nil
    /// Has active scheduled work: a clock badge on the logo.
    var scheduled = false
    /// Trailing stop button that turns the schedule off (confirmed).
    var onStopSchedule: (() -> Void)? = nil
    let onSelect: () -> Void

    @State private var hovering = false

    var body: some View {
        Button(action: { if alive { onSelect() } }) {
            // Same 16pt leading column (8pt gap) as the Active/Unread rows'
            // spinner and dots, so every section's titles line up. The small
            // logo is centred on the title line, not the two-line block.
            HStack(alignment: .top, spacing: 8) {
                Group {
                    if let leading {
                        leading
                    } else {
                        ToolIconView(command: command, size: Self.iconSize)
                    }
                }
                .frame(width: 16, height: Self.titleLineHeight)
                .overlay(alignment: .bottomTrailing) {
                    if scheduled {
                        Image(systemName: "clock.fill")
                            .font(.system(size: 7, weight: .bold))
                            .foregroundStyle(Theme.foreground)
                            .padding(1)
                            .background(Circle().fill(Theme.terminalBackground))
                            .offset(x: 3, y: 3)
                            .accessibilityLabel("Has scheduled work")
                    }
                }
                VStack(alignment: .leading, spacing: 1) {
                    Text(title.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                         ? "Untitled session" : title)
                        .font(.system(size: 13))
                        .foregroundStyle(Theme.foreground)
                        .frame(height: Self.titleLineHeight)
                    Text(subtitle)
                        .font(.system(size: 11))
                        .foregroundStyle(Theme.mutedForeground)
                }
                .lineLimit(1)
                .truncationMode(.tail)
                Spacer(minLength: 0)
                if onStopSchedule != nil {
                    // Room for the stop button overlaid below.
                    Color.clear.frame(width: 18, height: Self.titleLineHeight)
                }
            }
            .padding(.horizontal, 8)
            .padding(.vertical, 6)
            .frame(maxWidth: .infinity, alignment: .leading)
            .contentShape(Rectangle())
            .background(
                RoundedRectangle(cornerRadius: 7, style: .continuous)
                    .fill(hovering && alive ? Theme.hoverRow : .clear)
            )
        }
        .buttonStyle(.plain)
        .compatFocusEffectDisabled()
        .opacity(alive ? 1 : 0.55)
        .onHover { hovering = $0 }
        // Outside the row's Button so the two clicks never conflict.
        .overlay(alignment: .topTrailing) {
            if let onStopSchedule {
                Button(action: onStopSchedule) {
                    Image(systemName: "stop.circle")
                        .font(.system(size: 13, weight: .medium))
                        .foregroundStyle(hovering ? Theme.foreground : Theme.mutedForeground)
                        .frame(width: 18, height: Self.titleLineHeight)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .compatFocusEffectDisabled()
                .help("Stop schedule")
                .padding(.top, 6)
                .padding(.trailing, 8)
            }
        }
    }
}

/// Bottom slot while the sidebar shows Activity: replaces the project footer
/// and workspace dots with the list's own verbs.
struct SidebarActivityFooter: View {
    @ObservedObject var store: UnpeelStore
    @ObservedObject var model: GlobalActivityMenuModel

    var body: some View {
        let finished = model.activity.finished
        HStack(spacing: 2) {
            if !finished.isEmpty, store.canMarkActivityItemsRead(finished) {
                ActivityMenuFooterRow(
                    title: "Mark all as read",
                    systemImage: "checkmark",
                    onSelect: { store.markActivityItemsRead(finished) }
                )
            }
            if store.selectedHostScope == .local {
                ActivityMenuFooterRow(
                    title: "All recent",
                    systemImage: "chevron.right",
                    onSelect: { store.openRecentActivity() }
                )
            }
        }
        .padding(.horizontal, 8)
        .padding(.bottom, 6)
    }
}
