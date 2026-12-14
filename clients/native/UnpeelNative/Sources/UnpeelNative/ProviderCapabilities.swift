import Foundation
import UnpeelShared

/// The single source of truth for which session verbs a CLI supports —
/// Resume, Resume Agent, and Notify when done. The desktop
/// context menu reads it directly (`UnpeelStore.sessionCan*`); the phone's
/// session sheet gets the same answers as `RemoteSessionCapabilities` on
/// every session summary, so the phone never parses commands itself and an
/// old phone against a new Mac (or vice versa) degrades gracefully.
///
/// Declared provider support comes from `runtimes/*/runtime.toml`. Runtime
/// recipes and the final per-Session decision remain Host-owned.
enum ProviderCapabilities {
    /// First hosted-PTY protocol that implements shell-only, generation-bound
    /// Resume Agent.
    static let resumeAgentHostProtocolVersion = 3

    /// Static runtime support only. Effective Resume/Stop also requires
    /// `SessionEntry.hasResumableState`; recognizing a CLI or pre-assigning a
    /// provider id does not prove this particular launch created a session.
    static func canRestart(command: String) -> Bool {
        let trimmed = command.trimmingCharacters(in: .whitespacesAndNewlines)
        if trimmed.isEmpty { return false }
        return SetupTool.detect(in: trimmed)?.metadata?.capabilities.contains(.resume) == true
    }

    /// Host-proven resumability: this launch created a conversation the
    /// runtime can continue. Gates Resume on stopped rows and the sidebar's
    /// Stop (versus Remove) on live ones.
    static func isResumable(session: SessionEntry) -> Bool {
        session.hasResumableState && canRestart(command: session.command)
    }

    /// Resume Agent applies only after a stable managed launch has exited to
    /// the shell in a still-live terminal. An active runtime — including the
    /// matching managed one — never exposes an action, and a passively
    /// observed agent in a blank terminal never acquires this capability.
    static func canResumeAgent(
        command: String,
        isLive: Bool,
        activeRuntimeID: String?,
        runtimeLaunchPending: Bool = false,
        hostProtocolVersion: Int?
    ) -> Bool {
        guard isLive,
              activeRuntimeID == nil,
              !runtimeLaunchPending,
              (hostProtocolVersion ?? 0) >= resumeAgentHostProtocolVersion,
              let launch = SetupTool.detect(in: command),
              launch.metadata?.capabilities.contains(.restartAgent) == true
        else { return false }
        return true
    }

    /// "Notify when done" fires on the hook Stop event; without lifecycle
    /// hooks (pi, plain shells, unknown commands) "done" is an
    /// output-settling guess, so the verb is not offered.
    static func canNotifyWhenDone(command: String) -> Bool {
        SetupTool.detect(in: command)?.metadata?.capabilities.contains(.notifyWhenDone) == true
    }

    /// Session-aware variant of the hook-capability check.
    static func canNotifyWhenDone(session: SessionEntry) -> Bool {
        canNotifyWhenDone(command: session.command)
    }

    /// The wire form shipped to paired phones on each session summary.
    static func remote(session: SessionEntry) -> RemoteSessionCapabilities {
        RemoteSessionCapabilities(
            // Legacy `session.restart` replaces the terminal and is now the
            // stopped-Session Resume operation. Live Sessions advertise the
            // separate in-place `resumeAgent` capability instead.
            restart: !session.isLive && isResumable(session: session),
            // Decode-only compatibility field. New Hosts never advertise the
            // old active-runtime restart affordance.
            restartAgent: nil,
            resumeAgent: session.hasResumableState
                && session.status != .starting && canResumeAgent(
                command: session.command,
                isLive: session.isLive,
                activeRuntimeID: session.activeRuntimeID,
                runtimeLaunchPending: session.runtimeLaunchPending,
                hostProtocolVersion: session.hostProtocolVersion
            ),
            notifyWhenDone: canNotifyWhenDone(session: session),
            // Resume evidence: Controllers offer Stop (keeping a resumable
            // stopped row) only for resumable launches; the rest get Remove.
            resumable: isResumable(session: session)
        )
    }
}
