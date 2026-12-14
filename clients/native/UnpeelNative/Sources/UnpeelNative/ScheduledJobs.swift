//
//  ScheduledJobs.swift
//  UnpeelNative
//
//  Read-only detection of scheduled agent work that lives OUTSIDE Unpeel:
//  user LaunchAgents (`~/Library/LaunchAgents/*.plist`) with a calendar or
//  interval trigger whose command — or the script it runs — calls a known
//  agent CLI (runtime catalog `commandAliases`), or that lives inside one of
//  the user's projects. Agents set these up (e.g. a daily `claude -p` loop),
//  and their runs are otherwise invisible. Listed at the bottom of the
//  sidebar Activity mode; Local scope only (a macOS platform surface).
//  Never edits or removes a job: the only effect is an explicit Run now.
//

import AppKit
import Foundation
import UnpeelShared

struct ScheduledJob: Identifiable, Equatable, Sendable {
    let label: String
    let plistPath: String
    /// First program argument (usually the script).
    let program: String
    let schedule: String
    let nextRun: Date?
    /// The agent CLI it invokes, for the logo (nil: project-only match).
    let agentCommand: String?
    let projectID: String?
    let logPath: String?
    /// The job file's modification time: when an agent (most likely) set it
    /// up — used to attribute the job to the Session that created it.
    let createdAt: Date?
    /// Turned off with `launchctl disable` (Stop schedule); file kept.
    var disabled = false
    var running = false
    var runs: Int?
    var lastExit: String?

    var id: String { label }

    /// "ai.quiz.growth-daily" → "growth-daily".
    var displayName: String {
        label.split(separator: ".").last.map(String.init) ?? label
    }
}

enum ScheduledJobScanner {
    struct ProjectRef: Sendable {
        let id: String
        let path: String
    }

    /// Jobs Unpeel itself or the OS owns are never "scheduled agent work".
    private static let ignoredPrefixes = ["com.unpeel.", "com.apple."]
    private static let maxScriptBytes = 256 * 1024

    static func scan(projects: [ProjectRef], agentAliases: [String]) -> [ScheduledJob] {
        let directory = FileManager.default.homeDirectoryForCurrentUser
            .appendingPathComponent("Library/LaunchAgents", isDirectory: true)
        guard let files = try? FileManager.default.contentsOfDirectory(
            at: directory, includingPropertiesForKeys: nil
        ) else { return [] }
        // Longest path first, so a worktree child wins over its parent.
        let projects = projects
            .filter { !$0.path.isEmpty }
            .sorted { $0.path.count > $1.path.count }
        let disabled = disabledLabels()
        var jobs: [ScheduledJob] = []
        for url in files where url.pathExtension == "plist" {
            guard var job = job(at: url, projects: projects, agentAliases: agentAliases)
            else { continue }
            job.disabled = disabled.contains(job.label)
            jobs.append(job.disabled ? job : withLaunchdState(job))
        }
        return jobs.sorted {
            ($0.nextRun ?? .distantFuture, $0.label) < ($1.nextRun ?? .distantFuture, $1.label)
        }
    }

