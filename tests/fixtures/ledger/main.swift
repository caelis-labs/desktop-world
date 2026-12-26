// Disposable AppKit oracle for the named-row probe. Only the supervisor knows
// these files. DTW operates on the actual group/button/field AX hierarchy.
import AppKit

let directory = URL(fileURLWithPath: CommandLine.arguments[1], isDirectory: true)
let mode = CommandLine.arguments[2]
let visual = mode.hasPrefix("frame")

final class ReviewButton: NSButton {
    var revision = 0
    var painted = -1

    override func draw(_ dirtyRect: NSRect) {
        super.draw(dirtyRect)
        if visual && tag == 3 {
            // Change only a same-layer mark. The label and receiver stay fixed.
            if revision == 1 {
                NSColor.systemOrange.setFill()
                NSRect(x: bounds.midX - 12, y: bounds.midY - 10, width: 24, height: 20).fill()
            }
            painted = revision
        }
    }
}

final class Group: NSView {
    var name = ""
    override func isAccessibilityElement() -> Bool { true }
    override func accessibilityRole() -> NSAccessibility.Role? { .group }
    override func accessibilityLabel() -> String? { name }
    override func accessibilityChildren() -> [Any]? { subviews }
}

// Leave AppKit's AX setter untouched. Observe native value and editor changes
// without adding field contents to the event journal.
final class SummaryField: NSTextField {
    var observedChange: (() -> Void)?
    var displayed: String { currentEditor()?.string ?? stringValue }
    override var stringValue: String { didSet { observedChange?() } }
    override func textDidChange(_ notification: Notification) {
        super.textDidChange(notification)
        observedChange?()
    }
}

final class Row {
    let group = Group(frame: .zero)
    let caption = NSTextField(labelWithString: "")
    let review = ReviewButton(title: "Reviewed", target: nil, action: nil)
    let summary = SummaryField(string: "")
    let document: Int
    var key: Int

    init(key: Int, document: Int) {
        self.key = key
        self.document = document
        caption.frame = NSRect(x: 12, y: 10, width: 125, height: 24)
        group.addSubview(caption)
        if ["windows", "same_title"].contains(mode) {
            summary.frame = NSRect(x: 145, y: 10, width: 200, height: 25)
            summary.setAccessibilityLabel("Summary")
            summary.stringValue = "original \(document)/\(key)"
            group.addSubview(summary)
        }
        // A real intermediate accessible node rules out direct-child shortcuts.
        let actions = Group(frame: NSRect(x: 355, y: 0, width: 134, height: 43))
        actions.name = "Row actions"
        review.frame = NSRect(x: 0, y: 6, width: 125, height: 30)
        actions.addSubview(review)
        group.addSubview(actions)
        update(key)
    }

    func update(_ key: Int) {
        self.key = key
        let duplicate = ["duplicate", "duplicate_page"].contains(mode) && key == 138
        group.name = "Ledger \(duplicate ? 137 : key)"
        caption.stringValue = group.name
    }
}

final class Ledger: NSObject, NSApplicationDelegate {
    var windows: [NSWindow] = []
    var rows: [Row] = []
    var writes: [Int] = []
    var sequence = 0
    var reordered = false
    var changed = false
    var overlay: NSWindow?
    let receipt = NSTextField(labelWithString: "")
    var journal: FileHandle!
    var timer: Timer?
    var inputMonitor: Any?
    var pressed: Set<UInt16> = []
    var modifiersHeld = false
    var paired = true
    private var readySamples = 0
    private var clearSamples = 0
    private var coverSamples = 0
    private var coverEpoch = 0

    // isVisible becomes true while WindowServer may still be animating
    // the initial order. Confirm our own identity, geometry and onscreen
    // bit over distinct timer ticks before admitting the very first call.
    private func initialSurfacesMatch() -> Bool {
        guard let screen = NSScreen.screens.first, !windows.isEmpty else { return false }
        return windows.allSatisfy { window in
            guard window.isVisible, window.windowNumber > 0 else { return false }
            let id = CGWindowID(window.windowNumber)
            guard let list = CGWindowListCopyWindowInfo(.optionIncludingWindow, id) as? [[String: Any]],
                  list.count == 1, let row = list.first,
                  (row[kCGWindowNumber as String] as? NSNumber)?.uint32Value == id,
                  (row[kCGWindowOwnerPID as String] as? NSNumber)?.int32Value == getpid(),
                  row[kCGWindowIsOnscreen as String] as? Bool == true,
                  let raw = row[kCGWindowBounds as String] as? NSDictionary,
                  let bounds = CGRect(dictionaryRepresentation: raw) else { return false }
            let frame = window.frame
            return bounds == CGRect(x: frame.minX, y: screen.frame.maxY - frame.maxY,
                                    width: frame.width, height: frame.height)
        }
    }

