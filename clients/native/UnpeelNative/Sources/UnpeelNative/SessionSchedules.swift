// Session schedules — the Controller half of `unpeel-core::schedules`.
//
// A schedule is bound to one Session; when due, the Host's workspace worker
// types its text into that Session. The app only reads `schedules.json`
// (this workspace's home) and makes the user's edits — pause, resume, run
// now, remove — under the same `schedules.lock` flock as Rust, with unknown
// keys passed through, then announces `schedules` on the state bus. The
// worker re-reads the file on every check, so it needs no ping.

import Foundation

struct SessionSchedule: Identifiable, Equatable {
    enum Timing: Equatable {
        case daily(hour: Int, minute: Int, weekdays: [Int])
        case interval(minutes: Int)
        case once(at: Date)
        case unknown

        /// Same words as Rust `Timing::describe`.
        var description: String {
            switch self {
            case let .daily(hour, minute, weekdays):
                let time = String(format: "%02d:%02d", hour, minute)
                let days = Array(Set(weekdays)).sorted()
                switch days {
                case [], [1, 2, 3, 4, 5, 6, 7]: return "daily \(time)"
                case [1, 2, 3, 4, 5]: return "Mon–Fri \(time)"
                case [6, 7]: return "weekends \(time)"
                default:
                    let names = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"]
                    let listed = days.compactMap { (1...7).contains($0) ? names[$0 - 1] : nil }
                    return "\(listed.joined(separator: ",")) \(time)"
                }
            case let .interval(minutes):
                return minutes % 60 == 0 ? "every \(minutes / 60) h" : "every \(minutes) min"
            case let .once(at):
                return "once \(Self.onceFormatter.string(from: at))"
            case .unknown:
                return "scheduled"
            }
        }

        private static let onceFormatter: DateFormatter = {
            let formatter = DateFormatter()
            formatter.dateFormat = "MMM d HH:mm"
            return formatter
        }()

        init(json: [String: Any]?) {
            let int = { (key: String) in (json?[key] as? NSNumber)?.intValue }
            switch json?["kind"] as? String {
            case "daily":
                self = .daily(
                    hour: int("hour") ?? 0,
                    minute: int("minute") ?? 0,
                    weekdays: (json?["weekdays"] as? [NSNumber])?.map(\.intValue) ?? []
                )
            case "interval":
                self = .interval(minutes: int("minutes") ?? 0)
            case "once":
                let ms = (json?["at_ms"] as? NSNumber)?.doubleValue ?? 0
                self = .once(at: Date(timeIntervalSince1970: ms / 1000))
            default:
                self = .unknown
            }
        }

        /// The next run strictly after `now` — used when resuming, mirroring
        /// Rust `Timing::next_after` (local time zone).
        func next(after now: Date, calendar: Calendar = .current) -> Date? {
            switch self {
            case let .interval(minutes):
                return now.addingTimeInterval(TimeInterval(max(minutes, 1) * 60))
            case let .once(at):
                return at > now ? at : nil
            case let .daily(hour, minute, weekdays):
                for offset in 0...8 {
                    guard let day = calendar.date(byAdding: .day, value: offset, to: now),
                          let candidate = calendar.date(
                            bySettingHour: hour, minute: minute, second: 0, of: day
                          ),
                          candidate > now
                    else { continue }
                    let weekday = calendar.component(.weekday, from: candidate)
                    let iso = weekday == 1 ? 7 : weekday - 1
                    if weekdays.isEmpty || weekdays.contains(iso) { return candidate }
                }
                return nil
            case .unknown:
                return nil
            }
        }
    }

    let id: String
    let sessionID: String
    let text: String
    let timing: Timing
    let enabled: Bool
    /// "user" or "session:<id>".
    let createdBy: String
    let nextRun: Date?
    let lastRun: Date?
    /// "delivered", "skipped: …", "failed: …".
    let lastResult: String?

    init?(json: [String: Any]) {
        guard let id = json["id"] as? String,
              let sessionID = json["session_id"] as? String
        else { return nil }
        let date = { (key: String) -> Date? in
            (json[key] as? NSNumber).map { Date(timeIntervalSince1970: $0.doubleValue / 1000) }
        }
        self.id = id
        self.sessionID = sessionID
        self.text = json["text"] as? String ?? ""
        self.timing = Timing(json: json["timing"] as? [String: Any])
        self.enabled = json["enabled"] as? Bool ?? true
        self.createdBy = json["created_by"] as? String ?? ""
        self.nextRun = date("next_run_at_ms")
        self.lastRun = date("last_run_at_ms")
        self.lastResult = json["last_result"] as? String
    }