    private static func job(
        at url: URL, projects: [ProjectRef], agentAliases: [String]
    ) -> ScheduledJob? {
        guard let data = try? Data(contentsOf: url),
              let plist = try? PropertyListSerialization.propertyList(from: data, format: nil)
                as? [String: Any],
              let label = plist["Label"] as? String,
              !ignoredPrefixes.contains(where: label.hasPrefix)
        else { return nil }
        let calendar = calendarEntries(plist["StartCalendarInterval"])
        let interval = (plist["StartInterval"] as? NSNumber)?.intValue
        guard !calendar.isEmpty || (interval ?? 0) > 0 else { return nil }

        let arguments = (plist["ProgramArguments"] as? [String])
            ?? (plist["Program"] as? String).map { [$0] } ?? []
        guard let program = arguments.first else { return nil }
        let workingDirectory = plist["WorkingDirectory"] as? String

        // Look for the agent in the command line and in any script file it
        // names (the usual shape: a shell script that calls `claude -p`).
        var text = arguments.joined(separator: " ")
        for argument in arguments where argument.hasPrefix("/") {
            if let size = (try? FileManager.default.attributesOfItem(atPath: argument))?[.size] as? Int,
               size <= maxScriptBytes,
               let script = try? String(contentsOfFile: argument, encoding: .utf8) {
                text += "\n" + script
            }
        }
        let agent = agentAliases.first { containsCommand(text, $0) }
        let paths = arguments.filter { $0.hasPrefix("/") } + [workingDirectory].compactMap { $0 }
        let project = projects.first { project in
            paths.contains { $0 == project.path || $0.hasPrefix(project.path + "/") }
        }
        guard agent != nil || project != nil else { return nil }

        return ScheduledJob(
            label: label,
            plistPath: url.path,
            program: program,
            schedule: calendar.isEmpty
                ? describe(interval: interval ?? 0)
                : describe(calendar: calendar),
            nextRun: nextRun(calendar: calendar),
            agentCommand: agent,
            projectID: project?.id,
            logPath: (plist["StandardOutPath"] as? String) ?? (plist["StandardErrorPath"] as? String),
            createdAt: (try? FileManager.default.attributesOfItem(atPath: url.path))?[.modificationDate] as? Date
        )
    }

    /// `alias` as a command word: start of text or after a separator, and
    /// followed by whitespace/end — never a substring of a longer word.
    static func containsCommand(_ text: String, _ alias: String) -> Bool {
        let escaped = NSRegularExpression.escapedPattern(for: alias)
        let pattern = #"(^|[\s/;|&(`"'])"# + escaped + #"(\s|$|["'`)])"#
        return text.range(of: pattern, options: .regularExpression) != nil
    }

    private static func calendarEntries(_ value: Any?) -> [[String: Int]] {
        func ints(_ dict: [String: Any]) -> [String: Int] {
            dict.compactMapValues { ($0 as? NSNumber)?.intValue }
        }
        if let dict = value as? [String: Any] { return [ints(dict)] }
        if let array = value as? [[String: Any]] { return array.map(ints) }
        return []
    }

    static func describe(calendar entries: [[String: Int]]) -> String {
        guard entries.count == 1, let entry = entries.first else {
            return "\(entries.count) times on a schedule"
        }
        let hour = entry["Hour"], minute = entry["Minute"] ?? 0
        let time = hour.map { String(format: "%02d:%02d", $0, minute) }
        if let weekday = entry["Weekday"] {
            let names = Calendar.current.weekdaySymbols
            let name = names[((weekday % 7) + 7) % 7]
            return "\(name)s" + (time.map { " \($0)" } ?? "")
        }
        if let day = entry["Day"] {
            return "Monthly on day \(day)" + (time.map { " \($0)" } ?? "")
        }
        if let time { return "Daily \(time)" }
        return String(format: "Hourly at :%02d", minute)
    }

    static func describe(interval seconds: Int) -> String {
        if seconds % 3600 == 0 { return "Every \(seconds / 3600)h" }
        if seconds % 60 == 0 { return "Every \(seconds / 60)m" }
        return "Every \(seconds)s"
    }

    static func nextRun(calendar entries: [[String: Int]], after now: Date = Date()) -> Date? {
        entries.compactMap { entry -> Date? in
            var components = DateComponents()
            components.minute = entry["Minute"] ?? 0
            components.hour = entry["Hour"]
            components.day = entry["Day"]
            components.month = entry["Month"]
            // launchd: 0 and 7 are Sunday; Calendar: 1 is Sunday.
            components.weekday = entry["Weekday"].map { ($0 % 7) + 1 }
            return Calendar.current.nextDate(
                after: now, matching: components, matchingPolicy: .nextTime
            )
        }.min()
    }

