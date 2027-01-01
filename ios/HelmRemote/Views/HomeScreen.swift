import HelmRemoteCore
import SwiftUI

/// Everything at a glance: what waits for an answer, what's going on, what's
/// done, and a place to start something.
struct HomeScreen: View {
    @Environment(ComputerModel.self) private var computer
    @State private var navigator = Navigator()

    var body: some View {
        @Bindable var navigator = navigator
        NavigationStack(path: $navigator.path) {
            HomeContent()
                .toolbar {
                    ToolbarItem(placement: .topBarLeading) {
                        ComputerButton(name: computer.name, connection: computer.connection) {
                            navigator.sheet = .computers
                        }
                    }
                    .sharedBackgroundVisibility(.hidden)
                    ToolbarItem(placement: .primaryAction) {
                        NavigationLink(value: Route.threads) {
                            Label("All threads", systemImage: "magnifyingglass")
                        }
                    }
                }
                .helmDestinations()
        }
        .environment(navigator)
        .sheet(item: $navigator.sheet) { sheet in
            switch sheet {
            case .new(let project):
                NewSheet(project: project) { navigator.open(thread: $0) }
            case .computers:
                ComputersSheet()
            }
        }
    }
}

private struct HomeContent: View {
    @Environment(ComputerModel.self) private var computer
    @Environment(Navigator.self) private var navigator

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 28) {
                VStack(alignment: .leading, spacing: 12) {
                    HomeHeadline(
                        needed: computer.waiting.needed, hasLists: computer.hasLists,
                        connection: computer.connection)
                    ConnectionBanner(connection: computer.connection)
                    ForEach(computer.waiting) { waiting in
                        WaitingCard(waiting: waiting)
                    }
                }
                HomeJobs(home: computer.home)
                HomeBoards(boards: computer.home.boards, delegate: computer.delegate)
                if computer.hasLists && computer.projects.isEmpty {
                    Text("Add a project in Helm on your computer, and it shows up here.")
                        .foregroundStyle(.secondary)
                        .padding(.horizontal, 4)
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(.horizontal, 16)
            .padding(.vertical, 8)
        }
        .background(Color.helmGround)
        .helmTopBar()
        .helmBottomBar {
            StartBar { navigator.sheet = .new(project: nil) }
                .disabled(computer.projects.isEmpty)
        }
    }
}

/// Which computer this is about, and a dot that says it's there.
private struct ComputerButton: View {
    let name: String
    let connection: Connection
    let open: () -> Void

    var body: some View {
        Button(action: open) {
            HStack(spacing: 8) {
                Circle()
                    .fill(connection.isOnline ? AnyShapeStyle(Color.helmOnline) : AnyShapeStyle(.tertiary))
                    .frame(width: 8, height: 8)
                Text(name)
                    .lineLimit(1)
                    .frame(maxWidth: 230)
                Image(systemName: "chevron.down")
                    .imageScale(.small)
                    .fontWeight(.semibold)
            }
            .font(.subheadline)
            .foregroundStyle(.secondary)
            .padding(.vertical, 10)
            // The bar would give it next to no room.
            .fixedSize()
            .contentShape(.rect)
        }
        .buttonStyle(.plain)
        .accessibilityLabel(name)
        .accessibilityValue(Text(connection.label))
        .accessibilityHint("Shows your computers")
    }
}

private struct HomeHeadline: View {
    let needed: Int
    let hasLists: Bool
    let connection: Connection

    var body: some View {
        Text(headline)
            .font(.largeTitle.bold())
            .padding(.horizontal, 4)
            .accessibilityAddTraits(.isHeader)
    }

    private var headline: LocalizedStringKey {
        if !hasLists { return connection.problem == nil ? "Connecting…" : "Not connected" }
        return switch needed {
        case 0: "Nothing needs you"
        case 1: "1 needs you"
        default: "\(needed) need you"
        }
    }
}

private struct HomeJobs: View {
    let home: HomeLists
    /// The working thread that's opened up. Only one is.
    @State private var peeked: String?

