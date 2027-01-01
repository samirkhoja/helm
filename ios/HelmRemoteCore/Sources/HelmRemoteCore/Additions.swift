import Foundation

// What the generated types need to be used from SwiftUI.

extension Project: Identifiable {}
extension ThreadRow: Identifiable {}
extension SwarmRow: Identifiable {}

extension BoardRow: Identifiable {
    public var id: String { project }
}

extension AskOption: Identifiable {}
extension Setting: Identifiable {}
extension Harness: Identifiable {}

extension Entry: Identifiable {
    public var id: UInt32 { index }
}

extension SwarmAgent: Identifiable {
    public var id: String { handle }
}

extension Command: Identifiable {
    public var id: String { name }
}

extension Choice: Identifiable {
    public var id: String { value }
}

extension Model: Identifiable {
    public var id: String { value }
}

extension ChangedFile: Identifiable {
    /// A file can be on both sides.
    public var id: String { "\(side) \(path)" }
}

extension Ask: Identifiable {
    /// Ids start over when the agent does.
    public var id: String { "\(thread) \(generation) \(requestId)" }
}

extension Waiting: Identifiable {
    public var id: String {
        switch self {
        case .permission(let ask): "permission \(ask.id)"
        case .signIn(let thread, _, _): "sign-in \(thread)"
        case .pausedSwarm(let swarm, _, _): "paused \(swarm)"
        case .merge(let swarm, _, let handle, let task, _, _, _, _): "merge \(swarm) \(handle) \(task)"
        case .message(let swarm, _, let seq, _, _, _): "message \(swarm) \(seq)"
        case .issue(let project, let number, _, _, _): "issue \(project) \(number)"
        }
    }
}

extension ClientError {
    /// Why, in words to show.
    public var message: String {
        switch self {
        case .Offline(let message), .Uncertain(let message), .Changed(let message), .Failed(let message):
            message
        case .Cancelled:
            "Cancelled"
        }
    }
}

extension ThreadRow {
    public var updated: Date { Date(milliseconds: updatedAt) }
}

extension Date {
    public init(milliseconds: Int64) {
        self.init(timeIntervalSince1970: Double(milliseconds) / 1000)
    }
}
