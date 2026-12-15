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
    let onClose: () -> Void

    init(
        client: RemoteMacClient,
        sessionID: String,
        sessionTitle: String,
        canTakeOver: Bool,
        startsWithHiddenTyping: Bool = false,
        onClose: @escaping () -> Void
    ) {
        self.client = client
        self.sessionID = sessionID
        self.sessionTitle = sessionTitle
        self.canTakeOver = canTakeOver
        self.onClose = onClose
        _hideTyped = State(initialValue: startsWithHiddenTyping)
    }

    @State private var image: UIImage?
    @State private var frameSize: CGSize = .zero
    @State private var status: Status = .connecting
    @State private var lease: RemoteBrowserTakeoverLease?
    @State private var heldElsewhere = false
    @State private var ask: RemoteBrowserTakeoverAsk?
    @State private var typed = ""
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
    @FocusState private var typingFocused: Bool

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
                        Image(uiImage: image)
                            .resizable()
                            .interpolation(.medium)
                            .aspectRatio(contentMode: .fit)
                            .frame(width: proxy.size.width, height: proxy.size.height)
                            .contentShape(Rectangle())
                            .gesture(controlGestures(in: proxy.size), including: inControl ? .all : .none)
                            .overlay(alignment: .center) {
                                if inControl {
                                    RoundedRectangle(cornerRadius: 2)
                                        .stroke(Color.orange, lineWidth: 2)
                                        .allowsHitTesting(false)
                                }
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
        .onDisappear { returnControlInBackground() }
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
            if canTakeOver {
                Button("Take over") {
                    Task { await toggleControl() }
                }
                .buttonStyle(.borderedProminent)
                .tint(.orange)
                .disabled(changingControl || status != .live)
            }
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
            if inControl { return RemoteBrowserLiveCopy.inControlShort }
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

    @ViewBuilder
    private var controls: some View {
        VStack(spacing: 8) {
            if inControl {
                HStack(spacing: 8) {
                    Group {
                        if hideTyped {
                            SecureField("Type into the page", text: $typed)
                        } else {
                            TextField("Type into the page", text: $typed)
                        }
                    }
                    .textFieldStyle(.roundedBorder)
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                    .focused($typingFocused)
                    .submitLabel(.go)
                    .onSubmit { sendTyped(thenEnter: true) }
                    Button {
                        let wasFocused = typingFocused
                        hideTyped.toggle()
                        if wasFocused { typingFocused = true }
                    } label: {
                        Image(systemName: hideTyped ? "eye" : "eye.slash")
                            .font(.title3)
                    }
                    .accessibilityLabel(hideTyped ? "Show typed text" : "Hide typed text")
                    Button { sendTyped(thenEnter: false) } label: {
                        Image(systemName: "arrow.up.circle.fill").font(.title2)
                    }
                    .disabled(typed.isEmpty)
                    .accessibilityLabel("Type text")
                    Button { send(RemoteBrowserInputEvent.press("Backspace")) } label: {
                        Image(systemName: "delete.left").font(.title3)
                    }
                    .accessibilityLabel("Backspace")
                    Button { send(RemoteBrowserInputEvent.press("Enter")) } label: {
                        Image(systemName: "return").font(.title3)
                    }
                    .accessibilityLabel("Enter")
                }
            }
            if let inputError {
                Text(inputError)
                    .font(.caption)
                    .foregroundStyle(.red)
            }
            if canTakeOver {
                Button {
                    Task { await toggleControl() }
                } label: {
                    Text(inControl ? "Return control" : "Take over")
                        .font(.body.weight(.semibold))
                        .frame(maxWidth: .infinity)
                        .padding(.vertical, 6)
                }
                .buttonStyle(.borderedProminent)
                .tint(inControl ? .gray : .orange)
                .disabled(changingControl || status != .live || (heldElsewhere && !inControl))
            }
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 10)
    }

    // MARK: - Gestures (only while in control)

    private func controlGestures(in viewSize: CGSize) -> some Gesture {
        let tap = SpatialTapGesture()
            .onEnded { value in
                guard let point = pagePoint(value.location, viewSize) else { return }
                typingFocused = false
                send(RemoteBrowserInputEvent.click(x: point.x, y: point.y))
            }
        let drag = DragGesture(minimumDistance: 8)
            .onChanged { value in
                let previous = lastDragY ?? value.startLocation.y
                lastDragY = value.location.y
                // Finger up scrolls content down; convert view points to page
                // pixels so a drag tracks the finger.
                let scale = frameSize.height > 0
                    ? frameSize.height / max(fittedHeight(viewSize), 1)
                    : 1
                pendingScroll += (previous - value.location.y) * scale
                flushScroll(anchor: pagePoint(value.location, viewSize))
            }
            .onEnded { _ in lastDragY = nil }
        return tap.exclusively(before: drag)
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

    private func sendTyped(thenEnter: Bool) {
        let text = typed
        guard !text.isEmpty || thenEnter else { return }
        typed = ""
        var events: [RemoteBrowserInputEvent] = text.isEmpty ? [] : [.text(text)]
        if thenEnter { events += RemoteBrowserInputEvent.press("Enter") }
        send(events)
    }

    private func send(_ events: [RemoteBrowserInputEvent]) {
        guard let lease, !events.isEmpty else { return }
        Task {
            do {
                try await client.sendBrowserInput(
                    sessionID: sessionID, leaseID: lease.leaseID, events: events
                )
                inputError = nil
                await renewIfNeeded()
            } catch let error as RemoteMacClientError where error.statusCode == 409 {
                self.lease = nil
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
            lease = try await client.beginBrowserTakeover(sessionID: sessionID)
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
            self.lease = renewed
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
