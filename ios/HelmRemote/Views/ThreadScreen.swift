import HelmRemoteCore
import SwiftUI

/// A thread: its transcript, what the agent asks for, and the composer.
struct ThreadScreen: View {
    let id: String
    @Environment(ComputerModel.self) private var computer
    @State private var thread: ThreadModel?

    var body: some View {
        ZStack {
            if let thread {
                ThreadContent(thread: thread)
            }
        }
        // Coming back to it makes it the latest again.
        .onAppear { thread = computer.thread(id) }
    }
}

private struct ThreadContent: View {
    let thread: ThreadModel
    @Environment(ComputerModel.self) private var computer

    var body: some View {
        TranscriptView(thread: thread)
            .helmBottomBar {
                ComposerView(thread: thread)
            }
            .navigationTitle(thread.title)
            .background(Color.helmGround)
            .navigationSubtitle(subtitle)
            .helmTopBar()
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                if let issue = computer.issues[thread.id] {
                    ToolbarItem(placement: .primaryAction) {
                        NavigationLink(value: Route.issue(issue)) {
                            Label("T\(issue.number) on the board", systemImage: "checklist")
                        }
                    }
                }
                ToolbarItem(placement: .primaryAction) {
                    NavigationLink(value: Route.changes(.thread(id: thread.id))) {
                        Label("Changes", systemImage: "plus.forwardslash.minus")
                    }
                }
            }
            .modifier(MarksRead(thread: thread))
    }

    private var subtitle: String {
        // An agent's name says little without its swarm's.
        guard let place = computer.swarmTitle(of: thread.id)
            ?? computer.title(of: .project(id: thread.project))
        else { return thread.harness }
        return String(localized: "\(thread.harness) in \(place)")
    }
}

/// What's on the screen counts as read.
private struct MarksRead: ViewModifier {
    let thread: ThreadModel
    @Environment(ComputerModel.self) private var computer

    func body(content: Content) -> some View {
        content.onChange(of: thread.isUnread, initial: true) { _, isUnread in
            if isUnread { computer.client.markRead(thread: thread.id) }
        }
    }
}

private struct TranscriptView: View {
    let thread: ThreadModel
    @Environment(ComputerModel.self) private var computer
    @State private var position = ScrollPosition(edge: .bottom)
    @State private var isAtEnd = true

    var body: some View {
        ScrollView {
            LazyVStack(alignment: .leading, spacing: 18) {
                if thread.earlier > 0 {
                    Button("Show earlier") { computer.client.showEarlier(thread: thread.id) }
                        .buttonStyle(.bordered)
                        .controlSize(.small)
                        .frame(maxWidth: .infinity)
                }
                ForEach(thread.rows) { row in
                    TranscriptRowView(
                        row: row, thread: thread.id, isLast: row.id == thread.rows.last?.id)
                }
                TranscriptEnd(thread: thread)
            }
            .padding(.horizontal, 16)
            .padding(.vertical, 12)
        }
        .scrollPosition($position)
        .defaultScrollAnchor(.bottom, for: .initialOffset)
        .defaultScrollAnchor(.top, for: .alignment)
        .scrollDismissesKeyboard(.interactively)
        .onScrollGeometryChange(for: Bool.self) { geometry in
            geometry.visibleRect.maxY >= geometry.contentSize.height - 60
        } action: { _, isAtEnd in
            self.isAtEnd = isAtEnd
        }
        // Follows what's new, unless the human went up to read.
        .onScrollGeometryChange(for: CGFloat.self, of: \.contentSize.height) { _, _ in
            if isAtEnd { position.scrollTo(edge: .bottom) }
        }
        .overlay(alignment: .bottom) {
            if !isAtEnd {
                Button("Latest", systemImage: "arrow.down") {
                    withAnimation { position.scrollTo(edge: .bottom) }
                }
                .labelStyle(.iconOnly)
                .buttonStyle(.glass)
                .buttonBorderShape(.circle)
                .padding(.bottom, 8)
            }
        }
        .overlay {
            if !thread.isLoaded {
                if let problem = computer.connection.problem {
                    ContentUnavailableView(
                        "Can't show this thread", systemImage: "wifi.exclamationmark",
                        description: Text(problem))
                } else {
                    ProgressView()
                }
            }
        }
    }
}

/// What comes after the last entry: requests, the plan, and what's going on.
private struct TranscriptEnd: View {
    let thread: ThreadModel

