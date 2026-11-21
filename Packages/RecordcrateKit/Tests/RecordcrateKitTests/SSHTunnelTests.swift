import Testing
@testable import RecordcrateKit

struct SSHTunnelTests {
    private let options = ["-o", "ExitOnForwardFailure=yes", "-o", "ServerAliveInterval=30", "-o", "ServerAliveCountMax=3"]

    private func connection(host: String = "db.internal", port: Int? = nil, _ configure: (inout SavedConnection.SSH) -> Void) -> SavedConnection {
        var connection = SavedConnection(engine: "postgres")
        connection.host = host
        connection.port = port
        connection.ssh.enabled = true
        configure(&connection.ssh)
        return connection
    }

    @Test func forwardsToAnAlias() {
        let arguments = connection { $0.host = "prod" }.tunnelArguments(localPort: 50000, defaultPort: 5432)

        #expect(arguments == ["-N", "-L", "127.0.0.1:50000:db.internal:5432"] + options + ["--", "prod"])
    }

    @Test func passesPortUserKeyAndJumpHost() {
        let arguments = connection(port: 6432) {
            $0.host = "bastion.example.com"
            $0.port = 2222
            $0.user = "deploy"
            $0.auth = .key
            $0.keyFile = "/Users/me/.ssh/id_ed25519"
            $0.jumpHost = "jump"
        }.tunnelArguments(localPort: 50001, defaultPort: 5432)

        #expect(arguments == ["-N", "-L", "127.0.0.1:50001:db.internal:6432"] + options + ["-p", "2222", "-l", "deploy", "-i", "/Users/me/.ssh/id_ed25519", "-J", "jump", "--", "bastion.example.com"])
    }

    @Test func leavesTheKeyFileOutUnlessSigningInWithIt() {
        let arguments = connection {
            $0.host = "prod"
            $0.keyFile = "/Users/me/.ssh/id_ed25519"
        }.tunnelArguments(localPort: 50000, defaultPort: 5432)

        #expect(!arguments.contains("-i"))
    }

    @Test func overridesTheRemoteHostAndPort() {
        let arguments = connection(port: 5432) {
            $0.host = "prod"
            $0.remoteHost = "localhost"
            $0.remotePort = 6543
        }.tunnelArguments(localPort: 50002, defaultPort: 5432)

        #expect(arguments[2] == "127.0.0.1:50002:localhost:6543")
    }

    @Test func bracketsIPv6Destinations() {
        let arguments = connection(host: "fd12:3456::1") { $0.host = "prod" }.tunnelArguments(localPort: 50003, defaultPort: 6379)

        #expect(arguments[2] == "127.0.0.1:50003:[fd12:3456::1]:6379")
    }

    @Test func pointsTheDriverAtTheTunnel() {
        var tunnelled = connection(port: 5432) { $0.host = "prod" }
        tunnelled.tls.mode = .require

        let params = tunnelled.connectParams(password: nil, tunnelPort: 50004)

        #expect(params.host == "127.0.0.1")
        #expect(params.port == 50004)
        #expect(params.tls?.serverName == "db.internal")

        tunnelled.tls.mode = .disable
        #expect(tunnelled.connectParams(password: nil, tunnelPort: 50004).tls?.serverName == nil)
        #expect(tunnelled.connectParams(password: nil).host == "db.internal")
    }
}
