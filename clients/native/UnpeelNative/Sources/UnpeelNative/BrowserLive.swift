//
//  BrowserLive.swift
//  UnpeelNative
//
//  Browser Live on the Mac: watch a Session's agent browser and, under the
//  Host's exclusive control lease, steer it (protocol minor 28 capabilities
//  `browser.live.read` / `browser.takeover`). Every scope — Local, a local
//  workspace, a remote Host — goes through the same `RemoteHostRuntime`
//  connection and the backend's fixed resource operations, so the view is
//  identical everywhere. Frames are ephemeral: held only as the one image on
//  screen, never written, cached, or logged.
//

import AppKit
import Foundation
import UnpeelShared

/// What the sheet is showing; `id` is the Session.
struct BrowserLiveTarget: Identifiable, Equatable {
    let sessionID: String
    let title: String
    let canTakeOver: Bool
    /// Take control as soon as the sheet opens (the pane dropdown's Take over).
    var startInControl = false
    var id: String { sessionID }
}

/// One answer from the backend's browser-live operations: a decoded body, or
/// a correlated Host rejection the backend handed back as data
/// (`{"hostStatus": 404|409|410, "error": …}`).
enum BrowserLiveReply<Value: Decodable> {
    case value(Value)
    case rejected(status: Int, message: String)

    static func decode(_ data: Data) throws -> BrowserLiveReply<Value> {
        if let rejection = try? JSONDecoder().decode(BrowserLiveRejection.self, from: data) {
            return .rejected(status: rejection.hostStatus, message: rejection.error ?? "")
        }
        return .value(try JSONDecoder().decode(Value.self, from: data))
    }
}

private struct BrowserLiveRejection: Decodable {
    let hostStatus: Int
    let error: String?
}

/// Any 200 body from the input route; only its arrival matters.
private struct BrowserLiveInputAccepted: Decodable {}

@MainActor
final class BrowserLiveModel: ObservableObject {
    enum Mode: Equatable {
        case connecting
        case watching
        case controlling
        case heldElsewhere
        case noBrowser
        case closed
        case failed(String)
    }

    /// `(operation, capability, parameters, body)` → raw backend answer.
    typealias Perform = @MainActor (
        _ operation: String,
        _ capability: String,
        _ parameters: [String: String],
        _ body: Data
    ) async throws -> Data

    @Published private(set) var image: NSImage?
    @Published private(set) var frameSize: CGSize = .zero
    @Published private(set) var mode: Mode = .connecting
    @Published private(set) var isChangingControl = false
    @Published private(set) var notice: String?
    /// The agent's open request for a person (`browser_request_takeover`).
    @Published private(set) var ask: RemoteBrowserTakeoverAsk?
    /// The site the page is on, from the Host-reported top-level URL; nil
    /// when the Host does not know it or is too old to say.
    @Published private(set) var site: RemoteBrowserSite?

    let sessionID: String
    let canTakeOver: Bool
    /// Frame size to ask the Host for; `compact` for thumbnails.
    let profile: String?
    private let perform: Perform
    private let retryDelay: Duration
    private var lease: RemoteBrowserTakeoverLease?
    private var seq: UInt64 = 0
    private var pollTask: Task<Void, Never>?
    private var pending: [RemoteBrowserInputEvent] = []
    private var flushing = false

    static let frameWaitMs = 6_000
    static let leaseSeconds = 600
    /// Renew once less than this much of the lease is left.
    static let renewWindowMs: Int64 = 120_000
    static let maxEventsPerPost = 64

    init(
        sessionID: String,
        canTakeOver: Bool,
        profile: String? = nil,
        retryDelay: Duration = .seconds(2),
        perform: @escaping Perform
    ) {
        self.sessionID = sessionID
        self.canTakeOver = canTakeOver
        self.profile = profile
        self.retryDelay = retryDelay
        self.perform = perform
    }

    convenience init(target: BrowserLiveTarget, runtime: RemoteHostRuntime) {
        self.init(sessionID: target.sessionID, canTakeOver: target.canTakeOver, runtime: runtime)
    }

