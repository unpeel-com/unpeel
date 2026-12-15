import SwiftUI
import UIKit
import UnpeelShared

/// Browser Live on the phone: a live view of a Session's agent browser that
/// the person can take control of — tap to click, drag to scroll, type into
/// the page — and hand back. Frames are shown and dropped; nothing here is
/// cached or saved (they can show passwords being typed).
///
/// Watching never affects the agent. While this view holds the control lease
/// the agent's browser tools wait on the Host; leaving the view returns
/// control. The site (from the Host-reported URL) is drawn by the app outside
/// the frame, and the agent's reason is quoted as the agent's words, so a
/// page or an agent cannot pass itself off as the app.
struct BrowserLiveView: View {
    let client: RemoteMacClient
    let sessionID: String
    let sessionTitle: String
    let canTakeOver: Bool
    let canCopy: Bool
    let canDismiss: Bool
    let takesOverOnOpen: Bool
    @State private var tookOverOnOpen = false
    let onClose: () -> Void

    init(
        client: RemoteMacClient,
        sessionID: String,
        sessionTitle: String,
        canTakeOver: Bool,
        canCopy: Bool = false,
        canDismiss: Bool = false,
        takesOverOnOpen: Bool = false,
        startsWithHiddenTyping: Bool = false,
        onClose: @escaping () -> Void
    ) {
        self.client = client
        self.sessionID = sessionID
        self.sessionTitle = sessionTitle
        self.canTakeOver = canTakeOver
        self.canCopy = canCopy
        self.canDismiss = canDismiss
        self.takesOverOnOpen = takesOverOnOpen
        self.onClose = onClose
        _hideTyped = State(initialValue: startsWithHiddenTyping)
    }

    @State private var image: UIImage?
    @State private var frameSize: CGSize = .zero
    @State private var status: Status = .connecting
    @State private var lease: RemoteBrowserTakeoverLease?
    @State private var heldElsewhere = false
    /// The sheet closed: a take-over grant that arrives afterwards (the
    /// request was in flight) is handed straight back, never kept.
    @State private var gone = false
    @State private var ask: RemoteBrowserTakeoverAsk?
    /// Input waiting to go out; one request in flight keeps keys in order.
    @State private var inputQueue: [RemoteBrowserInputEvent] = []
    @State private var inputInFlight = false
    /// Typed text is masked (SecureField) — on by default when the sheet
    /// opened for an agent's takeover request, which is usually a sign-in.
    @State private var hideTyped: Bool
    @State private var site: RemoteBrowserSite?
    @Environment(\.scenePhase) private var scenePhase
    @State private var changingControl = false
    @State private var inputError: String?
    @State private var pendingScroll: CGFloat = 0
    @State private var scrollInFlight = false
    @State private var lastDragY: CGFloat?
    /// Pinch zoom of the stage (view space; the page is untouched).
    @State private var stageZoom = BrowserStageZoom()
    @State private var zoomAtGestureStart = BrowserStageZoom()
    @State private var pinching = false
    @State private var panning = false
    /// The stage's size without the keyboard: the keyboard covers the stage
    /// instead of shrinking (and refitting) it, so zoom and pan hold still.
    @State private var fullStage: CGSize = .zero
    /// Where the last tap landed (stage points), lifted above the keyboard.
    @State private var lastTapPoint: CGPoint?
    /// Long-press drag selects text with the real mouse.
    @State private var selecting = false
    @State private var lastSelectPoint: CGPoint?
    /// What the current touch turned out to be; nil between touches.
    @State private var touchMode: StageTouchMode?
    /// Fires the long press that starts a selection.
    @State private var longPressTask: Task<Void, Never>?
    @State private var lastTouchLocation: CGPoint?
    /// Where the current touch began. A cancelled touch (the keyboard
    /// appearing, a system gesture) never reports its end, so a different
    /// start point is how the next touch is recognized as new.
    @State private var touchStart: CGPoint?
    @State private var copying = false
    @State private var copyNote: String?
    /// The phone keyboard types straight into the page.
    @State private var typingFocused = false

    enum Status: Equatable {
        case connecting
        case live
        case noBrowser
        case closed
        case failed(String)
    }

    private var inControl: Bool { lease != nil }

