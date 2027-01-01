import HelmRemoteCore
import SwiftUI

/// One issue: what it needs from the human first, then what it's about and
/// what happened.
struct IssueScreen: View {
    let ref: IssueRef
    @Environment(ComputerModel.self) private var computer
    @State private var model: IssueModel?

    private struct Moment: Equatable {
        let version: UInt64?
        let isOnline: Bool
    }

    var body: some View {
        ZStack {
            Color.helmGround
                .ignoresSafeArea()
            if let model {
                if let issue = model.issue {
                    IssueContent(model: model, issue: issue)
                } else if let failure = model.failure {
                    ContentUnavailableView(
                        "Can't show this issue", systemImage: "checklist",
                        description: Text(failure.message))
                } else {
                    ProgressView()
                }
            }
        }
        .navigationTitle("T\(ref.number)")
        .navigationSubtitle(computer.projectName(ref.project) ?? "")
        .navigationBarTitleDisplayMode(.inline)
        .helmTopBar()
        // Again whenever the board says there's something new in it.
        .task(id: Moment(version: row?.version, isOnline: computer.connection.isOnline)) {
            let model = self.model ?? IssueModel(ref: ref, client: computer.client)
            self.model = model
            if model.issue == nil || model.issue?.version != row?.version { await model.load() }
        }
    }

    private var row: IssueRow? {
        computer.boards[ref.project]?.issues.first { $0.number == ref.number }
    }
}

/// What's being written about an issue, and so what its button does.
private enum Writing: Hashable {
    case answer(UInt64)
    case goOn
    case sendBack
}

private struct IssueContent: View {
    @Bindable var model: IssueModel
    let issue: IssueView
    @FocusState private var writing: Writing?
    @Environment(ComputerModel.self) private var computer
    @State private var isEditing = false
    @State private var isCancelling = false

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 20) {
                VStack(alignment: .leading, spacing: 6) {
                    ScreenTitle(title: issue.title)
                    Text(issue.stands)
                        .font(.subheadline)
                        .foregroundStyle(issue.tone.color)
                }
                .padding(.horizontal, 4)
                ConnectionBanner(connection: computer.connection)
                if let failure = model.failure { FailureLabel(failure: failure) }
                // A command to allow is asked about in its agent's name.
                ForEach(asks) { ask in RequestCard(ask: ask, source: ask.threadTitle) }
                ForEach(issue.questions, id: \.id) { question in
                    QuestionCard(model: model, question: question, writing: $writing)
                }
                if let stuck = issue.stuck { StuckCard(model: model, stuck: stuck, writing: $writing) }
                IssueResult(issue: issue)
                if issue.steps.contains(.sendBack) { SendBackCard(model: model, writing: $writing) }
                if let runsOn = issue.runsOn {
                    IssuePart(title: "Runs on") {
                        Text(runsOn)
                            .foregroundStyle(.secondary)
                    }
                }
                if !issue.detail.isEmpty {
                    IssuePart(title: issue.author.map { "From GitHub, by \($0)" } ?? "Detail") {
                        MarkdownView(blocks: issue.detail)
                    }
                }
                if !issue.rulings.isEmpty {
                    VStack(alignment: .leading, spacing: 10) {
                        SectionTitle(title: "Decided for you")
                            .padding(.horizontal, 4)
                        ForEach(issue.rulings, id: \.id) { ruling in
                            RulingCard(ruling: ruling, isWhole: false) {
                                await model.overrule(ruling, choice: $0, text: $1)
                            }
                        }
                    }
                }
                if !issue.history.isEmpty {
                    IssuePart(title: "So far") { HistoryView(lines: issue.history) }
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(.horizontal, 16)
            .padding(.vertical, 8)
        }
        .scrollDismissesKeyboard(.interactively)
        .toolbar {
            ToolbarItem(placement: .primaryAction) { menu }
        }
        .safeAreaInset(edge: .bottom, spacing: 0) {
            // The keyboard covers the button on the card, and merging isn't what
            // they're writing about.
            if let writing {
                IssueBar { button(for: writing) }
            } else if issue.canMerge {
                IssueBar { MergeIssueLink(issue: issue) }
            }
        }
        .sheet(isPresented: $isEditing) {
            IssueSheet(project: issue.project, issue: issue) { Task { await model.load() } }
        }
        .confirmationDialog(
            "Cancel T\(issue.number)?", isPresented: $isCancelling, titleVisibility: .visible
        ) {
            Button("Cancel issue", role: .destructive) { take(.cancel) }
            Button("Keep it", role: .cancel) {}
        } message: {
            Text("It leaves the board. What its agent did so far stays on its branch.")
        }
    }

    @ViewBuilder private func button(for writing: Writing) -> some View {
        switch writing {
        case .answer(let id):
            if let question = issue.questions.first(where: { $0.id == id }) {
                AnswerButton(model: model, question: question) { self.writing = nil }
            }
        case .goOn: StepButton(model: model, step: .goOn) { self.writing = nil }
        case .sendBack: StepButton(model: model, step: .sendBack) { self.writing = nil }
        }
    }

    private var asks: [Ask] {
        guard let thread = issue.thread else { return [] }
        return computer.waiting.compactMap { waiting in
            if case .permission(let ask) = waiting, ask.thread == thread { ask } else { nil }
        }
    }

    private var menu: some View {
        Menu("More", systemImage: "ellipsis") {
            if let thread = issue.thread {
                NavigationLink(value: Route.thread(thread)) {
                    Label("Open thread", systemImage: "text.bubble")
                }
            }
            if issue.canEdit {
                Button("Edit", systemImage: "pencil") { isEditing = true }
            }
            ForEach(issue.steps, id: \.self) { step in
                switch step {
                case .later: Button("Set aside", systemImage: "moon") { take(.later) }
                case .ready: Button("Put in line", systemImage: "arrow.uturn.up") { take(.ready) }
                case .next: Button("Do it next", systemImage: "arrow.up.to.line") { take(.next) }
                case .stop:
                    Button("Stop and set aside", systemImage: "stop.fill") { take(.stop) }
                case .cancel:
                    Button("Cancel issue", systemImage: "trash", role: .destructive) {
                        isCancelling = true
                    }
                // These have a card, with room to say something.
                case .goOn, .sendBack: EmptyView()
                }
            }
        }
        .disabled(model.isBusy || (issue.steps.isEmpty && issue.thread == nil))
    }

    private func take(_ step: IssueStep) { Task { await model.take(step) } }
}

