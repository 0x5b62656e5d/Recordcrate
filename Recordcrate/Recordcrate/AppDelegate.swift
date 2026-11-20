import RecordcrateKit
import SwiftUI
import Truss
import os

final class AppDelegate: NSObject, NSApplicationDelegate {
    let updater = Updater(repo: "0x5b62656e5d/Recordcrate")
    let driverStatus = DriverStatus()
    let workspace = Workspace()

    lazy var settingsWindow = SettingsWindow(panes: [
        SettingsPane("General", systemImage: "gearshape.fill") {
            SettingsDataSection()
        },
        .about(updater: updater),
    ])

    private let logger = Logger(subsystem: Bundle.main.bundleIdentifier ?? "Recordcrate", category: "drivers")
    private var driver: DriverProcess?

    func applicationDidFinishLaunching(_ notification: Notification) {
        updater.start()
        Task { await workspace.start() }
        Task { await startDriver() }
    }

    private func startDriver() async {
        do {
            let driver = try DriverProcess(executable: Bundle.main.bundleURL.appending(path: "Contents/Helpers/recordcrate-drivers"))
            self.driver = driver
            let ping: Ping = try await driver.request("ping")
            logger.info("Driver helper \(ping.name, privacy: .public) \(ping.version, privacy: .public) answered ping")
            driverStatus.text = "Driver helper \(ping.version) ready"
        } catch {
            logger.error("Driver helper failed: \(error.localizedDescription, privacy: .public)")
            driverStatus.text = error.localizedDescription
        }
    }
}

private struct Ping: Decodable {
    let name: String
    let version: String
}
