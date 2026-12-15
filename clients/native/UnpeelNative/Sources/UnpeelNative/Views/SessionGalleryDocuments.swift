//
//  SessionGalleryDocuments.swift
//  UnpeelNative
//
//  Read-only document viewing for Artifacts (SessionGalleryPanel): the
//  reports, notes, logs, tables, and PDFs an agent publishes with
//  `artifacts add_to_gallery`. Every view here is for reading what the
//  agent made — selectable, never editable — because Unpeel grows no
//  editor affordances. Inputs are bounded so a huge log cannot stall the
//  popover.
//

import AppKit
import PDFKit
import SwiftUI

extension SessionArtifact {
    var isPDF: Bool { fileExtension == "pdf" }
    var isMarkdown: Bool { ["md", "markdown"].contains(fileExtension) }
    var isCSV: Bool { fileExtension == "csv" }
    var isJSON: Bool { fileExtension == "json" }

    /// Tile and fallback glyph for a document, by type.
    var documentSymbol: String {
        if isMarkdown { return "doc.richtext" }
        if isCSV { return "tablecells" }
        if isPDF { return "doc" }
        return "doc.text"
    }
}

enum SessionArtifactDocumentLoader {
    /// Text files past this are shown truncated, with a note; the whole file
    /// is still one Reveal in Finder away.
    static let textByteLimit = 4 * 1024 * 1024
    /// Markdown renders through attributed strings, which cost far more per
    /// byte than plain text.
    static let markdownByteLimit = 512 * 1024
    static let csvRowLimit = 1000

    /// First page of a PDF, for the grid tile.
    nonisolated static func pdfThumbnail(url: URL, maxDim: Int) -> CGImage? {
        guard let page = PDFDocument(url: url)?.page(at: 0) else { return nil }
        let image = page.thumbnail(of: CGSize(width: maxDim, height: maxDim), for: .mediaBox)
        return image.cgImage(forProposedRect: nil, context: nil, hints: nil)
    }

    /// Read at most `limit` bytes as UTF-8 (lossy, so a binary-ish log still
    /// shows). `truncated` reports whether the file had more.
    nonisolated static func readText(url: URL, limit: Int) -> (text: String, truncated: Bool)? {
        guard let handle = try? FileHandle(forReadingFrom: url) else { return nil }
        defer { try? handle.close() }
        guard let data = try? handle.read(upToCount: limit + 1) else { return nil }
        let truncated = data.count > limit
        let body = truncated ? data.prefix(limit) : data
        return (String(decoding: body, as: UTF8.self), truncated)
    }

    /// Pretty-print JSON when it parses; otherwise the text as published.
    nonisolated static func prettyJSON(_ text: String) -> String {
        guard let data = text.data(using: .utf8),
              let object = try? JSONSerialization.jsonObject(with: data, options: [.fragmentsAllowed]),
              let pretty = try? JSONSerialization.data(
                  withJSONObject: object,
                  options: [.prettyPrinted, .withoutEscapingSlashes, .fragmentsAllowed]
              )
        else { return text }
        return String(decoding: pretty, as: UTF8.self)
    }

    /// RFC 4180-ish CSV: quoted fields, doubled quotes, CRLF or LF rows.
    /// Nil when the text has an unterminated quote, so the viewer falls back
    /// to plain text instead of a misleading table.
    nonisolated static func parseCSV(_ text: String, rowLimit: Int) -> [[String]]? {
        var rows: [[String]] = []
        var row: [String] = []
        var field = ""
        var inQuotes = false
        var iterator = text.makeIterator()
        var pending: Character?
        func next() -> Character? {
            if let p = pending { pending = nil; return p }
            return iterator.next()
        }
        while let ch = next() {
            if inQuotes {
                if ch == "\"" {
                    if let following = next() {
                        if following == "\"" { field.append("\"") } else {
                            inQuotes = false
                            pending = following
                        }
                    } else {
                        inQuotes = false
                    }
                } else {
                    field.append(ch)
                }
                continue
            }
            switch ch {
            case "\"" where field.isEmpty:
                inQuotes = true
            case ",":
                row.append(field)
                field = ""
            case "\n", "\r\n", "\r":
                row.append(field)
                field = ""
                rows.append(row)
                row = []
                if rows.count >= rowLimit { return rows }
            default:
                field.append(ch)
            }
        }
        if inQuotes { return nil }
        if !field.isEmpty || !row.isEmpty {
            row.append(field)
            rows.append(row)
        }
        return rows.isEmpty ? nil : rows
    }
}

