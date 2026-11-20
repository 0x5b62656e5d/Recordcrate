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

    var body: some View {
        VStack(spacing: 16) {
            HStack(spacing: 12) {
                EngineIcon(engine: draft.engine)
                    .frame(width: 28, height: 28)
                VStack(alignment: .leading, spacing: 2) {
                    Text(isNew ? "New Connection" : "Edit Connection")
                        .font(.headline)
                    Text("\(draft.name.isEmpty ? "Untitled" : draft.name) · \(engine?.name ?? draft.engine)")
                        .foregroundStyle(.secondary)
                }
                Spacer()
            }

            Picker("Section", selection: $tab) {
                Text("General").tag(Tab.general)
                Text("SSL").tag(Tab.ssl)
            }
            .pickerStyle(.segmented)
            .labelsHidden()
            .fixedSize()

            Form {
                switch tab {
                case .general: general
                case .ssl: ssl
                }
            }
            .formStyle(.columns)
            .frame(maxWidth: .infinity, minHeight: 260, alignment: .top)

            HStack {
                Button("Test Connection") { Task { await test() } }
                statusView
                Spacer()
                Button("Cancel") { dismiss() }
                    .keyboardShortcut(.cancelAction)
                Button("Save", action: save)
                    .keyboardShortcut(.defaultAction)
                    .disabled(draft.name.isEmpty)
            }
        }
        .padding(20)
        .frame(width: 560)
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
    }

    @ViewBuilder private var general: some View {
        TextField("Name", text: $draft.name)

        if isNew {
            Picker("Engine", selection: Binding { draft.engine } set: {
                draft.engine = $0
                draft.tls.mode = SavedConnection(engine: $0).tls.mode
            }) {
                ForEach(workspace.engines) { Text($0.name).tag($0.id) }
            }
            .fixedSize()
        }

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
            captioned("Paste a URL to fill the fields above. Editing the fields updates it.") {
                TextField("URL", text: $url)
                    .focused($isEditingURL)
            }
        }

        Picker("Safe mode", selection: $draft.safeMode) {
            ForEach(SavedConnection.SafeMode.allCases, id: \.self) { Text($0.title) }
        }
        .fixedSize()
    }

    @ViewBuilder private var ssl: some View {
        Group {
            Picker("Mode", selection: $draft.tls.mode) {
                ForEach(TLSMode.allCases, id: \.self) { Text($0.title) }
            }
            .fixedSize()
            pathRow("CA file", $draft.tls.caFile.orEmpty)
            pathRow("Client certificate", $draft.tls.certFile.orEmpty)
            pathRow("Client key", $draft.tls.keyFile.orEmpty)
        }
        .disabled(engine?.tls == false)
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

    private func test() async {
        status = .testing
        do {
            let (server, duration) = try await workspace.test(draft, password: password)
            status = .connected("Connected · \(server) · \(duration.formatted(.units(allowed: [.milliseconds])))")
        } catch {
            status = .failed(error.localizedDescription)
        }
    }

    private func save() {
        do {
            try workspace.save(draft, password: password)
            dismiss()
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
