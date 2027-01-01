import HelmRemoteCore
import SwiftUI

// Small things several screens use.

extension Optional {
    /// For what a sheet or an alert is shown for.
    var isPresent: Bool {
        get { self != nil }
        set { if !newValue { self = nil } }
    }
}

/// Helm's logo, as on the Home Screen and the Mac.
struct HelmMark: View {
    let size: CGFloat

    var body: some View {
        let tile = RoundedRectangle(cornerRadius: size * 0.2245, style: .continuous)
        Image(.logo)
            .resizable()
            .frame(width: size, height: size)
            .clipShape(tile)
            // Sets the dark tile off from a black background.
            .overlay { tile.strokeBorder(.white.opacity(0.12), lineWidth: 0.5) }
            .accessibilityHidden(true)
    }
}

/// How the connection is, where a screen's subtitle goes.
extension Connection {
    var label: LocalizedStringKey {
        switch self {
        case .stopped: "Not connected"
        case .connecting: "Connecting…"
        case .online(let relayed): relayed ? "Connected through a relay" : "Connected directly"
        case .offline: "Can't reach the computer"
        case .refused: "Not paired"
        }
    }

    var isOnline: Bool {
        if case .online = self { true } else { false }
    }

    /// Why there's no connection, once that's known.
    var problem: String? {
        switch self {
        case .offline(let message), .refused(let message): message
        default: nil
        }
    }
}

/// Says why there's no connection, above what may be out of date.
struct ConnectionBanner: View {
    let connection: Connection

    var body: some View {
        if let problem = connection.problem {
            Label(problem, systemImage: "wifi.exclamationmark")
                .font(.footnote)
                .foregroundStyle(.secondary)
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(12)
                .background(.orange.opacity(0.12), in: .rect(cornerRadius: 12))
        }
    }
}

/// The same, at the top of a list.
struct ConnectionSection: View {
    @Environment(ComputerModel.self) private var computer

    var body: some View {
        if computer.connection.problem != nil {
            Section {
                ConnectionBanner(connection: computer.connection)
                    .listRowInsets(EdgeInsets())
                    .listRowBackground(Color.clear)
            }
        }
    }
}

/// "+12 −3", in the colors of a change.
struct LineCounts: View {
    let added: UInt64
    let removed: UInt64

    var body: some View {
        if added > 0 || removed > 0 {
            HStack(spacing: 4) {
                if added > 0 { Text(verbatim: "+\(added)").foregroundStyle(Color.helmOnline) }
                if removed > 0 { Text(verbatim: "−\(removed)").foregroundStyle(.red) }
            }
            .font(.caption.monospacedDigit())
            .accessibilityElement(children: .ignore)
            .accessibilityLabel("\(added) added, \(removed) removed")
        }
    }
}

/// Where links lead.
enum Route: Hashable {
    case threads
    case thread(String)
    case swarm(String)
    /// A project's board, its settings, and one of its issues.
    case board(String)
    case boardSettings(String)
    case issue(IssueRef)
    case delegate
    case records
    case record(UInt32)
    case request(Ask)
    case review(ReviewSubject)
    /// The folder's changes with what's staged, to commit only some.
    case changes(Folder)
}

extension View {
    /// The screens links open.
    func helmDestinations() -> some View {
        navigationDestination(for: Route.self) { route in
            switch route {
            case .threads: ThreadsScreen()
            case .thread(let id): ThreadScreen(id: id)
            case .swarm(let id): SwarmScreen(id: id)
            case .board(let project): BoardScreen(project: project)
            case .boardSettings(let project): BoardSettingsScreen(project: project)
            case .issue(let ref): IssueScreen(ref: ref).id(ref)
            case .delegate: DelegateScreen()
            case .records: RecordsScreen()
            case .record(let id): RecordScreen(id: id).id(id)
            // One can lead to another in the same place.
            case .request(let ask): RequestScreen(ask: ask).id(ask.id)
            case .review(let subject): ReviewScreen(subject: subject).id(subject)
            case .changes(let folder): ChangesScreen(folder: folder)
            }
        }
    }
}
