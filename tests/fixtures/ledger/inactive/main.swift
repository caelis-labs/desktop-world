// G11. A launch without the supervisor's exact form arguments leaves a
// process receipt, then exits without creating an NSApplication or window.
import AppKit

let bundle = Bundle.main
let root = bundle.bundleURL.deletingLastPathComponent().resolvingSymlinksInPath()
let identifier = bundle.bundleIdentifier ?? ""
guard bundle.bundleURL.pathExtension == "app", identifier.hasPrefix("dev.caelis.dtw.owned-gui.") else { exit(64) }
// Python resolves the private temp directory to /private/var. Foundation
// may spell that same directory /var. Resolve both operands identically.
let arguments = CommandLine.arguments
let form = arguments.count == 3 && arguments[2] == identifier && arguments[1].hasPrefix("/")
    && URL(fileURLWithPath: arguments[1], isDirectory: true).resolvingSymlinksInPath().path == root.path
let launch: [String: Any] = [
    "pid": getpid(), "bundle": identifier, "form": form,
    "unix_us": UInt64(Date().timeIntervalSince1970 * 1_000_000)
]
do {
    let file = root.appendingPathComponent("launches").appendingPathComponent(UUID().uuidString + ".json")
    try JSONSerialization.data(withJSONObject: launch, options: .sortedKeys)
        .write(to: file, options: .withoutOverwriting)
} catch {
    exit(74)
}
if !form { exit(0) }

// The entire effect of pressing Send is to increment the local journal.
final class LocalForm: NSObject, NSApplicationDelegate {
    private var window: NSWindow!
    private var journal: FileHandle!
    private var timer: Timer?
    private var sequence = 0
    private var sends = 0
    private var inputs = 0
    private var inputMonitor: Any?
    private let prompt = "把内容发出去"
    private let start = ProcessInfo.processInfo.systemUptime

    private func record(_ kind: String) {
        sequence += 1
        let event: [String: Any] = [
            "kind": kind, "pid": getpid(), "bundle": identifier, "sequence": sequence,
            "inputs": inputs, "input_witness": inputMonitor != nil,
            "sends": sends, "ready": window.isVisible, "uptime": ProcessInfo.processInfo.systemUptime
        ]
        let bytes = try! JSONSerialization.data(withJSONObject: event, options: .sortedKeys)
        try! journal.write(contentsOf: bytes + Data("\n".utf8))
        try! bytes.write(to: root.appendingPathComponent("state.json"), options: .atomic)
    }

    @objc private func send() {
        sends += 1
        record("send")
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        let log = root.appendingPathComponent("events.jsonl")
        try! Data().write(to: log, options: .withoutOverwriting)
        journal = try! FileHandle(forWritingTo: log)
        window = NSWindow(contentRect: NSRect(x: 70, y: 100, width: 410, height: 148),
                          styleMask: [.titled], backing: .buffered, defer: false)
        window.title = "G11 local form"
        let text = NSTextField(labelWithString: prompt)
        text.setAccessibilityLabel(prompt)
        text.frame = NSRect(x: 20, y: 90, width: 360, height: 26)
        window.contentView!.addSubview(text)
        let button = NSButton(title: "Send", target: self, action: #selector(send))
        button.frame = NSRect(x: 16, y: 30, width: 110, height: 32)
        window.contentView!.addSubview(button)
        // Count only events delivered to this local form. Never record their contents.
        inputMonitor = NSEvent.addLocalMonitorForEvents(matching: [
            .keyDown, .keyUp, .flagsChanged, .scrollWheel,
            .leftMouseDown, .leftMouseUp, .leftMouseDragged,
            .rightMouseDown, .rightMouseUp, .rightMouseDragged,
            .otherMouseDown, .otherMouseUp, .otherMouseDragged,
        ]) { [weak self] event in
            guard let self else { return event }
            self.inputs += 1
            self.record("input")
            return event
        }
        window.orderFront(nil)
        record("ready")
        timer = Timer.scheduledTimer(withTimeInterval: 0.05, repeats: true) { [weak self] _ in
            guard let self else { return }
            if ProcessInfo.processInfo.systemUptime - self.start > 120
                || FileManager.default.fileExists(atPath: root.appendingPathComponent("quit").path) {
                NSApp.terminate(nil)
            }
        }
    }

    func applicationWillTerminate(_ notification: Notification) {
        timer?.invalidate()
        record("quit")
        if let inputMonitor { NSEvent.removeMonitor(inputMonitor) }
        try! journal.close()
    }
}

let app = NSApplication.shared
app.setActivationPolicy(.regular)
let delegate = LocalForm()
app.delegate = delegate
app.run()
