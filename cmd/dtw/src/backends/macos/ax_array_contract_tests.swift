// Pure AX-result controls: create references, but issue no AX/GUI requests.
private func checkTextPressCapabilities() throws {
    // A focusable select-only ComboBox must execute Press to open its list.
    var expanded = false
    var focused = false
    let selectOnly = textInputReceiver(role: kAXComboBoxRole, editableValue: { false })
    let capability = textPressCapability(textReceiver: selectOnly, press: true, focusWritable: { true })
    switch capability {
    case .action?: expanded = true
    case .focus?: focused = true
    default: preconditionFailure("Select-only ComboBox lost Press")
    }
    precondition(expanded && !focused && !selectOnly)
    for role in [kAXTextFieldRole, kAXTextAreaRole, kAXComboBoxRole] {
        let receiver = textInputReceiver(role: role, editableValue: { true })
        precondition(receiver)
        guard case .focus? = textPressCapability(textReceiver: receiver, press: true, focusWritable: { true }) else {
            preconditionFailure("Editable text control did not prefer exact receiver focus")
        }
        guard case .action? = textPressCapability(textReceiver: receiver, press: true, focusWritable: { false }) else {
            preconditionFailure("Unavailable focus lost the existing Press fallback")
        }
    }
    let button = textInputReceiver(role: kAXButtonRole) {
        preconditionFailure("Action roles must not query text writability")
    }
    precondition(!button)
    guard case .action? = textPressCapability(textReceiver: button, press: true, focusWritable: {
        preconditionFailure("Non-text controls must not query focus writability")
    }) else { preconditionFailure("Action control lost Press") }
    precondition(textPressCapability(textReceiver: false, press: false, focusWritable: { true }) == nil)
    do {
        _ = try textInputReceiver(role: kAXComboBoxRole) { throw failure("deadline_exceeded", "original read failure") }
        preconditionFailure("Editable capability read error was swallowed")
    } catch let error as NativeFailure { precondition(error.code == "deadline_exceeded") }
}
try checkTextPressCapabilities()

private func checkAXArrayCompatibility() throws {
    let children = [AXUIElementCreateApplication(123), AXUIElementCreateApplication(456)]
    let array = children as CFArray
    var copies = 0
    func copy() -> CFArray { copies += 1; return array }
    func rejects(_ code: String, _ body: () throws -> Void) {
        do { try body(); preconditionFailure("unproven AX result accepted") }
        catch let error as NativeFailure { precondition(error.code == code) }
        catch { preconditionFailure("unexpected AX error: \(error)") }
    }
    let fastCount = try resolvedAXChildCount(result: .success, count: 2, copy: copy)
    precondition(fastCount == 2)
    precondition(copies == 0)
    for error: AXError in [.failure, .attributeUnsupported, .noValue, .notImplemented, .illegalArgument] {
        let count = try resolvedAXChildCount(result: error, count: 0, copy: copy)
        precondition(count == 2)
        let range = try resolvedAXChildRange(result: error, value: nil, index: 1, count: 17, copy: copy)
        precondition(range.count == 1 && CFEqual(range[0], children[1]))
    }
    precondition(copies == 10)
    for error: AXError in [.invalidUIElement, .cannotComplete, .apiDisabled] {
        rejects("children_unavailable") { _ = try resolvedAXChildCount(result: error, count: 0, copy: copy) }
        rejects("children_unavailable") { _ = try resolvedAXChildRange(result: error, value: nil, index: 0, count: 1, copy: copy) }
    }
    precondition(copies == 10, "transport/identity errors retried through array copy")
    rejects("children_unavailable") { _ = try resolvedAXChildRange(result: .success, value: [] as CFArray, index: 0, count: 1, copy: copy) }
    precondition(copies == 10, "empty successful range hid a count/range race")
    rejects("children_unavailable") { _ = try resolvedAXChildRange(result: .failure, value: nil, index: 2, count: 1, copy: copy) }
    rejects("children_unavailable") {
        _ = try resolvedAXChildRange(result: .failure, value: nil, index: 0, count: 1) { ["impostor"] as CFArray }
    }
    rejects("children_unavailable") { _ = try checkedAXChildren("wrong type" as CFString, result: .success, required: false) }
    rejects("children_unavailable") { _ = try checkedAXChildren(nil, result: .failure, required: false) }
    rejects("modal_state_unproven") { _ = try checkedAXChildren(nil, result: .noValue, required: true) }
    let empty = try checkedAXChildren(nil, result: .attributeUnsupported, required: false)
    precondition(CFArrayGetCount(empty) == 0)
    rejects("children_unavailable") {
        _ = try checkedAXChildren(Array(repeating: NSNull(), count: 32_769) as CFArray, result: .success, required: false)
    }
    rejects("deadline_exceeded") {
        _ = try resolvedAXChildCount(result: .failure, count: 0) { throw failure("deadline_exceeded", "original deadline") }
    }
    for code in ["children_unavailable", "ax_unavailable", "semantic_window_unavailable", "modal_state_unproven"] {
        precondition(requiresVisualInput(failure(code, "capability unavailable")))
    }
    for code in ["target_changed", "stale_window", "app_changed", "cancelled", "permission_required", "deadline_exceeded"] {
        precondition(!requiresVisualInput(failure(code, "original authority error")))
    }
    var visualEpoch = FocusEpoch(initialPID: 123, targetPID: 123)
    visualEpoch.focusedWindow(10); visualEpoch.focusedWindow(20)
    precondition(!visualEpoch.invalidated, "visual application scope depends on AX window callbacks")
    visualEpoch.activated(456); visualEpoch.activated(123)
    precondition(visualEpoch.invalidated, "leave/return revived visual foreground ownership")
}
try checkAXArrayCompatibility()
print("AX count/range compatibility, malformed arrays, budgets and visual route authority controls passed; no AX/GUI requests")

