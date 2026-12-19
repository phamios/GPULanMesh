// LanMesh.app — menu bar launcher for the lanmesh node.
// Bundle layout (built by scripts/build-macos-app.sh):
//   Contents/MacOS/LanMesh            this launcher
//   Contents/MacOS/lanmesh-node       the Rust node (universal; not "lanmesh": APFS is case-insensitive)
//   Contents/Resources/llama/         llama.cpp (llama-server, ggml-rpc-server, dylibs)
//   Contents/Resources/cluster-secret.txt, llama-tag.txt
// Data lives in ~/.lanmesh (same folder as the script installer, so both share config, models and node id).
import AppKit
import ServiceManagement

let fm = FileManager.default
let dataDir = fm.homeDirectoryForCurrentUser.appendingPathComponent(".lanmesh")
let configURL = dataDir.appendingPathComponent("lanmesh.toml")
let logURL = dataDir.appendingPathComponent("lanmesh.log")
let modelsURL = dataDir.appendingPathComponent("models")
let legacyAgent = fm.homeDirectoryForCurrentUser.appendingPathComponent("Library/LaunchAgents/com.lanmesh.node.plist")
let res = Bundle.main.resourceURL!
let nodeBin = Bundle.main.bundleURL.appendingPathComponent("Contents/MacOS/lanmesh-node")
let bundledLlama = res.appendingPathComponent("llama")

// MARK: - small helpers

@discardableResult
func sh(_ exe: String, _ args: [String]) -> (Int32, String) {
    let p = Process()
    p.executableURL = URL(fileURLWithPath: exe)
    p.arguments = args
    let pipe = Pipe()
    p.standardOutput = pipe
    p.standardError = pipe
    do { try p.run() } catch { return (-1, "\(error)") }
    let out = pipe.fileHandleForReading.readDataToEndOfFile()
    p.waitUntilExit()
    return (p.terminationStatus, String(decoding: out, as: UTF8.self))
}

func tomlString(_ s: String) -> String {
    "\"" + s.replacingOccurrences(of: "\\", with: "\\\\").replacingOccurrences(of: "\"", with: "\\\"") + "\""
}

/// Set `key = value` inside `section` ("" = top level, before the first [table]).
func setTomlKey(_ text: String, section: String, key: String, value: String) -> String {
    var lines = text.components(separatedBy: "\n")
    var current = ""
    var sectionStart: Int? = section.isEmpty ? -1 : nil
    for (i, line) in lines.enumerated() {
        let t = line.trimmingCharacters(in: .whitespaces)
        if t.hasPrefix("[") {
            if current == section, sectionStart != nil {  // leaving the section without finding the key
                lines.insert("\(key) = \(value)", at: i)
                return lines.joined(separator: "\n")
            }
            current = t.trimmingCharacters(in: CharacterSet(charactersIn: "[] "))
            if current == section { sectionStart = i }
            continue
        }
        if current == section, sectionStart != nil,
           t.hasPrefix(key), t.dropFirst(key.count).trimmingCharacters(in: .whitespaces).hasPrefix("=") {
            let comment = line.range(of: " #").map { "   " + line[$0.lowerBound...].trimmingCharacters(in: .whitespaces) } ?? ""
            lines[i] = "\(key) = \(value)\(comment)"
            return lines.joined(separator: "\n")
        }
    }
    if let s = sectionStart { lines.insert("\(key) = \(value)", at: s + 1) }
    else { lines.append(contentsOf: ["", "[\(section)]", "\(key) = \(value)"]) }
    return lines.joined(separator: "\n")
}

