import HelmRemoteCore
import Observation
import SwiftUI

/// A folder's changes with what's staged, as they were when they were last
/// read: to commit only some of them.
@MainActor
@Observable
final class ChangesModel {
    let folder: Folder
    private(set) var changes: Changes?
    private(set) var failure: Failure?
    /// What the last commit or push said.
    private(set) var done: String?
    private(set) var isBusy = false
    var message = ""

    @ObservationIgnored private let client: HelmClient

    init(folder: Folder, client: HelmClient) {
        self.folder = folder
        self.client = client
    }

    func load() async {
        do {
            changes = try await client.changes(folder: folder)
            failure = nil
        } catch {
            if !Task.isCancelled { failure = Failure(error) }
        }
    }

    func stage(_ files: [ChangedFile]) async {
        let paths = Self.paths(of: files)
        await run { [client, folder] in try await client.stage(folder: folder, paths: paths) }
    }

    func unstage(_ files: [ChangedFile]) async {
        let paths = Self.paths(of: files)
        await run { [client, folder] in try await client.unstage(folder: folder, paths: paths) }
    }

    /// Commits what the human sees here, and nothing that was staged since.
    func commit() async {
        guard let tree = changes?.tree else { return }
        await run { [client, folder, message] in
            let said = try await client.commit(folder: folder, message: message, tree: tree)
            self.done = said
            self.message = ""
        }
    }

    func push() async {
        guard let branch = changes?.branch, let head = changes?.head else { return }
        await run { [client, folder] in
            self.done = try await client.push(folder: folder, branch: branch, head: head)
        }
    }

    private func run(_ work: () async throws -> Void) async {
        isBusy = true
        defer { isBusy = false }
        done = nil
        var problem: Failure?
        do {
            try await work()
        } catch ClientError.Cancelled {
            return
        } catch {
            problem = Failure(error)
        }
        // Also when it failed: what's here may be why.
        await load()
        if let problem { failure = problem }
    }

    /// A moved file is two paths to git.
    static func paths(of files: [ChangedFile]) -> [String] {
        files.flatMap { [$0.oldPath, $0.path].compactMap(\.self) }
    }

    /// There's something the other side doesn't have.
    var canPush: Bool { changes?.canPush ?? false }
}

struct ChangesScreen: View {
    let folder: Folder
    @Environment(ComputerModel.self) private var computer
    @State private var model: ChangesModel?

    var body: some View {
        ZStack {
            if let model {
                ChangesList(model: model)
            }
        }
        .navigationTitle("Choose files")
        .navigationBarTitleDisplayMode(.inline)
        .task {
            let model = self.model ?? ChangesModel(folder: folder, client: computer.client)
            self.model = model
            await model.load()
        }
    }
}

private struct ChangesList: View {
    let model: ChangesModel

    var body: some View {
        List {
            ConnectionSection()
            if let failure = model.failure {
                Label(failure.message, systemImage: "exclamationmark.triangle")
                    .font(.footnote)
                    .foregroundStyle(.red)
            }
            if let done = model.done {
                Label(done, systemImage: "checkmark.circle")
                    .font(.footnote)
                    .foregroundStyle(Color.helmOnline)
            }
            if let changes = model.changes {
                FilesSection(
                    title: "Staged", files: changes.staged, folder: model.folder,
                    action: "Unstage", symbol: "minus.circle", isBusy: model.isBusy,
                    move: { files in Task { await model.unstage(files) } })
                if !changes.staged.isEmpty {
                    CommitSection(model: model)
                }
                FilesSection(
                    title: "Not staged", files: changes.unstaged, folder: model.folder,
                    action: "Stage", symbol: "plus.circle", isBusy: model.isBusy,
                    move: { files in Task { await model.stage(files) } })
                if changes.omitted > 0 {
                    Text("\(changes.omitted) more files aren't shown")
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                }
                if model.canPush {
                    PushSection(model: model, changes: changes)
                }
            }
        }
        .helmList()
        .refreshable { await model.load() }
        .navigationSubtitle(model.changes?.branch ?? "")
        .helmTopBar()
        .overlay {
            if let changes = model.changes {
                if changes.staged.isEmpty && changes.unstaged.isEmpty && !model.canPush {
                    ContentUnavailableView("No changes", systemImage: "checkmark")
                }
            } else if model.failure == nil {
                ProgressView()
            }
        }
    }
}