    var body: some View {
        VStack(alignment: .leading, spacing: 18) {
            if thread.turnSince != nil && !thread.plan.isEmpty {
                PlanCard(plan: thread.plan, current: thread.planStep)
            }
            ForEach(thread.asks) { ask in
                RequestCard(ask: ask, source: String(localized: "\(ask.harness) asks"))
            }
            SignInNotice(thread: thread.id)
            if let installing = thread.installing {
                Label(installing, systemImage: "arrow.down.circle")
                    .font(.footnote)
                    .foregroundStyle(.secondary)
            } else if let since = thread.turnSince, thread.asks.isEmpty {
                WorkingView(since: since)
            }
            if thread.queued > 0 {
                Text("Waiting for this turn to end: ^[\(thread.queued) message](inflect: true)")
                    .font(.footnote)
                    .foregroundStyle(.secondary)
            }
            // A worker's changes are merged by its swarm.
            if thread.isLoaded && thread.turnSince == nil && !thread.isInSwarm {
                ThreadChanges(id: thread.id, moment: thread.rows.last?.id)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }
}

/// What the thread's folder has that isn't committed, once it's the human's
/// turn.
private struct ThreadChanges: View {
    let id: String
    /// Changes when something new came, and with it the files.
    let moment: UInt32?
    @Environment(ComputerModel.self) private var computer
    @State private var changes: ChangeSummary?

    private struct Reading: Equatable {
        let moment: UInt32?
        let isOnline: Bool
    }

    var body: some View {
        VStack {
            if let changes, changes.files > 0 {
                TextAndButton {
                    VStack(alignment: .leading, spacing: 2) {
                        Text("\(fileCount(changes.files)) changed")
                            .fontWeight(.semibold)
                        if let added = changes.added, let removed = changes.removed {
                            LineCounts(added: added, removed: removed)
                        }
                    }
                    Spacer(minLength: 0)
                    NavigationLink("Review and commit", value: Route.review(.commit(.thread(id: id))))
                        .buttonStyle(.helmMainSmall)
                }
                .helmCard()
            }
        }
        .task(id: Reading(moment: moment, isOnline: computer.connection.isOnline)) {
            // Not every folder is a git repository.
            if let found = try? await computer.client.changes(folder: .thread(id: id)) {
                changes = ChangeSummary(found)
            }
        }
    }
}

private struct WorkingView: View {
    let since: Date

    var body: some View {
        HStack(spacing: 8) {
            ProgressView()
                .controlSize(.small)
            Text("Working")
            Text(since, style: .timer)
                .monospacedDigit()
        }
        .font(.subheadline)
        .foregroundStyle(Color.helmWorking)
    }
}

/// The plan while the agent follows it: the step it's on, and all of them
/// once it's opened.
private struct PlanCard: View {
    let plan: [PlanStep]
    /// `nil` once all are done.
    let current: Int?
    @State private var isOpen = false

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            Button {
                withAnimation(.snappy) { isOpen.toggle() }
            } label: {
                HStack(spacing: 8) {
                    Image(systemName: current == nil ? "checkmark" : "checklist")
                        .foregroundStyle(current == nil ? Color.helmOnline : .secondary)
                        .accessibilityHidden(true)
                    Text(title)
                        .lineLimit(1)
                    Spacer(minLength: 4)
                    Text("\(place) of \(plan.count)")
                        .monospacedDigit()
                        .foregroundStyle(.secondary)
                        .accessibilityLabel("Step \(place) of \(plan.count)")
                    FoldMark(isOpen: isOpen)
                        .foregroundStyle(.secondary)
                }
                .font(.subheadline)
                .frame(minHeight: 32)
                .contentShape(.rect)
            }
            .buttonStyle(.plain)
            .accessibilityHint(isOpen ? "Hides the steps" : "Shows every step")
            if isOpen { PlanSteps(plan: plan) }
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 6)
        .background(Color.helmInset, in: .rect(cornerRadius: 16))
    }

    private var step: PlanStep? {
        current.flatMap { plan.indices.contains($0) ? plan[$0] : nil }
    }

    private var title: String { step?.text ?? String(localized: "Every step is done") }

    private var place: Int { current.map { $0 + 1 } ?? plan.count }
}

