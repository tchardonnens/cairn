// cairn's menu bar icon. The daemon starts it with the path of its status file. The menu
// shows how many sessions share the daemon and, per graph, its size and growth today,
// with export and backup actions. It quits when the daemon is gone.
import AppKit
import UniformTypeIdentifiers

let statusPath = CommandLine.arguments.count > 1 ? CommandLine.arguments[1] : ""

struct Graph {
    let name: String, path: String, bytes: Int64
    let facts: Int, today: Int, entities: Int, updated: Date?
    init(_ g: [String: Any]) {
        name = g["name"] as? String ?? "graph"
        path = g["path"] as? String ?? ""
        bytes = (g["bytes"] as? NSNumber)?.int64Value ?? 0
        facts = g["facts"] as? Int ?? 0
        today = g["facts_today"] as? Int ?? 0
        entities = g["entities"] as? Int ?? 0
        updated = (g["updated_at"] as? Double).map { Date(timeIntervalSince1970: $0) }
    }
    /// `<project>/.cairn/graph.db` lives in a project; anything else is a shared graph.
    var project: String? {
        let dir = (path as NSString).deletingLastPathComponent
        return (dir as NSString).lastPathComponent == ".cairn" ? (dir as NSString).deletingLastPathComponent : nil
    }
}

final class Bar: NSObject, NSMenuDelegate {
    let item = NSStatusBar.system.statusItem(withLength: NSStatusItem.variableLength)
    var status: [String: Any] = [:]
    var busy: String? // shown while an export or backup runs

    override init() {
        super.init()
        item.button?.image = cairnIcon()
        item.button?.toolTip = "cairn"
        let menu = NSMenu()
        menu.delegate = self
        item.menu = menu
        poll()
        Timer.scheduledTimer(withTimeInterval: 5, repeats: true) { _ in self.poll() }
    }

    func poll() {
        guard let data = FileManager.default.contents(atPath: statusPath),
              let s = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
              let pid = s["pid"] as? Int32, kill(pid, 0) == 0
        else { NSApp.terminate(nil); return }
        status = s
    }

    // Rebuilt each time it opens, so it always shows the latest status.
    func menuNeedsUpdate(_ menu: NSMenu) {
        poll()
        menu.removeAllItems()
        handlers.removeAll()
        let sessions = status["sessions"] as? Int ?? 0
        let version = status["version"] as? String ?? ""
        menu.addItem(header("cairn", detail: "v\(version)"))
        menu.addItem(row("\(sessions) active session\(sessions == 1 ? "" : "s")",
                         symbol: sessions > 0 ? "circle.fill" : "circle", tint: sessions > 0 ? .systemGreen : .tertiaryLabelColor))
        if let embedder = status["embedder"] as? String {
            menu.addItem(row("Embedder: \(embedder)", symbol: "cpu", tint: .secondaryLabelColor))
        }
        if let busy { menu.addItem(row(busy, symbol: "hourglass", tint: .secondaryLabelColor)) }

        let graphs = (status["graphs"] as? [[String: Any]] ?? []).map(Graph.init)
        menu.addItem(.separator())
        if graphs.isEmpty {
            menu.addItem(row("No graph open yet", symbol: "tray", tint: .tertiaryLabelColor))
        }
        for g in graphs {
            let size = ByteCountFormatter.string(fromByteCount: g.bytes, countStyle: .file)
            let title = NSMutableAttributedString(string: g.name, attributes: [.font: NSFont.menuFont(ofSize: 0)])
            title.append(NSAttributedString(string: "  \(size)", attributes: [
                .font: NSFont.menuFont(ofSize: 0), .foregroundColor: NSColor.secondaryLabelColor]))
            let gi = NSMenuItem(title: g.name, action: nil, keyEquivalent: "")
            gi.attributedTitle = title
            gi.image = symbol(g.project == nil ? "globe" : "folder", .labelColor)
            gi.submenu = graphMenu(g)
            menu.addItem(gi)
            var line = "\(g.facts) facts · \(g.entities) entities"
            if g.today > 0 { line += " · +\(g.today) today" }
            menu.addItem(detail(line))
            if let u = g.updated { menu.addItem(detail("updated \(relative(u))")) }
        }

        menu.addItem(.separator())
        if let dir = status["data_dir"] as? String {
            menu.addItem(action("Open Data Folder", symbol: "folder") { NSWorkspace.shared.open(URL(fileURLWithPath: dir)) })
        }
        menu.addItem(action("Hide Icon", symbol: "eye.slash") { NSApp.terminate(nil) })
    }

