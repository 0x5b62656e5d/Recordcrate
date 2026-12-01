import AppKit
import RecordcrateKit
import SwiftUI

struct ConnectionSheet: View {
    private struct Draft: Equatable {
        var connection: SavedConnection
        var password = ""
        var sshPassword = ""
        var secrets: [String: String] = [:]
    }

    private enum Status {
        case testing
        case connected(String)
        case failed(String)
    }

    @Environment(Workspace.self) private var workspace
    @Environment(\.dismiss) private var dismiss
    @State private var drafts: [UUID: Draft] = [:]
    @State private var originals: [UUID: Draft] = [:]
    @State private var added: [UUID] = []
    @State private var stale: Set<UUID> = []
    @State private var selection: UUID?
    @State private var search = ""
    @State private var status: Status?
    @State private var isAdding = false
    @State private var isDiscarding = false

    private var rows: [UUID] {
        workspace.connections.map(\.id) + added.filter(isNew)
    }

    private var dirty: [Draft] {
        rows.filter(isDirty).compactMap { drafts[$0] }
    }

    private var selected: Draft? {
        selection.flatMap { drafts[$0] }
    }

    var body: some View {
        let isNewSelected = selection.map(isNew) == true
        let canSave = dirty.allSatisfy(isReady)

        VStack(spacing: 0) {
            Text("Connections")
                .font(.title3.weight(.semibold))
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(16)

            Divider()

            HStack(spacing: 0) {
                list
                    .frame(width: 220)
                Divider()
                if let selection, let draft = Binding($drafts[selection]) {
                    ConnectionForm(draft: draft.connection, password: draft.password, sshPassword: draft.sshPassword, secrets: draft.secrets, isNew: isNewSelected)
                        .id(selection)
                } else {
                    ContentUnavailableView("No Connection", systemImage: "cylinder", description: Text("Add one with +."))
                }
            }

            Divider()

            HStack {
                Button("Test Connection") { Task { await test() } }
                    .disabled(selected.map(isComplete) != true)
                statusView
                Spacer()
                Button("Cancel") { if dirty.isEmpty { dismiss() } else { isDiscarding = true } }
                    .keyboardShortcut(.cancelAction)
                    .confirmationDialog("Discard unsaved changes?", isPresented: $isDiscarding) {
                        Button("Discard Changes", role: .destructive) { dismiss() }
                    }
                Button("Save") { _ = save() }
                    .keyboardShortcut("s")
                    .disabled(!canSave || dirty.isEmpty)
                Button("OK", action: finish)
                    .keyboardShortcut(.defaultAction)
                    .disabled(!canSave)
            }
            .padding(16)
        }
        .frame(width: 960, height: 600)
        .onChange(of: workspace.editing, initial: true) {
            guard let editing = workspace.editing else { return }
            if let id = editing.connection { select(id) } else { add(workspace.engines.first { $0.connection == .network }?.id ?? "postgres") }
        }
        .onChange(of: rows) { old, new in
            guard let selection, !new.contains(selection) else { return }
            let index = min(old.firstIndex(of: selection) ?? 0, new.count - 1)
            if new.indices.contains(index) { select(new[index]) } else { self.selection = nil }
        }
        .onDisappear {
            for id in stale { workspace.reconnect(id, password: drafts[id]?.password) }
        }
        .onChange(of: selection) { status = nil }
        .onChange(of: selected?.connection.engine) { status = nil }
    }

    private var list: some View {
        VStack(spacing: 0) {
            TextField("Search", text: $search, prompt: Text("Search"))
                .labelsHidden()
                .textFieldStyle(.roundedBorder)
                .padding(10)

            ScrollViewReader { proxy in
                List(rows.filter(matches), id: \.self, selection: Binding { selection } set: { if let id = $0 { select(id) } }) { id in
                    row(id)
                }
                .listStyle(.sidebar)
                .scrollContentBackground(.hidden)
                .onChange(of: selection, initial: true) { if let selection { Task { proxy.scrollTo(selection) } } }
            }

            Divider()

            HStack(spacing: 10) {
                Button("Add Connection", systemImage: "plus") { isAdding = true }
                    .popover(isPresented: $isAdding, arrowEdge: .bottom) {
                        EngineList(pick: add)
                            .frame(width: 260, height: 380)
                    }
                Button("Remove Connection", systemImage: "minus", action: remove)
                    .disabled(selection == nil)
                Spacer()
            }
            .labelStyle(.iconOnly)
            .buttonStyle(.borderless)
            .padding(.horizontal, 12)
            .frame(height: 30)
        }
        .background(.black.opacity(0.1))
        .confirmsDeletion(in: workspace)
    }