    var body: some View {
        if !home.working.isEmpty {
            VStack(alignment: .leading, spacing: 4) {
                SectionTitle(title: "Working")
                    .padding(.horizontal, 4)
                ForEach(home.working) { job in
                    switch job {
                    case .thread(let thread):
                        WorkingRow(thread: thread, isOpen: peeked == thread.id) {
                            withAnimation(.snappy) {
                                peeked = peeked == thread.id ? nil : thread.id
                            }
                        }
                    case .swarm(let swarm, _):
                        SwarmJobRow(swarm: swarm)
                    }
                }
            }
        }
        if !home.done.isEmpty {
            VStack(alignment: .leading, spacing: 4) {
                SectionTitle(title: "Done")
                    .padding(.horizontal, 4)
                ForEach(home.done) { job in
                    switch job {
                    case .thread(let thread):
                        DoneRow(thread: thread, commits: home.committing.contains(thread.id))
                    case .swarm(let swarm, _):
                        SwarmJobRow(swarm: swarm)
                    }
                }
                if home.hasMore {
                    NavigationLink("All threads", value: Route.threads)
                        .font(.subheadline.weight(.semibold))
                        .frame(minHeight: 44)
                        .padding(.horizontal, 4)
                }
            }
        }
    }
}

/// The boards something is on, and who decides there.
private struct HomeBoards: View {
    let boards: [BoardRow]
    let delegate: DelegateRow?
    @Environment(ComputerModel.self) private var computer

    var body: some View {
        // One that knows something is worth a look without a board, too.
        let shown = delegate.flatMap { $0.records > 0 || $0.on ? $0 : nil }
        if !boards.isEmpty || shown != nil {
            VStack(alignment: .leading, spacing: 4) {
                SectionTitle(title: "Boards")
                    .padding(.horizontal, 4)
                ForEach(boards) { board in
                    BoardLink(
                        project: board.project, name: computer.projectName(board.project),
                        board: board)
                }
                if let shown {
                    NavigationLink(value: Route.delegate) {
                        JobLabel(
                            title: String(localized: "Delegate"),
                            line: shown.on
                                ? String(localized: "Decides for you on your boards")
                                : String(localized: "Off. You decide, with a suggestion"),
                            color: .secondary
                        ) {
                            Image(systemName: "safari")
                                .imageScale(.small)
                                .accessibilityHidden(true)
                        }
                    }
                    .buttonStyle(.plain)
                }
            }
        }
    }
}

/// A title with a line below it, and something at its end.
struct JobLabel<Trailing: View>: View {
    let title: String
    /// The project's folder, where the list isn't of just one.
    var place: String?
    let line: String
    let color: Color
    var isUnread = false
    @ViewBuilder let trailing: Trailing
    @Environment(\.dynamicTypeSize) private var typeSize

    var body: some View {
        HStack(spacing: 12) {
            VStack(alignment: .leading, spacing: 2) {
                Text(title)
                    .fontWeight(isUnread ? .semibold : .regular)
                    .foregroundStyle(.primary)
                    .lineLimit(2)
                Text.helmPlace(place, Text(line).foregroundStyle(color))
                    .font(.subheadline)
                    .foregroundStyle(.secondary)
                    .lineLimit(typeSize.isAccessibilitySize ? 2 : 1)
            }
            .multilineTextAlignment(.leading)
            Spacer(minLength: 0)
            trailing
                .font(.subheadline)
                .foregroundStyle(.secondary)
        }
        .padding(.vertical, 6)
        .padding(.horizontal, 4)
        .frame(minHeight: 56)
        .contentShape(.rect)
    }
}

private struct WorkingRow: View {
    let thread: ThreadRow
    let isOpen: Bool
    let toggle: () -> Void
    @Environment(ComputerModel.self) private var computer

    var body: some View {
        VStack(alignment: .leading, spacing: 2) {
            Button(action: toggle) {
                JobLabel(
                    title: thread.title, place: computer.places[thread.id], line: thread.line,
                    color: thread.status.color
                ) {
                    if let since = thread.turnSince {
                        Text(Date(milliseconds: since), style: .timer)
                            .monospacedDigit()
                    }
                }
            }
            .buttonStyle(.plain)
            .accessibilityHint(isOpen ? "Closes it" : "Shows its latest message")
            if isOpen {
                WorkingPeek(id: thread.id)
                    .padding(.bottom, 8)
            }
        }
    }
}

