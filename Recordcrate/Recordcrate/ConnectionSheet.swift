import AppKit
import RecordcrateKit
import SwiftUI

struct ConnectionSheet: View {
    private enum Tab {
        case general, ssl, ssh
    }

    private enum Status {
        case testing
        case connected(String)
        case failed(String)
    }

    private static let aliases: [String: [String]] = ["mssql": ["mssql", "ms sql", "sql server", "azure"], "mongodb": ["mongo", "atlas"]]

    let isNew: Bool

    @Environment(Workspace.self) private var workspace
    @Environment(\.dismiss) private var dismiss
    @State private var draft: SavedConnection
    @State private var password: String
    @State private var sshPassword: String
    @State private var secrets: [String: String] = [:]
    @State private var url: String
    @State private var tab = Tab.general
    @State private var status: Status?
    @State private var search = ""
    @FocusState private var isEditingURL: Bool

    init(editing: Editing) {
        isNew = editing.isNew
        _draft = State(initialValue: editing.connection)
        _password = State(initialValue: Keychain.password(for: editing.connection.id) ?? "")
        _sshPassword = State(initialValue: Keychain.password(for: editing.connection.id, ssh: true) ?? "")
        _url = State(initialValue: editing.connection.url)
    }

    private var engine: Engine? {
        workspace.engine(draft.engine)
    }

    private var connection: SavedConnection {
        var connection = draft
        switch engine?.connection {
        case .file:
            (connection.host, connection.port, connection.user, connection.database) = ("", nil, "", "")
            connection.ssh.enabled = false
        case .fields:
            (connection.host, connection.port, connection.user, connection.path) = ("", nil, "", "")
            connection.ssh.enabled = false
        default:
            connection.path = ""
        }
        let texts = Set(engine?.fields.filter { $0.kind == .text }.map(\.id) ?? [])
        connection.fields = connection.fields.filter { texts.contains($0.key) && !$0.value.isEmpty }
        return connection
    }

    private var isComplete: Bool {
        (engine?.fields ?? []).filter(\.required).allSatisfy { field in
            (field.kind == .secret ? secrets[field.id] : field.id == "database" ? draft.database : draft.fields[field.id])?.isEmpty == false
        }
    }

    var body: some View {
        VStack(spacing: 0) {
            Text(isNew ? "New Connection" : "Edit Connection")
                .font(.title3.weight(.semibold))
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(16)

            Divider()

            HStack(spacing: 0) {
                engineList
                    .frame(width: 240)
                Divider()
                details
            }

            Divider()

            HStack {
                Button("Test Connection") { Task { await test() } }
                    .disabled(!isComplete)
                statusView
                Spacer()
                Button("Cancel") { dismiss() }
                    .keyboardShortcut(.cancelAction)
                Button(isNew ? "Connect" : "Save", action: save)
                    .keyboardShortcut(.defaultAction)
                    .disabled(draft.name.isEmpty || !isComplete)
            }
            .padding(16)
        }
        .frame(width: 960, height: 600)
        .onAppear { secrets = workspace.secrets(of: draft) }
        .onChange(of: draft) {
            if !isEditingURL { url = draft.url }
        }
        .onChange(of: isEditingURL) {
            if !isEditingURL { url = draft.url }
        }
        .onChange(of: url) {
            let pasted: String = ConnectionURL.lastURL(in: url)
            if pasted != url {
                url = pasted
                return
            }
            guard isEditingURL, let parsed = ConnectionURL(url, engine: draft.engine), isNew || parsed.engine == draft.engine else { return }
            draft.apply(parsed)
            if let parsedPassword = parsed.password { password = parsedPassword }
        }
        .onChange(of: draft.engine) {
            status = nil
            if engine?.connection != .network || engine?.tls == false && tab == .ssl { tab = .general }
        }
    }

    private var engineList: some View {
        VStack(spacing: 8) {
            TextField("Search", text: $search, prompt: Text("Search"))
                .labelsHidden()
                .textFieldStyle(.roundedBorder)
                .padding([.horizontal, .top], 10)

            List(workspace.engines.filter(matches), selection: Binding { draft.engine } set: { if let id = $0 { select(id) } }) { engine in
                Label {
                    Text(engine.name)
                } icon: {
                    EngineIcon(engine: engine.id)
                        .frame(width: 18, height: 18)
                }
                .frame(height: 24)
                .foregroundStyle(isNew ? .primary : .secondary)
            }
            .listStyle(.sidebar)
            .scrollContentBackground(.hidden)
        }
        .disabled(!isNew)
        .background(.black.opacity(0.1))
    }

    private func matches(_ engine: Engine) -> Bool {
        let aliases = Self.aliases[engine.id] ?? []
        return search.isEmpty || engine.name.localizedCaseInsensitiveContains(search) || aliases.contains { $0.localizedCaseInsensitiveContains(search) }
    }

