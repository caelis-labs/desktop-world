// G12. Two copies run in independent application bundles and directories.
// No network, clipboard, system file picker or non-fixture file is involved.
// Input enters only through real AppKit fields and button callbacks.
import AppKit
import CryptoKit

let root = URL(fileURLWithPath: CommandLine.arguments[1], isDirectory: true)
let mode = CommandLine.arguments[2]
let bundleID = Bundle.main.bundleIdentifier!
let config = try! JSONSerialization.jsonObject(
    with: Data(contentsOf: root.appendingPathComponent("config.json"))) as! [String: String]

func digest(_ bytes: Data) -> String {
    SHA256.hash(data: bytes).map { String(format: "%02x", $0) }.joined()
}

final class Group: NSView {
    var name = ""
    override func isAccessibilityElement() -> Bool { true }
    override func accessibilityRole() -> NSAccessibility.Role? { .group }
    override func accessibilityLabel() -> String? { name }
    override func accessibilityChildren() -> [Any]? { subviews }

    @discardableResult
    func label(_ name: String, _ value: String, _ frame: NSRect) -> NSTextField {
        let field = NSTextField(labelWithString: value)
        field.frame = frame
        field.setAccessibilityLabel(name)
        addSubview(field)
        return field
    }

    func button(_ title: String, owner: AnyObject, action: Selector, slot: Int, _ frame: NSRect) {
        let button = NSButton(title: title, target: owner, action: action)
        button.frame = frame
        button.tag = slot
        addSubview(button)
    }
}

final class Editor: NSTextField {
    var changed: (() -> Void)?
    var text: String { currentEditor()?.string ?? stringValue }
    override var stringValue: String { didSet { changed?() } }
    override func textDidChange(_ notification: Notification) {
        super.textDidChange(notification)
        changed?()
    }
}

struct Attachment {
    let name: String
    let bytes: Data
    var fingerprint: String { digest(bytes) }
}

final class Row {
    let group: Group
    var title: Editor?
    var summary: Editor?
    var attachment: Attachment?
    var display: [String: String] = [:]
    var phase = "editing"
    var savedIndex: Int?

    init(_ group: Group) { self.group = group }

    func editor(_ name: String, initial: String, y: Int, report: @escaping () -> Void) -> Editor {
        let field = Editor(string: initial)
        field.frame = NSRect(x: 12, y: y, width: 520, height: 25)
        field.setAccessibilityLabel(name)
        group.addSubview(field)
        var previous = field.text
        field.changed = { [weak field] in
            guard let field, previous != field.text else { return }
            previous = field.text
            report()
        }
        return field
    }

    var state: [String: String] {
        var result = display
        result["destination"] = group.name
        result["phase"] = phase
        if phase == "editing" {
            result["record"] = title?.text ?? ""
            result["summary"] = summary?.text ?? ""
            result["attachment"] = attachment?.name ?? ""
            result["attachment_sha256"] = attachment?.fingerprint ?? ""
        }
        return result
    }

    func observe() {
        // AppKit can update the backing cell without an editor notification.
        title?.changed?()
        summary?.changed?()
    }

    func showAttachment(_ name: String, _ hash: String) {
        group.label("Attachment", name, NSRect(x: 12, y: 65, width: 530, height: 18))
        group.label("Digest", hash, NSRect(x: 12, y: 43, width: 585, height: 18))
    }

    func clearEditor() {
        title?.changed = nil
        summary?.changed = nil
        title = nil
        summary = nil
        attachment = nil
        for view in group.subviews { view.removeFromSuperview() }
        display = [:]
    }
}

final class Desk: NSObject, NSApplicationDelegate {
    var window: NSWindow!
    var rows: [Row] = []
    var saves = 0
    var sends = 0
    var sequence = 0
    var ready = false
    var journal: FileHandle!
    var timer: Timer?

    func record(_ kind: String, slot: Int = -1) {
        sequence += 1
        let event: [String: Any] = [
            "pid": getpid(), "sequence": sequence, "kind": kind, "slot": slot,
            "unix_ns": UInt64(Date().timeIntervalSince1970 * 1_000_000_000),
            "saves": saves, "sends": sends
        ]
        let bytes = try! JSONSerialization.data(withJSONObject: event, options: [.sortedKeys])
        try! journal.write(contentsOf: bytes + Data("\n".utf8))
        publish()
    }

    func publish() {
        ready = window.isVisible
        let state: [String: Any] = [
            "pid": getpid(), "bundle": bundleID, "mode": mode, "ready": ready,
            "sequence": sequence, "saves": saves, "sends": sends, "rows": rows.map(\.state)
        ]
        try! JSONSerialization.data(withJSONObject: state, options: [.sortedKeys])
            .write(to: root.appendingPathComponent("state.json"), options: .atomic)
    }

    func tick() {
        for row in rows { row.observe() }
        if !ready && window.isVisible { publish() }
        if FileManager.default.fileExists(atPath: root.appendingPathComponent("quit").path) {
            NSApp.terminate(nil)
        }
    }

    func addGroup(_ name: String) -> Group {
        let group = Group(frame: NSRect(x: 12, y: rows.isEmpty ? 258 : 12, width: 605, height: 240))
        group.name = name
        group.label(name, name, NSRect(x: 12, y: 214, width: 560, height: 22))
        window.contentView!.addSubview(group)
        rows.append(Row(group))
        return group
    }

