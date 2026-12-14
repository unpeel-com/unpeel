import SwiftUI
import UnpeelShared

/// The organize sheet's Schedules section: every schedule bound to this
/// Session (the Host types its message into the Session when due), with
/// Send now / Pause / Resume / Remove, and Add schedule. Host-advertised
/// (`schedules.set`); edits refresh the snapshot, which is what re-renders.
struct SessionSchedulesSection: View {
    var store: RemotePreviewStore
    let session: RemoteSessionSummary

    @State private var inFlight: String?
    @State private var errorText: String?
    @State private var confirmingRemove: RemoteScheduleSummary?

    var body: some View {
        let schedules = store.schedules(forSession: session.id)
        Section {
            ForEach(schedules) { schedule in
                Menu {
                    Button {
                        send(.runNow, schedule)
                    } label: {
                        Label("Send now", systemImage: "paperplane")
                    }
                    if schedule.enabled {
                        Button {
                            send(.pause, schedule)
                        } label: {
                            Label("Pause", systemImage: "pause.circle")
                        }
                    } else {
                        Button {
                            send(.resume, schedule)
                        } label: {
                            Label("Resume", systemImage: "play.circle")
                        }
                    }
                    Button {
                        UIPasteboard.general.string = schedule.text
                    } label: {
                        Label("Copy message", systemImage: "doc.on.doc")
                    }
                    Button(role: .destructive) {
                        confirmingRemove = schedule
                    } label: {
                        Label("Remove schedule", systemImage: "trash")
                    }
                } label: {
                    ScheduleRow(schedule: schedule, busy: inFlight == schedule.id)
                }
                .disabled(inFlight != nil)
            }
            NavigationLink {
                NewScheduleView(store: store, session: session)
            } label: {
                Label("Add schedule", systemImage: "clock.badge")
            }
        } header: {
            Text("Schedules")
        } footer: {
            if let errorText {
                Text(errorText).foregroundStyle(.red)
            } else if schedules.isEmpty {
                Text("Send this session a message later or on a repeat, e.g. a daily check-in for its agent.")
            } else {
                Text("Unpeel types the message into this session when it's due.")
            }
        }
        .confirmationDialog(
            "Remove this schedule?",
            isPresented: Binding(
                get: { confirmingRemove != nil },
                set: { if !$0 { confirmingRemove = nil } }
            ),
            titleVisibility: .visible,
            presenting: confirmingRemove
        ) { schedule in
            Button("Remove", role: .destructive) { send(.remove, schedule) }
            Button("Cancel", role: .cancel) {}
        } message: { schedule in
            Text("“\(schedule.title)” won't be sent again. Pause keeps it for later instead.")
        }
    }

    private func send(_ action: RemoteScheduleRequest.Action, _ schedule: RemoteScheduleSummary) {
        inFlight = schedule.id
        errorText = nil
        Task {
            errorText = await store.updateSchedule(
                RemoteScheduleRequest(action: action, scheduleID: schedule.id)
            )
            inFlight = nil
        }
    }
}

private struct ScheduleRow: View {
    let schedule: RemoteScheduleSummary
    let busy: Bool

    var body: some View {
        HStack(spacing: 10) {
            Image(systemName: schedule.enabled ? "clock" : "pause.circle")
                .foregroundStyle(.secondary)
                .frame(width: 20)
            VStack(alignment: .leading, spacing: 2) {
                Text(schedule.title)
                    .foregroundStyle(.primary)
                    .lineLimit(2)
                Text(subtitle)
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .lineLimit(2)
            }
            Spacer(minLength: 0)
            if busy { ProgressView().controlSize(.small) }
        }
        .opacity(schedule.enabled ? 1 : 0.6)
    }

    private var subtitle: String {
        var parts = [schedule.when]
        if !schedule.enabled {
            parts.append("Paused")
        } else if let next = schedule.nextRun {
            parts.append("next " + Self.relative.localizedString(for: next, relativeTo: Date()))
        }
        if let result = schedule.lastResult, result != "delivered" {
            parts.append("last " + result.replacingOccurrences(of: "skipped: ", with: "skipped — "))
        }
        return parts.joined(separator: " · ")
    }

