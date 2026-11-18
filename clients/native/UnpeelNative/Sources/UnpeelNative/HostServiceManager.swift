//
//  HostServiceManager.swift
//  UnpeelNative
//
//  Starts the canonical Rust Host service embedded in `unpeel-host`. The
//  service intentionally outlives the window/app process: hosted Sessions
//  and Controller reachability are Host concerns, not renderer concerns.
//
//  The machine service is started through launchd (`HostServiceAgent`), never
//  forked by the app: a forked service shares the app's coalition and Force
//  Quit takes the whole coalition down, terminals included. Forking remains
//  only for private unregistered homes (dev-blank, tests) and as the fallback
//  when launchd refuses.
//

import CUnpeelNativeBridge
import Foundation

@MainActor
final class HostServiceManager: ObservableObject {
    static let shared = HostServiceManager()

    /// What the UI may say about the bundled service. The app is always a
    /// client; this only decides whether a small non-modal status is shown.
    enum ServiceState: Equatable {
        /// Launch probe still inside `LocalHostClientFeature.launchDeadline`.
        case starting
        /// The worker answered host.sock (or the Local client connected).
        case live
        /// The launch probe expired or the Local connection failed after
        /// the deadline. Relaunches keep running; "Retry" forces one now.
        case unavailable(reason: String)
    }

    @Published private(set) var serviceState: ServiceState = .starting
    /// The reason the launch probe failed, if it did (for diagnostics).
    private(set) var launchProbeFailureReason: String?
    private var launchProbeSettled = false

    private(set) var launchPreparation: Task<Void, Never>?

    /// Keep retries behind reconciliation; otherwise a click during shutdown
    /// can launch or connect to the process we are about to replace.
    func prepareForLaunch(
        reconcile: @escaping @Sendable () -> Bool,
        launch: @escaping @MainActor (Bool) -> Void
    ) -> Task<Void, Never> {
        if let launchPreparation { return launchPreparation }
        noteLaunchProbeStarted()
        let task = Task { @MainActor in
            let restarted = await Task.detached(priority: .userInitiated, operation: reconcile).value
            launchPreparation = nil
            launch(restarted)
        }
        launchPreparation = task
        return task
    }

    private var lastLaunchAttemptAt: Date?
    private var platformAdapterHandle: unpeel_native_bridge_platform_adapter_handle_t?
    private weak var platformCallbackServer: HookServer?
    /// Link-only adapters for sibling workspace workers, keyed by home path.
    private var workspaceLinkAdapters: [String: (
        handle: unpeel_native_bridge_platform_adapter_handle_t,
        token: String
    )] = [:]
    private var workspaceLinkSyncTimer: Timer?
    private static let relaunchCooldown: TimeInterval = 5

    init() {}

    /// `force` bypasses the relaunch cooldown: used right after the launch
    /// reconcile stopped a stale service so the replacement starts at once.
    func ensureStarted(now: Date = Date(), force: Bool = false) {
        guard launchPreparation == nil else { return }
        var environment = ProcessInfo.processInfo.environment
        // Snapshot/self-test app launches are disposable render harnesses,
        // not user Hosts. Never let one leave a background service behind.
        if environment.keys.contains(where: {
            $0.hasPrefix("UNPEEL_TEST_") || $0.hasPrefix("UNPEEL_SNAPSHOT")
        }) {
            return
        }
        guard force || Self.shouldAttemptLaunch(
            now: now,
            lastAttemptAt: lastLaunchAttemptAt,
            cooldown: Self.relaunchCooldown
        ) else { return }
        lastLaunchAttemptAt = now

        let binary = LaunchConfig.hostBinary
        guard FileManager.default.isExecutableFile(atPath: binary) else {
            NSLog("[UnpeelNative] Host service: unpeel-host not found at %@", binary)
            return
        }

        // The default app and every registered workspace all start the SAME
        // machine service. It discovers the shared workspace registry and
        // supervises one isolated worker per home. An unregistered home is a
        // dev-blank/test-style private instance, so preserve its UNPEEL_HOME
        // and start only that one scoped worker (forked: a private instance
        // must never register a login item).
        if UnpeelWorkspaceContext.isDefaultInstance
            || UnpeelWorkspaceContext.currentWorkspace() != nil
        {
            environment.removeValue(forKey: "UNPEEL_HOME")
            if !HostServiceAgent.usesDirectLaunch(environment: environment) {
                startThroughLaunchd(binary: binary, fallbackEnvironment: environment)
                return
            }
            NSLog("[UnpeelNative] Host service: %@=direct, forking the service", HostServiceAgent.launcherOverrideEnvVar)
        }

        Self.spawnDirectly(binary: binary, environment: environment)
    }

