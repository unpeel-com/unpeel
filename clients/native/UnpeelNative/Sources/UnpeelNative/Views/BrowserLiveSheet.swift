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
    @StateObject private var model: BrowserLiveModel

    init(target: BrowserLiveTarget, runtime: RemoteHostRuntime, onClose: @escaping () -> Void) {
        self.target = target
        self.onClose = onClose
        _model = StateObject(wrappedValue: BrowserLiveModel(target: target, runtime: runtime))
    }

    var body: some View {
        VStack(spacing: 0) {
            header
            Divider()
            if let ask = model.ask, model.mode == .watching {
                askBanner(ask)
                Divider()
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
                Text("The agent needs you")
                    .font(.subheadline.weight(.semibold))
                Text(ask.reason)
                    .font(.subheadline)
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
            }
            Spacer(minLength: 0)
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
                Text(target.title)
                    .font(.headline)
                    .lineLimit(1)
                Text(statusText)
                    .font(.caption)
                    .foregroundStyle(model.isControlling ? Color.orange : Color.secondary)
                    .lineLimit(1)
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
                    Button("Take over") {
                        Task { await model.takeOver() }
                    }
                    .disabled(model.isChangingControl || model.mode != .watching)
                    .help("Pause the agent's browser actions and control the page yourself")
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
        case .controlling: return "You have control — the agent's browser actions are paused"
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
