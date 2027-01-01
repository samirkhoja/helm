import HelmRemoteCore
import SwiftUI

/// Starts a thread or a swarm. What to do comes first; who does it is already
/// chosen, and can be changed.
struct NewSheet: View {
    let opened: (String) -> Void
    @Environment(ComputerModel.self) private var computer
    @Environment(\.dismiss) private var dismiss
    @Environment(\.dynamicTypeSize) private var typeSize
    @State private var work = NewWork()
    @State private var harnesses: [Harness] = []
    @State private var isStarting = false
    @State private var isChoosing = false
    /// It says why here: an alert would be under the sheet.
    @State private var failure: Failure?
    @FocusState private var isWriting: Bool

    init(project: String?, opened: @escaping (String) -> Void) {
        self.opened = opened
        var work = NewWork()
        work.project = project ?? ""
        _work = State(initialValue: work)
    }

    var body: some View {
        // Large text needs the room above the keyboard for writing.
        let scrollsChoices = typeSize.isAccessibilitySize
        NavigationStack {
            ScrollView {
                VStack(alignment: .leading, spacing: 18) {
                    ScreenTitle(title: String(localized: "What should get done?"))
                    TextField(
                        "Describe the outcome. The agent works out the steps.", text: $work.text,
                        axis: .vertical
                    )
                    .font(.title3)
                    .lineLimit(4...)
                    .focused($isWriting)
                    if let failure { FailureLabel(failure: failure) }
                }
                .padding(.horizontal, 20)
                .padding(.vertical, 8)
                if scrollsChoices {
                    Choices(work: $work, harnesses: harnesses) { isChoosing = true }
                        .padding(.vertical, 8)
                }
            }
            .background(Color.helmGround)
            .helmTopBar()
            .scrollDismissesKeyboard(.interactively)
            .helmBottomBar {
                VStack(spacing: 14) {
                    if !scrollsChoices {
                        Choices(work: $work, harnesses: harnesses) { isChoosing = true }
                    }
                    Button(action: start) {
                        if work.isSwarm { FaceIDLabel("Start") } else { Text("Start") }
                    }
                    .buttonStyle(.helmMain)
                    .controlSize(.large)
                    .disabled(!work.canStart || isStarting)
                    .padding(.horizontal, 16)
                }
            }
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Close", systemImage: "xmark") { dismiss() }
                }
            }
        }
        .interactiveDismissDisabled(!work.text.isBlank)
        .sheet(isPresented: $isChoosing) {
            WhoSheet(work: $work, harnesses: harnesses)
        }
        .onAppear {
            if work.project.isEmpty { work.project = computer.latestProject ?? "" }
            isWriting = true
        }
        .task(id: work.project) { await loadHarnesses() }
    }

    private func loadHarnesses() async {
        guard !work.project.isEmpty else { return }
        do {
            harnesses = try await computer.client.harnesses(project: work.project)
            work.fit(harnesses)
        } catch {
            if !Task.isCancelled { failure = Failure(error) }
        }
    }

    private func start() {
        isStarting = true
        failure = nil
        Task { [client = computer.client, work] in
            do {
                let thread =
                    work.isSwarm
                    ? try await client.newSwarm(form: work.form)
                    : try await client.newThread(
                        project: work.project, agent: work.agent.pick, text: work.text)
                dismiss()
                opened(thread)
            } catch ClientError.Cancelled {
                // No to Face ID: the sheet is still there.
            } catch {
                failure = Failure(error)
            }
            isStarting = false
        }
    }
}

/// Where it happens and who does it.
private struct Choices: View {
    @Binding var work: NewWork
    let harnesses: [Harness]
    let change: () -> Void
    @Environment(ComputerModel.self) private var computer

    var body: some View {
        VStack(spacing: 14) {
            ProjectChips(projects: computer.projects, project: $work.project)
            WhoCard(work: $work, harnesses: harnesses, change: change)
                .padding(.horizontal, 16)
        }
    }
}

private struct ProjectChips: View {
    let projects: [Project]
    @Binding var project: String

    var body: some View {
        ScrollViewReader { scroller in
            ScrollView(.horizontal) {
                HStack(spacing: 8) {
                    ForEach(projects) { each in
                        let isOn = each.id == project
                        Button { project = each.id } label: {
                            Text(each.name)
                                .font(.subheadline.weight(.semibold))
                                .foregroundStyle(isOn ? Color.helmGround : Color.primary)
                                .padding(.horizontal, 16)
                                .frame(minHeight: 44)
                                .background(
                                    isOn ? AnyShapeStyle(.primary) : AnyShapeStyle(Color.helmCard),
                                    in: .rect(cornerRadius: 14))
                        }
                        .buttonStyle(.plain)
                        .accessibilityAddTraits(isOn ? .isSelected : [])
                    }
                }
                .padding(.horizontal, 16)
                // On the scroll view, the label would stand in for the buttons.
                .accessibilityElement(children: .contain)
                .accessibilityLabel("Project")
            }
            .scrollIndicators(.hidden)
            // It may start with one that's out of sight.
            .onChange(of: project, initial: true) { _, project in
                scroller.scrollTo(project)
            }
        }
    }
}

