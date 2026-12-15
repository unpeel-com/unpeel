import Foundation
import PDFKit
import SwiftUI
import UIKit

// Read-only document viewers for the session's Artifacts: Markdown, plain
// text/logs, JSON, CSV, and PDF the agent publishes with
// `artifacts add_to_gallery`. Product rule: viewing only, never editing.

enum GalleryDocumentType: Equatable, Sendable {
    case markdown
    case text
    case json
    case csv
    case pdf

    static func classify(name: String) -> GalleryDocumentType? {
        switch (name as NSString).pathExtension.lowercased() {
        case "md", "markdown": .markdown
        case "txt", "log": .text
        case "json": .json
        case "csv": .csv
        case "pdf": .pdf
        default: nil
        }
    }

    var systemImage: String {
        switch self {
        case .markdown: "doc.richtext"
        case .text, .json: "doc.text"
        case .csv: "tablecells"
        case .pdf: "doc"
        }
    }

    var accessibilityName: String {
        switch self {
        case .markdown: "Markdown document"
        case .text: "Text document"
        case .json: "JSON document"
        case .csv: "CSV table"
        case .pdf: "PDF document"
        }
    }
}

// MARK: - Markdown blocks

/// A deliberately small block model: headings, list items, quotes, rules,
/// fenced code, and paragraphs. Inline markup inside each block is left to
/// `AttributedString(markdown:)`.
enum GalleryMarkdownBlock: Equatable {
    case heading(level: Int, text: String)
    case listItem(marker: String, text: String, indent: Int)
    case quote(String)
    case code(String)
    case rule
    case paragraph(String)