// MARK: - Markdown blocks

/// The block structure the viewer renders: enough Markdown to read an
/// agent's report the way it was written, not a full CommonMark engine.
/// Inline syntax inside each block goes through `AttributedString(markdown:)`.
enum GalleryMarkdownBlock: Equatable {
    case heading(level: Int, text: String)
    case listItem(marker: String, indent: Int, text: String)
    case code(String)
    case quote(String)
    case rule
    case paragraph(String)

    static func parse(_ source: String) -> [GalleryMarkdownBlock] {
        var blocks: [GalleryMarkdownBlock] = []
        var paragraph: [String] = []
        var code: [String]?

        func flushParagraph() {
            guard !paragraph.isEmpty else { return }
            blocks.append(.paragraph(paragraph.joined(separator: " ")))
            paragraph = []
        }

        for rawLine in source.components(separatedBy: .newlines) {
            let trimmed = rawLine.trimmingCharacters(in: .whitespaces)
            if var open = code {
                if trimmed.hasPrefix("```") || trimmed.hasPrefix("~~~") {
                    blocks.append(.code(open.joined(separator: "\n")))
                    code = nil
                } else {
                    open.append(rawLine)
                    code = open
                }
                continue
            }
            if trimmed.hasPrefix("```") || trimmed.hasPrefix("~~~") {
                flushParagraph()
                code = []
                continue
            }
            if trimmed.isEmpty {
                flushParagraph()
                continue
            }
            if let heading = headingMatch(trimmed) {
                flushParagraph()
                blocks.append(heading)
                continue
            }
            if trimmed.count >= 3,
               let first = trimmed.first, "-*_".contains(first),
               trimmed.allSatisfy({ $0 == first || $0 == " " }) {
                flushParagraph()
                blocks.append(.rule)
                continue
            }
            if let item = listItemMatch(rawLine) {
                flushParagraph()
                blocks.append(item)
                continue
            }
            if trimmed.hasPrefix(">") {
                flushParagraph()
                let body = trimmed.dropFirst().trimmingCharacters(in: .whitespaces)
                if case .quote(let previous)? = blocks.last {
                    blocks[blocks.count - 1] = .quote(previous + " " + body)
                } else {
                    blocks.append(.quote(body))
                }
                continue
            }
            paragraph.append(trimmed)
        }
        if let open = code { blocks.append(.code(open.joined(separator: "\n"))) }
        flushParagraph()
        return blocks
    }

    private static func headingMatch(_ line: String) -> GalleryMarkdownBlock? {
        let hashes = line.prefix(while: { $0 == "#" }).count
        guard (1...6).contains(hashes) else { return nil }
        let rest = line.dropFirst(hashes)
        guard rest.isEmpty || rest.first == " " else { return nil }
        let text = rest.trimmingCharacters(in: .whitespaces)
            .trimmingCharacters(in: CharacterSet(charactersIn: "#"))
            .trimmingCharacters(in: .whitespaces)
        return .heading(level: hashes, text: text)
    }

    private static func listItemMatch(_ line: String) -> GalleryMarkdownBlock? {
        let indent = line.prefix(while: { $0 == " " || $0 == "\t" }).count
        let body = line.dropFirst(indent)
        if let first = body.first, "-*+".contains(first),
           body.dropFirst().first == " " {
            return .listItem(
                marker: "•",
                indent: indent / 2,
                text: body.dropFirst(2).trimmingCharacters(in: .whitespaces)
            )
        }
        let digits = body.prefix(while: \.isNumber)
        guard !digits.isEmpty, digits.count <= 9 else { return nil }
        let afterDigits = body.dropFirst(digits.count)
        guard let delimiter = afterDigits.first, delimiter == "." || delimiter == ")",
              afterDigits.dropFirst().first == " "
        else { return nil }
        return .listItem(
            marker: "\(digits).",
            indent: indent / 2,
            text: afterDigits.dropFirst(2).trimmingCharacters(in: .whitespaces)
        )
    }
}

