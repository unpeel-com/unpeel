import CoreGraphics
import Foundation
import ImageIO
import UniformTypeIdentifiers

/// Browser Live (protocol minor 26): watch a Session's agent browser and
/// steer it under an exclusive control lease. The Host bridges its engine;
/// Controllers only see these typed DTOs. Frames are ephemeral — never cache
/// or persist them.
public extension RemoteControlProtocol {
    static let browserLiveReadCapability = "browser.live.read"
    static let browserTakeoverCapability = "browser.takeover"
    /// `POST /mobile/browser-live/copy` (minor 29): the selected text.
    static let browserCopyCapability = "browser.copy"
    /// `POST /mobile/browser-takeover-dismiss` (minor 29): decline the
    /// agent's takeover request.
    static let browserTakeoverDismissCapability = "browser.takeover.dismiss"
    /// `POST /mobile/browser-input` / `browser-input-dismiss` (minor 29):
    /// answer or decline the agent's request for one value.
    static let browserInputCapability = "browser.input"
}

/// An agent asking the person for one value it cannot get itself
/// (`browser_request_input`): a two-factor or SMS code, a CAPTCHA answer.
/// Carries no value, ever.
public struct RemoteBrowserInputAsk: Codable, Equatable, Sendable {
    public let requestID: String
    public let reason: String
    /// `code` (number pad), `text`, or `secret` (masked). Unknown kinds
    /// read as text.
    public let kind: String
    public let requestedAtUnixMs: UInt64

    public init(requestID: String, reason: String, kind: String, requestedAtUnixMs: UInt64) {
        self.requestID = requestID
        self.reason = reason
        self.kind = kind
        self.requestedAtUnixMs = requestedAtUnixMs
    }

    public var isCode: Bool { kind == "code" }
    public var isSecret: Bool { kind == "secret" }

    /// The reason as shown to a person (bounded, one paragraph).
    public var displayReason: String {
        let trimmed = reason.trimmingCharacters(in: .whitespacesAndNewlines)
        return trimmed.isEmpty ? "The agent needs a value from you." : String(trimmed.prefix(500))
    }
}

/// `POST /mobile/browser-input`. The reply never echoes the value.
public struct RemoteBrowserInputAnswer: Codable, Equatable, Sendable {
    public let sessionID: String
    public let requestID: String
    public let value: String

    public init(sessionID: String, requestID: String, value: String) {
        self.sessionID = sessionID
        self.requestID = requestID
        self.value = value
    }
}

/// `POST /mobile/browser-input-dismiss`: the person declines.
public struct RemoteBrowserInputDismiss: Codable, Equatable, Sendable {
    public let sessionID: String
    public let requestID: String?

    public init(sessionID: String, requestID: String?) {
        self.sessionID = sessionID
        self.requestID = requestID
    }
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
    /// The page's current top-level URL as the browser engine reports it —
    /// never page content. Absent when unknown or from an older Host.
    public let url: String?

    public init(
        sessionID: String,
        seq: UInt64,
        jpegBase64: String? = nil,
        width: Int? = nil,
        height: Int? = nil,
        unchanged: Bool? = nil,
        takeover: RemoteBrowserTakeoverLease? = nil,
        takeoverRequest: RemoteBrowserTakeoverAsk? = nil,
        url: String? = nil
    ) {
        self.sessionID = sessionID
        self.seq = seq
        self.jpegBase64 = jpegBase64
        self.width = width
        self.height = height
        self.unchanged = unchanged
        self.takeover = takeover
        self.takeoverRequest = takeoverRequest
        self.url = url
    }

    private enum CodingKeys: String, CodingKey {
        case sessionID, seq, jpegBase64, width, height, unchanged, takeover, takeoverRequest, url
    }

