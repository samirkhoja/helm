import HelmRemoteCore
import SwiftUI

/// Who works on a board, and what they may do without asking.
struct BoardSettingsScreen: View {
    let project: String
    @Environment(ComputerModel.self) private var computer

    var body: some View {
        if let board = computer.boards[project] {
            Form {
                ConnectionSection()
                Group {
                    PermissionSection(board: board)
                    if let delegating = board.delegating {
                        Section {
                            SwitchRow(
                                title: "Decide for me on this board",
                                what: .boardDelegate(project: project), isOn: delegating)
                        } header: {
                            Text("Delegate")
                        } footer: {
                            Text(delegating
                                ? "Questions, commands they have to ask about and reviews of finished work are decided for you first. You still merge."
                                : "When an agent asks, you decide, and see what you'd likely pick.")
                        }
                    }
                    CommandSection(board: board)
                    SeatSections(board: board)
                }
                .listRowBackground(Color.helmCard)
                Section {} footer: {
                    Text("How many issues start in a day, and bringing them in from GitHub, are in Helm on your computer.")
                }
            }
            .helmList()
            .navigationTitle("Agents and permissions")
            .navigationSubtitle(computer.projectName(project) ?? "")
            .navigationBarTitleDisplayMode(.inline)
            .helmTopBar()
        } else {
            ContentUnavailableView("This board is gone", systemImage: "checklist")
        }
    }
}

/// A switch that lets agents go on without the human, which takes Face ID.
/// It moves once the computer has done it.
struct SwitchRow: View {
    let title: LocalizedStringKey
    let what: Switch
    let isOn: Bool
    @Environment(ComputerModel.self) private var computer
    @State private var isBusy = false

    var body: some View {
        // `set: flip` crashes the compiler in Xcode 26.6.
        Toggle(title, isOn: Binding(get: { isOn }, set: { flip($0) }))
            .disabled(isBusy)
            .accessibilityHint(isOn ? "" : "Takes Face ID")
    }

    private func flip(_ on: Bool) {
        isBusy = true
        Task { [what] in
            await computer.ask { try await $0.switch(what: what, on: on) }
            isBusy = false
        }
    }
}

private struct SeatSections: View {
    let board: BoardRow
    @Environment(ComputerModel.self) private var computer
    @State private var seats: [SeatDraft] = []
    @State private var harnesses: [Harness] = []
    @State private var isSaving = false
    /// What the computer took. It gives a new agent its place, which comes
    /// with the board a moment later.
    @State private var saved: [SeatForm]?

    var body: some View {
        ForEach($seats) { $seat in
            Section {
                AgentRows(title: "Agent", choice: $seat.choice, harnesses: harnesses)
                if seats.count > 1 {
                    Button("Remove", role: .destructive) { seats.removeAll { $0.id == seat.id } }
                }
            } header: {
                if seat.id == seats.first?.id { Text("Agents") }
            }
        }
        Section {
            if seats.count < SeatDraft.most {
                Button("Add an agent", systemImage: "plus") {
                    seats.append(SeatDraft(like: seats.last))
                }
            }
            if isChanged {
                Button("Save agents", action: save)
                    .fontWeight(.semibold)
                    .disabled(isSaving)
                Button("Undo changes") { seats = board.agents.map(SeatDraft.init) }
                    .disabled(isSaving)
            }
        } footer: {
            Text("Each takes one issue at a time, in a folder and branch of its own. One that waits costs nothing.")
        }
        .onAppear { if seats.isEmpty { seats = board.agents.map(SeatDraft.init) } }
        // Changed on the computer: that holds, unless something is being
        // chosen here.
        .onChange(of: board.agents) { before, now in
            guard SeatDraft.same(seats, before) || isSaving || seats.map(\.form) == saved else {
                return
            }
            seats = now.map(SeatDraft.init)
            saved = nil
        }
        .task(id: computer.connection.isOnline) {
            harnesses = [Harness]().with(board.agents)
            if let found = try? await computer.client.harnesses(project: board.project) {
                harnesses = found.with(board.agents)
            }
        }
    }

    private var isChanged: Bool {
        !seats.isEmpty && !SeatDraft.same(seats, board.agents) && seats.map(\.form) != saved
    }

    private func save() {
        isSaving = true
        Task { [project = board.project, forms = seats.map(\.form)] in
            let done: Void? = await computer.ask {
                try await $0.setSeats(project: project, seats: forms)
            }
            if done != nil { saved = forms }
            isSaving = false
        }
    }
}

private struct PermissionSection: View {
    let board: BoardRow

    var body: some View {
        Section {
            SwitchRow(title: "Auto", what: .auto(project: board.project), isOn: board.auto)
        } header: {
            Text("Permission")
        } footer: {
            Text(board.auto
                ? "Agents decide for themselves which commands are safe, and ask about the rest."
                : "Agents ask before they run any command that isn't allowed below.")
        }
    }
}

private struct CommandSection: View {
    let board: BoardRow
    @Environment(ComputerModel.self) private var computer
    @State private var command = ""
    @State private var isBusy = false

    var body: some View {
        Section {
            ForEach(board.commands, id: \.self) { command in
                Text(verbatim: command)
                    .font(.callout.monospaced())
            }
            .onDelete { places in places.map { board.commands[$0] }.forEach(remove) }
            HStack {
                TextField("Such as npm test", text: $command)
                    .font(.callout.monospaced())
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                    .onSubmit(allow)
                // A form would give a label's icon a column of its own.
                Button(action: allow) {
                    HStack(spacing: 6) {
                        Image(systemName: "faceid")
                        Text("Allow")
                    }
                    .fixedSize()
                }
                .buttonStyle(.borderless)
                .disabled(command.isBlank || isBusy)
                .accessibilityHint("Takes Face ID")
            }
        } header: {
            Text("Commands they may run without asking")
        } footer: {
            Text("Anything that starts with one of these runs by itself, in the issue's folder. Pushing, publishing, credentials and deleting elsewhere always ask you.")
        }
    }

    private func allow() {
        guard !command.isBlank else { return }
        isBusy = true
        Task { [project = board.project, command] in
            let done: Void? = await computer.ask {
                try await $0.allowCommand(project: project, command: command)
            }
            if done != nil { self.command = "" }
            isBusy = false
        }
    }

    private func remove(_ command: String) {
        Task { [project = board.project] in
            await computer.ask { try await $0.removeCommand(project: project, command: command) }
        }
    }
}
