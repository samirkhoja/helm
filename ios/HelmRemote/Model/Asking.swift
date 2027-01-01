import Foundation
import HelmRemoteCore

/// How a request can be answered: once each way, and in the agent's other
/// words.
struct Answers: Equatable {
    /// `nil` when the agent has no option for it. Saying no works anyway.
    let reject: AskOption?
    let allow: AskOption?
    let others: [AskOption]

    init(_ options: [AskOption]) {
        // What counts from now on has to be picked by its name.
        let reject = options.first { !$0.allows && !$0.always }
        let allow = options.first { $0.allows && !$0.always }
        self.reject = reject
        self.allow = allow
        others = options.filter { $0.id != reject?.id && $0.id != allow?.id }
    }
}

extension Ask {
    /// The call to show: all of it once that's here, as long as it's still
    /// the one that's asked about.
    func call(whole: WholeTool?) -> Tool? {
        if let whole, whole.digest == digest { whole.tool } else { call }
    }

    /// The command in the title, when agents quote it there.
    var titleCommand: String? { title.quotedCommand }

    /// It's little enough to see all of it on a card. Only then can the card
    /// allow it: anything else is opened first.
    var isBrief: Bool {
        guard let call else { return title.fits(240) }
        guard !call.cut else { return false }
        let inParts = call.parts.reduce(into: String?("")) { all, part in
            switch part {
            case .note(let text): all?.append(text + "\n")
            case .text(let blocks):
                guard let text = blocks.plainText else { return all = nil }
                all?.append(text + "\n")
            case .diff: all = nil
            }
        }
        guard let inParts else { return false }
        return [title, call.title == title ? "" : call.title, call.command ?? "", call.input ?? "", inParts]
            .joined(separator: "\n").fits(400)
    }
}

extension String {
    /// Without the backticks, when all of it is in them.
    var quotedCommand: String? {
        guard count > 2, hasPrefix("`"), hasSuffix("`") else { return nil }
        return dropFirst().dropLast().replacingOccurrences(of: "\\`", with: "`")
    }

    /// At most this long, and not many lines.
    fileprivate func fits(_ length: Int) -> Bool {
        count <= length && split(separator: "\n").count <= 8
    }
}

extension [Block] {
    /// What's written, without how. Tables have none.
    var plainText: String? {
        var lines: [String] = []
        for block in self {
            switch block {
            case .text(let spans, _, _, let marker, _):
                lines.append((marker.map { $0 + " " } ?? "") + spans.map(\.text).joined())
            case .code(_, let text, _): lines.append(text)
            case .rule: continue
            case .table: return nil
            }
        }
        return lines.joined(separator: "\n")
    }
}

extension ComputerModel {
    /// Answers a request. `nil` is a plain no. Returns whether it arrived.
    func answer(_ ask: Ask, with option: AskOption?) async -> Bool {
        let answered: Void? = await self.ask { client in
            if let option, option.allows {
                try await client.allow(
                    thread: ask.thread, generation: ask.generation, requestId: ask.requestId,
                    option: option.id, title: ask.title, digest: ask.digest)
            } else {
                try await client.reject(
                    thread: ask.thread, generation: ask.generation, requestId: ask.requestId,
                    option: option?.id)
            }
        }
        return answered != nil
    }
}

extension SwarmRow {
    func has(_ thread: String) -> Bool { agents.contains { $0.thread == thread } }
}

extension Ask {
    /// Whose request it is. Every swarm can have a @bo, so that alone wouldn't
    /// say what's being allowed.
    func source(in swarms: some Sequence<SwarmRow>) -> String {
        guard let swarm = swarms.first(where: { $0.has(thread) }) else { return threadTitle }
        return String(localized: "\(threadTitle) in \(swarm.title)")
    }
}