    convenience init(
        sessionID: String,
        canTakeOver: Bool,
        profile: String? = nil,
        runtime: RemoteHostRuntime
    ) {
        self.init(sessionID: sessionID, canTakeOver: canTakeOver, profile: profile) {
            [weak runtime] operation, capability, parameters, body in
            guard let runtime else { throw CancellationError() }
            return try await runtime.resourceRequest(
                operation: operation,
                capability: capability,
                parameters: parameters,
                bytes: body
            )
        }
    }

    var isControlling: Bool { mode == .controlling }

    /// Decline the agent's open request; the Host tells the agent.
    func dismissRequest() async {
        guard let ask,
              let body = try? JSONSerialization.data(withJSONObject: [
                  "sessionID": sessionID, "requestID": ask.requestID,
              ])
        else { return }
        self.ask = nil
        _ = try? await perform(
            "browserTakeoverDismiss",
            RemoteControlProtocol.browserTakeoverDismissCapability,
            [:],
            body
        )
    }

    /// `stop()` ran (the sheet closed). A take-over grant that lands
    /// afterwards was requested while open and is handed straight back.
    private(set) var stopped = false

    func start() {
        stopped = false
        guard pollTask == nil else { return }
        pollTask = Task { [weak self] in
            await self?.pollFrames()
        }
    }

    /// Stop watching and hand control back. Idempotent.
    func stop() {
        stopped = true
        pollTask?.cancel()
        pollTask = nil
        pending.removeAll()
        image = nil
        if let lease {
            self.lease = nil
            let perform = perform
            let body = Self.endBody(sessionID: sessionID, leaseID: lease.leaseID)
            Task { @MainActor in
                _ = try? await perform(
                    "browserTakeoverEnd",
                    RemoteControlProtocol.browserTakeoverCapability,
                    [:],
                    body
                )
            }
        }
    }

    // MARK: Frames

    func pollFrames() async {
        while !Task.isCancelled {
            do {
                var parameters = [
                    "session_id": sessionID,
                    "after_seq": String(seq),
                    "wait_ms": String(Self.frameWaitMs),
                ]
                if let profile { parameters["profile"] = profile }
                let started = ContinuousClock.now
                let data = try await perform(
                    "browserLiveFrame",
                    RemoteControlProtocol.browserLiveReadCapability,
                    parameters,
                    Data()
                )
                guard !Task.isCancelled else { return }
                switch try BrowserLiveReply<RemoteBrowserLiveFrame>.decode(data) {
                case .value(let frame):
                    apply(frame)
                    // A Host at its long-poll cap answers at once with
                    // "unchanged" (wait_ms=0): back off instead of spinning.
                    if frame.unchanged == true,
                       ContinuousClock.now - started < .seconds(1) {
                        try await Task.sleep(for: .seconds(1))
                    }
                case .rejected(let status, _):
                    seq = 0
                    image = nil
                    site = nil
                    setPassiveMode(status == 409 ? .noBrowser : .closed)
                    try await Task.sleep(for: retryDelay)
                }
            } catch is CancellationError {
                return
            } catch {
                guard !Task.isCancelled else { return }
                setPassiveMode(.failed(Self.message(error)))
                try? await Task.sleep(for: retryDelay)
            }
        }
    }

    func apply(_ frame: RemoteBrowserLiveFrame) {
        // Always adopt the Host's seq: a restarted Host starts over.
        seq = frame.seq
        // Untrusted bytes: JPEG only, dimensions bounded before decoding.
        if let decoded = frame.decodedImage() {
            let pixelSize = CGSize(width: decoded.width, height: decoded.height)
            image = NSImage(cgImage: decoded, size: pixelSize)
            if let width = frame.width, let height = frame.height, width > 0, height > 0 {
                frameSize = CGSize(width: width, height: height)
            } else {
                frameSize = pixelSize
            }
        }
        // Adopt the reported URL; an unchanged answer without one keeps the
        // last site, a new frame without one means "unknown".
        if let url = frame.url {
            let next = RemoteBrowserSite(urlString: url)
            if site != next { site = next }
        } else if frame.jpegData != nil, site != nil {
            site = nil
        }
        applyLease(frame.takeover)
        if ask != frame.takeoverRequest { ask = frame.takeoverRequest }
        renewIfNeeded()
    }

