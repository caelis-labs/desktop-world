import AppKit
import Darwin
import ScreenCaptureKit

// This independent P02 witness never requests permissions, captures a display
// or exports pixels. Only the alpha channel of an 8 pt square is inspected.
struct WitnessVisibility {
    let pid: pid_t
    let id: CGWindowID
    let destination: CGPoint
    let display: CGRect
    let scale: CGFloat
    var region: CGRect { CGRect(x: destination.x - 4, y: destination.y - 4, width: 8, height: 8) }

    // G08 uses the calibrated, opaque AppKit witness as a partial cover.
    // Only the two owned surfaces contribute data to the fixture report.
    struct Occluder {
        let pid: pid_t
        let birth: UInt64
        let id: CGWindowID

        func coversPart(of target: NSWindow) -> Bool {
            guard target.isVisible, target.windowNumber > 0,
                  let rows = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], 0)
                    as? [[String: Any]] else { return false }
            return overlaps(pid: getpid(), id: CGWindowID(target.windowNumber), rows: rows,
                            processBirth: WitnessVisibility.birth(pid))
        }

        func overlaps(pid owner: pid_t, id window: CGWindowID, rows: [[String: Any]],
                      processBirth: UInt64?) -> Bool {
            guard pid > 0, owner > 0, pid != owner, birth > 0, processBirth == birth,
                  id > 0, window > 0, id != window else { return false }
            let pair = rows.filter {
                let number = $0[kCGWindowNumber as String] as? UInt32
                return number == id || number == window
            }
            func rect(_ row: [String: Any], _ expectedOwner: pid_t, _ number: UInt32) -> CGRect? {
                guard row[kCGWindowOwnerPID as String] as? Int32 == expectedOwner,
                      row[kCGWindowNumber as String] as? UInt32 == number,
                      row[kCGWindowLayer as String] as? Int == 0,
                      row[kCGWindowAlpha as String] as? Double == 1,
                      let raw = row[kCGWindowBounds as String] as? NSDictionary,
                      let frame = CGRect(dictionaryRepresentation: raw),
                      [frame.minX, frame.minY, frame.width, frame.height].allSatisfy(\.isFinite),
                      frame.width > 0, frame.height > 0 else { return nil }
                return frame
            }
            guard pair.count == 2, let front = rect(pair[0], pid, id),
                  let behind = rect(pair[1], owner, window), !front.contains(behind) else { return false }
            let intersection = front.intersection(behind)
            return !intersection.isNull && intersection.width >= 32 && intersection.height >= 32
        }
    }

    struct Surface: Equatable {
        let pid: pid_t
        let birth: UInt64
        let id: CGWindowID
        let bounds: CGRect
        let layer: Int
        let alpha: Double
    }

    private static func birth(_ pid: pid_t) -> UInt64? {
        var info = proc_bsdinfo()
        let size = Int32(MemoryLayout<proc_bsdinfo>.size)
        guard pid > 0, proc_pidinfo(pid, PROC_PIDTBSDINFO, 0, &info, size) == size,
              info.pbi_pid == UInt32(pid), info.pbi_start_tvsec > 0, info.pbi_start_tvusec < 1_000_000
        else { return nil }
        return info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec
    }

    private static let server = URL(fileURLWithPath:
        "/System/Library/PrivateFrameworks/SkyLight.framework/Resources/WindowServer")
        .resolvingSymlinksInPath().standardizedFileURL.path

    private static func executable(_ pid: pid_t) -> String? {
        var bytes = [UInt8](repeating: 0, count: 4096)
        let count = bytes.withUnsafeMutableBytes { proc_pidpath(pid, $0.baseAddress, UInt32($0.count)) }
        guard count > 0, count < bytes.count, let zero = bytes.firstIndex(of: 0) else { return nil }
        return String(bytes: bytes[..<zero], encoding: .utf8)
    }

    // Front-to-back, including the exact test window. Never exempt a utility
    // by its name, window level, global alpha or apparent click-through.
    func stack() -> [Surface]? {
        guard let rows = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], 0)
                as? [[String: Any]] else { return nil }
        return classify(rows, birth: Self.birth, executable: Self.executable)
    }

    func classify(_ rows: [[String: Any]], birth: (pid_t) -> UInt64?,
                  executable: (pid_t) -> String?) -> [Surface]? {
        guard display.contains(region), region.integral == region, scale == 1 || scale == 2 else { return nil }
        var result: [Surface] = []
        for row in rows {
            guard let raw = row[kCGWindowBounds as String] as? NSDictionary,
                  let bounds = CGRect(dictionaryRepresentation: raw),
                  [bounds.minX, bounds.minY, bounds.width, bounds.height].allSatisfy(\.isFinite)
            else { return nil }
            if !bounds.intersects(region) { continue }
            guard let owner = row[kCGWindowOwnerPID as String] as? Int32,
                  let window = row[kCGWindowNumber as String] as? UInt32, window > 0,
                  let layer = row[kCGWindowLayer as String] as? Int,
                  let alpha = row[kCGWindowAlpha as String] as? Double, (0...1).contains(alpha)
            else { return nil }
            if layer == Int(CGWindowLevelForKey(.cursorWindow)) {
                guard executable(owner) == Self.server else { return nil }
                continue
            }
            guard let birth = birth(owner) else { return nil }
            result.append(Surface(pid: owner, birth: birth, id: window, bounds: bounds, layer: layer, alpha: alpha))
            if window == id {
                guard owner == pid, layer == 0, alpha == 1, bounds.contains(region) else { return nil }
                return result
            }
            guard owner != pid, bounds == display, result.count <= 2 else { return nil }
        }
        return nil
    }

    private typealias ExactID = @convention(c) (AXUIElement, UnsafeMutablePointer<CGWindowID>) -> AXError
    private static let exactID = dlopen(
        "/System/Library/Frameworks/ApplicationServices.framework/Frameworks/HIServices.framework/HIServices",
        RTLD_LAZY).flatMap { dlsym($0, "_AXUIElementGetWindow") }.map { unsafeBitCast($0, to: ExactID.self) }

    private func axHit() -> Bool {
        let system = AXUIElementCreateSystemWide()
        var hit: AXUIElement?
        var owner: pid_t = 0
        var window: CGWindowID = 0
        guard let exactID = Self.exactID, AXUIElementSetMessagingTimeout(system, 0.35) == .success,
              AXUIElementCopyElementAtPosition(system, Float(destination.x), Float(destination.y), &hit) == .success,
              let hit, AXUIElementGetPid(hit, &owner) == .success, owner == pid else { return false }
        if exactID(hit, &window) == .success, window == id { return true }
        var parent: CFTypeRef?
        guard AXUIElementCopyAttributeValue(hit, kAXWindowAttribute as CFString, &parent) == .success,
              let parent, CFGetTypeID(parent) == AXUIElementGetTypeID() else { return false }
        let container = parent as! AXUIElement
        return AXUIElementGetPid(container, &owner) == .success && owner == pid
            && exactID(container, &window) == .success && window == id
    }

    // Same strict native byte layouts as the DTW surface checker. Unknown
    // layouts and a single nonzero alpha sample fail closed. No resampling.
    static func clearAlpha(_ image: CGImage, side: Int) -> Bool {
        guard (side == 8 || side == 16), image.width == side, image.height == side,
              image.bitsPerComponent == 8, image.bitsPerPixel == 32,
              image.bytesPerRow >= 4 * side, image.bytesPerRow <= 4096,
              let bytes = image.dataProvider?.data, let start = CFDataGetBytePtr(bytes),
              CFDataGetLength(bytes) >= image.bytesPerRow * side else { return false }
        let offset: Int
        switch (image.bitmapInfo.intersection(.byteOrderMask), image.alphaInfo) {
        case (.byteOrder32Little, .premultipliedFirst), (.byteOrder32Little, .first),
             (.byteOrder32Big, .premultipliedLast), (.byteOrder32Big, .last): offset = 3
        case (.byteOrder32Big, .premultipliedFirst), (.byteOrder32Big, .first),
             (.byteOrder32Little, .premultipliedLast), (.byteOrder32Little, .last): offset = 0
        default: return false
        }
        for y in 0..<side {
            let row = start.advanced(by: y * image.bytesPerRow + offset)
            for x in 0..<side where row[x * 4] != 0 { return false }
        }
        return true
    }

    private func transparent(_ cover: Surface) async throws -> Bool {
        let content = try await SCShareableContent.excludingDesktopWindows(true, onScreenWindowsOnly: true)
        guard let window = content.windows.first(where: { $0.windowID == cover.id }),
              window.owningApplication?.processID == cover.pid, window.frame == display,
              let screen = content.displays.first(where: { $0.frame == display && $0.displayID == CGMainDisplayID() }),
              Self.birth(cover.pid) == cover.birth else { return false }
        let filter = SCContentFilter(display: screen, including: [window])
        guard CGFloat(filter.pointPixelScale) == scale else { return false }
        let side = Int(region.width * scale)
        let config = SCStreamConfiguration()
        config.width = side
        config.height = side
        config.sourceRect = region.offsetBy(dx: -display.minX, dy: -display.minY)
        config.destinationRect = CGRect(x: 0, y: 0, width: side, height: side)
        config.scalesToFit = true
        config.showsCursor = false
        config.ignoreShadowsSingleWindow = true
        config.shouldBeOpaque = false
        config.includeChildWindows = false
        let image = try await SCScreenshotManager.captureImage(contentFilter: filter, configuration: config)
        return Self.clearAlpha(image, side: side)
    }

    // Run off AppKit's main thread so the witness can serve its own AX hit.
    func failure(in expected: [Surface]) async -> String? {
        guard AXIsProcessTrusted() else { return "ax_permission_unavailable" }
        guard axHit() else { return "ax_hit_unproven" }
        for cover in expected.dropLast() {
            guard CGPreflightScreenCaptureAccess() else { return "alpha_permission_unavailable" }
            do {
                guard try await transparent(cover) else { return "destination_not_proven_transparent" }
            } catch { return "alpha_unavailable" }
        }
        guard axHit() else { return "ax_hit_changed" }
        guard stack() == expected else { return "stack_changed" }
        return nil
    }
}
