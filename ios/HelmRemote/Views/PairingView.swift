import HelmRemoteCore
import SwiftUI
import VisionKit

/// Pairs this phone with a computer.
struct PairingView: View {
    @Environment(AppModel.self) private var app
    @Environment(\.dismiss) private var dismiss
    @State private var step = Step.start
    @State private var failure: Failure?
    @State private var isScanning = false
    /// What the computer calls this phone. iOS only tells apps its model.
    @AppStorage("phone-name") private var phoneName = UIDevice.current.name

    enum Step: Equatable {
        case start
        case connecting(String)
        /// The computer shows this number too.
        case compare(String, digits: String)
    }

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(spacing: 28) {
                    switch step {
                    case .start:
                        PairingStart(phoneName: $phoneName, failure: failure, scan: { isScanning = true }, use: use)
                    case .connecting(let computer):
                        ProgressView()
                            .controlSize(.large)
                        Text("Connecting to \(computer)…")
                            .font(.headline)
                    case .compare(let computer, let digits):
                        PairingCompare(computer: computer, digits: digits)
                    }
                }
                .frame(maxWidth: .infinity)
                .padding(24)
                .padding(.top, 24)
            }
            .background(Color.helmGround)
            .toolbar {
                // As a sheet, when there's a computer already.
                if app.current != nil {
                    ToolbarItem(placement: .cancellationAction) {
                        Button("Close", systemImage: "xmark") { dismiss() }
                    }
                }
            }
        }
        .sheet(isPresented: $isScanning) {
            ScannerSheet { code in
                isScanning = false
                use(code)
            }
        }
    }

    private func use(_ code: String) {
        // The camera can see it more than once.
        guard step == .start else { return }
        failure = nil
        let computer: String
        do {
            computer = try checkCode(code: code)
        } catch {
            failure = Failure(error)
            return
        }
        step = .connecting(computer)
        let name = phoneName.isBlank ? UIDevice.current.name : phoneName
        Task {
            do {
                try await app.pair(code: code, phoneName: name) { digits in
                    step = .compare(computer, digits: digits)
                }
                dismiss()
            } catch {
                failure = Failure(error)
            }
            step = .start
        }
    }
}

private struct PairingStart: View {
    @Binding var phoneName: String
    let failure: Failure?
    let scan: () -> Void
    let use: (String) -> Void

    var body: some View {
        VStack(spacing: 28) {
            HelmMark(size: 84)
            VStack(spacing: 10) {
                Text("Pick up your threads here")
                    .font(.title2.weight(.semibold))
                Text("In Helm on your computer, open Agents and settings, then Remote access, and choose Pair an iPhone.")
                    .foregroundStyle(.secondary)
            }
            .multilineTextAlignment(.center)
            if let failure {
                Label(failure.message, systemImage: "exclamationmark.triangle")
                    .font(.callout)
                    .foregroundStyle(.red)
            }
            VStack(spacing: 12) {
                if DataScannerViewController.isSupported {
                    Button(action: scan) {
                        Label("Scan the code", systemImage: "qrcode.viewfinder")
                    }
                    .buttonStyle(.helmMain)
                    .controlSize(.large)
                }
                PasteButton(payloadType: String.self) { codes in
                    if let code = codes.first { use(code) }
                }
                .buttonBorderShape(.capsule)
            }
            LabeledContent("This phone's name") {
                TextField("Name", text: $phoneName)
                    .multilineTextAlignment(.trailing)
                    .submitLabel(.done)
            }
            .padding(14)
            .background(Color.helmCard, in: .rect(cornerRadius: 14))
            Text("Your code, keys and agents stay on the computer. What goes between the two is encrypted end to end, against future quantum computers too.")
                .font(.footnote)
                .foregroundStyle(.secondary)
                .multilineTextAlignment(.center)
        }
    }
}

private struct PairingCompare: View {
    let computer: String
    let digits: String

    var body: some View {
        VStack(spacing: 20) {
            Text("Does \(computer) show this number?")
                .font(.headline)
            Text(digits)
                .font(.largeTitle.monospacedDigit().weight(.semibold))
            Text("If it does, confirm that there. If it doesn't, someone else may be answering: choose Don't pair.")
                .foregroundStyle(.secondary)
            ProgressView()
        }
        .multilineTextAlignment(.center)
    }
}

/// The camera, looking for a pairing code.
private struct ScannerSheet: View {
    let found: (String) -> Void
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        NavigationStack {
            ZStack {
                if DataScannerViewController.isAvailable {
                    Scanner(found: found)
                        .ignoresSafeArea()
                } else {
                    ContentUnavailableView(
                        "Helm can't use the camera", systemImage: "camera",
                        description: Text("Allow it in Settings, or copy the code on your computer and paste it here."))
                }
            }
            .navigationTitle("Scan the code")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Close", systemImage: "xmark") { dismiss() }
                }
            }
        }
    }
}

private struct Scanner: UIViewControllerRepresentable {
    let found: (String) -> Void

    func makeCoordinator() -> Coordinator { Coordinator(found: found) }

    func makeUIViewController(context: Context) -> DataScannerViewController {
        let scanner = DataScannerViewController(
            recognizedDataTypes: [.barcode(symbologies: [.qr])], isHighlightingEnabled: true)
        scanner.delegate = context.coordinator
        try? scanner.startScanning()
        return scanner
    }

    func updateUIViewController(_ scanner: DataScannerViewController, context: Context) {}

    static func dismantleUIViewController(
        _ scanner: DataScannerViewController, coordinator: Coordinator
    ) {
        scanner.stopScanning()
    }

    final class Coordinator: NSObject, DataScannerViewControllerDelegate {
        private let found: (String) -> Void
        private var isDone = false

        init(found: @escaping (String) -> Void) { self.found = found }

        func dataScanner(
            _ scanner: DataScannerViewController, didAdd items: [RecognizedItem],
            allItems: [RecognizedItem]
        ) {
            for case .barcode(let barcode) in items where !isDone {
                // Other codes may be in view too.
                guard let code = barcode.payloadStringValue, code.hasPrefix("HELM") else { continue }
                isDone = true
                found(code)
            }
        }
    }
}