    private func applyLease(_ hostLease: RemoteBrowserTakeoverLease?) {
        if let hostLease {
            if hostLease.leaseID == lease?.leaseID {
                lease = hostLease
                mode = .controlling
            } else {
                lease = nil
                mode = .heldElsewhere
            }
        } else {
            if lease != nil {
                // Our lease lapsed on the Host.
                lease = nil
                pending.removeAll()
                notice = "Control returned to the agent."
            }
            mode = .watching
        }
    }

    private func setPassiveMode(_ next: Mode) {
        lease = nil
        pending.removeAll()
        mode = next
    }

    // MARK: Control

    /// `force` takes control from another device (a person's explicit Take
    /// over); renewals never force, so they cannot steal it back.
    func takeOver(force: Bool = true) async {
        guard canTakeOver, !isChangingControl else { return }
        isChangingControl = true
        defer { isChangingControl = false }
        notice = nil
        do {
            let body = try JSONEncoder().encode(RemoteBrowserTakeoverRequest(
                sessionID: sessionID,
                leaseSeconds: Self.leaseSeconds,
                force: force ? true : nil
            ))
            let data = try await perform(
                "browserTakeover",
                RemoteControlProtocol.browserTakeoverCapability,
                [:],
                body
            )
            switch try BrowserLiveReply<RemoteBrowserTakeoverLease>.decode(data) {
            case .value(let granted):
                guard !stopped else {
                    // Closed while the request was in flight: never keep a
                    // lease nobody is looking at (it would block the agent).
                    _ = try? await perform(
                        "browserTakeoverEnd",
                        RemoteControlProtocol.browserTakeoverCapability,
                        [:],
                        Self.endBody(sessionID: sessionID, leaseID: granted.leaseID)
                    )
                    return
                }
                lease = granted
                mode = .controlling
            case .rejected(let status, let message):
                if status == 409, message.localizedCaseInsensitiveContains("no live browser") {
                    mode = .noBrowser
                } else if status == 409 {
                    mode = .heldElsewhere
                } else {
                    mode = .closed
                }
            }
        } catch {
            notice = Self.message(error)
        }
    }

    func returnControl() async {
        guard let current = lease, !isChangingControl else { return }
        isChangingControl = true
        defer { isChangingControl = false }
        lease = nil
        pending.removeAll()
        mode = .watching
        _ = try? await perform(
            "browserTakeoverEnd",
            RemoteControlProtocol.browserTakeoverCapability,
            [:],
            Self.endBody(sessionID: sessionID, leaseID: current.leaseID)
        )
    }

    private func renewIfNeeded() {
        guard let lease, mode == .controlling, !isChangingControl else { return }
        let now = Int64(Date().timeIntervalSince1970 * 1000)
        guard lease.expiresAtUnixMs - now < Self.renewWindowMs else { return }
        Task { [weak self] in await self?.takeOver(force: false) }
    }

    // MARK: Input

    /// Queue input while in control. Pointer moves and wheel ticks coalesce
    /// so a fast mouse never builds a backlog; one post is in flight at once.
    func send(_ events: [RemoteBrowserInputEvent]) {
        guard mode == .controlling, lease != nil, !events.isEmpty else { return }
        for event in events {
            Self.enqueue(event, into: &pending)
        }
        guard !flushing else { return }
        flushing = true
        Task { [weak self] in await self?.flush() }
    }

    private func flush() async {
        defer { flushing = false }
        while !pending.isEmpty, let lease, mode == .controlling {
            let batch = Array(pending.prefix(Self.maxEventsPerPost))
            pending.removeFirst(batch.count)
            do {
                let body = try RemoteBrowserLiveWire.inputBody(
                    sessionID: sessionID,
                    leaseID: lease.leaseID,
                    events: batch
                )
                let data = try await perform(
                    "browserLiveInput",
                    RemoteControlProtocol.browserTakeoverCapability,
                    [:],
                    body
                )
                if case .rejected(let status, _) = try BrowserLiveReply<BrowserLiveInputAccepted>.decode(data) {
                    self.lease = nil
                    pending.removeAll()
                    mode = status == 409 ? .watching : .closed
                    notice = "Control returned to the agent."
                }
            } catch {
                pending.removeAll()
                notice = Self.message(error)
                return
            }
        }
    }

