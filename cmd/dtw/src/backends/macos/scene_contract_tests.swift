// Append after Input.swift, Native.swift, Scene.swift. No desktop/AX/SCK reads.
private let priorReadLimit = dtwPassiveReads
dtwWithReadLimit(["_passive_read": true]) {
    precondition(dtwPassiveReads)
    dtwWithReadLimit(["_passive_read": false]) {
        precondition(dtwPassiveReads)
        var samples = 0
        let associated = try? AssociationProofScope.full.provePixels {
            samples += 1
            return true
        }
        if associated != false || samples != 0 {
            print("Passive association attempted a window sample")
            exit(1)
        }
        precondition(!permissionGranted("accessibility", request: true,
           preflight: { false }, prompt: { preconditionFailure("fenced read opened a prompt") }))
    }
}
precondition(dtwPassiveReads == priorReadLimit)
private let cursorLevel = Int(CGWindowLevelForKey(.cursorWindow))
private let cursorExecutable = windowServerExecutable
precondition(isSystemCursor(layer: cursorLevel, executable: { cursorExecutable }))
precondition(!isSystemCursor(layer: cursorLevel, executable: { "/Applications/Fake.app/Contents/MacOS/WindowServer" }))
precondition(!isSystemCursor(layer: cursorLevel, executable: { nil }))
precondition(!isSystemCursor(layer: cursorLevel - 1, executable: { cursorExecutable }))
private let frameArea = CGRect(x: -50, y: 20, width: 400, height: 210)
private func frameWindow(_ id: UInt32, _ bounds: CGRect, _ alpha: Double = 1) -> [String: Any] {
    [kCGWindowNumber as String: id, kCGWindowOwnerPID as String: Int32(401),
     kCGWindowLayer as String: 0, kCGWindowAlpha as String: alpha,
     kCGWindowBounds as String: bounds.dictionaryRepresentation]
}
private func dtwUnobscuredSurface(_ rows: [[String: Any]], id: CGWindowID, pid: pid_t, bounds: CGRect) -> Bool {
    visualStack(rows, id: id, pid: pid, bounds: bounds)?.isEmpty == true
}
private let frameTarget = frameWindow(7, frameArea)
private let frameObstruction = frameWindow(8, CGRect(x: 200, y: 110, width: 1, height: 1), 0.001)
precondition(dtwUnobscuredSurface([frameTarget, frameObstruction], id: 7, pid: 401, bounds: frameArea))
precondition(!dtwUnobscuredSurface([frameObstruction, frameTarget], id: 7, pid: 401, bounds: frameArea))
precondition(!dtwUnobscuredSurface([[:], frameTarget], id: 7, pid: 401, bounds: frameArea))
precondition(!dtwUnobscuredSurface([frameTarget], id: 7, pid: 400, bounds: frameArea))
precondition(!dtwUnobscuredSurface([frameTarget], id: 7, pid: 401, bounds: frameArea.offsetBy(dx: 1, dy: 0)))
precondition(!dtwUnobscuredSurface([frameWindow(7, frameArea, 0.99)], id: 7, pid: 401, bounds: frameArea))
precondition(!dtwUnobscuredSurface([frameWindow(9, frameArea, 0), frameTarget], id: 7, pid: 401, bounds: frameArea))
// Padding is not an alpha channel. A single nonzero alpha even at the
// last logical pixel must invalidate the entire overlap.
private func syntheticSurface(_ order: CGBitmapInfo, _ format: CGImageAlphaInfo, byte: Int? = nil) -> CGImage {
    var bytes = [UInt8](repeating: 0, count: 24)
    bytes[11] = 255
    if let byte { bytes[byte] = 1 }
    return CGImage(width: 2, height: 2, bitsPerComponent: 8, bitsPerPixel: 32,
                   bytesPerRow: 12, space: CGColorSpaceCreateDeviceRGB(),
                   bitmapInfo: order.union(CGBitmapInfo(rawValue: format.rawValue)),
                   provider: CGDataProvider(data: Data(bytes) as CFData)!, decode: nil,
                   shouldInterpolate: false, intent: .defaultIntent)!
}
precondition(fullyTransparent(syntheticSurface(.byteOrder32Little, .premultipliedFirst)))
precondition(fullyTransparent(syntheticSurface(.byteOrder32Big, .premultipliedLast)))
precondition(!fullyTransparent(syntheticSurface(.byteOrder32Little, .premultipliedFirst, byte: 19)))
precondition(!fullyTransparent(syntheticSurface(.byteOrder32Big, .premultipliedLast, byte: 19)))
precondition(!fullyTransparent(syntheticSurface(.byteOrder32Big, .premultipliedFirst, byte: 16)))
precondition(!fullyTransparent(syntheticSurface(.byteOrder32Big, .noneSkipLast)))
print("Unobscured single-surface alignment controls passed with synthetic window rows and alpha planes")
private let cover = Window(pid:1,id:1,layer:9,rank:0,rect:CGRect(x:0,y:0,width:100,height:100))
precondition(transparentCovers([cover], permitted:{true}, sample:{_ in 0}))
precondition(!transparentCovers([cover], permitted:{true}, sample:{_ in 1}))
precondition(!transparentCovers([cover], permitted:{true}, sample:{_ in nil}))
private var samples = 0
precondition(!transparentCovers(Array(repeating:cover,count:9),permitted:{true},sample:{_ in samples += 1; return 0}))
precondition(samples == 0)
private var closing = false
precondition(!transparentCovers([cover],permitted:{!closing},sample:{_ in closing = true; return 0}))
samples = 0
precondition(!transparentCovers([cover],permitted:{false},sample:{_ in samples += 1;return 0}))
precondition(samples == 0)

