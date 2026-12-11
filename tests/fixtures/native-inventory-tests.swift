// Appended to Native.swift in one temporary main.swift. These controls exercise
// inventory classification and serialization: no AX requests, desktop reads or input dispatch.
private var inventoryAssertions = 0
private func expect(_ value: @autoclosure () -> Bool, _ message: String) {
    precondition(value(), message)
    inventoryAssertions += 1
}
private func expectFailure(_ diagnostics: WindowInventoryDiagnostics, _ messagePart: String) {
    do {
        try diagnostics.requireProven()
        preconditionFailure("unproven inventory was accepted")
    } catch let error as NativeFailure {
        expect(error.code == "window_inventory_unproven", "wrong inventory error")
        expect(error.message.contains(messagePart), "diagnostic reason absent: \(messagePart)")
        expect(error.message.utf8.count < 2048, "fixed diagnostic exceeded bound")
    } catch { preconditionFailure("unexpected error: \(error)") }
}
private func row(id: UInt32 = 10, pid: Int32 = 100, layer: Int = 0) -> [String: Any] {
    [kCGWindowNumber as String: id, kCGWindowOwnerPID as String: pid,
     kCGWindowLayer as String: layer,
     kCGWindowBounds as String: CGRect(x: 10, y: 20, width: 200, height: 100).dictionaryRepresentation,
     kCGWindowIsOnscreen as String: true,
     kCGWindowName as String: "DO_NOT_INCLUDE_THIS_TITLE"]
}
private func classified(pid: Int32 = 100, role: String? = kAXWindowRole,
                        subrole: String? = kAXStandardWindowSubrole,
                        identifier: String? = nil) throws -> WindowClassification {
    try classifyWindow(actualPID: pid, expectedPID: 100,
                       role: { role }, subrole: { subrole }, identifier: { identifier })
}
private func checkInventory() throws {
    func bundle(_ path: String = "/Applications/Test.app", agent: Bool = false,
                background: Bool = false) -> BundleMetadata {
        BundleMetadata(path: path, identifier: "dev.dtw.test", name: "Test",
                       executableName: "Test", uiElement: agent, backgroundOnly: background)
    }
    expect(catalogIncludes(bundle(agent: true), knownRoot: true, hasSurface: true),
           "windowed LSUIElement app was excluded")
    expect(catalogIncludes(bundle("/private/tmp/Test.app", agent: true), knownRoot: false, hasSurface: true),
           "windowed agent outside install roots was excluded")
    expect(!catalogIncludes(bundle(agent: true), knownRoot: true, hasSurface: false),
           "windowless agent became a default UI target")
    expect(!catalogIncludes(bundle(background: true), knownRoot: true, hasSurface: true),
           "LSBackgroundOnly helper became a user app")
    expect(!catalogIncludes(bundle("/Applications/Outer.app/Contents/Frameworks/Helper.app", agent: true),
                            knownRoot: true, hasSurface: true), "nested helper became a user app")
    expect(catalogIncludes(bundle(), knownRoot: true, hasSurface: false),
           "ordinary running app without windows disappeared")
    let windowlessAgent = bundle("/private/tmp/MenuOnly.app", agent: true)
    expect(!catalogIncludes(windowlessAgent, knownRoot: false, hasSurface: false),
           "outside-root windowless agent became a default catalog target")
    let live = [Int32(100), 101].map {
        KernelApp(app: NativeApp(identity: "agent", pid: $0, generation: 1),
                  metadata: windowlessAgent, executable: windowlessAgent.path + "/Contents/MacOS/Test")
    }
    let discovered = RequestContext.discoveredApplicationRows(installed: [:], running: live, unproven: [])
    expect(discovered.count == 1, "live-only agent was lost")
    expect(discovered.first?["app"] as? String == windowlessAgent.identifier,
           "unique live-only bundle did not resolve by identifier")
    expect(discovered.first?["running"] as? Bool == true && discovered.first?["instances"] as? Int == 2,
           "live-only agent did not retain both running instances")
    let installed = bundle()
    let merged = RequestContext.discoveredApplicationRows(
        installed: [installed.path: installed, windowlessAgent.path: windowlessAgent],
        running: live, unproven: [])
    expect(merged.count == 2, "installed and live rows were not deduplicated by bundle path")
    expect(merged.contains { $0["app"] as? String == windowlessAgent.path
        && $0["running"] as? Bool == true && $0["instances"] as? Int == 2 },
        "duplicate bundle identifier lost the live path or instance count")
    expect(merged.contains { $0["app"] as? String == installed.path
        && $0["running"] as? Bool == false && $0["instances"] as? Int == 0 },
        "non-running installed bundle inherited another path's instances")
    let unknown = ApplicationRegistration(pid: 100, identifier: installed.identifier, path: installed.path)
    let proven = ApplicationRegistration(pid: 100, identifier: installed.identifier, path: windowlessAgent.path)
    expect(!unknown.isProven(by: live[0]), "a different bundle path confirmed an instance")
    expect(proven.isProven(by: live[0]), "matching PID and bundle were unconfirmed")
    expect(!proven.isProven(by: live[1]), "a different PID confirmed an instance")
    let withUnknown = RequestContext.discoveredApplicationRows(installed: [installed.path: installed],
                                                               running: live, unproven: [unknown])
    expect(withUnknown.contains { $0["app"] as? String == installed.path && $0["running"] is NSNull
        && $0["instances"] as? Int == 0 }, "unproven registration was shown as stopped or became an instance")
    expect(withUnknown.contains { $0["app"] as? String == windowlessAgent.path
        && $0["running"] as? Bool == true }, "unproven registration leaked across explicit paths")
    var empty = WindowInventoryDiagnostics()
    let (none, excluded) = appCGInventory([], pid: 100, diagnostics: &empty)
    expect(none.isEmpty && excluded.isEmpty, "empty CG inventory changed")
    try empty.requireProven()

    var peer = WindowInventoryDiagnostics()
    let (peerRows, _) = appCGInventory([row(pid: 200)], pid: 100, diagnostics: &peer)
    expect(peerRows.isEmpty && peer.counts["cg_app_raw"] == 0, "other app entered inventory")
    try peer.requireProven()

    var missingAX = WindowInventoryDiagnostics()
    let (owned, _) = appCGInventory([row(), row(id: 11), row(id: 12, pid: 200)],
                                  pid: 100, diagnostics: &missingAX)
    expect(owned.count == 2 && missingAX.counts["cg_app_raw"] == 2, "wrong scoped CG count")
    expectFailure(missingAX, "ax_window_count=0")
    expectFailure(missingAX, "window_server_count=2")

    // More CG surfaces than AX windows does not itself prove a missing window.
    var decoration = missingAX
    decoration.counts["ax_window_count"] = 1
    decoration.counts["supported_count"] = 1
    try decoration.requireProven()

    var outsideScope = WindowInventoryDiagnostics()
    var nonLayer = row(layer: 3)
    nonLayer.removeValue(forKey: kCGWindowBounds as String)
    let (outsideRows, outsideIDs) = appCGInventory([nonLayer], pid: 100, diagnostics: &outsideScope)
    expect(outsideRows.isEmpty && outsideIDs == [10], "explicit layer exclusion lost ID")
    expect(outsideScope.counts["cg_non_layer_zero"] == 1, "layer exclusion count absent")
    expect(outsideScope.counts["cg_invalid_metadata"] == 0, "out-of-scope bounds treated as unproven")
    try outsideScope.requireProven()

    for field in [kCGWindowNumber, kCGWindowLayer, kCGWindowBounds] {
        var malformed = row()
        malformed.removeValue(forKey: field as String)
        var invalid = WindowInventoryDiagnostics()
        let (records, _) = appCGInventory([malformed], pid: 100, diagnostics: &invalid)
        expect(records.isEmpty, "malformed row became actionable")
        expectFailure(invalid, "cg_invalid_metadata=1")
    }
    var zeroSize = row()
    zeroSize[kCGWindowBounds as String] = CGRect(x: 0, y: 0, width: 0, height: 1).dictionaryRepresentation
    var invalidBounds = WindowInventoryDiagnostics()
    _ = appCGInventory([zeroSize], pid: 100, diagnostics: &invalidBounds)
    expectFailure(invalidBounds, "cg_invalid_metadata=1")

    let standard = try classified()
    expect(standard == .supported, "standard window rejected")
    for classification in [try classified(role: kAXSheetRole),
                           try classified(subrole: kAXDialogSubrole),
                           try classified(identifier: "open-panel"),
                           try classified(identifier: "save-panel")] {
        expect(classification == .supported, "dialog or chooser root was excluded")
    }
    for classification in [try classified(role: kAXMenuRole)] {
        expect(classification == .excluded, "explicit unsupported surface was not excluded")
        var unsupported = WindowInventoryDiagnostics()
        unsupported.counts["ax_window_count"] = 1
        unsupported.increment(classification.rawValue)
        try unsupported.requireProven()
    }
    for (classification, reason) in [
        (try classified(pid: 200), "ax_pid_unproven"),
        (try classified(role: nil), "ax_role_unproven"),
        (try classified(subrole: nil), "ax_subrole_unproven"),
        (try classified(subrole: ""), "ax_subrole_unproven")
    ] {
        var mixed = decoration // One other candidate already proved successfully.
        mixed.increment(classification.rawValue)
        expectFailure(mixed, "\(reason)=1")
    }
    // Exclusion/PID rejection keeps the original short-circuit AX call behavior.
    var attributeReads = 0
    let wrongPID = try classifyWindow(actualPID: 200, expectedPID: 100,
        role: { attributeReads += 1; return kAXWindowRole },
        subrole: { attributeReads += 1; return kAXStandardWindowSubrole },
        identifier: { attributeReads += 1; return nil })
    expect(wrongPID == .pidUnproven && attributeReads == 0, "PID mismatch read another app's attributes")
    let excludedRole = try classifyWindow(actualPID: 100, expectedPID: 100,
        role: { kAXMenuRole }, subrole: { attributeReads += 1; return nil },
        identifier: { attributeReads += 1; return nil })
    expect(excludedRole == .excluded && attributeReads == 0, "excluded role triggered extra AX reads")
    // Preserve specific upstream failures instead of rewriting them to inventory errors.
    for code in ["deadline_exceeded", "permission_denied", "unsupported_modal", "ax_unavailable"] {
        do {
            _ = try classifyWindow(actualPID: 100, expectedPID: 100,
                role: { throw failure(code, "original") }, subrole: { nil }, identifier: { nil })
            preconditionFailure("read failure was swallowed")
        } catch let error as NativeFailure {
            expect(error.code == code && error.message == "original", "original error was replaced")
        }
    }

    var missingID = decoration
    missingID.exactIDFailure(.success) // SPI succeeded but produced ID zero.
    expect(missingID.axErrors.isEmpty, "ID zero fabricated an AX error")
    expectFailure(missingID, "exact_id_zero=1")
    var unavailable = decoration
    unavailable.exactIDFailure(.cannotComplete)
    expectFailure(unavailable, "exact_id_unproven=1")
    expect(unavailable.axErrors == [AXError.cannotComplete.rawValue], "SPI error code lost")
    for _ in 0..<128 { unavailable.exactIDFailure(.invalidUIElement) }
    expect(unavailable.axErrors.count == 8, "AX error samples are unbounded")
    expect(unavailable.counts["exact_id_unproven"] == 129, "AX errors beyond sample cap not counted")
    expectFailure(unavailable, "exact_id_unproven=129")
    for reason in ["cg_owner_unmatched", "duplicate_id"] {
        var mixed = decoration
        mixed.increment(reason)
        expectFailure(mixed, "\(reason)=1")
    }
    do { try missingAX.requireProven() }
    catch let error as NativeFailure {
        expect(!error.message.contains("DO_NOT_INCLUDE_THIS_TITLE"), "window title leaked into diagnostic")
        expect(!error.message.contains("200"), "peer PID leaked into diagnostic")
        let inventory = error.details?["inventory"] as? [String: Any]
        let counters = inventory?["diagnostics"] as? [String: Int]
        expect(counters?["ax_window_count"] == 0, "structured AX count missing")
        expect(counters?["window_server_count"] == missingAX.counts["window_server_count"], "structured CG count missing")
    }
}
try checkInventory()
private func checkSemanticSerialization() throws {
    expect(semanticRole(kAXButtonRole) == "button", "native button role was not normalized")
    expect(semanticRole(kAXCheckBoxRole) == "checkbox", "native checkbox role was not normalized")
    expect(semanticRole(kAXSliderRole) == "slider", "native slider role was not normalized")
    expect(semanticRole(kAXTextFieldRole) == "text_field", "native text field role was not normalized")
    for (native, expected) in [(NSAccessibility.Role.link.rawValue, "link"), (kAXTableRole, "table"),
                               (kAXRowRole, "row"), (kAXCellRole, "cell"), (kAXListRole, "list"),
                               (kAXTabGroupRole, "tab_group"), (kAXPopUpButtonRole, "pop_up_button"),
                               (kAXMenuItemRole, "menu_item"), (kAXMenuBarItemRole, "menu_item"),
                               (kAXMenuBarRole, "menu_bar"), (kAXMenuRole, "menu"), (kAXHeadingRole, "heading")] {
        expect(semanticRole(native) == expected, "known native role was not normalized: \(expected)")
    }
    expect(semanticRole(kAXRadioButtonRole, subrole: NSAccessibility.Subrole.tabButtonSubrole.rawValue) == "tab",
           "native tab subrole was not normalized")
    expect(semanticRole(kAXButtonRole, subrole: "unrecognized") == "button", "unknown subrole changed role")
    expect(semanticRole("provider-specific role") == "unknown", "unknown role was guessed from prose")
    // Creating an opaque AX object makes no attribute requests or desktop reads.
    let native = AXUIElementCreateApplication(0)
    for enabled: Bool? in [nil, false, true] {
        let element = NativeElement(id: 1, identity: 1, element: native, label: "display-only text",
                                    role: "button", name: "Action", nameIncomplete: false,
                                    value: "current value", valueTruncated: false, enabled: enabled,
                                    pressCapability: enabled == true ? .action : nil, canSetValue: false,
                                    menuActions: [], regionProof: nil)
        let bytes = try JSONSerialization.data(withJSONObject: element.json)
        let wire = try JSONSerialization.jsonObject(with: bytes) as! [String: Any]
        expect(wire["role"] as? String == "button", "semantic role was derived from label")
        expect(wire["name"] as? String == "Action", "semantic name lost its own attribute")
        expect(wire["value"] as? String == "current value", "semantic value lost its own attribute")
        expect(wire["label"] as? String == "display-only text", "legacy label changed")
        expect(wire["name_incomplete"] == nil && wire["value_truncated"] == nil,
               "complete fields were reported as incomplete")
        if let enabled { expect(wire["enabled"] as? Bool == enabled, "enabled Boolean changed") }
        else { expect(wire["enabled"] is NSNull, "unknown enabled state was fabricated") }
        expect(wire["actions"] as? [String] == (enabled == true ? ["press"] : []),
               "element advertises an unavailable action")
        expect(wire["can_press"] as? Bool == (enabled == true), "legacy can_press disagrees with actions")
    }
    let unnamed = NativeElement(id: 2, identity: 2, element: native, label: "AXGroup", role: "group",
                                name: nil, nameIncomplete: false, value: nil, valueTruncated: false,
                                enabled: nil, pressCapability: nil, canSetValue: false,
                                menuActions: [], regionProof: nil).json
    expect(unnamed["name"] is NSNull && unnamed["value"] is NSNull,
           "missing semantic values must remain null, without label inference")
    let preview = NativeElement(id: 3, identity: 3, element: native, label: "AXGroup", role: "group",
                                 name: nil, nameIncomplete: true, value: "current", valueTruncated: true,
                                 enabled: nil, pressCapability: nil, canSetValue: false,
                                 menuActions: [], regionProof: nil).json
    expect(preview["name_incomplete"] as? Bool == true && preview["value_truncated"] as? Bool == true,
           "the missing name and shortened value both require explicit proof gaps")
}
try checkSemanticSerialization()
let missingPixelTarget = dtwValidatePixelTarget([
    "deadline_unix_ms": UInt64((Date().timeIntervalSince1970 + 5) * 1_000)
])
expect(missingPixelTarget?["error"] as? String == "invalid_request",
       "pixel guard accepted a legacy request without a typed target")