func apiPort() -> Int {
    guard let text = try? String(contentsOf: configURL, encoding: .utf8),
          let r = text.range(of: #"api_listen\s*=\s*"[^"]*:(\d+)""#, options: .regularExpression)
    else { return 47811 }
    let m = String(text[r])
    return Int(m.split(separator: ":").last!.filter(\.isNumber)) ?? 47811
}

func alert(_ title: String, _ text: String, buttons: [String] = ["OK"]) -> Int {
    NSApp.activate(ignoringOtherApps: true)
    let a = NSAlert()
    a.messageText = title
    a.informativeText = text
    buttons.forEach { a.addButton(withTitle: $0) }
    return a.runModal().rawValue - NSApplication.ModalResponse.alertFirstButtonReturn.rawValue
}

// MARK: - app

final class AppDelegate: NSObject, NSApplicationDelegate, NSMenuDelegate {
    let item = NSStatusBar.system.statusItem(withLength: NSStatusItem.variableLength)
    let menu = NSMenu()
    let statusLine = NSMenuItem(title: "Đang khởi động…", action: nil, keyEquivalent: "")
    let peersLine = NSMenuItem(title: "", action: nil, keyEquivalent: "")
    let modelsLine = NSMenuItem(title: "", action: nil, keyEquivalent: "")
    let sharingItem = NSMenuItem(title: "Chia sẻ CPU/GPU của máy này", action: #selector(toggleSharing), keyEquivalent: "")
    let loginItem = NSMenuItem(title: "Mở cùng macOS", action: #selector(toggleLogin), keyEquivalent: "")

    var node: Process?
    var quitting = false
    var restarting = false
    var external = false          // another lanmesh already serves the port (not our child)
    var backoff = 2.0
    var startedAt = Date()
    var last: [String: Any] = [:]
    var models: [String] = []
    var timer: Timer?

    var base: String { "http://127.0.0.1:\(apiPort())" }

    func applicationDidFinishLaunching(_ n: Notification) {
        let others = NSRunningApplication.runningApplications(withBundleIdentifier: Bundle.main.bundleIdentifier!)
            .filter { $0 != .current }
        if !others.isEmpty { NSApp.terminate(nil); return }

        if Bundle.main.bundlePath.contains("/AppTranslocation/") { moveToApplications(); return }
        // Downloaded zips mark every file as quarantined; the node starts llama.cpp binaries from the bundle.
        sh("/usr/bin/xattr", ["-dr", "com.apple.quarantine", Bundle.main.bundlePath])

        do { try prepare() } catch {
            _ = alert("LanMesh không khởi động được", "\(error.localizedDescription)")
            NSApp.terminate(nil); return
        }
        buildMenu()
        startNode()
        timer = Timer.scheduledTimer(withTimeInterval: 3, repeats: true) { [weak self] _ in self?.poll() }
        poll()

        if !UserDefaults.standard.bool(forKey: "didFirstRun") {
            UserDefaults.standard.set(true, forKey: "didFirstRun")
            try? SMAppService.mainApp.register()
            DispatchQueue.main.asyncAfter(deadline: .now() + 4) { self.openDashboard() }
        }
    }

    // MARK: setup

    func moveToApplications() {
        let pick = alert("Chuyển LanMesh vào thư mục Applications",
                         "macOS đang chạy app từ một bản sao tạm chỉ-đọc. Để LanMesh chạy được, hãy chuyển app vào Applications.",
                         buttons: ["Chuyển và mở lại", "Thoát"])
        guard pick == 0 else { NSApp.terminate(nil); return }
        let candidates = [URL(fileURLWithPath: "/Applications"), fm.homeDirectoryForCurrentUser.appendingPathComponent("Applications")]
        for dir in candidates {
            let dest = dir.appendingPathComponent("LanMesh.app")
            try? fm.createDirectory(at: dir, withIntermediateDirectories: true)
            try? fm.removeItem(at: dest)
            if (try? fm.copyItem(at: Bundle.main.bundleURL, to: dest)) != nil {
                sh("/usr/bin/xattr", ["-dr", "com.apple.quarantine", dest.path])
                sh("/usr/bin/open", ["-n", dest.path])
                NSApp.terminate(nil); return
            }
        }
        _ = alert("Không chuyển được", "Hãy tự kéo LanMesh.app vào thư mục Applications rồi mở lại.")
        NSApp.terminate(nil)
    }

    func prepare() throws {
        try fm.createDirectory(at: modelsURL, withIntermediateDirectories: true)

        // Replace the background service left by "Install LanMesh.command": the app runs the node now.
        if fm.fileExists(atPath: legacyAgent.path) {
            sh("/bin/launchctl", ["bootout", "gui/\(getuid())/com.lanmesh.node"])
            try? fm.removeItem(at: legacyAgent)
            Thread.sleep(forTimeInterval: 1.5)
        }

        if !fm.fileExists(atPath: configURL.path) {
            let (code, out) = sh(nodeBin.path, ["init", "-c", configURL.path])
            if code != 0 { throw NSError(domain: "LanMesh", code: 1, userInfo: [NSLocalizedDescriptionKey: "lanmesh init: \(out)"]) }
        }
        var text = try String(contentsOf: configURL, encoding: .utf8)

        // The cluster secret baked into this build wins once (also fixes machines that had another secret).
        if let secret = try? String(contentsOf: res.appendingPathComponent("cluster-secret.txt"), encoding: .utf8)
            .trimmingCharacters(in: .whitespacesAndNewlines), !secret.isEmpty,
           UserDefaults.standard.string(forKey: "appliedSecret") != secret {
            text = setTomlKey(text, section: "", key: "secret", value: tomlString(secret))
            UserDefaults.standard.set(secret, forKey: "appliedSecret")
        }

        // Use the bundled llama.cpp (same build on every machine). Intel Macs have none: share nothing,
        // but still use the mesh through the gateway.
        let hasBundled = fm.fileExists(atPath: bundledLlama.appendingPathComponent("llama-server").path)
        var isAppleSilicon = false
        #if arch(arm64)
        isAppleSilicon = true
        #endif
        let usable = hasBundled && isAppleSilicon
        if usable {
            text = setTomlKey(text, section: "", key: "llama_bin_dir", value: tomlString(bundledLlama.path))
        } else if !fm.fileExists(atPath: dataDir.appendingPathComponent("llama/llama-server").path) {
            text = setTomlKey(text, section: "sharing", key: "enabled", value: "false")
        }
        try text.write(to: configURL, atomically: true, encoding: .utf8)

        // Keep the log from growing forever.
        if let size = (try? fm.attributesOfItem(atPath: logURL.path))?[.size] as? Int, size > 20_000_000 {
            try? fm.removeItem(at: logURL)
        }
    }

    func buildMenu() {
        let img = NSImage(systemSymbolName: "point.3.filled.connected.trianglepath.dotted", accessibilityDescription: "LanMesh")
        img?.isTemplate = true
        item.button?.image = img
        menu.delegate = self
        menu.autoenablesItems = false
        for i in [statusLine, peersLine, modelsLine] { i.isEnabled = false; menu.addItem(i) }
        menu.addItem(.separator())
        add("Mở Dashboard", #selector(openDashboard), "d")
        add("Sao chép lệnh dùng với Claude Code", #selector(copyClaudeEnv), "c")
        menu.addItem(.separator())
        sharingItem.target = self
        menu.addItem(sharingItem)
        loginItem.target = self
        menu.addItem(loginItem)
        menu.addItem(.separator())
        add("Mở thư mục models", #selector(openModels), "")
        add("Sửa cấu hình (lanmesh.toml)", #selector(editConfig), "")
        add("Xem log", #selector(openLog), "l")
        add("Khởi động lại node", #selector(restartNode), "r")
        menu.addItem(.separator())
        add("Thoát LanMesh", #selector(quit), "q")
        item.menu = menu
    }

    func add(_ title: String, _ sel: Selector, _ key: String) {
        let i = NSMenuItem(title: title, action: sel, keyEquivalent: key)
        i.target = self
        menu.addItem(i)
    }

    func menuWillOpen(_ m: NSMenu) {
        loginItem.state = SMAppService.mainApp.status == .enabled ? .on : .off
        poll()
    }

    // MARK: node process

    func healthy() -> Bool {
        var ok = false
        let sem = DispatchSemaphore(value: 0)
        var req = URLRequest(url: URL(string: base + "/health")!)
        req.timeoutInterval = 1.5
        URLSession.shared.dataTask(with: req) { _, r, _ in
            ok = (r as? HTTPURLResponse)?.statusCode == 200
            sem.signal()
        }.resume()
        sem.wait()
        return ok
    }

    func startNode() {
        guard node == nil, !quitting else { return }
        if healthy() { external = true; return }  // someone else (e.g. a terminal `lanmesh run`) serves it
        external = false
        if !fm.fileExists(atPath: logURL.path) { fm.createFile(atPath: logURL.path, contents: nil) }
        guard let log = try? FileHandle(forWritingTo: logURL) else { return }
        log.seekToEndOfFile()
        let p = Process()
        p.executableURL = nodeBin
        p.arguments = ["run", "-c", configURL.path]
        p.currentDirectoryURL = dataDir
        p.standardOutput = log
        p.standardError = log
        p.terminationHandler = { [weak self] proc in
            DispatchQueue.main.async { self?.nodeExited(proc) }
        }
        do {
            try p.run()
            node = p
            startedAt = Date()
        } catch {
            statusLine.title = "● Lỗi: \(error.localizedDescription)"
        }
    }

    func nodeExited(_ p: Process) {
        guard p === node else { return }
        node = nil
        if quitting { return }
        if restarting { restarting = false; startNode(); return }
        // Crashed: restart with backoff (reset once it has stayed up for a minute).
        backoff = Date().timeIntervalSince(startedAt) > 60 ? 2 : min(backoff * 2, 60)
        statusLine.title = "● Node dừng (mã \(p.terminationStatus)), khởi động lại sau \(Int(backoff))s"
        DispatchQueue.main.asyncAfter(deadline: .now() + backoff) { [weak self] in self?.startNode() }
    }

    func stopNode(then: @escaping () -> Void) {
        guard let p = node, p.isRunning else { then(); return }
        p.terminate()  // SIGTERM: lanmesh shuts down llama-server/rpc-server cleanly
        DispatchQueue.global().async {
            let deadline = Date().addingTimeInterval(15)
            while p.isRunning && Date() < deadline { Thread.sleep(forTimeInterval: 0.2) }
            if p.isRunning { kill(p.processIdentifier, SIGKILL) }
            DispatchQueue.main.async(execute: then)
        }
    }

    // MARK: status

    func poll() {
        get("/api/status") { [weak self] json in
            guard let self else { return }
            guard let json else {
                self.last = [:]
                if self.external { self.external = false; self.startNode() }
                if self.node != nil || !self.statusLine.title.hasPrefix("● Node dừng") {
                    self.statusLine.title = self.node == nil ? "● Không chạy" : "● Đang khởi động…"
                }
                self.peersLine.isHidden = true
                self.modelsLine.isHidden = true
                self.item.button?.appearsDisabled = true
                return
            }
            self.last = json
            let nodeInfo = json["node"] as? [String: Any] ?? [:]
            let name = nodeInfo["name"] as? String ?? ""
            let ip = (nodeInfo["ips"] as? [String])?.first ?? "127.0.0.1"
            let peers = (json["peers"] as? [Any])?.count ?? 0
            self.statusLine.title = "● Đang chạy — \(name) (\(ip))" + (self.external ? " · ngoài app" : "")
            self.peersLine.title = peers == 0 ? "Chưa thấy máy nào khác trong mạng LAN" : "Mạng LAN: \(peers) máy khác"
            self.peersLine.isHidden = false
            self.sharingItem.state = (nodeInfo["sharing"] as? Bool ?? false) ? .on : .off
            self.item.button?.appearsDisabled = false
        }
        get("/v1/models") { [weak self] json in
            guard let self, let data = json?["data"] as? [[String: Any]] else { return }
            self.models = data.compactMap { $0["id"] as? String }
            self.modelsLine.title = self.models.isEmpty ? "Chưa có model nào sẵn sàng" : "Model sẵn sàng: " + self.models.joined(separator: ", ")
            self.modelsLine.isHidden = false
        }
    }

    func get(_ path: String, _ done: @escaping ([String: Any]?) -> Void) {
        var req = URLRequest(url: URL(string: base + path)!)
        req.timeoutInterval = 2
        URLSession.shared.dataTask(with: req) { data, r, _ in
            let ok = (r as? HTTPURLResponse)?.statusCode == 200
            let json = ok ? data.flatMap { try? JSONSerialization.jsonObject(with: $0) as? [String: Any] } : nil
            DispatchQueue.main.async { done(json) }
        }.resume()
    }

    // MARK: actions

    @objc func openDashboard() { NSWorkspace.shared.open(URL(string: base)!) }

    @objc func copyClaudeEnv() {
        let model = models.first ?? "deepseek-v4-flash"
        let key = ((last["node"] as? [String: Any])?["api_key_required"] as? Bool ?? false) ? "<api_key>" : "lanmesh"
        let env = [
            ("ANTHROPIC_BASE_URL", base), ("ANTHROPIC_AUTH_TOKEN", key),
            ("ANTHROPIC_MODEL", model), ("ANTHROPIC_SMALL_FAST_MODEL", model),
            ("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1"), ("API_TIMEOUT_MS", "3000000"),
        ].map { "export \($0.0)=\"\($0.1)\"" }.joined(separator: "\n") + "\nclaude\n"
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(env, forType: .string)
        _ = alert("Đã sao chép", "Dán vào Terminal để chạy Claude Code qua LanMesh:\n\n" + env)
    }

    @objc func toggleSharing() {
        let on = sharingItem.state != .on
        var req = URLRequest(url: URL(string: base + "/api/sharing")!)
        req.httpMethod = "POST"
        req.setValue("application/json", forHTTPHeaderField: "Content-Type")
        req.httpBody = try? JSONSerialization.data(withJSONObject: ["enabled": on])
        URLSession.shared.dataTask(with: req) { _, _, _ in
            DispatchQueue.main.async { self.poll() }
        }.resume()
        // Persist the choice across restarts.
        if let text = try? String(contentsOf: configURL, encoding: .utf8) {
            try? setTomlKey(text, section: "sharing", key: "enabled", value: on ? "true" : "false")
                .write(to: configURL, atomically: true, encoding: .utf8)
        }
    }

    @objc func toggleLogin() {
        do {
            if SMAppService.mainApp.status == .enabled { try SMAppService.mainApp.unregister() }
            else { try SMAppService.mainApp.register() }
        } catch {
            _ = alert("Không đổi được", "\(error.localizedDescription)\nCó thể bật thủ công trong System Settings > General > Login Items.")
        }
        loginItem.state = SMAppService.mainApp.status == .enabled ? .on : .off
    }

    @objc func openModels() { NSWorkspace.shared.open(modelsURL) }
    @objc func editConfig() { sh("/usr/bin/open", ["-t", configURL.path]) }
    @objc func openLog() { sh("/usr/bin/open", ["-a", "Console", logURL.path]) }

    @objc func restartNode() {
        statusLine.title = "● Đang khởi động lại…"
        if node == nil { startNode(); return }
        restarting = true
        stopNode {}
    }

    @objc func quit() { NSApp.terminate(nil) }

    func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        quitting = true
        timer?.invalidate()
        guard node?.isRunning == true else { return .terminateNow }
        stopNode { NSApp.reply(toApplicationShouldTerminate: true) }
        return .terminateLater
    }
}

let app = NSApplication.shared
let delegate = AppDelegate()
app.delegate = delegate
app.setActivationPolicy(.accessory)
app.run()