    var body: some View {
        VStack(spacing: 0) {
            header
            if let ask, !inControl, !heldElsewhere {
                askBanner(ask)
            }
            ZStack {
                Color.black
                if let image {
                    GeometryReader { proxy in
                        let visible = proxy.size
                        let stage = stageSize(visible: visible)
                        Image(uiImage: image)
                            .resizable()
                            .interpolation(stageZoom.scale > 1.01 ? .high : .medium)
                            .aspectRatio(contentMode: .fit)
                            .frame(width: stage.width, height: stage.height)
                            .scaleEffect(stageZoom.scale)
                            .offset(stageZoom.pan)
                            .frame(width: stage.width, height: stage.height)
                            .frame(width: visible.width, height: visible.height, alignment: .top)
                            .clipped()
                            .contentShape(Rectangle())
                            .gesture(stageGestures(stage: stage, visibleHeight: visible.height))
                            .overlay(alignment: .center) {
                                if inControl {
                                    RoundedRectangle(cornerRadius: 2)
                                        .stroke(Color.orange, lineWidth: 2)
                                        .allowsHitTesting(false)
                                }
                            }
                            .overlay(alignment: .bottomTrailing) {
                                if stageZoom.scale > 1.01 {
                                    Button {
                                        withAnimation(.snappy) {
                                            stageZoom = BrowserStageZoom()
                                                .clamped(in: stage, visibleHeight: visible.height)
                                        }
                                    } label: {
                                        Image(systemName: "arrow.down.right.and.arrow.up.left")
                                            .font(.system(size: 14, weight: .semibold))
                                            .frame(width: 36, height: 36)
                                            .background(.ultraThinMaterial, in: Circle())
                                    }
                                    .accessibilityLabel("Fit page")
                                    .padding(10)
                                }
                            }
                            .onChange(of: visible, initial: true) { _, size in
                                stageResized(to: size)
                            }
                    }
                } else {
                    placeholder
                }
            }
            controls
        }
        .background(Color(uiColor: .systemBackground))
        // The app-switcher snapshot must never show the page (it can show a
        // password being typed), whether or not App Lock is on.
        .overlay {
            if scenePhase != .active {
                privacyCover
            }
        }
        .task(id: sessionID) { await pollFrames() }
        .onChange(of: ask?.requestID) { _, requestID in
            if requestID != nil { hideTyped = true }
        }
        .onDisappear {
            gone = true
            returnControlInBackground()
        }
    }

    private var privacyCover: some View {
        ZStack {
            Color(uiColor: .systemBackground)
            VStack(spacing: 10) {
                Image(systemName: "lock.fill").font(.largeTitle)
                Text("Agent browser hidden")
                    .font(.headline)
            }
            .foregroundStyle(.secondary)
        }
        .ignoresSafeArea()
        .accessibilityHidden(true)
    }

    // MARK: - Chrome

    private var header: some View {
        HStack(spacing: 10) {
            VStack(alignment: .leading, spacing: 2) {
                HStack(spacing: 4) {
                    Text(RemoteBrowserLiveCopy.headerPrefix)
                        .font(.headline)
                        .fixedSize()
                    Text("· \(sessionTitle)")
                        .font(.headline.weight(.regular))
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                }
                Text(modeLabel)
                    .font(.caption)
                    .foregroundStyle(inControl ? Color.orange : Color.secondary)
                    .lineLimit(2)
                    .fixedSize(horizontal: false, vertical: true)
                if site != nil || inControl || ask != nil {
                    PhoneBrowserSiteStrip(site: site, showsUnknownWarning: inControl || ask != nil)
                        .padding(.top, 4)
                }
            }
            Spacer(minLength: 0)
            Button {
                returnControlInBackground()
                onClose()
            } label: {
                Image(systemName: "xmark")
                    .font(.system(size: 15, weight: .semibold))
                    .frame(width: 36, height: 36)
            }
            .accessibilityLabel("Close live browser")
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 10)
    }