    public init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        sessionID = try container.decode(String.self, forKey: .sessionID)
        seq = try container.decode(UInt64.self, forKey: .seq)
        jpegBase64 = try container.decodeIfPresent(String.self, forKey: .jpegBase64)
        width = try container.decodeIfPresent(Int.self, forKey: .width)
        height = try container.decodeIfPresent(Int.self, forKey: .height)
        unchanged = try container.decodeIfPresent(Bool.self, forKey: .unchanged)
        takeover = try container.decodeIfPresent(RemoteBrowserTakeoverLease.self, forKey: .takeover)
        takeoverRequest = try container.decodeIfPresent(
            RemoteBrowserTakeoverAsk.self, forKey: .takeoverRequest
        )
        // A malformed url must never cost the frame: treat it as unknown.
        url = (try? container.decodeIfPresent(String.self, forKey: .url)) ?? nil
    }

    /// The frame's JPEG bytes, or nil when unchanged, missing, or larger than
    /// `RemoteBrowserFrameDecoder.maxBase64Length` (checked before decoding).
    public var jpegData: Data? {
        guard unchanged != true, let jpegBase64,
              jpegBase64.utf8.count <= RemoteBrowserFrameDecoder.maxBase64Length
        else { return nil }
        return Data(base64Encoded: jpegBase64)
    }

    /// The frame decoded through the bounded JPEG-only decoder.
    public func decodedImage() -> CGImage? {
        guard let jpegData else { return nil }
        return RemoteBrowserFrameDecoder.decodeJPEG(jpegData)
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
    /// Take control from another of the owner's Controllers (sent only on
    /// a person's explicit Take over, never on a renewal). Hosts before
    /// 0.8.1 ignore it and keep refusing with "control held".
    public let force: Bool?

    public init(sessionID: String, leaseSeconds: Int? = nil, force: Bool? = nil) {
        self.sessionID = sessionID
        self.leaseSeconds = leaseSeconds
        self.force = force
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

// MARK: - Untrusted frame decoding

/// Decodes a Browser Live frame without trusting it: JPEG only, dimensions
/// read from the header and bounded *before* any pixels are decoded, so a
/// tiny file that declares a huge image cannot exhaust memory (the phone's
/// jetsam limit). Shared by the Mac and iPhone.
public enum RemoteBrowserFrameDecoder {
    /// Base64 text longer than this is refused before decoding (~3 MiB of JPEG).
    public static let maxBase64Length = 4 * 1024 * 1024
    /// At most 16 megapixels…
    public static let maxPixelCount = 16 * 1024 * 1024
    /// …and at most this many pixels on either edge.
    public static let maxEdge = 8_192

    public static func decodeBase64(_ base64: String) -> CGImage? {
        guard base64.utf8.count <= maxBase64Length,
              let data = Data(base64Encoded: base64)
        else { return nil }
        return decodeJPEG(data)
    }

    public static func decodeJPEG(_ data: Data) -> CGImage? {
        guard !data.isEmpty, data.count <= maxBase64Length else { return nil }
        let sourceOptions = [kCGImageSourceShouldCache: false] as CFDictionary
        guard let source = CGImageSourceCreateWithData(data as CFData, sourceOptions),
              let type = CGImageSourceGetType(source),
              (type as String) == UTType.jpeg.identifier,
              CGImageSourceGetCount(source) >= 1,
              let properties = CGImageSourceCopyPropertiesAtIndex(source, 0, sourceOptions)
                as? [CFString: Any],
              let width = (properties[kCGImagePropertyPixelWidth] as? NSNumber)?.intValue,
              let height = (properties[kCGImagePropertyPixelHeight] as? NSNumber)?.intValue,
              acceptsDimensions(width: width, height: height)
        else { return nil }
        let decodeOptions = [
            kCGImageSourceCreateThumbnailFromImageAlways: true,
            kCGImageSourceThumbnailMaxPixelSize: max(width, height),
            kCGImageSourceCreateThumbnailWithTransform: false,
            kCGImageSourceShouldCacheImmediately: true,
            kCGImageSourceShouldCache: false,
        ] as CFDictionary
        return CGImageSourceCreateThumbnailAtIndex(source, 0, decodeOptions)
    }

    public static func acceptsDimensions(width: Int, height: Int) -> Bool {
        guard width > 0, height > 0, width <= maxEdge, height <= maxEdge else { return false }
        return width * height <= maxPixelCount
    }
}

// MARK: - The site the agent's browser is on

/// What a Controller shows *outside* the frame so a person can tell which
/// site they are about to type into. Parsed from the Host-reported URL;
/// userinfo, path, query, and fragment are dropped.
public struct RemoteBrowserSite: Equatable, Sendable {
    public enum Security: Equatable, Sendable {
        /// https — show a lock.
        case secure
        /// http — show "Not secure".
        case notSecure
        /// about:, data:, file:, chrome-error:, … — show the scheme, warned.
        case other(scheme: String)
    }

    /// The host in ASCII (IDNA/punycode) form, lowercased, with a port when
    /// it is not the scheme's default. Empty for host-less schemes.
    public let host: String
    /// The leading labels before `registrableDomain` (e.g. "accounts."), or
    /// the empty string.
    public let hostPrefix: String
    /// The part to emphasize (e.g. "google.com", "bbc.co.uk"); the whole host
    /// for IP addresses and single-label hosts. Includes the port suffix.
    public let registrableDomain: String
    public let security: Security
    public let isIPAddress: Bool
    /// The host carries IDNA (`xn--`) labels — shown in ASCII, warned.
    public let isInternationalized: Bool

    /// Show the site in the warning style (not https, an IP address, a
    /// punycode host, or a host-less page).
    public var isWarning: Bool {
        security != .secure || isIPAddress || isInternationalized
    }

    /// "Not secure" / "about:blank"-style label, or nil for https.
    public var securityLabel: String? {
        switch security {
        case .secure: return nil
        case .notSecure: return "Not secure"
        case .other: return nil
        }
    }

    /// What to show prominently: the host, or for a host-less page its
    /// scheme (e.g. "about:", "data:").
    public var displayHost: String {
        if !host.isEmpty { return host }
        if case let .other(scheme) = security { return "\(scheme):" }
        return ""
    }

    public init?(urlString: String?) {
        guard let raw = urlString?.trimmingCharacters(in: .whitespacesAndNewlines),
              !raw.isEmpty, raw.utf8.count <= 8_192,
              let components = URLComponents(string: raw),
              let scheme = components.scheme?.lowercased(), !scheme.isEmpty
        else { return nil }
        // encodedHost is the IDNA (punycode) form: a lookalike Cyrillic host
        // is never displayed as if it were the Latin one.
        var host = (components.encodedHost ?? "").lowercased()
        while host.hasSuffix(".") { host.removeLast() }
        let bareHost = host.hasPrefix("[") && host.hasSuffix("]")
            ? String(host.dropFirst().dropLast())
            : host
        switch scheme {
        case "https", "wss": security = .secure
        case "http", "ws": security = .notSecure
        default: security = .other(scheme: scheme)
        }
        if (scheme == "http" || scheme == "https") && host.isEmpty { return nil }
        isIPAddress = !bareHost.isEmpty && Self.isIPAddress(bareHost)
        isInternationalized = host.split(separator: ".").contains { $0.hasPrefix("xn--") }

        var portSuffix = ""
        if let port = components.port {
            let isDefault = (scheme == "https" && port == 443) || (scheme == "http" && port == 80)
            if !isDefault { portSuffix = ":\(port)" }
        }
        let registrable = (isIPAddress || host.isEmpty) ? host : Self.registrableDomain(host)
        self.host = host + portSuffix
        hostPrefix = String(host.dropLast(registrable.count))
        registrableDomain = registrable + portSuffix
    }

    static func isIPAddress(_ host: String) -> Bool {
        var v4 = in_addr()
        var v6 = in6_addr()
        if host.withCString({ inet_pton(AF_INET, $0, &v4) }) == 1 { return true }
        if host.withCString({ inet_pton(AF_INET6, $0, &v6) }) == 1 { return true }
        // Browsers also accept shorthand IPv4 such as 127.1 or 0x7f.1:
        // treat any all-numeric/hex dotted host as an address.
        let labels = host.split(separator: ".", omittingEmptySubsequences: false)
        return !labels.isEmpty && labels.allSatisfy { label in
            !label.isEmpty && (label.allSatisfy(\.isNumber)
                || (label.lowercased().hasPrefix("0x")
                    && label.dropFirst(2).allSatisfy(\.isHexDigit)))
        }
    }

    /// A small heuristic, not the Public Suffix List: the last two labels,
    /// or three when the second-to-last is a common second-level suffix
    /// ("co.uk", "com.au", …). Only decides which part is emphasized —
    /// the whole host is always shown.
    static func registrableDomain(_ host: String) -> String {
        let labels = host.split(separator: ".").map(String.init)
        guard labels.count > 2 else { return host }
        let lastTwo = labels.suffix(2).joined(separator: ".")
        let take = Self.secondLevelSuffixes.contains(lastTwo) ? 3 : 2
        return labels.suffix(take).joined(separator: ".")
    }

    static let secondLevelSuffixes: Set<String> = [
        "co.uk", "org.uk", "ac.uk", "gov.uk", "me.uk", "ltd.uk", "plc.uk",
        "com.au", "net.au", "org.au", "edu.au", "gov.au",
        "co.nz", "org.nz", "co.jp", "ne.jp", "or.jp", "ac.jp", "co.kr", "or.kr",
        "com.br", "com.cn", "com.hk", "com.sg", "com.tw", "com.mx", "com.ar",
        "com.tr", "co.in", "co.za", "co.il", "com.my", "com.ph", "com.vn",
        "github.io", "gitlab.io", "pages.dev", "workers.dev", "vercel.app",
        "netlify.app", "herokuapp.com", "web.app", "firebaseapp.com",
        "azurewebsites.net", "cloudfront.net", "appspot.com", "blogspot.com",
    ]
}

// MARK: - Agent-written text

/// Text an agent wrote (the takeover reason) shown to a person: one plain
/// line, no control or invisible formatting characters (bidi overrides and
/// isolates, zero-width marks), capped.
public enum RemoteBrowserAgentText {
    public static let maxReasonLength = 280

    public static func sanitizedReason(_ raw: String) -> String {
        var scalars = String.UnicodeScalarView()
        for scalar in raw.unicodeScalars {
            switch scalar.value {
            case 0x0A, 0x0D, 0x09, 0x0B, 0x0C, 0x85, 0x2028, 0x2029:
                scalars.append(" ")
                continue
            default:
                break
            }
            switch scalar.properties.generalCategory {
            case .control, .format, .surrogate:
                continue
            default:
                scalars.append(scalar)
            }
        }
        let collapsed = String(scalars)
            .split(whereSeparator: { $0.isWhitespace })
            .joined(separator: " ")
        guard collapsed.count > maxReasonLength else { return collapsed }
        return String(collapsed.prefix(maxReasonLength - 1))
            .trimmingCharacters(in: .whitespaces) + "…"
    }
}

public extension RemoteBrowserTakeoverAsk {
    /// The reason, safe to display (see `RemoteBrowserAgentText`).
    var displayReason: String { RemoteBrowserAgentText.sanitizedReason(reason) }
}

/// Shared Browser Live copy, so the Mac and phone say the same thing.
public enum RemoteBrowserLiveCopy {
    /// Shown while in control or asked to take over when the Host did not
    /// report the page URL (older Hosts).
    public static let unknownSiteWarning =
        "Check the site before typing a password — this is the agent's browser."
    public static let inControl =
        "You have control — your input goes to the page. The agent's browser tools wait until you return control."
    public static let inControlShort =
        "You have control — the agent's browser tools wait for you"
    public static let headerPrefix = "Agent browser"
}
