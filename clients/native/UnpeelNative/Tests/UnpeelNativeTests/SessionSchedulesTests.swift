import Foundation
import XCTest
@testable import UnpeelNative

@MainActor
final class SessionSchedulesTests: XCTestCase {
    private func home() throws -> URL {
        let directory = FileManager.default.temporaryDirectory
            .appendingPathComponent("unpeel-sch-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        return directory
    }

    /// The exact shape Rust `schedules.rs` writes, plus keys it doesn't know.
    private let fixture = """
    {
      "version": 1,
      "future_key": "kept",
      "schedules": [
        {
          "id": "sch-a",
          "session_id": "s1",
          "text": "Check the inbox\\nthen summarize",
          "timing": { "kind": "daily", "hour": 9, "minute": 5, "weekdays": [1, 2, 3, 4, 5] },
          "enabled": true,
          "created_at_ms": 1,
          "created_by": "session:s1",
          "next_run_at_ms": 1800000000000,
          "last_run_at_ms": null,
          "last_result": "skipped: session stayed busy",
          "colour": "red"
        },
        {
          "id": "sch-b",
          "session_id": "s2",
          "text": "ping",
          "timing": { "kind": "interval", "minutes": 120 },
          "enabled": false
        }
      ]
    }
    """

    func testDecodesTheRustFileShape() throws {
        let home = try home()
        let url = SessionSchedulesModel.fileURL(home: home)
        try Data(fixture.utf8).write(to: url)
        let schedules = SessionSchedulesModel.read(url: url)
        XCTAssertEqual(schedules.map(\.id), ["sch-a", "sch-b"])
        XCTAssertEqual(schedules[0].title, "Check the inbox")
        XCTAssertEqual(schedules[0].timing.description, "Mon–Fri 09:05")
        XCTAssertTrue(schedules[0].lastRunSkipped)
        XCTAssertEqual(schedules[1].timing.description, "every 2 h")
        XCTAssertFalse(schedules[1].enabled)
    }

    func testEditsKeepUnknownKeysAndRecomputeNextRunOnResume() throws {
        let home = try home()
        let url = SessionSchedulesModel.fileURL(home: home)
        try Data(fixture.utf8).write(to: url)
        let model = SessionSchedulesModel()
        let now = Date(timeIntervalSince1970: 1_800_000_000)

        XCTAssertTrue(model.apply(.pause, to: "sch-a", home: home, now: now))
        XCTAssertTrue(model.apply(.resume, to: "sch-b", home: home, now: now))
        XCTAssertFalse(model.apply(.pause, to: "missing", home: home, now: now))

        let raw = try JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: Any]
        XCTAssertEqual(raw?["future_key"] as? String, "kept")
        let list = raw?["schedules"] as? [[String: Any]] ?? []
        XCTAssertEqual(list[0]["colour"] as? String, "red")
        XCTAssertEqual(list[0]["enabled"] as? Bool, false)
        XCTAssertEqual(list[1]["enabled"] as? Bool, true)
        XCTAssertEqual(
            (list[1]["next_run_at_ms"] as? NSNumber)?.int64Value,
            Int64((now.timeIntervalSince1970 + 120 * 60) * 1000)
        )
        XCTAssertEqual(model.schedules.first { $0.id == "sch-a" }?.enabled, false)

        XCTAssertTrue(model.apply(.remove, to: "sch-a", home: home, now: now))
        XCTAssertEqual(SessionSchedulesModel.read(url: url).map(\.id), ["sch-b"])
    }

    func testDailyNextRunHonorsWeekdays() throws {
        var calendar = Calendar(identifier: .gregorian)
        calendar.timeZone = TimeZone(identifier: "Europe/Oslo")!
        // Monday 2026-12-14 10:00 Oslo.
        let monday = calendar.date(from: DateComponents(
            year: 2026, month: 12, day: 14, hour: 10, minute: 0
        ))!
        let weekend = SessionSchedule.Timing.daily(hour: 9, minute: 0, weekdays: [6, 7])
        let next = try XCTUnwrap(weekend.next(after: monday, calendar: calendar))
        let parts = calendar.dateComponents([.day, .hour, .minute], from: next)
        XCTAssertEqual(parts.day, 19)
        XCTAssertEqual(parts.hour, 9)
        let daily = SessionSchedule.Timing.daily(hour: 18, minute: 30, weekdays: [])
        let today = try XCTUnwrap(daily.next(after: monday, calendar: calendar))
        XCTAssertEqual(calendar.component(.day, from: today), 14)
    }

    func testNeverClobbersAFileItCannotParse() throws {
        let home = try home()
        let url = SessionSchedulesModel.fileURL(home: home)
        try Data("{ not json".utf8).write(to: url)
        XCTAssertFalse(SessionSchedulesModel().apply(.pause, to: "sch-a", home: home))
        XCTAssertEqual(try String(contentsOf: url, encoding: .utf8), "{ not json")
    }
}
