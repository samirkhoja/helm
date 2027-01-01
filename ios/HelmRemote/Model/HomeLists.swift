import Foundation
import HelmRemoteCore

/// A thread or a swarm, as Home lists it.
enum Job: Identifiable, Equatable, Sendable {
    case thread(ThreadRow)
    /// With when something last happened in it.
    case swarm(SwarmRow, updatedAt: Int64)

    var id: String {
        switch self {
        case .thread(let thread): thread.id
        case .swarm(let swarm, _): swarm.id
        }
    }

    var project: String {
        switch self {
        case .thread(let thread): thread.project
        case .swarm(let swarm, _): swarm.project
        }
    }

    var updatedAt: Int64 {
        switch self {
        case .thread(let thread): thread.updatedAt
        case .swarm(_, let updatedAt): updatedAt
        }
    }

    fileprivate var isUnread: Bool {
        if case .thread(let thread) = self { thread.unread } else { false }
    }
}

/// What Home shows below what waits for the human: what's going on, and what
/// came of the rest. Agents of a swarm are in the swarm's row.
struct HomeLists: Equatable, Sendable {
    var working: [Job] = []
    var done: [Job] = []
    /// There are more in All threads.
    var hasMore = false
    /// The done threads whose row offers to commit what's in their project's
    /// folder: the latest in each, and only while nothing works there.
    var committing: Set<String> = []
    /// Boards with something on them.
    var boards: [BoardRow] = []

    /// How many done ones to show.
    static let mostDone = 5

    init() {}

    init(_ lists: Lists) {
        var latest: [String: Int64] = [:]
        for thread in lists.threads {
            if let swarm = thread.swarm {
                latest[swarm] = max(latest[swarm] ?? 0, thread.updatedAt)
            }
        }
        // It has a card of its own.
        let waiting = Set(
            lists.waiting.compactMap { waiting in
                if case .pausedSwarm(let swarm, _, _) = waiting { swarm } else { nil }
            })
        var done: [Job] = []
        for thread in lists.threads where thread.swarm == nil && thread.issue == nil {
            switch thread.status {
            case .working: working.append(.thread(thread))
            case .quiet, .failed: done.append(.thread(thread))
            case .needsYou: break
            }
        }
        for swarm in lists.swarms where !waiting.contains(swarm.id) {
            let job = Job.swarm(swarm, updatedAt: latest[swarm.id] ?? 0)
            if swarm.running || swarm.paused { working.append(job) } else { done.append(job) }
        }
        boards = lists.boards.filter(\.isUsed)
        done.sort { $0.updatedAt > $1.updatedAt }
        // What they haven't read comes before what they have, however old.
        let shown = Set(
            (done.filter(\.isUnread) + done.filter { !$0.isUnread }).prefix(Self.mostDone).map(\.id))
        hasMore = shown.count < done.count
        self.done = done.filter { shown.contains($0.id) }

        var busy = Set(working.map(\.project))
        // An issue's agent works in a folder of its own.
        busy.formUnion(
            lists.threads.filter { $0.status == .needsYou && $0.issue == nil }.map(\.project))
        for case .thread(let thread) in self.done where busy.insert(thread.project).inserted {
            committing.insert(thread.id)
        }
    }
}

/// How much isn't committed in a folder.
struct ChangeSummary: Equatable, Sendable {
    let files: Int
    /// Lines, unless git doesn't count some of them, such as in new files.
    let added: UInt64?
    let removed: UInt64?

    init(_ changes: Changes) {
        let all = changes.staged + changes.unstaged
        files = Set(all.map(\.path)).count + Int(changes.omitted)
        let isCounted = changes.omitted == 0 && all.allSatisfy { $0.added != nil && $0.removed != nil }
        added = isCounted ? all.compactMap(\.added).reduce(0, +) : nil
        removed = isCounted ? all.compactMap(\.removed).reduce(0, +) : nil
    }
}

extension [Waiting] {
    /// How many need an answer: a merge that's under way has one.
    var needed: Int {
        count { waiting in
            if case .merge(_, _, _, _, _, _, _, let merging) = waiting { !merging } else { true }
        }
    }
}

extension Lists {
    /// The project something last happened in, in a thread or a swarm.
    var latestProject: String? {
        threads.max { $0.updatedAt < $1.updatedAt }?.project ?? projects.first?.id
    }

    /// The project's name for each thread and swarm.
    var places: [String: String] {
        let names = Dictionary(projects.map { ($0.id, $0.name) }, uniquingKeysWith: { $1 })
        let working = threads.map { ($0.id, $0.project) } + swarms.map { ($0.id, $0.project) }
        return Dictionary(working, uniquingKeysWith: { $1 }).compactMapValues { names[$0] }
    }
}