private func checkFocusEpoch() {
    var epoch = FocusEpoch(initialPID: 10, targetPID: 20)
    epoch.activated(10)
    expect(!epoch.invalidated, "Initial foreground sample prematurely invalidated focus establishment")
    epoch.activated(20)
    expect(epoch.reachedTarget && !epoch.invalidated, "Expected activation was not recorded")
    expect(epoch.retarget(20), "Repeated focus of the same app invalidated the active epoch")
    epoch.activated(30); epoch.activated(20)
    expect(epoch.invalidated, "Leave then return incorrectly regained foreground ownership")
    expect(!epoch.retarget(20), "Repeated explicit focus revived an invalidated epoch")
    expect(!epoch.retarget(10), "Retargeting to the initial app revived an invalidated epoch")

    var beforeArrival = FocusEpoch(initialPID: 10, targetPID: 20)
    beforeArrival.activated(30); beforeArrival.activated(20)
    expect(beforeArrival.invalidated, "External activation during establishment was forgotten")
}
private func checkWindowFocusEpoch() {
    var epoch = FocusEpoch(initialPID: 10, targetPID: 20, targetWindow: 100)
    epoch.focusedWindow(200) // Old key window before the requested focus reaches 100.
    expect(!epoch.invalidated, "Old key window prematurely invalidated focus establishment")
    epoch.activated(20); epoch.focusedWindow(100)
    expect(epoch.reachedWindow, "Exact target arrival was not recorded")
    expect(epoch.retarget(20, window: 100), "Repeated exact window focus invalidated the active epoch")
    epoch.focusedWindow(200); epoch.focusedWindow(100)
    expect(epoch.invalidated, "Sibling window leave/return revived foreground ownership")
    expect(!epoch.retarget(20, window: 100), "Window epoch became reusable after external change")

    var owned = FocusEpoch(initialPID: 10, targetPID: 20, targetWindow: 100)
    owned.activated(20); owned.focusedWindow(100)
    expect(owned.retarget(20, window: 200), "An explicit sibling focus could not update the expected window")
    owned.focusedWindow(100); owned.focusedWindow(200)
    expect(owned.reachedWindow && !owned.invalidated, "Owned sibling transition was treated as external")
    owned.focusedWindow(100); owned.focusedWindow(200)
    expect(owned.invalidated, "A later external sibling transition was forgotten")
}
checkWindowFocusEpoch()
private func checkBackgroundStepScope() throws {
    let app = NativeApp(identity: "owned", pid: 100, generation: 5)
    let target = NativeTarget(app: app, nativeID: 10, generation: 7)
    let milliseconds = UInt64((Date().timeIntervalSince1970 + 10) * 1_000)
    let context = try RequestContext(["deadline_unix_ms": milliseconds])
    let scope = BackgroundInputValidation(target: target, deadlineMilliseconds: milliseconds,
                                          keyboard: true, context: context, window: nil)
    expect(scope.matches(target: target, deadlineMilliseconds: milliseconds, keyboard: true),
           "Same admitted input action could not reuse its validation context")
    expect(!scope.matches(target: target, deadlineMilliseconds: milliseconds + 1, keyboard: true),
           "A later deadline extended an admitted action")
    expect(!scope.matches(target: target, deadlineMilliseconds: milliseconds, keyboard: false),
           "Pointer action reused keyboard validation")
    let replaced = NativeTarget(app: app, nativeID: 10, generation: 8)
    expect(!scope.matches(target: replaced, deadlineMilliseconds: milliseconds, keyboard: true),
           "A replacement window reused prior validation")
    expect(scope.context === context && scope.context.deadline.uptime == context.deadline.uptime,
           "Background step re-created the original monotonic deadline")
}
checkFocusEpoch()
try checkBackgroundStepScope()
private func checkExitedKernelProcess() {
    var info = kinfo_proc()
    info.kp_proc.p_pid = 123; info.kp_proc.p_stat = Int8(SZOMB)
    expect(isExitedKernelProcess(info, pid: 123), "Unreaped exited child was treated as live")
    expect(!isExitedKernelProcess(info, pid: 124), "Another PID proved death")
    for status: Int8 in [0, 1, 2, 3, 4] {
        info.kp_proc.p_stat = status
        expect(!isExitedKernelProcess(info, pid: 123), "Unknown, sleeping or suspended process was retired")
    }
    info.kp_proc.p_stat = Int8(SZOMB); info.kp_proc.p_pid = 0
    expect(!isExitedKernelProcess(info, pid: 123), "Empty kernel process record proved death")
}
checkExitedKernelProcess()
private func checkSharingIndicatorSurface() throws {
    struct Node { var role: String; var identity: String? = nil; var description: String? = nil; var title: String? = nil; var children: [Int] }
    var nodes = [
        Node(role: kAXWindowRole, children: [1]),
        Node(role: kAXGroupRole, children: [2]),
        Node(role: kAXButtonRole, description: "WindowSharingSessionButton", children: [])
    ]
    func check() throws -> Bool {
        try sharingIndicatorSurface(0, role: { nodes[$0].role }, identifier: { nodes[$0].identity },
            description: { nodes[$0].description }, title: { nodes[$0].title }, children: { nodes[$0].children })
    }
    var matched = try check()
    expect(matched, "Native sharing indicator was treated as document content")
    nodes[0].children = [1, 2]
    matched = try check()
    expect(!matched, "A real window with other content was hidden")
    nodes[0].children = [1]; nodes[2].description = "Sharing"
    matched = try check()
    expect(!matched, "A label/shape heuristic excluded a normal button")
    nodes[2].identity = "WindowSharingSessionButton"
    matched = try check()
    expect(matched, "Native indicator identifier was ignored")
    nodes[2].identity = nil; nodes[2].description = nil; nodes[2].title = "WindowSharingSessionButton"
    matched = try check()
    expect(matched, "Real AppKit sharing control AXTitle was ignored")
    nodes[2].title = nil; nodes[0].title = "WindowSharingSessionButton"
    matched = try check()
    expect(!matched, "A document title alone hid its content")
}
try checkSharingIndicatorSurface()
let mergedWindows = mergeWindowInventoryRows(
    all: [[kCGWindowNumber as String: UInt32(10), "revision":"old"], [kCGWindowNumber as String: UInt32(20)]],
    visible: [[kCGWindowNumber as String: UInt32(30)], [kCGWindowNumber as String: UInt32(10), "revision":"new"]])
