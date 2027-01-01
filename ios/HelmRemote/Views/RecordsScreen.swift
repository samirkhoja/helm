import HelmRemoteCore
import SwiftUI

/// What Delegate knows about how the human decides.
struct RecordsScreen: View {
    @Environment(ComputerModel.self) private var computer
    @State private var query = ""
    @State private var records: [KnownRecord]?
    @State private var failure: Failure?

    private struct Asked: Equatable {
        let query: String
        let version: UInt64?
        let isOnline: Bool
    }

    var body: some View {
        List {
            ConnectionSection()
            if let failure {
                FailureLabel(failure: failure)
                    .listRowBackground(Color.clear)
            }
            Group {
                // Those that don't go together come first: nothing they say
                // counts until that's settled.
                let conflicts = (records ?? []).filter(\.conflicts)
                if !conflicts.isEmpty {
                    Section("To settle") { rows(conflicts) }
                }
                Section { rows((records ?? []).filter { !$0.conflicts }) }
            }
            .listRowBackground(Color.helmCard)
        }
        .helmList()
        .overlay {
            if let records, records.isEmpty {
                if query.isEmpty {
                    ContentUnavailableView("Nothing learned yet", systemImage: "safari")
                } else {
                    ContentUnavailableView.search(text: query)
                }
            } else if records == nil && failure == nil && computer.connection.problem == nil {
                ProgressView()
            }
        }
        .navigationTitle("What it goes by")
        .navigationBarTitleDisplayMode(.inline)
        .helmTopBar()
        .searchable(text: $query, prompt: "Search the records")
        .task(
            id: Asked(
                query: query, version: computer.delegate?.version,
                isOnline: computer.connection.isOnline)
        ) {
            // Not for every letter.
            if records != nil { try? await Task.sleep(for: .milliseconds(250)) }
            guard !Task.isCancelled else { return }
            do {
                records = try await computer.client.records(query: query)
                failure = nil
            } catch {
                if !Task.isCancelled { failure = Failure(error) }
            }
        }
    }

    private func rows(_ records: [KnownRecord]) -> some View {
        ForEach(records, id: \.id) { record in
            NavigationLink(value: Route.record(record.id)) {
                VStack(alignment: .leading, spacing: 4) {
                    Text(record.title)
                        .fontWeight(.medium)
                    Text(record.choice)
                        .font(.callout)
                        .foregroundStyle(.secondary)
                        .lineLimit(3)
                    Text(record.about)
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                }
                .padding(.vertical, 4)
            }
        }
    }
}

extension KnownRecord {
    /// Where it holds, and how sure that is.
    var about: String {
        let holds = place ?? String(localized: "Every project")
        let weight =
            byHuman
            ? String(localized: "your words")
            : times == 1
                ? String(localized: "shown once") : String(localized: "shown \(Int(times)) times")
        return "\(holds) · \(weight)"
    }
}

/// One record: what it says, where that's from, and ways to put it right.
struct RecordScreen: View {
    let id: UInt32
    @Environment(ComputerModel.self) private var computer
    @Environment(\.dismiss) private var dismiss
    @State private var view: RecordView?
    @State private var failure: Failure?
    @State private var isEditing = false
    @State private var isRemoving = false
    @State private var isBusy = false