    /// The agent asked for a person (`browser_request_takeover`).
    private func askBanner(_ ask: RemoteBrowserTakeoverAsk) -> some View {
        HStack(alignment: .top, spacing: 10) {
            Image(systemName: "hand.raised.fill")
                .foregroundStyle(Color.orange)
                .padding(.top, 2)
            VStack(alignment: .leading, spacing: 2) {
                Text("The agent is asking you to take over")
                    .font(.subheadline.weight(.semibold))
                // The agent's own words: quoted, attributed, never a headline.
                Text("Agent says: \u{201C}\(ask.displayReason)\u{201D}")
                    .font(.subheadline)
                    .foregroundStyle(.secondary)
                    .lineLimit(3)
                    .truncationMode(.tail)
                    .fixedSize(horizontal: false, vertical: true)
            }
            Spacer(minLength: 0)
            VStack(spacing: 6) {
                if canTakeOver {
                    Button("Take over") {
                        Task { await toggleControl() }
                    }
                    .buttonStyle(.borderedProminent)
                    .tint(.orange)
                    .disabled(changingControl || status != .live)
                }
                if canDismiss {
                    Button("Dismiss") {
                        let requestID = ask.requestID
                        self.ask = nil
                        Task {
                            try? await client.dismissBrowserTakeover(
                                sessionID: sessionID, requestID: requestID
                            )
                        }
                    }
                    .buttonStyle(.bordered)
                }
            }
            .controlSize(.small)
        }
        .padding(12)
        .background(Color.orange.opacity(0.12))
    }

    private var modeLabel: String {
        switch status {
        case .connecting: return "Connecting…"
        case .noBrowser: return "No live browser"
        case .closed: return "Browser closed"
        case let .failed(message): return message
        case .live:
            if inControl { return "You're in control · close to hand back" }
            if heldElsewhere { return "Another device has control" }
            return "Watching live"
        }
    }

    @ViewBuilder
    private var placeholder: some View {
        VStack(spacing: 10) {
            switch status {
            case .connecting:
                ProgressView().tint(.white)
            case .noBrowser:
                Image(systemName: "globe").font(.largeTitle)
                Text("This agent hasn't opened a browser yet.")
            case .closed:
                Image(systemName: "globe").font(.largeTitle)
                Text("The browser closed.")
            case let .failed(message):
                Image(systemName: "exclamationmark.triangle").font(.largeTitle)
                Text(message)
            case .live:
                ProgressView().tint(.white)
            }
        }
        .foregroundStyle(.white.opacity(0.8))
        .multilineTextAlignment(.center)
        .padding()
    }

    /// A round, icon-only toolbar button (all the same size).
    private func toolbarButton(
        _ systemImage: String,
        label: String,
        action: @escaping () -> Void
    ) -> some View {
        Button(action: action) {
            Image(systemName: systemImage)
                .font(.system(size: 17, weight: .medium))
                .frame(width: 22, height: 22)
        }
        .buttonStyle(.bordered)
        .buttonBorderShape(.circle)
        .accessibilityLabel(label)
    }

    @ViewBuilder
    private var controls: some View {
        VStack(spacing: 8) {
            if inControl {
                HStack(spacing: 8) {
                    // Invisible: owns the keyboard while it is up.
                    BrowserKeyCatcher(
                        active: $typingFocused,
                        private: hideTyped,
                        onText: { send([.text($0)]) },
                        onKey: { send(RemoteBrowserInputEvent.press($0)) }
                    )
                    .frame(width: 1, height: 1)
                    .accessibilityHidden(true)
                    toolbarButton(
                        typingFocused ? "keyboard.chevron.compact.down" : "keyboard",
                        label: typingFocused ? "Hide keyboard" : "Show keyboard"
                    ) {
                        typingFocused.toggle()
                    }
                    toolbarButton("arrow.right.to.line", label: "Tab") {
                        send(RemoteBrowserInputEvent.press("Tab"))
                    }
                    if canCopy {
                        toolbarButton("doc.on.doc", label: "Copy selection") {
                            Task { await copySelection() }
                        }
                        .disabled(copying)
                    }
                    PasteButton(payloadType: String.self) { strings in
                        let text = strings.joined()
                        Task { @MainActor in
                            send(stride(from: 0, to: text.count, by: 1_024).map { offset in
                                let start = text.index(text.startIndex, offsetBy: offset)
                                let end = text.index(start, offsetBy: min(1_024, text.count - offset))
                                return RemoteBrowserInputEvent.text(String(text[start..<end]))
                            })
                        }
                    }
                    .labelStyle(.iconOnly)
                    .buttonBorderShape(.circle)
                    .tint(Color(uiColor: .systemGray))
                    // No Return button: closing the sheet hands control
                    // back to the agent (onDisappear).
                    Spacer(minLength: 0)
                }
                .controlSize(.regular)
            }
            if let copyNote {
                Text(copyNote)
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .task(id: copyNote) {
                        try? await Task.sleep(for: .seconds(3))
                        self.copyNote = nil
                    }
            }
            if let inputError {
                Text(inputError)
                    .font(.caption)
                    .foregroundStyle(.red)
            }
            if canTakeOver, !inControl {
                Button {
                    Task { await toggleControl() }
                } label: {
                    Text("Take over")
                        .font(.body.weight(.semibold))
                        .frame(maxWidth: .infinity)
                        .padding(.vertical, 6)
                }
                .buttonStyle(.borderedProminent)
                .tint(inControl ? .gray : .orange)
                .disabled(changingControl || status != .live)
            }
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 10)
    }