    func observeEditors() {
        for (slot, row) in rows.enumerated() {
            var previous = row.summary.displayed
            row.summary.observedChange = { [weak self, weak row] in
                guard let row, previous != row.summary.displayed else { return }
                previous = row.summary.displayed
                self?.record("field_edit", ["document": row.document, "slot": slot])
            }
        }
        inputMonitor = NSEvent.addLocalMonitorForEvents(matching: [.keyDown, .keyUp, .flagsChanged]) {
            [weak self] event in
            guard let self else { return event }
            let kind: String
            switch event.type {
            case .keyDown:
                kind = "key_down"
                if !self.pressed.insert(event.keyCode).inserted && !event.isARepeat { self.paired = false }
            case .keyUp:
                kind = "key_up"
                if self.pressed.remove(event.keyCode) == nil { self.paired = false }
            default:
                kind = "modifiers"
                self.modifiersHeld = !event.modifierFlags.intersection([.command, .control, .option, .shift]).isEmpty
            }
            let document = self.windows.firstIndex { $0 === event.window } ?? -1
            let responder = event.window?.firstResponder
            let matches = self.rows.indices.filter { slot in
                let row = self.rows[slot]
                return row.document == document && responder != nil
                    && (row.summary === responder || row.summary.currentEditor() === responder)
            }
            self.record(kind, ["document": document, "slot": matches.count == 1 ? matches[0] : -1])
            return event
        }
    }

    func record(_ kind: String, _ fields: [String: Any] = [:]) {
        sequence += 1
        var event = fields
        event["kind"] = kind
        event["pid"] = getpid()
        event["sequence"] = sequence
        event["uptime"] = ProcessInfo.processInfo.systemUptime
        let bytes = try! JSONSerialization.data(withJSONObject: event, options: [.sortedKeys])
        try! journal.write(contentsOf: bytes + Data("\n".utf8))
        publish()
    }

    func publish() {
        var state: [String: Any] = [
            "pid": getpid(), "sequence": sequence, "mode": mode, "writes": writes,
            "ready": readySamples >= 3 && windows.allSatisfy(\.isVisible), "reordered": reordered,
            "receipt": receipt.stringValue, "titles": windows.map(\.title),
            "rows": rows.map { row -> [String: Any] in
                ["key": row.key, "document": row.document, "name": row.group.name,
                 "summary": row.summary.currentEditor()?.string ?? row.summary.stringValue]
            }
        ]
        if visual, let window = windows.first, let screen = NSScreen.screens.first {
            let target = rows[3].review
            func rect(_ frame: CGRect) -> [CGFloat] {
                [frame.minX, screen.frame.maxY - frame.maxY, frame.width, frame.height]
            }
            // Record only counts and a match against the supervisor's
            // second fixture. Never export unrelated window metadata.
            let layers = CGWindowListCopyWindowInfo([.optionOnScreenAboveWindow, .excludeDesktopElements],
                CGWindowID(window.windowNumber)) as? [[String: Any]]
            let visibleFrame = CGRect(x: window.frame.minX, y: screen.frame.maxY - window.frame.maxY,
                                      width: window.frame.width, height: window.frame.height)
            let overlap = layers?.filter { row in
                guard let raw = row[kCGWindowBounds as String] as? NSDictionary,
                      let frame = CGRect(dictionaryRepresentation: raw) else { return true }
                return frame.intersects(visibleFrame) && (row[kCGWindowAlpha as String] as? Double ?? 1) > 0
            }
            if mode == "frame_foreign" {
                let expectedURL = directory.appendingPathComponent("cover.json")
                var covered = false
                if let config = try? Data(contentsOf: expectedURL),
                   let id = try? JSONSerialization.jsonObject(with: config) as? [String: Int],
                   let owner = id["pid"], let number = id["window"], owner != Int(getpid()) {
                    covered = overlap?.contains { row in
                        guard row[kCGWindowNumber as String] as? Int == number,
                              row[kCGWindowOwnerPID as String] as? Int == owner,
                              row[kCGWindowAlpha as String] as? Double == 1,
                              let raw = row[kCGWindowBounds as String] as? NSDictionary,
                              let frame = CGRect(dictionaryRepresentation: raw) else { return false }
                        return frame == visibleFrame
                    } == true && !NSApp.isActive
                }
                if covered && coverSamples == 0 { coverEpoch += 1 }
                coverSamples = covered ? coverSamples + 1 : 0
                state["cover"] = ["bundle": Bundle.main.bundleIdentifier ?? "", "window": window.windowNumber,
                                  "opaque": window.isOpaque, "sample": ProcessInfo.processInfo.systemUptime,
                                  "epoch": coverEpoch, "streak": coverSamples] as [String: Any]
            }
            // Wait out transient partial covers before the first capture.
            // No product proof is inferred here. DTW must still establish
            // the cursor owner and pixel transparency of any display layer.
            let display = CGDisplayBounds(CGMainDisplayID())
            let partial = layers?.filter { row in
                guard let raw = row[kCGWindowBounds as String] as? NSDictionary,
                      let frame = CGRect(dictionaryRepresentation: raw) else { return true }
                return frame.intersects(visibleFrame) && frame != display
                    && (row[kCGWindowLayer as String] as? Int) != Int(CGWindowLevelForKey(.cursorWindow))
            }.count
            if clearSamples < 3 {
                clearSamples = partial == 0 && window.occlusionState.contains(.visible) ? clearSamples + 1 : 0
            }
            state["visual"] = ["window": rect(window.frame), "display_count": NSScreen.screens.count,
                               "partial_covers": partial ?? -1,
                               "overlap_count": overlap?.count ?? -1, "active": NSApp.isActive,
                               "full_cover": overlap?.contains(where: { row in
                                   guard let raw = row[kCGWindowBounds as String] as? NSDictionary,
                                         let rect = CGRect(dictionaryRepresentation: raw) else { return false }
                                   return rect.contains(visibleFrame)
                               }) ?? false,
                               "visible": window.occlusionState.contains(.visible),
                               "button": rect(window.convertToScreen(target.convert(target.bounds, to: nil))),
                               "revision": target.painted, "changed": changed, "overlay": overlay?.isVisible == true]
            state["ready"] = readySamples >= 3 && clearSamples >= 3 && window.isVisible
                && target.painted == target.revision
        }
        try! JSONSerialization.data(withJSONObject: state, options: [.sortedKeys])
            .write(to: directory.appendingPathComponent("state.json"), options: .atomic)
    }

