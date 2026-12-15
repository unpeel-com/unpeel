import SwiftUI
import UnpeelShared

/// The agent asks the person for one value it cannot get itself: a
/// two-factor or SMS code, a CAPTCHA answer (`browser_request_input`). A
/// code gets the number pad and iOS's one-time-code autofill; a secret is
/// masked. The value goes to the Host once and is never kept here.
struct BrowserInputSheet: View {
    let ask: RemoteBrowserInputAsk
    let sessionTitle: String
    let onSend: (String) async throws -> Void
    let onDismiss: () -> Void
    let onClose: () -> Void

    @State private var value = ""
    @State private var sending = false
    @State private var errorText: String?
    @FocusState private var focused: Bool

    private var title: String {
        if ask.isCode { return "The agent needs a code" }
        if ask.isSecret { return "The agent needs a password" }
        return "The agent needs a value"
    }

    private var trimmed: String { value.trimmingCharacters(in: .whitespacesAndNewlines) }

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            HStack(alignment: .top, spacing: 10) {
                Image(systemName: ask.isSecret ? "key.fill" : "number")
                    .foregroundStyle(Color.orange)
                    .font(.title3)
                VStack(alignment: .leading, spacing: 3) {
                    Text(title).font(.headline)
                    Text("\u{201C}\(RemoteBrowserAgentText.sanitizedReason(ask.displayReason))\u{201D}")
                        .font(.subheadline)
                        .foregroundStyle(.secondary)
                        .lineLimit(4)
                    Text(sessionTitle)
                        .font(.caption)
                        .foregroundStyle(.tertiary)
                        .lineLimit(1)
                }
                Spacer(minLength: 0)
            }
            field
                .focused($focused)
                .submitLabel(.send)
                .onSubmit { send() }
                .padding(.horizontal, 12)
                .padding(.vertical, 10)
                .background(Color(.secondarySystemBackground), in: RoundedRectangle(cornerRadius: 10))
                .disabled(sending)
            if let errorText {
                Text(errorText).font(.footnote).foregroundStyle(.red)
            }
            HStack(spacing: 10) {
                Button("Dismiss", role: .cancel, action: onDismiss)
                    .buttonStyle(.bordered)
                Spacer(minLength: 0)
                Button {
                    send()
                } label: {
                    if sending {
                        ProgressView()
                    } else {
                        Text("Send")
                    }
                }
                .buttonStyle(.borderedProminent)
                .tint(.orange)
                .disabled(trimmed.isEmpty || sending)
            }
            Text(ask.isSecret
                 ? "Unpeel types it into the page for the agent; the agent never sees it."
                 : "Sent only to the agent waiting for it.")
                .font(.caption2)
                .foregroundStyle(.tertiary)
        }
        .padding(20)
        .onAppear { focused = true }
    }

    @ViewBuilder
    private var field: some View {
        if ask.isSecret {
            SecureField("Password", text: $value)
                .textContentType(.password)
        } else if ask.isCode {
            TextField("Code", text: $value)
                .keyboardType(.numberPad)
                .textContentType(.oneTimeCode)
                .font(.system(.title2, design: .monospaced))
        } else {
            TextField("Answer", text: $value)
                .textInputAutocapitalization(.never)
                .autocorrectionDisabled()
        }
    }

    private func send() {
        let entered = trimmed
        guard !entered.isEmpty, !sending else { return }
        sending = true
        errorText = nil
        Task {
            defer { sending = false }
            do {
                try await onSend(entered)
                value = ""
                onClose()
            } catch let error as RemoteMacClientError where error.statusCode == 409 {
                errorText = "The agent is no longer asking for this."
            } catch {
                errorText = "Couldn't send it. Try again."
            }
        }
    }
}
