//
//  RemoteArtifactSource.swift
//  UnpeelNative
//
//  Artifacts for a Session on another Host (or another local workspace's
//  worker): the same SessionGalleryPanel UI, fed over the Host protocol
//  instead of this Mac's disk. Listing is `artifact.list`, bytes come as
//  offset-addressed `artifact.read` slices (each small enough for one relay
//  frame), and deleting is `artifact.delete` when the Host advertises it.
//
//  Bytes land in a per-user cache keyed by session + kind + name + size +
//  modified time, so an artifact replaced under the same name
//  (`add_to_gallery` with `replace`) is a new cache entry, and older
//  versions of the same item are removed once a newer one is complete.
//  Downloads stream slice by slice into a `.part` file — a 512 MiB video
//  never sits in memory — and only an exact, complete file is renamed into
//  place, so the viewers always get a whole local file URL.
//

import Foundation
import UnpeelShared

enum RemoteArtifactDownloadError: Error, Equatable {
    /// The Host's slice did not continue where the previous one ended.
    case unexpectedOffset
    /// The file's size changed under the download (replaced mid-read); the
    /// next listing carries the new version.
    case changedDuringDownload
    case malformedChunk
    /// No progress and not at the end: never loop on a stuck Host.
    case stalled
    case unsafeName
}

@MainActor
final class RemoteArtifactSource: ObservableObject {
    /// `(operation, capability, parameters)` → response body. In the app this
    /// is `RemoteHostRuntime.resourceRequest`, which gates on the advertised
    /// capability; tests inject a fake Host.
    typealias Perform = @Sendable (
        _ operation: String,
        _ capability: String,
        _ parameters: [String: String]
    ) async throws -> Data

    static let listCapability = "artifact.list"
    static let readCapability = "artifact.read"
    static let deleteCapability = "artifact.delete"
    /// Images up to this size download for their grid thumbnail; larger
    /// ones (and every video/model/document) download only when opened.
    static let imageThumbnailByteLimit: UInt64 = 32 * 1024 * 1024

    let sessionID: String
    let canDelete: Bool
    let cacheRoot: URL
    private let perform: Perform

    /// Upload a marked-up PNG into this Session's uploads on the Host (the
    /// phone/drop attachment operation) and return its Host-side path. Nil
    /// when the Host advertises no attachment upload: remote Add to prompt
    /// is then unavailable. The upload also lands the copy in Artifacts.
    var uploadImage: (@MainActor (Data) async throws -> String)?
    /// Paste a Host-side path into this Session's prompt; false when no
    /// terminal pane for it is live on this Mac.
    var insertPath: (@MainActor (String) -> Bool)?
    var hasPromptTarget: (@MainActor () -> Bool)?

    /// Download progress (0...1) by `SessionArtifact.versionID`, for the
    /// detail view's progress bar.
    @Published private(set) var progress: [String: Double] = [:]
    private var inFlight: [String: Task<URL, Error>] = [:]

    init(
        sessionID: String,
        canDelete: Bool,
        cacheRoot: URL = RemoteArtifactSource.defaultCacheRoot,
        perform: @escaping Perform
    ) {
        self.sessionID = sessionID
        self.canDelete = canDelete
        self.cacheRoot = cacheRoot
        self.perform = perform
    }

    convenience init(sessionID: String, runtime: RemoteHostRuntime, cache: SurfaceCache? = nil) {
        self.init(
            sessionID: sessionID,
            canDelete: runtime.supportsHostOperation(Self.deleteCapability)
        ) { [weak runtime] operation, capability, parameters in
            guard let runtime else { throw CancellationError() }
            return try await runtime.resourceRequest(
                operation: operation,
                capability: capability,
                parameters: parameters
            )
        }
        if runtime.supportsHostOperation(RemoteHostRuntime.HostOperation.artifactUpload)
            || runtime.supportsHostOperation(RemoteHostRuntime.HostOperation.artifactUploadResumable) {
            // Bound to the Host this source was made for: a scope switch
            // mid-upload must not paste a path from another machine.
            let expectedHostID = runtime.snapshot?.macID
            uploadImage = { [weak runtime] bytes in
                guard let runtime, runtime.snapshot?.macID == expectedHostID else {
                    throw CancellationError()
                }
                return try await runtime.uploadAttachment(
                    sessionID: sessionID,
                    contentType: "image/png",
                    bytes: bytes
                )
            }
        }
        // A true remote Host's terminal is the runtime's in-memory pane;
        // another local workspace attaches through this Mac's SurfaceCache.
        insertPath = { [weak runtime, weak cache] path in
            if let pane = runtime?.existingTerminalPane(for: sessionID) {
                pane.insertAttachablePath(path)
                return true
            }
            if let pane = cache?.existingPane(for: sessionID) {
                return pane.insertAttachablePath(path)
            }
            return false
        }
        hasPromptTarget = { [weak runtime, weak cache] in
            runtime?.existingTerminalPane(for: sessionID) != nil
                || cache?.existingPane(for: sessionID) != nil
        }
    }