    @ViewBuilder private func row(_ id: UUID) -> some View {
        if let connection = current(id) {
            let engine = workspace.engine(connection.engine)?.name ?? connection.engine

            HStack(spacing: 8) {
                EngineIcon(engine: connection.engine)
                    .frame(width: 18, height: 18)
                VStack(alignment: .leading, spacing: 1) {
                    HStack(spacing: 5) {
                        Text(connection.name.isEmpty ? "New \(engine) Connection" : connection.name)
                            .lineLimit(1)
                        if workspace.databases[id] != nil {
                            Circle()
                                .fill(.green)
                                .frame(width: 6, height: 6)
                                .help("Connected")
                        }
                    }
                    Text(engine)
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
                Spacer(minLength: 0)
                if let draft = drafts[id], isDirty(id) {
                    if isReady(draft) {
                        Circle()
                            .fill(.secondary)
                            .frame(width: 6, height: 6)
                            .help("Unsaved changes")
                    } else {
                        Image(systemName: "exclamationmark.triangle.fill")
                            .foregroundStyle(.yellow)
                            .help("Needs a name and every required field before it can be saved")
                    }
                }
            }
            .padding(.vertical, 2)
        }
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

    private func current(_ id: UUID) -> SavedConnection? {
        drafts[id]?.connection ?? workspace.connection(id)
    }

    private func matches(_ id: UUID) -> Bool {
        guard !search.isEmpty, let connection = current(id) else { return true }
        return connection.name.localizedCaseInsensitiveContains(search) || (workspace.engine(connection.engine)?.name ?? connection.engine).localizedCaseInsensitiveContains(search)
    }

    private func isNew(_ id: UUID) -> Bool {
        workspace.connection(id) == nil
    }

    private func isDirty(_ id: UUID) -> Bool {
        drafts[id] != nil && drafts[id] != originals[id]
    }

    private func isComplete(_ draft: Draft) -> Bool {
        (workspace.engine(draft.connection.engine)?.fields ?? []).filter(\.required).allSatisfy { field in
            (field.kind == .secret ? draft.secrets[field.id] : field.id == "database" ? draft.connection.database : draft.connection.fields[field.id])?.isEmpty == false
        }
    }

    private func isReady(_ draft: Draft) -> Bool {
        !draft.connection.name.isEmpty && isComplete(draft)
    }

    private func saved(_ draft: Draft) -> SavedConnection {
        var connection = draft.connection
        let engine = workspace.engine(connection.engine)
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

    private func select(_ id: UUID) {
        if drafts[id] == nil, let connection = workspace.connection(id) {
            let draft = Draft(connection: connection, password: Keychain.password(for: id) ?? "", sshPassword: Keychain.password(for: id, ssh: true) ?? "", secrets: workspace.secrets(of: connection))
            drafts[id] = draft
            originals[id] = draft
        }
        selection = id
    }

    private func add(_ engine: String) {
        var connection = SavedConnection(engine: engine)
        if let next = workspace.engine(engine) { connection.adopt(next, from: nil) }
        drafts[connection.id] = Draft(connection: connection)
        added.append(connection.id)
        selection = connection.id
        isAdding = false
    }

    private func remove() {
        guard let selection else { return }
        if isNew(selection) {
            added.removeAll { $0 == selection }
        } else {
            workspace.deleting = workspace.connection(selection)
        }
    }

    private func test() async {
        guard let id = selection, let draft = drafts[id] else { return }
        status = .testing
        let result: Status
        do {
            let (server, duration) = try await workspace.test(saved(draft), password: draft.password, sshPassword: draft.connection.ssh.auth == .password ? draft.sshPassword : "", secrets: draft.secrets)
            result = .connected("Connected · \(server) · \(duration.formatted(.units(allowed: [.milliseconds])))")
        } catch {
            result = .failed(error.localizedDescription)
        }
        if selection == id { status = result }
    }

    private func save() -> Bool {
        do {
            for draft in dirty {
                let isNetwork = workspace.engine(draft.connection.engine)?.connection == .network
                try workspace.save(saved(draft), password: isNetwork ? draft.password : "", sshPassword: draft.sshPassword, secrets: draft.secrets)
                let id = draft.connection.id
                var renamed = originals[id]
                renamed?.connection.name = draft.connection.name
                if renamed != draft, workspace.isOpen(id) { stale.insert(id) }
                originals[id] = draft
            }
            return true
        } catch {
            status = .failed(error.localizedDescription)
            return false
        }
    }

    private func finish() {
        guard save() else { return }
        dismiss()
        guard let id = selection, added.contains(id), let draft = drafts[id], !workspace.isOpen(id) else { return }
        workspace.open(id, password: draft.password.isEmpty ? nil : draft.password)
    }
}

private struct EngineList: View {
    private static let aliases: [String: [String]] = [
        "mssql": ["mssql", "ms sql", "sql server", "azure"], "mongodb": ["mongo", "atlas"], "elasticsearch": ["elastic", "es", "kibana"], "opensearch": ["aws", "amazon opensearch"],
    ]

    let pick: (String) -> Void

    @Environment(Workspace.self) private var workspace
    @State private var search = ""

    var body: some View {
        let groups = Engine.grouped(workspace.engines.filter(matches))

        VStack(spacing: 8) {
            TextField("Search", text: $search, prompt: Text("Search"))
                .labelsHidden()
                .textFieldStyle(.roundedBorder)
                .padding([.horizontal, .top], 10)
                .onSubmit { if let engine = groups.first?.engines.first { pick(engine.id) } }

            List(selection: Binding<String?> { nil } set: { if let id = $0 { pick(id) } }) {
                ForEach(groups, id: \.category) { group in
                    Section(group.category.title) {
                        ForEach(group.engines) { engine in
                            Label {
                                Text(engine.name)
                            } icon: {
                                EngineIcon(engine: engine.id)
                                    .frame(width: 18, height: 18)
                            }
                            .frame(height: 24)
                        }
                    }
                }
            }
            .listStyle(.sidebar)
            .scrollContentBackground(.hidden)
        }
    }

    private func matches(_ engine: Engine) -> Bool {
        let aliases = Self.aliases[engine.id] ?? []
        return search.isEmpty || engine.name.localizedCaseInsensitiveContains(search) || aliases.contains { $0.localizedCaseInsensitiveContains(search) }
    }
}

private struct ConnectionForm: View {
    private enum Tab {
        case general, ssl, ssh
    }

    @Binding var draft: SavedConnection
    @Binding var password: String
    @Binding var sshPassword: String
    @Binding var secrets: [String: String]
    let isNew: Bool

    @Environment(Workspace.self) private var workspace
    @State private var url: String
    @State private var tab = Tab.general
    @FocusState private var isEditingURL: Bool

    init(draft: Binding<SavedConnection>, password: Binding<String>, sshPassword: Binding<String>, secrets: Binding<[String: String]>, isNew: Bool) {
        _draft = draft
        _password = password
        _sshPassword = sshPassword
        _secrets = secrets
        self.isNew = isNew
        _url = State(initialValue: draft.wrappedValue.url)
    }

    private var engine: Engine? {
        workspace.engine(draft.engine)
    }

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 8) {
                EngineIcon(engine: draft.engine)
                    .frame(width: 20, height: 20)
                if isNew {
                    Picker("Engine", selection: Binding { draft.engine } set: { change($0) }) {
                        ForEach(Engine.grouped(workspace.engines), id: \.category) { group in
                            Section(group.category.title) {
                                ForEach(group.engines) { Text($0.name).tag($0.id) }
                            }
                        }
                    }
                    .labelsHidden()
                    .fixedSize()
                } else {
                    Text(engine?.name ?? draft.engine)
                        .fontWeight(.semibold)
                }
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
            if engine?.connection != .network || engine?.tls == false && tab == .ssl { tab = .general }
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

    private func change(_ id: String) {
        guard let next = workspace.engine(id) else { return }
        draft.adopt(next, from: engine)
    }
}

private extension SavedConnection {
    mutating func adopt(_ next: Engine, from previous: Engine?) {
        if let port, port == previous?.defaultPort { self.port = next.defaultPort }
        engine = next.id
        tls.mode = SavedConnection(engine: next.id).tls.mode
        for field in next.fields where field.kind == .text && fields[field.id] == nil {
            fields[field.id] = field.default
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