    /// Serializes the launchctl round trips so a Retry during a slow first
    /// bootstrap cannot interleave bootout/bootstrap with the launch call.
    private static let launchdQueue = DispatchQueue(
        label: "com.unpeel.native.host-service-agent",
        qos: .userInitiated
    )

    /// Install/refresh the app's LaunchAgent and kickstart it, off the main
    /// thread. Nothing waits on the result: the launch probe polls host.sock
    /// regardless. If launchd refuses, fork the service as before so the app
    /// still comes up, and say so in the trace.
    private func startThroughLaunchd(binary: String, fallbackEnvironment: [String: String]) {
        let label = HostServiceAgent.currentLabel
        let agentsDirectory = HostServiceAgent.launchAgentsDirectory()
        let uid = getuid()
        Self.launchdQueue.async {
            let outcome = HostServiceAgent.ensureRunning(
                label: label,
                hostBinary: binary,
                agentsDirectory: agentsDirectory,
                uid: uid,
                launchctl: HostServiceAgent.runLaunchctl
            )
            switch outcome {
            case .running(let label, let rewrote):
                let line = "Host service launch requested through launchd (\(label)\(rewrote ? ", unit written" : ""))"
                NSLog("[UnpeelNative] %@", line)
                LaunchTrace.append("native-app \(line)")
            case .failed(let reason):
                let line = "Host service: launchd refused (\(reason)); forking the service instead"
                NSLog("[UnpeelNative] %@", line)
                LaunchTrace.append("native-app \(line)")
                Self.spawnDirectly(binary: binary, environment: fallbackEnvironment)
            }
        }
    }

    /// The pre-launchd launcher: fork `unpeel-host __serve__` detached from
    /// this process. The child shares this app's coalition, so it (and every
    /// terminal it hosts) dies on Force Quit — private instances and the
    /// launchd fallback only.
    private nonisolated static func spawnDirectly(binary: String, environment: [String: String]) {
        let process = Process()
        process.executableURL = URL(fileURLWithPath: binary)
        process.arguments = ["__serve__"]
        process.environment = environment
        process.standardInput = FileHandle.nullDevice
        process.standardOutput = FileHandle.nullDevice
        process.standardError = FileHandle.nullDevice
        do {
            try process.run()
            // Do not retain or terminate it. The machine/service lease picks
            // one winner when multiple app instances launch concurrently;
            // losing children exit immediately.
            NSLog("[UnpeelNative] Host service launch requested (pid %d)", process.processIdentifier)
        } catch {
            NSLog("[UnpeelNative] Host service failed to launch: %@", error.localizedDescription)
        }
    }

