import Foundation
import HelmRemoteCore
import LocalAuthentication
import Testing

@testable import HelmRemote

private func prompt(_ index: UInt32, _ text: String = "hi") -> Entry {
    Entry(index: index, body: .prompt(text: text, from: nil, human: true))
}

private func thought(_ index: UInt32) -> Entry {
    Entry(index: index, body: .thought(text: "hm", done: true))
}

private func thread(
    _ title: String, at: Int64, project: String = "p", swarm: String? = nil,
    status: Status = .quiet, unread: Bool = false
) -> ThreadRow {
    ThreadRow(
        id: title, project: project, title: title, harness: "Fake", status: status,
        statusLabel: "Ready", doing: nil, turnSince: nil, unread: unread, updatedAt: at,
        swarm: swarm, handle: nil, issue: nil)
}

private func swarm(_ title: String, running: Bool = false, paused: Bool = false) -> SwarmRow {
    SwarmRow(
        id: title, project: "p", title: title, led: true, running: running, paused: paused,
        stateLabel: "State", done: 1, total: 2, agents: [])
}

private func file(_ path: String, _ side: Side = .staged, added: UInt64? = 1, removed: UInt64? = 0) -> ChangedFile {
    ChangedFile(
        path: path, oldPath: nil, letter: "M", side: side, conflicted: false, added: added,
        removed: removed)
}

private func reply(_ index: UInt32, _ text: String) -> Entry {
    let span = Span(text: text, bold: false, italic: false, code: false, strike: false, link: nil)
    return Entry(
        index: index,
        body: .reply(blocks: [.text(spans: [span], heading: 0, indent: 0, marker: nil, quote: false)]))
}

@MainActor
struct ThreadModelTests {
    @Test func stepsBetweenMessagesAreOneRow() {
        let rows = TranscriptRow.rows(of: [
            prompt(3), thought(4), thought(5), Entry(index: 6, body: .asking(title: "Run it")),
            thought(7), prompt(8),
        ])
        #expect(rows.map(\.id) == [3, 4, 8])
        #expect(rows[1].content == .steps([thought(4), thought(5), thought(7)], turn: nil))
    }

    @Test func aTurnsOnlyRunOfStepsSaysHowLongItTook() {
        let end = EntryBody.turnEnd(label: "Worked for 2m", error: nil, plan: [])
        let one = TranscriptRow.rows(of: [
            prompt(0), thought(1), thought(2), reply(3, "Done"), Entry(index: 4, body: end),
        ])
        #expect(one.map(\.id) == [0, 1, 3])
        #expect(one[1].content == .steps([thought(1), thought(2)], turn: "Worked for 2m"))
        // With several, none of them is all of it.
        let two = TranscriptRow.rows(of: [
            prompt(0), thought(1), reply(2, "So"), thought(3), Entry(index: 4, body: end),
        ])
        #expect(two.map(\.content).last == .entry(end))
        // What went wrong is never folded away.
        let failed = EntryBody.turnEnd(label: "Failed", error: "No network", plan: [])
        let rows = TranscriptRow.rows(of: [prompt(0), thought(1), Entry(index: 2, body: failed)])
        #expect(rows.map(\.content).last == .entry(failed))
        // Nor is a plan: its row opens to it.
        let planned = EntryBody.turnEnd(
            label: "Finished 1 step · 2m", error: nil,
            plan: [PlanStep(text: "Look", done: true, active: false)])
        let followed = TranscriptRow.rows(of: [prompt(0), thought(1), Entry(index: 2, body: planned)])
        #expect(followed.map(\.content) == [
            .entry(prompt(0).body), .steps([thought(1)], turn: nil), .entry(planned),
        ])
        // The next turn's steps don't join the last one's.
        let next = TranscriptRow.rows(of: [
            prompt(0), thought(1), Entry(index: 2, body: end), thought(3),
        ])
        #expect(next.map(\.id) == [0, 1, 3])
    }

    @Test func theLatestWordsAreFromThisTurn() {
        let model = ThreadModel(id: "t")
        model.replace(from: 0, with: [prompt(0), reply(1, "Looking"), thought(2)])
        #expect(model.lastWords == "Looking")
        model.replace(from: 3, with: [prompt(3), thought(4)])
        #expect(model.lastWords == nil)
    }

    @Test func newEntriesReplaceTheEnd() {
        let model = ThreadModel(id: "t")
        model.replace(from: 0, with: [prompt(0, "a"), prompt(1, "b")])
        model.replace(from: 1, with: [prompt(1, "b and more"), prompt(2, "c")])
        #expect(model.rows.map(\.content) == [
            .entry(prompt(0, "a").body), .entry(prompt(1, "b and more").body), .entry(prompt(2, "c").body),
        ])
        // The thread started over.
        model.replace(from: 0, with: [prompt(0, "z")])
        #expect(model.rows.count == 1)
    }

    @Test func aLaterPieceDoesNotJoinWhatItIsNotNextTo() {
        let model = ThreadModel(id: "t")
        model.replace(from: 0, with: [prompt(0), prompt(1)])
        // Away for long: only the latest came, and there's a gap before it.
        model.replace(from: 50, with: [prompt(50), prompt(51)])
        #expect(model.rows.map(\.id) == [50, 51])
        // Then what was before it, asked for.
        model.replace(from: 0, with: (40...51).map { prompt($0) })
        #expect(model.rows.map(\.id) == Array(40...51))
    }
}