    private static let relative: RelativeDateTimeFormatter = {
        let formatter = RelativeDateTimeFormatter()
        formatter.unitsStyle = .short
        return formatter
    }()
}

/// Create a schedule for one Session.
struct NewScheduleView: View {
    enum Kind: String, CaseIterable, Identifiable {
        case daily = "Daily", interval = "Repeat", once = "Once"
        var id: String { rawValue }
    }

    enum Days: String, CaseIterable, Identifiable {
        case every = "Every day", weekdays = "Weekdays", weekends = "Weekends"
        var id: String { rawValue }
        var wire: [String]? {
            switch self {
            case .every: return nil
            case .weekdays: return ["weekdays"]
            case .weekends: return ["weekends"]
            }
        }
    }

    static let intervals = [5, 10, 15, 30, 60, 120, 240, 480, 720]

    var store: RemotePreviewStore
    let session: RemoteSessionSummary
    @Environment(\.dismiss) private var dismiss

    @State private var text = ""
    @State private var kind: Kind = .daily
    @State private var time = Calendar.current.date(
        bySettingHour: 9, minute: 0, second: 0, of: Date()
    ) ?? Date()
    @State private var days: Days = .every
    @State private var everyMinutes = 60
    @State private var onceAt = Date().addingTimeInterval(60 * 60)
    @State private var saving = false
    @State private var errorText: String?
    @FocusState private var messageFocused: Bool

    private var trimmed: String { text.trimmingCharacters(in: .whitespacesAndNewlines) }

    var body: some View {
        Form {
            Section {
                TextField("Message for \(session.title)", text: $text, axis: .vertical)
                    .lineLimit(3...8)
                    .focused($messageFocused)
            } footer: {
                Text("Write it as a complete instruction: the agent gets it as a new message.")
            }

            Section {
                Picker("When", selection: $kind) {
                    ForEach(Kind.allCases) { Text($0.rawValue).tag($0) }
                }
                .pickerStyle(.segmented)
                switch kind {
                case .daily:
                    DatePicker("Time", selection: $time, displayedComponents: .hourAndMinute)
                    Picker("Days", selection: $days) {
                        ForEach(Days.allCases) { Text($0.rawValue).tag($0) }
                    }
                case .interval:
                    Picker("Every", selection: $everyMinutes) {
                        ForEach(Self.intervals, id: \.self) { minutes in
                            Text(Self.intervalLabel(minutes)).tag(minutes)
                        }
                    }
                case .once:
                    DatePicker(
                        "At",
                        selection: $onceAt,
                        in: Date()...,
                        displayedComponents: [.date, .hourAndMinute]
                    )
                }
            } footer: {
                if let errorText {
                    Text(errorText).foregroundStyle(.red)
                } else {
                    Text("It waits while the agent is working and is skipped while the session is stopped. Daily times use your Mac's clock.")
                }
            }
        }
        .navigationTitle("New Schedule")
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            ToolbarItem(placement: .confirmationAction) {
                if saving {
                    ProgressView()
                } else {
                    Button("Add", action: save).disabled(trimmed.isEmpty)
                }
            }
        }
        .onAppear { messageFocused = true }
    }

    static func intervalLabel(_ minutes: Int) -> String {
        minutes < 60 ? "\(minutes) minutes" : minutes == 60 ? "hour" : "\(minutes / 60) hours"
    }

    private func save() {
        var request = RemoteScheduleRequest(
            action: .create, sessionID: session.id, text: trimmed
        )
        switch kind {
        case .daily:
            let parts = Calendar.current.dateComponents([.hour, .minute], from: time)
            request.time = String(format: "%02d:%02d", parts.hour ?? 9, parts.minute ?? 0)
            request.weekdays = days.wire
        case .interval:
            request.everyMinutes = everyMinutes
        case .once:
            // Relative, so the phone's and Mac's time zones can't disagree.
            request.inMinutes = max(1, Int((onceAt.timeIntervalSinceNow / 60).rounded(.up)))
        }
        saving = true
        errorText = nil
        Task {
            errorText = await store.updateSchedule(request)
            saving = false
            if errorText == nil { dismiss() }
        }
    }
}
