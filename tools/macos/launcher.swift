// Native macOS window for the MacBox pre-launch configuration UI.
// The game still owns its separate Wine/Metal window after handoff.
import AppKit
import WebKit
import GameController
import UniformTypeIdentifiers

private struct LauncherSettings: Codable {
    var gamePath: String
    var preset: String
    var overrides: [String: String]
}

private final class Launcher: NSObject, NSApplicationDelegate, WKScriptMessageHandler, WKNavigationDelegate {
    private let root: URL
    private let initialGame: String?
    private let settingsFile: URL
    private let lastTitleFile: URL
    private var settings: LauncherSettings
    private var window: NSWindow!
    private var web: WKWebView!
    private var launching = false
    private var gameProcess: Process?

    init(root: URL, initialGame: String?) {
        self.root = root
        self.initialGame = initialGame
        let home = FileManager.default.homeDirectoryForCurrentUser
        settingsFile = home.appendingPathComponent("Library/Application Support/MacBox GDK/launcher-settings.json")
        lastTitleFile = home.appendingPathComponent(".config/macbox-gdk/last-title.txt")
        let ram = ProcessInfo.processInfo.physicalMemory / 1_073_741_824
        let preset = ram <= 18 ? "low-ram" : (ram <= 28 ? "balanced" : "quality")
        settings = LauncherSettings(gamePath: "", preset: preset, overrides: [:])
        super.init()
        if let bytes = try? Data(contentsOf: settingsFile),
           let stored = try? JSONDecoder().decode(LauncherSettings.self, from: bytes) {
            settings = stored
        }
        if !Self.presets.contains(settings.preset) {
            settings.preset = preset
        }
        if let initialGame, !initialGame.isEmpty {
            settings.gamePath = initialGame
        } else if !FileManager.default.fileExists(atPath: settings.gamePath),
                  let previous = try? String(contentsOf: lastTitleFile, encoding: .utf8)
                    .trimmingCharacters(in: .whitespacesAndNewlines),
                  FileManager.default.fileExists(atPath: previous) {
            settings.gamePath = previous
        }
    }

    private static let presets: Set<String> = ["low-ram", "balanced", "high", "quality", "bench"]
    private static let toggleKeys: Set<String> = [
        "shvi", "titleRelaunch", "fg", "fullscreen", "hud", "retina", "rtCompress", "paired",
        "fault", "readWatch", "hwRT", "steerRamp", "mute", "gpuDebug",
        "diagnostics", "prewarm"
    ]
    private static let choices: [String: Set<String>] = [
        "gpu": ["metal", "d3d12"],
        "console": ["series-s", "series-x"],
        "window": ["1280x720", "1600x900", "1920x1080", "2560x1440"],
        "renderScale": ["Auto", "0.50", "0.75", "0.85", "1.0"],
        "texDim": ["0", "128", "256", "512", "1024"],
        "upscale": ["temporal", "spatial", "bilinear", "0"],
        "serialCompute": ["0", "direct", "pipeline", "1"],
        "fastIR": ["nobounds", "nan", "0", "1", "2", "3"],
        "texback": ["1", "0", "spec"],
        "workers": ["3", "4", "6", "8", "12"],
        "keymap": ["pc", "legacy"],
        "mouseSens": ["0.6", "0.8", "1.0", "1.2", "1.5", "2.0"],
        "mouseDeadzone": ["0", "0.08", "0.12", "0.16", "0.20", "0.30"],
        "stats": ["0", "1", "2", "3"],
        "log": ["off", "error", "warn", "info", "debug", "trace"]
    ]
    private static let pathKeys: Set<String> = [
        "cacheDir", "metalCache", "dataDir", "gameDir", "configFile", "shaderDir"
    ]