private var clock: TimeInterval = 0
private var waits = 0
precondition(!dtwWaitForScene(until:0.025,stopping:{false},now:{clock},wait:{interval in
    waits += 1; precondition(interval <= 0.01); clock += interval; return false
}))
precondition(waits == 3 && clock == 0.025)
waits = 0
precondition(!dtwWaitForScene(until:1,stopping:{true},now:{0},wait:{_ in waits += 1;return true}))
precondition(waits == 0)
closing = false
precondition(!dtwWaitForScene(until:1,stopping:{closing},now:{0},wait:{_ in closing = true;return true}))
precondition(dtwWaitForScene(until:1,stopping:{false},now:{0},wait:{_ in true}))
print("Point-alpha proof and bounded cancellation controls passed; no SCK/GUI calls")

// Deterministic first-point readiness: closures only, no OS/window/input calls.
private let readyPoint = SurfacePointProof(target: cover, point: CGPoint(x:50,y:50), stack: [], overlayCandidates: [])
private func pointFailure(_ body: () throws -> SurfacePointProof) -> String {
    do { _ = try body(); preconditionFailure("Expected point readiness rejection") }
    catch let error as PointReadinessFailure { return error.result["error"] as? String ?? "missing_error" }
    catch { preconditionFailure("Unexpected point readiness error: \(error)") }
}
private var pointOrder: [String] = []
private var pointAttempts = 0
clock = 0
let settledPoint = try waitForFirstPoint(deadline: 5, stopping: { false }, now: { clock }, validate: { until in
    precondition(until == 0.75)
    pointOrder.append("validate"); return nil
}, prove: { until in
    precondition(until == 0.75)
    pointOrder.append("proof"); pointAttempts += 1
    return pointAttempts == 3 ? readyPoint : nil
}, wait: { interval in
    precondition(interval > 0 && interval <= 0.015)
    pointOrder.append("wait"); clock += interval
})
// A caller can proceed only after proof and the final original-target check.
precondition(settledPoint.target.id == cover.id)
pointOrder.append("dispatch")
precondition(pointOrder == ["validate","proof","validate","wait",
    "validate","proof","validate","wait","validate","proof","validate","dispatch"])

clock = 0
precondition(pointFailure {
    try waitForFirstPoint(deadline: 5, stopping: { false }, now: { clock }, validate: { _ in nil },
                         prove: { until in precondition(until == 0.75); return nil },
                         wait: { clock += $0 })
} == "target_occluded")
precondition(abs(clock - 0.75) < 0.000001)
clock = 0
precondition(pointFailure {
    try waitForFirstPoint(deadline: 0.025, stopping: { false }, now: { clock }, validate: { _ in nil },
                         prove: { until in precondition(until == 0.025); return nil },
                         wait: { clock += $0 })
} == "deadline_exceeded")
precondition(clock == 0.025)