    // MARK: - Gestures

    /// The stage keeps its keyboard-free size; the keyboard covers its
    /// bottom instead of refitting the page.
    private func stageSize(visible: CGSize) -> CGSize {
        if fullStage.width == visible.width, fullStage.height >= visible.height {
            return fullStage
        }
        return visible
    }

    private func stageResized(to visible: CGSize) {
        if !typingFocused || fullStage.width != visible.width || visible.height > fullStage.height {
            fullStage = visible
        }
        let stage = stageSize(visible: visible)
        var zoom = stageZoom
        // The keyboard came up: lift the spot just tapped above it.
        if visible.height < stage.height - 1, let tap = lastTapPoint {
            let shown = tap.y + (zoom.pan.height - zoomAtTap(tap).pan.height)
            let target = visible.height * 0.45
            if shown > target {
                zoom.pan.height -= shown - target
            }
        }
        let clamped = zoom.clamped(in: stage, visibleHeight: visible.height)
        if clamped != stageZoom {
            withAnimation(.snappy) { stageZoom = clamped }
        }
    }

    /// The zoom state a tap was measured against (the current one: taps do
    /// not move the stage).
    private func zoomAtTap(_ point: CGPoint) -> BrowserStageZoom { stageZoom }

    /// Pinch zooms and a pan drag moves the stage, always (watching
    /// included). In control: a tap clicks (and brings up the keyboard), a
    /// long press then drag selects, an unzoomed drag scrolls the page.
    private func stageGestures(stage: CGSize, visibleHeight: CGFloat) -> some Gesture {
        let covered = visibleHeight < stage.height - 1
        let pinch = MagnifyGesture()
            .onChanged { value in
                if !pinching {
                    pinching = true
                    zoomAtGestureStart = stageZoom
                }
                stageZoom = zoomAtGestureStart.zoomed(
                    by: value.magnification,
                    around: value.startLocation,
                    in: stage,
                    visibleHeight: visibleHeight
                )
            }
            .onEnded { _ in
                pinching = false
                if stageZoom.scale < 1.05 {
                    withAnimation(.snappy) {
                        stageZoom = BrowserStageZoom(scale: 1, pan: stageZoom.pan)
                            .clamped(in: stage, visibleHeight: visibleHeight)
                    }
                }
            }
        // One touch handler decides what a touch is, instead of a tap, a
        // long press and a drag competing (SwiftUI only let the tap through
        // after the long press gave up, so quick taps were often lost):
        // still and short = click, moved past 8 points = scroll/pan, still
        // for 0.35 s = select.
        let touch = DragGesture(minimumDistance: 0)
            .onChanged { value in
                if pinching {
                    longPressTask?.cancel()
                    touchMode = .cancelled
                    return
                }
                if touchMode == nil || touchStart != value.startLocation {
                    if touchMode == .selecting {
                        // The previous touch was cancelled mid-selection.
                        selecting = false
                        if let point = lastSelectPoint {
                            send([.pointer(.up, x: point.x, y: point.y, button: "left", clicks: 1)])
                        }
                        lastSelectPoint = nil
                    }
                    touchStart = value.startLocation
                    lastDragY = nil
                    panning = false
                    touchMode = .undecided
                    longPressTask?.cancel()
                    longPressTask = Task { @MainActor in
                        try? await Task.sleep(for: .milliseconds(350))
                        guard !Task.isCancelled, touchMode == .undecided, inControl, !pinching,
                              let location = lastTouchLocation,
                              let point = pagePoint(stageZoom.unzoomed(location, in: stage), stage)
                        else { return }
                        touchMode = .selecting
                        selecting = true
                        UIImpactFeedbackGenerator(style: .medium).impactOccurred()
                        send([
                            .pointer(.move, x: point.x, y: point.y),
                            .pointer(.down, x: point.x, y: point.y, button: "left", clicks: 1),
                        ])
                        lastSelectPoint = point
                    }
                }
                lastTouchLocation = value.location
                switch touchMode {
                case .undecided:
                    if hypot(value.translation.width, value.translation.height) > 8 {
                        longPressTask?.cancel()
                        touchMode = .dragging
                        dragChanged(value, stage: stage, covered: covered, visibleHeight: visibleHeight)
                    }
                case .dragging:
                    dragChanged(value, stage: stage, covered: covered, visibleHeight: visibleHeight)
                case .selecting:
                    guard let point = pagePoint(stageZoom.unzoomed(value.location, in: stage), stage)
                    else { return }
                    if inputQueue.count < 4 {
                        send([.pointer(.move, x: point.x, y: point.y, button: "left")])
                    }
                    lastSelectPoint = point
                case .cancelled, nil:
                    break
                }
            }
            .onEnded { value in
                longPressTask?.cancel()
                defer {
                    touchMode = nil
                    touchStart = nil
                    lastTouchLocation = nil
                }
                switch touchMode {
                case .undecided:
                    // A tap: click where the finger lifted.
                    guard inControl, !pinching,
                          let point = pagePoint(stageZoom.unzoomed(value.location, in: stage), stage)
                    else { return }
                    send(RemoteBrowserInputEvent.click(x: point.x, y: point.y))
                    lastTapPoint = value.location
                    // The keyboard follows the page's focus (the input reply
                    // says what the click focused).
                case .selecting:
                    selecting = false
                    if let point = lastSelectPoint {
                        send([.pointer(.up, x: point.x, y: point.y, button: "left", clicks: 1)])
                    }
                    lastSelectPoint = nil
                case .dragging:
                    lastDragY = nil
                    panning = false
                case .cancelled, nil:
                    break
                }
            }
        return pinch.simultaneously(with: touch)
    }

