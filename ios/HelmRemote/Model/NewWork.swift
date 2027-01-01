import Foundation
import HelmRemoteCore

/// What an agent runs on, while it's being chosen.
struct AgentChoice: Equatable, Identifiable {
    let id = UUID()
    var harness = ""
    var model: String?
    var reasoning: String?

    init(harness: String = "", model: String? = nil, reasoning: String? = nil) {
        self.harness = harness
        self.model = model
        self.reasoning = reasoning
    }

    var pick: AgentPick { AgentPick(harness: harness, model: model, reasoning: reasoning) }

    /// Starts with the computer's default agent, and drops what isn't there.
    mutating func fit(_ harnesses: [Harness]) {
        let found =
            harnesses.first { $0.id == harness } ?? harnesses.first(where: \.isDefault)
            ?? harnesses.first
        harness = found?.id ?? ""
        let model = found?.models.first { $0.value == self.model }
        self.model = model?.value
        reasoning = model?.reasoning.first { $0.value == reasoning }?.value
    }

    /// Its name, and what else was chosen: "Claude Code, Opus, High".
    func label(in harnesses: [Harness]) -> String {
        let found = harnesses.first { $0.id == harness }
        let model = found?.models.first { $0.value == self.model }
        let reasoning = model?.reasoning.first { $0.value == self.reasoning }
        return [found?.name, model?.name, reasoning?.name].compactMap(\.self).joined(separator: ", ")
    }
}

/// Something to start, while it's being written.
struct NewWork: Equatable {
    var project = ""
    var text = ""
    var isSwarm = false
    /// The one agent, or the lead of the swarm.
    var agent = AgentChoice()
    var isLed = true
    var workersDiffer = false
    var workers = AgentChoice()
    var maxWorkers = 3
    var peers = [AgentChoice(), AgentChoice()]
    var asksBeforeMerge = true

    /// How many agents the computer takes in a swarm.
    static let mostAgents = 8

    var canStart: Bool {
        !text.isBlank && !project.isEmpty
            && !(isSwarm && !isLed ? peers.contains { $0.harness.isEmpty } : agent.harness.isEmpty)
    }

    mutating func fit(_ harnesses: [Harness]) {
        agent.fit(harnesses)
        workers.fit(harnesses)
        for index in peers.indices { peers[index].fit(harnesses) }
    }

    /// Who does it, in a line.
    func who(in harnesses: [Harness]) -> String {
        guard isSwarm else { return agent.label(in: harnesses) }
        guard !isLed else { return String(localized: "\(agent.label(in: harnesses)) leads") }
        var names: [String] = []
        for peer in peers {
            let name = peer.label(in: harnesses)
            if !names.contains(name) { names.append(name) }
        }
        return String(localized: "\(peers.count) peers: \(names.formatted(.list(type: .and)))")
    }

    var form: SwarmForm {
        SwarmForm(
            project: project, goal: text, led: isLed,
            agents: isLed ? [agent.pick] : peers.map(\.pick),
            workers: isLed && workersDiffer ? workers.pick : nil,
            maxWorkers: UInt32(maxWorkers), askBeforeMerge: asksBeforeMerge)
    }
}
