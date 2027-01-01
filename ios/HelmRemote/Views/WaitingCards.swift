import HelmRemoteCore
import SwiftUI

/// Something that waits for an answer, answered in place when it's small.
struct WaitingCard: View {
    let waiting: Waiting
    @Environment(ComputerModel.self) private var computer

    var body: some View {
        switch waiting {
        case .permission(let ask):
            RequestCard(ask: ask, place: computer.places[ask.thread], source: computer.source(of: ask))
        case .signIn(let thread, let title, let harness):
            SignInCard(
                thread: thread, place: computer.places[thread], title: title, harness: harness)
        case .pausedSwarm(let swarm, let title, let reason):
            PausedSwarmCard(
                swarm: swarm, place: computer.places[swarm], title: title, reason: reason)
        case .merge(let swarm, let title, let handle, let task, let taskTitle, let into, _, let merging):
            MergeCard(
                merge: Merge(
                    swarm: swarm, handle: handle, task: task, taskTitle: taskTitle, into: into),
                place: computer.places[swarm], title: title, isMerging: merging)
        case .message(let swarm, let title, let seq, let from, let blocks, let at):
            MessageCard(
                swarm: swarm, place: computer.places[swarm], title: title, seq: seq, from: from,
                blocks: blocks,
                at: Date(milliseconds: at))
        case .issue(let project, let number, let title, let line, let tone):
            IssueCard(
                ref: IssueRef(project: project, number: number),
                place: computer.projectName(project), title: title, line: line, tone: tone)
        }
    }
}

/// An issue that can't go on: what it needs is on its own screen.
private struct IssueCard: View {
    let ref: IssueRef
    let place: String?
    let title: String
    let line: String
    let tone: IssueTone

    var body: some View {
        TextAndButton {
            VStack(alignment: .leading, spacing: 3) {
                CardSource(place: place, title: "T\(ref.number) · \(title)")
                Text(tone == .toMerge ? "Ready to merge" : line)
                    .fontWeight(.semibold)
                    .lineLimit(3)
                if tone == .toMerge && !line.isEmpty {
                    Text(line)
                        .font(.subheadline)
                        .foregroundStyle(.secondary)
                        .lineLimit(2)
                }
            }
            .accessibilityElement(children: .combine)
            NavigationLink(tone == .toMerge ? "Review" : "Open", value: Route.issue(ref))
                .buttonStyle(.helmSmall)
                // There can be several.
                .accessibilityLabel("Open T\(ref.number)")
        }
        .helmCard()
    }
}

/// Where it's from, and how long it's been waiting.
private struct CardSource: View {
    /// The project's folder.
    let place: String?
    let title: String
    var since: Date?

    var body: some View {
        HStack(spacing: 12) {
            Text.helmPlace(place, Text(title))
                .lineLimit(1)
            Spacer(minLength: 0)
            if let since {
                ThreadTime(updated: since)
            }
        }
        .font(.subheadline)
        .foregroundStyle(.secondary)
    }
}

struct RequestCard: View {
    let ask: Ask
    /// The project's folder, unless the screen says it.
    var place: String?
    /// What to call who asks: the thread, or in it the agent.
    let source: String
    @Environment(ComputerModel.self) private var computer
    @State private var isAnswering = false

    var body: some View {
        let answers = Answers(ask.options)
        VStack(alignment: .leading, spacing: 14) {
            NavigationLink(value: Route.request(ask)) {
                VStack(alignment: .leading, spacing: 10) {
                    CardSource(place: place, title: source, since: Date(milliseconds: ask.since))
                    if ask.isBrief {
                        AskTitle(ask: ask, call: ask.call)
                        if let call = ask.call { ToolParts(tool: call) }
                    } else {
                        LongRequest(ask: ask)
                    }
                }
                .multilineTextAlignment(.leading)
                .contentShape(.rect)
            }
            .buttonStyle(.plain)
            .accessibilityHint("Shows all of the request")
            // All of it is above. Otherwise it's read before it's allowed.
            if ask.isBrief && answers.allow != nil {
                AnswerButtons(answers: answers, answer: answer)
                    .disabled(isAnswering)
            } else {
                HStack(spacing: 10) {
                    Button("Reject") { answer(answers.reject) }
                        .disabled(isAnswering)
                    NavigationLink("Review", value: Route.request(ask))
                }
                .buttonStyle(.helmPlain)
            }
        }
        .helmCard()
    }

    private func answer(_ option: AskOption?) {
        isAnswering = true
        Task { [ask] in
            _ = await computer.answer(ask, with: option)
            isAnswering = false
        }
    }
}

/// The gist of a request that's too long for a card.
private struct LongRequest: View {
    let ask: Ask

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(ask.titleCommand ?? ask.title)
                .font(ask.titleCommand == nil ? .body : .callout.monospaced())
                .lineLimit(3)
            if let call = ask.call {
                LineCounts(added: UInt64(call.added), removed: UInt64(call.removed))
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }
}