    /// A drag pans a zoomed (or keyboard-covered) stage, else scrolls the
    /// page while in control.
    private func dragChanged(
        _ value: DragGesture.Value,
        stage: CGSize,
        covered: Bool,
        visibleHeight: CGFloat
    ) {
        if stageZoom.scale > 1.01 || covered {
            if !panning {
                panning = true
                zoomAtGestureStart = stageZoom
            }
            stageZoom = zoomAtGestureStart.panned(
                by: value.translation, in: stage, visibleHeight: visibleHeight
            )
            return
        }
        guard inControl else { return }
        let previous = lastDragY ?? value.startLocation.y
        lastDragY = value.location.y
        // Finger up scrolls content down; convert view points to page
        // pixels so a drag tracks the finger.
        let scale = frameSize.height > 0
            ? frameSize.height / max(fittedHeight(stage), 1)
            : 1
        pendingScroll += (previous - value.location.y) * scale
        flushScroll(anchor: pagePoint(value.location, stage))
    }

    private func copySelection() async {
        guard let lease else { return }
        copying = true
        defer { copying = false }
        do {
            let text = try await client.copyBrowserSelection(sessionID: sessionID, leaseID: lease.leaseID)
            if text.isEmpty {
                copyNote = "Nothing selected. Long-press and drag to select text."
            } else {
                UIPasteboard.general.string = text
                copyNote = "Copied \(text.count) characters."
            }
        } catch {
            copyNote = "Couldn't copy the selection."
        }
    }

    private func fittedHeight(_ viewSize: CGSize) -> CGFloat {
        guard frameSize.width > 0, frameSize.height > 0 else { return viewSize.height }
        let scale = min(viewSize.width / frameSize.width, viewSize.height / frameSize.height)
        return frameSize.height * scale
    }

    private func pagePoint(_ point: CGPoint, _ viewSize: CGSize) -> CGPoint? {
        RemoteBrowserLiveWire.pagePoint(viewPoint: point, viewSize: viewSize, frameSize: frameSize)
    }

    /// Coalesces drag deltas into one wheel event per round trip so a slow
    /// link never queues a backlog of scrolls.
    private func flushScroll(anchor: CGPoint?) {
        guard !scrollInFlight, abs(pendingScroll) >= 1, let lease else { return }
        let dy = pendingScroll
        pendingScroll = 0
        scrollInFlight = true
        let point = anchor ?? CGPoint(x: frameSize.width / 2, y: frameSize.height / 2)
        Task {
            try? await client.sendBrowserInput(
                sessionID: sessionID,
                leaseID: lease.leaseID,
                events: [.pointer(.wheel, x: point.x, y: point.y, dy: Double(dy))]
            )
            scrollInFlight = false
            if abs(pendingScroll) >= 1 { flushScroll(anchor: anchor) }
        }
    }