private struct IssuePart<Content: View>: View {
    let title: LocalizedStringKey
    @ViewBuilder let content: Content

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            SectionTitle(title: title)
            content
        }
        .padding(.horizontal, 4)
    }
}

/// What happened, and when.
struct HistoryView: View {
    let lines: [Happened]

    var body: some View {
        ForEach(lines.indices, id: \.self) { index in
            let line = lines[index]
            VStack(alignment: .leading, spacing: 3) {
                HStack(spacing: 6) {
                    Text(line.by)
                    Spacer(minLength: 0)
                    ThreadTime(updated: Date(milliseconds: line.at))
                }
                .font(.footnote)
                .foregroundStyle(.secondary)
                Text(line.text)
                    .font(.callout)
                    .textSelection(.enabled)
            }
            .padding(.vertical, 4)
        }
    }
}

/// A question: its options, and room for other words.
private struct QuestionCard: View {
    @Bindable var model: IssueModel
    let question: Question
    let writing: FocusState<Writing?>.Binding

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            VStack(alignment: .leading, spacing: 6) {
                Text(question.text)
                    .fontWeight(.semibold)
                    .fixedSize(horizontal: false, vertical: true)
                Group {
                    if question.beingDecided {
                        Text("Checking what you'd decide. You can answer it yourself, too.")
                    }
                    if let left = question.left { Text("Left to you: \(left)") }
                    if question.hardToUndo {
                        Text("Its agent says this would be hard to undo.")
                    }
                }
                .font(.subheadline)
                .foregroundStyle(.secondary)
            }
            VStack(spacing: 8) {
                ForEach(question.options.indices, id: \.self) { index in
                    OptionButton(
                        option: question.options[index],
                        isLikely: question.likely == UInt32(index),
                        isPicked: isPicked(index)
                    ) {
                        model.picked =
                            isPicked(index)
                            ? nil : .init(question: question.id, option: UInt32(index))
                    }
                }
            }
            SayField(prompt: "Add something, or say it your way", text: $model.said)
                .focused(writing, equals: .answer(question.id))
            AnswerButton(model: model, question: question) {}
        }
        .helmCard()
    }

    private func isPicked(_ index: Int) -> Bool {
        model.picked == .init(question: question.id, option: UInt32(index))
    }
}

private struct AnswerButton: View {
    let model: IssueModel
    let question: Question
    let done: () -> Void

    var body: some View {
        Button("Answer") {
            done()
            Task { await model.answer(question) }
        }
        .buttonStyle(.helmMain)
        .disabled(!model.canAnswer(question))
    }
}

/// Lets a stuck issue go on, or sends finished work back.
private struct StepButton: View {
    let model: IssueModel
    let step: IssueStep
    let done: () -> Void

    var body: some View {
        // Nobody could tell what to change from nothing.
        let isMissing = step == .sendBack && model.said.isBlank
        Button(step == .sendBack ? "Send back" : "Let it go on") {
            done()
            Task { await model.take(step) }
        }
        .buttonStyle(HelmButtonStyle(isMain: step == .goOn || !isMissing))
        .disabled(model.isBusy || isMissing)
    }
}