pointAttempts = 0
precondition(pointFailure {
    try waitForFirstPoint(deadline: 1, stopping: { true }, now: { 0 },
                         validate: { _ in preconditionFailure("Cancelled validation ran") },
                         prove: { _ in pointAttempts += 1; return readyPoint },
                         wait: { _ in preconditionFailure("Cancelled readiness waited") })
} == "native_stopping")
precondition(pointAttempts == 0)

clock = 0
precondition(pointFailure {
    try waitForFirstPoint(deadline: 1, stopping: { false }, now: { clock },
                         validate: { _ in clock = 0.8; return nil },
                         prove: { _ in preconditionFailure("Validation exceeded readiness budget") })
} == "target_occluded")
clock = 0
precondition(pointFailure {
    try waitForFirstPoint(deadline: 0.025, stopping: { false }, now: { clock }, validate: { _ in nil },
                         prove: { _ in clock = 0.03; return readyPoint })
} == "deadline_exceeded")
closing = false
precondition(pointFailure {
    try waitForFirstPoint(deadline: 1, stopping: { closing }, now: { 0 }, validate: { _ in nil },
                         prove: { _ in closing = true; return readyPoint })
} == "native_stopping")
closing = false
precondition(pointFailure {
    try waitForFirstPoint(deadline: 1, stopping: { closing }, now: { 0 },
                         validate: { _ in closing = true; return nil },
                         prove: { _ in preconditionFailure("Cancelled validation admitted proof") })
} == "native_stopping")

precondition(pointFailure {
    try waitForFirstPoint(deadline: 1, stopping: { false }, now: { 0 },
                         validate: { _ in ["error":"target_changed"] },
                         prove: { _ in preconditionFailure("Invalid original target admitted proof") },
                         wait: { _ in preconditionFailure("Invalid target was retried") })
} == "target_changed")
private var pointTargetMoved = false
precondition(pointFailure {
    try waitForFirstPoint(deadline: 1, stopping: { false }, now: { 0 },
                         validate: { _ in pointTargetMoved ? ["error":"stale_observation"] : nil },
                         prove: { _ in pointTargetMoved = true; return readyPoint },
                         wait: { _ in preconditionFailure("Moved target was retried") })
} == "stale_observation")
precondition(pointFailure {
    try waitForFirstPoint(deadline: 1, stopping: { false }, now: { 0 }, validate: { _ in nil },
                         prove: { _ in throw PointReadinessFailure(result: ["error":"stale_observation"]) },
                         wait: { _ in preconditionFailure("Invalid proof target was retried") })
} == "stale_observation")
// Native deadlines are rounded to milliseconds. Expiring the local 750ms
// validation cap must not claim that the enclosing action deadline expired.
for failingValidation in [1, 2] {
    for returnedAt in [0.7495, 0.75] {
        clock = 0
        var validations = 0
        do {
            _ = try waitForFirstPoint(deadline: 5, stopping: { false }, now: { clock }, validate: { until in
                precondition(until == 0.75)
                validations += 1
                guard validations == failingValidation else { return nil }
                clock = returnedAt
                return ["error":"deadline_exceeded", "message":"Request deadline elapsed"]
            }, prove: { _ in
                precondition(failingValidation == 2)
                return readyPoint
            }, wait: { _ in preconditionFailure("Local expiry must not retry") })
            preconditionFailure("Local validation expiry admitted a click")
        } catch let error as PointReadinessFailure {
            precondition(error.result["error"] as? String == "target_not_ready")
            let message = error.result["message"] as? String ?? ""
            precondition(message.contains("Local point readiness") && message.contains("no click posted")
                && message.contains("Refresh the target"))
        }
        precondition(validations == failingValidation)
    }
}
// The shorter real action deadline remains a deadline error, including its
// rounded native boundary. A late result cannot turn full expiry into readiness.
for (actionDeadline, returnedAt) in [(0.5, 0.4995), (0.5, 0.5), (5.0, 5.0)] {
    clock = 0
    precondition(pointFailure {
        try waitForFirstPoint(deadline: actionDeadline, stopping: { false }, now: { clock }, validate: { _ in
            clock = returnedAt
            return ["error":"deadline_exceeded"]
        }, prove: { _ in preconditionFailure("Expired action admitted proof") },
           wait: { _ in preconditionFailure("Expired action retried") })
    } == "deadline_exceeded")
}
for original in ["stale_observation", "target_changed", "native_stopping"] {
    clock = 0
    precondition(pointFailure {
        try waitForFirstPoint(deadline: 5, stopping: { false }, now: { clock }, validate: { _ in
            clock = 0.75
            return ["error":original]
        }, prove: { _ in preconditionFailure("Failed target admitted proof") },
           wait: { _ in preconditionFailure("Failed target retried") })
    } == original)
}
clock = 0
closing = false
precondition(pointFailure {
    try waitForFirstPoint(deadline: 5, stopping: { closing }, now: { clock }, validate: { _ in
        clock = 0.7495; closing = true
        return ["error":"deadline_exceeded"]
    }, prove: { _ in preconditionFailure("Cancellation admitted proof") },
       wait: { _ in preconditionFailure("Cancellation retried") })
} == "native_stopping")
closing = false
print("First-point readiness bounds, post-read guards and target invalidation passed; no GUI input")


