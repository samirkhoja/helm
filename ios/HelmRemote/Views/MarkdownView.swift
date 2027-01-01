import HelmRemoteCore
import SwiftUI

/// Markdown the core took apart.
struct MarkdownView: View {
    let blocks: [Block]

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            // They only change by growing at the end, so their place is who
            // they are.
            ForEach(blocks.indices, id: \.self) { index in
                BlockView(block: blocks[index])
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .textSelection(.enabled)
    }
}

private struct BlockView: View {
    let block: Block

    var body: some View {
        switch block {
        case .text(let spans, let heading, let indent, let marker, let quote):
            HStack(alignment: .firstTextBaseline, spacing: 8) {
                if let marker {
                    Text(marker)
                        .foregroundStyle(.secondary)
                        .monospacedDigit()
                }
                Text(AttributedString(spans))
                    .font(.heading(heading))
            }
            .padding(.leading, CGFloat(max(0, Int(indent) - (marker == nil ? 0 : 1))) * 18)
            .padding(.leading, quote ? 12 : 0)
            .overlay(alignment: .leading) {
                if quote {
                    Capsule().fill(.tertiary).frame(width: 3)
                }
            }
            .foregroundStyle(quote ? .secondary : .primary)
        case .code(let language, let text, let indent):
            CodeView(language: language, text: text)
                .padding(.leading, CGFloat(indent) * 18)
        case .table(let header, let rows):
            TableView(header: header, rows: rows)
        case .rule:
            Divider()
        }
    }
}

private struct CodeView: View {
    let language: String?
    let text: String

    var body: some View {
        ScrollView(.horizontal) {
            Text(text)
                .font(.footnote.monospaced())
                .padding(12)
        }
        .scrollIndicators(.hidden)
        .background(Color.helmInset, in: .rect(cornerRadius: 12))
        .contextMenu {
            Button("Copy", systemImage: "doc.on.doc") { UIPasteboard.general.string = text }
        }
        .accessibilityLabel(language.map { Text("\($0) code") } ?? Text("Code"))
        .accessibilityValue(text)
    }
}

private struct TableView: View {
    let header: Row
    let rows: [Row]

    var body: some View {
        ScrollView(.horizontal) {
            Grid(alignment: .leading, horizontalSpacing: 16, verticalSpacing: 8) {
                TableRowView(row: header)
                    .font(.footnote.weight(.semibold))
                Divider()
                ForEach(rows.indices, id: \.self) { index in
                    TableRowView(row: rows[index])
                        .font(.footnote)
                }
            }
            .padding(12)
        }
        .scrollIndicators(.hidden)
        .background(Color.helmInset, in: .rect(cornerRadius: 12))
    }
}

private struct TableRowView: View {
    let row: Row

    var body: some View {
        GridRow {
            ForEach(row.cells.indices, id: \.self) { index in
                Text(AttributedString(row.cells[index].spans))
                    .frame(maxWidth: 240, alignment: .leading)
                    .fixedSize(horizontal: false, vertical: true)
            }
        }
    }
}

extension AttributedString {
    init(_ spans: [HelmRemoteCore.Span]) {
        self.init()
        for span in spans {
            var piece = AttributedString(span.text)
            var intent: InlinePresentationIntent = []
            if span.bold { intent.insert(.stronglyEmphasized) }
            if span.italic { intent.insert(.emphasized) }
            if span.code { intent.insert(.code) }
            if span.strike { intent.insert(.strikethrough) }
            if !intent.isEmpty { piece.inlinePresentationIntent = intent }
            // The core only lets web and mail links through.
            if let link = span.link { piece.link = URL(string: link) }
            append(piece)
        }
    }
}

extension Font {
    fileprivate static func heading(_ level: UInt8) -> Font {
        switch level {
        case 0: .body
        case 1: .title2.weight(.semibold)
        case 2: .title3.weight(.semibold)
        default: .headline
        }
    }
}
