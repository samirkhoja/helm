import HelmRemoteCore
import SwiftUI

/// The computers this phone is paired with, and how what it does there is
/// kept safe.
struct ComputersSheet: View {
    @Environment(AppModel.self) private var app
    @Environment(\.dismiss) private var dismiss
    @State private var isPairing = false
    @State private var removing: ComputerModel?
    @State private var failure: Failure?

    var body: some View {
        NavigationStack {
            List {
                Section {
                    ForEach(app.computers) { computer in
                        ComputerRow(
                            computer: computer, isCurrent: computer === app.current,
                            use: {
                                app.use(computer)
                                dismiss()
                            }, remove: { removing = computer })
                    }
                    Button("Pair another computer", systemImage: "plus") { isPairing = true }
                } footer: {
                    if let failure {
                        Text(failure.message).foregroundStyle(.red)
                    }
                }
                .listRowBackground(Color.helmCard)
                SecuritySection()
            }
            .helmList()
            .navigationTitle("Computers")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Close", systemImage: "xmark") { dismiss() }
                }
            }
            .sheet(isPresented: $isPairing) { PairingView() }
            .confirmationDialog(
                "Remove \(removing?.name ?? "")?", isPresented: $removing.isPresent,
                titleVisibility: .visible, presenting: removing
            ) { computer in
                Button("Remove", role: .destructive) { remove(computer) }
            } message: { _ in
                Text("This phone forgets the computer and its keys for it. Remove the phone in Helm on the computer too.")
            }
        }
        .presentationDetents([.medium, .large])
    }

    private func remove(_ computer: ComputerModel) {
        do {
            try app.remove(computer)
            failure = nil
        } catch {
            failure = Failure(error)
        }
    }
}

private struct ComputerRow: View {
    let computer: ComputerModel
    let isCurrent: Bool
    let use: () -> Void
    let remove: () -> Void

    var body: some View {
        HStack(spacing: 12) {
            Button(action: use) {
                HStack(spacing: 12) {
                    VStack(alignment: .leading, spacing: 3) {
                        Text(computer.name)
                        Text(computer.connection.label)
                            .font(.footnote)
                            .foregroundStyle(
                                computer.connection.isOnline ? Color.helmOnline : .secondary)
                        if let problem = computer.connection.problem {
                            Text(problem)
                                .font(.footnote)
                                .foregroundStyle(.secondary)
                        }
                    }
                    Spacer(minLength: 0)
                    if isCurrent {
                        Image(systemName: "checkmark")
                            .fontWeight(.semibold)
                            .foregroundStyle(.tint)
                            .accessibilityHidden(true)
                    }
                }
                .contentShape(.rect)
            }
            .buttonStyle(.plain)
            .accessibilityAddTraits(isCurrent ? .isSelected : [])
            Menu("Options", systemImage: "ellipsis.circle") {
                Button("Remove…", systemImage: "trash", role: .destructive, action: remove)
            }
            .labelStyle(.iconOnly)
        }
    }
}

private struct SecuritySection: View {
    var body: some View {
        Section("Security") {
            Label("Allowing, merging, committing, pushing and starting a swarm take Face ID each time.", systemImage: "faceid")
            Label("The keys for that are made in this phone's Secure Enclave and can't leave it.", systemImage: "key")
            Label("What goes between the phone and the computer is encrypted end to end, against future quantum computers too.", systemImage: "lock")
        }
        .font(.footnote)
        .foregroundStyle(.secondary)
        .listRowBackground(Color.helmCard)
    }
}
