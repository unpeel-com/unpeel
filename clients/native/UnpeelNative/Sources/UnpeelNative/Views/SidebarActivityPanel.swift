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
import UnpeelShared

struct SidebarActivityPanel: View {
    @ObservedObject var store: UnpeelStore
    @ObservedObject var model: GlobalActivityMenuModel

    private var activity: GlobalActivityMenuSessions { model.activity }

    var body: some View {
        ScrollView {
            LazyVStack(alignment: .leading, spacing: 2) {
                let items = listItems
                if items.isEmpty {
                    emptyState
                } else {
                    // One ForEach keyed by Session id across every section,
                    // so a Session that stops spinning SLIDES from Active to
                    // Unread/Recent instead of vanishing and reappearing.
                    ForEach(items) { item in
                        itemView(item)
                            .transition(.opacity)
                    }
                }
            }
            .animation(
                SidebarMotion.reduceMotion ? nil : .spring(response: 0.42, dampingFraction: 0.86),
                value: listItems.map(\.id)
            )
            .padding(EdgeInsets(
                top: SidebarListPageMetrics.topInset, leading: 8,
                bottom: 12, trailing: 8
            ))
        }
        .scrollIndicators(.hidden)
        .mask(SidebarListFadeMask())
        .onAppear {
            model.refreshWorkspaceMetadata()
            store.refreshSchedules(force: true)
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
    // MARK: - One keyed list

    private enum ActivityListItem: Identifiable {
        case header(String)
        case skeleton
        case activity(GlobalActivityMenuItem, ActivityRowKind)
        case recent(ActivityLogEntry)
        case schedule(SessionSchedule)

        /// Session rows share one id space across sections — that shared
        /// identity is what lets a row animate between sections.
        var id: String {
            switch self {
            case let .header(title): return "header:" + title
            case .skeleton: return "skeleton"
            case let .activity(item, _): return "session:" + item.session.sessionID
            case let .recent(entry): return "session:" + entry.sessionID
            case let .schedule(schedule): return "schedule:" + schedule.id
            }
        }
    }

    private enum ActivityRowKind { case blocked, working, unread }

    private var listItems: [ActivityListItem] {
        var items: [ActivityListItem] = []
        var seen = Set<String>()
        func add(_ item: ActivityListItem) {
            if seen.insert(item.id).inserted { items.append(item) }
        }
        if store.activitySidebarMode == .scheduled {
            // The clock's list: schedules only.
            if !schedules.isEmpty {
                add(.header("Scheduled"))
                schedules.forEach { add(.schedule($0)) }
            }
            return items
        }
        let recent = recentEntries
        if recentLoading && activity.rowCount == 0 {
            // Nothing knowable yet: skeleton only, no empty-state flash.
            add(.header("Recent"))
            add(.skeleton)
            return items
        }
        // Attention is actionable, so blockers lead Active.
        if !activity.blockers.isEmpty || !activity.jobs.isEmpty {
            add(.header("Active"))
            activity.blockers.forEach { add(.activity($0, .blocked)) }
            activity.jobs.forEach { add(.activity($0, .working)) }
        }
        let unread = activity.finished.filter { Self.isAgent($0.session.command) }
        if !unread.isEmpty {
            add(.header("Unread"))
            unread.forEach { add(.activity($0, .unread)) }
        }
        if recentLoading {
            add(.header("Recent"))
            add(.skeleton)
        } else if !recent.isEmpty {
            add(.header("Recent"))
            recent.forEach { add(.recent($0)) }
        }
        return items
    }

    @ViewBuilder
    private func itemView(_ item: ActivityListItem) -> some View {
        switch item {
        case let .header(title):
            sectionLabel(title)
        case .skeleton:
            SidebarRecentSkeleton()
        case let .activity(activityItem, kind):
            activityRow(activityItem, kind: kind)
        case let .recent(entry):
            recentRow(entry)
        case let .schedule(schedule):
            scheduledRow(schedule)
        }
    }

    private var recentEntries: [ActivityLogEntry] {
        guard store.selectedHostScope == .local else { return [] }
        var seen = Set(
            (activity.blockers + activity.jobs + activity.finished).map(\.session.sessionID)
        )
        var result: [ActivityLogEntry] = []
        for entry in store.activityLogEntries.reversed()
        where seen.insert(entry.sessionID).inserted
            && Self.isAgent(
                store.displaySessionsByID[entry.sessionID]?.presentationCommand
                    ?? entry.command
            ) {
            result.append(entry)
            if result.count == Self.recentLimit { break }
        }
        return result
    }

    private static let recentLimit = 50

    /// Unread and Recent list agents only: a plain terminal (shell, server,
    /// build) or an App finishing is not something to come back to here.
    /// The presentation command also counts an agent typed into a shell.
    private static func isAgent(_ command: String) -> Bool {
        UnpeelRuntimeCatalog.runtime(command: command)?.kind == .agent
    }


    /// On first, then paused; each group soonest first.
    private var schedules: [SessionSchedule] {
        store.visibleSchedules.sorted { a, b in
            if a.enabled != b.enabled { return a.enabled }
            return (a.nextRun ?? .distantFuture) < (b.nextRun ?? .distantFuture)
        }
    }

    /// Schedules that are on, keyed by the Session they type into.
    private var enabledSchedulesBySession: [String: [SessionSchedule]] {
        Dictionary(grouping: schedules.filter(\.enabled), by: \.sessionID)
    }

    private func scheduledRow(_ schedule: SessionSchedule) -> some View {
        let session = store.displaySessionsByID[schedule.sessionID]
        // The agent that set it up, when that was another Session (an agent
        // scheduling for itself is just the target).
        let creatorID = schedule.createdBy.hasPrefix("session:")
            ? String(schedule.createdBy.dropFirst("session:".count)) : nil
        let creator = creatorID
            .flatMap { $0 == schedule.sessionID ? nil : store.displaySessionsByID[$0] }
        func label(_ entry: SessionEntry) -> String {
            entry.label.isEmpty ? "Untitled session" : entry.label
        }
        var parts = [schedule.timing.description]
        if let session {
            parts.append(creator == nil ? label(session) : "to \(label(session))")
        } else {
            parts.append("session removed")
        }
        if let creator {
            parts.append("from \(label(creator))")
        }
        if !schedule.enabled {
            parts.append("Paused")
        } else if let next = schedule.nextRun {
            parts.append("next \(Self.untilString(next))")
        }
        if schedule.lastRunFailed {
            parts.append("last send failed")
        } else if schedule.lastRunSkipped, let result = schedule.lastResult {
            parts.append("last " + result.replacingOccurrences(of: "skipped: ", with: "skipped — "))
        }
        // The agent's logo leads: the one that set it up, else the target's.
        let command = creator?.presentationCommand ?? session?.presentationCommand ?? ""
        let leading: AnyView = session == nil && creator == nil
            ? AnyView(Image(systemName: "clock")
                .font(.system(size: 11, weight: .medium))
                .foregroundStyle(Theme.mutedForeground))
            : AnyView(ToolIconView(command: command, size: SidebarRecentRow.iconSize))
        return SidebarRecentRow(
            title: schedule.title,
            subtitle: parts.joined(separator: " · "),
            command: command,
            alive: true,
            leading: leading,
            // A row in the Scheduled section needs no badge to say so.
            scheduled: false,
            // Stop = pause: reversible, one click, no dialog.
            onStopSchedule: schedule.enabled ? { store.applySchedule(.pause, schedule) } : nil
        ) {
            if session != nil { store.revealSessionInSidebar(schedule.sessionID) }
        }
        .opacity(schedule.enabled ? 1 : 0.55)
        .help(schedule.text)
        .contextMenu {
            Button("Send now") { store.applySchedule(.runNow, schedule) }
                .disabled(session == nil)
            if schedule.enabled {
                Button("Pause") { store.applySchedule(.pause, schedule) }
            } else {
                Button("Resume") { store.applySchedule(.resume, schedule) }
                    .disabled(session == nil)
            }
            if session != nil {
                Button("Open session") { store.revealSessionInSidebar(schedule.sessionID) }
            }
            if let creator, let creatorID {
                Button("Open \(label(creator))") { store.revealSessionInSidebar(creatorID) }
            }
            Button("Copy message") {
                NSPasteboard.general.clearContents()
                NSPasteboard.general.setString(schedule.text, forType: .string)
            }
            Button("Copy schedule ID") {
                NSPasteboard.general.clearContents()
                NSPasteboard.general.setString(schedule.id, forType: .string)
            }
            Divider()
            Button("Remove schedule…") { store.confirmRemoveSchedule(schedule) }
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
        let schedules = enabledSchedulesBySession[entry.sessionID] ?? []
        return SidebarRecentRow(
            title: session?.label ?? entry.title,
            subtitle: project.isEmpty ? event : "\(project) · \(event)",
            command: entry.command,
            alive: session != nil,
            scheduled: !schedules.isEmpty,
            selected: store.selectedSessionID == entry.sessionID,
            // One schedule: pause it from here. Several: the Scheduled
            // section below lists each with its own Stop.
            onStopSchedule: schedules.count == 1
                ? { store.applySchedule(.pause, schedules[0]) } : nil
        ) {
            store.revealSessionInSidebar(entry.sessionID)
        }
        .contextMenu { sessionMenu(entry.sessionID) }
    }

    private func activityRow(_ item: GlobalActivityMenuItem, kind: ActivityRowKind) -> some View {
        TitlebarActivityMenuRow(
            title: item.session.title,
            command: item.session.command,
            workspace: item.workspaceName,
            workspaceTint: item.workspaceTint,
            projectPath: item.session.projectPath,
            status: item.session.status,
            alertBody: item.session.alertBody,
            unread: kind == .unread,
            working: kind == .working,
            blocked: kind == .blocked,
            selected: store.selectedSessionID == item.session.sessionID
        ) {
            // Opening an Unread row is a deliberate read: take the receipt
            // now rather than waiting on observation, so the row slides to
            // Recent as soon as the Host republishes it.
            if kind == .unread { store.markActivityItemsRead([item]) }
            // Stay in Activity mode: open the session in the content
            // pane; the toggle returns to the tree when the user wants.
            store.revealGlobalActivitySession(
                workspaceKey: item.workspaceKey,
                sessionID: item.session.sessionID
            )
        }
        .contextMenu { sessionMenu(item.session.sessionID) }
    }

    private var emptyState: some View {
        VStack(spacing: 6) {
            let scheduled = store.activitySidebarMode == .scheduled
            Text(scheduled ? "Nothing scheduled" : "No active sessions")
                .font(.system(size: 13, weight: .medium))
                .foregroundStyle(Theme.foreground)
            Text(scheduled
                 ? "Ask an agent to schedule a message, or use unpeel schedules add."
                 : "Active, unread, and recent sessions show up here.")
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
    /// The open Session: muted background.
    var selected = false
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
                    .fill(selected ? Theme.hoverRow
                          : hovering && alive ? Theme.hoverRow.opacity(0.6) : .clear)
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
            if store.activitySidebarMode == .activity,
               !finished.isEmpty, store.canMarkActivityItemsRead(finished) {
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