    /// Register the native-only operations this app can perform for its local
    /// workspace. The Rust bridge keeps one connection-scoped registration
    /// alive across worker restarts; the worker is still the Host/protocol
    /// authority and withdraws the capability as soon as this process leaves.
    func startPlatformAdapter(on server: HookServer) {
        guard server.port > 0 else { return }
        if platformAdapterHandle != nil {
            // A replacement HookServer has a different port and must never
            // inherit the old listener's bearer registration. Tear down the
            // reconnecting bridge first, then mint/register one matching
            // token for the new callback endpoint. Repeated calls for the
            // same live listener remain idempotent.
            guard platformCallbackServer !== server else {
                syncWorkspaceLinkAdapters()
                return
            }
            stopPlatformAdapter()
        }
        let token = Self.platformAdapterToken()
        server.platformAdapterToken = token
        guard let handle = Self.startAdapterClient(
            home: LaunchConfig.unpeelDir,
            port: server.port,
            token: token,
            capabilities: [
                "approval.present",
                "app.open-in-editor",
                "artifact.thumbnail",
                "computer.status",
                "controller.transport.host-owned",
                "link.entitlement.refresh",
                "mobile.e2e-key.reconcile",
                "notification.deliver",
                "overlay.snapshot",
                "overlay.project-color.set",
                "push.register",
                "relay.credentials.recover",
                "session.notify_when_done.set",
            ]
        ) else {
            server.platformAdapterToken = nil
            return
        }
        platformAdapterHandle = handle
        platformCallbackServer = server
        syncWorkspaceLinkAdapters()
        workspaceLinkSyncTimer?.invalidate()
        // The workspace registry is shared with other instances and the CLI;
        // a slow poll keeps the sibling set current without a watcher.
        workspaceLinkSyncTimer = Timer.scheduledTimer(
            withTimeInterval: 30,
            repeats: true
        ) { [weak self] _ in
            Task { @MainActor in self?.syncWorkspaceLinkAdapters() }
        }
    }

    /// Sibling workspaces shown in this window have their own workers, Host
    /// ids, and Link entitlements, but only this instance holds the license
    /// key. Give each one a Link-only adapter so its worker can renew; the
    /// refresh commits into that workspace's own home (2026-11-18: sibling
    /// workspaces silently lost Link when their 30-day bearer expired).
    func syncWorkspaceLinkAdapters() {
        guard let server = platformCallbackServer, server.port > 0 else { return }
        let wanted = Set(RelayUplinkManager.siblingWorkspaceHomes().map(\.path))
        for (path, adapter) in workspaceLinkAdapters where !wanted.contains(path) {
            Self.stopAdapterClient(adapter.handle)
            server.removeWorkspaceLinkToken(adapter.token)
            workspaceLinkAdapters.removeValue(forKey: path)
        }
        for path in wanted where workspaceLinkAdapters[path] == nil {
            let home = URL(fileURLWithPath: path)
            let token = Self.platformAdapterToken()
            server.setWorkspaceLinkToken(token, home: home)
            guard let handle = Self.startAdapterClient(
                home: home,
                port: server.port,
                token: token,
                capabilities: ["link.entitlement.refresh"]
            ) else {
                server.removeWorkspaceLinkToken(token)
                continue
            }
            workspaceLinkAdapters[path] = (handle, token)
        }
    }

    private static func startAdapterClient(
        home: URL,
        port: UInt16,
        token: String,
        capabilities: [String]
    ) -> unpeel_native_bridge_platform_adapter_handle_t? {
        struct Config: Encodable {
            let unpeelHome: String
            let instanceID: String
            let callbackPort: UInt16
            let callbackToken: String
            let capabilities: [String]
        }
        let config: Data
        do {
            config = try JSONEncoder().encode(Config(
                unpeelHome: home.standardizedFileURL.path,
                instanceID: "native-\(ProcessInfo.processInfo.processIdentifier)-\(UUID().uuidString)",
                callbackPort: port,
                callbackToken: token,
                capabilities: capabilities
            ))
        } catch {
            NSLog("[UnpeelNative] Host platform adapter config failed: %@", error.localizedDescription)
            return nil
        }

        var handle: unpeel_native_bridge_platform_adapter_handle_t = 0
        var outputPointer: UnsafeMutablePointer<UInt8>?
        var outputLength = 0
        let result = config.withUnsafeBytes { bytes in
            unpeel_native_bridge_platform_adapter_start(
                bytes.bindMemory(to: UInt8.self).baseAddress,
                bytes.count,
                &handle,
                &outputPointer,
                &outputLength
            )
        }
        let output = takeBridgeOutput(outputPointer, length: outputLength)
        guard result == UNPEEL_NATIVE_BRIDGE_OK, handle != 0 else {
            let message = String(data: output, encoding: .utf8) ?? "unknown bridge error"
            NSLog("[UnpeelNative] Host platform adapter failed for %@: %@", home.path, message)
            return nil
        }
        return handle
    }

