import AppKit
import RecordcrateKit
import SwiftUI

struct ConnectionSheet: View {
    private enum Tab {
        case general, ssl
    }

    private enum Status {
        case testing
        case connected(String)
        case failed(String)
    }

    let isNew: Bool

    @Environment(Workspace.self) private var workspace
    @Environment(\.dismiss) private var dismiss
    @State private var draft: SavedConnection
    @State private var password: String
    @State private var url: String
    @State private var tab = Tab.general
    @State private var status: Status?
    @State private var search = ""
    @FocusState private var isEditingURL: Bool

    init(editing: Editing) {
        isNew = editing.isNew
        _draft = State(initialValue: editing.connection)
        _password = State(initialValue: Keychain.password(for: editing.connection.id) ?? "")
        _url = State(initialValue: editing.connection.url)
    }

    private var engine: Engine? {
        workspace.engine(draft.engine)
    }

    private var connection: SavedConnection {
        var connection = draft
        if engine?.connection == .file {
            (connection.host, connection.port, connection.user, connection.database) = ("", nil, "", "")
        } else {
            connection.path = ""
        }
        return connection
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
                statusView
                Spacer()
                Button("Cancel") { dismiss() }
                    .keyboardShortcut(.cancelAction)
                Button(isNew ? "Connect" : "Save", action: save)
                    .keyboardShortcut(.defaultAction)
                    .disabled(draft.name.isEmpty)
            }
            .padding(16)
        }
        .frame(width: 960, height: 600)
        .onChange(of: draft) {
            if !isEditingURL { url = draft.url }
        }
        .onChange(of: isEditingURL) {
            if !isEditingURL { url = draft.url }
        }
        .onChange(of: url) {
            guard isEditingURL, let parsed = ConnectionURL(url), isNew || parsed.engine == draft.engine else { return }
            draft.apply(parsed)
            if let parsedPassword = parsed.password { password = parsedPassword }
        }
        .onChange(of: draft.engine) {
            status = nil
            if engine?.tls == false { tab = .general }
        }
    }

    private var engineList: some View {
        VStack(spacing: 8) {
            TextField("Search", text: $search, prompt: Text("Search"))
                .labelsHidden()
                .textFieldStyle(.roundedBorder)
                .padding([.horizontal, .top], 10)

            List(workspace.engines.filter { search.isEmpty || $0.name.localizedCaseInsensitiveContains(search) }, selection: Binding { draft.engine } set: { if let id = $0 { select(id) } }) { engine in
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

    private var details: some View {
        VStack(spacing: 0) {
            HStack(spacing: 8) {
                EngineIcon(engine: draft.engine)
                    .frame(width: 20, height: 20)
                Text(engine?.name ?? draft.engine)
                    .fontWeight(.semibold)
                Spacer()
                Picker("Section", selection: $tab) {
                    Text("General").tag(Tab.general)
                    Text("SSL").tag(Tab.ssl)
                }
                .pickerStyle(.segmented)
                .labelsHidden()
                .fixedSize()
                .disabled(engine?.tls == false)
            }
            .padding(.horizontal, 20)
            .padding(.vertical, 12)

            Form {
                switch tab {
                case .general: general
                case .ssl: ssl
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

            LabeledContent("Database") {
                captioned("Opens on this database. The sidebar switches to any other one.") {
                    TextField("Database", text: $draft.database)
                }
            }
        }

        LabeledContent("URL") {
            captioned("Paste a connection URL to fill in everything above.") {
                TextField("URL", text: $url)
                    .font(.body.monospaced())
                    .focused($isEditingURL)
            }
        }

        Picker("Safe mode", selection: $draft.safeMode) {
            ForEach(SavedConnection.SafeMode.allCases, id: \.self) { Text($0.title) }
        }
        .fixedSize()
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

    private func pathRow(_ title: String, _ path: Binding<String>) -> some View {
        LabeledContent(title) {
            HStack {
                TextField(title, text: path)
                    .labelsHidden()
                Button("Choose…") {
                    let panel = NSOpenPanel()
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
    }

    private func test() async {
        status = .testing
        do {
            let (server, duration) = try await workspace.test(connection, password: password, sshPassword: "")
            status = .connected("Connected · \(server) · \(duration.formatted(.units(allowed: [.milliseconds])))")
        } catch {
            status = .failed(error.localizedDescription)
        }
    }

    private func save() {
        do {
            try workspace.save(connection, password: engine?.connection == .file ? "" : password)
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
