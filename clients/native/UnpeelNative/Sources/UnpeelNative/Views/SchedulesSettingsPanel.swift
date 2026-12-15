//
//  SchedulesSettingsPanel.swift
//  UnpeelNative
//
//  Settings ▸ Schedules: every scheduled message in the selected workspace
//  (`schedules.json` in its home, run by its Host worker). A schedule is a
//  message to an agent at a time or on a repeat — Unpeel's own /loop. Agents
//  create them through Unpeel MCP; this page reviews and manages them.
//

import AppKit
import SwiftUI

struct SchedulesSettingsPanel: View {
    @ObservedObject var store: UnpeelStore

    /// Refreshes "next in 5m" and picks up Host-side changes.
    private static let tick = Timer.publish(every: 10, on: .main, in: .common).autoconnect()

    var body: some View {
        Form {
            Section {} header: {
                SettingsPaneHeader(
                    title: "Schedules",
                    description: "Messages the Host sends to an agent later or on a "
                        + "repeat: \u{201C}check the deploy every hour\u{201D}, "
                        + "\u{201C}summarize my inbox at 9\u{201D}. Ask an agent to "
                        + "set one up. Each workspace has its own."
                )
                .padding(.bottom, 4)
            }

            if store.scheduleHome == nil {
                Section {
                    Text("Schedules on this Host aren't shown here yet. They still "
                        + "run; manage them with unpeel schedules on that machine.")
                        .font(.system(size: 13))
                        .foregroundStyle(Theme.mutedForeground)
                        .fixedSize(horizontal: false, vertical: true)
                }
            } else {
                listSection
            }
        }
        .formStyle(.grouped)
        .scrollContentBackground(.hidden)
        .onAppear { store.refreshSchedules(force: true) }
        .onReceive(Self.tick) { _ in store.refreshSchedules() }
    }

    /// On first, then paused; each group soonest first.
    private var schedules: [SessionSchedule] {
        store.visibleSchedules.sorted { a, b in
            if a.enabled != b.enabled { return a.enabled }
            return (a.nextRun ?? .distantFuture) < (b.nextRun ?? .distantFuture)
        }
    }

    private var listSection: some View {
        Section {
            if schedules.isEmpty {
                Text("Nothing scheduled. Ask an agent something like "
                    + "\u{201C}every morning at 9, check the build\u{201D}.")
                    .font(.system(size: 13))
                    .foregroundStyle(Theme.mutedForeground)
                    .fixedSize(horizontal: false, vertical: true)
            } else {
                ForEach(schedules) { schedule in
                    ScheduleSettingsRow(store: store, schedule: schedule)
                }
            }
        } header: {
            SettingsSectionHeader(
                title: "This workspace",
                description: "Paused schedules keep their time and can be resumed. "
                    + "A stopped session is resumed before its message is sent."
            )
        }
    }
}

private struct ScheduleSettingsRow: View {
    @ObservedObject var store: UnpeelStore
    let schedule: SessionSchedule

    private var target: SessionEntry? { store.displaySessionsByID[schedule.sessionID] }

    /// The agent that set it up, when that was another Session.
    private var creatorID: String? {
        guard schedule.createdBy.hasPrefix("session:") else { return nil }
        let id = String(schedule.createdBy.dropFirst("session:".count))
        return id == schedule.sessionID ? nil : id
    }

    private var creator: SessionEntry? { creatorID.flatMap { store.displaySessionsByID[$0] } }

    private func label(_ entry: SessionEntry) -> String {
        entry.label.isEmpty ? "Untitled session" : entry.label
    }

    private var detail: String {
        var parts = [schedule.timing.description]
        if let target {
            parts.append(creator == nil ? label(target) : "to \(label(target))")
        } else {
            parts.append("session removed")
        }
        if let creator { parts.append("from \(label(creator))") }
        if schedule.enabled, let next = schedule.nextRun {
            parts.append("next \(Self.untilString(next))")
        }
        return parts.joined(separator: " · ")
    }

    private var lastResult: String? {
        guard let result = schedule.lastResult else { return nil }
        if schedule.lastRunFailed { return "Last send failed: " + result.replacingOccurrences(of: "failed: ", with: "") }
        if schedule.lastRunSkipped {
            return "Last run " + result.replacingOccurrences(of: "skipped: ", with: "skipped — ")
        }
        return nil
    }

    var body: some View {
        LabeledContent {
            HStack(spacing: 8) {
                Toggle("", isOn: Binding(
                    get: { schedule.enabled },
                    set: { store.applySchedule($0 ? .resume : .pause, schedule) }
                ))
                .toggleStyle(.switch)
                .labelsHidden()
                .disabled(target == nil && !schedule.enabled)
                .help(schedule.enabled ? "Pause" : "Resume")

                Menu {
                    Button("Send now") { store.applySchedule(.runNow, schedule) }
                        .disabled(target == nil)
                    if target != nil {
                        Button("Open session") { openSession(schedule.sessionID) }
                    }
                    if let creator, let creatorID {
                        Button("Open \(label(creator))") { openSession(creatorID) }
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
                } label: {
                    Image(systemName: "ellipsis.circle")
                }
                .menuStyle(.borderlessButton)
                .menuIndicator(.hidden)
                .fixedSize()
            }
        } label: {
            HStack(alignment: .top, spacing: 10) {
                ToolIconView(
                    command: creator?.presentationCommand ?? target?.presentationCommand ?? "",
                    size: 16
                )
                .frame(width: 18, height: 18)
                VStack(alignment: .leading, spacing: 2) {
                    Text(schedule.title)
                        .font(.system(size: 13))
                        .foregroundStyle(Theme.foreground)
                        .lineLimit(2)
                    Text(detail)
                        .font(.system(size: 11))
                        .foregroundStyle(Theme.mutedForeground)
                        .lineLimit(1)
                    if let lastResult {
                        Text(lastResult)
                            .font(.system(size: 11))
                            .foregroundStyle(schedule.lastRunFailed ? Theme.attention : Theme.mutedForeground)
                            .lineLimit(1)
                    }
                }
            }
            .opacity(schedule.enabled ? 1 : 0.6)
            .help(schedule.text)
        }
    }

    private func openSession(_ sessionID: String) {
        store.closeSettings()
        store.revealSessionInSidebar(sessionID)
    }

    /// "in 5m / in 3h / in 2d".
    static func untilString(_ date: Date, now: Date = Date()) -> String {
        let minutes = max(0, Int(date.timeIntervalSince(now) / 60))
        if minutes < 1 { return "now" }
        if minutes < 60 { return "in \(minutes)m" }
        if minutes < 60 * 24 { return "in \(minutes / 60)h" }
        return "in \(minutes / (60 * 24))d"
    }
}