    func applicationDidFinishLaunching(_ note: Notification) {
        NSApp.setActivationPolicy(.regular)

        let config = WKWebViewConfiguration()
        config.userContentController.add(self, name: "macbox")
        web = WKWebView(frame: NSRect(x: 0, y: 0, width: 1240, height: 780), configuration: config)
        web.navigationDelegate = self
        web.underPageBackgroundColor = NSColor(calibratedRed: 0.05, green: 0.07, blue: 0.07, alpha: 1)

        let rect = NSRect(x: 0, y: 0, width: 1240, height: 780)
        window = NSWindow(
            contentRect: rect,
            styleMask: [.titled, .closable, .miniaturizable, .resizable],
            backing: .buffered,
            defer: false
        )
        window.title = "MacBox GDK — Launch Configuration"
        window.minSize = NSSize(width: 980, height: 650)
        window.center()
        window.backgroundColor = NSColor(calibratedRed: 0.05, green: 0.07, blue: 0.07, alpha: 1)
        window.contentView = web
        window.makeKeyAndOrderFront(nil)
        NSApp.activate(ignoringOtherApps: true)

        let html = root.appendingPathComponent("tools/macos/launcher.html")
        web.loadFileURL(html, allowingReadAccessTo: html.deletingLastPathComponent())
        NotificationCenter.default.addObserver(
            self, selector: #selector(controllerConnected(_:)),
            name: NSNotification.Name.GCControllerDidConnect, object: nil
        )
        GCController.controllers().forEach { configureController($0) }
        GCController.startWirelessControllerDiscovery(completionHandler: {})
    }

    // Ordering the launcher window out during game startup is not a request
    // to quit the game. A hidden (or closed) launcher must never send SIGTERM
    // to its owned Wine runner.
    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool {
        return !launching
    }