    private static func stopAdapterClient(_ handle: unpeel_native_bridge_platform_adapter_handle_t) {
        var outputPointer: UnsafeMutablePointer<UInt8>?
        var outputLength = 0
        let result = unpeel_native_bridge_platform_adapter_stop(
            handle,
            &outputPointer,
            &outputLength
        )
        let output = takeBridgeOutput(outputPointer, length: outputLength)
        if result != UNPEEL_NATIVE_BRIDGE_OK {
            let message = String(data: output, encoding: .utf8) ?? "unknown bridge error"
            NSLog("[UnpeelNative] Host platform adapter stop failed: %@", message)
        }
    }

    // MARK: - Service state (launch probe + Local connection)

    func noteLaunchProbeStarted() {
        launchProbeSettled = false
        if serviceState != .live { serviceState = .starting }
    }

    func noteLaunchProbeSucceeded() {
        launchProbeSettled = true
        launchProbeFailureReason = nil
        if serviceState != .live { serviceState = .live }
    }

    func noteLaunchProbeFailed(reason: String) {
        launchProbeSettled = true
        launchProbeFailureReason = reason
        if serviceState != .live {
            serviceState = .unavailable(reason: reason)
        }
    }

    /// The Local client connected: the service is proven live regardless of
    /// what the launch probe concluded.
    func noteLocalConnectionEstablished() {
        launchProbeFailureReason = nil
        if serviceState != .live { serviceState = .live }
    }

    /// The Local client lost or could not make its connection. Before the
    /// launch probe settles this stays "starting" so a slow first boot never
    /// flashes an error; afterwards it is reported and a relaunch requested.
    func noteLocalConnectionFailed(reason: String) {
        ensureStarted()
        guard launchProbeSettled else { return }
        if case .live = serviceState {
            serviceState = .unavailable(reason: reason)
        } else if case .starting = serviceState {
            serviceState = .unavailable(reason: reason)
        }
    }

    /// User-driven retry from the status banner: bypass the cooldown once.
    func retryNow() {
        LaunchTrace.append("native-app Host service: user retry")
        serviceState = .starting
        launchProbeSettled = true
        ensureStarted(force: true)
    }

    func stopPlatformAdapter() {
        workspaceLinkSyncTimer?.invalidate()
        workspaceLinkSyncTimer = nil
        for adapter in workspaceLinkAdapters.values {
            Self.stopAdapterClient(adapter.handle)
        }
        workspaceLinkAdapters.removeAll()
        platformCallbackServer?.removeAllWorkspaceLinkTokens()
        platformCallbackServer?.platformAdapterToken = nil
        platformCallbackServer = nil
        guard let handle = platformAdapterHandle else { return }
        platformAdapterHandle = nil
        Self.stopAdapterClient(handle)
    }

    nonisolated static func platformAdapterToken() -> String {
        (UUID().uuidString + UUID().uuidString)
            .replacingOccurrences(of: "-", with: "")
            .lowercased()
    }

    private nonisolated static func takeBridgeOutput(
        _ pointer: UnsafeMutablePointer<UInt8>?,
        length: Int
    ) -> Data {
        guard let pointer, length > 0 else { return Data() }
        let data = Data(bytes: pointer, count: length)
        unpeel_native_bridge_free(pointer, length)
        return data
    }

    /// Pure retry policy used by tests. A failed worker connection may call
    /// `ensureStarted` repeatedly; the machine/workspace leases make another
    /// launch safe, while this bound avoids a child-process storm.
    nonisolated static func shouldAttemptLaunch(
        now: Date,
        lastAttemptAt: Date?,
        cooldown: TimeInterval
    ) -> Bool {
        guard let lastAttemptAt else { return true }
        return now.timeIntervalSince(lastAttemptAt) >= max(0, cooldown)
    }
}