expect(mergedWindows.compactMap { $0[kCGWindowNumber as String] as? UInt32 } == [30,10,20], "New visible window was lost or duplicated")
expect(mergedWindows[1]["revision"] as? String == "new", "Older all-window metadata replaced visible metadata")
expect(inputCreatedWindowAllowed(admitted:true, candidate:12, known:[10,11]), "Input-created window was rejected")
expect(!inputCreatedWindowAllowed(admitted:false, candidate:12, known:[10,11]), "Read/focus alone authorized a new window")
expect(!inputCreatedWindowAllowed(admitted:true, candidate:11, known:[10,11]), "Existing sibling selection was treated as input-created")
expect(!inputCreatedWindowAllowed(admitted:true, candidate:0, known:[10,11]), "Unproven window identity was admitted")
for (alias, expected) in [("CTRL", "control"), ("WIN", "meta"), ("FN", "fn")] {
    expect(dtwModifier(alias)?.0 == dtwModifier(expected)?.0, "Foreground modifier alias diverged")
}
for (alias, expected) in [("PG_DOWN", "pagedown"), ("LEFT_ARROW", "left"),
    ("DELETE_FORWARD", "forwarddelete"), ("BKSP", "backspace"), ("KP_ENTER", "enter"),
    ("CAPS_LOCK", "capslock")] {
    expect(dtwKeyCode(alias) != nil && dtwKeyCode(alias) == dtwKeyCode(expected), "Foreground key alias diverged")
}
print("Native inventory controls passed (\(inventoryAssertions) assertions; no GUI access)")