    /// Whether the selected Host can back an Artifacts panel at all. Never
    /// guessed: both operations must be advertised in bootstrap.
    static func isSupported(by runtime: RemoteHostRuntime) -> Bool {
        runtime.supportsHostOperation(listCapability)
            && runtime.supportsHostOperation(readCapability)
    }

    nonisolated static var defaultCacheRoot: URL {
        let caches = FileManager.default.urls(for: .cachesDirectory, in: .userDomainMask)[0]
        return caches
            .appendingPathComponent(Bundle.main.bundleIdentifier ?? "UnpeelNative", isDirectory: true)
            .appendingPathComponent("RemoteArtifacts", isDirectory: true)
    }

    // MARK: Listing

    /// The Host's listing, newest-first, as gallery artifacts whose `url` is
    /// this version's cache location (present only once downloaded).
    func list() async throws -> [SessionArtifact] {
        let data = try await perform("listArtifacts", Self.listCapability, ["session_id": sessionID])
        let list = try JSONDecoder().decode(RemoteBrowserArtifactList.self, from: data)
        let root = cacheRoot
        let sessionID = sessionID
        return list.artifacts.compactMap { remote in
            guard let url = Self.cacheURL(
                root: root,
                sessionID: sessionID,
                kind: remote.kind,
                name: remote.name,
                size: remote.size,
                modifiedAtUnixMs: remote.modifiedAtUnixMs
            ) else { return nil }
            return SessionArtifact(
                kind: remote.kind,
                name: remote.name,
                url: url,
                size: remote.size,
                modifiedAt: Date(timeIntervalSince1970: Double(remote.modifiedAtUnixMs) / 1000)
            )
        }
    }

    func isCached(_ artifact: SessionArtifact) -> Bool {
        FileManager.default.fileExists(atPath: artifact.url.path)
    }

    // MARK: Download

    /// The artifact as a complete local file, downloading it first if this
    /// version is not cached. Concurrent callers for one version share a
    /// single download. The download is not tied to the caller's lifetime:
    /// closing the detail mid-way still finishes into the cache.
    func ensureLocal(_ artifact: SessionArtifact) async throws -> URL {
        let destination = artifact.url
        if FileManager.default.fileExists(atPath: destination.path) { return destination }
        let key = artifact.versionID
        if let running = inFlight[key] { return try await running.value }

        progress[key] = 0
        let perform = perform
        let sessionID = sessionID
        let task = Task.detached(priority: .userInitiated) { [weak self] () throws -> URL in
            try await Self.download(
                perform: perform,
                sessionID: sessionID,
                kind: artifact.kind,
                name: artifact.name,
                expectedSize: artifact.size,
                destination: destination
            ) { fraction in
                await MainActor.run { self?.progress[key] = fraction }
            }
            Self.removeOtherVersions(keeping: destination, name: artifact.name)
            return destination
        }
        inFlight[key] = task
        defer {
            inFlight[key] = nil
            progress[key] = nil
        }
        return try await task.value
    }

    /// Stream every slice of one artifact into a `.part` beside the
    /// destination, then rename it into place. Any mismatch (offset, size,
    /// stalled Host) discards the partial file and throws.
    nonisolated static func download(
        perform: Perform,
        sessionID: String,
        kind: String,
        name: String,
        expectedSize: UInt64,
        destination: URL,
        progress: @Sendable (Double) async -> Void
    ) async throws {
        let fileManager = FileManager.default
        try fileManager.createDirectory(
            at: destination.deletingLastPathComponent(),
            withIntermediateDirectories: true
        )
        // Unique per download so two concurrent readers never share a file.
        let part = destination.deletingLastPathComponent().appendingPathComponent(
            "\(destination.lastPathComponent).\(UUID().uuidString).part"
        )
        guard fileManager.createFile(atPath: part.path, contents: nil) else {
            throw CocoaError(.fileWriteUnknown)
        }
        var finished = false
        defer {
            if !finished { try? fileManager.removeItem(at: part) }
        }
        let handle = try FileHandle(forWritingTo: part)
        var offset: UInt64 = 0
        var reported = -1.0
        do {
            while true {
                try Task.checkCancellation()
                let data = try await perform("readArtifact", readCapability, [
                    "session_id": sessionID,
                    "kind": kind,
                    "name": name,
                    "offset": String(offset),
                ])
                let chunk = try JSONDecoder().decode(RemoteBrowserArtifactChunk.self, from: data)
                guard chunk.offset == offset else { throw RemoteArtifactDownloadError.unexpectedOffset }
                guard chunk.totalSize == expectedSize else {
                    throw RemoteArtifactDownloadError.changedDuringDownload
                }
                guard let bytes = Data(base64Encoded: chunk.dataBase64) else {
                    throw RemoteArtifactDownloadError.malformedChunk
                }
                try handle.write(contentsOf: bytes)
                offset += UInt64(bytes.count)
                guard chunk.nextOffset == offset, offset <= chunk.totalSize else {
                    throw RemoteArtifactDownloadError.unexpectedOffset
                }
                if offset >= chunk.totalSize { break }
                if bytes.isEmpty { throw RemoteArtifactDownloadError.stalled }
                let fraction = Double(offset) / Double(max(chunk.totalSize, 1))
                if fraction - reported >= 0.01 {
                    reported = fraction
                    await progress(fraction)
                }
            }
            try handle.close()
        } catch {
            try? handle.close()
            throw error
        }
        await progress(1)
        try? fileManager.removeItem(at: destination)
        try fileManager.moveItem(at: part, to: destination)
        finished = true
    }

