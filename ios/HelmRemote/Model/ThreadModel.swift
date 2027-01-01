import Foundation
import HelmRemoteCore
import Observation

/// What the transcript shows as one row: an entry, or the run of steps an
/// agent took between two messages.
struct TranscriptRow: Identifiable, Equatable, Sendable {
    enum Content: Equatable, Sendable {
        case entry(EntryBody)
        /// With how the turn went, once it's over and these are all of its
        /// steps: "Worked for 2m".
        case steps([Entry], turn: String?)
    }

    /// Its first entry's place in the thread.
    let id: UInt32
    var content: Content

    static func rows(of entries: [Entry]) -> [TranscriptRow] {
        var rows: [TranscriptRow] = []
        /// The places of this turn's runs of steps.
        var runs: [Int] = []
        for entry in entries {
            switch entry.body {
            case .tool, .thought:
                if case .steps(let steps, nil) = rows.last?.content {
                    rows[rows.count - 1].content = .steps(steps + [entry], turn: nil)
                } else {
                    runs.append(rows.count)
                    rows.append(TranscriptRow(id: entry.index, content: .steps([entry], turn: nil)))
                }
            case .asking:
                // Its card says it.
                break
            // One with a plan has a row of its own, which opens to it.
            case .turnEnd(let label, nil, let plan) where plan.isEmpty && runs.count == 1:
                if case .steps(let steps, _) = rows[runs[0]].content {
                    rows[runs[0]].content = .steps(steps, turn: label)
                }
                runs = []
            case .turnEnd, .prompt:
                runs = []
                rows.append(TranscriptRow(id: entry.index, content: .entry(entry.body)))
            default:
                rows.append(TranscriptRow(id: entry.index, content: .entry(entry.body)))
            }
        }
        return rows
    }
}

/// An open thread.
@MainActor
@Observable
final class ThreadModel: Identifiable {
    nonisolated let id: String
    private(set) var title = ""
    private(set) var harness = ""
    private(set) var project = ""
    /// Its folder is the swarm's business.
    private(set) var isInSwarm = false
    private(set) var status = Status.quiet
    private(set) var statusLabel = ""
    private(set) var isUnread = false
    private(set) var isLoaded = false
    private(set) var asks: [Ask] = []
    /// What the agent follows in the turn under way, and the step it's on.
    private(set) var plan: [PlanStep] = []
    private(set) var planStep: Int?
    private(set) var settings: [Setting] = []
    private(set) var commands: [Command] = []
    private(set) var queued: UInt32 = 0
    private(set) var turnSince: Date?
    private(set) var installing: String?
    /// Entries before the first one here.
    private(set) var earlier: UInt32 = 0
    private(set) var context: Double?
    private(set) var rows: [TranscriptRow] = []
    /// What's being written.
    var draft = ""

    @ObservationIgnored private var entries: [Entry] = []

    init(id: String) { self.id = id }

    func refresh(from client: HelmClient) {
        guard let view = client.thread(thread: id) else { return }
        show(view)
    }

    func show(_ view: ThreadView) {
        if let row = view.row {
            title = row.title
            harness = row.harness
            project = row.project
            isInSwarm = row.swarm != nil
            status = row.status
            statusLabel = row.statusLabel
            isUnread = row.unread
        }
        isLoaded = view.loaded
        asks = view.asks
        plan = view.plan
        planStep = view.planStep.map(Int.init)
        settings = view.settings
        commands = view.commands
        queued = view.queued
        turnSince = view.turnSince.map(Date.init(milliseconds:))
        installing = view.installing
        earlier = view.earlier
        context = view.context
    }

    /// The latest thing the agent said since it was last asked something.
    var lastWords: String? {
        for row in rows.reversed() {
            switch row.content {
            case .entry(.reply(let blocks)):
                if let text = blocks.plainText, !text.isBlank { return text }
            case .entry(.prompt): return nil
            default: continue
            }
        }
        return nil
    }

    /// Everything from `from` on is now `new`.
    func replace(from: UInt32, with new: [Entry]) {
        // What came is all there is when it starts before what's here.
        let keep = entries.firstIndex { $0.index >= from } ?? entries.count
        entries.replaceSubrange(keep..., with: new)
        if let first = new.first, let last = entries[..<keep].last, last.index + 1 != first.index {
            entries.removeSubrange(..<keep)
        }
        rows = TranscriptRow.rows(of: entries)
    }
}