    static func parse(_ source: String) -> [GalleryMarkdownBlock] {
        var blocks: [GalleryMarkdownBlock] = []
        var paragraph: [String] = []
        var code: [String]?

        func flushParagraph() {
            if !paragraph.isEmpty {
                blocks.append(.paragraph(paragraph.joined(separator: "\n")))
                paragraph = []
            }
        }

        for rawLine in source.split(separator: "\n", omittingEmptySubsequences: false) {
            let line = rawLine.hasSuffix("\r") ? String(rawLine.dropLast()) : String(rawLine)
            let trimmed = line.trimmingCharacters(in: .whitespaces)

            if var lines = code {
                if trimmed.hasPrefix("```") || trimmed.hasPrefix("~~~") {
                    blocks.append(.code(lines.joined(separator: "\n")))
                    code = nil
                } else {
                    lines.append(line)
                    code = lines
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
            if let heading = Self.heading(trimmed) {
                flushParagraph()
                blocks.append(heading)
                continue
            }
            if ["---", "***", "___"].contains(trimmed.replacingOccurrences(of: " ", with: "")) {
                flushParagraph()
                blocks.append(.rule)
                continue
            }
            if trimmed.hasPrefix(">") {
                flushParagraph()
                let text = trimmed.dropFirst().trimmingCharacters(in: .whitespaces)
                if case .quote(let previous)? = blocks.last {
                    blocks[blocks.count - 1] = .quote(previous + "\n" + text)
                } else {
                    blocks.append(.quote(text))
                }
                continue
            }
            if let item = Self.listItem(line) {
                flushParagraph()
                blocks.append(item)
                continue
            }
            paragraph.append(trimmed)
        }
        if let code { blocks.append(.code(code.joined(separator: "\n"))) }
        flushParagraph()
        return blocks
    }

    private static func heading(_ trimmed: String) -> GalleryMarkdownBlock? {
        let hashes = trimmed.prefix { $0 == "#" }.count
        guard (1 ... 6).contains(hashes) else { return nil }
        let rest = trimmed.dropFirst(hashes)
        guard rest.isEmpty || rest.first == " " else { return nil }
        var text = rest.trimmingCharacters(in: .whitespaces)
        // Optional closing hashes ("## Title ##").
        while text.hasSuffix("#") { text.removeLast() }
        return .heading(level: hashes, text: text.trimmingCharacters(in: .whitespaces))
    }

    private static func listItem(_ line: String) -> GalleryMarkdownBlock? {
        let leading = line.prefix { $0 == " " || $0 == "\t" }
        let indentWidth = leading.reduce(0) { $0 + ($1 == "\t" ? 4 : 1) }
        let body = line.dropFirst(leading.count)
        if let first = body.first, "-*+".contains(first), body.dropFirst().first == " " {
            var text = String(body.dropFirst(2))
            var marker = "•"
            if text.hasPrefix("[ ] ") { marker = "☐"; text.removeFirst(4) }
            else if text.lowercased().hasPrefix("[x] ") { marker = "☑"; text.removeFirst(4) }
            return .listItem(marker: marker, text: text, indent: indentWidth / 2)
        }
        let digits = body.prefix { $0.isASCII && $0.isNumber }
        if !digits.isEmpty, digits.count <= 9 {
            let after = body.dropFirst(digits.count)
            if let delimiter = after.first, delimiter == "." || delimiter == ")", after.dropFirst().first == " " {
                return .listItem(
                    marker: "\(digits)\(delimiter)",
                    text: String(after.dropFirst(2)),
                    indent: indentWidth / 2
                )
            }
        }
        return nil
    }
}

// MARK: - CSV

enum GalleryCSV {
    /// RFC 4180-ish: quoted fields with `""` escapes and embedded newlines.
    /// Returns nil for input that is clearly not a table (unterminated quote).
    static func parse(_ text: String, maxRows: Int) -> (rows: [[String]], truncated: Bool)? {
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

        while let char = next() {
            if inQuotes {
                if char == "\"" {
                    if let following = next() {
                        if following == "\"" { field.append("\"") } else { inQuotes = false; pending = following }
                    } else {
                        inQuotes = false
                    }
                } else {
                    field.append(char)
                }
                continue
            }
            switch char {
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
                if rows.count >= maxRows {
                    return (rows, iterator.next() != nil || pending != nil)
                }
            default:
                field.append(char)
            }
        }
        if inQuotes { return nil }
        if !field.isEmpty || !row.isEmpty {
            row.append(field)
            rows.append(row)
        }
        return (rows, false)
    }
}

// MARK: - Viewer

/// What the text-based viewers render, prepared off the main thread.
enum GalleryDocumentContent {
    case markdown([GalleryMarkdownBlock], truncated: Bool)
    case monospaced(String, truncated: Bool)
    case table([[String]], truncated: Bool)

    /// Text documents are shown from the first `maximumBytes`; anything past
    /// that is noted, not rendered (a phone can't usefully scroll a 200 MB log).
    static let maximumBytes = 2 * 1024 * 1024
    static let maximumCSVRows = 500

    static func load(url: URL, type: GalleryDocumentType) throws -> GalleryDocumentContent {
        let handle = try FileHandle(forReadingFrom: url)
        defer { try? handle.close() }
        let data = try handle.read(upToCount: maximumBytes + 1) ?? Data()
        let truncated = data.count > maximumBytes
        let text = String(decoding: data.prefix(maximumBytes), as: UTF8.self)
        switch type {
        case .markdown:
            return .markdown(GalleryMarkdownBlock.parse(text), truncated: truncated)
        case .json:
            if !truncated,
               let object = try? JSONSerialization.jsonObject(with: data, options: [.fragmentsAllowed]),
               let pretty = try? JSONSerialization.data(
                   withJSONObject: object,
                   options: [.prettyPrinted, .sortedKeys, .withoutEscapingSlashes, .fragmentsAllowed]
               ) {
                return .monospaced(String(decoding: pretty, as: UTF8.self), truncated: false)
            }
            return .monospaced(text, truncated: truncated)
        case .csv:
            if let parsed = GalleryCSV.parse(text, maxRows: maximumCSVRows), !parsed.rows.isEmpty {
                return .table(parsed.rows, truncated: truncated || parsed.truncated)
            }
            return .monospaced(text, truncated: truncated)
        case .text, .pdf:
            return .monospaced(text, truncated: truncated)
        }
    }
}

struct GalleryDocumentView: View {
    let url: URL
    let type: GalleryDocumentType

    @State private var content: GalleryDocumentContent?
    @State private var failed = false

    var body: some View {
        Group {
            if type == .pdf {
                GalleryPDFView(url: url)
            } else if let content {
                rendered(content)
            } else if failed {
                Text("Couldn't open this document")
                    .font(.system(size: 14))
                    .foregroundStyle(.white.opacity(0.6))
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
            } else {
                ProgressView().tint(.white)
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
            }
        }
        .task(id: url) {
            guard type != .pdf else { return }
            let url = url
            let type = type
            let loaded = await Task.detached(priority: .userInitiated) {
                try? GalleryDocumentContent.load(url: url, type: type)
            }.value
            if let loaded { content = loaded } else { failed = true }
        }
    }

    @ViewBuilder
    private func rendered(_ content: GalleryDocumentContent) -> some View {
        switch content {
        case .markdown(let blocks, let truncated):
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 10) {
                    ForEach(Array(blocks.enumerated()), id: \.offset) { _, block in
                        markdownBlock(block)
                    }
                    if truncated { truncationNote }
                }
                .padding(16)
                .frame(maxWidth: .infinity, alignment: .leading)
            }
            .textSelection(.enabled)
        case .monospaced(let text, let truncated):
            ScrollView([.vertical, .horizontal]) {
                VStack(alignment: .leading, spacing: 10) {
                    Text(text)
                        .font(.system(size: 12, design: .monospaced))
                        .foregroundStyle(.white.opacity(0.88))
                        .fixedSize(horizontal: true, vertical: false)
                    if truncated { truncationNote }
                }
                .padding(16)
            }
            .textSelection(.enabled)
        case .table(let rows, let truncated):
            GalleryCSVTable(rows: rows, truncated: truncated)
        }
    }

