import HelmRemoteCore
import SwiftUI

/// Changes one file at a time, and the button that brings them all in.
struct ReviewScreen: View {
    let subject: ReviewSubject
    @Environment(ComputerModel.self) private var computer
    @State private var model: ReviewModel?

    var body: some View {
        ZStack {
            Color.helmGround
                .ignoresSafeArea()
            if let model {
                ReviewContent(model: model)
            }
        }
        .navigationBarTitleDisplayMode(.inline)
        // Only once: what's here mustn't change behind what they looked at.
        .task {
            guard model == nil else { return }
            let model = ReviewModel(subject: subject, client: computer.client)
            self.model = model
            await model.load()
        }
    }
}

private struct ReviewContent: View {
    @Bindable var model: ReviewModel
    @State private var position = ScrollPosition(edge: .top)

    var body: some View {
        ScrollView {
            LazyVStack(alignment: .leading, spacing: 0, pinnedViews: .sectionHeaders) {
                ReviewHeading(model: model)
                if model.review != nil && model.count == 0 && !isCommit {
                    Text("There are no changes in it.")
                        .foregroundStyle(.secondary)
                        .padding(20)
                }
                if !model.files.isEmpty {
                    Section {
                        ReviewedFile(model: model)
                    } header: {
                        FileChips(
                            files: model.files, current: model.file?.id, seen: model.seen,
                            show: model.show)
                    }
                }
            }
        }
        .scrollPosition($position)
        .helmTopBar()
        .scrollDismissesKeyboard(.interactively)
        .onChange(of: model.current) { position.scrollTo(edge: .top) }
        .overlay {
            if model.review == nil && model.failure == nil { ProgressView() }
        }
        .helmBottomBar { ReviewBar(model: model) }
        .toolbar { ReviewToolbar(model: model) }
    }

    private var isCommit: Bool {
        if case .commit = model.subject { true } else { false }
    }
}

private struct ReviewToolbar: ToolbarContent {
    let model: ReviewModel

    var body: some ToolbarContent {
        ToolbarItem(placement: .primaryAction) {
            switch model.subject {
            case .merge:
                if model.result == nil {
                    Button("Send back") { Task { await model.sendBack() } }
                        .disabled(model.isBusy)
                }
            // What to change is said on its own screen.
            case .issue: EmptyView()
            case .commit(let folder):
                Menu("More", systemImage: "ellipsis") {
                    Button("Look again", systemImage: "arrow.clockwise") {
                        Task { await model.load() }
                    }
                    .disabled(model.isBusy || model.result != nil)
                    NavigationLink(value: Route.changes(folder)) {
                        Label("Choose files", systemImage: "checklist")
                    }
                }
            }
        }
    }
}

private struct ReviewHeading: View {
    let model: ReviewModel
    @Environment(ComputerModel.self) private var computer

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            ScreenTitle(title: title)
            Text(about)
                .font(.subheadline)
                .foregroundStyle(.secondary)
            ConnectionBanner(connection: computer.connection)
            // Later ones are said by the buttons, where they're looking.
            if model.review == nil, let failure = model.failure {
                FailureLabel(failure: failure)
                    .padding(.top, 6)
            }
            if let omitted = model.review?.omitted, omitted > 0 {
                Label("\(omitted) more files aren't shown here", systemImage: "eye.slash")
                    .font(.callout)
                    .foregroundStyle(.orange)
                    .padding(.top, 6)
            }
        }
        .padding(.horizontal, 20)
        .padding(.bottom, 8)
    }

    private var title: String {
        switch model.subject {
        case .merge(let merge): String(localized: "Merge @\(merge.handle)'s work")
        case .issue(let merge): String(localized: "Merge T\(merge.ref.number)")
        case .commit:
            if model.review == nil {
                String(localized: "Commit")
            } else if model.count == 0 {
                String(localized: "Nothing to commit")
            } else {
                String(localized: "Commit \(fileCount(model.count))")
            }
        }
    }

    private var about: String {
        switch model.subject {
        case .merge(let merge):
            String(localized: "T\(Int(merge.task)) · \(merge.taskTitle), into \(merge.into)")
        case .issue(let merge):
            merge.into.map { String(localized: "\(merge.title), into \($0)") } ?? merge.title
        case .commit(let folder):
            [model.changes?.branch, computer.title(of: folder)].compactMap(\.self)
                .joined(separator: " · ")
        }
    }
}

/// The files, side by side. A check is on those they looked at.
private struct FileChips: View {
    let files: [ChangedFile]
    let current: String?
    let seen: Set<String>
    let show: (ChangedFile) -> Void

    var body: some View {
        ScrollViewReader { scroller in
            ScrollView(.horizontal) {
                LazyHStack(spacing: 8) {
                    ForEach(files) { file in
                        FileChip(
                            file: file, isCurrent: file.id == current,
                            isSeen: seen.contains(file.path)
                        ) { show(file) }
                    }
                }
                .padding(.horizontal, 16)
                .fixedSize(horizontal: false, vertical: true)
            }
            .scrollIndicators(.hidden)
            .onChange(of: current) { _, current in
                withAnimation { scroller.scrollTo(current, anchor: .center) }
            }
        }
        .padding(.vertical, 8)
        .background(Color.helmGround)
    }
}

private struct FileChip: View {
    let file: ChangedFile
    let isCurrent: Bool
    let isSeen: Bool
    let show: () -> Void

