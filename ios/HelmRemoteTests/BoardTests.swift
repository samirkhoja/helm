import Foundation
import HelmRemoteCore
import Testing

@testable import HelmRemote

private func issue(
    _ number: UInt32, _ column: IssueColumn, waits: Bool = false, line: String = ""
) -> IssueRow {
    IssueRow(
        number: number, title: "Issue \(number)", column: column,
        tone: waits ? .needsYou : .quiet, line: line, waits: waits, thread: nil, finishedAt: nil,
        version: 1)
}

private func seat(_ handle: String, on issue: UInt32? = nil) -> Seat {
    Seat(
        handle: handle, harness: "claude", harnessName: "Claude", model: nil, reasoning: nil,
        issue: issue)
}

private func board(_ project: String, running: Bool = false, _ issues: [IssueRow]) -> BoardRow {
    BoardRow(
        project: project, running: running, line: "Not started yet.",
        agents: [seat("ada"), seat("bo")], auto: false, commands: [], delegating: nil,
        issues: issues, omitted: 0)
}

private func thread(_ id: String, issue: UInt32?, status: Status = .working) -> ThreadRow {
    ThreadRow(
        id: id, project: "p", title: id, harness: "Fake", status: status, statusLabel: "Working",
        doing: nil, turnSince: nil, unread: false, updatedAt: 1, swarm: nil, handle: nil,
        issue: issue)
}

private func lists(threads: [ThreadRow] = [], boards: [BoardRow]) -> Lists {
    Lists(
        projects: [Project(id: "p", name: "demo", path: "~/demo")], threads: threads, swarms: [],
        waiting: [], boards: boards,
        delegate: DelegateRow(
            on: false, records: 0, conflicts: 0, busy: nil, score: nil, version: 1))
}

private func detail(
    questions: [Question] = [], agent: AgentPick? = nil, runsOn: String? = nil
) -> IssueView {
    IssueView(
        project: "p", number: 1, version: 1, title: "One", detail: [], detailText: "",
        author: nil, agent: agent, runsOn: runsOn, stands: "", tone: .needsYou, thread: nil, steps: [], canEdit: false,
        canMerge: false, questions: questions, stuck: nil, summary: [], tested: [], looked: nil,
        mergeError: nil, into: nil, rulings: [], history: [])
}

private func question(_ id: UInt64) -> Question {
    Question(
        id: id, text: "Which?", options: [Offer(label: "Red", detail: "")], hardToUndo: false,
        beingDecided: false, left: nil, likely: nil)
}

struct BoardListTests {
    @Test func anIssuesThreadIsWithItsBoard() {
        let lists = lists(
            threads: [
                thread("T1", issue: 1), thread("Mine", issue: nil, status: .quiet),
                thread("T2", issue: 2, status: .needsYou),
            ],
            boards: [board("p", running: true, [issue(1, .inProgress)])])
        let home = HomeLists(lists)
        #expect(home.working.isEmpty)
        #expect(home.done.map(\.id) == ["Mine"])
        // Its agent works in a folder of its own, so the project's can be
        // committed.
        #expect(home.committing == ["Mine"])
        #expect(home.boards.map(\.project) == ["p"])
        let section = ProjectSection.sections(of: lists)[0]
        #expect(section.threads.map(\.id) == ["Mine"])
        #expect(section.hasBoard && section.board != nil)
        #expect(board("p", [issue(1, .inProgress, waits: true), issue(2, .toDo)]).needed == 1)
    }

    @Test func onlyBoardsWithSomethingOnThemAreOnHome() {
        let boards = [
            board("idle", []), board("over", [issue(1, .done)]), board("open", [issue(1, .toDo)]),
            board("running", running: true, []),
        ]
        #expect(HomeLists(lists(boards: boards)).boards.map(\.project) == ["open", "running"])
    }

    @Test func anIssueThatWaitsComesNextAndHasAScreen() {
        let first = Waiting.issue(
            project: "p", number: 1, title: "One", line: "Asks: Which?", tone: .needsYou)
        let second = Waiting.issue(
            project: "p", number: 2, title: "Two", line: "", tone: .toMerge)
        #expect(first.id != second.id)
        let next = [first, second].next(past: first.id)
        #expect(next?.route == .issue(IssueRef(project: "p", number: 2)))
        #expect([first, second].needed == 2)
    }
}

@MainActor
struct IssueModelTests {
    /// Not connected to anything: this is about what's on the screen.
    private let model = IssueModel(
        ref: IssueRef(project: "p", number: 1), client: HelmClient(noHandle: HelmClient.NoHandle()))

    @Test func anAnswerIsForTheQuestionThatWasRead() {
        model.show(detail(questions: [question(1)]))
        #expect(!model.canAnswer(question(1)))
        model.picked = .init(question: 1, option: 0)
        #expect(model.canAnswer(question(1)))
        // Something else about it changed: what was picked holds.
        model.show(detail(questions: [question(1)]))
        #expect(model.picked != nil)
        model.show(detail(questions: [question(2)]))
        #expect(model.picked == nil && !model.canAnswer(question(2)))
        model.said = "Neither"
        #expect(model.canAnswer(question(2)))
    }
}

struct IssueDraftTests {
    private let codex = Harness(
        id: "codex", name: "Codex", isDefault: true, ready: true, note: nil, model: "big",
        models: [Model(value: "big", name: "Big", description: nil, reasoning: [])])

    @Test func aNewOneIsLeftToTheBoardUntilItsAgentIsChosen() {
        var draft = IssueDraft(nil)
        draft.fit([codex])
        #expect(draft.pick == nil && draft.who(in: [codex], was: nil) == "Any free agent")
        draft.hasAgent = true
        draft.fit([codex])
        draft.agent.model = "big"
        #expect(draft.pick == AgentPick(harness: "codex", model: "big", reasoning: nil))
        #expect(draft.who(in: [codex], was: nil) == "Codex, Big")
        draft.hasAgent = false
        #expect(draft.pick == nil)
    }

    @Test func oneThatHasAnAgentKeepsIt() {
        let pick = AgentPick(harness: "gone", model: "m", reasoning: "high")
        let issue = detail(agent: pick, runsOn: "Gone · M · High")
        var draft = IssueDraft(issue)
        // It's in no list, and stays all the same.
        draft.fit([codex])
        #expect(draft.pick == pick)
        #expect(draft.who(in: [codex], was: issue) == "Gone · M · High")
        #expect([codex].with(pick).map(\.id) == ["codex", "gone"])
        #expect([codex].with(AgentPick?.none).map(\.id) == ["codex"])
    }
}

struct SeatTests {
    @Test func agentsKeepTheirPlaces() {
        let seats = [seat("ada", on: 1), seat("bo")]
        var drafts = seats.map(SeatDraft.init)
        #expect(SeatDraft.same(drafts, seats))
        drafts.removeFirst()
        drafts.append(SeatDraft(like: drafts.last))
        #expect(!SeatDraft.same(drafts, seats))
        #expect(drafts.map(\.form.handle) == ["bo", nil])
        #expect(drafts[1].form.agent.harness == "claude")
    }

    @Test func anAgentThatsInNoListStaysOnTheBoard() {
        let listed = Harness(
            id: "codex", name: "Codex", isDefault: true, ready: true, note: nil, model: nil,
            models: [])
        #expect([listed].with([seat("ada")]).map(\.id) == ["codex", "claude"])
        #expect([listed].with([]).map(\.id) == ["codex"])
        var choice = SeatDraft(seat("ada")).choice
        choice.fit([listed].with([seat("ada")]))
        #expect(choice.harness == "claude")
    }
}