    /// `launchctl print` for run state, run count, and last exit. A job the
    /// user never loaded simply keeps its plist-only fields.
    private static func withLaunchdState(_ job: ScheduledJob) -> ScheduledJob {
        guard let output = launchctl(["print", "gui/\(getuid())/\(job.label)"]) else { return job }
        var job = job
        for line in output.split(separator: "\n") {
            let trimmed = line.trimmingCharacters(in: .whitespaces)
            if trimmed.hasPrefix("state = ") {
                job.running = trimmed.hasSuffix("running") && !trimmed.hasSuffix("not running")
            } else if trimmed.hasPrefix("runs = ") {
                job.runs = Int(trimmed.dropFirst("runs = ".count))
            } else if trimmed.hasPrefix("last exit code = ") {
                job.lastExit = String(trimmed.dropFirst("last exit code = ".count))
            }
        }
        return job
    }

    /// Labels the user's launchd domain has disabled (`print-disabled`).
    private static func disabledLabels() -> Set<String> {
        guard let output = launchctl(["print-disabled", "gui/\(getuid())"]) else { return [] }
        var labels = Set<String>()
        for line in output.split(separator: "\n") {
            let parts = line.split(separator: "=>", maxSplits: 1)
            guard parts.count == 2 else { continue }
            let value = parts[1].trimmingCharacters(in: .whitespaces)
            guard value == "disabled" || value == "true" else { continue }
            labels.insert(parts[0].trimmingCharacters(in: .whitespaces)
                .trimmingCharacters(in: CharacterSet(charactersIn: "\"")))
        }
        return labels
    }

    @discardableResult
    static func launchctl(_ arguments: [String]) -> String? {
        let process = Process()
        process.executableURL = URL(fileURLWithPath: "/bin/launchctl")
        process.arguments = arguments
        let pipe = Pipe()
        process.standardOutput = pipe
        process.standardError = FileHandle.nullDevice
        do { try process.run() } catch { return nil }
        let data = pipe.fileHandleForReading.readDataToEndOfFile()
        process.waitUntilExit()
        guard process.terminationStatus == 0 else { return nil }
        return String(data: data, encoding: .utf8)
    }
}

@MainActor
final class ScheduledJobsModel: ObservableObject {
    @Published private(set) var jobs: [ScheduledJob] = [] {
        didSet { if jobs != oldValue { onChange?() } }
    }
    @Published private(set) var loaded = false
    /// Lets the store republish when jobs or owners change, so the project
    /// tree (which observes the store, not this model) redraws its badges.
    var onChange: (() -> Void)?
    private var scanning = false

    /// A refresh asked for while a scan runs: re-run with these inputs when
    /// it finishes (the launch scan can predate the loaded projects).
    private var queued: (projects: [Project], sessions: [SessionEntry])?

    func refresh(projects: [Project], sessions: [SessionEntry] = []) {
        guard !scanning else {
            queued = (projects, sessions)
            return
        }
        scanning = true
        let refs = projects.map { ScheduledJobScanner.ProjectRef(id: $0.id, path: $0.path) }
        let aliases = UnpeelRuntimeCatalog.runtimes
            .filter { $0.kind == .agent }
            .flatMap(\.commandAliases)
        Task.detached(priority: .utility) {
            let jobs = ScheduledJobScanner.scan(projects: refs, agentAliases: aliases)
            await MainActor.run {
                if self.jobs != jobs { self.jobs = jobs }
                self.loaded = true
                self.scanning = false
                if let next = self.queued {
                    self.queued = nil
                    self.refresh(projects: next.projects, sessions: next.sessions)
                } else {
                    self.attribute(sessions: sessions)
                }
            }
        }
    }

