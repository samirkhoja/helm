import HelmRemoteCore
import SwiftUI

/// Delegate: whether it decides, what it decided, and what it goes by.
struct DelegateScreen: View {
    @Environment(ComputerModel.self) private var computer
    @State private var rulings: [Ruling]?
    @State private var failure: Failure?
    /// What came of the last change, when that isn't plain.
    @State private var note: String?

    private struct Moment: Equatable {
        let version: UInt64?
        let isOnline: Bool
    }

    var body: some View {
        ScrollView {
            LazyVStack(alignment: .leading, spacing: 20) {
                ScreenTitle(title: String(localized: "Delegate"))
                    .padding(.horizontal, 4)
                ConnectionBanner(connection: computer.connection)
                if let delegate = computer.delegate {
                    if delegate.records == 0 && !delegate.on {
                        Text("Delegate has nothing to go by yet. Open it in Helm on your computer to choose what it learns from.")
                            .foregroundStyle(.secondary)
                            .padding(.horizontal, 4)
                    } else {
                        DelegateState(delegate: delegate)
                    }
                    if let busy = delegate.busy {
                        Text(busy)
                            .font(.subheadline)
                            .foregroundStyle(.secondary)
                            .padding(.horizontal, 4)
                    }
                }
                if let failure { FailureLabel(failure: failure) }
                if let note {
                    Label(note, systemImage: "info.circle")
                        .font(.callout)
                        .foregroundStyle(.secondary)
                        .padding(.horizontal, 4)
                }
                if let rulings {
                    SectionTitle(title: "What it decided")
                        .padding(.horizontal, 4)
                    if rulings.isEmpty {
                        Text("What's decided for you on your boards shows here, with why. You can change any of it.")
                            .foregroundStyle(.secondary)
                            .padding(.horizontal, 4)
                    }
                    ForEach(rulings, id: \.id) { ruling in
                        RulingCard(ruling: ruling, isWhole: true) { choice, text in
                            await overrule(ruling, choice: choice, text: text)
                        }
                    }
                }
            }
            .padding(.horizontal, 16)
            .padding(.vertical, 8)
        }
        .background(Color.helmGround)
        .navigationTitle("Delegate")
        .toolbar(removing: .title)
        .navigationBarTitleDisplayMode(.inline)
        .helmTopBar()
        .scrollDismissesKeyboard(.interactively)
        .task(
            id: Moment(
                version: computer.delegate?.version, isOnline: computer.connection.isOnline)
        ) { await load() }
    }

    private func load() async {
        do {
            rulings = try await computer.client.rulings()
            failure = nil
        } catch {
            if !Task.isCancelled && rulings == nil { failure = Failure(error) }
        }
    }

    private func overrule(_ ruling: Ruling, choice: UInt32?, text: String) async -> String? {
        do {
            note = try await computer.client.overrule(ruling: ruling, choice: choice, text: text)
            failure = nil
        } catch ClientError.Cancelled {
            return nil
        } catch {
            failure = Failure(error)
        }
        await load()
        return note
    }
}

private struct DelegateState: View {
    let delegate: DelegateRow

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            SwitchRow(title: "Decide for me", what: .delegate, isOn: delegate.on)
                .fontWeight(.semibold)
            Text(delegate.on
                ? "Decides what agents ask, when your past choices settle it. Merging, publishing, money, security and anything hard to undo stay yours."
                : "When an agent asks something, you decide, and see what you'd likely pick.")
                .font(.subheadline)
                .foregroundStyle(.secondary)
            if let score = delegate.score {
                Text("When it was tried: \(Int(score.agreed)) right, \(Int(score.asked)) left to you, \(Int(score.wrong)) wrong.")
                    .font(.subheadline)
                    .foregroundStyle(.secondary)
            }
            NavigationLink(value: Route.records) {
                HStack {
                    Text("What it goes by")
                    Spacer()
                    Text(records)
                        .foregroundStyle(delegate.conflicts > 0 ? AnyShapeStyle(.tint) : AnyShapeStyle(.secondary))
                    Image(systemName: "chevron.right")
                        .imageScale(.small)
                        .foregroundStyle(.tertiary)
                }
                .frame(minHeight: 44)
                .contentShape(.rect)
            }
            .buttonStyle(.plain)
        }
        .helmCard()
    }

    private var records: String {
        delegate.conflicts > 0
            ? String(localized: "\(Int(delegate.conflicts)) to settle")
            : String(localized: "\(Int(delegate.records)) records")
    }
}