/// Renders parsed blocks into one attributed string so the whole document
/// selects and copies as a unit in a read-only text view.
@MainActor
enum GalleryMarkdownRenderer {
    static func render(_ blocks: [GalleryMarkdownBlock]) -> NSAttributedString {
        let out = NSMutableAttributedString()
        let body = NSFont.systemFont(ofSize: 12.5)
        let mono = NSFont.monospacedSystemFont(ofSize: 11.5, weight: .regular)
        for (index, block) in blocks.enumerated() {
            let style = NSMutableParagraphStyle()
            style.paragraphSpacing = 8
            style.lineSpacing = 2
            var piece: NSAttributedString
            switch block {
            case .heading(let level, let text):
                let size: CGFloat = [20, 17, 15, 13.5, 12.5, 12.5][level - 1]
                style.paragraphSpacingBefore = index == 0 ? 0 : 6
                piece = inline(text, font: NSFont.systemFont(ofSize: size, weight: .bold))
            case .listItem(let marker, let indent, let text):
                let lead = CGFloat(indent) * 16
                style.firstLineHeadIndent = lead
                style.headIndent = lead + 18
                style.tabStops = [NSTextTab(textAlignment: .left, location: lead + 18)]
                style.paragraphSpacing = 3
                let line = NSMutableAttributedString(
                    string: "\(marker)\t",
                    attributes: [.font: body, .foregroundColor: NSColor.secondaryLabelColor]
                )
                line.append(inline(text, font: body))
                piece = line
            case .code(let text):
                piece = NSAttributedString(string: text, attributes: [
                    .font: mono,
                    .foregroundColor: NSColor.labelColor,
                    .backgroundColor: NSColor.labelColor.withAlphaComponent(0.06),
                ])
            case .quote(let text):
                style.firstLineHeadIndent = 12
                style.headIndent = 12
                let quote = NSMutableAttributedString(attributedString: inline(text, font: body))
                quote.addAttribute(
                    .foregroundColor,
                    value: NSColor.secondaryLabelColor,
                    range: NSRange(location: 0, length: quote.length)
                )
                piece = quote
            case .rule:
                style.alignment = .center
                piece = NSAttributedString(string: "———", attributes: [
                    .font: body, .foregroundColor: NSColor.tertiaryLabelColor,
                ])
            case .paragraph(let text):
                piece = inline(text, font: body)
            }
            let paragraph = NSMutableAttributedString(attributedString: piece)
            if index < blocks.count - 1 {
                paragraph.append(NSAttributedString(string: "\n", attributes: [.font: body]))
            }
            paragraph.addAttribute(
                .paragraphStyle,
                value: style,
                range: NSRange(location: 0, length: paragraph.length)
            )
            out.append(paragraph)
        }
        return out
    }

