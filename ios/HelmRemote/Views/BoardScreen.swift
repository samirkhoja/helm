import HelmRemoteCore
import SwiftUI

/// A project's board: its issues by how far they are.
struct BoardScreen: View {
    let project: String
    @Environment(ComputerModel.self) private var computer
    @State private var isAdding = false
    @State private var failure: Failure?

    var body: some View {
        let board = computer.boards[project]
        ScrollView {
            VStack(alignment: .leading, spacing: 24) {
                VStack(alignment: .leading, spacing: 12) {
                    ScreenTitle(title: String(localized: "Board"))
                        .padding(.horizontal, 4)
                    ConnectionBanner(connection: computer.connection)
                    if let failure { FailureLabel(failure: failure) }
                    if let board { BoardState(board: board) }
                }
                if let board {
                    ForEach(IssueColumn.shown, id: \.self) { column in
                        BoardColumn(board: board, column: column)
                    }
                    if board.issues.isEmpty {
                        Text("Add an issue, and a waiting agent picks it up once the board runs.")
                            .foregroundStyle(.secondary)
                            .padding(.horizontal, 4)
                    }
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(.horizontal, 16)
            .padding(.vertical, 8)
        }
        .background(Color.helmGround)
        .overlay {
            if board == nil && failure == nil && computer.connection.problem == nil { ProgressView() }
        }
        .navigationTitle(computer.projectName(project) ?? "")
        .helmTopBar()
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            ToolbarItem(placement: .primaryAction) {
                NavigationLink(value: Route.boardSettings(project)) {
                    Label("Agents and permissions", systemImage: "slider.horizontal.3")
                }
                .disabled(board == nil)
            }
        }
        .helmBottomBar {
            StartBar(title: "Add an issue") { isAdding = true }
                .disabled(board == nil)
        }
        .sheet(isPresented: $isAdding) { IssueSheet(project: project, issue: nil) }
        // The computer makes one when it's first looked at.
        .task(id: computer.connection.isOnline) {
            guard computer.boards[project] == nil, computer.connection.isOnline else { return }
            do {
                try await computer.client.openBoard(project: project)
                failure = nil
            } catch {
                if !Task.isCancelled { failure = Failure(error) }
            }
        }
    }
}

/// What goes on, and the button that starts or pauses it.
private struct BoardState: View {
    let board: BoardRow
    @Environment(ComputerModel.self) private var computer
    @State private var isBusy = false

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            HStack(spacing: 10) {
                if board.isWorking {
                    ProgressView()
                        .controlSize(.small)
                }
                VStack(alignment: .leading, spacing: 2) {
                    Text(board.line)
                        .fontWeight(.semibold)
                    if let about {
                        Text(about)
                            .font(.subheadline)
                            .foregroundStyle(.secondary)
                    }
                }
            }
            Button(action: toggle) {
                if board.running {
                    Label("Pause", systemImage: "pause.fill")
                } else {
                    Label("Start", systemImage: "play.fill")
                }
            }
            .buttonStyle(HelmButtonStyle(isMain: !board.running))
            .disabled(isBusy || (!board.running && board.agents.isEmpty))
        }
        .helmCard()
    }

    /// Who decides what agents ask.
    private var about: LocalizedStringKey? {
        switch (board.delegating, board.auto) {
        case (true, true): "Auto and Delegate are on"
        case (true, _): "Delegate is on"
        case (_, true): "Auto is on"
        default: nil
        }
    }

    private func toggle() {
        isBusy = true
        Task { [project = board.project, running = board.running] in
            await computer.ask {
                if running {
                    try await $0.pauseBoard(project: project)
                } else {
                    try await $0.startBoard(project: project)
                }
            }
            isBusy = false
        }
    }
}

private struct BoardColumn: View {
    let board: BoardRow
    let column: IssueColumn