private struct SignInCard: View {
    let thread: String
    let place: String?
    let title: String
    let harness: String

    var body: some View {
        NavigationLink(value: Route.thread(thread)) {
            VStack(alignment: .leading, spacing: 4) {
                CardSource(place: place, title: title)
                SignInText(harness: harness)
            }
            .helmCard()
        }
        .buttonStyle(.plain)
    }
}

private struct SignInText: View {
    let harness: String

    var body: some View {
        Text("Sign in to \(harness)")
            .fontWeight(.semibold)
        Text("Do this in Helm on your computer.")
            .font(.subheadline)
            .foregroundStyle(.secondary)
    }
}

/// In the thread itself: why nothing happens.
struct SignInNotice: View {
    let thread: String
    @Environment(ComputerModel.self) private var computer

    var body: some View {
        if let harness = computer.waiting.signIn(for: thread) {
            VStack(alignment: .leading, spacing: 4) {
                SignInText(harness: harness)
            }
            .helmCard()
        }
    }
}

extension [Waiting] {
    /// The agent that the thread can't go on without signing in to.
    func signIn(for thread: String) -> String? {
        for case .signIn(thread, _, let harness) in self { return harness }
        return nil
    }
}

private struct PausedSwarmCard: View {
    let swarm: String
    let place: String?
    let title: String
    let reason: String
    @Environment(ComputerModel.self) private var computer
    @State private var isBusy = false

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            VStack(alignment: .leading, spacing: 4) {
                CardSource(place: place, title: title)
                Text("Swarm paused")
                    .fontWeight(.semibold)
                Text(reason)
                    .font(.callout)
            }
            HStack(spacing: 10) {
                NavigationLink("Open", value: Route.swarm(swarm))
                    .buttonStyle(.helmPlain)
                Button("Resume", action: resume)
                    .buttonStyle(.helmMain)
                    .disabled(isBusy)
            }
        }
        .helmCard()
    }

    private func resume() {
        isBusy = true
        Task { [swarm] in
            await computer.ask { try await $0.resumeSwarm(swarm: swarm) }
            isBusy = false
        }
    }
}

private struct MergeCard: View {
    let merge: Merge
    let place: String?
    let title: String
    let isMerging: Bool

    var body: some View {
        TextAndButton {
            VStack(alignment: .leading, spacing: 3) {
                CardSource(place: place, title: title)
                Text("Merge @\(merge.handle)'s work")
                    .fontWeight(.semibold)
                Text(merge.taskTitle)
                    .font(.subheadline)
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
            }
            .accessibilityElement(children: .combine)
            // Approving is on the next screen, with what it's about.
            if isMerging {
                ProgressView()
                    .accessibilityLabel("Merging")
            } else {
                NavigationLink("Review", value: Route.review(.merge(merge)))
                    .buttonStyle(.helmSmall)
                    // There can be several.
                    .accessibilityLabel("Review @\(merge.handle)'s work")
            }
        }
        .helmCard()
    }
}

private struct MessageCard: View {
    let swarm: String
    let place: String?
    let title: String
    let seq: UInt64
    let from: String
    let blocks: [Block]
    let at: Date
    @Environment(ComputerModel.self) private var computer
    @State private var reply = ""
    @State private var isBusy = false

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            VStack(alignment: .leading, spacing: 6) {
                CardSource(place: place, title: title, since: at)
                Text("@\(from) writes")
                    .fontWeight(.semibold)
                MarkdownView(blocks: blocks)
            }
            TextField(
                "Reply to @\(from)", text: $reply, prompt: .helmPrompt("Reply to @\(from)"), axis: .vertical
            )
                .lineLimit(1...5)
                .padding(.horizontal, 14)
                .padding(.vertical, 12)
                .background(Color.helmInset, in: .rect(cornerRadius: 14))
            HStack(spacing: 10) {
                Button("Dismiss", action: dismiss)
                    .buttonStyle(.helmPlain)
                Button("Reply", action: send)
                    .buttonStyle(.helmMain)
                    .disabled(reply.isBlank)
            }
            .disabled(isBusy)
        }
        .helmCard()
    }

    private func send() {
        isBusy = true
        Task { [swarm, from, reply, seq] in
            await computer.ask {
                try await $0.writeToSwarm(swarm: swarm, to: from, text: reply)
                try await $0.dismissMessage(swarm: swarm, seq: seq)
            }
            isBusy = false
        }
    }

    private func dismiss() {
        isBusy = true
        Task { [swarm, seq] in
            await computer.ask { try await $0.dismissMessage(swarm: swarm, seq: seq) }
            isBusy = false
        }
    }
}
