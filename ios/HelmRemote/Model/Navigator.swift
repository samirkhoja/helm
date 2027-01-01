import Observation

/// Where the app is, so that a screen can lead on to the next one.
@MainActor
@Observable
final class Navigator {
    var path: [Route] = []
    var sheet: Sheet?

    enum Sheet: Identifiable, Hashable {
        /// Starting something, in this project if one is given.
        case new(project: String?)
        case computers

        var id: Self { self }
    }

    /// Goes there from the screen before this one, which is dealt with.
    func moveOn(to route: Route) {
        path = path.dropLast() + [route]
    }

    func goHome() { path = [] }

    func open(thread: String) { path = [.thread(thread)] }
}