    func graphMenu(_ g: Graph) -> NSMenu {
        let m = NSMenu()
        m.autoenablesItems = false
        m.addItem(detail(g.path))
        m.addItem(.separator())
        m.addItem(action("Export as Zip…", symbol: "archivebox") { self.exportZip(g) })
        m.addItem(action("Export as JSON Lines…", symbol: "doc.text") { self.exportJSONL(g) })
        m.addItem(action("Back Up Now", symbol: "clock.arrow.circlepath") { self.backup(g) })
        m.addItem(.separator())
        m.addItem(action("Show in Finder", symbol: "magnifyingglass") {
            NSWorkspace.shared.activateFileViewerSelecting([URL(fileURLWithPath: g.path)])
        })
        if let p = g.project {
            m.addItem(action("Open Project Folder", symbol: "folder") { NSWorkspace.shared.open(URL(fileURLWithPath: p)) })
        }
        m.addItem(action("Copy Path", symbol: "doc.on.doc") {
            NSPasteboard.general.clearContents()
            NSPasteboard.general.setString(g.path, forType: .string)
        })
        return m
    }

    // MARK: actions

    func exportZip(_ g: Graph) {
        guard let url = savePanel(name: "\(g.name)-\(today()).zip", type: .zip) else { return }
        run(g, ["export", "--out", url.path], doing: "Exporting \(g.name)…") { ok, _ in
            if ok { NSWorkspace.shared.activateFileViewerSelecting([url]) }
        }
    }

    func exportJSONL(_ g: Graph) {
        guard let url = savePanel(name: "\(g.name)-\(today()).jsonl", type: UTType(filenameExtension: "jsonl") ?? .json)
        else { return }
        run(g, ["export", "--out", url.path], doing: "Exporting \(g.name)…") { ok, _ in
            if ok { NSWorkspace.shared.activateFileViewerSelecting([url]) }
        }
    }

    func backup(_ g: Graph) {
        run(g, ["backup", "now"], doing: "Backing up \(g.name)…") { ok, out in
            // `cairn backup now` prints "saved <path>".
            if ok, out.hasPrefix("saved ") {
                let path = String(out.dropFirst(6)).trimmingCharacters(in: .whitespacesAndNewlines)
                NSWorkspace.shared.activateFileViewerSelecting([URL(fileURLWithPath: path)])
            }
        }
    }

    /// Run the cairn CLI against one graph, off the main thread; errors open an alert.
    func run(_ g: Graph, _ args: [String], doing: String, done: @escaping (Bool, String) -> Void) {
        guard let exe = status["exe"] as? String else { return }
        busy = doing
        DispatchQueue.global().async {
            let p = Process()
            p.executableURL = URL(fileURLWithPath: exe)
            p.arguments = args
            var env = ProcessInfo.processInfo.environment
            env["CAIRN_DB"] = g.path
            if let proj = g.project { env["CAIRN_PROJECT_DIR"] = proj }
            p.environment = env
            let out = Pipe(), err = Pipe()
            p.standardOutput = out
            p.standardError = err
            var ok = false
            do { try p.run(); p.waitUntilExit(); ok = p.terminationStatus == 0 } catch {}
            let stdout = String(decoding: out.fileHandleForReading.readDataToEndOfFile(), as: UTF8.self)
            let stderr = String(decoding: err.fileHandleForReading.readDataToEndOfFile(), as: UTF8.self)
            DispatchQueue.main.async {
                self.busy = nil
                if !ok {
                    let a = NSAlert()
                    a.messageText = "cairn \(args.first ?? "") failed"
                    a.informativeText = stderr.isEmpty ? stdout : stderr
                    NSApp.activate(ignoringOtherApps: true)
                    a.runModal()
                }
                done(ok, stdout)
            }
        }
    }