/// Something that was decided, why, and a way to change it.
struct RulingCard: View {
    let ruling: Ruling
    /// It isn't on its issue's own screen.
    let isWhole: Bool
    /// Changes it, to another option or in other words.
    let overrule: (UInt32?, String) async -> String?
    @State private var isOpen = false
    @State private var isBusy = false
    @State private var picked: UInt32?
    @State private var text = ""

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            VStack(alignment: .leading, spacing: 6) {
                source
                what
                    .foregroundStyle(.secondary)
                Text(ruling.outcome)
                    .fontWeight(.semibold)
                    .strikethrough(ruling.changedTo != nil)
                ForEach(ruling.points, id: \.self) { Text("• \($0)").font(.callout) }
                if let changed = ruling.changedTo {
                    Text("You changed it: \(changed)")
                        .font(.callout)
                        .foregroundStyle(.orange)
                }
                if !ruling.why.isEmpty {
                    Text(ruling.why)
                        .font(.callout)
                        .foregroundStyle(.secondary)
                }
            }
            ForEach(ruling.records, id: \.id) { record in
                NavigationLink(value: Route.record(record.id)) {
                    Label(record.title, systemImage: "safari")
                        .font(.subheadline)
                        .foregroundStyle(.tint)
                        .lineLimit(1)
                }
                .buttonStyle(.plain)
            }
            if let change = ruling.change {
                if isOpen { form } else { button(for: change) }
            }
        }
        .helmCard()
        .disabled(isBusy)
    }

    @ViewBuilder private var source: some View {
        let line = HStack(spacing: 12) {
            Text(about)
                .lineLimit(1)
            Spacer(minLength: 0)
            ThreadTime(updated: Date(milliseconds: ruling.at))
        }
        .font(.subheadline)
        .foregroundStyle(.secondary)
        if isWhole {
            NavigationLink(
                value: Route.issue(IssueRef(project: ruling.project, number: ruling.issue))
            ) { line.contentShape(.rect) }
            .buttonStyle(.plain)
        } else {
            line
        }
    }

    private var about: String {
        let kind =
            switch ruling.about {
            case .question: String(localized: "Question")
            case .command: String(localized: "Command")
            case .review: String(localized: "Review")
            }
        let parts = isWhole ? [ruling.place, "T\(ruling.issue)", kind] : [kind]
        let suggested = ruling.onlySuggested ? [String(localized: "only a suggestion")] : []
        return (parts + suggested).joined(separator: " · ")
    }

    @ViewBuilder private var what: some View {
        switch ruling.about {
        case .command:
            Text(verbatim: ruling.text)
                .font(.footnote.monospaced())
                .lineLimit(8)
        case .question: Text(ruling.text).font(.callout)
        case .review: Text(ruling.text).font(.callout)
        }
    }

    @ViewBuilder private func button(for change: RulingChange) -> some View {
        switch change {
        case .answer: Button("Overrule") { isOpen = true }.buttonStyle(.helmSmall)
        case .askMe: Button("Ask me each time") { send() }.buttonStyle(.helmSmall)
        case .takeAsItWas: Button("Take it as it was") { send() }.buttonStyle(.helmSmall)
        case .allow:
            Button { send() } label: { FaceIDLabel("Allow it from now on") }
                .buttonStyle(.helmSmall)
        }
    }

    private var form: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text("What do you want instead?")
                .font(.subheadline)
                .foregroundStyle(.secondary)
            ForEach(ruling.options.indices.filter { UInt32($0) != ruling.picked }, id: \.self) {
                index in
                OptionButton(option: ruling.options[index], isPicked: picked == UInt32(index)) {
                    picked = picked == UInt32(index) ? nil : UInt32(index)
                }
            }
            SayField(prompt: "Add something, or say it your way", text: $text)
            HStack(spacing: 10) {
                Button("Close") { isOpen = false }
                    .buttonStyle(.helmPlain)
                Button("Overrule") { send() }
                    .buttonStyle(.helmMain)
                    .disabled(picked == nil && text.isBlank)
            }
        }
    }

    private func send() {
        isBusy = true
        Task { [picked, text] in
            _ = await overrule(picked, text)
            isBusy = false
            isOpen = false
        }
    }
}
