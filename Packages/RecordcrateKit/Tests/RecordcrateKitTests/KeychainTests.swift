import Foundation
import Testing
@testable import RecordcrateKit

struct KeychainTests {
    @Test func keepsFieldSecretsApartFromPasswords() throws {
        let id = UUID()
        defer {
            Keychain.deletePassword(for: id)
            Keychain.deletePassword(for: id, ssh: true)
            Keychain.deletePassword(for: id, field: "api_token")
            Keychain.deletePassword(for: id, field: "secret_access_key")
        }

        try Keychain.setPassword("password", for: id)
        try Keychain.setPassword("ssh", for: id, ssh: true)
        try Keychain.setPassword("token", for: id, field: "api_token")
        try Keychain.setPassword("key", for: id, field: "secret_access_key")

        #expect(Keychain.password(for: id) == "password")
        #expect(Keychain.password(for: id, ssh: true) == "ssh")
        #expect(Keychain.password(for: id, field: "api_token") == "token")
        #expect(Keychain.password(for: id, field: "secret_access_key") == "key")

        Keychain.deletePassword(for: id, field: "api_token")

        #expect(Keychain.password(for: id, field: "api_token") == nil)
        #expect(Keychain.password(for: id) == "password")
        #expect(Keychain.password(for: id, field: "secret_access_key") == "key")
    }
}
