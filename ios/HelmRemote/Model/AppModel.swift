import Foundation
import HelmRemoteCore
import LocalAuthentication
import Observation
import UIKit

/// The computers this phone is paired with, and the lock in front of them.
@MainActor
@Observable
final class AppModel {
    enum Lock: Equatable {
        /// The Keychain wasn't read yet.
        case unread
        case locked(problem: String?)
        case open
    }

    private(set) var lock = Lock.unread
    private(set) var computers: [ComputerModel] = []
    /// The one that's connected.
    private(set) var current: ComputerModel?
    /// Face ID prompts that are up. They take the app out of the front for a
    /// moment, which isn't the human leaving.
    private(set) var prompts = 0

    @ObservationIgnored private let store: PairingStore
    @ObservationIgnored private let defaults: UserDefaults
    @ObservationIgnored private var leftAt: ContinuousClock.Instant?
    @ObservationIgnored private var unlocking = false

    /// How long the app can be away before it locks.
    static let grace = Duration.seconds(60)
    private static let currentKey = "current-computer"
    private static let installedKey = "installed"

    init(store: PairingStore = PairingStore(), defaults: UserDefaults = .standard) {
        self.store = store
        self.defaults = defaults
    }

    // MARK: Coming and going

    func cameToFront() async {
        if lock == .unread { read() }
        if let leftAt, leftAt.duration(to: .now) > Self.grace, !computers.isEmpty {
            lock = .locked(problem: nil)
        }
        leftAt = nil
        switch lock {
        case .open: current?.start()
        case .locked: await unlock()
        case .unread: break
        }
    }

    func wentToBack() {
        leftAt = .now
        current?.stopSoon()
    }

    /// The Keychain can only be read while the phone is unlocked, so this
    /// waits until the app is in front.
    private func read() {
        do {
            // The Keychain outlives the app. Deleting it should unpair it.
            if !defaults.bool(forKey: Self.installedKey) {
                try store.removeAll()
                defaults.set(true, forKey: Self.installedKey)
            }
            computers = try store.all().compactMap(model)
            let last = defaults.string(forKey: Self.currentKey)
            current = computers.first { $0.id == last } ?? computers.first
            lock = computers.isEmpty ? .open : .locked(problem: nil)
        } catch {
            lock = .locked(problem: error.localizedDescription)
        }
    }

    func unlock() async {
        guard !unlocking else { return }
        unlocking = true
        defer { unlocking = false }
        if computers.isEmpty {
            // Reading the Keychain failed before.
            read()
            guard case .locked(problem: nil) = lock else { return }
        }
        do {
            prompts += 1
            defer { prompts -= 1 }
            try await LAContext().evaluatePolicy(
                .deviceOwnerAuthentication,
                localizedReason: String(localized: "Open Helm"))
            lock = .open
            current?.start()
        } catch let error as LAError where error.code == .passcodeNotSet {
            lock = .locked(problem: String(localized: "Set a passcode on this phone to open Helm."))
        } catch {
            lock = .locked(problem: nil)
        }
    }

    // MARK: Computers

    /// Pairs with the computer that shows `code`. `confirm` gets the number
    /// to compare with the computer's.
    func pair(
        code: String, phoneName: String, confirm: @escaping @MainActor @Sendable (String) -> Void
    ) async throws {
        var problem: NSError?
        guard
            LAContext().canEvaluatePolicy(
                .deviceOwnerAuthenticationWithBiometrics, error: &problem)
        else {
            throw Failure(
                message: String(
                    localized: "Helm approves things with Face ID or Touch ID. Set it up in Settings first."))
        }
        let (keys, publicKeys) = try SigningKeys.create()
        let identity = newIdentity()
        let computer = try await HelmRemoteCore.pair(
            identity: identity, code: code, phoneName: phoneName, p256: publicKeys.p256,
            mldsa: publicKeys.mldsa, listener: Confirmation(show: confirm))
        let pairing = Pairing(
            id: computer.id, record: computer.record, identity: identity, keys: keys)
        try store.save(pairing)
        // Pairing again replaces what there was, which mustn't save over it.
        if let old = computers.first(where: { $0.id == pairing.id }) { old.retire() }
        computers.removeAll { $0.id == pairing.id }
        guard let model = model(pairing) else {
            throw Failure(message: String(localized: "The computer sent something Helm can't read."))
        }
        computers.append(model)
        use(model)
    }

    func use(_ computer: ComputerModel) {
        if current !== computer { current?.stop() }
        current = computer
        defaults.set(computer.id, forKey: Self.currentKey)
        computer.start()
    }

    func remove(_ computer: ComputerModel) throws {
        try store.remove(computer.id)
        computer.retire()
        computers.removeAll { $0 === computer }
        if current === computer {
            current = nil
            if let next = computers.first { use(next) }
        }
    }

    private func model(_ pairing: Pairing) -> ComputerModel? {
        ComputerModel(pairing: pairing, store: store) { [weak self] up in
            self?.prompts += up ? 1 : -1
        }
    }
}

/// Something to tell the human.
struct Failure: LocalizedError, Equatable {
    let message: String
    var errorDescription: String? { message }

    init(message: String) { self.message = message }

    init(_ error: any Error) {
        message = (error as? ClientError)?.message ?? error.localizedDescription
    }
}

private final class Confirmation: PairingListener {
    private let show: @MainActor @Sendable (String) -> Void

    init(show: @escaping @MainActor @Sendable (String) -> Void) { self.show = show }

    func confirm(digits: String) {
        let show = show
        Task { @MainActor in show(digits) }
    }
}