    // MARK: - Actions

    private func send(_ events: [RemoteBrowserInputEvent]) {
        guard lease != nil, !events.isEmpty else { return }
        inputQueue += events
        pumpInput()
    }

    /// Sends queued input one request at a time so keys never reorder.
    private func pumpInput() {
        guard !inputInFlight, !inputQueue.isEmpty, let lease else { return }
        let batch = Array(inputQueue.prefix(32))
        inputQueue.removeFirst(batch.count)
        inputInFlight = true
        Task {
            defer {
                inputInFlight = false
                pumpInput()
            }
            do {
                let focus = try await client.sendBrowserInputReportingFocus(
                    sessionID: sessionID, leaseID: lease.leaseID, events: batch
                )
                switch focus {
                case "editable", "frame": typingFocused = true
                case "none": typingFocused = false
                case nil:
                    // An older Host: a click is usually into a field.
                    if batch.contains(where: \.isRelease) { typingFocused = true }
                default: break
                }
                inputError = nil
                await renewIfNeeded()
            } catch let error as RemoteMacClientError where error.statusCode == 409 {
                self.lease = nil
                inputQueue.removeAll()
                typingFocused = false
                inputError = "Control ended. Take over again to keep going."
            } catch {
                inputError = "Couldn't send that to the browser."
            }
        }
    }

    private func toggleControl() async {
        changingControl = true
        defer { changingControl = false }
        if let lease {
            self.lease = nil
            try? await client.endBrowserTakeover(sessionID: sessionID, leaseID: lease.leaseID)
            return
        }
        do {
            let granted = try await client.beginBrowserTakeover(sessionID: sessionID, force: true)
            if gone {
                let client = client
                let sessionID = sessionID
                Task.detached {
                    try? await client.endBrowserTakeover(sessionID: sessionID, leaseID: granted.leaseID)
                }
                return
            }
            lease = granted
            heldElsewhere = false
            inputError = nil
        } catch let error as RemoteMacClientError where error.statusCode == 409 {
            heldElsewhere = error.serverMessage?.contains("another Controller") == true
            inputError = error.serverMessage ?? "Couldn't take control."
        } catch {
            inputError = "Couldn't take control."
        }
    }

    /// Renews the lease while the person is actively driving.
    private func renewIfNeeded() async {
        guard let lease else { return }
        let remainingMs = lease.expiresAtUnixMs - Int64(Date().timeIntervalSince1970 * 1_000)
        guard remainingMs < 120_000 else { return }
        if let renewed = try? await client.beginBrowserTakeover(sessionID: sessionID) {
            if gone {
                // Closed while renewing: a renewal can mint a fresh lease.
                try? await client.endBrowserTakeover(sessionID: sessionID, leaseID: renewed.leaseID)
            } else {
                self.lease = renewed
            }
        }
    }

    private func returnControlInBackground() {
        guard let lease else { return }
        self.lease = nil
        let client = client
        let sessionID = sessionID
        Task.detached {
            try? await client.endBrowserTakeover(sessionID: sessionID, leaseID: lease.leaseID)
        }
    }

    // MARK: - Frames

