//
//  BrowserInputCard.swift
//  UnpeelNative
//
//  The agent asks the person for one value it cannot get itself — a
//  two-factor or SMS code, a CAPTCHA answer (`browser_request_input`). The
//  card sits in the Session's pane (and in the Browser Live sheet) and never
//  takes focus on its own, so typing in the terminal is never interrupted.
//  The value goes to the Host once and is not kept.
//

import SwiftUI
import UnpeelShared

/// Any 200 body from the answer route; only its arrival matters.
struct BrowserInputAccepted: Decodable {}

struct BrowserInputCard: View {
    @ObservedObject var store: UnpeelStore
    let sessionID: String
    let ask: RemoteBrowserInputAsk

    @State private var value = ""
    @State private var sending = false
    @State private var errorText: String?

    private var title: String {
        if ask.isCode { return "The agent needs a code" }
        if ask.isSecret { return "The agent needs a password" }
        return "The agent needs a value"
    }

    private var trimmed: String { value.trimmingCharacters(in: .whitespacesAndNewlines) }

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack(alignment: .firstTextBaseline, spacing: 8) {
                Image(systemName: ask.isSecret ? "key.fill" : "number")
                    .foregroundStyle(Color.orange)
                VStack(alignment: .leading, spacing: 2) {
                    Text(title)
                        .font(.subheadline.weight(.semibold))
                    BrowserAgentQuote(reason: ask.displayReason)
                }
                Spacer(minLength: 0)
            }
            HStack(spacing: 8) {
                field
                    .textFieldStyle(.roundedBorder)
                    .onSubmit { send() }
                    .disabled(sending)
                Button("Send") { send() }
                    .keyboardShortcut(.defaultAction)
                    .disabled(trimmed.isEmpty || sending)
            }
            HStack {
                if let errorText {
                    Text(errorText)
                        .font(.caption)
                        .foregroundStyle(.red)
                } else {
                    Text(ask.isSecret
                         ? "Unpeel types it into the page; the agent never sees it."
                         : "Sent only to the agent waiting for it.")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
                Spacer(minLength: 0)
                Button("Dismiss") {
                    store.dismissBrowserInputRequest(sessionID: sessionID, requestID: ask.requestID)
                }
                .buttonStyle(.link)
                .help("Tell the agent you won't enter it")
            }
        }
        .padding(12)
        .frame(width: 340)
        .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 12, style: .continuous)
                .strokeBorder(Color.orange.opacity(0.35))
        )
        .shadow(color: .black.opacity(0.22), radius: 10, y: 3)
        .id(ask.requestID)
    }

    @ViewBuilder
    private var field: some View {
        if ask.isSecret {
            SecureField("Password", text: $value)
        } else if ask.isCode {
            TextField("Code", text: $value)
                .font(.system(.body, design: .monospaced))
        } else {
            TextField("Answer", text: $value)
        }
    }

    private func send() {
        let entered = trimmed
        guard !entered.isEmpty, !sending else { return }
        sending = true
        errorText = nil
        Task {
            let failure = await store.answerBrowserInput(
                sessionID: sessionID, requestID: ask.requestID, value: entered
            )
            sending = false
            if let failure {
                errorText = failure
            } else {
                value = ""
            }
        }
    }
}

/// The input card inside the Browser Live sheet, while a request is open.
struct BrowserInputSheetRow: View {
    @ObservedObject var store: UnpeelStore
    let sessionID: String

    var body: some View {
        if let ask = store.sessionBrowserInputRequest(sessionID) {
            HStack {
                Spacer(minLength: 0)
                BrowserInputCard(store: store, sessionID: sessionID, ask: ask)
                Spacer(minLength: 0)
            }
            .padding(.vertical, 10)
            Divider()
        }
    }
}