    /// First line of the text, for one-line rows and menus.
    var title: String {
        let line = text.split(whereSeparator: \.isNewline).first.map(String.init) ?? text
        return line.isEmpty ? "Scheduled message" : line
    }

    var lastRunFailed: Bool { lastResult?.hasPrefix("failed") == true }
    var lastRunSkipped: Bool { lastResult?.hasPrefix("skipped") == true }
}

@MainActor
final class SessionSchedulesModel {
    private(set) var schedules: [SessionSchedule] = [] {
        didSet { if schedules != oldValue { onChange?() } }
    }
    var onChange: (() -> Void)?
    private var loadedStamp: Date?

    static func fileURL(home: URL) -> URL {
        home.appendingPathComponent("schedules.json")
    }

    /// Cheap: re-parses only when the file's modification time moved.
    func reload(home: URL, force: Bool = false) {
        let url = Self.fileURL(home: home)
        let stamp = (try? FileManager.default.attributesOfItem(atPath: url.path))?[.modificationDate]
            as? Date
        if !force, stamp == loadedStamp, stamp != nil || schedules.isEmpty { return }
        loadedStamp = stamp
        schedules = Self.read(url: url)
    }

    nonisolated static func read(url: URL) -> [SessionSchedule] {
        guard let data = try? Data(contentsOf: url),
              let object = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
              let list = object["schedules"] as? [[String: Any]]
        else { return [] }
        return list.compactMap(SessionSchedule.init(json:))
    }

    /// Schedules that type into this Session, plus those its agent set up
    /// for another Session (`created_by: "session:<id>"`) — both rows show
    /// the clock and can manage it.
    func schedules(forSession sessionID: String) -> [SessionSchedule] {
        schedules.filter {
            $0.sessionID == sessionID || $0.createdBy == "session:" + sessionID
        }
    }

    // MARK: Edits (the user's): locked read-modify-write, unknown keys kept.

    enum Edit {
        case pause, resume, runNow, remove
    }

    /// Applies `edit` to the schedule `id`; true when the file changed.
    @discardableResult
    func apply(_ edit: Edit, to id: String, home: URL, now: Date = Date()) -> Bool {
        let url = Self.fileURL(home: home)
        let changed = PresetStateFile.withExclusiveLock(on: url) {
            Self.lockedEdit(url: url) { list in
                guard let index = list.firstIndex(where: { $0["id"] as? String == id }) else {
                    return false
                }
                switch edit {
                case .remove:
                    list.remove(at: index)
                case .pause:
                    list[index]["enabled"] = false
                case .runNow:
                    // Due now: the worker delivers within one check, once
                    // the Session is idle.
                    list[index]["enabled"] = true
                    list[index]["next_run_at_ms"] = Int64(now.timeIntervalSince1970 * 1000)
                case .resume:
                    let timing = SessionSchedule.Timing(
                        json: list[index]["timing"] as? [String: Any]
                    )
                    guard let next = timing.next(after: now) else { return false }
                    list[index]["enabled"] = true
                    list[index]["next_run_at_ms"] = Int64(next.timeIntervalSince1970 * 1000)
                }
                return true
            }
        } ?? false
        if changed { reload(home: home, force: true) }
        return changed
    }

    /// Never clobbers a file it could not parse.
    nonisolated static func lockedEdit(
        url: URL, _ mutate: (inout [[String: Any]]) -> Bool
    ) -> Bool {
        guard let data = try? Data(contentsOf: url),
              var object = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
              var list = object["schedules"] as? [[String: Any]]
        else { return false }
        guard mutate(&list) else { return false }
        object["schedules"] = list
        guard let body = try? JSONSerialization.data(
            withJSONObject: object, options: [.prettyPrinted, .sortedKeys]
        ) else { return false }
        let tmp = url.deletingPathExtension().appendingPathExtension("json.unpeel-tmp")
        do {
            try body.write(to: tmp)
            guard rename(tmp.path, url.path) == 0 else { return false }
            return true
        } catch {
            return false
        }
    }
}