/// One of a few, with what's known about it.
struct OptionButton: View {
    let option: Offer
    var isLikely = false
    let isPicked: Bool
    let pick: () -> Void

    var body: some View {
        Button(action: pick) {
            HStack(alignment: .firstTextBaseline, spacing: 12) {
                Image(systemName: isPicked ? "checkmark.circle.fill" : "circle")
                    .foregroundStyle(isPicked ? AnyShapeStyle(.tint) : AnyShapeStyle(.tertiary))
                VStack(alignment: .leading, spacing: 2) {
                    Text(option.label)
                        .fontWeight(.medium)
                    if !option.detail.isEmpty {
                        Text(option.detail)
                            .font(.subheadline)
                            .foregroundStyle(.secondary)
                    }
                    if isLikely {
                        Label("What you'd likely pick", systemImage: "safari")
                            .font(.footnote)
                            .foregroundStyle(.tint)
                    }
                }
                .multilineTextAlignment(.leading)
                Spacer(minLength: 0)
            }
            .padding(14)
            .background(Color.helmInset, in: .rect(cornerRadius: 14))
            .overlay {
                RoundedRectangle(cornerRadius: 14)
                    .strokeBorder(isPicked ? AnyShapeStyle(.tint) : AnyShapeStyle(.clear))
            }
            .contentShape(.rect)
        }
        .buttonStyle(.plain)
        .accessibilityAddTraits(isPicked ? .isSelected : [])
    }
}

/// Room for the human's own words, on a card.
struct SayField: View {
    let prompt: LocalizedStringKey
    @Binding var text: String

    var body: some View {
        TextField(prompt, text: $text, prompt: .helmPrompt(prompt), axis: .vertical)
            .lineLimit(1...6)
            .padding(.horizontal, 14)
            .padding(.vertical, 12)
            .background(Color.helmInset, in: .rect(cornerRadius: 14))
    }
}

private struct StuckCard: View {
    @Bindable var model: IssueModel
    let stuck: String
    let writing: FocusState<Writing?>.Binding

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            Text(stuck)
                .fixedSize(horizontal: false, vertical: true)
            SayField(prompt: "Say what to do, if that helps", text: $model.said)
                .focused(writing, equals: .goOn)
            StepButton(model: model, step: .goOn) {}
        }
        .helmCard()
    }
}

private struct SendBackCard: View {
    @Bindable var model: IssueModel
    let writing: FocusState<Writing?>.Binding

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            Text("Or have it changed")
                .fontWeight(.semibold)
            SayField(prompt: "What should be different?", text: $model.said)
                .focused(writing, equals: .sendBack)
            // While it's empty, merging is what the screen is for.
            StepButton(model: model, step: .sendBack) {}
        }
        .helmCard()
    }
}

/// What came of it, and what was made of that.
private struct IssueResult: View {
    let issue: IssueView

    var body: some View {
        if let looked = issue.looked {
            HStack(alignment: .firstTextBaseline, spacing: 10) {
                Image(systemName: looked.good ? "checkmark.circle.fill" : "info.circle")
                    .foregroundStyle(looked.good ? Color.helmOnline : .orange)
                VStack(alignment: .leading, spacing: 3) {
                    Text(looked.good ? "Reviewed for you: it looks good." : "Left to you.")
                        .fontWeight(.semibold)
                    if !looked.why.isEmpty {
                        Text(looked.why)
                            .font(.callout)
                            .foregroundStyle(.secondary)
                    }
                }
            }
            .padding(.horizontal, 4)
        }
        if let error = issue.mergeError {
            Label(error, systemImage: "exclamationmark.triangle")
                .font(.callout)
                .foregroundStyle(.orange)
                .padding(.horizontal, 4)
        }
        if !issue.summary.isEmpty {
            IssuePart(title: "What it did") { MarkdownView(blocks: issue.summary) }
        }
        if !issue.tested.isEmpty {
            IssuePart(title: "How it was checked") { MarkdownView(blocks: issue.tested) }
        }
    }
}

/// What to do next, at the bottom or above the keyboard.
private struct IssueBar<Content: View>: View {
    @ViewBuilder let content: Content

    var body: some View {
        content
            .controlSize(.large)
            .padding(.horizontal, 16)
            .padding(.top, 10)
            .padding(.bottom, 8)
            .frame(maxWidth: .infinity)
            .background(Color.helmGround)
    }
}

/// Merging is on the next screen, with the changes.
private struct MergeIssueLink: View {
    let issue: IssueView

    var body: some View {
        NavigationLink(
            "Review the changes",
            value: Route.review(
                .issue(
                    IssueMerge(
                        ref: IssueRef(project: issue.project, number: issue.number),
                        title: issue.title, into: issue.into)))
        )
        .buttonStyle(.helmMain)
    }
}
