import Foundation
import HelmRemoteCore
import Observation
import UIKit

// SwiftUI has a `Link` too.
typealias Connection = HelmRemoteCore.Link

/// A project with what runs in it, as All threads lists it.
struct ProjectSection: Identifiable, Equatable {
    let project: Project
    let swarms: [SwarmRow]
    /// Those not in a swarm or for an issue, the latest first.
    let threads: [ThreadRow]
    /// Its board, and whether the computer has boards at all.
    var board: BoardRow?
    var hasBoard = false

    var id: String { project.id }

    static func sections(of lists: Lists) -> [ProjectSection] {
        let threads = Dictionary(grouping: lists.threads.filter { $0.swarm == nil && $0.issue == nil }, by: \.project)
        let swarms = Dictionary(grouping: lists.swarms, by: \.project)
        let boards = Dictionary(lists.boards.map { ($0.project, $0) }, uniquingKeysWith: { $1 })
        return lists.projects.map { project in
            ProjectSection(
                project: project,
                swarms: swarms[project.id] ?? [],
                threads: (threads[project.id] ?? []).sorted { $0.updatedAt > $1.updatedAt },
                board: boards[project.id], hasBoard: lists.delegate != nil)
        }
    }

    /// The sections with only what `query` is in, without empty ones.
    static func matching(_ query: String, in sections: [ProjectSection]) -> [ProjectSection] {
        let query = query.trimmingCharacters(in: .whitespaces)
        guard !query.isEmpty else { return sections }
        return sections.compactMap { section in
            if section.project.name.localizedCaseInsensitiveContains(query) { return section }
            let found = ProjectSection(
                project: section.project,
                swarms: section.swarms.filter { $0.title.localizedCaseInsensitiveContains(query) },
                threads: section.threads.filter { $0.title.localizedCaseInsensitiveContains(query) })
            return found.swarms.isEmpty && found.threads.isEmpty ? nil : found
        }
    }
}

/// One computer: its lists, its open threads, and what can be asked of it.
@MainActor
@Observable
final class ComputerModel: Identifiable {
    nonisolated let id: String
    private(set) var name: String
    private(set) var connection = Connection.stopped
    /// The lists came at least once.
    private(set) var hasLists = false
    private(set) var projects: [Project] = []
    private(set) var sections: [ProjectSection] = []
    private(set) var waiting: [Waiting] = []
    private(set) var home = HomeLists()
    private(set) var swarms: [String: SwarmRow] = [:]
    private(set) var threadTitles: [String: String] = [:]
    /// By project.
    private(set) var boards: [String: BoardRow] = [:]
    /// `nil` when Helm on the computer is too old to have it.
    private(set) var delegate: DelegateRow?
    /// The issue each thread is for, if it's for one.
    private(set) var issues: [String: IssueRef] = [:]
    /// The name of the project's folder that each thread and swarm works in.
    private(set) var places: [String: String] = [:]
    /// The project something last happened in: likely the one that's next.
    private(set) var latestProject: String?
    /// What went wrong last, until it's dismissed.
    var failure: Failure?

    @ObservationIgnored let client: HelmClient
    @ObservationIgnored private var pairing: Pairing
    @ObservationIgnored private let store: PairingStore
    /// The latest last. The computer sends these as they happen.
    @ObservationIgnored private var open: [ThreadModel] = []
    /// Requests under way.
    @ObservationIgnored private var busy = 0
    @ObservationIgnored private var stopping: Task<Void, Never>?
    @ObservationIgnored private var listening: Task<Void, Never>?
    @ObservationIgnored private var isRetired = false

    /// Threads that stay open after leaving them, to go back to at once.
    private static let keptOpen = 4

    init?(
        pairing: Pairing, store: PairingStore,
        prompting: @escaping @MainActor @Sendable (Bool) -> Void
    ) {
        let (changes, continuation) = AsyncStream.makeStream(of: Changed.self)
        guard
            let computer = readComputer(record: pairing.record),
            let client = try? HelmClient(
                identity: pairing.identity, computer: pairing.record,
                signer: FaceIDSigner(keys: pairing.keys, prompting: prompting),
                listener: Listener(changes: continuation))
        else { return nil }
        id = pairing.id
        name = computer.name
        self.client = client
        self.pairing = pairing
        self.store = store
        // One at a time, in the order they came.
        listening = Task { [weak self] in
            for await change in changes { await self?.apply(change) }
        }
    }

    // MARK: The connection

    func start() {
        stopping?.cancel()
        stopping = nil
        client.start()
    }