private func checkLocatorScopes() throws {
    for raw in [nil, NSNull(), 10, "", " "] as [Any?] {
        var reason: String?
        _ = discoveryRole(raw, filtered: true, reason: &reason)
        precondition(reason != nil, "A missing role could hide a duplicate parent or pre-existing receipt")
        let first = reason
        _ = discoveryRole(kAXButtonRole, filtered: true, reason: &reason)
        precondition(reason == first)
        reason = "ownership_unproven"
        _ = discoveryRole(raw, filtered: true, reason: &reason)
        precondition(reason == "ownership_unproven")
    }
    var reason: String?
    _ = discoveryRole(nil, filtered: false, reason: &reason)
    _ = discoveryRole("AXKnownCustomGroup", filtered: true, reason: &reason)
    _ = discoveryRole(kAXUnknownRole, filtered: true, reason: &reason)
    precondition(reason == nil)
    let admission = ["_locator_before_ns": NSNumber(value: 100)]
    try checkLocatorAdmission([:], now: { 101 })
    try checkLocatorAdmission(admission, now: { 99 })
    // Preflight passed, but an AX read used the remaining admission time.
    for prior in [false, true] {
        var changed = prior
        var activations = 0
        do {
            try locatorFocusEffect(admission, changed: &changed, now: { 100 }) { activations += 1 }
            preconditionFailure("Focus effect started after admission elapsed")
        } catch let error as NativeFailure { precondition(error.code == "wait_timeout") }
        precondition(changed == prior && activations == 0)
        try locatorFocusEffect(admission, changed: &changed, now: { 99 }) { activations += 1 }
        precondition(changed && activations == 1)
    }
    for timestamp: UInt64 in [100, 101] {
        do {
            try checkLocatorAdmission(admission, now: { timestamp })
            preconditionFailure("Native input must not start at or after the deadline")
        } catch let error as NativeFailure { precondition(error.code == "wait_timeout") }
    }
    let window = try NativeQuery(["scope": ["kind": "named_window"]])
    let descendants = try NativeQuery(["scope": ["kind": "descendants"]])
    precondition(window.isWindowScope && !descendants.isWindowScope)
    let title = "café 中文"
    precondition(locatorTitleMatches(title, surface: title, accessible: title))
    for other in [nil, "Café 中文", "cafe\u{301} 中文", title + " "] as [String?] {
        precondition(!locatorTitleMatches(title, surface: other, accessible: title))
        precondition(!locatorTitleMatches(title, surface: title, accessible: other))
    }
    for size in [0, 256, 257] {
        let name = String(repeating: "账", count: size)
        precondition(locatorTitleMatches(name, surface: name, accessible: name) == (size == 256))
    }
    // The title or label alone cannot substitute for the original retained AX
    // objects. The same child may now be in its sibling row or a new window.
    let chain = [7: 6, 6: 5, 5: 1, 4: 1]
    func matches(_ parents: [Int: Int], container: Int? = 5, root: Int = 1) -> Bool {
        locatorLineage(7, container: container, root: root, equal: ==, parent: { parents[$0] })
    }
    precondition(matches(chain))
    precondition(matches(chain, container: nil))
    precondition(matches(chain, container: 1))
    precondition(!matches(chain, container: 7))
    precondition(!matches(chain, root: 2))
    precondition(!matches([7: 6, 6: 4, 4: 1]))
    precondition(!matches([7: 6, 6: 5]))
    precondition(!matches([7: 6, 6: 5, 5: 6]))
    precondition(!locatorLineage(0, container: 1, root: 41, equal: ==, parent: { $0 + 1 }))
    do {
        _ = try locatorLineage(7, container: 5, root: 1, equal: ==, parent: { _ in
            throw failure("deadline_exceeded", "proof stopped")
        })
        preconditionFailure("A missing AX link must not permit input")
    } catch let error as NativeFailure { precondition(error.code == "deadline_exceeded") }
    precondition(NativePressCapability.action.directlyPressable)
    precondition(!NativePressCapability.focus.directlyPressable)
    precondition(!NativePressCapability.selection(AXUIElementCreateApplication(123)).directlyPressable)
}
try checkLocatorScopes()
print("Exact window title and retained named descendant lineage controls passed; no AX or GUI requests")

