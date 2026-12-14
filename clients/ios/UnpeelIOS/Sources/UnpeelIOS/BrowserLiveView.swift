import SwiftUI
import UIKit
import UnpeelShared

/// Browser Live on the phone: a live view of a Session's agent browser that
/// the person can take control of — tap to click, drag to scroll, type into
/// the page — and hand back. Frames are shown and dropped; nothing here is
/// cached or saved (they can show passwords being typed).
///
/// Watching never affects the agent. While this view holds the control lease
/// the agent's browser actions are refused on the Host; leaving the view
/// returns control.
struct BrowserLiveView: View {
    let client: RemoteMacClient
    let sessionID: String
    let sessionTitle: String
    let canTakeOver: Bool
    let onClose: () -> Void

    @State private var image: UIImage?
    @State private var frameSize: CGSize = .zero
    @State private var status: Status = .connecting
    @State private var lease: RemoteBrowserTakeoverLease?
    @State private var heldElsewhere = false
    @State private var ask: RemoteBrowserTakeoverAsk?
    @State private var typed = ""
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
        .task(id: sessionID) { await pollFrames() }
        .onDisappear { returnControlInBackground() }
    }

    // MARK: - Chrome

    private var header: some View {
        HStack(spacing: 10) {
            VStack(alignment: .leading, spacing: 2) {
                Text(sessionTitle)
                    .font(.headline)
                    .lineLimit(1)
                Text(modeLabel)
                    .font(.caption)
                    .foregroundStyle(inControl ? Color.orange : Color.secondary)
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
                Text("The agent needs you")
                    .font(.subheadline.weight(.semibold))
                Text(ask.reason)
                    .font(.subheadline)
                    .foregroundStyle(.secondary)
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
            if inControl { return "You have control — the agent is paused" }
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
                    TextField("Type into the page", text: $typed)
                        .textFieldStyle(.roundedBorder)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                        .focused($typingFocused)
                        .submitLabel(.go)
                        .onSubmit { sendTyped(thenEnter: true) }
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
                let frame = try await client.browserLiveFrame(
                    sessionID: sessionID, afterSeq: seq, waitMs: 15_000
                )
                // Always adopt the Host's seq: a restarted Host counts again
                // from zero and must not leave us waiting for a higher one.
                seq = frame.seq
                if let data = frame.jpegData {
                    let decoded = await Task.detached(priority: .userInitiated) {
                        UIImage(data: data)?.preparingForDisplay()
                    }.value
                    if let decoded {
                        image = decoded
                        if let width = frame.width, let height = frame.height, width > 0, height > 0 {
                            frameSize = CGSize(width: width, height: height)
                        } else {
                            frameSize = decoded.size
                        }
                    }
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
            } catch let error as RemoteMacClientError where error.statusCode == 409 {
                status = .noBrowser
                image = nil
                try? await Task.sleep(nanoseconds: 3_000_000_000)
            } catch let error as RemoteMacClientError where error.statusCode == 410 {
                status = .closed
                image = nil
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
