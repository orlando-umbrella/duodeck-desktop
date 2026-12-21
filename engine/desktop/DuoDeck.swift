import AppKit
import Combine
import SwiftUI
import CoreImage.CIFilterBuiltins
import ServiceManagement
import Sparkle

@MainActor
final class SettingsModel: ObservableObject {
    struct Phone: Decodable, Identifiable { let deviceId: String; let deviceName: String; var id: String { deviceId } }
    /// A phone that found this Mac over Bonjour and asked to pair: read `code` out on the phone.
    struct Request: Decodable, Identifiable { let requestId: String; let deviceName: String; let code: String; let expiresIn: Int; var id: String { requestId } }
    /// The signed catalogue's update push (`engine` block), relayed by the engine.
    struct Release: Decodable, Equatable { let latest: String; let minimum: String?; let urgent: Bool? }
    struct Status: Decodable { let devices: [Phone]; let pending: [Request]; let version: String; let accessibility: Bool; let screenRecording: Bool?; let codePairingPaused: Bool?; let release: Release?; let checkNow: Bool?; let starting: Bool?; let accessibilityRestart: Bool?; let activity: Activity? }
    /// What the phones are doing (engine/src/activity.rs).
    struct Activity: Decodable { let idleSeconds: Double; let held: Bool; let pluginInstall: Bool }
    @Published var phones: [Phone] = []
    @Published var requests: [Request] = []
    /// Too many wrong codes were tried from the network: code pairing waits for the person here.
    @Published var paused = false
    /// Called when a request appears that was not there before, so the window can come forward.
    var onNewRequest: (() -> Void)?
    /// A pairing code is minted only while the window is on screen, so a closed window does not fill `security.log`.
    var qrWanted: () -> Bool = { true }
    @Published var qr: NSImage?
    @Published var link: String?
    @Published var copied = false
    @Published var accessibility = false
    @Published var screenRecording = false
    @Published var version = ""
    @Published var error: String?
    /// The engine does not answer yet (it was just started or restarted).
    @Published var starting = true
    private var startBy = Date.distantPast
    /// The engine process last heard from: every engine writes a new secret to control.json.
    private var session: String?
    private var access = AccessibilityRestart(asked: UserDefaults.standard.bool(forKey: "accessibilityStuck"))
    /// The person restarted DuoDeck to turn Accessibility on and it is still off: the entry itself is bad (an older
    /// build's signature, say), so "Fix permissions" removes it before asking again.
    @Published var accessibilityStuck = UserDefaults.standard.bool(forKey: "accessibilityStuck") {
        didSet { UserDefaults.standard.set(accessibilityStuck, forKey: "accessibilityStuck") }
    }
    /// A restart by itself did not turn Accessibility on: ask the person.
    var onNeedsRestart: (() -> Void)?
    @Published var login = false
    /// "Update automatically" (Sparkle's automatic download and install). The app delegate wires it to the updater.
    @Published var autoUpdate = true
    var applyAutoUpdate: (Bool) -> Void = { _ in }
    /// A downloaded update is waiting; `installing` once the person asked for it.
    @Published var updateReady = false
    @Published var installing = false
    var onInstallNow: (() -> Void)?
    static let appVersion = Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String ?? ""
    /// When this release replaced an older one, however it was installed.
    let updatedAt: Date? = {
        let defaults = UserDefaults.standard
        let last = defaults.string(forKey: "lastVersion")
        let version = SettingsModel.appVersion
        guard last != version else { return defaults.object(forKey: "updatedAt") as? Date }
        // Releases before this one did not keep their number, only that they had been set up.
        let updated = last.map { isOlder($0, than: version) } ?? defaults.bool(forKey: "setupDone")
        defaults.set(version, forKey: "lastVersion")
        defaults.set(updated ? Date() : nil, forKey: "updatedAt")
        return updated ? Date() : nil
    }()
    private var activity: Activity?
    /// The last phone input, as far as the engine has told; an engine that is down has none.
    private var lastInput = Date()
    func installMoment(waitingSince: Date, urgent: Bool, windowOpen: Bool) -> InstallMoment {
        // What an engine that stopped answering last said no longer counts.
        let current = error == nil
        return InstallMoment(idle: Date().timeIntervalSince(lastInput), held: current && activity?.held == true,
                             pluginInstall: current && activity?.pluginInstall == true, pairing: current && !requests.isEmpty,
                             windowOpen: windowOpen, waited: Date().timeIntervalSince(waitingSince), urgent: urgent)
    }
    /// Runs after every status poll.
    var onPoll: (() -> Void)?
    /// First launch: recommend leaving automatic updates on (shown this session only).
    let firstLaunch: Bool = {
        let seen = UserDefaults.standard.bool(forKey: "autoUpdateRecommended")
        UserDefaults.standard.set(true, forKey: "autoUpdateRecommended")
        return !seen
    }()
    /// Called with every update push the engine relays from the signed catalogue.
    var onRelease: ((Release) -> Void)?
    /// A paired phone asked for an update check (`update.check`).
    var onCheckNow: (() -> Void)?
    func setAutoUpdate(_ on: Bool) { autoUpdate = on; applyAutoUpdate(on) }
    private var expires = Date.distantPast
    private var refreshing = false
    private var engine: Process?
    /// Installed copy: launchd runs the engine (starts at login, survives quitting this app).
    /// Dev builds and tests (DUODECK_DATA_DIR, --spawn-engine) run the engine as a child process instead.
    private let agent = SMAppService.agent(plistName: "com.duodeck.engine.plist")
    private let agentAvailable = FileManager.default.fileExists(atPath: Bundle.main.bundleURL.appendingPathComponent("Contents/Library/LaunchAgents/com.duodeck.engine.plist").path)
        && ProcessInfo.processInfo.environment["DUODECK_DATA_DIR"] == nil && !CommandLine.arguments.contains("--spawn-engine")
    var canStartAtLogin: Bool { agentAvailable }
    /// The engine's own app ("DuoDeck", com.duodeck.engine). It is the only process that asks for Accessibility, because it posts the
    /// input events. macOS keys that permission to whoever is responsible for the process, so it must never be a child of this app.
    private let helper = Bundle.main.bundleURL.appendingPathComponent("Contents/Library/LoginItems/DuoDeck Engine.app")
    private var testMode: Bool { !agentAvailable }
    let base = ProcessInfo.processInfo.environment["DUODECK_DATA_DIR"].map { URL(fileURLWithPath: $0) } ?? FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent("Library/Application Support/DuoDeck")
    var control: URL { base.appendingPathComponent("control.json") }