    // MARK: Delete

    func delete(_ artifact: SessionArtifact) async throws {
        _ = try await perform("deleteArtifact", Self.deleteCapability, [
            "session_id": sessionID,
            "kind": artifact.kind,
            "name": artifact.name,
        ])
        Self.removeOtherVersions(keeping: nil, in: artifact.url.deletingLastPathComponent(), name: artifact.name)
    }

    // MARK: Cache layout

    /// `<root>/<session>/<kind>/<size>-<modifiedMs>-<name>`; nil when any
    /// Host-supplied component could escape its directory.
    nonisolated static func cacheURL(
        root: URL,
        sessionID: String,
        kind: String,
        name: String,
        size: UInt64,
        modifiedAtUnixMs: Int64
    ) -> URL? {
        guard [sessionID, kind, name].allSatisfy(isSafeComponent) else { return nil }
        return root
            .appendingPathComponent(sessionID, isDirectory: true)
            .appendingPathComponent(kind, isDirectory: true)
            .appendingPathComponent("\(size)-\(modifiedAtUnixMs)-\(name)")
    }

    nonisolated static func isSafeComponent(_ value: String) -> Bool {
        !value.isEmpty && value != "." && value != ".."
            && !value.contains("/") && !value.contains("\0")
    }

    /// The artifact name a cache file holds, or nil for anything else —
    /// including in-progress `.part` files, which pruning must never touch.
    nonisolated static func cachedName(_ fileName: String) -> String? {
        guard !fileName.hasSuffix(".part") else { return nil }
        let parts = fileName.split(separator: "-", maxSplits: 2, omittingEmptySubsequences: false)
        guard parts.count == 3, UInt64(parts[0]) != nil, Int64(parts[1]) != nil, !parts[2].isEmpty
        else { return nil }
        return String(parts[2])
    }

    nonisolated static func removeOtherVersions(keeping: URL, name: String) {
        removeOtherVersions(keeping: keeping, in: keeping.deletingLastPathComponent(), name: name)
    }

    nonisolated static func removeOtherVersions(keeping: URL?, in directory: URL, name: String) {
        let entries = (try? FileManager.default.contentsOfDirectory(
            at: directory,
            includingPropertiesForKeys: nil
        )) ?? []
        for entry in entries
        where entry.lastPathComponent != keeping?.lastPathComponent
            && cachedName(entry.lastPathComponent) == name {
            try? FileManager.default.removeItem(at: entry)
        }
    }

    /// Drop cached files for artifacts the Host no longer lists (deleted from
    /// another device, or the session cleaned up). Runs off the main thread.
    func pruneCache(keeping list: [SessionArtifact]) {
        let sessionDir = cacheRoot.appendingPathComponent(sessionID, isDirectory: true)
        let keep = Set(list.map(\.url.lastPathComponent))
        let kinds = Set(list.map(\.kind))
        Task.detached(priority: .utility) {
            let fileManager = FileManager.default
            let kindDirs = (try? fileManager.contentsOfDirectory(
                at: sessionDir,
                includingPropertiesForKeys: nil
            )) ?? []
            for kindDir in kindDirs {
                let entries = (try? fileManager.contentsOfDirectory(
                    at: kindDir,
                    includingPropertiesForKeys: nil
                )) ?? []
                for entry in entries where Self.cachedName(entry.lastPathComponent) != nil {
                    let listed = kinds.contains(kindDir.lastPathComponent)
                        && keep.contains(entry.lastPathComponent)
                    if !listed { try? fileManager.removeItem(at: entry) }
                }
            }
        }
    }
}
