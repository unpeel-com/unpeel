import CoreGraphics
import Foundation
import ImageIO
import UniformTypeIdentifiers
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

    func testInputRequestRoundTripsAndNeverCostsTheSummary() throws {
        let ask = try JSONDecoder().decode(
            RemoteBrowserInputAsk.self,
            from: Data(#"{"requestID":"r","reason":"Enter the code Apple sent","kind":"code","requestedAtUnixMs":5}"#.utf8)
        )
        XCTAssertTrue(ask.isCode)
        XCTAssertFalse(ask.isSecret)
        XCTAssertEqual(ask.displayReason, "Enter the code Apple sent")
        let answer = try JSONSerialization.jsonObject(
            with: JSONEncoder().encode(RemoteBrowserInputAnswer(sessionID: "s", requestID: "r", value: "123456"))
        ) as? [String: String]
        XCTAssertEqual(answer, ["sessionID": "s", "requestID": "r", "value": "123456"])
        let force = try JSONSerialization.jsonObject(
            with: JSONEncoder().encode(RemoteBrowserTakeoverRequest(sessionID: "s", force: true))
        ) as? [String: Any]
        XCTAssertEqual(force?["force"] as? Bool, true)
        let plain = try JSONSerialization.jsonObject(
            with: JSONEncoder().encode(RemoteBrowserTakeoverRequest(sessionID: "s"))
        ) as? [String: Any]
        XCTAssertNil(plain?["force"])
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

    // MARK: url

    func testDecodesOptionalURLAndToleratesItsAbsence() throws {
        let withURL = try JSONDecoder().decode(
            RemoteBrowserLiveFrame.self,
            from: Data(#"{"sessionID":"s","seq":1,"unchanged":true,"url":"https://accounts.google.com/x"}"#.utf8)
        )
        XCTAssertEqual(withURL.url, "https://accounts.google.com/x")
        let nullURL = try JSONDecoder().decode(
            RemoteBrowserLiveFrame.self,
            from: Data(#"{"sessionID":"s","seq":1,"url":null}"#.utf8)
        )
        XCTAssertNil(nullURL.url)
        let wrongType = try JSONDecoder().decode(
            RemoteBrowserLiveFrame.self,
            from: Data(#"{"sessionID":"s","seq":1,"url":42}"#.utf8)
        )
        XCTAssertNil(wrongType.url)
        let older = try JSONDecoder().decode(
            RemoteBrowserLiveFrame.self,
            from: Data(#"{"sessionID":"s","seq":1}"#.utf8)
        )
        XCTAssertNil(older.url)
    }

    // MARK: site

    func testSiteDropsUserinfoPathAndHighlightsRegistrableDomain() throws {
        let site = try XCTUnwrap(RemoteBrowserSite(
            urlString: "https://google.com:pw@Evil.Example.CO.UK:443/login?next=1#frag"
        ))
        XCTAssertEqual(site.host, "evil.example.co.uk")
        XCTAssertEqual(site.hostPrefix, "evil.")
        XCTAssertEqual(site.registrableDomain, "example.co.uk")
        XCTAssertEqual(site.security, .secure)
        XCTAssertNil(site.securityLabel)
        XCTAssertFalse(site.isWarning)
        XCTAssertFalse(site.host.contains("google"))

        let deep = try XCTUnwrap(RemoteBrowserSite(urlString: "https://accounts.google.com.attacker.net/"))
        XCTAssertEqual(deep.registrableDomain, "attacker.net")
        XCTAssertEqual(deep.hostPrefix, "accounts.google.com.")
    }

    func testSiteMarksHTTPAndIPAddressesAsWarnings() throws {
        let http = try XCTUnwrap(RemoteBrowserSite(urlString: "http://example.com:8080/"))
        XCTAssertEqual(http.security, .notSecure)
        XCTAssertEqual(http.securityLabel, "Not secure")
        XCTAssertEqual(http.host, "example.com:8080")
        XCTAssertEqual(http.registrableDomain, "example.com:8080")
        XCTAssertTrue(http.isWarning)

        for raw in ["https://192.168.0.1/", "https://[::1]:8443/", "http://127.1/", "https://0x7f.0.0.1/"] {
            let site = try XCTUnwrap(RemoteBrowserSite(urlString: raw), raw)
            XCTAssertTrue(site.isIPAddress, raw)
            XCTAssertTrue(site.isWarning, raw)
            XCTAssertEqual(site.hostPrefix, "", raw)
        }
        XCTAssertFalse(try XCTUnwrap(RemoteBrowserSite(urlString: "https://1password.com")).isIPAddress)
    }

    func testSiteShowsLookalikeHostsInPunycode() throws {
        // Cyrillic "а" in place of Latin "a".
        let site = try XCTUnwrap(RemoteBrowserSite(urlString: "https://\u{0430}pple.com/"))
        XCTAssertEqual(site.host, "xn--pple-43d.com")
        XCTAssertTrue(site.isInternationalized)
        XCTAssertTrue(site.isWarning)
    }

    func testSiteHandlesMissingAndHostlessURLs() throws {
        XCTAssertNil(RemoteBrowserSite(urlString: nil))
        XCTAssertNil(RemoteBrowserSite(urlString: ""))
        XCTAssertNil(RemoteBrowserSite(urlString: "not a url"))
        XCTAssertNil(RemoteBrowserSite(urlString: "https://"))
        let blank = try XCTUnwrap(RemoteBrowserSite(urlString: "about:blank"))
        XCTAssertEqual(blank.displayHost, "about:")
        XCTAssertTrue(blank.isWarning)
        let data = try XCTUnwrap(RemoteBrowserSite(urlString: "data:text/html,<h1>Sign in</h1>"))
        XCTAssertEqual(data.displayHost, "data:")
        XCTAssertTrue(data.isWarning)
    }

    // MARK: reason

    func testReasonSanitizerStripsInvisiblesAndFlattensLines() {
        let raw = "Sign in\u{202E}moc.elgoog\u{202C} to\n\nGitHub\u{2028}now\u{200B}\u{2066}!\u{2069}\t\u{0007}"
        XCTAssertEqual(
            RemoteBrowserAgentText.sanitizedReason(raw),
            "Sign inmoc.elgoog to GitHub now!"
        )
        XCTAssertEqual(RemoteBrowserAgentText.sanitizedReason("  a   b  "), "a b")
        let long = RemoteBrowserAgentText.sanitizedReason(String(repeating: "x", count: 1_000))
        XCTAssertEqual(long.count, RemoteBrowserAgentText.maxReasonLength)
        XCTAssertTrue(long.hasSuffix("…"))
        let ask = RemoteBrowserTakeoverAsk(requestID: "r", reason: "a\nb", requestedAtUnixMs: 1)
        XCTAssertEqual(ask.displayReason, "a b")
    }

    // MARK: frame decoding

    private func encode(_ type: UTType, width: Int, height: Int) throws -> Data {
        let context = try XCTUnwrap(CGContext(
            data: nil, width: width, height: height, bitsPerComponent: 8, bytesPerRow: 0,
            space: CGColorSpaceCreateDeviceRGB(),
            bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue
        ))
        context.setFillColor(CGColor(red: 1, green: 0, blue: 0, alpha: 1))
        context.fill(CGRect(x: 0, y: 0, width: width, height: height))
        let image = try XCTUnwrap(context.makeImage())
        let data = NSMutableData()
        let destination = try XCTUnwrap(
            CGImageDestinationCreateWithData(data, type.identifier as CFString, 1, nil)
        )
        CGImageDestinationAddImage(destination, image, nil)
        XCTAssertTrue(CGImageDestinationFinalize(destination))
        return data as Data
    }

    func testFrameDecoderAcceptsJPEG() throws {
        let jpeg = try encode(.jpeg, width: 64, height: 40)
        let image = try XCTUnwrap(RemoteBrowserFrameDecoder.decodeJPEG(jpeg))
        XCTAssertEqual(image.width, 64)
        XCTAssertEqual(image.height, 40)
        let frame = RemoteBrowserLiveFrame(sessionID: "s", seq: 1, jpegBase64: jpeg.base64EncodedString())
        XCTAssertNotNil(frame.decodedImage())
        XCTAssertNotNil(RemoteBrowserFrameDecoder.decodeBase64(jpeg.base64EncodedString()))
    }

    func testFrameDecoderRejectsOtherFormatsAndGarbage() throws {
        XCTAssertNil(RemoteBrowserFrameDecoder.decodeJPEG(try encode(.png, width: 8, height: 8)))
        XCTAssertNil(RemoteBrowserFrameDecoder.decodeJPEG(Data()))
        XCTAssertNil(RemoteBrowserFrameDecoder.decodeJPEG(Data("not an image".utf8)))
        XCTAssertNil(RemoteBrowserFrameDecoder.decodeJPEG(Data([0xFF, 0xD8, 0xFF, 0xE0, 0, 0])))
        XCTAssertNil(RemoteBrowserFrameDecoder.decodeBase64("%%%not base64%%%"))
    }

    func testFrameDecoderRejectsOversizedDeclaredDimensionsBeforeDecoding() throws {
        // A real JPEG whose SOF0 header is patched to declare 30000×30000.
        var jpeg = try encode(.jpeg, width: 16, height: 16)
        let bytes = [UInt8](jpeg)
        var patched = false
        var index = 2
        while index + 9 < bytes.count {
            guard bytes[index] == 0xFF else { break }
            let marker = bytes[index + 1]
            let length = Int(bytes[index + 2]) << 8 | Int(bytes[index + 3])
            if (0xC0...0xC2).contains(marker) {
                // [len(2)][precision(1)][height(2)][width(2)]
                let h = index + 5, w = index + 7
                jpeg[h] = 0x75; jpeg[h + 1] = 0x30
                jpeg[w] = 0x75; jpeg[w + 1] = 0x30
                patched = true
                break
            }
            index += 2 + length
        }
        XCTAssertTrue(patched)
        XCTAssertNil(RemoteBrowserFrameDecoder.decodeJPEG(jpeg))

        XCTAssertTrue(RemoteBrowserFrameDecoder.acceptsDimensions(width: 1280, height: 720))
        XCTAssertTrue(RemoteBrowserFrameDecoder.acceptsDimensions(width: 4096, height: 4096))
        XCTAssertFalse(RemoteBrowserFrameDecoder.acceptsDimensions(width: 8193, height: 10))
        XCTAssertFalse(RemoteBrowserFrameDecoder.acceptsDimensions(width: 8000, height: 8000))
        XCTAssertFalse(RemoteBrowserFrameDecoder.acceptsDimensions(width: 0, height: 10))
    }

    func testOversizedBase64IsRefusedBeforeDecoding() {
        let huge = String(repeating: "A", count: RemoteBrowserFrameDecoder.maxBase64Length + 4)
        XCTAssertNil(RemoteBrowserFrameDecoder.decodeBase64(huge))
        XCTAssertNil(RemoteBrowserLiveFrame(sessionID: "s", seq: 1, jpegBase64: huge).jpegData)
    }
}