    /// "Starting…" is shown until the engine answers, or this long.
    private func expectStart() { starting = true; error = nil; startBy = Date().addingTimeInterval(60) }
    func start() {
        expectStart()
        // Posted by macOS when the Accessibility list changes.
        DistributedNotificationCenter.default().addObserver(forName: Notification.Name("com.apple.accessibility.api"), object: nil, queue: .main) { [weak self] _ in
            Task { @MainActor in self?.access.listChanged(now: Date()) }
        }
        do {
            try FileManager.default.createDirectory(at: base, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
            let logs = base.appendingPathComponent("Logs")
            try FileManager.default.createDirectory(at: logs, withIntermediateDirectories: true)
            let log = logs.appendingPathComponent("engine.log")
            if !FileManager.default.fileExists(atPath: log.path) { FileManager.default.createFile(atPath: log.path, contents: nil, attributes: [.posixPermissions: 0o600]) }
            if agentAvailable { configureAgent() } else { try spawnEngine(log: log) }
        } catch { self.error = error.localizedDescription }
        Task {
            while !Task.isCancelled {
                await refresh()
                onPoll?()
                // Poll fast while someone is waiting at the phone with a code.
                try? await Task.sleep(for: .seconds(starting ? 0.5 : requests.isEmpty ? 2 : 0.7))
            }
        }
    }
    func stop() { engine?.interrupt(); engine = nil; if let app = helperApp { kill(app.processIdentifier, SIGINT); helperApp = nil } }
    private var helperApp: NSRunningApplication?
    /// Runs the engine when the launch agent is off or not approved yet: through Launch Services, so it is its own app, not our child.
    private func spawnEngine(log: URL? = nil, replacing: Bool = false) throws {
        guard engine == nil, helperApp == nil else { return }
        if !testMode { return launchHelper(replacing: replacing) }
        let log = log ?? base.appendingPathComponent("Logs/engine.log")
        try FileManager.default.createDirectory(at: log.deletingLastPathComponent(), withIntermediateDirectories: true)
        if !FileManager.default.fileExists(atPath: log.path) { FileManager.default.createFile(atPath: log.path, contents: nil, attributes: [.posixPermissions: 0o600]) }
        let handle = try FileHandle(forWritingTo: log); try handle.seekToEnd()
        let process = Process()
        process.executableURL = helper.appendingPathComponent("Contents/MacOS/duodeck-engine")
        process.arguments = ["--data-dir", base.path, "--settings", base.appendingPathComponent("settings.json").path]
        // Finder/login items do not inherit a shell's Homebrew PATH. The engine itself prefers the bundled Node.
        var environment = ProcessInfo.processInfo.environment
        if environment["DUODECK_NODE"] == nil, !FileManager.default.isExecutableFile(atPath: helper.appendingPathComponent("Contents/MacOS/node").path),
           let node = ["/opt/homebrew/bin/node", "/usr/local/bin/node"].first(where: { FileManager.default.isExecutableFile(atPath: $0) }) {
            environment["DUODECK_NODE"] = node
        }
        process.environment = environment
        process.standardOutput = handle; process.standardError = handle
        try process.run(); engine = process
    }
    private func launchHelper(replacing: Bool) {
        let configuration = NSWorkspace.OpenConfiguration()
        // Otherwise Launch Services hands back the old engine while it is still exiting.
        configuration.createsNewApplicationInstance = replacing
        configuration.activates = false; configuration.addsToRecentItems = false
        configuration.arguments = ["--log"]
        NSWorkspace.shared.openApplication(at: helper, configuration: configuration) { app, error in
            Task { @MainActor in if let app { self.helperApp = app } else { self.error = "Engine did not start: \(error?.localizedDescription ?? "unknown")" } }
        }
    }
    /// Runs a system tool off the main thread and gives up after a few seconds: `kickstart -k` waits for the old engine to exit,
    /// and waiting for it on the main thread froze the menu-bar app (spinning cursor at launch, 0.1.5–0.1.7).
    /// Returns what it printed (short output only: it is read after the tool exits).
    @discardableResult
    private func run(_ tool: String, _ arguments: [String]) async -> String {
        await withCheckedContinuation { continuation in
            DispatchQueue.global(qos: .userInitiated).async {
                let p = Process(); p.executableURL = URL(fileURLWithPath: tool); p.arguments = arguments
                let output = Pipe()
                p.standardOutput = output; p.standardError = FileHandle.nullDevice
                let done = DispatchSemaphore(value: 0)
                p.terminationHandler = { _ in done.signal() }
                guard (try? p.run()) != nil else { return continuation.resume(returning: "") }
                guard done.wait(timeout: .now() + 8) == .success else { p.terminate(); return continuation.resume(returning: "") }
                continuation.resume(returning: String(decoding: output.fileHandleForReading.readDataToEndOfFile(), as: UTF8.self))
            }
        }
    }
    @discardableResult
    private func launchctl(_ arguments: [String]) async -> String { await run("/bin/launchctl", arguments) }
    private var agentTarget: String { "gui/\(getuid())/com.duodeck.engine" }
    /// First run turns Start at login on; later runs respect the user's choice.
    private func configureAgent() {
        let defaults = UserDefaults.standard
        let firstRun = !defaults.bool(forKey: "setupDone")
        if firstRun {
            defaults.set(true, forKey: "setupDone")
            try? agent.register(); try? SMAppService.mainApp.register()
        }
        switch agent.status {
        case .enabled:
            // An update replaces the helper on disk but launchd keeps the old process: restart it once per build.
            let build = Bundle.main.infoDictionary?["CFBundleVersion"] as? String ?? ""
            // Not on the first run: registering has just started this build, and killing it costs a second cold start.
            let updated = !firstRun && defaults.string(forKey: "engineBuild") != build
            defaults.set(build, forKey: "engineBuild")
            let old = updated ? (try? readControl())?.secret : nil
            Task { await launchctl(updated ? ["kickstart", "-k", agentTarget] : ["kickstart", agentTarget]) }
            Task { await repairAgent(replacing: old) }
        case .requiresApproval:
            SMAppService.openSystemSettingsLoginItems()
            try? spawnEngine()
        default:
            try? spawnEngine()
        }
        login = agent.status == .enabled
    }
    /// launchd keeps the job as it was registered, so after an update that moved the engine inside the app (0.1.5 did) it can go on
    /// starting a path that is gone while the status still says enabled. If no engine runs, register the job again; one that
    /// runs but does not answer yet is left to finish starting (`EngineWatch`).
    private func repairAgent(replacing old: String?) async {
        var watch = EngineWatch(now: Date())
        while true {
            try? await Task.sleep(for: .seconds(0.5))
            if let c = try? readControl(), c.secret != old, (try? await command(["type": "status"], c)) != nil { return }
            let alive = await engineAlive()
            if watch.shouldRegister(alive: alive, now: Date()) { break }
        }
        // Still wanted: the person may have turned Start at login off meanwhile.
        guard agent.status == .enabled else { return }
        do { try await agent.unregister(); try agent.register() } catch { self.error = "Login item: \(error.localizedDescription)" }
        expectStart()
        if agent.status == .enabled { await launchctl(["kickstart", agentTarget]) } else { try? spawnEngine() }
        login = agent.status == .enabled
    }
    private func engineAlive() async -> Bool {
        if let pid = (try? readControl())?.pid, kill(pid, 0) == 0 { return true }
        return launchdPID(await launchctl(["print", agentTarget])) != nil
    }
    private func restartEngine() async {
        expectStart()
        if agentAvailable, agent.status == .enabled { await launchctl(["kickstart", "-k", agentTarget]); return }
        stop()
        do { try spawnEngine(replacing: true) } catch { self.error = error.localizedDescription }
    }
    /// The [Restart DuoDeck] button: a new app instance, which restarts the engine as after an update.
    func restartForAccessibility() {
        accessibilityStuck = true
        if testMode { Task { await restartEngine() }; return }
        UserDefaults.standard.removeObject(forKey: "engineBuild")
        let relaunch = Process(); relaunch.executableURL = URL(fileURLWithPath: "/bin/sh")
        relaunch.arguments = ["-c", #"while /bin/kill -0 "$1" 2>/dev/null; do /bin/sleep 0.2; done; exec /usr/bin/open "$2""#,
                              "sh", String(ProcessInfo.processInfo.processIdentifier), Bundle.main.bundlePath]
        do { try relaunch.run(); NSApp.terminate(nil) } catch { Task { await restartEngine() } }
    }
    /// Quit DuoDeck from the menu also stops a launchd-run engine (until next login or next open).
    func stopEngine() async {
        stop()
        if agentAvailable, agent.status == .enabled { await launchctl(["kill", "SIGTERM", agentTarget]) }
    }
    private struct Control: Decodable { let url: URL; let secret: String; let pid: Int32? }
    private func readControl() throws -> Control { try JSONDecoder().decode(Control.self, from: Data(contentsOf: control)) }
    /// Loopback only, so no proxy lookup; and an engine that hangs must not hold up the polling for URLSession's usual 60 s.
    private let loopback: URLSession = {
        let configuration = URLSessionConfiguration.ephemeral
        configuration.connectionProxyDictionary = [:]
        configuration.timeoutIntervalForRequest = 5
        return URLSession(configuration: configuration)
    }()
    private func command(_ body: [String: String], _ known: Control? = nil) async throws -> Data {
        let c = try known ?? readControl()
        var request = URLRequest(url: c.url)
        request.httpMethod = "POST"; request.httpBody = try JSONEncoder().encode(body)
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        request.setValue("Bearer \(c.secret)", forHTTPHeaderField: "Authorization")
        let (data, response) = try await loopback.data(for: request)
        guard (response as? HTTPURLResponse)?.statusCode == 200 else { throw URLError(.userAuthenticationRequired) }
        return data
    }
    func refresh() async {
        guard !refreshing else { return }; refreshing = true; defer { refreshing = false }
        do {
            // Tell the engine this app's version and update choice: the phone sees both in engine.info.
            let c = try readControl()
            let status = try JSONDecoder().decode(Status.self, from: await command(["type":"status", "appVersion": Self.appVersion, "autoUpdate": autoUpdate ? "true" : "false", "window": qrWanted() ? "true" : "false"], c))
            version = status.version
            if status.starting == true { starting = true; error = nil; return }
            // A new engine does not know the pairing code on screen.
            if c.secret != session { session = c.secret; expires = .distantPast }
            activity = status.activity
            if let activity { lastInput = Date().addingTimeInterval(-activity.idleSeconds) }
            if let release = status.release { onRelease?(release) }
            if status.checkNow == true { onCheckNow?() }
            if phones.map(\.id) != status.devices.map(\.id) { expires = .distantPast }
            phones = status.devices; accessibility = status.accessibility; screenRecording = status.screenRecording ?? false
            starting = false; startBy = Date().addingTimeInterval(20)
            if accessibility && accessibilityStuck { accessibilityStuck = false }
            askAccessibilityOnce()
            switch access.update(trusted: accessibility, restartNeeded: status.accessibilityRestart ?? false, session: c.secret, now: Date()) {
            case .restart: Task { await restartEngine() }
            case .ask: onNeedsRestart?()
            case .none: break
            }
            let known = Set(requests.map(\.id))
            requests = status.pending
            let wasPaused = paused
            paused = status.codePairingPaused ?? false
            if requests.contains(where: { !known.contains($0.id) }) || (paused && !wasPaused) { onNewRequest?() }
            login = agentAvailable ? agent.status == .enabled : false
            if expires < Date() && qrWanted() {
                struct Pair: Decodable { let uri: String; let expiresIn: Double }
                let pair = try JSONDecoder().decode(Pair.self, from: await command(["type":"pair"]))
                link = pair.uri
                let filter = CIFilter.qrCodeGenerator(); filter.message = Data(pair.uri.utf8); filter.correctionLevel = "M"
                if let output = filter.outputImage, let image = CIContext().createCGImage(output.transformed(by: .init(scaleX: 8, y: 8)), from: output.extent.applying(.init(scaleX: 8, y: 8))) {
                    qr = NSImage(cgImage: image, size: NSSize(width: 240, height: 240))
                }
                expires = Date().addingTimeInterval(pair.expiresIn - 3)
            }
            error = nil
        } catch {
            starting = Date() < startBy
            self.error = starting ? nil : "Engine unavailable. Check logs."
        }
    }
    func copyLink() {
        guard let link else { return }
        NSPasteboard.general.clearContents(); NSPasteboard.general.setString(link, forType: .string)
        copied = true
        Task { try? await Task.sleep(for: .seconds(2)); copied = false }
    }
    func resume() { Task { _ = try? await command(["type":"pair.resume"]); await refresh() } }
    func deny(_ request: Request) { Task { _ = try? await command(["type":"pair.cancel","requestId":request.id]); await refresh() } }
    func remove(_ phone: Phone) { Task { do { _ = try await command(["type":"revoke","deviceId":phone.id]); await refresh() } catch { self.error = "Could not remove phone." } } }
    func setLogin(_ enabled: Bool) {
        do {
            if enabled {
                stop()
                try agent.register(); try? SMAppService.mainApp.register()
                if agent.status == .requiresApproval { SMAppService.openSystemSettingsLoginItems() }
                else { expectStart(); Task { await launchctl(["kickstart", agentTarget]) } }
            } else {
                try agent.unregister(); try? SMAppService.mainApp.unregister()
                expectStart()
                try spawnEngine(replacing: true)
            }
            login = agent.status == .enabled
        } catch { self.error = "Login item: \(error.localizedDescription)" }
    }
    /// The first time the engine is up without access, show macOS's own prompt once. Later the row in the window ("Allow…") is the way back.
    private func askAccessibilityOnce() {
        let defaults = UserDefaults.standard
        // Older builds could leave a second, stray "DuoDeck" entry (the app itself); the app needs no permission of its own.
        if !defaults.bool(forKey: "clearedAppAccessibility") { defaults.set(true, forKey: "clearedAppAccessibility"); Task { await resetAccessibility("com.duodeck.desktop") } }
        guard !accessibility, !defaults.bool(forKey: "askedAccessibility") else { return }
        defaults.set(true, forKey: "askedAccessibility")
        access.prompted(now: Date())
        Task { _ = try? await command(["type": "accessibility-prompt"]) }
    }
    private func resetAccessibility(_ bundleID: String) async { await run("/usr/bin/tccutil", ["reset", "Accessibility", bundleID]) }
    func allowAccessibility() {
        Task {
            if accessibilityStuck { await resetAccessibility("com.duodeck.engine"); accessibilityStuck = false }
            access.prompted(now: Date())
            _ = try? await command(["type": "accessibility-prompt"])
            await refresh()
            if !accessibility { NSWorkspace.shared.open(URL(string: "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility")!) }
        }
    }
    func allowScreenRecording() {
        Task {
            _ = try? await command(["type": "screen-recording-prompt"])
            await refresh()
            if !screenRecording { NSWorkspace.shared.open(URL(string: "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture")!) }
        }
    }
    /// Removes the login items, the app and (optionally) pairing + settings. Layouts live on the phone, so nothing is lost there.
    func uninstall(removeData: Bool) async {
        stop()
        try? await agent.unregister(); try? await SMAppService.mainApp.unregister()
        for id in ["com.duodeck.engine", "com.duodeck.desktop"] {
            await resetAccessibility(id)
            await run("/usr/bin/tccutil", ["reset", "ScreenCapture", id])
        }
        if removeData { try? FileManager.default.removeItem(at: base) }
        UserDefaults.standard.removePersistentDomain(forName: Bundle.main.bundleIdentifier ?? "com.duodeck.desktop")
        try? FileManager.default.trashItem(at: Bundle.main.bundleURL, resultingItemURL: nil)
        NSApp.terminate(nil)
    }
}

struct SettingsView: View {
    @ObservedObject var model: SettingsModel
    var body: some View {
        VStack(spacing: 22) {
            if model.paused {
                VStack(spacing: 10) {
                    Text("Pairing by code is paused").font(.headline)
                    Text("Too many wrong codes were tried from your network.").font(.caption).foregroundStyle(.secondary)
                    Button("Allow pairing by code") { model.resume() }.accessibilityIdentifier("resume-code-pairing")
                }.frame(maxWidth: .infinity).padding(16).background(.quaternary, in: RoundedRectangle(cornerRadius: 14))
            }
            ForEach(model.requests) { request in
                VStack(spacing: 10) {
                    Text("\(request.deviceName) wants to pair").font(.headline).lineLimit(1)
                    Text(request.code).font(.system(size: 44, weight: .semibold, design: .monospaced)).kerning(6).foregroundStyle(.tint)
                        .textSelection(.enabled).accessibilityIdentifier("pairing-code")
                    Text("Type this code on your phone.").font(.caption).foregroundStyle(.secondary)
                    Button("Not me") { model.deny(request) }.buttonStyle(.borderless).font(.caption)
                }.frame(maxWidth: .infinity).padding(16).background(.quaternary, in: RoundedRectangle(cornerRadius: 14))
            }
            VStack(spacing: 8) {
                Text("Connect your phone").font(.system(size: 23, weight: .semibold))
                Text(model.starting ? "Starting…" : "Scan with DuoDeck to pair with this Mac.").foregroundStyle(.secondary)
            }
            Group {
                if !model.starting, let qr = model.qr { Image(nsImage: qr).interpolation(.none).resizable().scaledToFit() }
                else { ProgressView().frame(maxWidth: .infinity, maxHeight: .infinity) }
            }.padding(18).frame(width: 264, height: 264).background(.white, in: RoundedRectangle(cornerRadius: 16))
            Button(model.copied ? "Copied" : "Copy link") { model.copyLink() }
                .buttonStyle(.borderless).disabled(model.link == nil || model.starting)
            VStack(alignment: .leading, spacing: 12) {
                Text("Paired phones").font(.headline)
                if model.phones.isEmpty && !model.starting { Text("No phones paired yet").foregroundStyle(.secondary) }
                ScrollView {
                    VStack(spacing: 10) {
                        ForEach(model.phones) { phone in
                            HStack {
                                Image(systemName: "iphone").foregroundStyle(.secondary)
                                Text(phone.deviceName).lineLimit(1)
                                Spacer()
                                Button("Remove") { model.remove(phone) }.buttonStyle(.borderless)
                            }
                        }
                    }
                }.frame(height: model.phones.isEmpty ? 0 : min(CGFloat(model.phones.count) * 30, 90))
                Divider().padding(.vertical, 4)
                if model.canStartAtLogin {
                    Toggle("Start at login", isOn: Binding(get: { model.login }, set: { model.setLogin($0) })).toggleStyle(.switch).controlSize(.small)
                }
                VStack(alignment: .leading, spacing: 3) {
                    Toggle("Update automatically", isOn: Binding(get: { model.autoUpdate }, set: { model.setAutoUpdate($0) })).toggleStyle(.switch).controlSize(.small)
                        .accessibilityIdentifier("auto-update")
                    if model.updateReady {
                        HStack(spacing: 6) {
                            Text(model.installing ? "Installing…" : model.autoUpdate ? "Update ready, installs when idle" : "Update ready, installs when DuoDeck quits")
                                .foregroundStyle(.secondary).accessibilityIdentifier("update-status")
                            if !model.installing { Button("Install now") { model.onInstallNow?() }.buttonStyle(.link) }
                        }.font(.caption)
                    } else if !model.autoUpdate {
                        Text("New buttons and fixes arrive through updates. Keep this on to get them automatically.").font(.caption).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
                    } else if let note = updatedNote(version: SettingsModel.appVersion, at: model.updatedAt, now: Date()) {
                        Text(note).font(.caption).foregroundStyle(.secondary).accessibilityIdentifier("update-status")
                    } else if model.firstLaunch {
                        Text("Recommended: new buttons and fixes install on their own.").font(.caption).foregroundStyle(.secondary)
                    }
                }
                HStack {
                    VStack(alignment: .leading, spacing: 3) {
                        Text("Accessibility")
                        Text(model.accessibility ? "Allowed" : model.accessibilityStuck ? "Still off. Fix permissions clears the old entry and asks again." : "Needed to press keys and move the pointer")
                            .font(.caption).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
                    }
                    Spacer()
                    if !model.accessibility { Button("Fix permissions") { model.allowAccessibility() } }
                }.opacity(model.starting ? 0 : 1).disabled(model.starting)
                HStack {
                    VStack(alignment: .leading, spacing: 3) {
                        Text("Screen Recording")
                        Text(model.screenRecording ? "Allowed" : "Needed to show this Mac's screen on your phone in Laptop mode")
                            .font(.caption).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
                    }
                    Spacer()
                    if !model.screenRecording { Button("Allow…") { model.allowScreenRecording() } }
                }.opacity(model.starting ? 0 : 1).disabled(model.starting)
            }
            if let error = model.error { Text(error).font(.caption).foregroundStyle(.orange) }
            HStack {
                Text("DuoDeck \(model.version)").foregroundStyle(.tertiary)
                Spacer()
                Button("Open logs") { NSWorkspace.shared.open(model.base.appendingPathComponent("Logs")) }.buttonStyle(.borderless)
            }.font(.caption)
        }.padding(28).frame(width: 410).background(Color(nsColor: .windowBackgroundColor)).tint(.orange).preferredColorScheme(.dark)
    }
}

/// Holds a downloaded update until the app delegate installs it, and keeps a build that failed from being tried again at once.
@MainActor
final class UpdateDelegate: NSObject, SPUUpdaterDelegate {
    struct Ready { let version: String; let build: String; let at: Date; let install: () -> Void }
    /// Downloaded, verified and waiting; nil also once Sparkle has given it up.
    private(set) var ready: Ready? { didSet { onReady?(ready?.version) } }
    var onReady: ((String?) -> Void)?
    /// The signed catalogue calls the newest release urgent.
    var pushed = false
    /// The person asked for the update, here or on the phone; or `--install-updates-now` (demos/tests).
    var asked = UpdateDelegate.demo
    private static let demo = CommandLine.arguments.contains("--install-updates-now")
    private var downloaded: String?

