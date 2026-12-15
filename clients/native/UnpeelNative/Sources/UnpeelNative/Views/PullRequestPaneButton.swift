//
//  PullRequestPaneButton.swift
//  UnpeelNative
//
//  The pane's round GitHub corner button (under Artifacts): shown while the
//  Host has found the GitHub pull request the Session's agent is working on
//  in its transcript (`pullRequest` on the session summary). A link only —
//  it opens the PR in the default browser; Unpeel never grows a diff or
//  review surface.
//

import AppKit
import SwiftUI
import UnpeelShared

struct PullRequestPaneButton: View {
    let pullRequest: RemotePullRequest

    var body: some View {
        PaneCornerGlassButton(
            help: "Open pull request #\(pullRequest.number) · \(pullRequest.repo)",
            action: open
        ) {
            ChromeIconView(icon: .github, size: 15)
        }
        .contextMenu {
            Button("Open Pull Request #\(pullRequest.number)", action: open)
            Button("Copy Link") {
                NSPasteboard.general.clearContents()
                NSPasteboard.general.setString(pullRequest.url, forType: .string)
            }
        }
    }

    private func open() {
        guard let url = pullRequest.webURL else { return }
        NSWorkspace.shared.open(url)
    }
}