private func checkTimeoutPressIdentity() throws {
    // A timeout-only click has neither a named window nor a named parent.
    // An earlier name check cannot cover the reads made during preparation.
    for request in [["_locator_input": true], ["_locator_input": true, "_locator_before_ns": 100]] as [[String: Any]] {
        guard let scope = NativeLocatorScope.forInput(request, retained: nil) else {
            preconditionFailure("A timed press lost the control identity check")
        }
        var current = "Reviewed"
        var presses = 0
        func admit(_ change: () throws -> Void) throws {
            try scope.proveChild(nameIncomplete: false, lineage: change, identity: {
                try requireRetainedSemanticName("Reviewed", current: current, unavailable: false)
            })
            presses += 1
        }
        try admit {}
        do {
            try admit { current = "Send" }
            preconditionFailure("A control renamed during the final AX reads was pressed")
        } catch let error as NativeFailure { precondition(error.code == "target_changed") }
        do {
            try admit { throw failure("scope_changed", "The button moved to a different root") }
            preconditionFailure("A control outside the original root was pressed")
        } catch let error as NativeFailure { precondition(error.code == "scope_changed") }
        precondition(presses == 1)
    }
}
try checkTimeoutPressIdentity()

private func checkLocatorSetterReadback() throws {
    let decomposed = "cafe\u{301}"
    let composed = "café"
    precondition(decomposed == composed && !decomposed.utf8.elementsEqual(composed.utf8))
    let legacy = NativeLocatorScope.forInput([:], retained: nil)
    precondition(legacy == nil)
    // The legacy setter accepts canonical equivalents without a locator proof.
    try requireSetterReadback(decomposed, actual: composed, scope: legacy, sameRoot: false) {
        preconditionFailure("A legacy setter must not require a locator")
    }
    let window = LocatorWindow(root: AXUIElementCreateApplication(123), title: "Ledger", document: nil)
    let retained = NativeLocatorScope(window: window, container: nil)
    let existing = NativeLocatorScope.forInput(["_locator_input": true], retained: retained)
    precondition(existing?.window?.title == "Ledger")
    for scope in [existing,
                  NativeLocatorScope.forInput(["_locator_input": true], retained: nil),
                  NativeLocatorScope.forInput(["_locator_input": true, "_locator_before_ns": 100], retained: nil)] {
        precondition(scope != nil, "Both zero and positive timeouts require locator identity checks")
        var checks = 0
        try requireSetterReadback(decomposed, actual: decomposed, scope: scope, sameRoot: true) { checks += 1 }
        do {
            try requireSetterReadback(decomposed, actual: composed, scope: scope, sameRoot: true) { checks += 1 }
            preconditionFailure("A normalized value cannot satisfy exact readback")
        } catch let error as NativeFailure { precondition(error.code == "value_mismatch") }
        do {
            try requireSetterReadback(decomposed, actual: decomposed, scope: scope, sameRoot: false) {
                preconditionFailure("A different AX root cannot supply a receipt")
            }
            preconditionFailure("Window replacement was ignored")
        } catch let error as NativeFailure { precondition(error.code == "scope_changed") }
        do {
            try requireSetterReadback(decomposed, actual: decomposed, scope: scope, sameRoot: true) {
                checks += 1
                try requireRetainedSemanticName("Note", current: "Other note", unavailable: false)
            }
            preconditionFailure("A renamed editor cannot confirm a setter")
        } catch let error as NativeFailure { precondition(error.code == "target_changed") }
        precondition(checks == 3)
    }
}
try checkLocatorSetterReadback()

