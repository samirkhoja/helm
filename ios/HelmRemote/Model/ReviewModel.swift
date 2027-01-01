import Foundation
import HelmRemoteCore
import Observation

/// A merge that waits for an answer.
struct Merge: Hashable {
    let swarm: String
    let handle: String
    let task: UInt32
    let taskTitle: String
    let into: String
}

/// A finished issue to look over and merge.
struct IssueMerge: Hashable {
    let ref: IssueRef
    let title: String
    let into: String?
}

/// What an approval on the review screen does.
enum ReviewSubject: Hashable {
    /// Commits everything in a folder that isn't committed yet.
    case commit(Folder)
    case merge(Merge)
    case issue(IssueMerge)
}

/// Changes to look through and then approve, all of them or none. They stay
/// as they were when they were read, and approving names exactly those.
@MainActor
@Observable
final class ReviewModel {
    enum Diff: Equatable {
        case lines([DiffLine])
        case failed(Failure)
    }

    let subject: ReviewSubject
    private(set) var review: Review?
    /// The branch, and what's there to push.
    private(set) var changes: Changes?
    /// The file that's shown, by its place.
    private(set) var current = 0
    private(set) var seen: Set<String> = []
    private(set) var diffs: [String: Diff] = [:]
    private(set) var failure: Failure?
    /// What came of approving.
    private(set) var result: String?
    private(set) var isBusy = false
    var message = ""

    @ObservationIgnored private let client: HelmClient

    init(subject: ReviewSubject, client: HelmClient) {
        self.subject = subject
        self.client = client
    }

    var files: [ChangedFile] { review?.files ?? [] }

    var file: ChangedFile? { files.indices.contains(current) ? files[current] : nil }

    /// How many files, also those that weren't sent.
    var count: Int { files.count + Int(review?.omitted ?? 0) }

    /// There's something to say yes to. A worker that changed nothing still
    /// waits for its merge.
    var isAsking: Bool {
        guard review != nil, result == nil else { return false }
        if case .commit = subject { return count > 0 }
        return true
    }

    var canApprove: Bool {
        guard isAsking, !isBusy else { return false }
        if case .commit = subject { return !message.isBlank }
        return true
    }

    // MARK: Looking

    func load() async {
        do {
            switch subject {
            case .commit(let folder):
                let changes = try await client.changes(folder: folder)
                show(try await client.folderReview(folder: folder), changes: changes)
            case .merge(let merge):
                show(try await client.mergeReview(swarm: merge.swarm, handle: merge.handle))
            case .issue(let merge):
                show(
                    try await client.issueReview(
                        project: merge.ref.project, number: merge.ref.number))
            }
            failure = nil
        } catch {
            if !Task.isCancelled { failure = Failure(error) }
        }
    }

    func show(_ review: Review, changes: Changes? = nil) {
        // What they saw of a file still holds while the work is the same.
        if review.work != self.review?.work {
            seen = []
            diffs = [:]
            current = 0
        }
        self.review = review
        self.changes = changes
    }

    func show(_ file: ChangedFile) {
        current = files.firstIndex { $0.id == file.id } ?? 0
    }

    func showNext() {
        current = files.isEmpty ? 0 : (current + 1) % files.count
    }

    /// Reads the shown file's change, once.
    func loadDiff() async {
        guard let file, let work = review?.work else { return }
        if case .lines = diffs[file.path] { return }
        do {
            let lines =
                switch subject {
                case .commit(let folder):
                    try await client.folderDiff(folder: folder, work: work, path: file.path)
                case .merge(let merge):
                    try await client.mergeDiff(
                        swarm: merge.swarm, handle: merge.handle, work: work, path: file.path)
                case .issue(let merge):
                    try await client.issueDiff(
                        project: merge.ref.project, number: merge.ref.number, work: work,
                        path: file.path)
                }
            guard review?.work == work else { return }
            diffs[file.path] = .lines(lines)
            seen.insert(file.path)
        } catch {
            if !Task.isCancelled && review?.work == work { diffs[file.path] = .failed(Failure(error)) }
        }
    }

    // MARK: Answering

    /// Brings in what was reviewed, or nothing if that changed.
    func approve() async {
        guard canApprove, let work = review?.work else { return }
        await run { [client, subject, message] in
            switch subject {
            case .commit(let folder):
                self.result = try await client.commitAll(folder: folder, message: message, work: work)
                // For what's there to push now.
                self.changes = try? await client.changes(folder: folder)
            case .merge(let merge):
                try await client.approveMerge(
                    swarm: merge.swarm, handle: merge.handle, task: merge.task, work: work)
                self.result = String(localized: "Merging @\(merge.handle)'s work into \(merge.into)")
            case .issue(let merge):
                try await client.mergeIssue(
                    project: merge.ref.project, number: merge.ref.number, work: work)
                self.result = String(
                    localized: "Merging T\(merge.ref.number) into \(merge.into ?? "your branch")")
            }
        }
    }

    func sendBack() async {
        guard case .merge(let merge) = subject else { return }
        await run { [client] in
            try await client.declineMerge(swarm: merge.swarm, handle: merge.handle)
            self.result = String(localized: "Sent back to @\(merge.handle)")
        }
    }

    func push() async {
        guard case .commit(let folder) = subject, let changes, let branch = changes.branch,
            let head = changes.head
        else { return }
        await run { [client] in
            self.result = try await client.push(folder: folder, branch: branch, head: head)
            self.changes = try? await client.changes(folder: folder)
        }
    }

    private func run(_ work: () async throws -> Void) async {
        isBusy = true
        defer { isBusy = false }
        failure = nil
        do {
            try await work()
        } catch ClientError.Cancelled {
            return
        } catch {
            // What changed is what they need to see now.
            if result == nil { await load() }
            failure = Failure(error)
        }
    }
}

extension Changes {
    /// There's something the other side doesn't have.
    var canPush: Bool {
        branch != nil && head != nil && (ahead > 0 || upstream == nil)
    }
}
