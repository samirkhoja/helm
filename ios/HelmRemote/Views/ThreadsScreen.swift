import HelmRemoteCore
import SwiftUI

/// Everything on the computer, by project.
struct ThreadsScreen: View {
    @Environment(ComputerModel.self) private var computer
    @State private var query = ""

    var body: some View {
        let sections = ProjectSection.matching(query, in: computer.sections)
        ScrollView {
            LazyVStack(alignment: .leading, spacing: 26) {
                if query.isEmpty {
                    ScreenTitle(title: String(localized: "All threads"))
                        .padding(.horizontal, 4)
                }
                ConnectionBanner(connection: computer.connection)
                ForEach(sections) { section in
                    ProjectThreads(section: section)
                }
            }
            .padding(.horizontal, 16)
            .padding(.vertical, 8)
        }
        .background(Color.helmGround)
        .scrollDismissesKeyboard(.immediately)
        .overlay {
            ThreadsPlaceholder(isEmpty: sections.isEmpty, query: query)
        }
        .navigationTitle("All threads")
        // It scrolls with the list: the bar's colour would cover a large title.
        .toolbar(removing: .title)
        .helmTopBar()
        .navigationBarTitleDisplayMode(.inline)
        .searchable(text: $query, prompt: "Search threads and projects")
    }
}

private struct ThreadsPlaceholder: View {
    let isEmpty: Bool
    let query: String
    @Environment(ComputerModel.self) private var computer

    var body: some View {
        if !isEmpty {
            EmptyView()
        } else if !query.isEmpty {
            ContentUnavailableView.search(text: query)
        } else if computer.hasLists {
            ContentUnavailableView(
                "No projects yet", systemImage: "folder",
                description: Text("Add a project in Helm on your computer, and it shows up here."))
        } else if computer.connection.problem == nil {
            ProgressView()
        }
    }
}

private struct ProjectThreads: View {
    let section: ProjectSection
    @Environment(Navigator.self) private var navigator

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            ProjectHeader(project: section.project)
            if section.hasBoard { BoardLink(project: section.id, board: section.board) }
            ForEach(section.swarms) { swarm in
                NavigationLink(value: Route.swarm(swarm.id)) {
                    JobLabel(
                        title: swarm.title, line: swarm.line,
                        color: swarm.running ? Status.working.color : .secondary
                    ) {
                        Image(systemName: "person.3.fill")
                            .imageScale(.small)
                            .accessibilityLabel("Swarm")
                    }
                }
            }
            ForEach(section.threads) { thread in
                NavigationLink(value: Route.thread(thread.id)) {
                    JobLabel(
                        title: thread.title, line: thread.line, color: thread.status.color,
                        isUnread: thread.unread
                    ) {
                        ThreadTime(updated: thread.updated)
                    }
                }
            }
            if section.swarms.isEmpty && section.threads.isEmpty {
                Button("Start something here", systemImage: "plus") {
                    navigator.sheet = .new(project: section.id)
                }
                .foregroundStyle(.tint)
                .frame(minHeight: 44)
                .padding(.horizontal, 4)
            }
        }
        .buttonStyle(.plain)
    }
}

/// A project's name, and what isn't committed in it.
private struct ProjectHeader: View {
    let project: Project
    @Environment(ComputerModel.self) private var computer
    @State private var changes: ChangeSummary?

    var body: some View {
        HStack(spacing: 12) {
            Text(project.name)
                .font(.headline)
                .accessibilityAddTraits(.isHeader)
            Spacer(minLength: 0)
            if let files = changes?.files, files > 0 {
                NavigationLink(value: Route.review(.commit(.project(id: project.id)))) {
                    Text("\(fileCount(files)) changed")
                        .font(.subheadline.weight(.semibold))
                        .foregroundStyle(.tint)
                        .frame(minHeight: 44)
                        .contentShape(.rect)
                }
            }
        }
        .padding(.horizontal, 4)
        .frame(minHeight: 44)
        .task(id: computer.connection.isOnline) {
            // Not every folder is a git repository.
            if let found = try? await computer.client.changes(folder: .project(id: project.id)) {
                changes = ChangeSummary(found)
            }
        }
    }
}