/// How a turn that followed a plan came out, such as "Finished 5 steps · 2m",
/// which opens to the steps.
private struct PlannedTurnEnd: View {
    let label: String
    let error: String?
    let plan: [PlanStep]
    @State private var isOpen = false

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Button {
                withAnimation(.snappy) { isOpen.toggle() }
            } label: {
                HStack(spacing: 6) {
                    if plan.allSatisfy(\.done) && error == nil {
                        Image(systemName: "checkmark")
                            .imageScale(.small)
                            .foregroundStyle(Color.helmOnline)
                            .accessibilityHidden(true)
                    }
                    Text(label)
                    FoldMark(isOpen: isOpen)
                }
                .foregroundStyle(.secondary)
                .frame(minHeight: 32)
                .contentShape(.rect)
            }
            .buttonStyle(.plain)
            .accessibilityHint(isOpen ? "Hides the steps" : "Shows every step")
            // What went wrong is never folded away.
            if let error {
                Text(error)
                    .foregroundStyle(.red)
                    .textSelection(.enabled)
            }
            if isOpen {
                PlanSteps(plan: plan)
                    .padding(14)
                    .background(Color.helmInset, in: .rect(cornerRadius: 16))
            }
        }
        .font(.footnote)
    }
}

/// Points down when what's under it is open.
private struct FoldMark: View {
    let isOpen: Bool

    var body: some View {
        Image(systemName: "chevron.right")
            .imageScale(.small)
            .rotationEffect(.degrees(isOpen ? 90 : 0))
            .accessibilityHidden(true)
    }
}

private struct PlanSteps: View {
    let plan: [PlanStep]

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            ForEach(plan.indices, id: \.self) { index in
                let step = plan[index]
                Label {
                    Text(step.text)
                        .strikethrough(step.done)
                        .foregroundStyle(step.active ? .primary : .secondary)
                } icon: {
                    Image(
                        systemName: step.done
                            ? "checkmark.circle.fill" : step.active ? "circle.dotted" : "circle"
                    )
                    .foregroundStyle(step.done ? Color.helmOnline : .secondary)
                    .accessibilityLabel(
                        step.done ? "Done" : step.active ? "In progress" : "To do")
                }
                .font(.footnote)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(.bottom, 6)
    }
}

private struct TranscriptRowView: View {
    let row: TranscriptRow
    let thread: String
    let isLast: Bool

    var body: some View {
        switch row.content {
        case .steps(let steps, let turn):
            StepsView(steps: steps, turn: turn, thread: thread, isLast: isLast)
        case .entry(let body):
            EntryView(entry: body)
        }
    }
}

private struct EntryView: View {
    let entry: EntryBody

    var body: some View {
        switch entry {
        case .prompt(let text, let from, let human):
            PromptView(text: text, from: from, human: human)
        case .reply(let blocks):
            MarkdownView(blocks: blocks)
        case .answered(let title, let allowed, let answer):
            Label {
                Text("\(title): \(answer)")
                    .lineLimit(2)
            } icon: {
                Image(systemName: allowed ? "checkmark.shield" : "xmark.shield")
                    .foregroundStyle(allowed ? Color.helmOnline : .secondary)
            }
            .font(.footnote)
            .foregroundStyle(.secondary)
        case .turnEnd(let label, let error, let plan) where !plan.isEmpty:
            PlannedTurnEnd(label: label, error: error, plan: plan)
        case .turnEnd(let label, let error, _):
            VStack(alignment: .leading, spacing: 6) {
                Text(label)
                    .foregroundStyle(.tertiary)
                if let error {
                    Text(error)
                        .foregroundStyle(.red)
                        .textSelection(.enabled)
                }
            }
            .font(.footnote)
        case .notice(let text, let error):
            Label(text, systemImage: error ? "exclamationmark.triangle" : "info.circle")
                .font(.footnote)
                .foregroundStyle(error ? .red : .secondary)
        case .tool, .thought, .asking:
            // These are steps, or have a card.
            EmptyView()
        }
    }
}

private struct PromptView: View {
    let text: String
    let from: String?
    let human: Bool
    @State private var isOpen = false

    var body: some View {
        // What Helm writes to agents is long, and rarely for the human.
        let folds = !human && text.count > 160
        VStack(alignment: human ? .trailing : .leading, spacing: 5) {
            if let from {
                Text(from)
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
            VStack(alignment: .leading, spacing: 6) {
                Text(text)
                    .lineLimit(folds && !isOpen ? 3 : nil)
                    .textSelection(.enabled)
                if folds {
                    Button(isOpen ? "Show less" : "Show all") {
                        withAnimation(.snappy) { isOpen.toggle() }
                    }
                    .font(.footnote)
                }
            }
            .padding(.horizontal, 16)
            .padding(.vertical, 12)
            .background(
                human ? Color.helmRaised : Color.helmInset,
                in: .rect(
                    cornerRadii: RectangleCornerRadii(
                        topLeading: 20, bottomLeading: human ? 20 : 6,
                        bottomTrailing: human ? 6 : 20, topTrailing: 20)))
        }
        .frame(maxWidth: .infinity, alignment: human ? .trailing : .leading)
        .padding(human ? .leading : .trailing, 40)
    }
}
