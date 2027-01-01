import SwiftUI

@main
struct HelmRemoteApp: App {
    @State private var app = AppModel()

    var body: some Scene {
        WindowGroup {
            RootView()
                .environment(app)
        }
    }
}

struct RootView: View {
    @Environment(AppModel.self) private var app
    @Environment(\.scenePhase) private var phase

    var body: some View {
        ZStack {
            switch app.lock {
            case .open:
                if let computer = app.current {
                    MainView()
                        .environment(computer)
                        .id(computer.id)
                } else {
                    PairingView()
                }
            case .locked(let problem):
                LockView(problem: problem)
            case .unread:
                Color.helmGround
                    .ignoresSafeArea()
            }
            // What the app switcher shows. Face ID takes the app out of the
            // front too, and there it would only flicker.
            if phase != .active && app.prompts == 0 && app.current != nil {
                CurtainView()
            }
        }
        .onChange(of: phase, initial: true) { _, phase in
            switch phase {
            case .active: Task { await app.cameToFront() }
            case .background: app.wentToBack()
            default: break
            }
        }
    }
}

/// Covers everything, with the app's mark.
private struct CurtainView: View {
    var body: some View {
        ZStack {
            Color.helmGround
                .ignoresSafeArea()
            HelmMark(size: 72)
        }
    }
}

private struct LockView: View {
    let problem: String?
    @Environment(AppModel.self) private var app

    var body: some View {
        VStack(spacing: 24) {
            HelmMark(size: 72)
            Text("Helm is locked")
                .font(.title2.weight(.semibold))
            if let problem {
                Text(problem)
                    .font(.callout)
                    .foregroundStyle(.secondary)
                    .multilineTextAlignment(.center)
            }
            Button("Unlock", systemImage: "faceid") {
                Task { await app.unlock() }
            }
            .buttonStyle(.helmMainSmall)
            .controlSize(.large)
        }
        .padding(32)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background(Color.helmGround)
    }
}

struct MainView: View {
    @Environment(ComputerModel.self) private var computer

    var body: some View {
        @Bindable var computer = computer
        HomeScreen()
        .alert(
            "That didn't work", isPresented: $computer.failure.isPresent, presenting: computer.failure
        ) { _ in
            Button("OK", role: .cancel) {}
        } message: { failure in
            Text(failure.message)
        }
    }
}