struct AskTests {
    private func tool(input: String, cut: Bool) -> Tool {
        Tool(
            id: "c", title: "mail: send", kind: "Other", state: .waiting, command: nil, input: input,
            parts: [], added: 0, removed: 0, cut: cut)
    }

    @Test func theWholeCallShowsOnlyWhileItIsTheOneAskedAbout() {
        var ask = Ask(
            thread: "t", threadTitle: "T", harness: "Fake", generation: 1, requestId: 1,
            title: "mail: send", options: [], call: tool(input: "start…", cut: true), digest: "1",
            since: 0)
        let whole = WholeTool(tool: tool(input: "start and end", cut: false), digest: "1")
        #expect(ask.call(whole: nil)?.input == "start…")
        #expect(ask.call(whole: whole)?.input == "start and end")
        // The agent changed it since: what was loaded is about something else.
        ask.digest = "2"
        #expect(ask.call(whole: whole)?.input == "start…")
    }
}

struct SourceTests {
    @Test func anAgentsRequestNamesItsSwarm() {
        func ask(_ thread: String, _ title: String) -> Ask {
            Ask(
                thread: thread, threadTitle: title, harness: "Fake", generation: 1, requestId: 1,
                title: "Run it", options: [], call: nil, digest: nil, since: 0)
        }
        func swarm(_ title: String, _ thread: String) -> SwarmRow {
            let agent = SwarmAgent(handle: "bo", role: "Worker", lead: false, thread: thread, phase: "Active")
            return SwarmRow(
                id: title, project: "p", title: title, led: true, running: true, paused: false,
                stateLabel: "Running", done: 0, total: 1, agents: [agent])
        }
        // Both have a @bo.
        let swarms = [swarm("Docs", "1"), swarm("Parser", "2")]
        #expect(ask("1", "@bo").source(in: swarms) == "@bo in Docs")
        #expect(ask("2", "@bo").source(in: swarms) == "@bo in Parser")
        #expect(ask("3", "Fix it").source(in: swarms) == "Fix it")
    }

    @Test func aThreadKnowsThatItWaitsForASignIn() {
        let waiting: [Waiting] = [.signIn(thread: "t", title: "Fix it", harness: "Fake")]
        #expect(waiting.signIn(for: "t") == "Fake")
        #expect(waiting.signIn(for: "u") == nil)
    }
}

struct AnswerTests {
    private func option(_ id: String, allows: Bool, always: Bool) -> AskOption {
        AskOption(id: id, name: id, allows: allows, always: always)
    }

    private func ask(_ title: String, call: Tool?) -> Ask {
        Ask(
            thread: "t", threadTitle: "T", harness: "Fake", generation: 1, requestId: 1, title: title,
            options: [], call: call, digest: nil, since: 0)
    }

