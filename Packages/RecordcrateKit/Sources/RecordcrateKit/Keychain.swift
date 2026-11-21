import Foundation
import Security

public nonisolated enum Keychain {
    private static let service = Bundle.main.bundleIdentifier ?? "Recordcrate"

    public static func password(for id: UUID, ssh: Bool = false) -> String? {
        var query = query(for: id, ssh: ssh)
        query[kSecReturnData] = true
        var result: CFTypeRef?
        guard SecItemCopyMatching(query as CFDictionary, &result) == errSecSuccess, let data = result as? Data else { return nil }
        return String(data: data, encoding: .utf8)
    }

    public static func setPassword(_ password: String, for id: UUID, ssh: Bool = false) throws {
        let data = Data(password.utf8)
        var status = SecItemUpdate(query(for: id, ssh: ssh) as CFDictionary, [kSecValueData: data] as CFDictionary)
        if status == errSecItemNotFound {
            var item = query(for: id, ssh: ssh)
            item[kSecValueData] = data
            item[kSecAttrLabel] = ssh ? "Recordcrate SSH" : "Recordcrate connection"
            status = SecItemAdd(item as CFDictionary, nil)
        }
        guard status == errSecSuccess else { throw KeychainError(status: status) }
    }

    public static func deletePassword(for id: UUID, ssh: Bool = false) {
        SecItemDelete(query(for: id, ssh: ssh) as CFDictionary)
    }

    private static func query(for id: UUID, ssh: Bool) -> [CFString: Any] {
        [kSecClass: kSecClassGenericPassword, kSecAttrService: service, kSecAttrAccount: id.uuidString + (ssh ? ".ssh" : "")]
    }
}

public nonisolated struct KeychainError: LocalizedError {
    public let status: OSStatus

    public var errorDescription: String? {
        SecCopyErrorMessageString(status, nil) as String? ?? "Keychain error \(status)"
    }
}
