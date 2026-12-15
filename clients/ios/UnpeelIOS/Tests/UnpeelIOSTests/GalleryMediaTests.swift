import Foundation
import UnpeelShared
import XCTest
@testable import UnpeelIOS

final class GalleryMediaTests: XCTestCase {
    private func artifact(_ name: String, size: UInt64 = 10, modified: Int64 = 1) -> RemoteBrowserArtifact {
        RemoteBrowserArtifact(kind: "uploads", name: name, size: size, modifiedAtUnixMs: modified)
    }

    func testClassificationByExtension() {
        for name in ["a.png", "b.JPG", "c.jpeg", "d.gif", "e.webp"] {
            XCTAssertEqual(GalleryMediaKind.classify(name: name), .image, name)
        }
        for name in ["clip.mp4", "clip.M4V", "clip.mov"] {
            XCTAssertEqual(GalleryMediaKind.classify(name: name), .video, name)
        }
        for name in ["m.usdz", "m.obj", "m.STL", "m.ply"] {
            XCTAssertEqual(GalleryMediaKind.classify(name: name), .model, name)
        }
        for name in ["archive.zip", "clip.avi", "noext"] {
            XCTAssertEqual(GalleryMediaKind.classify(name: name), .other, name)
        }
        XCTAssertTrue(GalleryMediaKind.video.isStreamedMedia)
        XCTAssertTrue(GalleryMediaKind.model.isStreamedMedia)
        XCTAssertFalse(GalleryMediaKind.image.isStreamedMedia)
    }

    func testCacheKeyChangesWithReplaceAndSession() {
        let base = GalleryMediaCache.fileName(sessionID: "s1", artifact: artifact("clip.mp4"))
        XCTAssertTrue(base.hasSuffix(".mp4"))
        XCTAssertEqual(base, GalleryMediaCache.fileName(sessionID: "s1", artifact: artifact("clip.mp4")))
        // `replace` keeps the name but changes size and/or modified time.
        XCTAssertNotEqual(base, GalleryMediaCache.fileName(sessionID: "s1", artifact: artifact("clip.mp4", size: 11)))
        XCTAssertNotEqual(base, GalleryMediaCache.fileName(sessionID: "s1", artifact: artifact("clip.mp4", modified: 2)))
        XCTAssertNotEqual(base, GalleryMediaCache.fileName(sessionID: "s2", artifact: artifact("clip.mp4")))
        XCTAssertNotEqual(base, GalleryMediaCache.fileName(sessionID: "s1", artifact: artifact("other.mp4")))
    }

    func testDownloadStreamsResumesAndRemovesStaleVersions() async throws {
        let root = FileManager.default.temporaryDirectory
            .appendingPathComponent("gallery-media-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: root) }
        let payload = Data((0 ..< 1000).map { UInt8($0 % 251) })
        let current = artifact("clip.mp4", size: UInt64(payload.count), modified: 5)
        let destination = GalleryMediaCache.fileURL(sessionID: "s", artifact: current, root: root)
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)

        // An older version and a partial of the current one already exist.
        let stale = GalleryMediaCache.fileURL(sessionID: "s", artifact: artifact("clip.mp4", size: 3, modified: 1), root: root)
        try Data([1, 2, 3]).write(to: stale)
        try payload.prefix(300).write(to: GalleryMediaCache.partialURL(for: destination))
        GalleryMediaCache.removeStaleVersions(sessionID: "s", artifact: current, root: root)
        XCTAssertFalse(FileManager.default.fileExists(atPath: stale.path))

        let offsets = OffsetLog()
        let url = try await GalleryMediaDownloader.download(
            to: destination,
            expectedSize: UInt64(payload.count),
            fetch: { offset in
                await offsets.append(offset)
                let start = Int(offset)
                let end = min(start + 200, payload.count)
                return GalleryMediaChunk(bytes: payload.subdata(in: start ..< end), totalSize: UInt64(payload.count))
            }
        )
        let logged = await offsets.values
        XCTAssertEqual(logged.first, 300, "resumes from the partial file")
        XCTAssertEqual(try Data(contentsOf: url), payload)
        XCTAssertNotNil(GalleryMediaCache.cachedFile(sessionID: "s", artifact: current, root: root))
        XCTAssertFalse(FileManager.default.fileExists(atPath: GalleryMediaCache.partialURL(for: destination).path))
    }

    func testDownloadFailsWhenFileChangesOnHost() async throws {
        let root = FileManager.default.temporaryDirectory
            .appendingPathComponent("gallery-media-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: root) }
        let destination = root.appendingPathComponent("x.mov")
        do {
            _ = try await GalleryMediaDownloader.download(
                to: destination,
                expectedSize: 100,
                fetch: { _ in GalleryMediaChunk(bytes: Data(count: 10), totalSize: 120) }
            )
            XCTFail("expected changedOnHost")
        } catch let error as GalleryMediaDownloadError {
            XCTAssertEqual(error, .changedOnHost)
        }
        XCTAssertFalse(FileManager.default.fileExists(atPath: GalleryMediaCache.partialURL(for: destination).path))
    }
}

private actor OffsetLog {
    var values: [UInt64] = []
    func append(_ value: UInt64) { values.append(value) }
}

final class GalleryDocumentTests: XCTestCase {
    func testDocumentClassification() {
        XCTAssertEqual(GalleryMediaKind.classify(name: "README.md"), .document(.markdown))
        XCTAssertEqual(GalleryMediaKind.classify(name: "x.markdown"), .document(.markdown))
        XCTAssertEqual(GalleryMediaKind.classify(name: "out.log"), .document(.text))
        XCTAssertEqual(GalleryMediaKind.classify(name: "notes.TXT"), .document(.text))
        XCTAssertEqual(GalleryMediaKind.classify(name: "data.json"), .document(.json))
        XCTAssertEqual(GalleryMediaKind.classify(name: "t.csv"), .document(.csv))
        XCTAssertEqual(GalleryMediaKind.classify(name: "r.pdf"), .document(.pdf))
        XCTAssertTrue(GalleryMediaKind.document(.pdf).isStreamedMedia)
    }

    func testMarkdownBlocks() {
        let source = """
        # Title
        Some *text*
        continues here.

        - one
          - nested
        1. first
        > quoted
        ---
        ```swift
        let x = 1

        print(x)
        ```
        #hashtag stays text
        """
        XCTAssertEqual(GalleryMarkdownBlock.parse(source), [
            .heading(level: 1, text: "Title"),
            .paragraph("Some *text*\ncontinues here."),
            .listItem(marker: "•", text: "one", indent: 0),
            .listItem(marker: "•", text: "nested", indent: 1),
            .listItem(marker: "1.", text: "first", indent: 0),
            .quote("quoted"),
            .rule,
            .code("let x = 1\n\nprint(x)"),
            .paragraph("#hashtag stays text"),
        ])
    }

    func testCSVParsing() throws {
        let parsed = try XCTUnwrap(GalleryCSV.parse("a,b\n\"x, y\",\"he said \"\"hi\"\"\"\n1,2", maxRows: 500))
        XCTAssertEqual(parsed.rows, [["a", "b"], ["x, y", "he said \"hi\""], ["1", "2"]])
        XCTAssertFalse(parsed.truncated)

        let capped = try XCTUnwrap(GalleryCSV.parse("1\n2\n3\n4\n", maxRows: 2))
        XCTAssertEqual(capped.rows, [["1"], ["2"]])
        XCTAssertTrue(capped.truncated)

        XCTAssertNil(GalleryCSV.parse("\"unterminated,1", maxRows: 10))
    }
}
