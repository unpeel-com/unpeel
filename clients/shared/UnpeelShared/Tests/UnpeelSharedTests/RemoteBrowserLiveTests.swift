import CoreGraphics
import XCTest
@testable import UnpeelShared

final class RemoteBrowserLiveTests: XCTestCase {
    func testDecodesFrameAndUnchangedAnswers() throws {
        let frame = try JSONDecoder().decode(
            RemoteBrowserLiveFrame.self,
            from: Data(#"{"sessionID":"s","seq":3,"jpegBase64":"/9j/","width":1280,"height":720,"takeover":null}"#.utf8)
        )
        XCTAssertEqual(frame.seq, 3)
        XCTAssertEqual(frame.jpegData, Data([0xFF, 0xD8, 0xFF]))
        let unchanged = try JSONDecoder().decode(
            RemoteBrowserLiveFrame.self,
            from: Data(#"{"sessionID":"s","seq":3,"unchanged":true,"takeover":{"leaseID":"l","startedAtUnixMs":1,"expiresAtUnixMs":2}}"#.utf8)
        )
        XCTAssertNil(unchanged.jpegData)
        XCTAssertEqual(unchanged.takeover?.leaseID, "l")
        XCTAssertNil(unchanged.takeoverRequest)
        let asked = try JSONDecoder().decode(
            RemoteBrowserLiveFrame.self,
            from: Data(#"{"sessionID":"s","seq":4,"unchanged":true,"takeover":null,"takeoverRequest":{"requestID":"r","reason":"Sign in to GitHub","requestedAtUnixMs":9}}"#.utf8)
        )
        XCTAssertEqual(asked.takeoverRequest?.reason, "Sign in to GitHub")
    }

    func testInputBodyMatchesHostEventShapes() throws {
        let data = try RemoteBrowserLiveWire.inputBody(
            sessionID: "s",
            leaseID: "l",
            events: RemoteBrowserInputEvent.click(x: 10, y: 20)
                + [.pointer(.wheel, x: 5, y: 5, dy: 120), .text("hi")]
                + RemoteBrowserInputEvent.press("Enter")
        )
        let object = try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [String: Any])
        XCTAssertEqual(object["leaseID"] as? String, "l")
        let events = try XCTUnwrap(object["events"] as? [[String: Any]])
        XCTAssertEqual(events.count, 7)
        XCTAssertEqual(events[1]["action"] as? String, "down")
        XCTAssertEqual(events[1]["button"] as? String, "left")
        XCTAssertEqual(events[3]["dy"] as? Double, 120)
        XCTAssertEqual(events[4]["kind"] as? String, "text")
        XCTAssertEqual(events[5]["key"] as? String, "Enter")
    }

    func testPagePointMapsAspectFitAndRejectsLetterbox() {
        // 1280x720 frame in a 390x844 portrait view: fitted 390x219.375, top inset ~312.3.
        let view = CGSize(width: 390, height: 844)
        let frame = CGSize(width: 1280, height: 720)
        let center = RemoteBrowserLiveWire.pagePoint(
            viewPoint: CGPoint(x: 195, y: 422), viewSize: view, frameSize: frame
        )
        XCTAssertEqual(center, CGPoint(x: 640, y: 360))
        XCTAssertNil(RemoteBrowserLiveWire.pagePoint(
            viewPoint: CGPoint(x: 195, y: 10), viewSize: view, frameSize: frame
        ))
    }
}