    private struct Moment: Equatable {
        let version: UInt64?
        let isOnline: Bool
    }

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 20) {
                if let failure { FailureLabel(failure: failure) }
                if let view {
                    RecordText(record: view.record)
                    ForEach(view.conflicts, id: \.id) { other in
                        ConflictCard(one: view.record, other: other, settle: settle)
                    }
                    if !view.evidence.isEmpty {
                        SectionTitle(title: "Where it's from")
                        HistoryView(lines: view.evidence)
                    }
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(.horizontal, 20)
            .padding(.vertical, 8)
        }
        .disabled(isBusy)
        .background(Color.helmGround)
        .overlay { if view == nil && failure == nil { ProgressView() } }
        .navigationTitle(view?.record.principle == false ? "Decision" : "Principle")
        .navigationBarTitleDisplayMode(.inline)
        .helmTopBar()
        .toolbar {
            ToolbarItem(placement: .primaryAction) {
                Menu("More", systemImage: "ellipsis") {
                    Button("Edit", systemImage: "pencil") { isEditing = true }
                    Button("Remove", systemImage: "trash", role: .destructive) { isRemoving = true }
                }
                .disabled(view == nil)
            }
        }
        .sheet(isPresented: $isEditing) {
            if let view { RecordSheet(record: view.record) }
        }
        .confirmationDialog(
            "Remove this record?", isPresented: $isRemoving, titleVisibility: .visible
        ) {
            Button("Remove", role: .destructive, action: remove)
            Button("Keep it", role: .cancel) {}
        } message: {
            Text("Delegate no longer goes by it, and won't learn it from the same moments again. This can't be undone.")
        }
        .task(
            id: Moment(
                version: computer.delegate?.version, isOnline: computer.connection.isOnline)
        ) {
            do {
                view = try await computer.client.record(id: id)
                failure = nil
            } catch {
                if !Task.isCancelled { failure = Failure(error) }
            }
        }
    }

    private func settle(_ work: @escaping @Sendable (HelmClient) async throws -> Void) {
        isBusy = true
        Task {
            await computer.ask(work)
            isBusy = false
        }
    }

    private func remove() {
        guard let record = view?.record else { return }
        isBusy = true
        Task {
            let done: Void? = await computer.ask {
                try await $0.removeRecord(id: record.id, title: record.title)
            }
            isBusy = false
            if done != nil { dismiss() }
        }
    }
}

private struct RecordText: View {
    let record: KnownRecord

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            ScreenTitle(title: record.title)
            Text(record.choice)
                .font(.title3)
            if !record.why.isEmpty {
                Text(record.why)
                    .foregroundStyle(.secondary)
            }
            Text(record.about)
                .font(.subheadline)
                .foregroundStyle(.secondary)
        }
        .textSelection(.enabled)
    }
}

/// Two that can't both hold, and which does.
private struct ConflictCard: View {
    let one: KnownRecord
    let other: KnownRecord
    let settle: (@escaping @Sendable (HelmClient) async throws -> Void) -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("This doesn't go with something else you chose. Which holds?")
                .fontWeight(.semibold)
            Text("The other: \(other.choice)")
                .font(.callout)
                .foregroundStyle(.secondary)
            Button { [one, other] in
                settle { try await $0.settleRecords(keep: one.id, drop: other.id) }
            } label: { FaceIDLabel("This one") }
            Button { [one, other] in
                settle { try await $0.settleRecords(keep: other.id, drop: one.id) }
            } label: { FaceIDLabel("The other") }
            Button { [one, other] in
                settle { try await $0.keepBothRecords(one: one.id, other: other.id) }
            } label: { FaceIDLabel("Both") }
        }
        .buttonStyle(.helmPlain)
        .helmCard()
    }
}

/// The human's own wording, which no model may replace.
private struct RecordSheet: View {
    let record: KnownRecord
    @Environment(ComputerModel.self) private var computer
    @Environment(\.dismiss) private var dismiss
    @State private var title = ""
    @State private var choice = ""
    @State private var why = ""
    @State private var isBusy = false
    @State private var failure: Failure?

    var body: some View {
        NavigationStack {
            Form {
                Group {
                    Section("About") { TextField("About", text: $title, axis: .vertical) }
                    Section("What you chose") {
                        TextField("What you chose", text: $choice, axis: .vertical)
                    }
                    Section("Why") { TextField("If there's a reason to know", text: $why, axis: .vertical) }
                }
                .listRowBackground(Color.helmCard)
                if let failure {
                    FailureLabel(failure: failure)
                        .listRowBackground(Color.clear)
                }
            }
            .helmList()
            .navigationTitle("Edit")
            .navigationBarTitleDisplayMode(.inline)
            .helmBottomBar {
                Button(action: save) { FaceIDLabel("Save") }
                    .buttonStyle(.helmMain)
                    .controlSize(.large)
                    .disabled(title.isBlank || choice.isBlank || isBusy)
                    .padding(.horizontal, 16)
            }
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Close", systemImage: "xmark") { dismiss() }
                }
            }
        }
        .onAppear {
            title = record.title
            choice = record.choice
            why = record.why
        }
    }

    private func save() {
        isBusy = true
        failure = nil
        Task { [client = computer.client, id = record.id, title, choice, why] in
            do {
                try await client.editRecord(id: id, title: title, choice: choice, why: why)
                dismiss()
            } catch ClientError.Cancelled {
                // No to Face ID: the sheet is still there.
            } catch {
                failure = Failure(error)
            }
            isBusy = false
        }
    }
}