    /// Inline Markdown (emphasis, code spans, links, strikethrough) mapped
    /// onto AppKit fonts and attributes; plain text when it doesn't parse.
    private static func inline(_ text: String, font: NSFont) -> NSAttributedString {
        let base: [NSAttributedString.Key: Any] = [.font: font, .foregroundColor: NSColor.labelColor]
        guard let parsed = try? AttributedString(
            markdown: text,
            options: .init(interpretedSyntax: .inlineOnlyPreservingWhitespace)
        ) else {
            return NSAttributedString(string: text, attributes: base)
        }
        let out = NSMutableAttributedString()
        for run in parsed.runs {
            var attributes = base
            let intent = run.inlinePresentationIntent ?? []
            var traits: NSFontDescriptor.SymbolicTraits = []
            if intent.contains(.stronglyEmphasized) { traits.insert(.bold) }
            if intent.contains(.emphasized) { traits.insert(.italic) }
            var runFont = font
            if intent.contains(.code) {
                runFont = NSFont.monospacedSystemFont(ofSize: font.pointSize - 1, weight: .regular)
                attributes[.backgroundColor] = NSColor.labelColor.withAlphaComponent(0.06)
            }
            if !traits.isEmpty {
                let descriptor = runFont.fontDescriptor.withSymbolicTraits(
                    runFont.fontDescriptor.symbolicTraits.union(traits)
                )
                runFont = NSFont(descriptor: descriptor, size: runFont.pointSize) ?? runFont
            }
            attributes[.font] = runFont
            if intent.contains(.strikethrough) {
                attributes[.strikethroughStyle] = NSUnderlineStyle.single.rawValue
            }
            if let link = run.link {
                attributes[.link] = link
            }
            out.append(NSAttributedString(
                string: String(parsed[run.range].characters),
                attributes: attributes
            ))
        }
        return out
    }
}

// MARK: - Viewer

/// The detail view for a document artifact. Loads off the main thread,
/// shows a spinner in the same frame meanwhile, and keeps everything
/// read-only. Callers key it with `.id(artifact.versionID)` so a replaced
/// file reloads.
struct GalleryDocumentViewer: View {
    let artifact: SessionArtifact

    private enum Content {
        case pdf(URL)
        case text(String, truncated: Bool)
        case attributed(NSAttributedString, truncated: Bool)
        case table([[String]], truncated: Bool)
        case failed
    }

    @State private var content: Content?