    private func tool(command: String? = nil, parts: [ToolPart] = [], cut: Bool = false) -> Tool {
        Tool(
            id: "c", title: "Run", kind: "Run", state: .waiting, command: command, input: nil,
            parts: parts, added: 0, removed: 0, cut: cut)
    }

    @Test func theButtonsAnswerOnceAndTheRestIsNamed() {
        let answers = Answers([
            option("always", allows: true, always: true), option("once", allows: true, always: false),
            option("no", allows: false, always: false), option("never", allows: false, always: true),
        ])
        #expect(answers.allow?.id == "once")
        #expect(answers.reject?.id == "no")
        #expect(answers.others.map(\.id) == ["always", "never"])
        // Allowing for good never hides behind "Allow".
        #expect(Answers([option("always", allows: true, always: true)]).allow == nil)
    }

    @Test func onlyWhatACardShowsWholeCanBeAllowedThere() {
        #expect(ask("Run", call: tool(command: "npm test")).isBrief)
        #expect(ask("Run", call: nil).isBrief)
        #expect(ask("Run", call: tool(command: "npm test", parts: [.note(text: "Runs the tests")])).isBrief)
        #expect(!ask("Run", call: tool(command: "npm test", cut: true)).isBrief)
        #expect(!ask("Run", call: tool(command: String(repeating: "x", count: 500))).isBrief)
        #expect(!ask("Run", call: tool(command: Array(repeating: "x", count: 20).joined(separator: "\n"))).isBrief)
        #expect(!ask("Edit", call: tool(parts: [.diff(path: "a", lines: [])])).isBrief)
        #expect(!ask(String(repeating: "x", count: 500), call: nil).isBrief)
    }

    @Test func aQuotedTitleIsACommand() {
        #expect("`echo \\`hi\\``".quotedCommand == "echo `hi`")
        #expect("Run `x` and y".quotedCommand == nil)
    }
}

struct HomeTests {
    private func lists(_ threads: [ThreadRow], swarms: [SwarmRow] = [], waiting: [Waiting] = []) -> Lists {
        Lists(projects: [], threads: threads, swarms: swarms, waiting: waiting, boards: [], delegate: nil)
    }

    @Test func everyThreadHasOnePlace() {
        let home = HomeLists(
            lists(
                [
                    thread("Busy", at: 1, status: .working), thread("Asks", at: 2, status: .needsYou),
                    thread("Old", at: 3), thread("Broke", at: 4, status: .failed),
                    thread("Agent", at: 5, swarm: "Going", status: .working),
                ],
                swarms: [swarm("Going", running: true), swarm("Stuck", paused: true), swarm("Over")],
                waiting: [.pausedSwarm(swarm: "Stuck", title: "Stuck", reason: "Why")]))
        #expect(home.working.map(\.id) == ["Busy", "Going"])
        #expect(home.done.map(\.id) == ["Broke", "Old", "Over"])
    }

    @Test func unreadOnesStayWhenThereAreMany() {
        let many = (1...9).map { thread("\($0)", at: Int64($0), unread: $0 == 1) }
        let home = HomeLists(lists(many))
        #expect(home.done.map(\.id) == ["9", "8", "7", "6", "1"])
        #expect(home.hasMore)
        #expect(!HomeLists(lists(Array(many.prefix(3)))).hasMore)
    }

    @Test func aProjectsChangesAreOfferedOnceAndNotWhileItIsBusy() {
        let home = HomeLists(
            lists([
                thread("New", at: 9), thread("Old", at: 1), thread("There", at: 5, project: "q"),
                thread("Busy", at: 6, project: "q", status: .working),
            ]))
        #expect(home.committing == ["New"])
    }

    @Test func changesAddUpWhenAllLinesAreCounted() {
        func summary(_ unstaged: [ChangedFile]) -> ChangeSummary {
            ChangeSummary(
                Changes(
                    branch: "main", upstream: nil, ahead: 0, behind: 0, head: "h", tree: nil,
                    staged: [file("a", added: 2, removed: 1)], unstaged: unstaged, omitted: 0))
        }
        let both = summary([file("a", .unstaged, added: 3), file("b", .unstaged)])
        #expect(both.files == 2)
        #expect(both.added == 6)
        #expect(both.removed == 1)
        #expect(summary([file("new", .untracked, added: nil, removed: nil)]).added == nil)
    }

