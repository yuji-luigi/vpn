import AppKit

private struct VPNStatus: Decodable, Sendable {
    let state: String
    var profile: String? = nil
    var vpn_ip: String? = nil
}

private struct Snapshot: Sendable {
    let status: VPNStatus
    let profiles: [String]?
    var message: String? = nil
}

private enum CLI {
    static let executable = Bundle.main.bundleURL.appendingPathComponent("Contents/MacOS/vpn")
    static let installedCLI = FileManager.default.homeDirectoryForCurrentUser
        .appendingPathComponent(".local/bin/vpn")

    static var canInstall: Bool {
        // Finder-launched apps don't necessarily inherit the shell's Homebrew PATH.
        let paths = [installedCLI.path, "/opt/homebrew/bin/vpn", "/usr/local/bin/vpn"]
        return !paths.contains { FileManager.default.isExecutableFile(atPath: $0) }
    }

    static func install() throws {
        let files = FileManager.default
        try files.createDirectory(at: installedCLI.deletingLastPathComponent(), withIntermediateDirectories: true)
        // copyItem fails if the destination already exists, including a symlink.
        try files.copyItem(at: executable, to: installedCLI)
    }

    struct Failure: LocalizedError {
        let message: String
        var errorDescription: String? { message }
    }

    static func run(_ args: [String]) throws -> Data {
        let process = Process()
        process.executableURL = executable
        process.arguments = args
        process.standardInput = FileHandle.nullDevice
        let output = Pipe()
        process.standardOutput = output
        process.standardError = output
        do {
            try process.run()
        } catch {
            throw Failure(message: "Could not launch the bundled VPN CLI. Reinstall VPN Menu.app.")
        }
        let data = output.fileHandleForReading.readDataToEndOfFile()
        process.waitUntilExit()
        guard process.terminationStatus == 0 else {
            let text = String(decoding: data, as: UTF8.self)
            let error = text.split(separator: "\n").last(where: { $0.hasPrefix("vpn: ") })
            throw Failure(message: error.map { String($0.dropFirst(5)) } ?? "VPN command failed.")
        }
        return data
    }

    static func snapshot() -> Snapshot {
        let profiles = try? JSONDecoder().decode([String].self, from: run(["profiles"]))
        do {
            let state = try JSONDecoder().decode(VPNStatus.self, from: run(["status", "--json"]))
            return Snapshot(status: state, profiles: profiles)
        } catch {
            return Snapshot(status: VPNStatus(state: "unavailable"), profiles: profiles,
                            message: error.localizedDescription)
        }
    }
}

@MainActor
private final class VPNMenu: NSObject, NSApplicationDelegate, NSMenuDelegate {
    private let item = NSStatusBar.system.statusItem(withLength: NSStatusItem.variableLength)
    private let menu = NSMenu()
    private var snapshot = Snapshot(status: VPNStatus(state: "checking"), profiles: nil)
    private var refreshing = false
    private var action: String?
    private var generation = 0
    private var timer: Timer?