// Private pointer presentation is optional and reports only its supplied post.
// No event is generated, and a callback can unregister itself without deadlock.
private var pointerPresentations: [(Double, Double, Int32)] = []
dtwSetPointerPresenter { x, y, kind in pointerPresentations.append((x, y, kind)) }
for kind: Int32 in 0...3 { dtwPresentPostedPointer(CGPoint(x: 10, y: 20), kind: kind) }
precondition(pointerPresentations.count == 4)
precondition(pointerPresentations.map { $0.2 } == [0, 1, 2, 3])
precondition(pointerPresentations.allSatisfy { $0.0 == 10 && $0.1 == 20 })
dtwPresentPostedPointer(CGPoint(x: Double.nan, y: 20), kind: 0)
dtwPresentPostedPointer(CGPoint(x: 10, y: 20), kind: 4)
precondition(pointerPresentations.count == 4)
dtwSetPointerPresenter { _, _, _ in dtwSetPointerPresenter(nil) }
dtwPresentPostedPointer(CGPoint(x: 10, y: 20), kind: 1)
dtwPresentPostedPointer(CGPoint(x: 10, y: 20), kind: 2)
precondition(pointerPresentations.count == 4)

// An exact helper window is excluded only while kernel birth and WindowServer
// ownership agree. Sibling windows, spoofed owners and unproven reuse stay.
private let overlayCandidate = SceneOverlayCandidate(pid: 7, birth: 700, windows: [70])
private let overlayWindow = Window(pid: 7, id: 70, layer: 99, rank: 0, rect: cover.rect)
private let helperSibling = Window(pid: 7, id: 71, layer: 99, rank: 1, rect: cover.rect)
private let spoofedOwner = Window(pid: 8, id: 70, layer: 99, rank: 0, rect: cover.rect)
private var overlayReadOrder: [String] = []
private let excluded = withoutVerifiedOverlays([overlayCandidate], birth: { pid in
    overlayReadOrder.append("birth:\(pid)"); return 700
}, read: {
    overlayReadOrder.append("windows"); return [overlayWindow, helperSibling, cover]
})
precondition(overlayReadOrder == ["birth:7", "windows", "birth:7"])
precondition(excluded.map(\.id) == [71, 1])
precondition(withoutVerifiedOverlays([overlayCandidate], birth: { _ in 700 }, read: { [spoofedOwner] }).count == 1)
for stamps: [UInt64?] in [[nil, 700], [700, nil], [700, 701], [701, 701]] {
    var reads = stamps.makeIterator()
    precondition(withoutVerifiedOverlays([overlayCandidate], birth: { _ in reads.next()! },
                                        read: { [overlayWindow] }).count == 1)
}
precondition(withoutVerifiedOverlays([], birth: { _ in preconditionFailure("No candidate needs a birth read") },
                                    read: { [overlayWindow] }).count == 1)