    /// Stop schedule: unload and disable so it stays off across logins.
    /// Reversible — the job file is kept and `turnOn` restores it.
    func stop(_ job: ScheduledJob, projects: [Project]) {
        let label = job.label
        Task.detached(priority: .userInitiated) {
            ScheduledJobScanner.launchctl(["bootout", "gui/\(getuid())/\(label)"])
            ScheduledJobScanner.launchctl(["disable", "gui/\(getuid())/\(label)"])
            await MainActor.run { self.refresh(projects: projects) }
        }
    }

    func turnOn(_ job: ScheduledJob, projects: [Project]) {
        let label = job.label, plist = job.plistPath
        Task.detached(priority: .userInitiated) {
            ScheduledJobScanner.launchctl(["enable", "gui/\(getuid())/\(label)"])
            ScheduledJobScanner.launchctl(["bootstrap", "gui/\(getuid())", plist])
            await MainActor.run { self.refresh(projects: projects) }
        }
    }

    /// Job label → the Session whose conversation names it: the only
    /// honest link, since launchd records nothing about who created a job.
    /// Filled by `attribute`; a job no transcript mentions stays unlinked.
    @Published private(set) var owners: [String: String] = [:] {
        didSet { if owners != oldValue { onChange?() } }
    }
    /// "sessionID|label" → whether that Session's transcript names the job.
    /// Negative results are kept too, so each pair is read once.
    private var mentionCache: [String: Bool] = [:]
    private var attributing = false

    /// Which of `labels` appear in `text` (the transcript Markdown).
    nonisolated static func labelsMentioned(in text: String, labels: [String]) -> Set<String> {
        Set(labels.filter { text.contains($0) })
    }

    /// Link active jobs to the newest Session in their project whose
    /// transcript mentions the job label. Runs off-main; one transcript read
    /// per Session that still has unchecked labels.
    func attribute(sessions: [SessionEntry]) {
        guard !attributing else { return }
        let jobs = self.jobs.filter { !$0.disabled && $0.projectID != nil }
        var pending: [(sessionID: String, labels: [String])] = []
        for session in sessions.sorted(by: { $0.createdAt > $1.createdAt }) {
            let labels = jobs
                .filter { $0.projectID == session.projectID }
                .map(\.label)
                .filter { mentionCache["\(session.id)|\($0)"] == nil }
            if !labels.isEmpty { pending.append((session.id, labels)) }
        }
        guard !pending.isEmpty else {
            resolveOwners(jobs: jobs, sessions: sessions)
            return
        }
        attributing = true
        Task.detached(priority: .utility) {
            var results: [String: Bool] = [:]
            for item in pending {
                let outcome = UnpeelStore.runTranscriptMarkdown(sessionID: item.sessionID)
                // A failed read proves nothing: leave the pair unchecked so
                // the next scan retries instead of caching "not mentioned".
                guard outcome.error == nil else { continue }
                let markdown = outcome.markdown
                let found = Self.labelsMentioned(in: markdown, labels: item.labels)
                for label in item.labels {
                    results["\(item.sessionID)|\(label)"] = found.contains(label)
                }
            }
            await MainActor.run {
                self.mentionCache.merge(results) { _, new in new }
                self.attributing = false
                self.resolveOwners(jobs: jobs, sessions: sessions)
            }
        }
    }

    private func resolveOwners(jobs: [ScheduledJob], sessions: [SessionEntry]) {
        let newestFirst = sessions.sorted { $0.createdAt > $1.createdAt }
        var owners: [String: String] = [:]
        for job in jobs {
            owners[job.label] = newestFirst.first {
                mentionCache["\($0.id)|\(job.label)"] == true
            }?.id
        }
        if owners != self.owners { self.owners = owners }
    }

    /// The one effect: start the job now, exactly as launchd would.
    func runNow(_ job: ScheduledJob, projects: [Project]) {
        let label = job.label
        Task.detached(priority: .userInitiated) {
            ScheduledJobScanner.launchctl(["kickstart", "gui/\(getuid())/\(label)"])
            await MainActor.run { self.refresh(projects: projects) }
        }
    }
}