    static func enqueue(_ event: RemoteBrowserInputEvent, into queue: inout [RemoteBrowserInputEvent]) {
        if case .pointer(.move, _, _, _, _, _, _, _) = event,
           let last = queue.last,
           case .pointer(.move, _, _, _, _, _, _, _) = last {
            queue[queue.count - 1] = event
            return
        }
        if case let .pointer(.wheel, x, y, button, clicks, dx, dy, modifiers) = event,
           let last = queue.last,
           case let .pointer(.wheel, _, _, _, _, lastDX, lastDY, lastModifiers) = last,
           lastModifiers == modifiers {
            queue[queue.count - 1] = .pointer(
                .wheel, x: x, y: y, button: button, clicks: clicks,
                dx: (lastDX ?? 0) + (dx ?? 0), dy: (lastDY ?? 0) + (dy ?? 0),
                modifiers: modifiers
            )
            return
        }
        queue.append(event)
    }

    private static func endBody(sessionID: String, leaseID: String) -> Data {
        (try? JSONEncoder().encode(RemoteBrowserTakeoverEndRequest(
            sessionID: sessionID,
            leaseID: leaseID
        ))) ?? Data()
    }

    private static func message(_ error: Error) -> String {
        (error as? RemoteHostVerbError)?.message ?? error.localizedDescription
    }
}

/// AppKit key events → the Host's typed key/text events.
enum BrowserLiveKeyMap {
    /// Named keys by macOS virtual key code (US layout independent).
    static let namedKeys: [UInt16: String] = [
        36: "Enter", 76: "Enter", 48: "Tab", 51: "Backspace", 117: "Delete",
        53: "Escape", 123: "ArrowLeft", 124: "ArrowRight", 125: "ArrowDown",
        126: "ArrowUp", 115: "Home", 119: "End", 116: "PageUp", 121: "PageDown",
    ]

    static func modifiers(_ flags: NSEvent.ModifierFlags) -> RemoteBrowserModifiers {
        var result: RemoteBrowserModifiers = []
        if flags.contains(.option) { result.insert(.alt) }
        if flags.contains(.control) { result.insert(.control) }
        if flags.contains(.command) { result.insert(.meta) }
        if flags.contains(.shift) { result.insert(.shift) }
        return result
    }

    static func events(
        keyCode: UInt16,
        characters: String?,
        charactersIgnoringModifiers: String?,
        flags: NSEvent.ModifierFlags,
        isDown: Bool
    ) -> [RemoteBrowserInputEvent] {
        let mods = modifiers(flags)
        let action: RemoteBrowserInputEvent.KeyAction = isDown ? .down : .up
        if let name = namedKeys[keyCode] {
            return [.key(action, key: name, code: name, modifiers: mods)]
        }
        // Shortcuts (⌘/⌃ + key) go as key events so the page sees e.g. ⌘A.
        if mods.contains(.meta) || mods.contains(.control) {
            guard let base = charactersIgnoringModifiers?.lowercased(),
                  base.count == 1, let scalar = base.unicodeScalars.first,
                  !CharacterSet.controlCharacters.contains(scalar)
            else { return [] }
            let code = scalar.properties.isAlphabetic ? "Key\(base.uppercased())" : ""
            return [.key(action, key: base, code: code, modifiers: mods)]
        }
        // Printable text is typed on key down; key up carries nothing.
        guard isDown, let characters else { return [] }
        let printable = String(characters.unicodeScalars.filter {
            !CharacterSet.controlCharacters.contains($0)
                && !(0xF700...0xF8FF).contains($0.value)
        }.map(Character.init))
        return printable.isEmpty ? [] : [.text(printable)]
    }
}