    @Test func theNextOneHasAScreen() {
        let merge = Waiting.merge(
            swarm: "s", title: "S", handle: "cy", task: 1, taskTitle: "T", into: "main", thread: nil,
            merging: false)
        let waiting: [Waiting] = [.pausedSwarm(swarm: "s", title: "S", reason: "Why"), merge]
        #expect(waiting.next(past: nil)?.route == .review(.merge(Merge(swarm: "s", handle: "cy", task: 1, taskTitle: "T", into: "main"))))
        #expect(waiting.next(past: merge.id) == nil)
        #expect(waiting.needed == 2)
    }
}

@MainActor
struct ReviewTests {
    /// Not connected to anything: these tests ask nothing of it.
    private let client = HelmClient(noHandle: HelmClient.NoHandle())

    private func review(_ tree: String, _ paths: String...) -> Review {
        Review(files: paths.map { file($0) }, omitted: 0, work: Work(base: "b", tree: tree))
    }

    @Test func goesThroughTheFilesAndStartsOverWhenTheWorkChanged() {
        let model = ReviewModel(subject: .commit(.project(id: "p")), client: client)
        model.show(review("1", "a", "b"))
        #expect(model.file?.path == "a")
        model.showNext()
        #expect(model.file?.path == "b")
        // The same work again: they stay where they are.
        model.show(review("1", "a", "b"))
        #expect(model.file?.path == "b")
        model.showNext()
        #expect(model.file?.path == "a")
        model.showNext()
        model.show(review("2", "a", "b", "c"))
        #expect(model.current == 0)
        #expect(model.seen.isEmpty)
    }

    @Test func aCommitTakesFilesAndAMessage() {
        let model = ReviewModel(subject: .commit(.project(id: "p")), client: client)
        model.message = "Fix it"
        #expect(!model.canApprove)
        model.show(review("1"))
        #expect(!model.canApprove)
        model.show(review("2", "a"))
        #expect(model.canApprove)
        model.message = " "
        #expect(!model.canApprove)
    }

    @Test func aMergeWithoutChangesStillWantsAnAnswer() {
        let merge = Merge(swarm: "s", handle: "cy", task: 1, taskTitle: "T", into: "main")
        let model = ReviewModel(subject: .merge(merge), client: client)
        #expect(!model.canApprove)
        model.show(review("1"))
        #expect(model.isAsking && model.canApprove)
        // There's nothing to commit in a folder without changes.
        let commit = ReviewModel(subject: .commit(.project(id: "p")), client: client)
        commit.show(review("1"))
        #expect(!commit.isAsking)
    }
}

struct NewWorkTests {
    @Test func aSwarmStartsWithWhatWasChosen() {
        var work = NewWork()
        #expect(!work.canStart)
        work.project = "p"
        work.text = "Do it"
        #expect(!work.canStart)
        work.fit([Harness(id: "a", name: "A", isDefault: true, ready: true, note: nil, model: nil, models: [])])
        #expect(work.canStart)
        #expect(work.form.agents.count == 1)
        #expect(work.form.workers == nil)
        #expect(work.form.askBeforeMerge)
        work.isLed = false
        work.workersDiffer = true
        #expect(work.form.agents.count == 2)
        #expect(work.form.workers == nil)
    }
}

struct SectionTests {
    private let lists = Lists(
        projects: [Project(id: "p", name: "Parser", path: "~/p"), Project(id: "q", name: "Site", path: "~/q")],
        threads: [
            thread("Old", at: 1), thread("New", at: 2), thread("In a swarm", at: 3, swarm: "s"),
            thread("Other", at: 4, project: "q"),
        ],
        swarms: [], waiting: [], boards: [], delegate: nil)

