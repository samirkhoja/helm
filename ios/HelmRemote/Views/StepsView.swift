import HelmRemoteCore
import SwiftUI

/// The steps an agent took between two messages, in one line once it's past
/// them.
struct StepsView: View {
    let steps: [Entry]
    /// How the turn went, when these are all of its steps.
    let turn: String?
    let thread: String
    let isLast: Bool
    @State private var isOpen: Bool?
    @State private var shown: ShownTool?

    /// The call a sheet shows.
    struct ShownTool: Identifiable {
        let tool: Tool
        var id: String { tool.id }
    }

    var body: some View {
        // One step by itself says more than that there was one.
        let folds = steps.count > 1 || turn != nil
        let open = isOpen ?? (!folds || isLast)
        VStack(alignment: .leading, spacing: 4) {
            if folds {
                Button {
                    withAnimation(.snappy) { isOpen = !open }
                } label: {
                    HStack(spacing: 6) {
                        Text(title)
                        Image(systemName: "chevron.right")
                            .imageScale(.small)
                            .rotationEffect(.degrees(open ? 90 : 0))
                            .accessibilityHidden(true)
                    }
                    .font(.subheadline)
                    .foregroundStyle(.secondary)
                    .frame(minHeight: 32)
                    .contentShape(.rect)
                }
                .buttonStyle(.plain)
            }
            if open {
                VStack(alignment: .leading, spacing: 0) {
                    ForEach(steps) { step in
                        StepView(entry: step.body) { shown = ShownTool(tool: $0) }
                    }
                }
                .padding(.horizontal, 12)
                .padding(.vertical, 6)
                .background(Color.helmInset, in: .rect(cornerRadius: 16))
            }
        }
        .sheet(item: $shown) { shown in
            ToolSheet(tool: shown.tool, thread: thread)
        }
    }

    /// Such as "Worked for 2m, 6 steps".
    private var title: String {
        let count = String(AttributedString(localized: "^[\(steps.count) step](inflect: true)").characters)
        return turn.map { String(localized: "\($0), \(count)") } ?? count
    }
}

private struct StepView: View {
    let entry: EntryBody
    let show: (Tool) -> Void

    var body: some View {
        switch entry {
        case .tool(let tool):
            Button { show(tool) } label: { ToolRow(tool: tool) }
                .buttonStyle(.plain)
        case .thought(let text, let done):
            ThoughtRow(text: text, done: done)
        default:
            EmptyView()
        }
    }
}

private struct ThoughtRow: View {
    let text: String
    let done: Bool
    @State private var isOpen = false

    var body: some View {
        Button {
            withAnimation(.snappy) { isOpen.toggle() }
        } label: {
            HStack(alignment: .firstTextBaseline, spacing: 8) {
                Image(systemName: "sparkles")
                    .frame(width: 18)
                    .accessibilityLabel(done ? "Thought" : "Thinking")
                Text(text)
                    .lineLimit(isOpen ? nil : 1)
                    .multilineTextAlignment(.leading)
                Spacer(minLength: 0)
            }
            .font(.footnote)
            .foregroundStyle(.secondary)
            .contentShape(.rect)
            .padding(.vertical, 6)
        }
        .buttonStyle(.plain)
    }
}

struct ToolRow: View {
    let tool: Tool

    var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: 8) {
            ToolStateIcon(state: tool.state)
                .frame(width: 18)
            if !tool.title.lowercased().hasPrefix(tool.kind.lowercased()) {
                Text(tool.kind)
                    .foregroundStyle(.secondary)
            }
            Text(tool.title)
                .lineLimit(1)
                .truncationMode(.middle)
            Spacer(minLength: 4)
            LineCounts(added: UInt64(tool.added), removed: UInt64(tool.removed))
        }
        .font(.footnote)
        .contentShape(.rect)
        .padding(.vertical, 6)
        .accessibilityElement(children: .combine)
    }
}

private struct ToolStateIcon: View {
    let state: ToolState

    var body: some View {
        switch state {
        case .waiting:
            Image(systemName: "hand.raised").foregroundStyle(.orange).accessibilityLabel("Waiting")
        case .running:
            ProgressView().controlSize(.mini).accessibilityLabel("Running")
                // It has no baseline: set its middle on the middle of the text.
                .alignmentGuide(.firstTextBaseline) { $0[VerticalAlignment.center] + 4 }
        case .done:
            Image(systemName: "checkmark").foregroundStyle(Color.helmOnline).accessibilityLabel("Done")
        case .failed:
            Image(systemName: "xmark").foregroundStyle(.red).accessibilityLabel("Failed")
        case .cancelled:
            Image(systemName: "slash.circle").foregroundStyle(.secondary)
                .accessibilityLabel("Cancelled")
        }
    }
}

/// Everything about one call: what it ran, changed and printed.
private struct ToolSheet: View {
    let thread: String
    @State private var tool: Tool
    @State private var isLoading = false
    @Environment(ComputerModel.self) private var computer
    @Environment(\.dismiss) private var dismiss

    init(tool: Tool, thread: String) {
        self.thread = thread
        _tool = State(initialValue: tool)
    }

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(alignment: .leading, spacing: 16) {
                    ToolParts(tool: tool)
                    if tool.cut {
                        Button("Show all of it", action: load)
                            .buttonStyle(.bordered)
                            .disabled(isLoading)
                    }
                }
                .padding(16)
            }
            .background(Color.helmGround)
            .navigationTitle(tool.title)
            .navigationSubtitle(tool.kind)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Close", systemImage: "xmark") { dismiss() }
                }
            }
        }
        .presentationDetents([.medium, .large])
    }

    private func load() {
        isLoading = true
        Task { [thread, id = tool.id] in
            if let whole = await computer.ask({ try await $0.wholeTool(thread: thread, toolId: id) }) {
                tool = whole.tool
            }
            isLoading = false
        }
    }
}

extension Tool {
    /// One of its changes has more lines than this.
    func isLonger(than limit: Int) -> Bool {
        parts.contains { part in
            if case .diff(_, let lines) = part { lines.count > limit } else { false }
        }
    }
}

private struct CodeBox: View {
    let text: Text

    var body: some View {
        text
            .font(.footnote.monospaced())
            .textSelection(.enabled)
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(14)
            .background(Color.helmInset, in: .rect(cornerRadius: 14))
    }
}

/// A command, as in a terminal.
struct CommandBox: View {
    let command: String

    var body: some View {
        let prompt = Text(verbatim: "$ ").foregroundStyle(.tint)
        CodeBox(text: Text("\(prompt)\(Text(verbatim: command))"))
            .accessibilityLabel(Text("Command: \(command)"))
    }
}

/// What a call was told to do, changed and printed.
struct ToolParts: View {
    let tool: Tool
    /// At most this many lines of each change.
    var limit: Int?

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            if let command = tool.command {
                CommandBox(command: command)
            }
            if let input = tool.input {
                CodeBox(text: Text(verbatim: input))
                    .accessibilityLabel(Text("Input: \(input)"))
            }
            ForEach(tool.parts.indices, id: \.self) { index in
                switch tool.parts[index] {
                case .text(let blocks):
                    MarkdownView(blocks: blocks)
                case .note(let text):
                    Text(text)
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                case .diff(let path, let lines):
                    VStack(alignment: .leading, spacing: 0) {
                        Text(path)
                            .font(.caption.monospaced())
                            .padding(10)
                        DiffView(lines: lines, limit: limit)
                    }
                    .background(Color.helmInset)
                    .clipShape(.rect(cornerRadius: 14))
                }
            }
        }
    }
}