    var body: some View {
        Button(action: show) {
            HStack(spacing: 8) {
                Text(verbatim: (file.path as NSString).lastPathComponent)
                    .font(.footnote.monospaced())
                if isSeen {
                    Image(systemName: "checkmark")
                        .font(.caption.weight(.semibold))
                }
            }
            .foregroundStyle(isCurrent ? Color.helmGround : Color.primary)
            .padding(.horizontal, 14)
            .frame(minHeight: 44)
            .background(
                isCurrent ? AnyShapeStyle(.primary) : AnyShapeStyle(Color.helmCard),
                in: .rect(cornerRadius: 14))
        }
        .buttonStyle(.plain)
        .accessibilityLabel(file.path)
        .accessibilityValue(isSeen ? Text("Seen") : Text(verbatim: ""))
        .accessibilityAddTraits(isCurrent ? .isSelected : [])
    }
}

private struct ReviewedFile: View {
    let model: ReviewModel

    var body: some View {
        if let file = model.file {
            VStack(alignment: .leading, spacing: 0) {
                HStack(alignment: .firstTextBaseline, spacing: 12) {
                    Text(verbatim: file.oldPath.map { "\($0) → \(file.path)" } ?? file.path)
                        .font(.caption.monospaced())
                        .foregroundStyle(.secondary)
                    Spacer(minLength: 0)
                    FileLetter(letter: file.letter)
                    LineCounts(added: file.added ?? 0, removed: file.removed ?? 0)
                }
                .padding(.horizontal, 16)
                .padding(.vertical, 12)
                switch model.diffs[file.path] {
                case nil:
                    ProgressView()
                        .frame(maxWidth: .infinity, minHeight: 200)
                case .lines(let lines) where lines.isEmpty:
                    Text("There are no lines to show in this file.")
                        .font(.callout)
                        .foregroundStyle(.secondary)
                        .padding(16)
                case .lines(let lines):
                    DiffView(lines: lines)
                        .textSelection(.enabled)
                case .failed(let failure):
                    FailureLabel(failure: failure)
                        .padding(16)
                }
            }
            .padding(.bottom, 20)
            .background(Color.helmInset)
            .task(id: file.id) { await model.loadDiff() }
        }
    }
}

/// Says that a file is new or gone, which its lines alone may not.
private struct FileLetter: View {
    let letter: String

    var body: some View {
        switch letter {
        case "A": Text("New").font(.caption).foregroundStyle(.secondary)
        case "D": Text("Deleted").font(.caption).foregroundStyle(.red)
        case "R": Text("Moved").font(.caption).foregroundStyle(.secondary)
        default: EmptyView()
        }
    }
}

private struct ReviewBar: View {
    @Bindable var model: ReviewModel

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            if model.review != nil, let failure = model.failure {
                FailureLabel(failure: failure)
                    .padding(.horizontal, 20)
            }
            if model.changes?.canPush == true && (model.result != nil || model.count == 0) {
                PushBar(model: model)
            } else if let result = model.result {
                MoveOnBar(result: "\(result)", past: past)
            } else if model.isAsking {
                VStack(spacing: 10) {
                    if isCommit { CommitMessage(message: $model.message) }
                    HStack(spacing: 10) {
                        if model.files.count > 1 {
                            Button(isLast ? "First file" : "Next file", action: model.showNext)
                                .buttonStyle(.helmPlain)
                        }
                        Button { Task { await model.approve() } } label: {
                            FaceIDLabel(isCommit ? "Commit" : "Merge")
                        }
                        .buttonStyle(.helmMain)
                        .disabled(!model.canApprove)
                    }
                    .controlSize(.large)
                }
                .padding(.horizontal, 16)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    private var isLast: Bool { model.current == model.files.count - 1 }

    private var isCommit: Bool {
        if case .commit = model.subject { true } else { false }
    }

    /// The card this answered.
    private var past: String? {
        switch model.subject {
        case .commit: nil
        case .merge(let merge):
            Waiting.merge(
                swarm: merge.swarm, title: "", handle: merge.handle, task: merge.task,
                taskTitle: merge.taskTitle, into: merge.into, thread: nil, merging: false
            ).id
        case .issue(let merge):
            Waiting.issue(
                project: merge.ref.project, number: merge.ref.number, title: "", line: "",
                tone: .toMerge
            ).id
        }
    }
}

private struct CommitMessage: View {
    @Binding var message: String

    var body: some View {
        TextField(
            "Commit message", text: $message, prompt: .helmPrompt("Commit message"), axis: .vertical
        )
            .lineLimit(1...4)
            .padding(.horizontal, 16)
            .padding(.vertical, 14)
            .background(Color.helmCard, in: .rect(cornerRadius: 16))
    }
}

/// What's committed can go to the remote next.
private struct PushBar: View {
    let model: ReviewModel
    @Environment(Navigator.self) private var navigator

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            if let result = model.result {
                Text(result)
                    .font(.headline)
                    .padding(.horizontal, 4)
            }
            Button { Task { await model.push() } } label: {
                FaceIDLabel("Push \(model.changes?.branch ?? "")")
            }
            .buttonStyle(.helmMain)
            .disabled(model.isBusy)
            Button("Back to home") { navigator.goHome() }
                .buttonStyle(.helmPlain)
        }
        .controlSize(.large)
        .padding(.horizontal, 16)
    }
}

/// "1 file" or "3 files".
func fileCount(_ count: Int) -> String {
    String(AttributedString(localized: "^[\(count) file](inflect: true)").characters)
}

extension ComputerModel {
    /// Whose folder it is.
    func title(of folder: Folder) -> String? {
        switch folder {
        case .project(let id): projects.first { $0.id == id }?.name
        case .thread(let id): threadTitles[id]
        }
    }
}