/// The last thing an agent said, without leaving Home, and a way to stop it.
private struct WorkingPeek: View {
    let id: String
    @Environment(ComputerModel.self) private var computer
    @State private var thread: ThreadModel?
    @State private var isStopping = false

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            if let thread, thread.isLoaded {
                Text(thread.lastWords ?? String(localized: "It hasn't written anything yet."))
                    .foregroundStyle(thread.lastWords == nil ? .secondary : .primary)
                    .lineLimit(6)
            } else {
                ProgressView()
            }
            HStack(spacing: 8) {
                NavigationLink("Open", value: Route.thread(id))
                Button("Stop", action: stop)
                    .disabled(isStopping)
            }
            .buttonStyle(.helmSmall)
        }
        .font(.callout)
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(14)
        .background(Color.helmInset, in: .rect(cornerRadius: 16))
        .onAppear { thread = computer.thread(id) }
    }

    private func stop() {
        isStopping = true
        Task { [id] in
            await computer.ask { try await $0.stopTurn(thread: id) }
            isStopping = false
        }
    }
}

private struct SwarmJobRow: View {
    let swarm: SwarmRow
    @Environment(ComputerModel.self) private var computer

    var body: some View {
        NavigationLink(value: Route.swarm(swarm.id)) {
            JobLabel(
                title: swarm.title, place: computer.places[swarm.id], line: swarm.line,
                color: swarm.running ? Status.working.color : .secondary
            ) {
                Image(systemName: "person.3.fill")
                    .imageScale(.small)
                    .accessibilityLabel("Swarm")
            }
        }
        .buttonStyle(.plain)
    }
}

private struct DoneRow: View {
    let thread: ThreadRow
    /// Its row is where to commit its project's changes.
    let commits: Bool
    @Environment(ComputerModel.self) private var computer
    @State private var changes: ChangeSummary?

    private struct Moment: Equatable {
        let updatedAt: Int64
        let commits: Bool
        let isOnline: Bool
    }

    var body: some View {
        let files = commits ? changes?.files ?? 0 : 0
        TextAndButton {
            NavigationLink(value: Route.thread(thread.id)) {
                JobLabel(
                    title: thread.title, place: computer.places[thread.id],
                    line: files > 0 ? String(localized: "\(fileCount(files)), not committed") : thread.line,
                    color: thread.status.color, isUnread: thread.unread
                ) {
                    if files == 0 { ThreadTime(updated: thread.updated) }
                }
            }
            .buttonStyle(.plain)
            if files > 0 {
                NavigationLink("Commit", value: Route.review(.commit(.project(id: thread.project))))
                    .buttonStyle(.helmSmall)
            }
        }
        .task(
            id: Moment(
                updatedAt: thread.updatedAt, commits: commits,
                isOnline: computer.connection.isOnline)
        ) {
            guard commits else { return }
            // Not every folder is a git repository.
            if let found = try? await computer.client.changes(folder: .project(id: thread.project)) {
                changes = ChangeSummary(found)
            }
        }
    }
}

/// How long ago, as short as it gets.
struct ThreadTime: View {
    let updated: Date

    var body: some View {
        TimelineView(.periodic(from: updated, by: 60)) { context in
            if context.date.timeIntervalSince(updated) < 60 {
                Text("now")
            } else {
                Text(updated, format: .relative(presentation: .numeric, unitsStyle: .narrow))
            }
        }
    }
}

/// Looks like where to write, and opens the sheet for it.
struct StartBar: View {
    var title: LocalizedStringKey = "What should get done?"
    let start: () -> Void

    var body: some View {
        Button(action: start) {
            HStack {
                Text(title)
                    .foregroundStyle(.secondary)
                Spacer()
                Image(systemName: "plus")
                    .fontWeight(.semibold)
                    .foregroundStyle(Color.helmGround)
                    .frame(width: 40, height: 40)
                    .background(Color.helmInk, in: .circle)
            }
            .padding(.leading, 20)
            .padding(.trailing, 8)
            .padding(.vertical, 7)
            .background(Color.helmRaised, in: .rect(cornerRadius: 27))
            .contentShape(.rect(cornerRadius: 27))
        }
        .buttonStyle(.plain)
        .padding(.horizontal, 16)
    }
}

extension ThreadRow {
    /// What to know about it, in a line below its title.
    var line: String {
        switch status {
        case .working: doing ?? statusLabel
        case .needsYou: String(localized: "Needs you")
        case .failed: statusLabel
        case .quiet: unread ? String(localized: "New from \(harness)") : harness
        }
    }
}

extension SwarmRow {
    var line: String { String(localized: "\(stateLabel), \(done) of \(total) tasks done") }
}