    var body: some View {
        ZStack {
            switch content {
            case nil:
                ProgressView()
                    .controlSize(.small)
            case .pdf(let url):
                GalleryPDFView(url: url)
            case .text(let text, let truncated):
                framed(truncated: truncated) {
                    GalleryReadOnlyTextView(
                        content: NSAttributedString(string: text, attributes: [
                            .font: NSFont.monospacedSystemFont(ofSize: 11.5, weight: .regular),
                            .foregroundColor: NSColor.labelColor,
                        ])
                    )
                }
            case .attributed(let text, let truncated):
                framed(truncated: truncated) {
                    GalleryReadOnlyTextView(content: text)
                }
            case .table(let rows, let truncated):
                framed(truncated: truncated) {
                    GalleryCSVTable(rows: rows)
                }
            case .failed:
                VStack(spacing: 6) {
                    Image(systemName: artifact.documentSymbol)
                        .font(.system(size: 26, weight: .light))
                    Text("This document could not be displayed")
                        .font(.system(size: 11, weight: .medium))
                }
                .foregroundStyle(Theme.mutedForeground)
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .task { await load() }
    }

    @ViewBuilder
    private func framed<V: View>(truncated: Bool, @ViewBuilder _ view: () -> V) -> some View {
        VStack(spacing: 0) {
            view()
            if truncated {
                Text("Showing the beginning of a large file — Reveal in Finder for all of it.")
                    .font(.system(size: 10.5))
                    .foregroundStyle(Theme.mutedForeground)
                    .padding(.vertical, 5)
            }
        }
        .background(Theme.foreground.opacity(0.04))
        .clipShape(RoundedRectangle(cornerRadius: 8, style: .continuous))
    }

    private func load() async {
        let url = artifact.url
        if artifact.isPDF {
            content = .pdf(url)
            return
        }
        let limit = artifact.isMarkdown
            ? SessionArtifactDocumentLoader.markdownByteLimit
            : SessionArtifactDocumentLoader.textByteLimit
        let isJSON = artifact.isJSON
        let isCSV = artifact.isCSV
        let isMarkdown = artifact.isMarkdown
        enum Loaded: Sendable {
            case text(String, Bool)
            case table([[String]], Bool)
            case blocks([GalleryMarkdownBlock], Bool)
        }
        let loaded: Loaded? = await Task.detached(priority: .userInitiated) {
            guard let (text, truncated) = SessionArtifactDocumentLoader.readText(url: url, limit: limit)
            else { return nil }
            if isMarkdown {
                return .blocks(GalleryMarkdownBlock.parse(text), truncated)
            }
            if isCSV,
               let rows = SessionArtifactDocumentLoader.parseCSV(
                   text, rowLimit: SessionArtifactDocumentLoader.csvRowLimit
               ) {
                let more = truncated || rows.count >= SessionArtifactDocumentLoader.csvRowLimit
                return .table(rows, more)
            }
            if isJSON, !truncated {
                return .text(SessionArtifactDocumentLoader.prettyJSON(text), false)
            }
            return .text(text, truncated)
        }.value
        guard !Task.isCancelled else { return }
        switch loaded {
        case nil:
            content = .failed
        case .text(let text, let truncated)?:
            content = .text(text, truncated: truncated)
        case .table(let rows, let truncated)?:
            content = .table(rows, truncated: truncated)
        case .blocks(let blocks, let truncated)?:
            content = .attributed(GalleryMarkdownRenderer.render(blocks), truncated: truncated)
        }
    }
}

extension GalleryMarkdownBlock: Sendable {}

/// Selectable, non-editable text view; NSTextView rather than SwiftUI Text
/// because it lays out megabytes of log without stalling.
private struct GalleryReadOnlyTextView: NSViewRepresentable {
    let content: NSAttributedString

    func makeNSView(context: Context) -> NSScrollView {
        let scroll = NSTextView.scrollableTextView()
        scroll.drawsBackground = false
        scroll.hasVerticalScroller = true
        scroll.autohidesScrollers = true
        if let text = scroll.documentView as? NSTextView {
            text.isEditable = false
            text.isSelectable = true
            text.drawsBackground = false
            text.textContainerInset = NSSize(width: 10, height: 10)
            text.isAutomaticLinkDetectionEnabled = false
            text.textStorage?.setAttributedString(content)
        }
        return scroll
    }

    func updateNSView(_ scroll: NSScrollView, context: Context) {}
}

/// PDFKit page view, scaled to the popover's width.
private struct GalleryPDFView: NSViewRepresentable {
    let url: URL

    func makeNSView(context: Context) -> PDFView {
        let view = PDFView()
        view.autoScales = true
        view.displayMode = .singlePageContinuous
        view.backgroundColor = .clear
        view.document = PDFDocument(url: url)
        return view
    }

    func updateNSView(_ view: PDFView, context: Context) {}
}

/// Plain read-only table: header row bold, fixed column widths sized from
/// the content (capped), horizontal + vertical scroll. Text is selectable
/// per cell; there is no sorting, filtering, or editing.
private struct GalleryCSVTable: View {
    let rows: [[String]]

    private var columnWidths: [CGFloat] {
        let count = rows.map(\.count).max() ?? 0
        return (0..<count).map { column in
            let longest = rows.prefix(200).map { row in
                column < row.count ? row[column].count : 0
            }.max() ?? 0
            return min(max(CGFloat(longest) * 6.6 + 16, 44), 240)
        }
    }

    var body: some View {
        let widths = columnWidths
        ScrollView([.horizontal, .vertical]) {
            LazyVStack(alignment: .leading, spacing: 0) {
                ForEach(rows.indices, id: \.self) { index in
                    HStack(spacing: 0) {
                        ForEach(widths.indices, id: \.self) { column in
                            Text(column < rows[index].count ? rows[index][column] : "")
                                .font(.system(size: 11, weight: index == 0 ? .semibold : .regular))
                                .foregroundStyle(Theme.foreground)
                                .lineLimit(1)
                                .truncationMode(.tail)
                                .padding(.horizontal, 8)
                                .frame(width: widths[column], height: 22, alignment: .leading)
                        }
                    }
                    .background(index % 2 == 1 ? Theme.foreground.opacity(0.035) : .clear)
                    .overlay(alignment: .bottom) {
                        if index == 0 {
                            Rectangle().fill(Theme.foreground.opacity(0.12)).frame(height: 1)
                        }
                    }
                }
            }
            .textSelection(.enabled)
            .padding(.vertical, 4)
        }
    }
}
