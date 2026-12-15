//
//  BrowserLiveSheet.swift
//  UnpeelNative
//
//  The Mac's Browser Live view: the agent's browser, aspect-fit, with Take
//  over / Return control. While in control the stage forwards clicks, drags,
//  scrolling, and typing to the Host; otherwise it only watches. Closing the
//  sheet always returns control.
//

import AppKit
import SwiftUI
import UnpeelShared

struct BrowserLiveSheet: View {
    let target: BrowserLiveTarget
    let onClose: () -> Void
    /// The Host lets a person decline the agent's request.
    let canDismiss: Bool
    /// Shows the agent's request for a value (a two-factor code) here too.
    let store: UnpeelStore?
    @StateObject private var model: BrowserLiveModel

    init(
        target: BrowserLiveTarget,
        runtime: RemoteHostRuntime,
        store: UnpeelStore? = nil,
        onClose: @escaping () -> Void
    ) {
        self.target = target
        self.store = store
        self.onClose = onClose
        self.canDismiss = runtime.supportsHostOperation(
            RemoteControlProtocol.browserTakeoverDismissCapability
        )
        _model = StateObject(wrappedValue: BrowserLiveModel(target: target, runtime: runtime))
    }

    var body: some View {
        VStack(spacing: 0) {
            header
            // The site, outside the frame the page draws: a page can paint
            // anything inside its own pixels, never here.
            if model.site != nil || model.isControlling || model.ask != nil {
                BrowserSiteStrip(
                    site: model.site,
                    showsUnknownWarning: model.isControlling || model.ask != nil
                )
                .padding(.horizontal, 14)
                .padding(.bottom, 8)
            }
            Divider()
            if let ask = model.ask, model.mode == .watching {
                askBanner(ask)
                Divider()
            }
            if let store {
                BrowserInputSheetRow(store: store, sessionID: target.sessionID)
            }
            stage
        }
        .frame(minWidth: 720, idealWidth: 1040, minHeight: 520, idealHeight: 720)
        .onAppear {
            model.start()
            if target.startInControl, model.canTakeOver {
                Task { await model.takeOver() }
            }
        }
        .onDisappear { model.stop() }
    }

    /// The agent asked for a person (`browser_request_takeover`).
    private func askBanner(_ ask: RemoteBrowserTakeoverAsk) -> some View {
        HStack(alignment: .firstTextBaseline, spacing: 10) {
            Image(systemName: "hand.raised.fill")
                .foregroundStyle(Color.orange)
            VStack(alignment: .leading, spacing: 2) {
                Text("The agent is asking you to take over")
                    .font(.subheadline.weight(.semibold))
                BrowserAgentQuote(reason: ask.displayReason)
            }
            Spacer(minLength: 0)
            if canDismiss {
                Button("Dismiss") {
                    Task { await model.dismissRequest() }
                }
                .help("Tell the agent you won't take over")
            }
            if model.canTakeOver {
                Button("Take over") {
                    Task { await model.takeOver() }
                }
                .disabled(model.isChangingControl)
            }
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 10)
        .background(Color.orange.opacity(0.10))
    }

    private var header: some View {
        HStack(spacing: 10) {
            VStack(alignment: .leading, spacing: 2) {
                HStack(spacing: 4) {
                    Text(RemoteBrowserLiveCopy.headerPrefix)
                        .font(.headline)
                    Text("· \(target.title)")
                        .font(.headline.weight(.regular))
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                        .truncationMode(.tail)
                }
                Text(statusText)
                    .font(.caption)
                    .foregroundStyle(model.isControlling ? Color.orange : Color.secondary)
                    .lineLimit(2)
                    .fixedSize(horizontal: false, vertical: true)
            }
            Spacer()
            if let notice = model.notice {
                Text(notice)
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
            }
            if model.canTakeOver {
                if model.isControlling {
                    Button("Return control") {
                        Task { await model.returnControl() }
                    }
                    .disabled(model.isChangingControl)
                } else {
                    Button(model.mode == .heldElsewhere ? "Take over here" : "Take over") {
                        Task { await model.takeOver() }
                    }
                    .disabled(
                        model.isChangingControl
                            || (model.mode != .watching && model.mode != .heldElsewhere)
                    )
                    .help("Control the page yourself. The agent's browser tools wait until you return control.")
                }
            }
            if model.isControlling {
                // Escape belongs to the page while in control.
                Button("Close") { close() }
            } else {
                Button("Close") { close() }
                    .keyboardShortcut(.cancelAction)
            }
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 10)
    }