    @Test func projectsListTheirOwnThreadsLatestFirst() {
        let sections = ProjectSection.sections(of: lists)
        #expect(sections.map { $0.threads.map(\.title) } == [["New", "Old"], ["Other"]])
    }

    @Test func newWorkGoesWhereSomethingLastHappened() {
        #expect(lists.latestProject == "q")
        // Also when that was in a swarm.
        var later = lists
        later.threads.append(thread("@bo", at: 5, swarm: "s"))
        #expect(later.latestProject == "p")
        #expect(Lists(projects: lists.projects, threads: [], swarms: [], waiting: [], boards: [], delegate: nil).latestProject == "p")
    }

    @Test func everyThreadAndSwarmHasItsFoldersName() {
        var all = lists
        all.swarms.append(swarm("Docs"))
        all.threads.append(thread("Lost", at: 6, project: "gone"))
        #expect(all.places["Old"] == "Parser")
        #expect(all.places["Other"] == "Site")
        #expect(all.places["In a swarm"] == "Parser")
        #expect(all.places["Docs"] == "Parser")
        #expect(all.places["Lost"] == nil)
    }

    @Test func searchingFindsTitlesAndProjects() {
        let sections = ProjectSection.sections(of: lists)
        #expect(ProjectSection.matching("old", in: sections).flatMap(\.threads).map(\.title) == ["Old"])
        #expect(ProjectSection.matching("parser", in: sections).first?.threads.count == 2)
        #expect(ProjectSection.matching("nothing", in: sections).isEmpty)
        #expect(ProjectSection.matching(" ", in: sections) == sections)
    }
}

struct AgentChoiceTests {
    private let harnesses = [
        Harness(id: "a", name: "A", isDefault: false, ready: true, note: nil, model: nil, models: []),
        Harness(
            id: "b", name: "B", isDefault: true, ready: true, note: nil, model: nil,
            models: [
                Model(
                    value: "smart", name: "Smart", description: nil,
                    reasoning: [Choice(value: "high", name: "High", description: nil)])
            ]),
    ]

    @Test func startsWithTheDefaultAndKeepsWhatFits() {
        var choice = AgentChoice()
        choice.fit(harnesses)
        #expect(choice.harness == "b")
        choice.model = "smart"
        choice.reasoning = "high"
        choice.fit(harnesses)
        #expect(choice.pick == AgentPick(harness: "b", model: "smart", reasoning: "high"))
        choice.harness = "a"
        choice.fit(harnesses)
        #expect(choice.pick == AgentPick(harness: "a", model: nil, reasoning: nil))
    }
}

struct ChangesTests {
    @Test func movingAFileNamesBothItsPaths() async {
        let file = ChangedFile(
            path: "b", oldPath: "a", letter: "R", side: .staged, conflicted: false, added: nil,
            removed: nil)
        #expect(await ChangesModel.paths(of: [file]) == ["a", "b"])
    }
}

struct PairingStoreTests {
    private let store = PairingStore(service: "com.sk.helm.remote.tests.\(UUID().uuidString)")

    @Test func keepsUpdatesAndForgets() throws {
        defer { try? store.removeAll() }
        #expect(try store.all().isEmpty)
        let (keys, _) = try SigningKeys.create()
        var pairing = Pairing(id: "mac", record: Data([1]), identity: Data([2]), keys: keys)
        try store.save(pairing)
        pairing.record = Data([3])
        try store.save(pairing)
        try store.save(Pairing(id: "other", record: Data(), identity: Data(), keys: keys))
        #expect(try store.all().first == pairing)
        try store.remove("mac")
        #expect(try store.all().map(\.id) == ["other"])
    }

    @Test func keysSignAfterComingBackFromTheKeychain() throws {
        let (keys, publicKeys) = try SigningKeys.create()
        #expect(publicKeys.p256.count == 65)
        #expect(publicKeys.mldsa.count == 1952)
        let data = try PropertyListEncoder().encode(keys)
        let back = try PropertyListDecoder().decode(SigningKeys.self, from: data)
        let signatures = try back.sign(Data("hi".utf8), with: LAContext())
        #expect(signatures.mldsa.count == 3309)
    }
}