    func show(_ notice: String) {
        receipt.stringValue = notice
        receipt.setAccessibilityLabel(notice)
        NSAccessibility.post(element: receipt, notification: .valueChanged)
    }

    @objc func reviewed(_ button: NSButton) {
        let row = rows[button.tag]
        writes.append(row.key) // Intentionally not idempotent.
        let lost = ["lost", "disconnect", "animation"].contains(mode)
        if mode == "replaced" {
            // Same process, NSWindow, title and controls. An existing receipt
            // from a second document must not validate the original click.
            let window = windows[row.document]
            let previous = window.accessibilityDocument()
            let next = directory.appendingPathComponent("other.ledger").absoluteString
            window.setAccessibilityDocument(next)
            record("document_changed", [
                "previous": previous == directory.appendingPathComponent("first.ledger").absoluteString,
                "current": window.accessibilityDocument() == next, "key": row.key
            ])
        }
        show(lost ? "Receipt unavailable" : "Confirmed · \(row.key)")
        record("write", ["key": row.key, "slot": button.tag, "document": row.document, "lost": lost])
        if mode == "animation" {
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.12) { [self] in
                show("Refreshing account history")
                record("unrelated_change")
            }
        }
    }

    @objc func checkReceipt() {
        show(writes.last.map { "Confirmed · \($0)" } ?? "No reviews")
        record("check", ["count": writes.count])
    }

    func tick() {
        // Some AX writes update the backing cell directly. The callback
        // deduplicates this read against synchronous editor notifications.
        if readySamples < 3 {
            readySamples = initialSurfacesMatch() ? readySamples + 1 : 0
        }
        if inputMonitor != nil { for row in rows { row.summary.observedChange?() } }
        if FileManager.default.fileExists(atPath: directory.appendingPathComponent("quit").path) {
            NSApp.terminate(nil)
            return
        }
        if mode == "reorder", !reordered,
           FileManager.default.fileExists(atPath: directory.appendingPathComponent("reorder").path) {
            // Keep both NSButton and group identities alive. Only the business
            // label and callback's underlying record change on each fixed row.
            rows[3].update(139)
            rows[5].update(137)
            for slot in [3, 5] { NSAccessibility.post(element: rows[slot].group, notification: .titleChanged) }
            reordered = true
            show("Order updated")
            record("reorder", ["slots": [3, 5]])
        }
        if visual, !changed, FileManager.default.fileExists(atPath: directory.appendingPathComponent("change").path) {
            let window = windows[0]
            let target = rows[3].review
            switch mode {
            case "frame_patch":
                if target.revision == 0 {
                    target.revision = 1
                    target.needsDisplay = true
                }
                guard target.painted == 1 else { return }
            case "frame_moved":
                window.setFrameOrigin(NSPoint(x: window.frame.minX + 29, y: window.frame.minY + 17))
            case "frame_overlay":
                let rect = window.convertToScreen(target.convert(target.bounds, to: nil))
                let cover = NSWindow(contentRect: rect, styleMask: .borderless, backing: .buffered, defer: false)
                cover.backgroundColor = .systemOrange
                cover.orderFrontRegardless()
                overlay = cover
            default: return
            }
            changed = true
            record("visual_change", ["mode": mode])
        }
        publish()
    }

    func addWindow(_ document: Int) {
        let window = NSWindow(contentRect: NSRect(x: 80 + document * 64, y: 120 + document * 40,
                                                 width: 540, height: 390),
                              styleMask: [.titled, .closable], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.title = document == 0 || mode == "same_title" ? "Ledger desk" : "Ledger archive"
        if mode == "replaced" {
            window.setAccessibilityDocument(directory.appendingPathComponent("first.ledger").absoluteString)
        }
        windows.append(window)
        let body = window.contentView!
        let scroll = NSScrollView(frame: NSRect(x: 12, y: 56, width: 516, height: 320))
        scroll.hasVerticalScroller = true
        let padding = mode == "duplicate_page" ? 90 : 0
        var y = 7 * 44 + padding * 24
        let list = NSView(frame: NSRect(x: 0, y: 0, width: 494, height: y))
        for key in 134...140 {
            if key == 138 {
                for index in 0..<padding {
                    y -= 24
                    let history = Group(frame: NSRect(x: 0, y: y, width: 490, height: 24))
                    history.name = "Ledger 137 archive \(index)"
                    let label = NSTextField(labelWithString: history.name)
                    label.frame = history.bounds
                    history.addSubview(label)
                    list.addSubview(history)
                }
            }
            y -= 44
            let row = Row(key: key, document: document)
            row.group.frame = NSRect(x: 0, y: y, width: 490, height: 43)
            row.review.target = self
            row.review.action = #selector(reviewed(_:))
            row.review.tag = rows.count
            if visual && rows.count == 3 { row.review.title = "Review 137" }
            rows.append(row)
            list.addSubview(row.group)
        }
        scroll.documentView = list
        body.addSubview(scroll)
        if document == 0 {
            let check = NSButton(title: "Check receipt", target: self, action: #selector(checkReceipt))
            check.frame = NSRect(x: 354, y: 13, width: 160, height: 30)
            body.addSubview(check)
            receipt.frame = NSRect(x: 24, y: 16, width: 325, height: 24)
            body.addSubview(receipt)
            show(mode == "stale" ? "Confirmed · 137" : "No reviews")
        }
        if visual {
            // An unobscured test surface is a precondition of this fixture.
            // This is an explicit foreground fixture. The product must
            // independently verify the stack for both capture and commit.
            window.center()
            window.makeKeyAndOrderFront(nil)
            // Foreground G07 setup only. Request activation once, before
            // publication. Never reacquire focus after a screenshot.
            NSApp.activate(ignoringOtherApps: true)
            window.orderFrontRegardless()
        } else {
            window.orderFront(nil)
        }
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        let file = directory.appendingPathComponent("events.jsonl")
        try! Data().write(to: file, options: .withoutOverwriting)
        journal = try! FileHandle(forWritingTo: file)
        addWindow(0)
        if ["windows", "same_title"].contains(mode) {
            addWindow(1)
            observeEditors()
            record("launch", ["mode": mode, "input_witness": inputMonitor != nil])
        } else if mode == "frame_foreign" {
            inputMonitor = NSEvent.addLocalMonitorForEvents(matching: [
                .leftMouseDown, .leftMouseUp, .otherMouseDown, .otherMouseUp, .rightMouseDown,
                .rightMouseUp, .scrollWheel, .keyDown, .keyUp
            ]) { [weak self] event in
                self?.record("unexpected_input")
                return event
            }
            record("launch", ["mode": mode, "input_witness": inputMonitor != nil])
        } else {
            record("launch", ["mode": mode])
        }
        timer = Timer.scheduledTimer(withTimeInterval: 0.05, repeats: true) { [weak self] _ in self?.tick() }
    }

    func applicationWillTerminate(_ notification: Notification) {
        timer?.invalidate()
        if let inputMonitor {
            NSEvent.removeMonitor(inputMonitor)
            for row in rows { row.summary.observedChange = nil }
            record("quit", ["input_balanced": paired && pressed.isEmpty && !modifiersHeld])
        } else {
            record("quit")
        }
        try! journal.close()
    }
}

let app = NSApplication.shared
app.setActivationPolicy(.regular)
let ledger = Ledger()
app.delegate = ledger
app.run()