    private var stage: some View {
        ZStack {
            Color.black
            BrowserLiveStage(
                image: model.image,
                frameSize: model.frameSize,
                isControlling: model.isControlling,
                onEvents: { model.send($0) },
                onClose: { close() }
            )
            if model.image == nil {
                Text(placeholderText)
                    .font(.callout)
                    .foregroundStyle(.white.opacity(0.7))
                    .multilineTextAlignment(.center)
                    .padding()
                    .allowsHitTesting(false)
            }
        }
    }

    private var statusText: String {
        switch model.mode {
        case .connecting: return "Connecting…"
        case .watching: return "Watching live"
        case .controlling: return RemoteBrowserLiveCopy.inControl
        case .heldElsewhere: return "Another device has control"
        case .noBrowser: return "No browser open"
        case .closed: return "The browser closed"
        case .failed(let message): return message
        }
    }

    private var placeholderText: String {
        switch model.mode {
        case .noBrowser:
            return "This agent has no browser open yet.\nIt appears here when the agent opens a page."
        case .closed:
            return "The browser closed."
        case .failed(let message):
            return message
        default:
            return "Waiting for the browser…"
        }
    }

    private func close() {
        model.stop()
        onClose()
    }
}

/// The site the agent's browser is on, drawn by the app outside the page's
/// pixels: the host (registrable part emphasized) with a lock for https,
/// "Not secure" for http, and the warning style for IP addresses, punycode
/// hosts, and host-less pages. With no URL from the Host (older Hosts) it
/// shows a standing reminder instead, when asked to.
struct BrowserSiteStrip: View {
    let site: RemoteBrowserSite?
    var showsUnknownWarning = true
    var compact = false

    var body: some View {
        if let site {
            known(site)
        } else if showsUnknownWarning {
            Label {
                Text(RemoteBrowserLiveCopy.unknownSiteWarning)
                    .lineLimit(compact ? 3 : 2)
                    .fixedSize(horizontal: false, vertical: true)
            } icon: {
                Image(systemName: "exclamationmark.triangle.fill")
                    .foregroundStyle(Color.orange)
            }
            .font(compact ? .caption : .callout)
            .frame(maxWidth: .infinity, alignment: .leading)
        }
    }

    private func known(_ site: RemoteBrowserSite) -> some View {
        HStack(spacing: 6) {
            Image(systemName: site.security == .secure ? "lock.fill" : "exclamationmark.triangle.fill")
                .foregroundStyle(iconColor(site))
                .font(compact ? .caption : .callout)
            if let label = site.securityLabel {
                Text(label)
                    .font((compact ? Font.caption : Font.callout).weight(.semibold))
                    .foregroundStyle(Color.red)
                    .fixedSize()
            }
            Text(Self.hostText(site))
                .font(compact ? .caption.monospaced() : .callout.monospaced())
                .lineLimit(1)
                // Long hosts lose their *leading* labels, so the part that
                // decides whose site this is stays visible.
                .truncationMode(.head)
                .textSelection(.enabled)
            if !compact, let note = Self.note(site) {
                Text(note)
                    .font(.caption.weight(.semibold))
                    .foregroundStyle(Color.orange)
                    .fixedSize()
            }
            Spacer(minLength: 0)
        }
        .accessibilityElement(children: .combine)
        .accessibilityLabel(Self.accessibilityText(site))
        .help(Self.accessibilityText(site))
    }

    private func iconColor(_ site: RemoteBrowserSite) -> Color {
        switch site.security {
        case .notSecure: return .red
        case .other: return .orange
        case .secure: return site.isWarning ? .orange : .secondary
        }
    }

