import HelmRemoteCore
import SwiftUI

/// A swarm: how far it is, who's in it, and a line to them.
struct SwarmScreen: View {
    let id: String
    @Environment(ComputerModel.self) private var computer

    var body: some View {
        if let swarm = computer.swarms[id] {
            List {
                ConnectionSection()
                Group {
                    SwarmProgressSection(swarm: swarm)
                    SwarmAgentsSection(agents: swarm.agents)
                    SwarmMessageSection(swarm: swarm)
                }
                .listRowBackground(Color.helmCard)
            }
            .helmList()
            .navigationTitle(swarm.title)
            .navigationSubtitle(swarm.stateLabel)
            .helmTopBar()
            .navigationBarTitleDisplayMode(.inline)
        } else {
            ContentUnavailableView("This swarm is gone", systemImage: "person.3")
        }
    }
}

private struct SwarmProgressSection: View {
    let swarm: SwarmRow
    @Environment(ComputerModel.self) private var computer

    var body: some View {
        Section {
            ProgressView(value: Double(swarm.done), total: Double(max(swarm.total, 1))) {
                Text("\(swarm.done) of \(swarm.total) tasks done")
            }
            .padding(.vertical, 4)
            if swarm.paused {
                Button("Resume", systemImage: "play.fill") {
                    Task { [id = swarm.id] in
                        await computer.ask { try await $0.resumeSwarm(swarm: id) }
                    }
                }
            } else if swarm.running {
                Button("Pause", systemImage: "pause.fill") {
                    Task { [id = swarm.id] in
                        await computer.ask { try await $0.pauseSwarm(swarm: id) }
                    }
                }
            }
        }
    }
}

private struct SwarmAgentsSection: View {
    let agents: [SwarmAgent]

    var body: some View {
        Section("Agents") {
            ForEach(agents) { agent in
                NavigationLink(value: Route.thread(agent.thread)) {
                    HStack {
                        VStack(alignment: .leading, spacing: 3) {
                            Text(verbatim: "@\(agent.handle)")
                                .fontWeight(agent.lead ? .semibold : .regular)
                            Text(agent.role)
                                .font(.footnote)
                                .foregroundStyle(.secondary)
                        }
                        Spacer()
                        Text(agent.phase)
                            .font(.footnote)
                            .foregroundStyle(.secondary)
                    }
                }
            }
        }
    }
}

private struct SwarmMessageSection: View {
    let swarm: SwarmRow
    @Environment(ComputerModel.self) private var computer
    @State private var to: String?
    @State private var text = ""
    @State private var isSending = false

    var body: some View {
        Section("Message") {
            Picker("To", selection: $to) {
                Text("Everyone").tag(String?.none)
                ForEach(swarm.agents) { agent in
                    Text(verbatim: "@\(agent.handle)").tag(String?.some(agent.handle))
                }
            }
            // In one row, so that the keyboard doesn't cover the button.
            HStack(alignment: .bottom) {
                TextField(
                    "Write to the swarm", text: $text, prompt: .helmPrompt("Write to the swarm"),
                    axis: .vertical
                )
                    .lineLimit(1...6)
                    .frame(minHeight: 32)
                SendButton(send: send)
                    .disabled(text.isBlank || isSending)
            }
        }
    }

    private func send() {
        isSending = true
        Task { [swarm = swarm.id, to, text] in
            let sent: Void? = await computer.ask {
                try await $0.writeToSwarm(swarm: swarm, to: to, text: text)
            }
            if sent != nil { self.text = "" }
            isSending = false
        }
    }
}

extension String {
    var isBlank: Bool { allSatisfy(\.isWhitespace) }
}