let parsedOverlay = dtwSceneOverlayCandidates(["_overlay_candidates": [["pid":7, "birth":700, "windows":[70]]]])
precondition(parsedOverlay.count == 1 && parsedOverlay[0].windows == [70])
for request: [String: Any] in [[:], ["_overlay_candidates": [["pid":7, "windows":[70]]]],
    ["_overlay_candidates": [["pid":7, "birth":false, "windows":[70]]]],
    ["_overlay_candidates": [["pid":7, "birth":700, "windows":[true]]]],
    ["_overlay_candidates": [["pid":7, "birth":700, "windows":[70.5]]]],
    ["_overlay_candidates": [["pid":7, "birth":700, "windows":[]]]]] {
    precondition(dtwSceneOverlayCandidates(request).isEmpty)
}
// A previously excluded surface returns to the final hit stack if its birth
// proof changes. Reusing the candidate list does not reuse its old validation.
private let initiallyClear = withoutVerifiedOverlays([overlayCandidate], birth: { _ in 700 }, read: { [overlayWindow, cover] })
private let finallyUnproven = withoutVerifiedOverlays([overlayCandidate], birth: { _ in 701 }, read: { [overlayWindow, cover] })
precondition(hitStack(initiallyClear, id: cover.id, point: CGPoint(x: 50, y: 50)).isEmpty)
precondition(!hitStack(finallyUnproven, id: cover.id, point: CGPoint(x: 50, y: 50)).isEmpty)
print("Pointer presenter and exact overlay identity controls passed; no GUI input")

// OS permission prompts do not manufacture a grant or freeze stale preflight.
private let accessGate = PermissionRequests()
private var accessGranted = false
private var accessPrompts = 0
private func checkTestAccess(_ request: Bool) -> Bool {
    permissionGranted("accessibility", request: request, gate: accessGate, passive: false,
        preflight: { accessGranted }, prompt: { accessPrompts += 1 })
}
precondition(!checkTestAccess(false) && accessPrompts == 0)
precondition(!checkTestAccess(true) && accessPrompts == 1)
precondition(!checkTestAccess(true) && accessPrompts == 1)
accessGranted = true
precondition(checkTestAccess(true) && accessPrompts == 1)
accessGranted = false
precondition(!checkTestAccess(true) && accessPrompts == 1)
precondition(!permissionGranted("screen_recording", request: true, gate: accessGate, passive: false,
    preflight: { false }, prompt: { accessPrompts += 1 }))
precondition(accessPrompts == 2)
print("Permission preflight, first request, denied and changed grant controls passed; no OS prompts")

for capability in ["accessibility", "screen_recording"] {
    let gate = PermissionRequests()
    var prompts = 0
    for granted in [false, true, false] {
        let actual = permissionGranted(capability, request: true, gate: gate, passive: true,
            preflight: { granted }, prompt: { prompts += 1 })
        precondition(actual == granted && prompts == 0)
    }
    let denied = dtwPermissionError(capability, passive: true, host: nil)
    precondition(denied["error"] as? String == "permission_required")
    precondition((denied["details"] as? [String: Any])?["prompt_requested"] as? Bool == false)
    precondition((denied["message"] as? String)?.contains("does not request access") == true)
    precondition(!permissionGranted(capability, request: true, gate: gate, passive: false,
        preflight: { false }, prompt: { prompts += 1 }))
    precondition(prompts == 1)
    let ordinary = dtwPermissionError(capability, passive: false, host: nil)
    precondition((ordinary["details"] as? [String: Any])?["prompt_requested"] as? Bool == true)
}
print("Passive permission checks never request or consume a prompt; no OS access")

