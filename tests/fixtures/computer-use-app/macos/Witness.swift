import AppKit
import Foundation

// An independently bundled owned application used to witness foreground input.
final class ForegroundWitness: NSObject, NSApplicationDelegate {
    let root = Bundle.main.bundleURL.deletingLastPathComponent()
    let field = NSTextField()
    var window: NSWindow!
    var caseName = "unconfigured"
    var writeError = ""
    var keyEvents = 0
    var flagsEvents = 0
    var sequence = 0
    var timer: Timer?
    var monitor: Any?
    var journal: FileHandle?
    var impactCheck = false
    var preflightOnly = false
    var checked = false
    var lostControl = false
    let testTag: Int64 = 0x445457503032

    func fail(_ operation: String, _ error: Error) {
        writeError = "\(operation): \(error.localizedDescription)"
        FileHandle.standardError.write(Data((writeError + "\n").utf8))
    }
    func event(_ kind: String, _ fields: [String: Any] = [:]) {
        sequence += 1
        var row = fields
        row["kind"] = kind; row["sequence"] = sequence
        row["pid"] = ProcessInfo.processInfo.processIdentifier
        row["process_birth"] = fixtureProcessBirth() as Any? ?? NSNull()
        row["unix_ms"] = Date().timeIntervalSince1970 * 1_000
        row["uptime"] = ProcessInfo.processInfo.systemUptime
        row["at_us"] = DispatchTime.now().uptimeNanoseconds / 1_000
        do {
            guard let journal else { throw CocoaError(.fileWriteUnknown) }
            try journal.write(contentsOf: JSONSerialization.data(withJSONObject: row, options: [.sortedKeys]) + Data("\n".utf8))
        } catch { fail("append witness event", error) }
    }
    func applicationDidFinishLaunching(_ notification: Notification) {
        var activate = false
        do {
            guard let config = try JSONSerialization.jsonObject(with: Data(contentsOf: root.appendingPathComponent("config.json"))) as? [String: Any], let name = config["case"] as? String else {
                throw NSError(domain: "fixture", code: 1, userInfo: [NSLocalizedDescriptionKey: "Witness config requires case"])
            }
            caseName = name; activate = config["activate"] as? Bool ?? false
            impactCheck = config["input_impact_self_check"] as? Bool ?? false
            preflightOnly = config["input_impact_preflight"] as? Bool ?? false
        } catch { fail("witness configuration", error) }
        do {
            let url = root.appendingPathComponent("native-events.jsonl")
            if !FileManager.default.fileExists(atPath: url.path), !FileManager.default.createFile(atPath: url.path, contents: nil) { throw CocoaError(.fileWriteUnknown) }
            journal = try FileHandle(forWritingTo: url); try journal?.seekToEnd()
        } catch { fail("open witness journal", error) }
        let screen = NSScreen.screens.first?.visibleFrame ?? NSRect(x: 0, y: 0, width: 1280, height: 900)
        window = NSWindow(contentRect: NSRect(x: screen.maxX - 340, y: screen.maxY - 210, width: 320, height: 180), styleMask: [.titled, .closable], backing: .buffered, defer: false)
        window.title = "Foreground witness"; window.isReleasedWhenClosed = false
        let label = NSTextField(labelWithString: "Foreground witness")
        label.frame = NSRect(x: 20, y: 118, width: 280, height: 28); label.font = .systemFont(ofSize: 20)
        window.contentView!.addSubview(label)
        field.frame = NSRect(x: 20, y: 68, width: 280, height: 28)
        field.stringValue = "witness sentinel"; field.setAccessibilityLabel("Witness sentinel")
        window.contentView!.addSubview(field)
        let status = NSTextField(labelWithString: "Owned focus and keyboard observer")
        status.frame = NSRect(x: 20, y: 24, width: 285, height: 22)
        window.contentView!.addSubview(status)
        let monitored: NSEvent.EventTypeMask = impactCheck
            ? [.keyDown, .keyUp, .flagsChanged, .leftMouseDown, .rightMouseDown, .otherMouseDown, .scrollWheel]
            : [.keyDown, .flagsChanged]
        monitor = NSEvent.addLocalMonitorForEvents(matching: monitored) { [weak self] input in
            guard let self else { return input }
            if self.impactCheck {
                self.lostControl = true
                let tagged = (input.type == .keyDown || input.type == .keyUp) && input.keyCode == 0x50
                    && (input.type != .keyDown || !input.isARepeat)
                    && input.cgEvent?.getIntegerValueField(.eventSourceUserData) == self.testTag
                let kind: String
                switch input.type {
                case .keyDown: self.keyEvents += 1; kind = "keyDown"
                case .keyUp: kind = "keyUp"
                case .flagsChanged: self.flagsEvents += 1; kind = "flagsChanged"
                default: kind = "pointer"
                }
                self.event(kind, ["test_key": tagged])
                // Keep the dedicated impact witness inert. Do not publish
                // received text, characters or key codes, even on a leak.
                return nil
            }
            if input.type == .keyDown { self.keyEvents += 1 } else { self.flagsEvents += 1 }
            var row: [String: Any] = ["key_code": input.keyCode, "flags": input.modifierFlags.rawValue, "window": input.windowNumber]
            if input.type == .keyDown { row["characters"] = input.characters ?? "" }
            self.event(input.type == .keyDown ? "keyDown" : "flagsChanged", row)
            return input
        }
        window.makeFirstResponder(field)
        if activate {
            window.makeKeyAndOrderFront(nil)
            NSApp.activate(ignoringOtherApps: true)
        } else {
            window.orderFront(nil)
        }
        event("launch", ["activate": activate]); publish()
        timer = Timer(timeInterval: 0.02, repeats: true) { [weak self] _ in self?.tick() }
        for mode in [RunLoop.Mode.common, .modalPanel, .eventTracking] { RunLoop.main.add(timer!, forMode: mode) }
    }
    func finite(_ value: CGFloat) -> Any { value.isFinite ? value as Any : NSNull() }
    func publish() {
        guard window != nil else { return }
        let pointer = CGEvent(source: nil)?.location
        var state: [String: Any] = [
            "schema_version": 1, "case": caseName, "pid": ProcessInfo.processInfo.processIdentifier,
            "process_birth": fixtureProcessBirth() as Any? ?? NSNull(),
            "ready": window.isVisible, "write_error": writeError,
            "environment": ["frontmost_pid": NSWorkspace.shared.frontmostApplication?.processIdentifier as Any? ?? NSNull(), "pointer_screen": pointer.map { [finite($0.x), finite($0.y)] } as Any? ?? NSNull()],
            "witness": ["text": impactCheck ? "" : (field.currentEditor()?.string ?? field.stringValue), "key_events": keyEvents, "flags_events": flagsEvents]
        ]
        if impactCheck {
            state["window_id"] = window.windowNumber
        }
        do { try JSONSerialization.data(withJSONObject: state, options: [.sortedKeys]).write(to: root.appendingPathComponent("native-state.json"), options: .atomic) }
        catch { fail("publish witness state", error) }
    }
    func applicationDidResignActive(_ notification: Notification) {
        if checked { lostControl = true }
    }
    var pendingCommand: String? {
        (try? String(contentsOf: root.appendingPathComponent("command"), encoding: .utf8))?
            .trimmingCharacters(in: .whitespacesAndNewlines)
    }
    func tick() {
        let command = pendingCommand
        if command == "quit" { NSApp.terminate(nil); return }
        if impactCheck && !checked, let command, case let words = command.split(separator: " "), words.count == 3,
           words[0] == (preflightOnly ? "preflight" : "calibrate"),
           let x = Double(words[1]), let y = Double(words[2]) {
            checked = true
            Task { @MainActor in await calibrate(origin: CGPoint(x: x, y: y), command: command) }
        }
        publish()
    }
    // Explicit exclusive-desktop calibration only. No global key injection
    // or return warp. A loss of ownership stops the check before further input.
    @MainActor func calibrate(origin: CGPoint, command: String) async {
        let pid = ProcessInfo.processInfo.processIdentifier
        let deadline = ProcessInfo.processInfo.systemUptime + 4
        func unavailable(_ reason: String) {
            event("calibration_unavailable", ["reason": reason])
        }
        guard let screen = NSScreen.screens.first, window.windowNumber > 0, origin.x.isFinite, origin.y.isFinite
        else { unavailable("missing_display_or_pointer"); return }
        let top = screen.frame.maxY
        let x = window.frame.midX + (origin.x < window.frame.midX ? 40 : -40)
        let destination = CGPoint(x: x.rounded(), y: (top - window.frame.midY).rounded())
        let point = NSPoint(x: destination.x, y: top - destination.y)
        let scope = WitnessVisibility(pid: pid, id: CGWindowID(window.windowNumber), destination: destination,
                                      display: CGDisplayBounds(CGMainDisplayID()), scale: screen.backingScaleFactor)
        guard let stack = scope.stack() else { unavailable("destination_covered_or_unknown"); return }
        func ownsDesktop(_ expected: CGPoint) -> Bool {
            guard !lostControl, monitor != nil, writeError.isEmpty, window.screen == screen,
                  screen == NSScreen.screens.first, screen.backingScaleFactor == scope.scale,
                  CGDisplayBounds(CGMainDisplayID()) == scope.display, window.level == .normal,
                  NSApp.isActive, window.isKeyWindow, window.isVisible,
                  window.occlusionState.contains(.visible), window.attachedSheet == nil,
                  NSApp.modalWindow == nil, NSWorkspace.shared.frontmostApplication?.processIdentifier == pid
            else { unavailable("witness_not_exclusively_frontmost"); return false }
            guard NSWindow.windowNumber(at: point, belowWindowWithWindowNumber: 0) == window.windowNumber
            else { unavailable("destination_not_witness"); return false }
            guard scope.stack() == stack else { unavailable("window_stack_changed"); return false }
            guard pendingCommand == command, ProcessInfo.processInfo.systemUptime < deadline,
                  NSEvent.pressedMouseButtons == 0,
                  NSEvent.modifierFlags.intersection([.command, .shift, .option, .control]).isEmpty,
                  CGEvent(source: nil)?.location == expected
            else { unavailable("input_changed"); return false }
            return true
        }
        func verified(_ expected: CGPoint) async -> Bool {
            guard ownsDesktop(expected) else { return false }
            if let reason = await scope.failure(in: stack) { unavailable(reason); return false }
            return ownsDesktop(expected)
        }
        guard await verified(origin) else { return }
        if preflightOnly {
            event("preflight", ["origin": [origin.x, origin.y]])
            return
        }
        guard let down = CGEvent(keyboardEventSource: nil, virtualKey: 0x50, keyDown: true),
              let up = CGEvent(keyboardEventSource: nil, virtualKey: 0x50, keyDown: false)
        else { unavailable("test_key_unavailable"); return }
        event("calibration", ["origin": [origin.x, origin.y], "destination": [destination.x, destination.y]])
        guard ownsDesktop(origin) else { return }
        guard CGWarpMouseCursorPosition(destination) == .success else { unavailable("warp_failed"); return }
        // Warp is asynchronous. Only wait for the single requested transition,
        // never move again. Any other observed point cancels the key.
        let settleBy = ProcessInfo.processInfo.systemUptime + 0.05
        while true {
            guard ProcessInfo.processInfo.systemUptime < settleBy,
                  let current = CGEvent(source: nil)?.location, current == origin || current == destination
            else { unavailable("warp_unsettled"); return }
            if current == destination { break }
            try? await Task.sleep(nanoseconds: 2_000_000)
        }
        guard await verified(destination) else { return }
        for key in [down, up] {
            key.flags = []
            key.setIntegerValueField(.eventSourceUserData, value: testTag)
            key.postToPid(pid)
        }
    }
    func applicationWillTerminate(_ notification: Notification) {
        timer?.invalidate()
        if let monitor { NSEvent.removeMonitor(monitor) }
        event("quit"); publish()
        do { try journal?.close() } catch { fail("close witness journal", error) }
    }
}
