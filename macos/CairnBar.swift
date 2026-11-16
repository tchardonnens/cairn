// cairn's menu bar icon. The daemon starts it with the path of its status file; it shows
// how many sessions share the daemon and each graph's size and growth today, and quits
// when the daemon is gone.
import AppKit

let statusPath = CommandLine.arguments.count > 1 ? CommandLine.arguments[1] : ""

final class Bar: NSObject {
    let item = NSStatusBar.system.statusItem(withLength: NSStatusItem.variableLength)

    override init() {
        super.init()
        item.button?.image = NSImage(systemSymbolName: "square.stack.3d.up", accessibilityDescription: "cairn")
        item.button?.imagePosition = .imageLeading
        refresh()
        Timer.scheduledTimer(withTimeInterval: 5, repeats: true) { _ in self.refresh() }
    }

    func refresh() {
        guard let data = FileManager.default.contents(atPath: statusPath),
              let s = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
              let pid = s["pid"] as? Int32, kill(pid, 0) == 0
        else { NSApp.terminate(nil); return }
        let sessions = s["sessions"] as? Int ?? 0
        item.button?.title = " \(sessions)"
        let menu = NSMenu()
        menu.autoenablesItems = false
        menu.addItem(withTitle: "cairn: \(sessions) session\(sessions == 1 ? "" : "s")", action: nil, keyEquivalent: "")
        menu.addItem(.separator())
        for g in s["graphs"] as? [[String: Any]] ?? [] {
            let size = ByteCountFormatter.string(fromByteCount: g["bytes"] as? Int64 ?? 0, countStyle: .file)
            let name = g["name"] as? String ?? "?"
            let facts = g["facts"] as? Int ?? 0
            let today = g["facts_today"] as? Int ?? 0
            let row = menu.addItem(withTitle: "\(name): \(size), \(facts) facts, +\(today) today", action: nil, keyEquivalent: "")
            row.toolTip = g["path"] as? String
        }
        menu.addItem(.separator())
        let hide = menu.addItem(withTitle: "Hide until the daemon restarts", action: #selector(NSApplication.terminate(_:)), keyEquivalent: "")
        hide.target = NSApp
        item.menu = menu
    }
}

let app = NSApplication.shared
app.setActivationPolicy(.accessory) // menu bar only: no Dock icon
let bar = Bar()
app.run()