    static func hostText(_ site: RemoteBrowserSite) -> AttributedString {
        guard !site.host.isEmpty else {
            var whole = AttributedString(site.displayHost)
            whole.foregroundColor = .orange
            return whole
        }
        var prefix = AttributedString(site.hostPrefix)
        prefix.foregroundColor = .secondary
        var registrable = AttributedString(site.registrableDomain)
        registrable.foregroundColor = site.isWarning ? .orange : .primary
        registrable.inlinePresentationIntent = .stronglyEmphasized
        return prefix + registrable
    }

    static func note(_ site: RemoteBrowserSite) -> String? {
        if site.isIPAddress { return "IP address" }
        if site.isInternationalized { return "Internationalized address" }
        return nil
    }

    static func accessibilityText(_ site: RemoteBrowserSite) -> String {
        var parts = ["Site: \(site.displayHost)"]
        if let label = site.securityLabel { parts.append(label) }
        if let note = note(site) { parts.append(note) }
        return parts.joined(separator: ", ")
    }
}

/// The agent's own words (the takeover reason), quoted and attributed —
/// never styled as the app's headline. Sanitized by the caller.
struct BrowserAgentQuote: View {
    let reason: String

    var body: some View {
        Text("Agent says: \u{201C}\(reason)\u{201D}")
            .font(.subheadline)
            .foregroundStyle(.secondary)
            .lineLimit(3)
            .truncationMode(.tail)
            .fixedSize(horizontal: false, vertical: true)
    }
}

/// The frame plus input capture. AppKit so mouse/scroll/keyboard reach us
/// with click counts, precise deltas, and modifiers.
private struct BrowserLiveStage: NSViewRepresentable {
    let image: NSImage?
    let frameSize: CGSize
    let isControlling: Bool
    let onEvents: ([RemoteBrowserInputEvent]) -> Void
    let onClose: () -> Void

    func makeNSView(context: Context) -> BrowserLiveStageView {
        BrowserLiveStageView()
    }

    func updateNSView(_ view: BrowserLiveStageView, context: Context) {
        view.onEvents = onEvents
        view.onClose = onClose
        view.frameSize = frameSize
        if view.image !== image {
            view.image = image
            view.needsDisplay = true
        }
        if view.isControlling != isControlling {
            view.isControlling = isControlling
            if isControlling {
                view.window?.makeFirstResponder(view)
            }
            view.window?.invalidateCursorRects(for: view)
        }
    }
}

final class BrowserLiveStageView: NSView {
    var image: NSImage?
    var frameSize: CGSize = .zero
    var isControlling = false
    var onEvents: ([RemoteBrowserInputEvent]) -> Void = { _ in }
    var onClose: () -> Void = {}
    private var trackingArea: NSTrackingArea?