private struct FilesSection: View {
    let title: LocalizedStringKey
    let files: [ChangedFile]
    let folder: Folder
    let action: LocalizedStringKey
    let symbol: String
    let isBusy: Bool
    let move: ([ChangedFile]) -> Void

    var body: some View {
        if !files.isEmpty {
            Section {
                ForEach(files) { file in
                    HStack {
                        Button(action, systemImage: symbol) { move([file]) }
                            .labelStyle(.iconOnly)
                            .buttonStyle(.borderless)
                            .disabled(isBusy)
                        NavigationLink {
                            FileDiffScreen(file: file) { client in
                                try await client.diff(folder: folder, path: file.path, side: file.side)
                            }
                        } label: {
                            FileRow(file: file)
                        }
                    }
                }
            } header: {
                HStack {
                    Text(title)
                    Spacer()
                    if files.count > 1 {
                        Button("All") { move(files) }
                            .font(.footnote)
                            .disabled(isBusy)
                            .accessibilityLabel(Text("\(Text(action)) all"))
                    }
                }
            }
        }
    }
}

private struct FileRow: View {
    let file: ChangedFile

    var body: some View {
        HStack(spacing: 10) {
            Text(file.letter)
                .font(.caption.monospaced().weight(.semibold))
                .foregroundStyle(file.conflicted ? .red : .secondary)
                .frame(width: 14)
            Text(file.path)
                .font(.footnote.monospaced())
                .lineLimit(2)
                .truncationMode(.head)
            Spacer(minLength: 4)
            LineCounts(added: file.added ?? 0, removed: file.removed ?? 0)
        }
    }
}

private struct CommitSection: View {
    @Bindable var model: ChangesModel

    var body: some View {
        Section {
            TextField(
                "Commit message", text: $model.message, prompt: .helmPrompt("Commit message"),
                axis: .vertical
            )
                .lineLimit(1...6)
            Button("Commit", systemImage: "faceid") {
                Task { await model.commit() }
            }
            .disabled(model.message.isBlank || model.isBusy || model.changes?.tree == nil)
        }
    }
}

private struct PushSection: View {
    let model: ChangesModel
    let changes: Changes

    var body: some View {
        Section {
            Button("Push \(changes.branch ?? "")", systemImage: "faceid") {
                Task { await model.push() }
            }
            .disabled(model.isBusy)
        } footer: {
            if changes.upstream == nil {
                Text("This branch isn't on a remote yet.")
            } else {
                Text("\(changes.ahead) commits to push")
            }
        }
    }
}

private struct FileDiffScreen: View {
    let file: ChangedFile
    let load: @Sendable (HelmClient) async throws -> [DiffLine]
    @Environment(ComputerModel.self) private var computer
    @State private var lines: [DiffLine]?
    @State private var failure: Failure?

    var body: some View {
        ScrollView {
            if let lines {
                DiffView(lines: lines)
                    .textSelection(.enabled)
            }
        }
        .overlay {
            if let failure {
                ContentUnavailableView(
                    "Can't show this change", systemImage: "doc.questionmark",
                    description: Text(failure.message))
            } else if let lines {
                if lines.isEmpty { ContentUnavailableView("Nothing to show", systemImage: "doc") }
            } else {
                ProgressView()
            }
        }
        .background(Color.helmGround)
        .navigationTitle((file.path as NSString).lastPathComponent)
        .navigationSubtitle((file.path as NSString).deletingLastPathComponent)
        .helmTopBar()
        .navigationBarTitleDisplayMode(.inline)
        .task {
            do {
                lines = try await load(computer.client)
            } catch {
                if !Task.isCancelled { failure = Failure(error) }
            }
        }
    }
}
