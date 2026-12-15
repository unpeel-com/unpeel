import AppKit
import XCTest
import UnpeelShared
@testable import UnpeelNative

@MainActor
final class BrowserLiveTests: XCTestCase {
    /// Records every backend call and answers from a script.
    @MainActor
    private final class FakeHost {
        var calls: [(operation: String, capability: String, parameters: [String: String], body: Data)] = []
        var answers: [String: [Data]] = [:]

        func perform(
            _ operation: String,
            _ capability: String,
            _ parameters: [String: String],
            _ body: Data
        ) async throws -> Data {
            calls.append((operation, capability, parameters, body))
            if var queue = answers[operation], !queue.isEmpty {
                let next = queue.removeFirst()
                answers[operation] = queue
                return next
            }
            throw CancellationError()
        }
    }

    private static let tinyJPEG: String = {
        let image = NSImage(size: NSSize(width: 4, height: 2))
        image.lockFocus()
        NSColor.red.setFill()
        NSRect(x: 0, y: 0, width: 4, height: 2).fill()
        image.unlockFocus()
        let rep = NSBitmapImageRep(data: image.tiffRepresentation!)!
        return rep.representation(using: .jpeg, properties: [:])!.base64EncodedString()
    }()

    private func json(_ object: Any) -> Data {
        try! JSONSerialization.data(withJSONObject: object)
    }

    private func model(_ host: FakeHost, canTakeOver: Bool = true) -> BrowserLiveModel {
        BrowserLiveModel(sessionID: "s1", canTakeOver: canTakeOver, retryDelay: .milliseconds(1)) {
            try await host.perform($0, $1, $2, $3)
        }
    }

    func testFramePollUsesBoundedLongPollAndAdoptsTheHostSeq() async {
        let host = FakeHost()
        host.answers["browserLiveFrame"] = [
            json(["sessionID": "s1", "seq": 7, "jpegBase64": Self.tinyJPEG, "width": 800, "height": 600]),
        ]
        let live = model(host)
        await live.pollFrames()
        XCTAssertEqual(host.calls.first?.capability, RemoteControlProtocol.browserLiveReadCapability)
        XCTAssertEqual(host.calls.first?.parameters["after_seq"], "0")
        XCTAssertEqual(host.calls.first?.parameters["wait_ms"], "6000")
        XCTAssertEqual(host.calls.count, 2)
        XCTAssertEqual(host.calls[1].parameters["after_seq"], "7")
        XCTAssertNotNil(live.image)
        XCTAssertEqual(live.frameSize, CGSize(width: 800, height: 600))
        XCTAssertEqual(live.mode, .watching)
    }

    func testRejectionsBecomeStatesNotFailures() async {
        let host = FakeHost()
        host.answers["browserLiveFrame"] = [json(["hostStatus": 409, "error": "this Session has no live browser"])]
        let live = model(host)
        await live.pollFrames()
        XCTAssertEqual(live.mode, .noBrowser)

        let closedHost = FakeHost()
        closedHost.answers["browserLiveFrame"] = [json(["hostStatus": 410, "error": "closed"])]
        let closed = model(closedHost)
        await closed.pollFrames()
        XCTAssertEqual(closed.mode, .closed)
    }

    func testTakeOverGatesInputAndReturnControlEndsTheLease() async throws {
        let host = FakeHost()
        let far = Int64(Date().timeIntervalSince1970 * 1000) + 600_000
        host.answers["browserTakeover"] = [json(["leaseID": "L1", "startedAtUnixMs": 1, "expiresAtUnixMs": far])]
        host.answers["browserLiveInput"] = [json(["accepted": 3])]
        host.answers["browserTakeoverEnd"] = [json(["ended": true])]
        let live = model(host)

        live.send(RemoteBrowserInputEvent.click(x: 1, y: 2))
        XCTAssertTrue(host.calls.isEmpty, "watching never sends input")

        await live.takeOver()
        XCTAssertEqual(live.mode, .controlling)
        let takeBody = try JSONSerialization.jsonObject(with: host.calls[0].body) as! [String: Any]
        XCTAssertEqual(takeBody["sessionID"] as? String, "s1")
        XCTAssertEqual(host.calls[0].capability, RemoteControlProtocol.browserTakeoverCapability)

        live.send(RemoteBrowserInputEvent.click(x: 1, y: 2))
        for _ in 0 ..< 50 where host.calls.count < 2 { await Task.yield() }
        let input = try JSONSerialization.jsonObject(with: host.calls[1].body) as! [String: Any]
        XCTAssertEqual(input["leaseID"] as? String, "L1")
        XCTAssertEqual((input["events"] as? [Any])?.count, 3)

        await live.returnControl()
        XCTAssertEqual(live.mode, .watching)
        XCTAssertEqual(host.calls.last?.operation, "browserTakeoverEnd")
    }

    func testAnotherDevicesLeaseShowsHeldElsewhere() {
        let live = model(FakeHost())
        live.apply(RemoteBrowserLiveFrame(
            sessionID: "s1", seq: 1, unchanged: true,
            takeover: RemoteBrowserTakeoverLease(leaseID: "other", startedAtUnixMs: 0, expiresAtUnixMs: 1)
        ))
        XCTAssertEqual(live.mode, .heldElsewhere)
    }