    private func pollFrames() async {
        var seq: UInt64 = 0
        while !Task.isCancelled {
            do {
                let started = ContinuousClock.now
                let frame = try await client.browserLiveFrame(
                    sessionID: sessionID, afterSeq: seq, waitMs: 15_000
                )
                // Always adopt the Host's seq: a restarted Host counts again
                // from zero and must not leave us waiting for a higher one.
                seq = frame.seq
                if frame.jpegData != nil {
                    // Untrusted bytes: JPEG only, header dimensions bounded
                    // before any pixels are decoded (jetsam-safe).
                    let decoded = await Task.detached(priority: .userInitiated) {
                        frame.decodedImage()
                    }.value
                    if let decoded {
                        image = UIImage(cgImage: decoded)
                        if let width = frame.width, let height = frame.height, width > 0, height > 0 {
                            frameSize = CGSize(width: width, height: height)
                        } else {
                            frameSize = CGSize(width: decoded.width, height: decoded.height)
                        }
                    }
                }
                // Adopt the reported URL; an unchanged answer without one
                // keeps the last site, a new frame without one is "unknown".
                if let url = frame.url {
                    let next = RemoteBrowserSite(urlString: url)
                    if site != next { site = next }
                } else if frame.jpegData != nil {
                    site = nil
                }
                if let mine = lease {
                    if frame.takeover?.leaseID != mine.leaseID {
                        lease = nil
                        if frame.takeover == nil { inputError = "Control ended." }
                    }
                }
                heldElsewhere = frame.takeover != nil && frame.takeover?.leaseID != lease?.leaseID
                ask = frame.takeoverRequest
                status = .live
                // Opened from the request card's Take over.
                if takesOverOnOpen, !tookOverOnOpen, canTakeOver, lease == nil {
                    tookOverOnOpen = true
                    Task { await toggleControl() }
                }
                // A Host at its long-poll cap answers at once with
                // "unchanged" (wait_ms=0): back off instead of spinning.
                if frame.unchanged == true,
                   ContinuousClock.now - started < .seconds(1) {
                    try? await Task.sleep(nanoseconds: 1_000_000_000)
                }
            } catch let error as RemoteMacClientError where error.statusCode == 409 {
                status = .noBrowser
                image = nil
                site = nil
                try? await Task.sleep(nanoseconds: 3_000_000_000)
            } catch let error as RemoteMacClientError where error.statusCode == 410 {
                status = .closed
                image = nil
                site = nil
                lease = nil
                try? await Task.sleep(nanoseconds: 3_000_000_000)
            } catch is CancellationError {
                return
            } catch {
                if image == nil { status = .failed("Can't reach the browser") }
                try? await Task.sleep(nanoseconds: 2_000_000_000)
            }
        }
    }
}

/// The site the agent's browser is on, drawn by the app outside the page's
/// pixels: host with the registrable part emphasized, a lock for https,
/// "Not secure" for http, the warning style for IP addresses, punycode hosts,
/// and host-less pages. With no URL from the Host it shows a standing reminder.
struct PhoneBrowserSiteStrip: View {
    let site: RemoteBrowserSite?
    var showsUnknownWarning = true