    var body: some View {
        let issues = board.issues(in: column)
        if !issues.isEmpty {
            VStack(alignment: .leading, spacing: 4) {
                HStack(spacing: 6) {
                    SectionTitle(title: title)
                    Text(verbatim: "\(issues.count + (column == .done ? Int(board.omitted) : 0))")
                        .font(.subheadline)
                        .foregroundStyle(.tertiary)
                }
                .padding(.horizontal, 4)
                ForEach(issues, id: \.number) { issue in
                    NavigationLink(
                        value: Route.issue(IssueRef(project: board.project, number: issue.number))
                    ) {
                        IssueLabel(issue: issue)
                    }
                    .buttonStyle(.plain)
                }
                if column == .done && board.omitted > 0 {
                    Text("\(Int(board.omitted)) older ones are in Helm on your computer")
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                        .padding(.horizontal, 4)
                }
            }
        }
    }

    private var title: LocalizedStringKey {
        switch column {
        case .toDo: "To do"
        case .inProgress: "In progress"
        case .toMerge: "Ready to merge"
        case .done: "Done"
        }
    }
}

private struct IssueLabel: View {
    let issue: IssueRow

    var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: 12) {
            Text(verbatim: "T\(issue.number)")
                .font(.subheadline.monospacedDigit())
                .foregroundStyle(.secondary)
                .frame(minWidth: 28, alignment: .leading)
            VStack(alignment: .leading, spacing: 2) {
                Text(issue.title)
                    .lineLimit(3)
                    .foregroundStyle(issue.column == .done ? .secondary : .primary)
                if !issue.line.isEmpty {
                    Text(issue.line)
                        .font(.subheadline)
                        .foregroundStyle(issue.tone.color)
                        .lineLimit(2)
                }
            }
            .multilineTextAlignment(.leading)
            Spacer(minLength: 0)
            if let finished = issue.finishedAt, issue.column == .done {
                ThreadTime(updated: Date(milliseconds: finished))
                    .font(.subheadline)
                    .foregroundStyle(.secondary)
            }
        }
        .padding(.vertical, 8)
        .padding(.horizontal, 4)
        .frame(minHeight: 48)
        .contentShape(.rect)
        .accessibilityElement(children: .combine)
    }
}

extension IssueTone {
    var color: Color {
        switch self {
        case .quiet: .secondary
        case .working: .helmWorking
        case .needsYou: .accentColor
        case .toMerge: .helmOnline
        }
    }
}

/// A board among other things to open: what goes on there.
struct BoardLink: View {
    let project: String
    /// The project's name, where the list isn't of just one.
    var name: String?
    let board: BoardRow?

    var body: some View {
        NavigationLink(value: Route.board(project)) {
            JobLabel(
                title: name ?? String(localized: "Board"), line: line,
                color: board?.isWorking == true ? .helmWorking : .secondary
            ) {
                HStack(spacing: 8) {
                    if waiting > 0 {
                        Text(verbatim: "\(waiting)")
                            .fontWeight(.semibold)
                            .foregroundStyle(.tint)
                            .accessibilityLabel("\(waiting) need you")
                    }
                    Image(systemName: "checklist")
                        .imageScale(.small)
                        .accessibilityHidden(true)
                }
            }
        }
        .buttonStyle(.plain)
    }

    private var waiting: Int { board?.needed ?? 0 }

    private var line: String {
        guard let board, !board.issues.isEmpty else {
            return String(localized: "Issues that waiting agents pick up")
        }
        let open = board.issues.count { $0.column != .done }
        guard !board.isWorking, open > 0 else { return board.line }
        return String(localized: "\(open) open · \(board.line)")
    }
}

/// Writes an issue, or changes one that hasn't started.
struct IssueSheet: View {
    let project: String
    let issue: IssueView?
    let saved: () -> Void
    @Environment(ComputerModel.self) private var computer
    @Environment(\.dismiss) private var dismiss
    @State private var draft: IssueDraft
    /// The draft as it was, to tell whether anything would be lost.
    @State private var before: IssueDraft
    @State private var harnesses: [Harness] = []
    @State private var isChoosing = false
    @State private var isBusy = false
    /// It says why here: an alert would be under the sheet.
    @State private var failure: Failure?
    @FocusState private var isWriting: Bool