    private static let failedKey = "failedUpdate"
    var failed: FailedUpdate? {
        get {
            guard let saved = UserDefaults.standard.dictionary(forKey: Self.failedKey),
                  let build = saved["build"] as? String, let at = saved["at"] as? Date else { return nil }
            return FailedUpdate(build: build, at: at)
        }
        set { UserDefaults.standard.set(newValue.map { ["build": $0.build, "at": $0.at] as [String: Any] }, forKey: Self.failedKey) }
    }

    func updater(_ updater: SPUUpdater, shouldProceedWithUpdate item: SUAppcastItem, updateCheck: SPUUpdateCheck) throws {
        guard updateCheck == .updatesInBackground, updater.automaticallyDownloadsUpdates, !asked,
              failed?.blocks(item.versionString, now: Date()) == true else { return }
        throw NSError(domain: "com.duodeck.desktop.update", code: 1, userInfo: [NSLocalizedDescriptionKey: "Build \(item.versionString) failed to install; trying again later."])
    }
    func updater(_ updater: SPUUpdater, didDownloadUpdate item: SUAppcastItem) { downloaded = item.versionString }
    /// Returning true holds Sparkle's update session open until `ready.install` runs. If DuoDeck quits first, Sparkle installs then.
    func updater(_ updater: SPUUpdater, willInstallUpdateOnQuit item: SUAppcastItem, immediateInstallationBlock: @escaping () -> Void) -> Bool {
        guard updater.automaticallyDownloadsUpdates || asked else { return false }
        ready = Ready(version: item.displayVersionString, build: item.versionString, at: Date(), install: immediateInstallationBlock)
        return true
    }
    func updater(_ updater: SPUUpdater, didAbortWithError error: Error) {
        // A download that was cut off is simply tried again with the next check; one that does not verify or unpack is not.
        // 4007, 4008: the person cancelled, or macOS wants a password first.
        guard let downloaded, ![4007, 4008].contains((error as NSError).code) else { return }
        failed = FailedUpdate(build: downloaded, at: Date())
    }
    func updater(_ updater: SPUUpdater, didFinishUpdateCycleFor updateCheck: SPUUpdateCheck, error: Error?) {
        downloaded = nil; ready = nil; asked = Self.demo
    }
}

/// Asks GitHub which release is the newest, without following its redirect. Says nothing about this Mac.
final class LatestRelease: NSObject, URLSessionTaskDelegate {
    private let session: URLSession = {
        let configuration = URLSessionConfiguration.ephemeral
        configuration.timeoutIntervalForRequest = 15
        configuration.httpAdditionalHeaders = ["User-Agent": "DuoDeck", "Accept-Language": "en"]
        return URLSession(configuration: configuration)
    }()
    func number() async -> String? {
        var request = URLRequest(url: latestAppcast)
        request.httpMethod = "HEAD"
        guard let (_, response) = try? await session.data(for: request, delegate: self), let http = response as? HTTPURLResponse else { return nil }
        return releaseNumber(status: http.statusCode, location: http.value(forHTTPHeaderField: "Location"))
    }
    func urlSession(_ session: URLSession, task: URLSessionTask, willPerformHTTPRedirection response: HTTPURLResponse,
                    newRequest request: URLRequest, completionHandler: @escaping (URLRequest?) -> Void) {
        completionHandler(nil)
    }
}

@MainActor
final class AppDelegate: NSObject, NSApplicationDelegate, NSMenuItemValidation {
    let model = SettingsModel()
    let updateDelegate = UpdateDelegate()
    lazy var updater = SPUStandardUpdaterController(startingUpdater: false, updaterDelegate: updateDelegate, userDriverDelegate: nil)
    var status: NSStatusItem!
    var window: NSWindow!
    var hosting: NSHostingView<SettingsView>!
    var sizing: AnyCancellable?
    var startingItem: AnyCancellable?
    var granted: AnyCancellable?
    func applicationDidFinishLaunching(_ notification: Notification) {
        // Scripted uninstall (same code as the menu item): `DuoDeck --uninstall [--remove-data]`.
        if CommandLine.arguments.contains("--uninstall") { Task { await model.uninstall(removeData: CommandLine.arguments.contains("--remove-data")) }; return }
        status = NSStatusBar.system.statusItem(withLength: NSStatusItem.squareLength)
        status.button?.image = NSImage(systemSymbolName: "square.grid.3x3.fill", accessibilityDescription: "DuoDeck")
        let menu = NSMenu()
        let starting = menu.addItem(withTitle: "Starting…", action: nil, keyEquivalent: "")
        startingItem = model.$starting.sink { starting.isHidden = !$0 }
        let settings = menu.addItem(withTitle: "DuoDeck Settings…", action: #selector(show), keyEquivalent: ","); settings.target = self
        let check = menu.addItem(withTitle: "Check for Updates…", action: #selector(checkForUpdates), keyEquivalent: ""); check.target = self
        menu.addItem(.separator())
        let uninstall = menu.addItem(withTitle: "Uninstall DuoDeck…", action: #selector(confirmUninstall), keyEquivalent: ""); uninstall.target = self
        let quit = menu.addItem(withTitle: "Quit DuoDeck", action: #selector(quit), keyEquivalent: "q"); quit.target = self
        status.menu = menu
        window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 410, height: 620), styleMask: [.titled, .closable, .miniaturizable], backing: .buffered, defer: false)
        window.appearance = NSAppearance(named: .darkAqua)
        window.title = "DuoDeck"; window.isReleasedWhenClosed = false
        hosting = NSHostingView(rootView: SettingsView(model: model))
        window.contentView = hosting
        // The pairing-code card makes the content taller; follow it.
        sizing = model.$requests.combineLatest(model.$paused).receive(on: RunLoop.main).sink { [weak self] _ in
            guard let self else { return }
            DispatchQueue.main.async { self.window.setContentSize(NSSize(width: 410, height: max(620, self.hosting.fittingSize.height))) }
        }
        model.onNewRequest = { [weak self] in self?.show() }
        model.onNeedsRestart = { [weak self] in self?.askRestart() }
        model.qrWanted = { [weak self] in self?.window.isVisible ?? false }
        // Sparkle keeps "Update automatically" in its own user defaults (default on: SUAutomaticallyUpdate), so it outlives updates.
        model.autoUpdate = updater.updater.automaticallyDownloadsUpdates
        model.applyAutoUpdate = { [weak self] on in
            guard let self else { return }
            self.updater.updater.automaticallyDownloadsUpdates = on
            if on { self.updater.updater.automaticallyChecksForUpdates = true }
            self.setCheckInterval()
        }
        setCheckInterval()
        updateDelegate.onReady = { [weak self] version in self?.model.updateReady = version != nil; self?.model.installing = false }
        model.onInstallNow = { [weak self] in self?.model.installing = true; self?.updateDelegate.asked = true; self?.installIfQuiet() }
        model.onPoll = { [weak self] in self?.askForRelease(); self?.installIfQuiet() }
        NSWorkspace.shared.notificationCenter.addObserver(forName: NSWorkspace.didWakeNotification, object: nil, queue: .main) { [weak self] _ in
            Task { @MainActor in self?.releases.woke(now: Date()) }
        }
        model.onRelease = { [weak self] release in self?.handle(release) }
        model.onCheckNow = { [weak self] in self?.checkNow() }
        window.center()
        if relaunchedQuietly() { quietUntil = Date().addingTimeInterval(10) } else { show() }
        model.start()
        // Dev builds ship no update key; Sparkle refuses to start without one.
        if !((Bundle.main.object(forInfoDictionaryKey: "SUPublicEDKey") as? String) ?? "").isEmpty { updater.startUpdater() }
        if CommandLine.arguments.contains("--install-updates-now") { updater.updater.automaticallyDownloadsUpdates = true }
        if CommandLine.arguments.contains("--check-for-updates") { updater.updater.checkForUpdatesInBackground() }
        #if DEBUG
        // Debug builds only: the screenshot contains the live pairing QR.
        if let index = CommandLine.arguments.firstIndex(of: "--screenshot"), CommandLine.arguments.count > index + 1 {
            let path = CommandLine.arguments[index + 1]
            Task {
                for _ in 0..<30 { if model.qr != nil { break }; try? await Task.sleep(for: .seconds(1)) }
                try? await Task.sleep(for: .seconds(3))
                await model.refresh()
                if let view = window.contentView, let rep = view.bitmapImageRepForCachingDisplay(in: view.bounds) {
                    view.cacheDisplay(in: view.bounds, to: rep)
                    try? rep.representation(using: .png, properties: [:])?.write(to: URL(fileURLWithPath: path))
                }
                NSApp.terminate(nil)
            }
        }
        #endif
    }
    // MARK: Updates

    /// With automatic updates on, hourly (Sparkle's minimum) backs up the question to GitHub below. Off, every check that
    /// finds something shows a dialog: once a day.
    private func setCheckInterval() {
        let interval: TimeInterval = updater.updater.automaticallyDownloadsUpdates ? 3600 : 86400
        if updater.updater.updateCheckInterval != interval { updater.updater.updateCheckInterval = interval }
    }
    private var releases = ReleaseWatch(now: Date())
    private let latest = LatestRelease()
    /// Publishing a GitHub release is the signal: when its number is newer than this app, Sparkle checks (and verifies) at once.
    private func askForRelease() {
        guard model.autoUpdate, updater.updater.canCheckForUpdates, Date() >= releases.next else { return }
        releases.asking(now: Date(), jitter: .random(in: 0...1))
        Task {
            let number = await latest.number()
            // A check that started meanwhile finds the release too.
            guard releases.answered(number, running: SettingsModel.appVersion), model.autoUpdate, updater.updater.canCheckForUpdates else { return }
            updater.updater.checkForUpdatesInBackground()
        }
    }
    /// When the install block last ran: macOS may refuse to quit (an open sheet), so it is tried again later.
    private var installStarted = Date.distantPast
    /// Installs a waiting update at the first quiet moment (`installBlocker`). The app quits, is replaced and opens again.
    private func installIfQuiet() {
        // Sparkle's own dialog has the same switch.
        let automatic = updater.updater.automaticallyDownloadsUpdates
        if model.autoUpdate != automatic { model.setAutoUpdate(automatic) }
        guard let ready = updateDelegate.ready, automatic || updateDelegate.asked, Date().timeIntervalSince(installStarted) > 600 else { return }
        let windowOpen = NSApp.modalWindow != nil || RunLoop.main.currentMode == .eventTracking
            || NSApp.windows.contains { $0.styleMask.contains(.titled) && ($0.isVisible || $0.isMiniaturized) }
        let moment = model.installMoment(waitingSince: ready.at, urgent: updateDelegate.asked || updateDelegate.pushed, windowOpen: windowOpen)
        guard installBlocker(moment) == nil else { return }
        installStarted = Date()
        // Counts as failed until the new build runs (`relaunchedQuietly`).
        updateDelegate.failed = FailedUpdate(build: ready.build, at: Date())
        UserDefaults.standard.set(!(NSApp.isActive && window.isVisible), forKey: "relaunchQuietly")
        reopenIfNotReplaced()
        ready.install()
    }
    private var build: String { Bundle.main.object(forInfoDictionaryKey: "CFBundleVersion") as? String ?? "" }
    /// Sparkle opens the app again only after replacing it. If that fails, this opens the old one, two minutes after it quit.
    private func reopenIfNotReplaced() {
        let wait = Process(); wait.executableURL = URL(fileURLWithPath: "/bin/sh")
        wait.arguments = ["-c", #"""
            n=0; while /bin/kill -0 "$1" 2>/dev/null; do n=$((n+1)); [ $n -lt 60 ] || exit 0; /bin/sleep 1; done
            /bin/sleep 120
            [ "$(/usr/bin/plutil -extract CFBundleVersion raw "$2/Contents/Info.plist")" != "$3" ] || exec /usr/bin/open -g "$2"
            """#, "sh", String(ProcessInfo.processInfo.processIdentifier), Bundle.main.bundlePath, build]
        try? wait.run()
    }
    /// True when this launch follows an update DuoDeck installed by itself: stay in the menu bar.
    private func relaunchedQuietly() -> Bool {
        let quiet = UserDefaults.standard.bool(forKey: "relaunchQuietly")
        UserDefaults.standard.removeObject(forKey: "relaunchQuietly")
        guard let tried = updateDelegate.failed else { return false }
        if !isOlder(build, than: tried.build) { updateDelegate.failed = nil }
        return quiet && Date().timeIntervalSince(tried.at) < 600
    }
    /// Sparkle opens the new app as a person would, which can take the focus: give it straight back.
    private var quietUntil = Date.distantPast
    func applicationDidBecomeActive(_ notification: Notification) {
        if Date() < quietUntil && !window.isVisible { NSApp.hide(nil) }
    }
    /// The signed catalogue names an urgent release or the oldest supported one. Auto-update on: it installs at the first
    /// short gap in the input. Off: Sparkle shows the update even if the person skipped it before.
    private var pushed: String?
    func handle(_ release: SettingsModel.Release) {
        let mine = SettingsModel.appVersion
        let newer = isOlder(mine, than: release.latest)
        let urgent = newer && (release.urgent == true || release.minimum.map { isOlder(mine, than: $0) } == true)
        updateDelegate.pushed = urgent
        guard newer, pushed != release.latest, updater.updater.canCheckForUpdates else { return }
        pushed = release.latest
        if urgent && !updater.updater.automaticallyDownloadsUpdates { updater.checkForUpdates(nil) }
        else { updater.updater.checkForUpdatesInBackground() }
    }
    /// "Update now" from the phone: check at once. With automatic updates on, a found (or already waiting) update installs at
    /// the first short gap in the input; with them off, Sparkle shows the update here for the person to accept.
    func checkNow() {
        if updater.updater.automaticallyDownloadsUpdates { updateDelegate.asked = true }
        if updater.updater.canCheckForUpdates { updater.updater.checkForUpdatesInBackground() }
    }
    /// While an update waits Sparkle cannot check again; the window says so and offers to install it.
    @objc func checkForUpdates() { if updateDelegate.ready != nil { show() } else { updater.checkForUpdates(nil) } }
    func validateMenuItem(_ item: NSMenuItem) -> Bool {
        item.action != #selector(checkForUpdates) || updateDelegate.ready != nil || updater.updater.canCheckForUpdates
    }
    /// Accessibility is on in System Settings and restarting the engine alone did not help.
    func askRestart() {
        guard window.attachedSheet == nil else { return }
        let alert = NSAlert()
        alert.messageText = "DuoDeck needs to restart to finish turning on Accessibility"
        alert.informativeText = "Your phone reconnects by itself."
        alert.addButton(withTitle: "Restart DuoDeck")
        alert.addButton(withTitle: "Later")
        show()
        alert.beginSheetModal(for: window) { [weak self] response in
            self?.granted = nil
            if response == .alertFirstButtonReturn { self?.model.restartForAccessibility() }
        }
        // It took effect after all: nothing left to ask.
        granted = model.$accessibility.filter { $0 }.sink { [weak self] _ in self?.window.endSheet(alert.window, returnCode: .cancel) }
    }
    // The engine is told to stop before the app goes: terminating at once could leave it running.
    @objc func quit() { Task { await model.stopEngine(); NSApp.terminate(nil) } }
    @objc func confirmUninstall() {
        let alert = NSAlert()
        alert.messageText = "Uninstall DuoDeck?"
        alert.informativeText = "DuoDeck stops running on this Mac and moves itself to the Trash. Your profiles live on your phone and are not affected."
        alert.addButton(withTitle: "Uninstall and remove settings")
        alert.addButton(withTitle: "Uninstall, keep pairing")
        alert.addButton(withTitle: "Cancel")
        switch alert.runModal() {
        case .alertFirstButtonReturn: Task { await model.uninstall(removeData: true) }
        case .alertSecondButtonReturn: Task { await model.uninstall(removeData: false) }
        default: break
        }
    }
    @objc func show() { quietUntil = .distantPast; NSApp.unhideWithoutActivation(); window.makeKeyAndOrderFront(nil); NSApp.activate(ignoringOtherApps: true) }
    func applicationWillTerminate(_ notification: Notification) { model.stop() }
}
@main
struct DuoDeckMain {
    @MainActor static func main() {
        let app = NSApplication.shared
        let delegate = AppDelegate()
        app.delegate = delegate
        app.setActivationPolicy(.accessory)
        withExtendedLifetime(delegate) { app.run() }
    }
}