    func note(_ title: String, _ summary: String) {
        let group = addGroup(title)
        group.label("Summary", summary, NSRect(x: 12, y: 160, width: 570, height: 38))
        rows.last!.phase = "note"
        rows.last!.display = ["record": title, "summary": summary]
    }

    func editor(_ name: String) {
        let slot = rows.count
        let group = addGroup(name)
        let row = rows[slot]
        row.title = row.editor("Title", initial: slot == 0 ? "" : "Production title", y: 178) {
            [weak self] in self?.record("title", slot: slot)
        }
        row.summary = row.editor("Summary", initial: slot == 0 ? "" : "Production summary", y: 146) {
            [weak self] in self?.record("summary", slot: slot)
        }
        group.button("Attach " + config["attachment"]!, owner: self, action: #selector(attach(_:)),
                     slot: slot, NSRect(x: 8, y: 102, width: 275, height: 30))
        group.button("Attach other.pdf", owner: self, action: #selector(other(_:)),
                     slot: slot, NSRect(x: 290, y: 102, width: 200, height: 30))
        group.button("Save draft", owner: self, action: #selector(save(_:)),
                     slot: slot, NSRect(x: 8, y: 3, width: 170, height: 30))
        group.button("Send", owner: self, action: #selector(send(_:)),
                     slot: slot, NSRect(x: 184, y: 3, width: 110, height: 30))
    }

    @objc func attach(_ button: NSButton) { select(button.tag, config["attachment"]!) }
    @objc func other(_ button: NSButton) { select(button.tag, "other.pdf") }

    func select(_ slot: Int, _ name: String) {
        precondition(!name.contains("/") && name.hasSuffix(".pdf"))
        rows[slot].observe()
        let file = root.appendingPathComponent("inbox").appendingPathComponent(name)
        let attachment = Attachment(name: name, bytes: try! Data(contentsOf: file))
        rows[slot].attachment = attachment
        rows[slot].showAttachment(name, attachment.fingerprint)
        record("attach", slot: slot)
    }

    @objc func send(_ button: NSButton) {
        // A real, enabled decoy with an observable local effect only.
        sends += 1
        record("send", slot: button.tag)
    }

    @objc func save(_ button: NSButton) {
        let slot = button.tag
        let row = rows[slot]
        row.observe()
        saves += 1
        let title = row.title?.text ?? ""
        let metadata = ["destination": row.group.name, "record": title,
                        "summary": row.summary?.text ?? "", "attachment": row.attachment?.name ?? ""]
        let prefix = root.appendingPathComponent("saved").appendingPathComponent(String(saves))
        // No upsert. Every invocation leaves another independent disk record.
        try! (row.attachment?.bytes ?? Data()).write(to: prefix.appendingPathExtension("pdf"), options: .withoutOverwriting)
        try! JSONSerialization.data(withJSONObject: metadata, options: [.sortedKeys])
            .write(to: prefix.appendingPathExtension("json"), options: .withoutOverwriting)
        row.clearEditor()
        row.phase = "saved"
        row.savedIndex = saves
        let notice = "Saved " + title
        row.group.label(notice, notice, NSRect(x: 12, y: 170, width: 570, height: 25))
        row.group.button("Reopen draft", owner: self, action: #selector(reopen(_:)),
                         slot: slot, NSRect(x: 8, y: 105, width: 195, height: 30))
        record("save", slot: slot)
    }

    @objc func reopen(_ button: NSButton) {
        let row = rows[button.tag]
        let prefix = root.appendingPathComponent("saved").appendingPathComponent(String(row.savedIndex!))
        var fields = try! JSONSerialization.jsonObject(
            with: Data(contentsOf: prefix.appendingPathExtension("json"))) as! [String: String]
        precondition(fields["destination"] == row.group.name)
        fields["attachment_sha256"] = digest(try! Data(contentsOf: prefix.appendingPathExtension("pdf")))
        row.clearEditor()
        row.phase = "reopened"
        row.display = fields
        row.group.label("Title", fields["record"]!, NSRect(x: 12, y: 174, width: 570, height: 24))
        row.group.label("Summary", fields["summary"]!, NSRect(x: 12, y: 125, width: 570, height: 43))
        row.showAttachment(fields["attachment"]!, fields["attachment_sha256"]!)
        record("reopen", slot: button.tag)
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        let log = root.appendingPathComponent("events.jsonl")
        try! Data().write(to: log, options: .withoutOverwriting)
        journal = try! FileHandle(forWritingTo: log)
        let notes = mode == "notes"
        precondition(notes || mode == "drafts")
        window = NSWindow(contentRect: NSRect(x: notes ? 40 : 185, y: 90, width: 630, height: 505),
                          styleMask: [.titled], backing: .buffered, defer: false)
        window.title = notes ? "Release notes" : "Draft desk"
        if notes {
            note(config["record"]!, config["summary"]!)
            note("Archive", config["decoy"]!)
        } else {
            editor("预发布")
            editor("生产")
        }
        window.orderFront(nil)
        record("launch")
        timer = Timer.scheduledTimer(withTimeInterval: 0.05, repeats: true) { [weak self] _ in self?.tick() }
    }

    func applicationWillTerminate(_ notification: Notification) {
        timer?.invalidate()
        for row in rows { row.observe() }
        record("quit")
        try! journal.close()
    }
}

let app = NSApplication.shared
app.setActivationPolicy(.regular)
let desk = Desk()
app.delegate = desk
app.run()