/// One agent or several, and which.
private struct WhoCard: View {
    @Binding var work: NewWork
    let harnesses: [Harness]
    let change: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Picker("Who works on it", selection: $work.isSwarm) {
                Text("One agent").tag(false)
                Text("Swarm").tag(true)
            }
            .pickerStyle(.segmented)
            .controlSize(.large)
            Button(action: change) {
                HStack(spacing: 12) {
                    Text(work.who(in: harnesses))
                        .lineLimit(2)
                        .multilineTextAlignment(.leading)
                    Spacer(minLength: 0)
                    Text("Change")
                        .font(.subheadline.weight(.semibold))
                        .foregroundStyle(.tint)
                }
                .padding(.horizontal, 10)
                .frame(minHeight: 48)
                .contentShape(.rect)
            }
            .buttonStyle(.plain)
            .disabled(harnesses.isEmpty)
            if work.isSwarm {
                Text(about)
                    .font(.subheadline)
                    .foregroundStyle(.secondary)
                    .padding(.horizontal, 10)
                    .padding(.bottom, 8)
            }
        }
        .padding(8)
        .background(Color.helmCard, in: .rect(cornerRadius: 20))
    }

    private var about: LocalizedStringKey {
        switch (work.isLed, work.asksBeforeMerge) {
        case (true, true): "The lead splits the work, and you're asked before each merge."
        case (true, false): "The lead splits the work and merges it by itself."
        case (false, true): "They split the work among themselves, and you're asked before each merge."
        case (false, false): "They split the work among themselves and merge it by themselves."
        }
    }
}

/// Which agents, on what, and for a swarm how they work together.
private struct WhoSheet: View {
    @Binding var work: NewWork
    let harnesses: [Harness]
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        NavigationStack {
            Form {
                Group {
                    if work.isSwarm {
                        SwarmSections(work: $work, harnesses: harnesses)
                    } else {
                        Section {
                            AgentRows(title: "Agent", choice: $work.agent, harnesses: harnesses)
                        }
                    }
                }
                .listRowBackground(Color.helmCard)
            }
            .helmList()
            .navigationTitle(work.isSwarm ? "The swarm" : "The agent")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .confirmationAction) {
                    Button("Done") { dismiss() }
                }
            }
        }
        .presentationDetents(work.isSwarm ? [.large] : [.medium, .large])
    }
}

private struct SwarmSections: View {
    @Binding var work: NewWork
    let harnesses: [Harness]

    var body: some View {
        Section {
            Picker("Kind", selection: $work.isLed) {
                Text("A lead and workers").tag(true)
                Text("Peers").tag(false)
            }
        } footer: {
            Text(work.isLed
                ? "The lead splits up the work, starts workers and puts it together."
                : "The agents split up the work among themselves.")
        }
        if work.isLed {
            Section {
                AgentRows(title: "Lead", choice: $work.agent, harnesses: harnesses)
            }
            Section {
                Stepper(
                    "Up to \(work.maxWorkers) workers", value: $work.maxWorkers,
                    in: 1...NewWork.mostAgents)
                Toggle("Workers run on something else", isOn: $work.workersDiffer)
                if work.workersDiffer {
                    AgentRows(title: "Workers", choice: $work.workers, harnesses: harnesses)
                }
            }
        } else {
            PeerSections(peers: $work.peers, harnesses: harnesses)
        }
        Section {
            Toggle("Ask me before merging", isOn: $work.asksBeforeMerge)
        }
    }
}

/// Picks an agent, its model and how it thinks.
struct AgentRows: View {
    let title: LocalizedStringKey
    @Binding var choice: AgentChoice
    let harnesses: [Harness]

    var body: some View {
        let harness = harnesses.first { $0.id == choice.harness }
        let model = harness?.models.first { $0.value == choice.model }
        Picker(title, selection: $choice.harness) {
            ForEach(harnesses) { Text($0.name).tag($0.id) }
        }
        .onChange(of: choice.harness) { choice.fit(harnesses) }
        if let harness, !harness.models.isEmpty {
            Picker("Model", selection: $choice.model) {
                Text("Default").tag(String?.none)
                ForEach(harness.models) { Text($0.name).tag(String?.some($0.value)) }
            }
            .onChange(of: choice.model) { choice.fit(harnesses) }
        }
        if let model, !model.reasoning.isEmpty {
            Picker("Reasoning", selection: $choice.reasoning) {
                Text("Default").tag(String?.none)
                ForEach(model.reasoning) { Text($0.name).tag(String?.some($0.value)) }
            }
        }
        if let note = harness?.note {
            Text(note)
                .font(.footnote)
                .foregroundStyle(.secondary)
        }
    }
}

private struct PeerSections: View {
    @Binding var peers: [AgentChoice]
    let harnesses: [Harness]

    var body: some View {
        ForEach($peers) { $peer in
            Section {
                AgentRows(title: "Agent", choice: $peer, harnesses: harnesses)
                if peers.count > 1 {
                    Button("Remove", role: .destructive) {
                        peers.removeAll { $0.id == peer.id }
                    }
                }
            }
        }
        if peers.count < NewWork.mostAgents {
            Section {
                Button("Add an agent", systemImage: "plus") {
                    var peer = AgentChoice()
                    peer.fit(harnesses)
                    peers.append(peer)
                }
            }
        }
    }
}