    init(project: String, issue: IssueView?, saved: @escaping () -> Void = {}) {
        self.project = project
        self.issue = issue
        self.saved = saved
        let draft = IssueDraft(issue)
        _draft = State(initialValue: draft)
        _before = State(initialValue: draft)
    }

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(alignment: .leading, spacing: 16) {
                    TextField("What should be done?", text: $draft.title, axis: .vertical)
                        .font(.title2.bold())
                        .lineLimit(1...4)
                        .focused($isWriting)
                    TextField(
                        "What's wrong, where, and what done looks like", text: $draft.detail,
                        axis: .vertical
                    )
                    .lineLimit(5...)
                    agentCard
                    if issue == nil { Toggle("Set it aside for now", isOn: $draft.isLater) }
                    if let failure { FailureLabel(failure: failure) }
                }
                .padding(.horizontal, 20)
                .padding(.vertical, 8)
            }
            .background(Color.helmGround)
            .helmTopBar()
            .scrollDismissesKeyboard(.interactively)
            .helmBottomBar {
                Button(action: save) { Text(issue == nil ? "Add issue" : "Save") }
                    .buttonStyle(.helmMain)
                    .controlSize(.large)
                    .disabled(draft.title.isBlank || isBusy)
                    .padding(.horizontal, 16)
            }
            .navigationTitle(issue.map { "T\($0.number)" } ?? "")
            .navigationSubtitle(computer.projectName(project) ?? "")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Close", systemImage: "xmark") { dismiss() }
                }
            }
        }
        .interactiveDismissDisabled(draft != before)
        .sheet(isPresented: $isChoosing) {
            IssueAgentSheet(draft: $draft, harnesses: harnesses)
        }
        .onAppear { isWriting = true }
        .task(id: computer.connection.isOnline) { await loadHarnesses() }
    }

    /// What it runs on, and the way to change that.
    private var agentCard: some View {
        Button {
            isWriting = false
            isChoosing = true
        } label: {
            HStack(spacing: 12) {
                VStack(alignment: .leading, spacing: 2) {
                    Text("Agent")
                        .font(.subheadline)
                        .foregroundStyle(.secondary)
                    Text(draft.who(in: harnesses, was: issue))
                        .lineLimit(2)
                        .multilineTextAlignment(.leading)
                }
                Spacer(minLength: 0)
                Text("Change")
                    .font(.subheadline.weight(.semibold))
                    .foregroundStyle(.tint)
            }
            .padding(.horizontal, 16)
            .padding(.vertical, 10)
            .frame(minHeight: 48)
            .background(Color.helmCard, in: .rect(cornerRadius: 20))
            .contentShape(.rect)
        }
        .buttonStyle(.plain)
        .disabled(harnesses.isEmpty)
    }

    private func loadHarnesses() async {
        let seats = computer.boards[project]?.agents ?? []
        // Without the list, what's in use already can still be chosen.
        harnesses = harnesses.with(seats).with(issue?.agent)
        if let found = try? await computer.client.harnesses(project: project) {
            harnesses = found.with(seats).with(issue?.agent)
        }
    }

    private func save() {
        isBusy = true
        failure = nil
        Task { [client = computer.client, project, issue, draft] in
            do {
                if let issue {
                    try await client.editIssue(
                        project: project, number: issue.number, title: draft.title,
                        detail: draft.detail, agent: draft.pick)
                } else {
                    try await client.addIssue(
                        form: IssueForm(
                            project: project, title: draft.title, detail: draft.detail,
                            later: draft.isLater, agent: draft.pick))
                }
                saved()
                dismiss()
            } catch {
                failure = Failure(error)
            }
            isBusy = false
        }
    }
}

/// Which agent an issue runs on, when that isn't left to the board.
private struct IssueAgentSheet: View {
    @Binding var draft: IssueDraft
    let harnesses: [Harness]
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    Toggle("Choose for this issue", isOn: $draft.hasAgent)
                        .onChange(of: draft.hasAgent) { draft.fit(harnesses) }
                    if draft.hasAgent {
                        AgentRows(title: "Agent", choice: $draft.agent, harnesses: harnesses)
                    }
                } footer: {
                    Text(draft.hasAgent
                        ? "The next free agent takes it, and runs on this instead of its own setting."
                        : "The next free agent takes it, and runs on what the board says.")
                }
                .listRowBackground(Color.helmCard)
            }
            .helmList()
            .navigationTitle("The agent")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .confirmationAction) {
                    Button("Done") { dismiss() }
                }
            }
        }
        .presentationDetents([.medium, .large])
    }
}
