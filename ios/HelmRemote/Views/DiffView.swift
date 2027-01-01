import HelmRemoteCore
import SwiftUI

/// Changed lines, wrapped to fit a phone.
struct DiffView: View {
    let lines: [DiffLine]
    /// Show only this many, such as in a card.
    var limit: Int?

    var body: some View {
        let shown = limit.map { min($0, lines.count) } ?? lines.count
        LazyVStack(spacing: 0) {
            // A change that's shown doesn't change: a line's place is who it is.
            ForEach(0..<shown, id: \.self) { index in
                DiffLineView(line: lines[index])
            }
            if shown < lines.count {
                Text("\(lines.count - shown) more lines")
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .padding(8)
            }
        }
    }
}

private struct DiffLineView: View {
    let line: DiffLine

    var body: some View {
        switch line.kind {
        case .hunk, .note:
            Text(line.text)
                .font(.caption2.monospaced())
                .foregroundStyle(.secondary)
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(.horizontal, 10)
                .padding(.vertical, 5)
                .background(.quaternary.opacity(0.4))
        case .context, .added, .removed:
            HStack(alignment: .firstTextBaseline, spacing: 8) {
                Text(verbatim: (line.new ?? line.old).map(String.init) ?? "")
                    .foregroundStyle(.tertiary)
                    .frame(minWidth: 26, alignment: .trailing)
                    .accessibilityHidden(true)
                Text(verbatim: line.kind.sign)
                    .foregroundStyle(line.kind.tint)
                    .accessibilityLabel(line.kind.label)
                // An empty text has no baseline to line up with.
                Text(line.text.isEmpty ? " " : line.text)
                    .frame(maxWidth: .infinity, alignment: .leading)
            }
            .font(.caption.monospaced())
            .padding(.horizontal, 6)
            .padding(.vertical, 1.5)
            .background(line.kind.background)
        }
    }
}

extension LineKind {
    fileprivate var sign: String {
        switch self {
        case .added: "+"
        case .removed: "−"
        default: " "
        }
    }

    fileprivate var label: LocalizedStringKey {
        switch self {
        case .added: "Added"
        case .removed: "Removed"
        default: "Unchanged"
        }
    }

    fileprivate var tint: Color {
        switch self {
        case .added: .green
        case .removed: .red
        default: .secondary
        }
    }

    fileprivate var background: Color {
        switch self {
        case .added: .helmAdded
        case .removed: .helmRemoved
        default: .clear
        }
    }
}