    var body: some View {
        if let site {
            HStack(spacing: 5) {
                Image(systemName: site.security == .secure ? "lock.fill" : "exclamationmark.triangle.fill")
                    .foregroundStyle(iconColor(site))
                if let label = site.securityLabel {
                    Text(label)
                        .font(.caption.weight(.semibold))
                        .foregroundStyle(Color.red)
                        .fixedSize()
                }
                Text(Self.hostText(site))
                    .font(.footnote.monospaced())
                    .lineLimit(1)
                    // Drop leading labels first so the deciding part stays.
                    .truncationMode(.head)
                if let note = Self.note(site) {
                    Text(note)
                        .font(.caption2.weight(.semibold))
                        .foregroundStyle(Color.orange)
                        .fixedSize()
                }
            }
            .font(.caption)
            .accessibilityElement(children: .combine)
            .accessibilityLabel(Self.accessibilityText(site))
        } else if showsUnknownWarning {
            Label {
                Text(RemoteBrowserLiveCopy.unknownSiteWarning)
                    .lineLimit(3)
                    .fixedSize(horizontal: false, vertical: true)
            } icon: {
                Image(systemName: "exclamationmark.triangle.fill")
                    .foregroundStyle(Color.orange)
            }
            .font(.caption)
        }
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

/// The stage's pinch zoom: a scale about the view's center plus a pan, both
/// in view points. Input maps back through it before the aspect-fit mapping.
struct BrowserStageZoom: Equatable {
    static let maxScale: CGFloat = 5

    var scale: CGFloat = 1
    var pan: CGSize = .zero

    /// The unzoomed view point under `point`.
    func unzoomed(_ point: CGPoint, in viewSize: CGSize) -> CGPoint {
        let center = CGPoint(x: viewSize.width / 2, y: viewSize.height / 2)
        return CGPoint(
            x: center.x + (point.x - center.x - pan.width) / scale,
            y: center.y + (point.y - center.y - pan.height) / scale
        )
    }

    /// Zoomed by `factor` from this state, keeping the content under
    /// `anchor` (a view point) under it.
    func zoomed(
        by factor: CGFloat,
        around anchor: CGPoint,
        in viewSize: CGSize,
        visibleHeight: CGFloat? = nil
    ) -> BrowserStageZoom {
        let newScale = min(max(scale * factor, 1), Self.maxScale)
        let center = CGPoint(x: viewSize.width / 2, y: viewSize.height / 2)
        let content = unzoomed(anchor, in: viewSize)
        let pan = CGSize(
            width: anchor.x - center.x - (content.x - center.x) * newScale,
            height: anchor.y - center.y - (content.y - center.y) * newScale
        )
        return BrowserStageZoom(scale: newScale, pan: pan)
            .clamped(in: viewSize, visibleHeight: visibleHeight)
    }

    /// Panned by `translation` from this state.
    func panned(
        by translation: CGSize,
        in viewSize: CGSize,
        visibleHeight: CGFloat? = nil
    ) -> BrowserStageZoom {
        BrowserStageZoom(
            scale: scale,
            pan: CGSize(width: pan.width + translation.width, height: pan.height + translation.height)
        ).clamped(in: viewSize, visibleHeight: visibleHeight)
    }

    /// Never pans the content off the stage. With the keyboard covering the
    /// stage's bottom (`visibleHeight` shorter than the stage), the content
    /// may move up far enough to bring its bottom into view.
    func clamped(in viewSize: CGSize, visibleHeight: CGFloat? = nil) -> BrowserStageZoom {
        let maxX = viewSize.width * (scale - 1) / 2
        let maxY = viewSize.height * (scale - 1) / 2
        let visible = min(visibleHeight ?? viewSize.height, viewSize.height)
        let minY = visible - viewSize.height / 2 * (1 + scale)
        return BrowserStageZoom(
            scale: scale,
            pan: CGSize(
                width: min(max(pan.width, -maxX), maxX),
                height: min(max(pan.height, minY), maxY)
            )
        )
    }
}

/// A hidden view that owns the phone keyboard and forwards each key to the
/// page as it is typed: text as text, Delete as Backspace, Return as Enter.
/// Private mode turns off predictions so the keyboard never learns what
/// was typed (a password, say).
struct BrowserKeyCatcher: UIViewRepresentable {
    @Binding var active: Bool
    var `private`: Bool
    var onText: (String) -> Void
    var onKey: (String) -> Void

    func makeUIView(context: Context) -> KeyCatcherView {
        KeyCatcherView()
    }

    func updateUIView(_ view: KeyCatcherView, context: Context) {
        view.onText = onText
        view.onKey = onKey
        view.onResign = { if active { active = false } }
        if view.isSecureTextEntry != `private` {
            view.isSecureTextEntry = `private`
            if view.isFirstResponder { view.reloadInputViews() }
        }
        if active, !view.isFirstResponder {
            DispatchQueue.main.async { _ = view.becomeFirstResponder() }
        } else if !active, view.isFirstResponder {
            DispatchQueue.main.async { _ = view.resignFirstResponder() }
        }
    }

    final class KeyCatcherView: UIView, UIKeyInput {
        var onText: (String) -> Void = { _ in }
        var onKey: (String) -> Void = { _ in }
        var onResign: () -> Void = {}

        var autocorrectionType: UITextAutocorrectionType = .no
        var autocapitalizationType: UITextAutocapitalizationType = .none
        var spellCheckingType: UITextSpellCheckingType = .no
        var smartQuotesType: UITextSmartQuotesType = .no
        var smartDashesType: UITextSmartDashesType = .no
        var smartInsertDeleteType: UITextSmartInsertDeleteType = .no
        var inlinePredictionType: UITextInlinePredictionType = .no
        var keyboardType: UIKeyboardType = .default
        var returnKeyType: UIReturnKeyType = .default
        var isSecureTextEntry = false

        override var canBecomeFirstResponder: Bool { true }
        // Always "has text" so Delete reaches the page even with nothing
        // typed on the phone.
        var hasText: Bool { true }

        func insertText(_ text: String) {
            if text == "\n" {
                onKey("Enter")
            } else {
                onText(text)
            }
        }

        func deleteBackward() { onKey("Backspace") }

        override func resignFirstResponder() -> Bool {
            let resigned = super.resignFirstResponder()
            if resigned { onResign() }
            return resigned
        }
    }
}

private extension RemoteBrowserInputEvent {
    /// A mouse press (part of a click).
    var isRelease: Bool {
        if case .pointer(.up, _, _, _, _, _, _, _) = self { return true }
        return false
    }
}

/// What a touch on the live browser stage turned out to be.
enum StageTouchMode: Equatable {
    case undecided, dragging, selecting, cancelled
}
