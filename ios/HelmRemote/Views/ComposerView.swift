import HelmRemoteCore
import SwiftUI

/// Writes to a thread, stops it, and changes what it runs on.
struct ComposerView: View {
    @Bindable var thread: ThreadModel
    @Environment(ComputerModel.self) private var computer

    var body: some View {
        VStack(spacing: 8) {
            CommandSuggestions(draft: $thread.draft, commands: thread.commands)
            VStack(alignment: .leading, spacing: 8) {
                TextField("Reply", text: $thread.draft, prompt: .helmPrompt("Reply"), axis: .vertical)
                    .lineLimit(1...8)
                HStack(spacing: 14) {
                    SettingsMenu(settings: thread.settings, thread: thread.id)
                    Spacer()
                    if thread.turnSince != nil {
                        Button("Stop", systemImage: "stop.fill") {
                            Task { [id = thread.id] in
                                await computer.ask { try await $0.stopTurn(thread: id) }
                            }
                        }
                        .labelStyle(.iconOnly)
                        .buttonStyle(.bordered)
                        .buttonBorderShape(.circle)
                        .tint(.red)
                    }
                    SendButton(send: send)
                        .disabled(thread.draft.isBlank)
                }
            }
            .padding(.leading, 18)
            .padding(.trailing, 8)
            .padding(.top, 14)
            .padding(.bottom, 4)
            .background(Color.helmRaised, in: .rect(cornerRadius: 27))
        }
        .padding(.horizontal, 16)
    }

    private func send() {
        let text = thread.draft
        thread.draft = ""
        Task { [id = thread.id] in
            let sent: Void? = await computer.ask { try await $0.send(thread: id, text: text) }
            // Back to try again, unless something else is there by now.
            if sent == nil && thread.draft.isEmpty { thread.draft = text }
        }
    }
}

/// An arrow that sends what's written.
struct SendButton: View {
    let send: () -> Void
    @Environment(\.isEnabled) private var isEnabled

    var body: some View {
        Button(action: send) {
            Image(systemName: "arrow.up")
                .fontWeight(.semibold)
                .foregroundStyle(Color.helmGround)
                .frame(width: 36, height: 36)
                .background(Color.helmInk, in: .circle)
                // Bigger to touch than it looks.
                .frame(width: 44, height: 44)
                .contentShape(.rect)
                .opacity(isEnabled ? 1 : 0.35)
        }
        .buttonStyle(.plain)
        .accessibilityLabel("Send")
    }
}

/// The agent's slash commands that fit what's written so far.
private struct CommandSuggestions: View {
    @Binding var draft: String
    let commands: [Command]

    var body: some View {
        let found = matches
        if !found.isEmpty {
            ScrollView(.horizontal) {
                HStack {
                    ForEach(found) { command in
                        Button(String("/\(command.name)")) { draft = "/\(command.name) " }
                            .accessibilityHint(command.description)
                    }
                }
                .buttonStyle(.glass)
                .controlSize(.small)
            }
            .scrollIndicators(.hidden)
        }
    }

    private var matches: [Command] {
        guard draft.hasPrefix("/"), !draft.contains(where: \.isWhitespace) else { return [] }
        let typed = draft.dropFirst()
        return commands.filter { typed.isEmpty || $0.name.localizedCaseInsensitiveContains(typed) }
    }
}

/// The agent's own settings. Those that can lift approvals take Face ID.
private struct SettingsMenu: View {
    let settings: [Setting]
    let thread: String
    @Environment(ComputerModel.self) private var computer

    var body: some View {
        if !settings.isEmpty {
            Menu {
                ForEach(settings) { setting in
                    Menu {
                        ForEach(setting.choices) { choice in
                            Button {
                                change(setting, to: choice.value)
                            } label: {
                                if choice.value == setting.value {
                                    Label(choice.name, systemImage: "checkmark")
                                } else {
                                    Text(choice.name)
                                }
                                if let description = choice.description {
                                    Text(description)
                                }
                            }
                        }
                    } label: {
                        Text(setting.name)
                        Text(setting.label)
                        if setting.signed { Image(systemName: "faceid") }
                    }
                }
            } label: {
                HStack(spacing: 4) {
                    Text(settings.first(where: \.model)?.label ?? String(localized: "Settings"))
                        .lineLimit(1)
                    Image(systemName: "chevron.up.chevron.down")
                        .imageScale(.small)
                        .accessibilityHidden(true)
                }
                .font(.footnote)
                // In a menu's label, `.secondary` would be a shade of the accent.
                .foregroundStyle(Color(uiColor: .secondaryLabel))
            }
        }
    }

    private func change(_ setting: Setting, to value: String) {
        guard value != setting.value else { return }
        Task { [thread, id = setting.id, signed = setting.signed] in
            await computer.ask {
                try await $0.setSetting(thread: thread, setting: id, value: value, withFaceId: signed)
            }
        }
    }
}
