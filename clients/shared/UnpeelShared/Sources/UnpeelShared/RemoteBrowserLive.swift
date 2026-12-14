import CoreGraphics
import Foundation

/// Browser Live (protocol minor 26): watch a Session's agent browser and
/// steer it under an exclusive control lease. The Host bridges its engine;
/// Controllers only see these typed DTOs. Frames are ephemeral — never cache
/// or persist them.
public extension RemoteControlProtocol {
    static let browserLiveReadCapability = "browser.live.read"
    static let browserTakeoverCapability = "browser.takeover"
}

/// The Session's control lease, when a person holds one.
public struct RemoteBrowserTakeoverLease: Codable, Equatable, Sendable {
    public let leaseID: String
    public let startedAtUnixMs: Int64
    public let expiresAtUnixMs: Int64

    public init(leaseID: String, startedAtUnixMs: Int64, expiresAtUnixMs: Int64) {
        self.leaseID = leaseID
        self.startedAtUnixMs = startedAtUnixMs
        self.expiresAtUnixMs = expiresAtUnixMs
    }
}

/// One `GET /mobile/browser-live/frame` answer. `unchanged == true` means the
/// long-poll timed out with nothing newer than `after_seq`.
public struct RemoteBrowserLiveFrame: Codable, Equatable, Sendable {
    public let sessionID: String
    public let seq: UInt64
    public let jpegBase64: String?
    public let width: Int?
    public let height: Int?
    public let unchanged: Bool?
    public let takeover: RemoteBrowserTakeoverLease?
    /// The agent's open request for a person to take over (minor 28+).
    public let takeoverRequest: RemoteBrowserTakeoverAsk?

    public init(
        sessionID: String,
        seq: UInt64,
        jpegBase64: String? = nil,
        width: Int? = nil,
        height: Int? = nil,
        unchanged: Bool? = nil,
        takeover: RemoteBrowserTakeoverLease? = nil,
        takeoverRequest: RemoteBrowserTakeoverAsk? = nil
    ) {
        self.sessionID = sessionID
        self.seq = seq
        self.jpegBase64 = jpegBase64
        self.width = width
        self.height = height
        self.unchanged = unchanged
        self.takeover = takeover
        self.takeoverRequest = takeoverRequest
    }

    public var jpegData: Data? {
        guard unchanged != true, let jpegBase64 else { return nil }
        return Data(base64Encoded: jpegBase64)
    }
}

/// An agent asking the person to take over its browser
/// (`browser_request_takeover`): shown in the live view until answered.
public struct RemoteBrowserTakeoverAsk: Codable, Equatable, Sendable {
    public let requestID: String
    public let reason: String
    public let requestedAtUnixMs: UInt64

    public init(requestID: String, reason: String, requestedAtUnixMs: UInt64) {
        self.requestID = requestID
        self.reason = reason
        self.requestedAtUnixMs = requestedAtUnixMs
    }
}

public struct RemoteBrowserTakeoverRequest: Codable, Equatable, Sendable {
    public let sessionID: String
    public let leaseSeconds: Int?

    public init(sessionID: String, leaseSeconds: Int? = nil) {
        self.sessionID = sessionID
        self.leaseSeconds = leaseSeconds
    }
}

public struct RemoteBrowserTakeoverEndRequest: Codable, Equatable, Sendable {
    public let sessionID: String
    public let leaseID: String?

    public init(sessionID: String, leaseID: String?) {
        self.sessionID = sessionID
        self.leaseID = leaseID
    }
}

/// Modifier bits shared with the Host: alt=1 ctrl=2 meta=4 shift=8.
public struct RemoteBrowserModifiers: OptionSet, Codable, Equatable, Sendable {
    public let rawValue: Int
    public init(rawValue: Int) { self.rawValue = rawValue }
    public static let alt = RemoteBrowserModifiers(rawValue: 1)
    public static let control = RemoteBrowserModifiers(rawValue: 2)
    public static let meta = RemoteBrowserModifiers(rawValue: 4)
    public static let shift = RemoteBrowserModifiers(rawValue: 8)
}

/// One typed input event. Coordinates are page CSS pixels in the last frame's
/// `width`×`height` space.
public enum RemoteBrowserInputEvent: Equatable, Sendable {
    public enum PointerAction: String, Sendable { case move, down, up, wheel }
    public enum KeyAction: String, Sendable { case down, up }

    case pointer(PointerAction, x: Double, y: Double, button: String? = nil,
                 clicks: Int? = nil, dx: Double? = nil, dy: Double? = nil,
                 modifiers: RemoteBrowserModifiers = [])
    case key(KeyAction, key: String, code: String = "", text: String? = nil,
             modifiers: RemoteBrowserModifiers = [])
    case text(String)

    /// A full click (move, press, release) at a point.
    public static func click(x: Double, y: Double) -> [RemoteBrowserInputEvent] {
        [
            .pointer(.move, x: x, y: y),
            .pointer(.down, x: x, y: y, button: "left", clicks: 1),
            .pointer(.up, x: x, y: y, button: "left", clicks: 1),
        ]
    }

    /// A key press (down then up) for named keys like "Enter" or "Backspace".
    public static func press(_ key: String) -> [RemoteBrowserInputEvent] {
        [.key(.down, key: key), .key(.up, key: key)]
    }

    var jsonObject: [String: Any] {
        switch self {
        case let .pointer(action, x, y, button, clicks, dx, dy, modifiers):
            var object: [String: Any] = [
                "kind": "pointer", "action": action.rawValue, "x": x, "y": y,
                "mods": modifiers.rawValue,
            ]
            if let button { object["button"] = button }
            if let clicks { object["clicks"] = clicks }
            if let dx { object["dx"] = dx }
            if let dy { object["dy"] = dy }
            return object
        case let .key(action, key, code, text, modifiers):
            var object: [String: Any] = [
                "kind": "key", "action": action.rawValue, "key": key, "code": code,
                "mods": modifiers.rawValue,
            ]
            if let text { object["text"] = text }
            return object
        case let .text(value):
            return ["kind": "text", "value": value]
        }
    }
}

public enum RemoteBrowserLiveWire {
    /// Body for `POST /mobile/browser-live/input`.
    public static func inputBody(
        sessionID: String,
        leaseID: String,
        events: [RemoteBrowserInputEvent]
    ) throws -> Data {
        try JSONSerialization.data(withJSONObject: [
            "sessionID": sessionID,
            "leaseID": leaseID,
            "events": events.map(\.jsonObject),
        ])
    }

    /// Maps a point in a view showing the frame aspect-fit into page CSS
    /// pixels, or nil when the point is in the letterbox.
    public static func pagePoint(
        viewPoint: CGPoint,
        viewSize: CGSize,
        frameSize: CGSize
    ) -> CGPoint? {
        guard frameSize.width > 0, frameSize.height > 0,
              viewSize.width > 0, viewSize.height > 0 else { return nil }
        let scale = min(viewSize.width / frameSize.width, viewSize.height / frameSize.height)
        let fitted = CGSize(width: frameSize.width * scale, height: frameSize.height * scale)
        let origin = CGPoint(
            x: (viewSize.width - fitted.width) / 2,
            y: (viewSize.height - fitted.height) / 2
        )
        let x = (viewPoint.x - origin.x) / scale
        let y = (viewPoint.y - origin.y) / scale
        guard x >= 0, y >= 0, x <= frameSize.width, y <= frameSize.height else { return nil }
        return CGPoint(x: x.rounded(), y: y.rounded())
    }
}
