import Metal
import XCTest
@testable import UnpeelNative

final class SessionArtifactKindTests: XCTestCase {
    private func artifact(
        _ name: String,
        size: UInt64 = 10,
        modified: Date = Date(timeIntervalSince1970: 1_000)
    ) -> SessionArtifact {
        SessionArtifact(
            kind: "uploads",
            name: name,
            url: URL(fileURLWithPath: "/tmp/\(name)"),
            size: size,
            modifiedAt: modified
        )
    }

    func testClassifiesByExtensionCaseInsensitively() {
        for name in ["a.png", "b.JPG", "c.jpeg", "d.gif", "e.webp"] {
            let a = artifact(name)
            XCTAssertTrue(a.isImage, name)
            XCTAssertFalse(a.isVideo || a.isModel || a.isDocument, name)
        }
        for name in ["demo.mp4", "clip.M4V", "screen.mov"] {
            let a = artifact(name)
            XCTAssertTrue(a.isVideo, name)
            XCTAssertFalse(a.isImage || a.isModel || a.isDocument, name)
        }
        for name in ["chair.usdz", "mesh.OBJ", "part.stl", "scan.ply"] {
            let a = artifact(name)
            XCTAssertTrue(a.isModel, name)
            XCTAssertFalse(a.isImage || a.isVideo || a.isDocument, name)
        }
        for name in ["report.md", "notes.markdown", "a.txt", "run.log", "t.csv", "d.json", "p.pdf"] {
            let a = artifact(name)
            XCTAssertTrue(a.isDocument, name)
            XCTAssertTrue(a.opensInGallery, name)
        }
        XCTAssertFalse(artifact("archive.zip").opensInGallery)
        XCTAssertFalse(artifact("noextension").opensInGallery)
        XCTAssertTrue(artifact("p.pdf").isPDF)
        XCTAssertEqual(artifact("t.csv").documentSymbol, "tablecells")
        XCTAssertEqual(artifact("r.md").documentSymbol, "doc.richtext")
    }

    /// `add_to_gallery` with `replace` keeps the name: the id stays, the
    /// version (which keys thumbnails and viewers) must change.
    func testReplacedFileKeepsIDButChangesVersion() {
        let before = artifact("demo.mp4", size: 10)
        let resized = artifact("demo.mp4", size: 11)
        let touched = artifact("demo.mp4", modified: Date(timeIntervalSince1970: 2_000))
        XCTAssertEqual(before.id, resized.id)
        XCTAssertNotEqual(before.versionID, resized.versionID)
        XCTAssertNotEqual(before.versionID, touched.versionID)
        XCTAssertEqual(before.versionID, artifact("demo.mp4").versionID)
    }

    func testMarkdownBlocks() {
        let source = """
        # Title
        Some *text*
        continues here.

        - one
          - nested
        2. two
        ```
        let x = 1
        ```
        > quoted
        ---
        """
        XCTAssertEqual(GalleryMarkdownBlock.parse(source), [
            .heading(level: 1, text: "Title"),
            .paragraph("Some *text* continues here."),
            .listItem(marker: "•", indent: 0, text: "one"),
            .listItem(marker: "•", indent: 1, text: "nested"),
            .listItem(marker: "2.", indent: 0, text: "two"),
            .code("let x = 1"),
            .quote("quoted"),
            .rule,
        ])
    }

    func testCSVParsing() {
        let rows = SessionArtifactDocumentLoader.parseCSV(
            "a,b\r\n\"x, y\",\"say \"\"hi\"\"\"\n1,2",
            rowLimit: 100
        )
        XCTAssertEqual(rows, [["a", "b"], ["x, y", "say \"hi\""], ["1", "2"]])
        XCTAssertNil(SessionArtifactDocumentLoader.parseCSV("a,\"open", rowLimit: 100))
        XCTAssertEqual(
            SessionArtifactDocumentLoader.parseCSV("1\n2\n3\n", rowLimit: 2)?.count,
            2
        )
    }

    func testPrettyJSONFallsBackToSource() {
        XCTAssertEqual(SessionArtifactDocumentLoader.prettyJSON("not json"), "not json")
        XCTAssertTrue(SessionArtifactDocumentLoader.prettyJSON("{\"a\":1}").contains("\n"))
    }

    /// The thumbnail paths run real SceneKit / PDFKit on tiny fixtures, so a
    /// format regression shows up here rather than as a blank tile.
    func testModelAndPDFThumbnails() throws {
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("unpeel-gallery-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir) }

        let obj = dir.appendingPathComponent("tri.obj")
        try "v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n".write(to: obj, atomically: true, encoding: .utf8)
        // Binary STL: 80-byte header, triangle count, one 50-byte facet.
        // (Model I/O rejects an ASCII STL this tiny as "too small".)
        let stl = dir.appendingPathComponent("tri.stl")
        var stlData = Data(count: 80)
        withUnsafeBytes(of: UInt32(1).littleEndian) { stlData.append(contentsOf: $0) }
        for value: Float in [0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 1, 0] {
            withUnsafeBytes(of: value.bitPattern.littleEndian) { stlData.append(contentsOf: $0) }
        }
        stlData.append(contentsOf: [0, 0])
        try stlData.write(to: stl)
        XCTAssertNotNil(SessionArtifactMediaLoader.loadScene(url: obj))
        XCTAssertNotNil(SessionArtifactMediaLoader.loadScene(url: stl))
        XCTAssertNil(SessionArtifactMediaLoader.loadScene(url: dir.appendingPathComponent("missing.ply")))
        if MTLCreateSystemDefaultDevice() != nil {
            let image = SessionArtifactMediaLoader.modelThumbnail(url: obj, pixelSize: 64)
            XCTAssertEqual(image?.width, 64)
        }

        let pdf = dir.appendingPathComponent("page.pdf")
        var box = CGRect(x: 0, y: 0, width: 200, height: 100)
        let context = try XCTUnwrap(CGContext(pdf as CFURL, mediaBox: &box, nil))
        context.beginPDFPage(nil)
        context.fill(CGRect(x: 10, y: 10, width: 50, height: 50))
        context.endPDFPage()
        context.closePDF()
        XCTAssertNotNil(SessionArtifactDocumentLoader.pdfThumbnail(url: pdf, maxDim: 64))
    }
}