    func applicationDidFinishLaunching(_ notification: Notification) {
        menu.delegate = self
        item.menu = menu
        updateIcon()
        refresh()
        let timer = Timer(timeInterval: 3, target: self, selector: #selector(refresh), userInfo: nil, repeats: true)
        RunLoop.main.add(timer, forMode: .common)
        self.timer = timer
    }

    @objc private func refresh() {
        guard !refreshing, action == nil else { return }
        refreshing = true
        let generation = generation
        DispatchQueue.global(qos: .utility).async {
            let next = CLI.snapshot()
            DispatchQueue.main.async {
                self.refreshing = false
                guard self.generation == generation else { self.refresh(); return }
                self.snapshot = next
                self.updateIcon()
            }
        }
    }

    private var label: String {
        if let action { return action }
        switch snapshot.status.state {
        case "connected": return "Connected"
        case "disconnected": return "Disconnected"
        case "busy": return "VPN operation in progress"
        case "transitioning": return "VPN connection changing"
        case "checking": return "Checking VPN status…"
        default: return "VPN status unavailable"
        }
    }

    private func updateIcon() {
        guard let button = item.button else { return }
        button.image = NSImage(systemSymbolName: "lock.shield", accessibilityDescription: "VPN")
        button.image?.isTemplate = true
        button.imagePosition = .imageLeft
        let connected = action == nil && snapshot.status.state == "connected"
        let title = button.image == nil ? "VPN" : ""
        let text = NSMutableAttributedString(string: title)
        if connected {
            text.append(NSAttributedString(string: " ●", attributes: [
                .foregroundColor: NSColor.systemGreen,
                .font: NSFont.systemFont(ofSize: 11),
            ]))
        }
        button.attributedTitle = text
        button.toolTip = "VPN: \(label)"
        button.setAccessibilityLabel("VPN: \(label)")
    }

    func menuNeedsUpdate(_ menu: NSMenu) {
        menu.removeAllItems()
        menu.autoenablesItems = false
        entry(label)
        if action == nil {
            if let name = snapshot.status.profile, name != "?" { entry("Profile: \(name)") }
            if let ip = snapshot.status.vpn_ip, !ip.isEmpty { entry("VPN IP: \(ip)") }
        }
        menu.addItem(.separator())
        if let profiles = snapshot.profiles, !profiles.isEmpty {
            for name in profiles {
                let row = entry(name, selector: #selector(connect(_:)))
                row.representedObject = name
                row.isEnabled = action == nil && snapshot.status.state == "disconnected"
                if snapshot.status.state == "connected", name == snapshot.status.profile { row.state = .on }
            }
        } else {
            entry(snapshot.profiles == nil ? "Could not load VPN profiles" : "No VPN profiles found")
        }
        if action == nil && ["connected", "transitioning"].contains(snapshot.status.state) {
            menu.addItem(.separator())
            entry("Disconnect", selector: #selector(disconnect))
        }
        if let message = snapshot.message { entry("Show status error…", selector: #selector(showStatusError)).toolTip = message }
        menu.addItem(.separator())
        if CLI.canInstall { entry("Install CLI…", selector: #selector(installCLI)).isEnabled = action == nil }
        entry("Quit VPN Menu", selector: #selector(quit)).isEnabled = action == nil
        refresh()
    }

    @discardableResult private func entry(_ title: String, selector: Selector? = nil) -> NSMenuItem {
        let row = NSMenuItem(title: title, action: selector, keyEquivalent: "")
        row.target = self
        row.isEnabled = selector != nil
        menu.addItem(row)
        return row
    }

    @objc private func connect(_ sender: NSMenuItem) {
        guard let profile = sender.representedObject as? String else { return }
        perform(["up", "--gui", "--", profile], label: "Connecting to \(profile)…")
    }

    @objc private func disconnect() { perform(["down"], label: "Disconnecting…") }
    @objc private func quit() { NSApp.terminate(nil) }

    @objc private func installCLI() {
        NSApp.activate(ignoringOtherApps: true)
        let alert = NSAlert()
        alert.messageText = "Install the VPN CLI?"
        alert.informativeText = "Copy the bundled CLI to ~/.local/bin/vpn. No download or administrator password is needed."
        alert.addButton(withTitle: "Install")
        alert.addButton(withTitle: "Cancel")
        guard alert.runModal() == .alertFirstButtonReturn else { return }
        do {
            try CLI.install()
            showAlert("VPN CLI installed", "Run ~/.local/bin/vpn in Terminal, or run vpn if ~/.local/bin is on your PATH.")
        } catch {
            showAlert("Could not install VPN CLI", error.localizedDescription)
        }
    }

    @objc private func showStatusError() {
        if let message = snapshot.message { showAlert("VPN status unavailable", message) }
    }

    private func perform(_ args: [String], label: String) {
        guard action == nil else { return }
        generation += 1
        action = label
        updateIcon()
        DispatchQueue.global(qos: .userInitiated).async {
            let result: (error: String?, warning: String?)
            do {
                let text = String(decoding: try CLI.run(args), as: UTF8.self)
                let warning = text.split(separator: "\n").last(where: { $0.hasPrefix("warning: ") })
                result = (nil, warning.map { String($0.dropFirst(9)) })
            } catch {
                result = (error.localizedDescription, nil)
            }
            DispatchQueue.main.async {
                self.action = nil
                self.snapshot = Snapshot(status: VPNStatus(state: "checking"), profiles: self.snapshot.profiles)
                self.updateIcon()
                self.refresh()
                if let error = result.error, error != "cancelled" {
                    self.showAlert("VPN command failed", error)
                } else if let warning = result.warning {
                    self.showAlert("VPN connected, but the password was not saved", warning)
                }
            }
        }
    }

    private func showAlert(_ title: String, _ message: String) {
        NSApp.activate(ignoringOtherApps: true)
        let alert = NSAlert()
        alert.messageText = title
        alert.informativeText = message
        alert.runModal()
    }
}

@main
private enum VPNMenuApp {
    @MainActor static func main() {
        let app = NSApplication.shared
        app.setActivationPolicy(.accessory)
        let delegate = VPNMenu()
        app.delegate = delegate
        withExtendedLifetime(delegate) { app.run() }
    }
}
