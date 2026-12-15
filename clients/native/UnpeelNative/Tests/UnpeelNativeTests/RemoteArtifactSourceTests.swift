import Foundation
import UnpeelShared
import XCTest
@testable import UnpeelNative

/// A fake Host serving one artifact in fixed-size slices, the way
/// `/mobile/artifact` does.
private final class FakeArtifactHost: @unchecked Sendable {
    let bytes: Data
    let sliceSize: Int
    private let lock = NSLock()
    private var _reads = 0
    var reads: Int { lock.withLock { _reads } }
    /// Report this total instead of the real one (simulates a replace).
    var reportedTotal: UInt64?

    init(bytes: Data, sliceSize: Int) {
        self.bytes = bytes
        self.sliceSize = sliceSize
    }

    func perform(_ operation: String, _ capability: String, _ parameters: [String: String]) throws -> Data {
        switch operation {
        case "listArtifacts":
            XCTAssertEqual(capability, "artifact.list")
            let list = RemoteBrowserArtifactList(
                sessionID: parameters["session_id"] ?? "",
                artifacts: [
                    RemoteBrowserArtifact(kind: "uploads", name: "demo.mp4", size: UInt64(bytes.count), modifiedAtUnixMs: 1_700_000_000_123),
                    RemoteBrowserArtifact(kind: "uploads", name: "../escape", size: 1, modifiedAtUnixMs: 1),
                ],
                capturedAtUnixMs: 0
            )
            return try JSONEncoder().encode(list)
        case "readArtifact":
            XCTAssertEqual(capability, "artifact.read")
            lock.withLock { _reads += 1 }
            let offset = Int(parameters["offset"] ?? "0") ?? 0
            let end = min(offset + sliceSize, bytes.count)
            let slice = bytes.subdata(in: offset ..< end)
            let chunk = RemoteBrowserArtifactChunk(
                sessionID: parameters["session_id"] ?? "",
                kind: parameters["kind"] ?? "",
                name: parameters["name"] ?? "",
                contentType: "video/mp4",
                offset: UInt64(offset),
                nextOffset: UInt64(end),
                totalSize: reportedTotal ?? UInt64(bytes.count),
                dataBase64: slice.base64EncodedString(),
                capturedAtUnixMs: 0
            )
            return try JSONEncoder().encode(chunk)
        default:
            XCTFail("unexpected operation \(operation)")
            return Data()
        }
    }
}

@MainActor
final class RemoteArtifactSourceTests: XCTestCase {
    private var root: URL!

    override func setUp() async throws {
        root = FileManager.default.temporaryDirectory
            .appendingPathComponent("unpeel-ra-\(UUID().uuidString)", isDirectory: true)
    }

    override func tearDown() async throws {
        try? FileManager.default.removeItem(at: root)
    }

    private func source(_ host: FakeArtifactHost) -> RemoteArtifactSource {
        RemoteArtifactSource(sessionID: "s1", canDelete: false, cacheRoot: root) { op, cap, params in
            try host.perform(op, cap, params)
        }
    }

    func testCacheKeyAndNameParsing() {
        let url = RemoteArtifactSource.cacheURL(
            root: URL(fileURLWithPath: "/c"), sessionID: "s", kind: "uploads",
            name: "a-b.png", size: 12, modifiedAtUnixMs: 345
        )
        XCTAssertEqual(url?.path, "/c/s/uploads/12-345-a-b.png")
        XCTAssertEqual(RemoteArtifactSource.cachedName("12-345-a-b.png"), "a-b.png")
        XCTAssertNil(RemoteArtifactSource.cachedName("12-345-a.png.ABC.part"))
        XCTAssertNil(RemoteArtifactSource.cachedName("x-345-a.png"))
        for unsafe in ["..", ".", "a/b", ""] {
            XCTAssertNil(RemoteArtifactSource.cacheURL(
                root: URL(fileURLWithPath: "/c"), sessionID: "s", kind: "uploads",
                name: unsafe, size: 1, modifiedAtUnixMs: 1
            ), unsafe)
        }
    }

    func testListMapsToCacheURLsAndDropsUnsafeNames() async throws {
        let host = FakeArtifactHost(bytes: Data(repeating: 7, count: 10), sliceSize: 4)
        let list = try await source(host).list()
        XCTAssertEqual(list.map(\.name), ["demo.mp4"])
        XCTAssertEqual(list[0].url.lastPathComponent, "10-1700000000123-demo.mp4")
        XCTAssertTrue(list[0].isVideo)
    }

    func testChunkedDownloadStreamsToCacheAndRemovesOlderVersions() async throws {
        let payload = Data((0 ..< 1000).map { UInt8($0 % 251) })
        let host = FakeArtifactHost(bytes: payload, sliceSize: 128)
        let source = source(host)
        let artifact = try await source.list()[0]

        // An older version of the same item, and an unrelated file.
        let dir = artifact.url.deletingLastPathComponent()
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        let stale = dir.appendingPathComponent("5-1-demo.mp4")
        let other = dir.appendingPathComponent("5-1-other.mp4")
        try Data([1]).write(to: stale)
        try Data([1]).write(to: other)

        let url = try await source.ensureLocal(artifact)
        XCTAssertEqual(try Data(contentsOf: url), payload)
        XCTAssertEqual(host.reads, 8)
        XCTAssertTrue(source.isCached(artifact))
        XCTAssertFalse(FileManager.default.fileExists(atPath: stale.path))
        XCTAssertTrue(FileManager.default.fileExists(atPath: other.path))
        let leftovers = try FileManager.default.contentsOfDirectory(atPath: dir.path)
            .filter { $0.hasSuffix(".part") }
        XCTAssertEqual(leftovers, [])

        // Cached: no further reads.
        _ = try await source.ensureLocal(artifact)
        XCTAssertEqual(host.reads, 8)
    }

    func testReplacedMidDownloadFailsAndLeavesNoPartialFile() async throws {
        let host = FakeArtifactHost(bytes: Data(repeating: 1, count: 300), sliceSize: 100)
        let source = source(host)
        let artifact = try await source.list()[0]
        host.reportedTotal = 999
        do {
            _ = try await source.ensureLocal(artifact)
            XCTFail("expected the size change to abort the download")
        } catch let error as RemoteArtifactDownloadError {
            XCTAssertEqual(error, .changedDuringDownload)
        }
        XCTAssertFalse(source.isCached(artifact))
        let dir = artifact.url.deletingLastPathComponent()
        let entries = (try? FileManager.default.contentsOfDirectory(atPath: dir.path)) ?? []
        XCTAssertEqual(entries, [])
    }

    func testEmptyArtifactDownloads() async throws {
        let host = FakeArtifactHost(bytes: Data(), sliceSize: 100)
        let source = source(host)
        let artifact = try await source.list()[0]
        let url = try await source.ensureLocal(artifact)
        XCTAssertEqual(try Data(contentsOf: url).count, 0)
    }
}
