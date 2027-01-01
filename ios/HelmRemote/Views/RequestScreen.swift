import HelmRemoteCore
import SwiftUI

/// Something an agent wants to do, all of it, and the answers it takes.
struct RequestScreen: View {
    /// As it was last. It stays here once it's answered.
    @State private var ask: Ask
    /// What came of answering here.
    @State private var result: LocalizedStringKey?
    @State private var isAnswering = false
    @Environment(ComputerModel.self) private var computer

    init(ask: Ask) { _ask = State(initialValue: ask) }

    var body: some View {
        let live = computer.waiting.ask(ask.id)
        ScrollView {
            VStack(alignment: .leading, spacing: 20) {
                RequestHeading(
                    ask: ask, place: computer.places[ask.thread], source: computer.source(of: ask),
                    computer: computer.name)
                RequestDetails(ask: ask)
            }
            .padding(.horizontal, 20)
            .padding(.vertical, 12)
        }
        .background(Color.helmGround)
        .helmTopBar()
        .helmBottomBar {
            if let result {
                MoveOnBar(result: result, past: ask.waitingId)
            } else if live == nil && computer.hasLists && !isAnswering {
                MoveOnBar(result: "Already answered", past: ask.waitingId)
            } else {
                AnswerBar(answers: Answers(ask.options), answer: answer)
                    .disabled(isAnswering)
            }
        }
        .navigationSubtitle(position)
        .navigationBarTitleDisplayMode(.inline)
        .onChange(of: live) { _, live in
            if let live { ask = live }
        }
    }

    /// Such as "1 of 2".
    private var position: LocalizedStringKey {
        guard computer.waiting.count > 1, let place = computer.waiting.firstIndex(where: { $0.id == ask.waitingId })
        else { return "" }
        return "\(place + 1) of \(computer.waiting.count)"
    }

    private func answer(_ option: AskOption?) {
        isAnswering = true
        Task { [ask] in
            if await computer.answer(ask, with: option) {
                result = option?.allows == true ? "Allowed" : "Rejected"
            }
            isAnswering = false
        }
    }
}

private struct RequestHeading: View {
    let ask: Ask
    let place: String?
    let source: String
    let computer: String

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            NavigationLink(value: Route.thread(ask.thread)) {
                HStack(spacing: 4) {
                    Text.helmPlace(place, Text(source))
                        .lineLimit(1)
                    Image(systemName: "chevron.right")
                        .imageScale(.small)
                }
                .font(.subheadline)
                .foregroundStyle(.secondary)
                .frame(minHeight: 32)
                .contentShape(.rect)
            }
            .buttonStyle(.plain)
            .accessibilityHint("Opens the thread")
            ScreenTitle(title: question)
            Text("\(ask.harness) asks")
                .font(.subheadline)
                .foregroundStyle(.secondary)
        }
    }

    private var question: String {
        switch ask.call?.kind {
        // Other tools call themselves that too.
        case "Run" where ask.titleCommand != nil || ask.call?.command != nil:
            String(localized: "Run this on \(computer)?")
        case "Edit": String(localized: "Make this change?")
        case "Delete": String(localized: "Delete this?")
        default: String(localized: "Allow this?")
        }
    }
}

/// What's asked, in the agent's own words, and the call it's about.
private struct RequestDetails: View {
    let ask: Ask
    @Environment(ComputerModel.self) private var computer
    @State private var isLoading = false
    @State private var showsAll = false
    /// The call with nothing cut from it, once the human asked for that.
    @State private var whole: WholeTool?

    /// At most this many lines of each change, until they ask for more.
    private static let lines = 60

    var body: some View {
        let call = ask.call(whole: whole)
        VStack(alignment: .leading, spacing: 14) {
            AskTitle(ask: ask, call: call)
            if let call {
                ToolParts(tool: call, limit: showsAll ? nil : Self.lines)
                if call.cut || (!showsAll && call.isLonger(than: Self.lines)) {
                    Button("Show all of it", action: showAll)
                        .fontWeight(.semibold)
                        .frame(minHeight: 44)
                        .disabled(isLoading)
                }
            }
        }
    }

