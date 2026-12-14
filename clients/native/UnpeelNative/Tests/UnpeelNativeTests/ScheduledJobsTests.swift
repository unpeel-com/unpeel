import Foundation
import Testing
@testable import UnpeelNative

struct ScheduledJobsTests {
    @Test func agentCommandMatchesWholeWordsOnly() {
        #expect(ScheduledJobScanner.containsCommand("claude -p \"$(cat x)\"", "claude"))
        #expect(ScheduledJobScanner.containsCommand("cd /x && claude -p hi", "claude"))
        #expect(ScheduledJobScanner.containsCommand("/opt/homebrew/bin/codex exec", "codex"))
        #expect(ScheduledJobScanner.containsCommand("out=$(claude)", "claude"))
        #expect(!ScheduledJobScanner.containsCommand("echo claudette", "claude"))
        #expect(!ScheduledJobScanner.containsCommand("my-claude-notes.txt", "claude"))
    }

    @Test func describesCommonSchedules() {
        #expect(ScheduledJobScanner.describe(calendar: [["Hour": 9, "Minute": 5]]) == "Daily 09:05")
        #expect(ScheduledJobScanner.describe(calendar: [["Minute": 30]]) == "Hourly at :30")
        #expect(ScheduledJobScanner.describe(calendar: [["Day": 1, "Hour": 8, "Minute": 0]])
            == "Monthly on day 1 08:00")
        #expect(ScheduledJobScanner.describe(calendar: [["Hour": 9], ["Hour": 17]])
            == "2 times on a schedule")
        #expect(ScheduledJobScanner.describe(interval: 3600) == "Every 1h")
        #expect(ScheduledJobScanner.describe(interval: 900) == "Every 15m")
    }

    @Test func nextRunIsTheNextMatchingTime() throws {
        var calendar = Calendar.current
        calendar.timeZone = .current
        let now = try #require(calendar.date(from: DateComponents(
            year: 2026, month: 12, day: 14, hour: 10, minute: 0
        )))
        let next = try #require(ScheduledJobScanner.nextRun(
            calendar: [["Hour": 9, "Minute": 5]], after: now
        ))
        let parts = calendar.dateComponents([.day, .hour, .minute], from: next)
        #expect(parts.day == 15 && parts.hour == 9 && parts.minute == 5)
    }

    @Test func transcriptMentionsLinkOnlyNamedJobs() {
        let text = "To stop it, run `launchctl bootout gui/$(id -u)/ai.quiz.growth-daily`."
        let found = ScheduledJobsModel.labelsMentioned(
            in: text, labels: ["ai.quiz.growth-daily", "ai.quiz.sales-daily"]
        )
        #expect(found == ["ai.quiz.growth-daily"])
    }
}