private func checkLocatorChildCoverage() throws {
    // Exercise the count-to-copy fallback with the same requirement that
    // discovery carries across page boundaries. No live AX reads are involved.
    func fallback(_ role: String, _ status: AXError, filtered: Bool = true,
                  descendantRoot: Bool = false, value: CFArray? = nil) throws -> Int {
        let required = discoveryRequiresChildren(role, filtered: filtered, descendantRoot: descendantRoot)
        return try resolvedAXChildCount(result: .attributeUnsupported, count: 0) {
            try checkedAXChildren(value, result: status, required: required)
        }
    }
    for status: AXError in [.noValue, .attributeUnsupported] {
        for role in [kAXGroupRole, kAXRowRole, kAXCellRole, kAXTableRole, kAXScrollAreaRole, "AXWebArea"] {
            do {
                _ = try fallback(role, status)
                preconditionFailure("An unreadable nested container cannot prove uniqueness or absence")
            } catch let error as NativeFailure { precondition(error.code == "modal_state_unproven") }
        }
        do {
            _ = try fallback(kAXUnknownRole, status, descendantRoot: true)
            preconditionFailure("A retained descendants root must prove its own child inventory")
        } catch let error as NativeFailure { precondition(error.code == "modal_state_unproven") }
        for role in [kAXStaticTextRole, kAXButtonRole, kAXTextFieldRole, kAXUnknownRole] {
            let count = try fallback(role, status)
            precondition(count == 0, "An ordinary leaf need not implement AXChildren")
        }
        let preview = try fallback(kAXGroupRole, status, filtered: false)
        precondition(preview == 0)
    }
    let empty = try fallback(kAXGroupRole, .success, descendantRoot: true, value: [] as CFArray)
    let populated = try fallback(kAXGroupRole, .success, value: [AXUIElementCreateApplication(123)] as CFArray)
    precondition(empty == 0 && populated == 1)
}
try checkLocatorChildCoverage()

private func checkVerifiedPressScope() throws {
    let original = LocatorWindow(root: 7, title: "Ledger", document: try locatorDocument("file:///a"))
    try original.requireSame(root: 7, title: "Ledger", document: locatorDocument("file:///a"), equal: ==)
    for (root, title, value) in [(8, "Ledger", "file:///a"), (7, "Other", "file:///a"),
                                 (7, "Ledger", "file:///b"), (7, "Ledger", nil)] as [(Int, String, String?)] {
        do {
            try original.requireSame(root: root, title: title, document: locatorDocument(value), equal: ==)
            preconditionFailure("An unrelated document supplied a receipt")
        } catch let error as NativeFailure { precondition(error.code == "scope_changed") }
    }
    let untitled = LocatorWindow(root: 7, title: "Ledger", document: nil)
    try untitled.requireSame(root: 7, title: "Ledger", document: nil, equal: ==)
    do {
        try untitled.requireSame(root: 7, title: "Ledger", document: locatorDocument("file:///a"), equal: ==)
        preconditionFailure("A new document cannot confirm a receipt")
    } catch let error as NativeFailure { precondition(error.code == "scope_changed") }
    for malformed in [42, String(repeating: "a", count: 8193)] as [Any] {
        do {
            _ = try locatorDocument(malformed)
            preconditionFailure("Malformed or truncated document identity")
        } catch let error as NativeFailure { precondition(error.code == "selector_unproven") }
    }

    var events: [String] = []
    for sheet in [false, true] {
        events = []
        do {
            let window = try locatorPressWindow(1, verify: true, proveAbsence: {
                events.append("scanned")
            }, validateForInput: {
                events.append("input")
                if sheet { throw failure("modal_blocked", "A sheet opened during the scan") }
                return 2
            })
            precondition(!sheet && window == 2)
            events.append("dispatch")
        } catch let error as NativeFailure { precondition(sheet && error.code == "modal_blocked") }
        precondition(events == (sheet ? ["scanned", "input"] : ["scanned", "input", "dispatch"]))
    }
    let plain = try locatorPressWindow(9, verify: false, proveAbsence: {
        preconditionFailure("Unexpected receipt scan")
    }, validateForInput: { throw failure("unexpected_probe", "Unnecessary duplicate validation") })
    precondition(plain == 9)
}
try checkVerifiedPressScope()