    func testTakeoverConflictIsReported() async {
        let host = FakeHost()
        host.answers["browserTakeover"] = [json(["hostStatus": 409, "error": "another Controller has control"])]
        let live = model(host)
        await live.takeOver()
        XCTAssertEqual(live.mode, .heldElsewhere)
    }

    func testPointerMovesAndWheelTicksCoalesce() {
        var queue: [RemoteBrowserInputEvent] = []
        BrowserLiveModel.enqueue(.pointer(.move, x: 1, y: 1), into: &queue)
        BrowserLiveModel.enqueue(.pointer(.move, x: 5, y: 5), into: &queue)
        BrowserLiveModel.enqueue(.pointer(.wheel, x: 5, y: 5, dx: 0, dy: 10), into: &queue)
        BrowserLiveModel.enqueue(.pointer(.wheel, x: 6, y: 6, dx: 2, dy: 15), into: &queue)
        BrowserLiveModel.enqueue(.pointer(.down, x: 6, y: 6, button: "left", clicks: 1), into: &queue)
        XCTAssertEqual(queue, [
            .pointer(.move, x: 5, y: 5),
            .pointer(.wheel, x: 6, y: 6, dx: 2, dy: 25),
            .pointer(.down, x: 6, y: 6, button: "left", clicks: 1),
        ])
    }

    func testKeyMapTypesTextAndNamesSpecialKeys() {
        XCTAssertEqual(
            BrowserLiveKeyMap.events(keyCode: 0, characters: "a", charactersIgnoringModifiers: "a", flags: [], isDown: true),
            [.text("a")]
        )
        XCTAssertEqual(
            BrowserLiveKeyMap.events(keyCode: 0, characters: "a", charactersIgnoringModifiers: "a", flags: [], isDown: false),
            []
        )
        XCTAssertEqual(
            BrowserLiveKeyMap.events(keyCode: 36, characters: "\r", charactersIgnoringModifiers: "\r", flags: [], isDown: true),
            [.key(.down, key: "Enter", code: "Enter")]
        )
        XCTAssertEqual(
            BrowserLiveKeyMap.events(keyCode: 0, characters: "a", charactersIgnoringModifiers: "a", flags: [.command], isDown: true),
            [.key(.down, key: "a", code: "KeyA", modifiers: .meta)]
        )
        // Arrow keys arrive as private-use characters; they map by key code.
        XCTAssertEqual(
            BrowserLiveKeyMap.events(keyCode: 123, characters: "\u{F702}", charactersIgnoringModifiers: "\u{F702}", flags: [.shift], isDown: true),
            [.key(.down, key: "ArrowLeft", code: "ArrowLeft", modifiers: .shift)]
        )
    }

    func testStageFitsTheFrameAndMapsPointsIntoPagePixels() {
        let rect = BrowserLiveStageView.fittedRect(
            frameSize: CGSize(width: 1000, height: 500),
            in: CGSize(width: 500, height: 500)
        )
        XCTAssertEqual(rect, CGRect(x: 0, y: 125, width: 500, height: 250))
        XCTAssertEqual(
            RemoteBrowserLiveWire.pagePoint(
                viewPoint: CGPoint(x: 250, y: 250),
                viewSize: CGSize(width: 500, height: 500),
                frameSize: CGSize(width: 1000, height: 500)
            ),
            CGPoint(x: 500, y: 250)
        )
        XCTAssertNil(RemoteBrowserLiveWire.pagePoint(
            viewPoint: CGPoint(x: 250, y: 10),
            viewSize: CGSize(width: 500, height: 500),
            frameSize: CGSize(width: 1000, height: 500)
        ))
    }

    func testSiteFollowsTheHostReportedURL() {
        let live = model(FakeHost())
        XCTAssertNil(live.site)
        live.apply(RemoteBrowserLiveFrame(
            sessionID: "s1", seq: 1, jpegBase64: Self.tinyJPEG,
            url: "https://user:pw@accounts.example.com/login"
        ))
        XCTAssertEqual(live.site?.host, "accounts.example.com")
        XCTAssertEqual(live.site?.registrableDomain, "example.com")
        // An unchanged answer without a url keeps the last site.
        live.apply(RemoteBrowserLiveFrame(sessionID: "s1", seq: 1, unchanged: true))
        XCTAssertEqual(live.site?.host, "accounts.example.com")
        // A new frame without a url (older Host, or unknown) drops it.
        live.apply(RemoteBrowserLiveFrame(sessionID: "s1", seq: 2, jpegBase64: Self.tinyJPEG))
        XCTAssertNil(live.site)
    }

    func testNonJPEGFramesAreNeverDecoded() {
        let image = NSImage(size: NSSize(width: 4, height: 2))
        image.lockFocus()
        NSColor.blue.setFill()
        NSRect(x: 0, y: 0, width: 4, height: 2).fill()
        image.unlockFocus()
        let png = NSBitmapImageRep(data: image.tiffRepresentation!)!
            .representation(using: .png, properties: [:])!
        let live = model(FakeHost())
        live.apply(RemoteBrowserLiveFrame(
            sessionID: "s1", seq: 1, jpegBase64: png.base64EncodedString(), width: 4, height: 2
        ))
        XCTAssertNil(live.image)
        live.apply(RemoteBrowserLiveFrame(sessionID: "s1", seq: 2, jpegBase64: Self.tinyJPEG))
        XCTAssertNotNil(live.image)
        XCTAssertEqual(live.frameSize.width, live.image?.size.width)
    }
}
