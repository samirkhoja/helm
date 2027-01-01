import Foundation
import Security

/// What this phone keeps about one computer it's paired with.
struct Pairing: Codable, Equatable, Sendable, Identifiable {
    let id: String
    /// The computer's name and address, and the key shared with it.
    var record: Data
    /// This phone's end of the connection.
    let identity: Data
    let keys: SigningKeys
}

/// Pairings, kept where only this phone can read them, and only while it's
/// unlocked: they aren't synced, and a backup doesn't have them.
struct PairingStore {
    var service = "com.sk.helm.remote.pairings"

    enum Failure: LocalizedError {
        case keychain(OSStatus)

        var errorDescription: String? {
            switch self {
            case .keychain(let status):
                let words = SecCopyErrorMessageString(status, nil) as String?
                return String(localized: "The Keychain said no: \(words ?? "\(status)")")
            }
        }
    }

    func all() throws -> [Pairing] {
        var query = item()
        query[kSecMatchLimit] = kSecMatchLimitAll
        query[kSecReturnData] = true
        var found: CFTypeRef?
        let status = SecItemCopyMatching(query as CFDictionary, &found)
        if status == errSecItemNotFound { return [] }
        try check(status)
        let decoder = PropertyListDecoder()
        return try (found as? [Data] ?? [])
            .map { try decoder.decode(Pairing.self, from: $0) }
            .sorted { $0.id < $1.id }
    }

    func save(_ pairing: Pairing) throws {
        let data = try PropertyListEncoder().encode(pairing)
        let status = SecItemUpdate(
            item(pairing.id) as CFDictionary, [kSecValueData: data] as CFDictionary)
        guard status == errSecItemNotFound else { return try check(status) }
        var new = item(pairing.id)
        new[kSecValueData] = data
        new[kSecAttrAccessible] = kSecAttrAccessibleWhenUnlockedThisDeviceOnly
        try check(SecItemAdd(new as CFDictionary, nil))
    }

    func remove(_ id: String) throws {
        try delete(item(id))
    }

    func removeAll() throws {
        try delete(item())
    }

    private func delete(_ query: [CFString: Any]) throws {
        let status = SecItemDelete(query as CFDictionary)
        if status != errSecItemNotFound { try check(status) }
    }

    private func item(_ id: String? = nil) -> [CFString: Any] {
        var query: [CFString: Any] = [
            kSecClass: kSecClassGenericPassword,
            kSecAttrService: service,
            kSecAttrSynchronizable: false,
        ]
        query[kSecAttrAccount] = id
        return query
    }

    private func check(_ status: OSStatus) throws {
        if status != errSecSuccess { throw Failure.keychain(status) }
    }
}
