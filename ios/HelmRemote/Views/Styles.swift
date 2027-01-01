import HelmRemoteCore
import SwiftUI

// How Helm looks: its colors, buttons and cards.

extension Color {
    /// What everything is on.
    static let helmGround = Color(.ground)
    static let helmCard = Color(.card)
    /// Buttons that aren't the main one, and what stands out a little.
    static let helmRaised = Color(.raised)
    /// Code, changes and other quotes.
    static let helmInset = Color(.inset)
    /// The main button, and what's written on it.
    static let helmButton = Color(.button)
    static let helmButtonLabel = Color(.buttonLabel)
    /// Solid, also on glass, which would tone down `.primary`.
    static let helmInk = Color(uiColor: .label)
    static let helmWorking = Color(.working)
    static let helmOnline = Color(.online)
    static let helmAdded = Color.green.opacity(0.14)
    static let helmRemoved = Color.red.opacity(0.14)
}

extension Status {
    var color: Color {
        switch self {
        case .quiet: .secondary
        case .working: .helmWorking
        case .needsYou: .accentColor
        case .failed: .red
        }
    }
}

/// Big enough for a thumb. The main one is what the screen is for.
struct HelmButtonStyle: ButtonStyle {
    var isMain = false
    var isWide = true

    func makeBody(configuration: Configuration) -> some View {
        HelmButtonLabel(
            label: configuration.label, isPressed: configuration.isPressed, isMain: isMain,
            isWide: isWide)
    }
}

private struct HelmButtonLabel<Label: View>: View {
    let label: Label
    let isPressed: Bool
    let isMain: Bool
    let isWide: Bool
    @Environment(\.isEnabled) private var isEnabled
    @Environment(\.controlSize) private var controlSize

    var body: some View {
        let isLarge = controlSize == .large
        label
            .font(isLarge || isWide ? .body.weight(.semibold) : .subheadline.weight(.semibold))
            .multilineTextAlignment(.center)
            .foregroundStyle(isMain ? Color.helmButtonLabel : Color.primary)
            .padding(.horizontal, 16)
            .padding(.vertical, 6)
            .frame(maxWidth: isWide ? .infinity : nil, minHeight: isLarge ? 56 : isWide ? 50 : 44)
            .background(isMain ? Color.helmButton : Color.helmRaised, in: .rect(cornerRadius: 14))
            .contentShape(.rect(cornerRadius: 14))
            .opacity(!isEnabled ? 0.4 : isPressed ? 0.7 : 1)
    }
}

extension ButtonStyle where Self == HelmButtonStyle {
    static var helmMain: HelmButtonStyle { HelmButtonStyle(isMain: true) }
    static var helmPlain: HelmButtonStyle { HelmButtonStyle() }
    /// The same, only as wide as what they say.
    static var helmMainSmall: HelmButtonStyle { HelmButtonStyle(isMain: true, isWide: false) }
    static var helmSmall: HelmButtonStyle { HelmButtonStyle(isWide: false) }
}

/// "Allow", with the face that says what it takes.
struct FaceIDLabel: View {
    let title: Text

    init(_ title: LocalizedStringKey) { self.title = Text(title) }

    init(verbatim title: String) { self.title = Text(verbatim: title) }

    var body: some View {
        Label {
            title
        } icon: {
            Image(systemName: "faceid")
        }
        .accessibilityHint("Takes Face ID")
    }
}

extension View {
    func helmCard() -> some View {
        frame(maxWidth: .infinity, alignment: .leading)
            .padding(16)
            .background(Color.helmCard, in: .rect(cornerRadius: 22))
    }

    /// Keeps what scrolls from running into the buttons at the top.
    func helmTopBar() -> some View {
        toolbarBackground(Color.helmGround, for: .navigationBar)
            .toolbarBackgroundVisibility(.visible, for: .navigationBar)
    }

    /// What a screen is for, held at its bottom, above the keyboard.
    func helmBottomBar(@ViewBuilder content: () -> some View) -> some View {
        safeAreaInset(edge: .bottom, spacing: 0) {
            content()
                .padding(.top, 10)
                .padding(.bottom, 8)
                .frame(maxWidth: .infinity)
                .background(Color.helmGround)
        }
    }

    /// A list or form on Helm's ground.
    func helmList() -> some View {
        scrollContentBackground(.hidden)
            .background(Color.helmGround)
    }
}

/// The name of a part of Home.
struct SectionTitle: View {
    let title: LocalizedStringKey

    var body: some View {
        Text(title)
            .font(.subheadline.weight(.semibold))
            .foregroundStyle(.secondary)
            .accessibilityAddTraits(.isHeader)
    }
}

/// What a screen is about, in large letters.
struct ScreenTitle: View {
    let title: String

    var body: some View {
        Text(title)
            .font(.title.bold())
            .fixedSize(horizontal: false, vertical: true)
            .frame(maxWidth: .infinity, alignment: .leading)
            .accessibilityAddTraits(.isHeader)
    }
}

/// What went wrong, on the screen it's about.
struct FailureLabel: View {
    let failure: Failure

    var body: some View {
        Label(failure.message, systemImage: "exclamationmark.triangle")
            .font(.callout)
            .foregroundStyle(.red)
    }
}

extension Text {
    /// Such as "demo · Fix the parser". The folder comes first, so a long line
    /// never cuts it off.
    static func helmPlace(_ place: String?, _ text: Text) -> Text {
        place.map { Text("\($0) · \(text)") } ?? text
    }

    /// What a field asks for, plain enough to read on a card.
    static func helmPrompt(_ text: LocalizedStringKey) -> Text {
        Text(text).foregroundStyle(Color(uiColor: .secondaryLabel))
    }
}

/// Text with a button beside it, or below it where large text needs the width.
struct TextAndButton<Content: View>: View {
    @ViewBuilder let content: Content
    @Environment(\.dynamicTypeSize) private var typeSize

    var body: some View {
        let layout =
            typeSize.isAccessibilitySize
            ? AnyLayout(VStackLayout(alignment: .leading, spacing: 12))
            : AnyLayout(HStackLayout(spacing: 12))
        layout { content }
    }
}