    func savePanel(name: String, type: UTType) -> URL? {
        let panel = NSSavePanel()
        panel.nameFieldStringValue = name
        panel.allowedContentTypes = [type]
        panel.directoryURL = FileManager.default.urls(for: .downloadsDirectory, in: .userDomainMask).first
        NSApp.activate(ignoringOtherApps: true)
        return panel.runModal() == .OK ? panel.url : nil
    }

    // MARK: menu items

    var handlers: [() -> Void] = []
    func action(_ title: String, symbol name: String, _ run: @escaping () -> Void) -> NSMenuItem {
        let i = NSMenuItem(title: title, action: #selector(fire(_:)), keyEquivalent: "")
        i.target = self
        i.tag = handlers.count
        handlers.append(run)
        i.image = symbol(name, .labelColor)
        return i
    }
    @objc func fire(_ sender: NSMenuItem) { handlers[sender.tag]() }

    func header(_ title: String, detail: String) -> NSMenuItem {
        let s = NSMutableAttributedString(string: title, attributes: [.font: NSFont.boldSystemFont(ofSize: 13)])
        s.append(NSAttributedString(string: "  \(detail)", attributes: [
            .font: NSFont.systemFont(ofSize: 11), .foregroundColor: NSColor.secondaryLabelColor]))
        let i = NSMenuItem(title: title, action: nil, keyEquivalent: "")
        i.attributedTitle = s
        i.image = cairnIcon()
        i.isEnabled = false
        return i
    }

    func row(_ title: String, symbol name: String, tint: NSColor) -> NSMenuItem {
        let i = NSMenuItem(title: title, action: nil, keyEquivalent: "")
        i.attributedTitle = NSAttributedString(string: title, attributes: [.font: NSFont.menuFont(ofSize: 0), .foregroundColor: NSColor.labelColor])
        i.image = symbol(name, tint, size: 9)
        i.isEnabled = false
        return i
    }

    func detail(_ text: String) -> NSMenuItem {
        let i = NSMenuItem(title: text, action: nil, keyEquivalent: "")
        i.attributedTitle = NSAttributedString(string: text, attributes: [
            .font: NSFont.systemFont(ofSize: 11), .foregroundColor: NSColor.secondaryLabelColor])
        i.isEnabled = false
        return i
    }

    func symbol(_ name: String, _ tint: NSColor, size: CGFloat = 13) -> NSImage? {
        let cfg = NSImage.SymbolConfiguration(pointSize: size, weight: .regular)
            .applying(.init(paletteColors: [tint]))
        return NSImage(systemSymbolName: name, accessibilityDescription: nil)?.withSymbolConfiguration(cfg)
    }

    func relative(_ d: Date) -> String {
        let f = RelativeDateTimeFormatter()
        f.unitsStyle = .full
        return f.localizedString(for: d, relativeTo: Date())
    }

    func today() -> String {
        let f = DateFormatter()
        f.dateFormat = "yyyy-MM-dd"
        return f.string(from: Date())
    }
}

/// A cairn: three stacked stones, drawn as a template image so the menu bar tints it.
func cairnIcon() -> NSImage {
    let img = NSImage(size: NSSize(width: 18, height: 18), flipped: false) { _ in
        NSColor.black.setFill()
        for r in [NSRect(x: 2, y: 1.5, width: 14, height: 5.5),   // base
                  NSRect(x: 4, y: 7.5, width: 10, height: 4.5),   // middle
                  NSRect(x: 6.5, y: 12.5, width: 5.5, height: 4)] // top
        {
            NSBezierPath(ovalIn: r).fill()
        }
        return true
    }
    img.isTemplate = true
    img.accessibilityDescription = "cairn"
    return img
}

let app = NSApplication.shared
app.setActivationPolicy(.accessory) // menu bar only: no Dock icon
let bar = Bar()
app.run()