    @ViewBuilder
    private func markdownBlock(_ block: GalleryMarkdownBlock) -> some View {
        switch block {
        case .heading(let level, let text):
            inline(text)
                .font(.system(size: [24, 20, 17.5, 16, 15, 14][min(level, 6) - 1], weight: .bold))
                .foregroundStyle(.white)
                .padding(.top, level <= 2 ? 6 : 2)
        case .listItem(let marker, let text, let indent):
            HStack(alignment: .firstTextBaseline, spacing: 6) {
                Text(marker)
                    .font(.system(size: 15).monospacedDigit())
                    .foregroundStyle(.white.opacity(0.6))
                inline(text)
                    .font(.system(size: 15))
                    .foregroundStyle(.white.opacity(0.9))
            }
            .padding(.leading, CGFloat(min(indent, 6)) * 16)
        case .quote(let text):
            inline(text)
                .font(.system(size: 15))
                .foregroundStyle(.white.opacity(0.7))
                .padding(.leading, 12)
                .overlay(alignment: .leading) {
                    Rectangle().fill(.white.opacity(0.25)).frame(width: 3)
                }
        case .code(let text):
            ScrollView(.horizontal) {
                Text(text)
                    .font(.system(size: 12.5, design: .monospaced))
                    .foregroundStyle(.white.opacity(0.88))
                    .padding(10)
            }
            .background(Color.white.opacity(0.07), in: RoundedRectangle(cornerRadius: 8))
        case .rule:
            Rectangle().fill(.white.opacity(0.18)).frame(height: 1)
        case .paragraph(let text):
            inline(text)
                .font(.system(size: 15))
                .foregroundStyle(.white.opacity(0.9))
        }
    }

    private func inline(_ text: String) -> Text {
        if let attributed = try? AttributedString(
            markdown: text,
            options: .init(interpretedSyntax: .inlineOnlyPreservingWhitespace)
        ) {
            return Text(attributed)
        }
        return Text(text)
    }

    private var truncationNote: some View {
        Text("Showing the first \(GalleryMediaFormat.bytes(UInt64(GalleryDocumentContent.maximumBytes))). Share the file to see all of it.")
            .font(.system(size: 12, weight: .medium))
            .foregroundStyle(.white.opacity(0.5))
    }
}

/// Read-only grid: first row styled as the header, columns sized to their
/// content (capped), scrolls both ways.
private struct GalleryCSVTable: View {
    let rows: [[String]]
    let truncated: Bool

    private var columnWidths: [CGFloat] {
        let columns = rows.map(\.count).max() ?? 0
        return (0 ..< columns).map { column in
            let longest = rows.prefix(200).map { column < $0.count ? $0[column].count : 0 }.max() ?? 0
            return min(max(CGFloat(longest) * 7.4 + 16, 44), 260)
        }
    }

    var body: some View {
        let widths = columnWidths
        ScrollView([.vertical, .horizontal]) {
            LazyVStack(alignment: .leading, spacing: 0) {
                ForEach(Array(rows.enumerated()), id: \.offset) { index, row in
                    HStack(spacing: 0) {
                        ForEach(Array(widths.enumerated()), id: \.offset) { column, width in
                            Text(column < row.count ? row[column] : "")
                                .font(.system(size: 12, weight: index == 0 ? .semibold : .regular, design: .monospaced))
                                .foregroundStyle(.white.opacity(index == 0 ? 0.95 : 0.82))
                                .lineLimit(3)
                                .frame(width: width, alignment: .leading)
                                .padding(.horizontal, 6)
                                .padding(.vertical, 5)
                                .overlay(alignment: .trailing) {
                                    Rectangle().fill(.white.opacity(0.08)).frame(width: 1)
                                }
                        }
                    }
                    .background(index == 0 ? Color.white.opacity(0.10) : (index.isMultiple(of: 2) ? Color.white.opacity(0.03) : .clear))
                }
                if truncated {
                    Text("Showing the first \(rows.count) rows. Share the file to see all of it.")
                        .font(.system(size: 12, weight: .medium))
                        .foregroundStyle(.white.opacity(0.5))
                        .padding(12)
                }
            }
            .padding(.vertical, 8)
        }
        .textSelection(.enabled)
    }
}

private struct GalleryPDFView: UIViewRepresentable {
    let url: URL

    func makeUIView(context: Context) -> PDFView {
        let view = PDFView()
        view.autoScales = true
        view.displayMode = .singlePageContinuous
        view.displayDirection = .vertical
        view.backgroundColor = UIColor(white: 0.08, alpha: 1)
        view.document = PDFDocument(url: url)
        return view
    }

    func updateUIView(_ view: PDFView, context: Context) {
        if view.document?.documentURL != url {
            view.document = PDFDocument(url: url)
        }
    }
}
