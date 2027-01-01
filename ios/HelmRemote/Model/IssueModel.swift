import Foundation
import HelmRemoteCore
import Observation

/// An issue on a project's board.
struct IssueRef: Hashable {
    let project: String
    let number: UInt32
}

/// One issue, read again whenever something in it changed. What's being
/// written about it stays.
@MainActor
@Observable
final class IssueModel {
    let ref: IssueRef
    private(set) var issue: IssueView?
    private(set) var failure: Failure?
    private(set) var isBusy = false
    /// The option that's picked, in the question it's for.
    var picked: Picked?
    /// An answer, what to change, or how to go on.
    var said = ""

    struct Picked: Equatable {
        let question: UInt64
        let option: UInt32
    }

    @ObservationIgnored private let client: HelmClient

    init(ref: IssueRef, client: HelmClient) {
        self.ref = ref
        self.client = client
    }

    func load() async {
        do {
            show(try await client.issue(project: ref.project, number: ref.number))
            failure = nil
        } catch {
            if !Task.isCancelled { failure = Failure(error) }
        }
    }

    func show(_ issue: IssueView) {
        self.issue = issue
        // An answer is for the question they read, not for the next one.
        if let picked, !issue.questions.contains(where: { $0.id == picked.question }) {
            self.picked = nil
        }
    }

    /// What can be sent as an answer: an option, words, or both.
    func canAnswer(_ question: Question) -> Bool {
        !isBusy && (picked?.question == question.id || !said.isBlank)
    }

    func answer(_ question: Question) async {
        let choice = picked?.question == question.id ? picked?.option : nil
        await run { [client, ref, said] in
            try await client.answerQuestion(
                project: ref.project, number: ref.number, question: question.id, choice: choice,
                text: said)
        }
    }

    func take(_ step: IssueStep) async {
        // Only these are about what was written.
        let says = step == .goOn || step == .sendBack
        await run(keeping: !says) { [client, ref, said] in
            try await client.changeIssue(
                project: ref.project, number: ref.number, step: step, text: says ? said : "")
        }
    }

    func overrule(_ ruling: Ruling, choice: UInt32?, text: String) async -> String? {
        var note: String?
        await run(keeping: true) { [client] in
            note = try await client.overrule(ruling: ruling, choice: choice, text: text)
        }
        return note
    }

    private func run(keeping: Bool = false, _ work: () async throws -> Void) async {
        isBusy = true
        defer { isBusy = false }
        do {
            try await work()
            if !keeping { said = "" }
            await load()
        } catch ClientError.Cancelled {
            return
        } catch {
            // What changed is what they need to see now.
            await load()
            failure = Failure(error)
        }
    }
}

extension BoardRow {
    /// Something on it, or somebody at it.
    var isUsed: Bool { running || issues.contains { $0.column != .done } }

    /// How many issues wait for the human, also to let their agent run
    /// something.
    var needed: Int { issues.count { $0.waits || $0.tone == .needsYou } }

    var isWorking: Bool { agents.contains { $0.issue != nil } }

    func issues(in column: IssueColumn) -> [IssueRow] { issues.filter { $0.column == column } }
}

extension IssueColumn {
    /// What's closest to done comes first: there's one column on a phone.
    static let shown: [IssueColumn] = [.toMerge, .inProgress, .toDo, .done]
}

/// An issue while it's being written.
struct IssueDraft: Equatable {
    var title: String
    var detail: String
    var isLater = false
    /// It has an agent of its own; otherwise it runs on what the one that
    /// takes it runs on.
    var hasAgent: Bool
    var agent: AgentChoice

    init(_ issue: IssueView?) {
        title = issue?.title ?? ""
        detail = issue?.detailText ?? ""
        hasAgent = issue?.agent != nil
        agent = AgentChoice(
            harness: issue?.agent?.harness ?? "", model: issue?.agent?.model,
            reasoning: issue?.agent?.reasoning)
    }

    var pick: AgentPick? { hasAgent && !agent.harness.isEmpty ? agent.pick : nil }

    /// Starts with an agent that's there, once it's to have one.
    mutating func fit(_ harnesses: [Harness]) {
        if hasAgent && agent.harness.isEmpty { agent.fit(harnesses) }
    }

    /// Who does it, in a line. The computer's own words for what an `issue`
    /// has name models the phone doesn't know.
    func who(in harnesses: [Harness], was issue: IssueView?) -> String {
        guard let pick else { return String(localized: "Any free agent") }
        if pick == issue?.agent, let runsOn = issue?.runsOn { return runsOn }
        return agent.label(in: harnesses)
    }
}

/// A place on a board, while who's in it is being chosen.
struct SeatDraft: Equatable, Identifiable {
    var handle: String?
    var choice: AgentChoice

    var id: UUID { choice.id }

    init(_ seat: Seat) {
        handle = seat.handle
        choice = AgentChoice(harness: seat.harness, model: seat.model, reasoning: seat.reasoning)
    }

    /// One more, like the last.
    init(like last: SeatDraft?) {
        handle = nil
        choice = AgentChoice(
            harness: last?.choice.harness ?? "", model: last?.choice.model,
            reasoning: last?.choice.reasoning)
    }

    var form: SeatForm { SeatForm(handle: handle, agent: choice.pick) }

    /// The same agents in the same places.
    static func same(_ drafts: [SeatDraft], _ seats: [Seat]) -> Bool {
        drafts.map(\.form) == seats.map { SeatDraft($0).form }
    }

    /// How many a board has at most.
    static let most = 6
}

extension [Harness] {
    /// With those on the board, which may be in no list any more.
    func with(_ seats: [Seat]) -> [Harness] {
        var all = self
        for seat in seats where !all.contains(where: { $0.id == seat.harness }) {
            all.append(
                Harness(
                    id: seat.harness, name: seat.harnessName, isDefault: false, ready: true,
                    note: nil, model: nil, models: []))
        }
        return all
    }

    /// With what an issue has, for the same reason.
    func with(_ pick: AgentPick?) -> [Harness] {
        guard let pick, !contains(where: { $0.id == pick.harness }) else { return self }
        return self + [
            Harness(
                id: pick.harness, name: pick.harness, isDefault: false, ready: true, note: nil,
                model: nil, models: [])
        ]
    }
}