    override var isFlipped: Bool { true }
    override var acceptsFirstResponder: Bool { isControlling }
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }

    override func draw(_ dirtyRect: NSRect) {
        NSColor.black.setFill()
        bounds.fill()
        guard let image, frameSize.width > 0, frameSize.height > 0 else { return }
        image.draw(
            in: Self.fittedRect(frameSize: frameSize, in: bounds.size),
            from: .zero,
            operation: .copy,
            fraction: 1,
            respectFlipped: true,
            hints: [.interpolation: NSImageInterpolation.high]
        )
    }

    static func fittedRect(frameSize: CGSize, in viewSize: CGSize) -> CGRect {
        guard frameSize.width > 0, frameSize.height > 0 else { return .zero }
        let scale = min(viewSize.width / frameSize.width, viewSize.height / frameSize.height)
        let size = CGSize(width: frameSize.width * scale, height: frameSize.height * scale)
        return CGRect(
            x: (viewSize.width - size.width) / 2,
            y: (viewSize.height - size.height) / 2,
            width: size.width,
            height: size.height
        )
    }

    override func updateTrackingAreas() {
        super.updateTrackingAreas()
        if let trackingArea { removeTrackingArea(trackingArea) }
        let area = NSTrackingArea(
            rect: bounds,
            options: [.mouseMoved, .activeInKeyWindow, .inVisibleRect],
            owner: self
        )
        addTrackingArea(area)
        trackingArea = area
    }

    override func resetCursorRects() {
        if isControlling { addCursorRect(bounds, cursor: .pointingHand) }
    }

    // MARK: Pointer

    private func pagePoint(_ event: NSEvent) -> CGPoint? {
        RemoteBrowserLiveWire.pagePoint(
            viewPoint: convert(event.locationInWindow, from: nil),
            viewSize: bounds.size,
            frameSize: frameSize
        )
    }

    private func pointer(
        _ action: RemoteBrowserInputEvent.PointerAction,
        _ event: NSEvent,
        button: String? = nil
    ) {
        guard isControlling, let point = pagePoint(event) else { return }
        let mods = BrowserLiveKeyMap.modifiers(event.modifierFlags)
        var events: [RemoteBrowserInputEvent] = []
        if action == .down {
            events.append(.pointer(.move, x: point.x, y: point.y, modifiers: mods))
        }
        let clicks = (action == .down || action == .up) ? max(1, event.clickCount) : nil
        events.append(.pointer(
            action, x: point.x, y: point.y, button: button, clicks: clicks, modifiers: mods
        ))
        onEvents(events)
    }

    override func mouseDown(with event: NSEvent) {
        if isControlling { window?.makeFirstResponder(self) }
        pointer(.down, event, button: "left")
    }
    override func mouseUp(with event: NSEvent) { pointer(.up, event, button: "left") }
    override func mouseDragged(with event: NSEvent) { pointer(.move, event, button: "left") }
    override func mouseMoved(with event: NSEvent) { pointer(.move, event) }
    override func rightMouseDown(with event: NSEvent) { pointer(.down, event, button: "right") }
    override func rightMouseUp(with event: NSEvent) { pointer(.up, event, button: "right") }

    override func scrollWheel(with event: NSEvent) {
        guard isControlling, let point = pagePoint(event) else { return }
        let fitted = Self.fittedRect(frameSize: frameSize, in: bounds.size)
        let scale = fitted.width > 0 ? frameSize.width / fitted.width : 1
        let lineStep: CGFloat = event.hasPreciseScrollingDeltas ? 1 : 40
        let dx = -event.scrollingDeltaX * lineStep * scale
        let dy = -event.scrollingDeltaY * lineStep * scale
        guard dx != 0 || dy != 0 else { return }
        onEvents([.pointer(
            .wheel, x: point.x, y: point.y, dx: Double(dx), dy: Double(dy),
            modifiers: BrowserLiveKeyMap.modifiers(event.modifierFlags)
        )])
    }

    // MARK: Keyboard

    override func performKeyEquivalent(with event: NSEvent) -> Bool {
        guard isControlling, window?.firstResponder === self,
              !event.modifierFlags.intersection([.command, .control]).isEmpty
        else {
            return super.performKeyEquivalent(with: event)
        }
        let base = event.charactersIgnoringModifiers?.lowercased()
        if event.modifierFlags.contains(.command) {
            switch base {
            case "q": return false
            case "w":
                onClose()
                return true
            case "v":
                if let text = NSPasteboard.general.string(forType: .string), !text.isEmpty {
                    onEvents([.text(String(text.prefix(2048)))])
                }
                return true
            default:
                break
            }
        }
        // AppKit rarely delivers keyUp for a ⌘ chord, so send both edges.
        let events = [true, false].flatMap { isDown in
            BrowserLiveKeyMap.events(
                keyCode: event.keyCode,
                characters: event.characters,
                charactersIgnoringModifiers: event.charactersIgnoringModifiers,
                flags: event.modifierFlags,
                isDown: isDown
            )
        }
        onEvents(events)
        return true
    }

    override func keyDown(with event: NSEvent) {
        guard isControlling else { return super.keyDown(with: event) }
        onEvents(BrowserLiveKeyMap.events(
            keyCode: event.keyCode,
            characters: event.characters,
            charactersIgnoringModifiers: event.charactersIgnoringModifiers,
            flags: event.modifierFlags,
            isDown: true
        ))
    }

    override func keyUp(with event: NSEvent) {
        guard isControlling else { return super.keyUp(with: event) }
        onEvents(BrowserLiveKeyMap.events(
            keyCode: event.keyCode,
            characters: event.characters,
            charactersIgnoringModifiers: event.charactersIgnoringModifiers,
            flags: event.modifierFlags,
            isDown: false
        ))
    }
}