    private var details: some View {
        VStack(spacing: 0) {
            HStack(spacing: 8) {
                EngineIcon(engine: draft.engine)
                    .frame(width: 20, height: 20)
                Text(engine?.name ?? draft.engine)
                    .fontWeight(.semibold)
                Spacer()
                if engine?.connection == .network {
                    Picker("Section", selection: $tab) {
                        Text("General").tag(Tab.general)
                        if engine?.tls == true { Text("SSL").tag(Tab.ssl) }
                        Text("SSH").tag(Tab.ssh)
                    }
                    .pickerStyle(.segmented)
                    .labelsHidden()
                    .fixedSize()
                }
            }
            .frame(height: 22)
            .padding(.horizontal, 20)
            .padding(.vertical, 12)

            Form {
                switch tab {
                case .general: general
                case .ssl: ssl
                case .ssh: ssh
                }
            }
            .formStyle(.columns)
            .padding(20)
            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .top)
        }
    }

    @ViewBuilder private var general: some View {
        TextField("Name", text: $draft.name)

        if engine?.connection == .file {
            pathRow("Path", $draft.path)
        } else if let engine, engine.connection == .fields {
            ForEach(engine.fields) { field in
                switch field.kind {
                case .text where field.id == "database":
                    database
                case .text:
                    TextField(field.label, text: $draft.fields[field.id].orEmpty, prompt: field.placeholder.map { Text($0) })
                case .secret:
                    SecureField(field.label, text: $secrets[field.id].orEmpty, prompt: field.placeholder.map { Text($0) })
                }
            }
        } else {
            LabeledContent("Host") {
                HStack {
                    TextField("Host", text: $draft.host, prompt: Text("localhost"))
                        .labelsHidden()
                    Text("Port")
                    TextField("Port", value: $draft.port, format: .number.grouping(.never), prompt: Text(engine?.defaultPort.map(String.init) ?? ""))
                        .labelsHidden()
                        .accessibilityLabel("Port")
                        .frame(width: 64)
                }
            }

            TextField("User", text: $draft.user)

            LabeledContent("Password") {
                HStack {
                    SecureField("Password", text: $password)
                        .labelsHidden()
                    Picker("Password", selection: $draft.passwordPolicy) {
                        Text("Save in Keychain").tag(SavedConnection.PasswordPolicy.keychain)
                        Text("Ask every time").tag(SavedConnection.PasswordPolicy.ask)
                    }
                    .labelsHidden()
                    .fixedSize()
                }
            }

            database
        }

        if engine?.connection != .fields {
            LabeledContent("URL") {
                captioned("Paste a connection URL to fill in everything above.") {
                    TextField("URL", text: $url)
                        .font(.body.monospaced())
                        .focused($isEditingURL)
                }
            }
        }

        Picker("Safe mode", selection: $draft.safeMode) {
            ForEach(SavedConnection.SafeMode.allCases, id: \.self) { Text($0.title) }
        }
        .fixedSize()
    }

    private var database: some View {
        LabeledContent("Database") {
            captioned("Opens on this database. The sidebar switches to any other one.") {
                TextField("Database", text: $draft.database)
            }
        }
    }

    @ViewBuilder private var ssl: some View {
        Picker("Mode", selection: $draft.tls.mode) {
            ForEach(TLSMode.allCases, id: \.self) { Text($0.title) }
        }
        .fixedSize()
        pathRow("CA file", $draft.tls.caFile.orEmpty)
        pathRow("Client certificate", $draft.tls.certFile.orEmpty)
        pathRow("Client key", $draft.tls.keyFile.orEmpty)
    }

    @ViewBuilder private var ssh: some View {
        Toggle("Connect through an SSH tunnel", isOn: $draft.ssh.enabled)

        Group {
            LabeledContent("SSH host") {
                captioned("A hostname, or an alias from ~/.ssh/config.") {
                    HStack {
                        TextField("SSH host", text: $draft.ssh.host)
                            .labelsHidden()
                        Text("Port")
                        TextField("Port", value: $draft.ssh.port, format: .number.grouping(.never))
                            .labelsHidden()
                            .accessibilityLabel("SSH port")
                            .frame(width: 64)
                    }
                }
            }

            TextField("User", text: $draft.ssh.user)

            Picker("Sign in with", selection: $draft.ssh.auth) {
                Text("ssh-agent").tag(SavedConnection.SSH.Auth.agent)
                Text("Key file").tag(SavedConnection.SSH.Auth.key)
                Text("Password").tag(SavedConnection.SSH.Auth.password)
            }
            .pickerStyle(.segmented)
            .fixedSize()

            switch draft.ssh.auth {
            case .agent:
                EmptyView()
            case .key:
                pathRow("Key file", $draft.ssh.keyFile, from: .homeDirectory.appending(path: ".ssh"))
            case .password:
                LabeledContent("Password") {
                    HStack {
                        SecureField("SSH password", text: $sshPassword)
                            .labelsHidden()
                        Picker("SSH password", selection: $draft.ssh.passwordPolicy) {
                            Text("Save in Keychain").tag(SavedConnection.PasswordPolicy.keychain)
                            Text("Ask every time").tag(SavedConnection.PasswordPolicy.ask)
                        }
                        .labelsHidden()
                        .fixedSize()
                    }
                }
            }

            TextField("Jump host", text: $draft.ssh.jumpHost, prompt: Text("From ~/.ssh/config"))

            LabeledContent("Database host") {
                captioned("As seen from the SSH server. Leave empty to use the General tab's host and port.") {
                    HStack {
                        TextField("Database host", text: $draft.ssh.remoteHost, prompt: Text(draft.host.isEmpty ? "localhost" : draft.host))
                            .labelsHidden()
                        Text("Port")
                        TextField("Port", value: $draft.ssh.remotePort, format: .number.grouping(.never), prompt: Text((draft.port ?? engine?.defaultPort).map(String.init) ?? ""))
                            .labelsHidden()
                            .accessibilityLabel("Database port")
                            .frame(width: 64)
                    }
                }
            }
        }
        .disabled(!draft.ssh.enabled)

        Label("Recordcrate runs your Mac's own ssh, so ~/.ssh/config, agents like 1Password or Secretive, passphrase keys and 2FA prompts work the same as in Terminal.", systemImage: "info.circle")
            .font(.callout)
            .foregroundStyle(.secondary)
            .fixedSize(horizontal: false, vertical: true)
            .padding(.top, 8)
    }

    @ViewBuilder private var statusView: some View {
        switch status {
        case .testing:
            ProgressView().controlSize(.small)
        case .connected(let text):
            HStack(spacing: 6) {
                Circle().fill(.green).frame(width: 8, height: 8)
                Text(text)
            }
        case .failed(let message):
            Text(message)
                .foregroundStyle(.red)
                .lineLimit(2)
                .help(message)
        case nil:
            EmptyView()
        }
    }

    private func captioned(_ caption: String, @ViewBuilder field: () -> some View) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            field().labelsHidden()
            Text(caption)
                .font(.caption)
                .foregroundStyle(.secondary)
        }
    }

    private func pathRow(_ title: String, _ path: Binding<String>, from directory: URL? = nil) -> some View {
        LabeledContent(title) {
            HStack {
                TextField(title, text: path)
                    .labelsHidden()
                Button("Choose…") {
                    let panel = NSOpenPanel()
                    panel.directoryURL = directory
                    if panel.runModal() == .OK, let url = panel.url { path.wrappedValue = url.path }
                }
            }
        }
    }

    private func select(_ id: String) {
        guard let next = workspace.engine(id) else { return }
        if let port = draft.port, port == engine?.defaultPort { draft.port = next.defaultPort }
        draft.engine = id
        draft.tls.mode = SavedConnection(engine: id).tls.mode
        for field in next.fields where field.kind == .text && draft.fields[field.id] == nil {
            draft.fields[field.id] = field.default
        }
    }

    private func test() async {
        status = .testing
        do {
            let (server, duration) = try await workspace.test(connection, password: password, sshPassword: draft.ssh.auth == .password ? sshPassword : "", secrets: secrets)
            status = .connected("Connected · \(server) · \(duration.formatted(.units(allowed: [.milliseconds])))")
        } catch {
            status = .failed(error.localizedDescription)
        }
    }

    private func save() {
        do {
            try workspace.save(connection, password: engine?.connection == .network ? password : "", sshPassword: sshPassword, secrets: secrets)
            dismiss()
            if isNew { workspace.open(draft.id, password: password.isEmpty ? nil : password) }
        } catch {
            status = .failed(error.localizedDescription)
        }
    }
}

private extension SavedConnection.SafeMode {
    var title: String {
        switch self {
        case .off: "Off"
        case .confirmWrites: "Confirm writes"
        case .readOnly: "Read-only"
        }
    }
}

private extension TLSMode {
    var title: String {
        switch self {
        case .disable: "Disable"
        case .prefer: "Prefer"
        case .require: "Require"
        case .verifyCA: "Verify CA"
        case .verifyFull: "Verify Full"
        }
    }
}

private extension Binding<String?> {
    var orEmpty: Binding<String> {
        Binding<String> { wrappedValue ?? "" } set: { wrappedValue = $0.isEmpty ? nil : $0 }
    }
}
