import CryptoKit
import Foundation
import HelmRemoteCore
import LocalAuthentication

/// The two keys that approve things on one computer: P-256, and ML-DSA-65
/// for when quantum computers can break the first.
///
/// They're made in the Secure Enclave and can't leave it; what's kept here is
/// only good in this phone's. Each use takes Face ID, and they stop working
/// when someone adds a face or a finger.
struct SigningKeys: Codable, Equatable, Sendable {
    private let p256: Data
    private let mldsa: Data

    /// The halves the computer gets.
    struct Public: Sendable {
        let p256: Data
        let mldsa: Data
    }

    enum Failure: LocalizedError {
        case noEnclave
        case accessControl

        var errorDescription: String? {
            switch self {
            case .noEnclave: String(localized: "This device has no Secure Enclave to keep keys in.")
            case .accessControl: String(localized: "Couldn't protect the keys with Face ID.")
            }
        }
    }

    #if targetEnvironment(simulator)
        // The Simulator has no enclave of its own, so there the keys are
        // ordinary ones, and only the Face ID prompt before them is the same.
        static func create() throws -> (keys: SigningKeys, public: Public) {
            let p256 = P256.Signing.PrivateKey()
            let mldsa = try MLDSA65.PrivateKey()
            return (
                SigningKeys(p256: p256.rawRepresentation, mldsa: mldsa.integrityCheckedRepresentation),
                Public(
                    p256: p256.publicKey.x963Representation,
                    mldsa: mldsa.publicKey.rawRepresentation)
            )
        }

        func sign(_ message: Data, with context: LAContext) throws -> Signatures {
            let p256 = try P256.Signing.PrivateKey(rawRepresentation: p256)
            let mldsa = try MLDSA65.PrivateKey(integrityCheckedRepresentation: mldsa)
            return Signatures(
                p256: try p256.signature(for: message).derRepresentation,
                mldsa: try mldsa.signature(for: message))
        }
    #else
        static func create() throws -> (keys: SigningKeys, public: Public) {
            guard SecureEnclave.isAvailable else { throw Failure.noEnclave }
            guard
                let access = SecAccessControlCreateWithFlags(
                    nil, kSecAttrAccessibleWhenUnlockedThisDeviceOnly,
                    [.privateKeyUsage, .biometryCurrentSet], nil)
            else { throw Failure.accessControl }
            let p256 = try SecureEnclave.P256.Signing.PrivateKey(accessControl: access)
            let mldsa = try SecureEnclave.MLDSA65.PrivateKey(accessControl: access)
            return (
                SigningKeys(p256: p256.dataRepresentation, mldsa: mldsa.dataRepresentation),
                Public(
                    p256: p256.publicKey.x963Representation,
                    mldsa: mldsa.publicKey.rawRepresentation)
            )
        }

        /// `context` has already seen the face, so it isn't asked for twice.
        func sign(_ message: Data, with context: LAContext) throws -> Signatures {
            let p256 = try SecureEnclave.P256.Signing.PrivateKey(
                dataRepresentation: p256, authenticationContext: context)
            let mldsa = try SecureEnclave.MLDSA65.PrivateKey(
                dataRepresentation: mldsa, authenticationContext: context)
            return Signatures(
                p256: try p256.signature(for: message).derRepresentation,
                mldsa: try mldsa.signature(for: message))
        }
    #endif
}

/// Asks for Face ID, then signs. Called by the core, away from the main
/// thread, which it may block for as long as the prompt is up.
final class FaceIDSigner: Signer {
    private let keys: SigningKeys
    /// Told on the main thread when a prompt comes and goes.
    private let prompting: @MainActor @Sendable (Bool) -> Void

    init(keys: SigningKeys, prompting: @escaping @MainActor @Sendable (Bool) -> Void) {
        self.keys = keys
        self.prompting = prompting
    }

    func sign(message: Data, reason: String) throws -> Signatures {
        let prompting = prompting
        DispatchQueue.main.async { prompting(true) }
        defer { DispatchQueue.main.async { prompting(false) } }

        let context = LAContext()
        // The keys take a face or a finger, never the passcode.
        context.localizedFallbackTitle = ""
        let asked = DispatchSemaphore(value: 0)
        nonisolated(unsafe) var refusal: (any Error)?
        context.evaluatePolicy(
            .deviceOwnerAuthenticationWithBiometrics, localizedReason: reason
        ) { _, error in
            refusal = error
            asked.signal()
        }
        asked.wait()
        if let refusal { throw Self.failure(refusal) }
        do {
            return try keys.sign(message, with: context)
        } catch let error as LAError {
            throw Self.failure(error)
        } catch {
            throw SignerError.Failed(
                message: String(
                    localized: """
                        This phone's keys don't work anymore. That happens when Face ID was \
                        set up again. Remove this computer here and pair again.
                        """))
        }
    }

    private static func failure(_ error: any Error) -> SignerError {
        switch (error as? LAError)?.code {
        case .userCancel, .systemCancel, .appCancel, .userFallback:
            .Cancelled
        default:
            .Failed(message: error.localizedDescription)
        }
    }
}