// No window rectangle can establish cross-Space physical hit ownership.
let displayA=CGRect(x:0,y:0,width:1920,height:1080)
let displayB=CGRect(x:164,y:1080,width:1512,height:982)
precondition(dtwSingleDisplayPoint(CGPoint(x:500,y:500),bounds:CGRect(x:400,y:400,width:500,height:400),displays:[displayA,displayB]))
precondition(!dtwSingleDisplayPoint(CGPoint(x:500,y:1050),bounds:CGRect(x:400,y:960,width:500,height:430),displays:[displayA,displayB]))
precondition(dtwSingleDisplayPoint(CGPoint(x:500,y:500),bounds:CGRect(x:400,y:400,width:500,height:400),displays:[displayA,displayA]))
precondition(!dtwSingleDisplayPoint(CGPoint(x:-10,y:100),bounds:CGRect(x:-100,y:50,width:200,height:200),displays:[displayA]))
precondition(dtwSingleDisplayPoint(CGPoint(x:-500,y:100),bounds:CGRect(x:-700,y:50,width:400,height:200),displays:[CGRect(x:-1920,y:0,width:1920,height:1080),displayA]))
print("Physical display ownership controls passed; spanning and offscreen points refuse before input")

// The preparation fast path is exact, not the later hit-proof tolerance.
// A missing read preserves the previous warp path. Neither failure retries.
private let physicalTarget = CGPoint(x: -500.5, y: 100.25)
private func checkPhysicalPreparation(location: CGPoint?, warpResult: CGError = .success,
                                      associationResult: CGError = .success,
                                      frameCheck: Bool = false,
                                      expected: Bool, calls: [String]) {
    var actual: [String] = []
    var changed = false
    let result = dtwPreparePhysicalPointer(physicalTarget, changed: &changed, frameCheck: frameCheck, location: {
        actual.append("read"); return location
    }, warp: { point in
        actual.append("warp"); precondition(point == physicalTarget); return warpResult
    }, associate: {
        actual.append("associate"); return associationResult
    })
    precondition(result == expected && actual == calls)
    precondition(changed == calls.contains("warp"))
    precondition(dtwScenePointerDispatch(posted: false, changed: changed) ==
                 (changed ? "unknown" : "not_dispatched"))
}
checkPhysicalPreparation(location: physicalTarget, expected: true, calls: ["read"])
checkPhysicalPreparation(location: CGPoint(x: physicalTarget.x + 2, y: physicalTarget.y - 2),
                         frameCheck: true, expected: true, calls: ["read"])
checkPhysicalPreparation(location: CGPoint(x: physicalTarget.x, y: physicalTarget.y + 2.01),
                         frameCheck: true, expected: false, calls: ["read"])
checkPhysicalPreparation(location: nil, frameCheck: true, expected: false, calls: ["read"])
checkPhysicalPreparation(location: CGPoint(x: physicalTarget.x, y: physicalTarget.y + 0.25),
                         expected: true, calls: ["read", "warp", "associate"])
checkPhysicalPreparation(location: nil, expected: true, calls: ["read", "warp", "associate"])
checkPhysicalPreparation(location: .zero, warpResult: .failure,
                         expected: false, calls: ["read", "warp"])
checkPhysicalPreparation(location: .zero, associationResult: .failure,
                         expected: false, calls: ["read", "warp", "associate"])
// Identical geometry across the warp is insufficient. A hover can turn a
// previously transparent cover opaque before a single click.
private var firstClickValidated = false
private let blockedAfterWarp = dtwClickSequence(count: 1, validateNext: {
    firstClickValidated = true
    return ["error": "stale_observation"]
}, pair: { _ in preconditionFailure("click admitted beneath opaque cover") },
   between: { preconditionFailure("no delay before the first check") })
precondition(firstClickValidated && blockedAfterWarp?["error"] as? String == "stale_observation")
precondition(dtwScenePointerDispatch(posted: false, changed: true) == "unknown")
// A partial sequence still reports uncertainty when no prep warp was needed.
private var emittedClick = false
private let partialClick = dtwClickSequence(count: 2, validateNext: {
    emittedClick ? ["error": "target_changed"] : nil
},
    pair: { index in precondition(index == 1); emittedClick = true; return true }, between: {})
precondition(partialClick?["error"] as? String == "target_changed")
precondition(dtwScenePointerDispatch(posted: false, changed: emittedClick) == "unknown")
precondition(dtwScenePointerDispatch(posted: true, changed: emittedClick) == "dispatched")
print("Exact physical pointer preparation, single-attempt failures and partial-click receipts passed; no GUI input")