    private func showAll() {
        guard let call = ask.call else { return }
        showsAll = true
        guard call.cut else { return }
        isLoading = true
        Task { [thread = ask.thread, id = call.id] in
            whole = await computer.ask { try await $0.wholeTool(thread: thread, toolId: id) }
            isLoading = false
        }
    }
}

/// A request's title. When that's the command it's shown as one.
struct AskTitle: View {
    let ask: Ask
    let call: Tool?

    var body: some View {
        if let command = ask.titleCommand {
            CommandBox(command: command)
        } else if ask.title != call?.command {
            Text(ask.title)
                .fixedSize(horizontal: false, vertical: true)
        }
        // Some agents ask in other words than they name the call.
        if let call, call.title != ask.title, call.title != call.command {
            Text(call.title)
                .font(.callout)
                .foregroundStyle(.secondary)
        }
    }
}

/// Yes, no, and what else the agent takes for an answer.
private struct AnswerBar: View {
    let answers: Answers
    let answer: (AskOption?) -> Void

    var body: some View {
        VStack(spacing: 10) {
            if !answers.others.isEmpty {
                Menu("Other answers") {
                    ForEach(answers.others) { option in
                        Button(option.name, systemImage: option.allows ? "faceid" : "xmark") {
                            answer(option)
                        }
                    }
                }
                .font(.subheadline.weight(.semibold))
                .frame(minHeight: 44)
            }
            AnswerButtons(answers: answers, answer: answer)
                .controlSize(.large)
        }
        .padding(.horizontal, 16)
    }
}

struct AnswerButtons: View {
    let answers: Answers
    let answer: (AskOption?) -> Void

    var body: some View {
        HStack(spacing: 10) {
            Button("Reject") { answer(answers.reject) }
                .buttonStyle(.helmPlain)
            if let allow = answers.allow {
                Button { answer(allow) } label: { FaceIDLabel("Allow") }
                    .buttonStyle(.helmMain)
            }
        }
    }
}

/// What came of it, and the way to the next thing that waits.
struct MoveOnBar: View {
    let result: LocalizedStringKey
    /// The one that's dealt with.
    let past: String?
    @Environment(ComputerModel.self) private var computer
    @Environment(Navigator.self) private var navigator

    var body: some View {
        let next = computer.waiting.next(past: past)
        VStack(alignment: .leading, spacing: 14) {
            Text(result)
                .font(.headline)
                .padding(.horizontal, 4)
            if let next {
                Button("Next: \(next.label)") { navigator.moveOn(to: next.route) }
                    .buttonStyle(.helmMain)
                    .lineLimit(1)
                Button("Back to home") { navigator.goHome() }
                    .buttonStyle(.helmPlain)
            } else {
                Button("Back to home") { navigator.goHome() }
                    .buttonStyle(.helmMain)
            }
        }
        .controlSize(.large)
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(.horizontal, 16)
    }
}

extension Ask {
    /// Its place among what waits.
    var waitingId: String { Waiting.permission(ask: self).id }
}

extension [Waiting] {
    func ask(_ id: String) -> Ask? {
        for case .permission(let ask) in self where ask.id == id { return ask }
        return nil
    }

    /// The first other one that has a screen to answer it on.
    func next(past: String?) -> (route: Route, label: String)? {
        for waiting in self where waiting.id != past {
            switch waiting {
            case .permission(let ask):
                return (.request(ask), ask.threadTitle)
            case .merge(let swarm, _, let handle, let task, let taskTitle, let into, _, false):
                let merge = Merge(
                    swarm: swarm, handle: handle, task: task, taskTitle: taskTitle, into: into)
                return (.review(.merge(merge)), String(localized: "merge @\(handle)'s work"))
            case .issue(let project, let number, let title, _, _):
                return (.issue(IssueRef(project: project, number: number)), "T\(number) · \(title)")
            default:
                continue
            }
        }
        return nil
    }
}