    func stop() {
        stopping?.cancel()
        stopping = nil
        client.stop()
    }

    /// iOS stops the app soon after it leaves the front. A message on its
    /// way gets a few seconds to arrive.
    func stopSoon() {
        guard busy > 0 else { return stop() }
        let application = UIApplication.shared
        let time = application.beginBackgroundTask { [weak self] in self?.stop() }
        stopping = Task {
            for _ in 0..<50 where busy > 0 && !Task.isCancelled {
                try? await Task.sleep(for: .milliseconds(100))
            }
            if !Task.isCancelled { client.stop() }
            // Long enough to tell the computer.
            try? await Task.sleep(for: .milliseconds(200))
            application.endBackgroundTask(time)
        }
    }

    /// It was removed, or paired again as another one: whatever still comes
    /// from it is no longer kept.
    func retire() {
        isRetired = true
        stop()
    }

    private func apply(_ change: Changed) async {
        guard !isRetired else { return }
        switch change {
        case .link:
            connection = client.link()
        case .lists:
            let (lists, sections, home) = await Self.lists(of: client)
            projects = lists.projects
            latestProject = lists.latestProject
            places = lists.places
            self.sections = sections
            self.home = home
            waiting = lists.waiting
            swarms = Dictionary(lists.swarms.map { ($0.id, $0) }, uniquingKeysWith: { $1 })
            threadTitles = Dictionary(
                lists.threads.map { ($0.id, $0.title) }, uniquingKeysWith: { $1 })
            boards = Dictionary(lists.boards.map { ($0.project, $0) }, uniquingKeysWith: { $1 })
            delegate = lists.delegate
            issues = Dictionary(
                lists.threads.compactMap { thread in
                    thread.issue.map { (thread.id, IssueRef(project: thread.project, number: $0)) }
                }, uniquingKeysWith: { $1 })
            hasLists = true
            // A thread's own state comes from the same place until it's open.
            for thread in open { thread.refresh(from: client) }
        case .thread(let id):
            open.first { $0.id == id }?.refresh(from: client)
        case .entries(let id, let from):
            guard let thread = open.first(where: { $0.id == id }) else { return }
            let entries = await Self.entries(of: client, thread: id, from: from)
            thread.replace(from: from, with: entries)
            thread.refresh(from: client)
        case .computer:
            let computer = client.computer()
            name = computer.name
            pairing.record = computer.record
            do { try store.save(pairing) } catch { failure = Failure(error) }
        }
    }

    // Reading turns Markdown and changes into what's shown, which can take a
    // while: not on the main thread.
    @concurrent
    private static func lists(of client: HelmClient) async -> (
        Lists, [ProjectSection], HomeLists
    ) {
        let lists = client.lists()
        return (lists, ProjectSection.sections(of: lists), HomeLists(lists))
    }

    @concurrent
    private static func entries(
        of client: HelmClient, thread: String, from: UInt32
    ) async -> [Entry] {
        client.entries(thread: thread, from: from)
    }

    // MARK: Threads

    /// A thread, followed from now on.
    func thread(_ id: String) -> ThreadModel {
        if let index = open.firstIndex(where: { $0.id == id }) {
            let thread = open.remove(at: index)
            open.append(thread)
            return thread
        }
        let thread = ThreadModel(id: id)
        thread.refresh(from: client)
        open.append(thread)
        client.openThread(thread: id)
        if open.count > Self.keptOpen { client.closeThread(thread: open.removeFirst().id) }
        return thread
    }

    func projectName(_ id: String) -> String? { projects.first { $0.id == id }?.name }

    /// The swarm that the thread is an agent of.
    func swarmTitle(of thread: String) -> String? {
        swarms.values.first { $0.has(thread) }?.title
    }

    /// Whose request it is.
    func source(of ask: Ask) -> String { ask.source(in: swarms.values) }

    // MARK: Asking

    /// Does something on the computer, and shows why when it can't. Returns
    /// `nil` then, and when the human said no to Face ID.
    @discardableResult
    func ask<Answer: Sendable>(
        _ work: @Sendable (HelmClient) async throws -> Answer
    ) async -> Answer? {
        busy += 1
        defer { busy -= 1 }
        do {
            return try await work(client)
        } catch ClientError.Cancelled {
            return nil
        } catch {
            failure = Failure(error)
            return nil
        }
    }
}

private final class Listener: ClientListener {
    private let changes: AsyncStream<Changed>.Continuation

    init(changes: AsyncStream<Changed>.Continuation) { self.changes = changes }

    func changed(what: Changed) { changes.yield(what) }
}
