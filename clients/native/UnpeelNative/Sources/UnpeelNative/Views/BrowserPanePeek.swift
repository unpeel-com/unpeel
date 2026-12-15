//
//  BrowserPanePeek.swift
//  UnpeelNative
//
//  The pane-header browser button and its top-right card: a live thumbnail of the
//  Session's agent browser, the agent's "please take over" reason when it
//  asked, and Take over / Open browser. The button carries an orange dot
//  while the agent is asking. The thumbnail asks the Host for compact frames
//  and only polls while the card is open; frames are never kept.
//

import AppKit
import SwiftUI
import UnpeelShared

struct BrowserPaneButton: View {
    /// Not observed: the parent pane already re-renders on store changes;
    /// the button only reads the store when acted on.
    let store: UnpeelStore
    let sessionID: String
    /// The agent's pending takeover request, if any.
    let askReason: String?
    @State private var hovering = false

    var body: some View {
        let isOpen = store.browserPeekSessionID == sessionID
        Button {
            withAnimation(.easeOut(duration: 0.12)) { store.toggleBrowserPeek(sessionID) }
        } label: {
            ChromeIconView(icon: .browserWindow, size: 14)
                .foregroundStyle(
                    hovering || isOpen ? Theme.foreground : Theme.foreground.opacity(0.75)
                )
                .frame(width: 26, height: Theme.sessionRowHeight)
                .overlay(alignment: .topTrailing) {
                    if askReason != nil {
                        Circle()
                            .fill(Color.orange)
                            .frame(width: 7, height: 7)
                            .offset(x: -4, y: 5)
                    }
                }
                .background {
                    RoundedRectangle(cornerRadius: 7, style: .continuous)
                        .fill(hovering || isOpen ? Theme.hoverRow : .clear)
                }
                .contentShape(RoundedRectangle(cornerRadius: 7, style: .continuous))
        }
        .buttonStyle(.plain)
        .focusable(false)
        .onHover { hovering = $0 }
        .help(askReason == nil ? "Agent browser" : "The agent needs you in its browser")
        .accessibilityLabel(askReason == nil ? "Agent browser" : "Agent browser, needs you")
    }
}

/// The small top-right browser card in a pane.
struct BrowserPeekCard: View {
    let store: UnpeelStore
    let sessionID: String
    let askReason: String?

    var body: some View {
        BrowserPeekView(
            sessionID: sessionID,
            askReason: askReason,
            canTakeOver: store.canTakeOverBrowsers,
            runtime: store.remoteHostRuntime,
            onTakeOver: {
                store.browserPeekSessionID = nil
                store.openBrowserLive(sessionID, takeOver: true)
            },
            onOpen: {
                store.browserPeekSessionID = nil
                store.openBrowserLive(sessionID)
            },
            onDismiss: store.canDismissBrowserRequests && askReason != nil ? {
                withAnimation(.easeOut(duration: 0.12)) { store.browserPeekSessionID = nil }
                store.dismissBrowserTakeoverRequest(sessionID)
            } : nil,
            onClose: {
                withAnimation(.easeOut(duration: 0.12)) { store.browserPeekSessionID = nil }
            }
        )
        // One model per Session: switching Sessions restarts the thumbnail.
        .id(sessionID)
    }
}

private struct BrowserPeekView: View {
    let askReason: String?
    let canTakeOver: Bool
    let onTakeOver: () -> Void
    let onOpen: () -> Void
    /// Decline the agent's request (only while it is asking).
    let onDismiss: (() -> Void)?
    let onClose: () -> Void
    @StateObject private var model: BrowserLiveModel

    init(
        sessionID: String,
        askReason: String?,
        canTakeOver: Bool,
        runtime: RemoteHostRuntime,
        onTakeOver: @escaping () -> Void,
        onOpen: @escaping () -> Void,
        onDismiss: (() -> Void)? = nil,
        onClose: @escaping () -> Void
    ) {
        self.askReason = askReason
        self.canTakeOver = canTakeOver
        self.onTakeOver = onTakeOver
        self.onOpen = onOpen
        self.onDismiss = onDismiss
        self.onClose = onClose
        // Watch-only and compact: the thumbnail never takes control.
        _model = StateObject(wrappedValue: BrowserLiveModel(
            sessionID: sessionID,
            canTakeOver: false,
            profile: "compact",
            runtime: runtime
        ))
    }

    static let thumbnailSize = CGSize(width: 288, height: 180)

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack(spacing: 6) {
                ChromeIconView(icon: .browserWindow, size: 13)
                    .foregroundStyle(Theme.mutedForeground)
                Text("Agent browser")
                    .font(.subheadline.weight(.semibold))
                Spacer(minLength: 0)
                Button(action: onClose) {
                    Image(systemName: "xmark")
                        .font(.system(size: 10, weight: .semibold))
                        .foregroundStyle(Theme.mutedForeground)
                        .frame(width: 18, height: 18)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .focusable(false)
                .help("Close")
            }
            if model.site != nil || askReason != nil {
                BrowserSiteStrip(site: model.site, showsUnknownWarning: askReason != nil, compact: true)
            }
            if let askReason {
                HStack(alignment: .firstTextBaseline, spacing: 8) {
                    Image(systemName: "hand.raised.fill")
                        .foregroundStyle(Color.orange)
                    VStack(alignment: .leading, spacing: 2) {
                        Text("The agent is asking you to take over")
                            .font(.subheadline.weight(.semibold))
                        BrowserAgentQuote(reason: RemoteBrowserAgentText.sanitizedReason(askReason))
                    }
                }
            }
            thumbnail
            HStack(spacing: 8) {
                if let onDismiss {
                    Button("Dismiss", action: onDismiss)
                        .focusable(false)
                        .help("Tell the agent you won't take over")
                }
                Spacer(minLength: 0)
                Button("Open browser", action: onOpen)
                    .focusable(false)
                if canTakeOver {
                    Button("Take over", action: onTakeOver)
                        .focusable(false)
                        .tint(askReason == nil ? nil : .orange)
                        .buttonStyle(.borderedProminent)
                }
            }
            .controlSize(.small)
        }
        .padding(12)
        .frame(width: Self.thumbnailSize.width + 24)
        .background {
            RoundedRectangle(cornerRadius: 12, style: .continuous)
                .fill(.regularMaterial)
        }
        .overlay {
            RoundedRectangle(cornerRadius: 12, style: .continuous)
                .strokeBorder(Color.primary.opacity(0.08))
        }
        .shadow(color: .black.opacity(0.25), radius: 12, y: 4)
        .onAppear { model.start() }
        .onDisappear { model.stop() }
    }

    private var thumbnail: some View {
        ZStack {
            RoundedRectangle(cornerRadius: 8, style: .continuous)
                .fill(Color.black.opacity(0.25))
            if let image = model.image {
                Image(nsImage: image)
                    .resizable()
                    .interpolation(.medium)
                    .aspectRatio(contentMode: .fit)
                    .clipShape(RoundedRectangle(cornerRadius: 6, style: .continuous))
            } else {
                Text(placeholder)
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
        }
        .frame(width: Self.thumbnailSize.width, height: Self.thumbnailSize.height)
        .contentShape(Rectangle())
        .onTapGesture(perform: onOpen)
        .help("Open browser")
    }

    private var placeholder: String {
        switch model.mode {
        case .noBrowser, .closed: return "The browser is closed"
        case .failed(let message): return message
        default: return "Loading…"
        }
    }
}