    // macOS may ask a background/hidden application to terminate. The title
    // must only end through its own exit path or an explicit user-initiated
    // process signal; never turn an AppKit lifecycle event into SIGTERM.
    func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        if let gameProcess, gameProcess.isRunning {
            NSLog("MacBox launcher: ignored application termination request while game PID %d is running", gameProcess.processIdentifier)
            return .terminateCancel
        }
        return .terminateNow
    }

    func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
        sendInitialState()
    }

    private func script(_ text: String) {
        web.evaluateJavaScript(text) { _, error in
            if let error { NSLog("MacBox launcher JavaScript: %@", error.localizedDescription) }
        }
    }

    private func invoke(_ name: String, values: [Any]) {
        guard JSONSerialization.isValidJSONObject(values),
              let data = try? JSONSerialization.data(withJSONObject: values),
              let json = String(data: data, encoding: .utf8) else { return }
        script("window.\(name).apply(null, \(json));")
    }

    private var hasMod: Bool {
        guard !settings.gamePath.isEmpty else { return false }
        let exe = URL(fileURLWithPath: settings.gamePath)
        let gameDir = exe.deletingLastPathComponent()
        return FileManager.default.fileExists(
            atPath: gameDir.appendingPathComponent("shvi/shvi_core.dll").path
        ) && FileManager.default.fileExists(
            atPath: gameDir.appendingPathComponent("shvi/plugins/trainer.asi").path
        )
    }

    private func sendInitialState() {
        let ram = Int(ProcessInfo.processInfo.physicalMemory / 1_073_741_824)
        invoke("macboxInit", values: [[
            "gamePath": settings.gamePath,
            "preset": settings.preset,
            "overrides": settings.overrides,
            "ram": ram,
            "hasMod": hasMod
        ]])
    }

    private func setError(_ message: String) {
        invoke("macboxError", values: [message])
    }

    private func saveSettings() {
        do {
            try FileManager.default.createDirectory(
                at: settingsFile.deletingLastPathComponent(),
                withIntermediateDirectories: true
            )
            let data = try JSONEncoder().encode(settings)
            try data.write(to: settingsFile, options: .atomic)
        } catch {
            NSLog("MacBox launcher: cannot save settings: %@", error.localizedDescription)
        }
    }

    private func updateSettings(_ data: [String: Any]) {
        if let path = data["gamePath"] as? String { settings.gamePath = path }
        if let preset = data["preset"] as? String, Self.presets.contains(preset) {
            settings.preset = preset
        }
        if let raw = data["overrides"] as? [String: String] {
            var sanitized: [String: String] = [:]
            for (key, value) in raw {
                if Self.toggleKeys.contains(key) && (value == "0" || value == "1") {
                    sanitized[key] = value
                } else if Self.choices[key]?.contains(value) == true {
                    sanitized[key] = value
                } else if Self.pathKeys.contains(key) && (value.isEmpty || value.hasPrefix("/")) {
                    sanitized[key] = value
                }
            }
            settings.overrides = sanitized
        }
        saveSettings()
    }

    func userContentController(_ userContentController: WKUserContentController, didReceive message: WKScriptMessage) {
        guard let msg = message.body as? [String: Any], let action = msg["action"] as? String else { return }
        switch action {
        case "ready": sendInitialState()
        case "save":
            if let data = msg["state"] as? [String: Any] { updateSettings(data) }
        case "pickGame": chooseGame()
        case "pickPath":
            if let key = msg["key"] as? String, Self.pathKeys.contains(key) {
                choosePath(key: key, file: msg["file"] as? Bool ?? false)
            }
        case "launch":
            if let data = msg["state"] as? [String: Any] { updateSettings(data) }
            startGame()
        default: break
        }
    }

    private func chooseGame() {
        let panel = NSOpenPanel()
        panel.title = "Choose an Xbox Series executable"
        panel.message = "Select game_scarlett_master.exe or another supported .exe"
        panel.allowedContentTypes = [UTType(filenameExtension: "exe") ?? .data]
        panel.canChooseDirectories = false
        panel.allowsOtherFileTypes = false
        if !settings.gamePath.isEmpty {
            panel.directoryURL = URL(fileURLWithPath: settings.gamePath).deletingLastPathComponent()
        }
        if panel.runModal() == .OK, let chosen = panel.url {
            settings.gamePath = chosen.path
            saveSettings()
            invoke("macboxGamePath", values: [settings.gamePath, hasMod])
        }
    }

    private func choosePath(key: String, file: Bool) {
        let panel = NSOpenPanel()
        panel.title = "Select " + key
        panel.canChooseDirectories = !file
        panel.canChooseFiles = file
        panel.canCreateDirectories = true
        if panel.runModal() == .OK, let chosen = panel.url {
            settings.overrides[key] = chosen.path
            saveSettings()
            invoke("macboxPath", values: [key, chosen.path])
        }
    }

    private func startGame() {
        if launching { return }
        guard !settings.gamePath.isEmpty,
              FileManager.default.fileExists(atPath: settings.gamePath),
              URL(fileURLWithPath: settings.gamePath).pathExtension.lowercased() == "exe" else {
            setError("Choose an existing .exe game file before launching.")
            return
        }
        guard Self.presets.contains(settings.preset) else {
            setError("Invalid performance preset.")
            return
        }

        var args = [root.appendingPathComponent("macbox.sh").path,
                    "run", "--preset", settings.preset]
        var env = ProcessInfo.processInfo.environment
        // The menu is authoritative: environment flags from a past shell must
        // not silently re-enable third-party DLL loading.
        env["MACBOX_SHVI"] = settings.overrides["shvi"] == "1" ? "1" : "0"
        // Explicitly suppress title-triggered restarts unless the user opts in.
        // Otherwise an in-title exit can spawn another Wine runner indefinitely.
        env["MACBOX_TITLE_RELAUNCH"] = settings.overrides["titleRelaunch"] == "1" ? "1" : "0"
        env.removeValue(forKey: "MACBOX_TITLE_RELAUNCH_COUNT")
        // The saved menu choice overrides inherited shell upscaler settings.
        // "Off" must disable the native MetalFX provider, not select temporal.
        let upscaler = settings.overrides["upscale"] ?? "temporal"
        env["MACBOX_FIDELITYFX_METALFX"] = upscaler
        env["MACBOX_FIDELITYFX_SPATIAL"] = upscaler == "0" ? "0" : "1"
        for (key, value) in settings.overrides.sorted(by: { $0.key < $1.key }) {
            guard key != "shvi" else { continue }
            switch key {
            case "fg": args.append(value == "1" ? "--fg" : "--no-fg")
            case "fullscreen": args.append(value == "1" ? "--fullscreen" : "--no-fullscreen")
            case "hud": args.append(value == "1" ? "--fps-hud" : "--no-fps-hud")
            case "retina": args.append(value == "1" ? "--retina" : "--no-retina")
            case "rtCompress": args.append(value == "1" ? "--rt-compress" : "--no-rt-compress")
            case "paired": args.append(value == "1" ? "--paired-waves" : "--no-paired-waves")
            case "fault": args.append(value == "1" ? "--fault-tracking" : "--no-fault-tracking")
            case "readWatch": args.append(value == "1" ? "--read-watch" : "--no-read-watch")
            case "gpuDebug": if value == "1" { args.append("--gpu-debug") }
            case "diagnostics": if value == "1" { args.append("--diagnostics") }
            case "prewarm": if value == "1" { args.append("--prewarm") }
            case "mute": if value == "1" { args.append("--mute") }
            case "steerRamp": args.append(value == "1" ? "--steer-ramp" : "--no-steer-ramp")
            case "hwRT": env["MACBOX_METAL_HW_RT"] = value
            case "gpu": args += ["--gpu", value]
            case "console": args += ["--console", value]
            case "window": args += ["--window", value]
            case "renderScale": if value != "Auto" { args += ["--render-scale", value] }
            case "texDim": args += ["--max-tex-dim", value]
            case "serialCompute": args += ["--serial-compute", value]
            case "fastIR": args += ["--fast-ir", value]
            case "texback": args += ["--texback", value]
            case "workers": args += ["--dstorage-workers", value]
            case "keymap": args += ["--keymap", value]
            case "mouseSens": args += ["--mouse-sens", value]
            case "mouseDeadzone": args += ["--mouse-deadzone", value]
            case "stats": args += ["--stats", value]
            case "log": args += ["--log", value]
            case "cacheDir": if !value.isEmpty { args += ["--cache-dir", value] }
            case "metalCache": if !value.isEmpty { args += ["--metal-cache", value] }
            case "dataDir": if !value.isEmpty { args += ["--data-dir", value] }
            case "gameDir": if !value.isEmpty { args += ["--game-dir", value] }
            case "configFile": if !value.isEmpty { args += ["--config", value] }
            case "shaderDir": if !value.isEmpty { args += ["--shader-dir", value] }
            default: continue
            }
        }
        args.append(settings.gamePath)
        saveSettings()

        let process = Process()
        process.executableURL = URL(fileURLWithPath: "/bin/sh")
        process.arguments = args
        process.currentDirectoryURL = root
        process.environment = env
        process.standardOutput = FileHandle.standardOutput
        process.standardError = FileHandle.standardError
        process.standardInput = FileHandle.standardInput
        do {
            launching = true
            // The window handoff is visual only. Retain this native process
            // until the child exits, so Ctrl+C, normal exit and ownership of
            // the game process don't disappear with the launcher.
            process.terminationHandler = { [weak self] finished in
                DispatchQueue.main.async {
                    guard let self else { return }
                    switch finished.terminationReason {
                    case .uncaughtSignal:
                        NSLog("MacBox game runner terminated by signal %d (PID %d)", finished.terminationStatus, finished.processIdentifier)
                    case .exit:
                        NSLog("MacBox game runner exited with status %d (PID %d)", finished.terminationStatus, finished.processIdentifier)
                    @unknown default:
                        NSLog("MacBox game runner ended with status %d (PID %d)", finished.terminationStatus, finished.processIdentifier)
                    }
                    self.gameProcess = nil
                    NSApp.terminate(nil)
                }
            }
            try process.run()
            gameProcess = process
            window.orderOut(nil)
        } catch {
            launching = false
            setError("Could not launch MacBox: " + error.localizedDescription)
        }
    }

    @objc private func controllerConnected(_ notification: Notification) {
        if let device = notification.object as? GCController {
            configureController(device)
        }
    }

    private func configureController(_ controller: GCController) {
        guard let pad = controller.extendedGamepad else { return }
        let send: (String) -> Void = { [weak self] command in
            DispatchQueue.main.async { [weak self] in
                self?.invoke("macboxController", values: [command])
            }
        }
        func map(_ button: GCControllerButtonInput, _ command: String) {
            button.pressedChangedHandler = { _, _, pressed in
                if pressed { send(command) }
            }
        }
        map(pad.dpad.up, "up")
        map(pad.dpad.down, "down")
        map(pad.dpad.left, "left")
        map(pad.dpad.right, "right")
        map(pad.buttonA, "select")
        map(pad.buttonB, "back")
        map(pad.leftShoulder, "previousTab")
        map(pad.rightShoulder, "nextTab")

        // Left stick is useful on controllers without a comfortable D-pad.
        var lastX = 0, lastY = 0
        pad.leftThumbstick.valueChangedHandler = { _, x, y in
            let nextX = x > 0.7 ? 1 : (x < -0.7 ? -1 : 0)
            let nextY = y > 0.7 ? 1 : (y < -0.7 ? -1 : 0)
            if nextY != lastY && nextY != 0 { send(nextY > 0 ? "up" : "down") }
            if nextX != lastX && nextX != 0 { send(nextX > 0 ? "right" : "left") }
            lastX = nextX
            lastY = nextY
        }
    }
}

let args = CommandLine.arguments
guard args.count >= 2 else {
    fputs("Usage: macbox-launcher /path/to/macbox-gdk [optional-title.exe]\n", stderr)
    exit(2)
}
let root = URL(fileURLWithPath: args[1], isDirectory: true)
let game = args.count > 2 ? args[2] : nil
let app = NSApplication.shared
private let delegate = Launcher(root: root, initialGame: game)
app.delegate = delegate
app.run()
