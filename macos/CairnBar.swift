// cairn's menu bar icon. The daemon starts it with the path of its status file; it shows
// how many sessions share the daemon and each graph's size and growth today, and quits
// when the daemon is gone.
import AppKit

let statusPath = CommandLine.arguments.count > 1 ? CommandLine.arguments[1] : ""

final class Bar: NSObject {
    let item = NSStatusBar.system.statusItem(withLength: NSStatusItem.variableLength)

    override init() {
        super.init()
        item.button?.image = cairnIcon()
        refresh()
        Timer.scheduledTimer(withTimeInterval: 5, repeats: true) { _ in self.refresh() }
    }

    func refresh() {
        guard let data = FileManager.default.contents(atPath: statusPath),
              let s = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
              let pid = s["pid"] as? Int32, kill(pid, 0) == 0
        else { NSApp.terminate(nil); return }
        let sessions = s["sessions"] as? Int ?? 0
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
