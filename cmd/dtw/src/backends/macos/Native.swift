// Narrow source port from Cua Driver 0.38.0, commit
// 85e2b1318bd77ccf3cfa88ccdf875a4bb7eaed19. Copyright (c) 2025 Cua AI, Inc.
// MIT; full source mapping and retained license: docs/native-source-provenance.md.
// The worker owns this registry. No CUA ToolRegistry, focus or input fallback.
import Foundation
import ApplicationServices
import AppKit
import Darwin
import MachO

// Inspect the mapped main executable, not a pathname that may have been exchanged.
@_cdecl("dtw_mapped_executable_identity")
func dtwMappedExecutableIdentity(_ device: UnsafeMutablePointer<UInt64>, _ inode: UnsafeMutablePointer<UInt64>) -> Bool {
    guard let header = _dyld_get_image_header(0) else { return false }
    let address = UInt64(UInt(bitPattern: header))
    var region = proc_regionwithpathinfo()
    let size = Int32(MemoryLayout.size(ofValue: region))
    guard proc_pidinfo(getpid(), PROC_PIDREGIONPATHINFO, address, &region, size) == size,
          region.prp_prinfo.pri_address == address, region.prp_vip.vip_vi.vi_stat.vst_ino != 0 else { return false }
    device.pointee = UInt64(region.prp_vip.vip_vi.vi_stat.vst_dev)
    inode.pointee = region.prp_vip.vip_vi.vi_stat.vst_ino
    return true
}

// NativeBridge.h imports the Rust exports with their C ABI in both the product
// build and pure Swift controls. Keep the existing Swift-facing names local.
private func dtwSetFrontProcess(_ pid: Int32, _ window: UInt32) -> Bool { dtw_set_front_process(pid, window) }
private func dtwSetVisualFrontProcess(_ pid: Int32, _ window: UInt32) -> Bool { dtw_set_visual_front_process(pid, window) }
private func dtwFrontProcessMatches(_ pid: Int32) -> Int32 { dtw_front_process_matches(pid) }
private func dtwFrontProcessPID() -> Int32 { dtw_front_process_pid() }

private struct NativeFailure: Error {
    let code: String
    let message: String
    let details: [String: Any]?
    let attributeFailure: AXAttributeFailure?
    let focusAbsence: FocusAbsence?
    // Private evidence only: a fresh complete parent inventory no longer
    // contains a non-target AX object read from the previous snapshot.
    let modalSnapshotExpired: Bool
    // A successful System AX application snapshot contradicts the separately
    // queried WindowServer front process. This is not a PID/birth substitution.
    let foregroundSnapshotMismatch: Bool

    var json: [String: Any] {
        var value: [String: Any] = ["error": code, "message": message]
        if let details { value["details"] = details }
        return value
    }
}

private struct AXAttributeFailure {
    let name: String
    let error: AXError
}

private enum FocusAbsence: Equatable {
    case application, window, frontProcess
}

private func failure(_ code: String, _ message: String, details: [String: Any]? = nil,
                     attributeFailure: AXAttributeFailure? = nil,
                     focusAbsence: FocusAbsence? = nil,
                     modalSnapshotExpired: Bool = false,
                     foregroundSnapshotMismatch: Bool = false) -> NativeFailure {
    NativeFailure(code: code, message: message, details: details,
                  attributeFailure: attributeFailure, focusAbsence: focusAbsence,
                  modalSnapshotExpired: modalSnapshotExpired,
                  foregroundSnapshotMismatch: foregroundSnapshotMismatch)
}

private func missingFocus(_ reason: FocusAbsence) -> NativeFailure {
    let subject: String
    switch reason {
    case .application: subject = "System-wide focused application"
    case .window: subject = "The target application's focused window"
    case .frontProcess: subject = "WindowServer foreground identity"
    }
    return failure("focus_unproven", "\(subject) is unavailable; refresh before further input", focusAbsence: reason)
}

private func integer(_ value: Any?, _ field: String) throws -> UInt64 {
    guard let number = value as? NSNumber, CFGetTypeID(number) != CFBooleanGetTypeID(),
          let result = UInt64(number.stringValue) else {
        throw failure("invalid_request", "\(field) must be an unsigned integer")
    }
    return result
}

// A locator's precondition budget ends at the first payload. AX reply
// and cleanup still use the original execution deadline. This timestamp
// never comes from JavaScript and is shared with Rust's CLOCK_UPTIME_RAW.
private func checkLocatorAdmission(_ request: [String: Any],
                                   now: () -> UInt64 = { clock_gettime_nsec_np(CLOCK_UPTIME_RAW) }) throws {
    if let raw = request["_locator_before_ns"] {
        let before = try integer(raw, "locator admission deadline")
        guard now() < before else {
            throw failure("wait_timeout", "Locator admission expired before native input")
        }
    }
}

// AX validation and focus observers can consume the remaining locator
// budget. Recheck after those reads, immediately before each focus effect.
// Never clear evidence of an earlier activation if the next one expires.
private func locatorFocusEffect<T>(_ request: [String: Any], changed: inout Bool,
                                   now: () -> UInt64 = { clock_gettime_nsec_np(CLOCK_UPTIME_RAW) },
                                   _ effect: () -> T) throws -> T {
    try checkLocatorAdmission(request, now: now)
    changed = true
    return effect()
}

private struct Deadline {
    let uptime: TimeInterval

    private init(uptime: TimeInterval) { self.uptime = uptime }

    func limited(to value: TimeInterval) -> Deadline {
        Deadline(uptime: min(uptime, value))
    }

    init(_ request: [String: Any]) throws {
        let milliseconds = try integer(request["deadline_unix_ms"], "deadline_unix_ms")
        let remaining = Double(milliseconds) / 1_000 - Date().timeIntervalSince1970
        guard remaining > 0 else { throw failure("deadline_exceeded", "Request deadline elapsed") }
        // Wall time establishes the budget once; backwards clock changes cannot
        // extend an admitted operation. The parent also terminates stuck workers.
        uptime = ProcessInfo.processInfo.systemUptime + min(remaining, 30)
    }

    func check() throws {
        guard ProcessInfo.processInfo.systemUptime < uptime else {
            throw failure("deadline_exceeded", "Request deadline elapsed")
        }
    }

    func prepare(_ element: AXUIElement) throws {
        try check()
        let remaining = uptime - ProcessInfo.processInfo.systemUptime
        guard remaining > 0.001 else { throw failure("deadline_exceeded", "No AX call budget remains") }
        let result = AXUIElementSetMessagingTimeout(element, Float(min(0.2, remaining)))
        guard result == .success else {
            throw failure("ax_unavailable", "Cannot set AX messaging deadline: \(result.rawValue)",
                          attributeFailure: AXAttributeFailure(name: "AXMessagingTimeout", error: result))
        }
        try check()
    }
}

private struct NativeApp: Equatable, Hashable {
    let identity: String
    let pid: Int32
    let generation: UInt64

    init(identity: String, pid: Int32, generation: UInt64) {
        self.identity = identity
        self.pid = pid
        self.generation = generation
    }

    init(_ value: Any?) throws {
        guard let json = value as? [String: Any], let identity = json["identity"] as? String,
              !identity.isEmpty else { throw failure("invalid_request", "Missing app identity") }
        let pid = try integer(json["pid"], "app.pid")
        let generation = try integer(json["generation"], "app.generation")
        guard pid > 0, pid <= UInt64(Int32.max), generation > 0 else {
            throw failure("invalid_request", "Invalid app process identity")
        }
        self.init(identity: identity, pid: Int32(pid), generation: generation)
    }

    var json: [String: Any] { ["identity": identity, "pid": pid, "generation": generation] }
}

// CUA-1767: background app-menu actions need both local key and main windows
// bound to the requested destination (cua_input/menu_equivalent.rs).
private func menuDestinationMatches(requested: CGWindowID, focused: CGWindowID?, main: CGWindowID?) -> Bool {
    requested != 0 && focused == requested && main == requested
}

private struct NativeTarget: Equatable {
    let app: NativeApp
    let nativeID: CGWindowID
    let generation: UInt64

    init(app: NativeApp, nativeID: CGWindowID, generation: UInt64) {
        self.app = app
        self.nativeID = nativeID
        self.generation = generation
    }

    init(_ value: Any?) throws {
        guard let json = value as? [String: Any] else {
            throw failure("invalid_request", "Missing window target")
        }
        let id = try integer(json["native_id"], "target.native_id")
        let generation = try integer(json["generation"], "target.generation")
        guard id > 0, id <= UInt64(UInt32.max), generation > 0 else {
            throw failure("invalid_request", "Invalid window identity")
        }
        self.init(app: try NativeApp(json["app"]), nativeID: UInt32(id), generation: generation)
    }

    var json: [String: Any] { ["app": app.json, "native_id": nativeID, "generation": generation] }
}

private final class ApplicationOpenCompletion: @unchecked Sendable {
    private let lock = NSLock()
    private var value: (NSRunningApplication?, Error?)?
    func set(_ application: NSRunningApplication?, _ error: Error?) {
        lock.lock(); defer { lock.unlock() }; value = (application, error)
    }
    var finished: Bool { lock.lock(); defer { lock.unlock() }; return value != nil }
    var application: NSRunningApplication? { lock.lock(); defer { lock.unlock() }; return value?.0 }
    var error: Error? { lock.lock(); defer { lock.unlock() }; return value?.1 }
}

private struct BundleMetadata {
    let path: String
    let identifier: String
    let name: String
    let executableName: String?
    let uiElement: Bool
    let backgroundOnly: Bool

    var userApplication: Bool { !backgroundOnly && !nestedAppBundle(path) }
}

private func nestedAppBundle(_ path: String) -> Bool {
    path.contains(".app/Contents/") || path.contains(".app.bundle/Contents/")
}

// Discovery policy is separate from process identity. In particular, a user
// agent with a window must pass the same identity checks as an ordinary app.
private func catalogIncludes(_ bundle: BundleMetadata, knownRoot: Bool, hasSurface: Bool) -> Bool {
    guard bundle.userApplication else { return false }
    if bundle.uiElement { return hasSurface }
    return knownRoot || bundle.identifier == "com.apple.finder" || hasSurface
}

private struct KernelApp {
    let app: NativeApp
    let metadata: BundleMetadata
    let executable: String

    var json: [String: Any] {
        ["app": app.json, "name": metadata.name, "bundle_id": metadata.identifier,
         "bundle_path": metadata.path, "executable": executable]
    }
}

private struct ApplicationRegistration {
    let pid: Int32
    let identifier: String
    let path: String?

    func matches(identifier: String, path: String?) -> Bool {
        self.identifier == identifier && (path == nil || self.path == nil || self.path == path)
    }

    func isProven(by app: KernelApp?) -> Bool {
        guard let app else { return false }
        return pid == app.app.pid && matches(identifier: app.metadata.identifier, path: app.metadata.path)
    }
}

private func isExitedKernelProcess(_ info: kinfo_proc, pid: Int32) -> Bool {
    // A zombie cannot be any live incarnation of this PID. A missing or
    // unreadable executable, AX root or process record is never this proof.
    pid > 0 && info.kp_proc.p_pid == pid && info.kp_proc.p_stat == Int8(SZOMB)
}

private func appBundlePath(_ executable: String) -> String? {
    // Innermost bundle preserves a nested helper's own classification.
    guard let marker = executable.range(of: ".app/Contents/MacOS/", options: .backwards) else { return nil }
    return String(executable[..<executable.index(marker.lowerBound, offsetBy: 4)])
}

private func sameExecutableFile(_ left: String, _ right: String) -> Bool {
    var first = stat(), second = stat()
    guard stat(left, &first) == 0, stat(right, &second) == 0,
          first.st_mode & S_IFMT == S_IFREG, second.st_mode & S_IFMT == S_IFREG else { return false }
    return first.st_dev == second.st_dev && first.st_ino == second.st_ino
}

// proc_pidpath can expose another hard link to the same executable vnode after
// a read of macOS's code-sign clone. LS supplies only a candidate for this PID:
// accept it only when its innermost bundle agrees and both paths are one file.
// Ordinary bundles/helpers retain the kernel path and never consult AppKit.
private func canonicalAppExecutable(_ kernel: String,
                                    registered: () -> (bundle: String, executable: String)?) -> String {
    guard appBundlePath(kernel) == nil, kernel.contains("/Contents/MacOS/"),
          let candidate = registered(), appBundlePath(candidate.executable) == candidate.bundle,
          sameExecutableFile(kernel, candidate.executable) else { return kernel }
    return candidate.executable
}

private func codeSignCloneRoot() -> String? {
    var buffer = [CChar](repeating: 0, count: Int(MAXPATHLEN))
    let length = confstr(_CS_DARWIN_USER_DIR, &buffer, buffer.count)
    guard length > 1, length <= buffer.count else { return nil }
    let directory = URL(fileURLWithPath: String(cString: buffer), isDirectory: true)
    // The clone directory is a sibling of the Darwin user directory.
    return directory.deletingLastPathComponent().appendingPathComponent("X", isDirectory: true)
        .resolvingSymlinksInPath().standardizedFileURL.path
}

private func codeSignCloneBundle(_ kernel: String, root: String,
                                 registeredBundle: String, identifier: String, executableName: String) -> String? {
    let prefix = root + "/"
    guard kernel.hasPrefix(prefix) else { return nil }
    let relative = kernel.dropFirst(prefix.count).split(separator: "/", omittingEmptySubsequences: false)
    let bundleName = URL(fileURLWithPath: registeredBundle).lastPathComponent
    guard relative.count == 6,
          relative[0] == identifier + ".code_sign_clone",
          relative[1].hasPrefix("code_sign_clone."), relative[1].count > "code_sign_clone.".count,
          relative[2] == bundleName + ".bundle",
          relative[3] == "Contents", relative[4] == "MacOS", relative[5] == executableName else { return nil }
    return prefix + relative.prefix(3).joined(separator: "/")
}

// Cache bundle metadata only. Kernel reads establish process identity on every
// request. Registrations help classify clone paths and surface incomplete proof.
private final class RequestContext {
    let deadline: Deadline
    private var metadata: [String: BundleMetadata] = [:]
    private var unreadableBundles: Set<String> = []
    private lazy var cloneRoot = codeSignCloneRoot()
    private var modalVisits = 0
    private let tracedPIDs: Set<Int32>

    convenience init(_ request: [String: Any]) throws {
        self.init(deadline: try Deadline(request))
    }

    init(deadline: Deadline) {
        self.deadline = deadline
        tracedPIDs = Set((ProcessInfo.processInfo.environment["DTW_CATALOG_TRACE_PIDS"] ?? "")
            .split(separator: ",").compactMap { Int32($0.trimmingCharacters(in: .whitespaces)) }
            .filter { $0 > 0 })
    }

    // Opt-in diagnostics for already-known PIDs. Observe only the original
    // reads; never print paths, bundle names, titles or NSError userInfo.
    private func traceCatalog(_ pid: Int32, _ stage: String, _ fields: [String: Any] = [:]) {
        guard tracedPIDs.contains(pid) else { return }
        var value = fields
        value["pid"] = pid
        value["stage"] = stage
        if let data = try? JSONSerialization.data(withJSONObject: value, options: [.sortedKeys]) {
            FileHandle.standardError.write(Data("dtw_catalog ".utf8) + data + Data("\n".utf8))
        }
    }

    private func metadataRead<T>(_ pid: Int32, _ stage: String, _ read: () throws -> T) -> T? {
        do { return try read() }
        catch {
            let error = error as NSError
            traceCatalog(pid, stage, ["error_domain": error.domain, "error_code": error.code])
            return nil
        }
    }

    private func unavailableBundle(_ pid: Int32, _ path: String, _ stage: String,
                                   _ fields: [String: Any] = [:]) -> BundleMetadata? {
        traceCatalog(pid, stage, fields)
        unreadableBundles.insert(path)
        return nil
    }

    func admitModalVisit() throws {
        try deadline.check()
        guard modalVisits < 4_096 else {
            throw failure("modal_state_unproven", "Modal verification exceeded 4096 element visits in this request")
        }
        modalVisits += 1
    }

    func startStamp(_ pid: Int32, stage: String = "stamp") throws -> UInt64? {
        try deadline.check()
        var info = proc_bsdinfo()
        let size = Int32(MemoryLayout<proc_bsdinfo>.size)
        let count = proc_pidinfo(pid, PROC_PIDTBSDINFO, 0, &info, size)
        let readErrno = errno
        traceCatalog(pid, stage, ["return_value": count, "size": size,
                                 "errno": count == size ? 0 : readErrno,
                                 "pid_matches": info.pbi_pid == UInt32(pid),
                                 "microseconds_valid": info.pbi_start_tvusec < 1_000_000])
        guard count == size,
              info.pbi_pid == UInt32(pid), info.pbi_start_tvusec < 1_000_000 else { return nil }
        let (seconds, overflow) = info.pbi_start_tvsec.multipliedReportingOverflow(by: 1_000_000)
        let (stamp, addedOverflow) = seconds.addingReportingOverflow(info.pbi_start_tvusec)
        traceCatalog(pid, stage + "_generation", ["overflow": overflow || addedOverflow, "nonzero": stamp != 0])
        return overflow || addedOverflow || stamp == 0 ? nil : stamp
    }

    private func executable(_ pid: Int32) throws -> String? {
        try deadline.check()
        var buffer = [UInt8](repeating: 0, count: 4_096)
        let count = buffer.withUnsafeMutableBytes { proc_pidpath(pid, $0.baseAddress, UInt32($0.count)) }
        let readErrno = errno
        traceCatalog(pid, "executable", ["return_value": count, "size": buffer.count,
                                         "errno": count > 0 ? 0 : readErrno])
        guard count > 0, count < buffer.count,
              let zero = buffer.firstIndex(of: 0),
              let path = String(bytes: buffer[..<zero], encoding: .utf8), !path.isEmpty else {
            traceCatalog(pid, "executable_format", ["valid": false])
            return nil
        }
        traceCatalog(pid, "executable_format", ["valid": true])
        return URL(fileURLWithPath: path).resolvingSymlinksInPath().standardizedFileURL.path
    }

    private func bundle(_ executable: String, pid: Int32) throws -> BundleMetadata? {
        // Use the innermost bundle: Chrome Helper's own LSUIElement flag must
        // classify the helper, not the outer Chrome application's metadata.
        guard let path = appBundlePath(executable) else {
            traceCatalog(pid, "bundle_path", ["valid": false])
            return nil
        }
        return try bundle(at: path, pid: pid)
    }

    private func bundle(at path: String, pid: Int32) throws -> BundleMetadata? {
        if let cached = metadata[path] {
            traceCatalog(pid, "bundle_cache", ["readable": true])
            return cached
        }
        if unreadableBundles.contains(path) {
            traceCatalog(pid, "bundle_cache", ["readable": false])
            return nil
        }
        try deadline.check()
        let plistURL = URL(fileURLWithPath: path).appendingPathComponent("Contents/Info.plist")
        guard let size = metadataRead(pid, "plist_stat", {
            try plistURL.resourceValues(forKeys: [.fileSizeKey])
        })?.fileSize else {
            return unavailableBundle(pid, path, "plist_stat_result", ["size_present": false])
        }
        guard size <= 2 * 1_024 * 1_024 else {
            return unavailableBundle(pid, path, "plist_stat_result", ["size": size, "within_limit": false])
        }
        guard let data = metadataRead(pid, "plist_read", { try Data(contentsOf: plistURL) }) else {
            return unavailableBundle(pid, path, "plist_read_result", ["readable": false])
        }
        guard data.count <= 2 * 1_024 * 1_024 else {
            return unavailableBundle(pid, path, "plist_read_result", ["size": data.count, "within_limit": false])
        }
        guard let plist = metadataRead(pid, "plist_parse", {
            try PropertyListSerialization.propertyList(from: data, format: nil)
        }) as? [String: Any] else {
            return unavailableBundle(pid, path, "plist_parse_result", ["dictionary": false])
        }
        guard let identifier = plist["CFBundleIdentifier"] as? String, !identifier.isEmpty else {
            return unavailableBundle(pid, path, "bundle_identifier", ["valid": false])
        }
        traceCatalog(pid, "bundle_metadata", ["readable": true])
        func flag(_ key: String) -> Bool {
            if let number = plist[key] as? NSNumber { return number.boolValue }
            if let text = plist[key] as? String { return ["true", "yes", "1"].contains(text.lowercased()) }
            return false
        }
        let name = (plist["CFBundleDisplayName"] as? String) ?? (plist["CFBundleName"] as? String)
            ?? URL(fileURLWithPath: path).deletingPathExtension().lastPathComponent
        let result = BundleMetadata(path: path, identifier: identifier, name: name,
                                    executableName: plist["CFBundleExecutable"] as? String,
                                    uiElement: flag("LSUIElement"), backgroundOnly: flag("LSBackgroundOnly"))
        metadata[path] = result
        return result
    }

    private func appBundle(_ kernel: String, pid: Int32) throws -> (BundleMetadata, String)? {
        if let path = appBundlePath(kernel) {
            return try bundle(at: path, pid: pid).map { ($0, kernel) }
        }
        guard kernel.contains("/Contents/MacOS/"),
              let application = NSRunningApplication(processIdentifier: pid), !application.isTerminated,
              let bundleURL = application.bundleURL, let executableURL = application.executableURL else { return nil }
        let registered = (bundle: bundleURL.resolvingSymlinksInPath().standardizedFileURL.path,
                          executable: executableURL.resolvingSymlinksInPath().standardizedFileURL.path)
        let canonical = canonicalAppExecutable(kernel) { registered }
        traceCatalog(pid, "executable_alias", ["normalized_same_file": canonical != kernel])
        if canonical != kernel {
            return try bundle(canonical, pid: pid).map { ($0, canonical) }
        }
        // After an update the running code-sign clone and installed executable
        // can be different files. Keep the kernel executable in the identity.
        guard kernel.contains(".app.bundle/Contents/MacOS/"),
              appBundlePath(registered.executable) == registered.bundle,
              let identifier = application.bundleIdentifier, let cloneRoot,
              let installed = try bundle(at: registered.bundle, pid: pid),
              installed.userApplication, installed.identifier == identifier,
              let executableName = installed.executableName,
              executableName == executableURL.lastPathComponent,
              let clonePath = codeSignCloneBundle(kernel, root: cloneRoot, registeredBundle: installed.path,
                                                  identifier: identifier, executableName: executableName),
              let clone = try bundle(at: clonePath, pid: pid),
              clone.userApplication, clone.identifier == identifier, clone.executableName == executableName else {
            traceCatalog(pid, "code_sign_clone", ["matched": false])
            return nil
        }
        traceCatalog(pid, "code_sign_clone", ["matched": true])
        return (installed, kernel)
    }

    func app(_ pid: Int32) throws -> KernelApp? {
        guard let before = try startStamp(pid, stage: "stamp_before"), let kernel = try executable(pid),
              let (bundle, path) = try appBundle(kernel, pid: pid) else { return nil }
        traceCatalog(pid, "bundle_classification", ["ui_element": bundle.uiElement,
                                                    "background_only": bundle.backgroundOnly])
        let sameGeneration = try startStamp(pid, stage: "stamp_after") == before
        traceCatalog(pid, "app_generation", ["matches": sameGeneration])
        guard sameGeneration else { return nil }
        let identityData = try JSONSerialization.data(withJSONObject: [bundle.path, bundle.identifier, path])
        let identity = "macos:" + String(decoding: identityData, as: UTF8.self)
        return KernelApp(app: NativeApp(identity: identity, pid: pid, generation: before),
                         metadata: bundle, executable: path)
    }

    func verify(_ expected: NativeApp) throws {
        guard try app(expected.pid)?.app == expected else {
            throw failure("app_changed", "Process birth stamp, executable or bundle identity changed")
        }
    }

    func hasExited(_ expected: NativeApp) throws -> Bool {
        if let current = try startStamp(expected.pid) { return current != expected.generation }
        // libproc omits unreaped exited children, although kill(pid, 0) still
        // succeeds. KERN_PROC_PID retains their explicit SZOMB status. Read
        // failure or a short/empty record remains unproven, not "exited".
        try deadline.check()
        var info = kinfo_proc()
        let size = MemoryLayout<kinfo_proc>.size
        var length = size
        var mib: [Int32] = [CTL_KERN, KERN_PROC, KERN_PROC_PID, expected.pid]
        let result = sysctl(&mib, UInt32(mib.count), &info, &length, nil, 0)
        try deadline.check()
        if result == 0, length == size, isExitedKernelProcess(info, pid: expected.pid) { return true }
        // An unreadable/permission-denied process is not proof of death.
        return kill(expected.pid, 0) == -1 && errno == ESRCH
    }

    private func unprovenRegistrations(_ running: [KernelApp], identifier: String? = nil,
                                       path: String? = nil) throws -> [ApplicationRegistration] {
        try deadline.check()
        let proven = Dictionary(uniqueKeysWithValues: running.map { ($0.app.pid, $0) })
        var unproven: [ApplicationRegistration] = []
        for application in NSWorkspace.shared.runningApplications {
            try deadline.check()
            let pid = application.processIdentifier
            guard pid > 0, !application.isTerminated,
                  let bundleID = application.bundleIdentifier,
                  identifier == nil || bundleID == identifier else { continue }
            let bundlePath = application.bundleURL?.resolvingSymlinksInPath().standardizedFileURL.path
            if let bundlePath, nestedAppBundle(bundlePath) || metadata[bundlePath]?.userApplication == false { continue }
            let registration = ApplicationRegistration(pid: pid, identifier: bundleID, path: bundlePath)
            guard registration.matches(identifier: bundleID, path: path),
                  !registration.isProven(by: proven[pid]),
                  kill(pid, 0) != -1 || errno != ESRCH else { continue }
            unproven.append(registration)
        }
        return unproven
    }

    private func runningApplications(_ identifier: String, path: String? = nil) throws -> [KernelApp] {
        try deadline.check()
        let count = proc_listallpids(nil, 0)
        guard count > 0, count < 1_000_000 else { throw failure("catalog_unavailable", "Cannot enumerate application instances") }
        var pids = [Int32](repeating: 0, count: Int(count) + 64)
        let written = pids.withUnsafeMutableBytes { proc_listallpids($0.baseAddress, Int32($0.count)) }
        guard written > 0, written < pids.count else { throw failure("catalog_unavailable", "Application enumeration changed beyond capacity") }
        var matches: [KernelApp] = []
        for pid in Set(pids.prefix(Int(written))).sorted() where pid > 0 {
            try deadline.check()
            guard let candidate = try app(pid), candidate.metadata.identifier == identifier,
                  candidate.metadata.userApplication,
                  path == nil || candidate.metadata.path == path else { continue }
            matches.append(candidate)
        }
        guard try unprovenRegistrations(matches, identifier: identifier, path: path).isEmpty else {
            throw failure("app_identity_unproven", "macOS reports a running application whose process identity could not be established")
        }
        return matches
    }

    func resolveApplication(_ identifier: String) throws -> (BundleMetadata, [KernelApp]) {
        let explicitPath = identifier.hasPrefix("/")
        let url: URL
        if explicitPath {
            url = URL(fileURLWithPath: identifier).resolvingSymlinksInPath().standardizedFileURL
        } else {
            let running = try runningApplications(identifier)
            if let first = running.first { return (first.metadata, running) }
            let candidates = Set(NSWorkspace.shared.urlsForApplications(withBundleIdentifier: identifier)
                .map { $0.resolvingSymlinksInPath().standardizedFileURL })
                .filter { !nestedAppBundle($0.path) }
            guard candidates.count == 1, let candidate = candidates.first else {
                throw failure(candidates.isEmpty ? "app_unavailable" : "ambiguous_app",
                              "Resolve one installed application by bundle ID or an explicit .app path")
            }
            url = candidate
        }
        guard url.pathExtension == "app", let installed = Bundle(url: url),
              let executable = installed.executableURL,
              let metadata = try bundle(executable.resolvingSymlinksInPath().path, pid: 0),
              metadata.path == url.path, metadata.userApplication,
              explicitPath || metadata.identifier == identifier else {
            throw failure("app_unavailable", "Target is not an installed user application bundle")
        }
        return (metadata, try runningApplications(metadata.identifier, path: explicitPath ? metadata.path : nil))
    }

    func applicationTarget(_ identifier: String) throws -> [String: Any] {
        let (metadata, running) = try resolveApplication(identifier)
        return ["app_id": identifier, "name": metadata.name, "bundle_path": metadata.path,
                "apps": running.map(\.json)]
    }

    func discoverApplications() throws -> [String: Any] {
        let inventory = try runningCatalog()
        let roots = ["/Applications", "/System/Applications", "/System/Library/CoreServices/Applications",
                     "/Users/Shared/Applications", NSHomeDirectory() + "/Applications"]
        var found: [String: BundleMetadata] = [:]
        var unreadable = 0
        for path in roots {
            try deadline.check()
            var directory: ObjCBool = false
            guard FileManager.default.fileExists(atPath: path, isDirectory: &directory), directory.boolValue else { continue }
            guard let enumerator = FileManager.default.enumerator(at: URL(fileURLWithPath: path),
                includingPropertiesForKeys: nil, options: [.skipsHiddenFiles, .skipsPackageDescendants],
                errorHandler: { _, _ in unreadable += 1; return true }) else { unreadable += 1; continue }
            var visits = 0
            for case let url as URL in enumerator {
                try deadline.check()
                visits += 1
                guard visits <= 20_000 else { unreadable += 1; break }
                if enumerator.level > 5 { enumerator.skipDescendants(); continue }
                guard url.pathExtension.lowercased() == "app" else { continue }
                enumerator.skipDescendants()
                guard let executable = Bundle(url: url)?.executableURL,
                      let entry = try bundle(executable.resolvingSymlinksInPath().path, pid: 0),
                      entry.userApplication else { continue }
                found[entry.path] = entry
            }
        }
        let rows = Self.discoveredApplicationRows(installed: found, running: inventory.live,
                                                 unproven: try unprovenRegistrations(inventory.live))
        return ["apps": rows, "coverage": ["scope":"installed_application_folders_and_running_user_bundles",
                "complete":false, "installed":true, "unreadable":unreadable,
                "excludes":["unregistered_locations_not_running", "nested_helpers", "background_only_bundles", "unreadable_bundles"]]]
    }

    static func discoveredApplicationRows(installed: [String: BundleMetadata], running: [KernelApp],
                                          unproven: [ApplicationRegistration]) -> [[String: Any]] {
        var found = installed
        // Default catalog targets omit windowless agents; discovery still lists
        // their proven running bundles, including those outside installed roots.
        for app in running { found[app.metadata.path] = app.metadata }
        let counts = Dictionary(grouping: Array(found.values), by: \.identifier).mapValues(\.count)
        let instancesByPath = Dictionary(grouping: running, by: \.metadata.path).mapValues(\.count)
        let unprovenByID = Dictionary(grouping: unproven, by: \.identifier)
        return found.values.sorted { ($0.name, $0.path) < ($1.name, $1.path) }.map { entry in
            let instances = instancesByPath[entry.path, default: 0]
            let unresolved = unprovenByID[entry.identifier, default: []].contains {
                $0.matches(identifier: entry.identifier, path: entry.path)
            }
            return ["app": counts[entry.identifier] == 1 ? entry.identifier : entry.path,
                    "name": entry.name, "running": unresolved ? NSNull() as Any : instances > 0,
                    "instances": instances]
        }
    }

    private func runningCatalog() throws -> (apps: [KernelApp], live: [KernelApp]) {
        try deadline.check()
        let count = proc_listallpids(nil, 0)
        guard count > 0, count < 1_000_000 else {
            throw failure("catalog_unavailable", "Kernel process table could not be enumerated")
        }
        var pids = [Int32](repeating: 0, count: Int(count) + 64)
        let written = pids.withUnsafeMutableBytes { proc_listallpids($0.baseAddress, Int32($0.count)) }
        guard written > 0, written < pids.count else {
            throw failure("catalog_unavailable", "Kernel process table changed beyond enumeration capacity")
        }
        // Public CG metadata is used only to classify nonstandard bundle roots;
        // catalog never enters AX, requests permission or captures pixels.
        let windows = try cgWindows(deadline)
        let windowed = Set(windows.map(\.pid))
        let roots = ["/Applications/", "/System/Applications/", "/Users/Shared/Applications/",
                     "/opt/homebrew-cask/Caskroom/", NSHomeDirectory() + "/Applications/"]
        var apps: [KernelApp] = []
        var liveBundles: [KernelApp] = []
        let enumeratedPIDs = Set(pids.prefix(Int(written)))
        for pid in tracedPIDs.sorted() {
            traceCatalog(pid, "process_table", ["enumerated": enumeratedPIDs.contains(pid),
                                                 "return_value": written, "size": pids.count])
        }
        for pid in enumeratedPIDs.sorted() where pid > 0 {
            try deadline.check()
            guard let candidate = try app(pid) else { continue }
            if candidate.metadata.userApplication { liveBundles.append(candidate) }
            let knownRoot = roots.contains { candidate.metadata.path.hasPrefix($0) }
            let included = catalogIncludes(candidate.metadata, knownRoot: knownRoot,
                                           hasSurface: windowed.contains(pid))
            traceCatalog(pid, "catalog_filter", ["known_root": knownRoot, "windowed": windowed.contains(pid),
                                                 "included": included])
            if included {
                // Keep every proven process instance. Do not select a lowest PID
                // or infer an app parent when more than one process qualifies.
                apps.append(candidate)
            }
        }
        try deadline.check()
        apps.sort { ($0.metadata.name, $0.app.pid) < ($1.metadata.name, $1.app.pid) }
        return (apps, liveBundles)
    }

    func catalog() throws -> [String: Any] {
        let inventory = try runningCatalog()
        return ["apps": inventory.apps.map(\.json), "permissions": dtwPermissionStatus(), "coverage": [
            "scope": "kernel_running_user_app_bundles", "complete": false,
            "excludes": ["unreadable_processes", "background_only_bundles", "nested_helpers",
                         "windowless_ui_agents", "non_bundle_executables"],
            "identity": "canonical_bundle_identifier_executable_and_kernel_birth_stamp"
        ]]
    }
}

private struct CGRecord {
    let id: CGWindowID
    let pid: Int32
    let bounds: CGRect
    let onscreen: Bool

    var coordinates: [Double] { [bounds.minX, bounds.minY, bounds.width, bounds.height] }
}

// Fixed counters contain only facts about the requested PID. No titles, raw AX
// values or other applications enter the failure message. Error samples are capped.
private struct WindowInventoryDiagnostics {
    var counts = Dictionary(uniqueKeysWithValues: [
        "cg_app_raw", "window_server_count", "cg_non_layer_zero", "cg_invalid_metadata",
        "ax_window_count", "excluded_scope", "ax_pid_unproven", "ax_role_unproven",
        "ax_subrole_unproven", "exact_id_unproven", "exact_id_zero", "cg_owner_unmatched",
        "duplicate_id", "supported_count", "excluded_non_window_role", "excluded_non_standard_subrole",
        "excluded_open_save_panel", "excluded_non_layer_zero"
    ].map { ($0, 0) })
    var axErrors: [Int32] = []

    var coverage: [String: Any] {
        ["scope": "same_pid_layer_zero_standard_ax_windows", "complete": false,
         "window_server_count": counts["window_server_count"]!, "supported_count": counts["supported_count"]!,
         "diagnostics": counts, "ax_id_errors": axErrors,
         "excludes": ["helpers", "sheets", "dialogs", "menus", "unproven_ax_windows"],
         "identity": "retained_ax_window_equal_and_exact_cg_owner"]
    }

    mutating func increment(_ key: String) { counts[key]! += 1 }
    mutating func exactIDFailure(_ result: AXError) {
        increment(result == .success ? "exact_id_zero" : "exact_id_unproven")
        if result != .success && axErrors.count < 8 { axErrors.append(result.rawValue) }
    }
    func requireProven() throws {
        let unresolved = ["cg_invalid_metadata", "ax_pid_unproven", "ax_role_unproven",
                          "ax_subrole_unproven", "exact_id_unproven", "exact_id_zero",
                          "cg_owner_unmatched", "duplicate_id"].contains { counts[$0]! > 0 }
        let missingAX = counts["ax_window_count"] == 0 && counts["window_server_count"]! > 0
        guard !unresolved && !missingAX else {
            let fields = counts.keys.sorted().map { "\($0)=\(counts[$0]!)" }.joined(separator: ",")
            throw failure("window_inventory_unproven",
                          "Window inventory unproven: \(fields); ax_id_errors=\(axErrors)",
                          details: ["inventory": coverage])
        }
    }
}

private func cgWindowRows(_ deadline: Deadline, only id: CGWindowID? = nil) throws -> [[String: Any]] {
    try deadline.check()
    let options: CGWindowListOption = id == nil ? .excludeDesktopElements : .optionIncludingWindow
    guard let rows = CGWindowListCopyWindowInfo(options, id ?? 0) as? [[String: Any]] else {
        throw failure("windows_unavailable", "WindowServer metadata unavailable")
    }
    try deadline.check()
    return rows
}

private func cgRecord(_ row: [String: Any]) -> CGRecord? {
    guard let id = row[kCGWindowNumber as String] as? UInt32, id != 0,
          let pid = row[kCGWindowOwnerPID as String] as? Int32, pid > 0,
          row[kCGWindowLayer as String] is Int,
          let dictionary = row[kCGWindowBounds as String] as? NSDictionary,
          let bounds = CGRect(dictionaryRepresentation: dictionary),
          bounds.minX.isFinite, bounds.minY.isFinite, bounds.width.isFinite, bounds.height.isFinite,
          bounds.size.width > 0, bounds.size.height > 0 else { return nil }
    return CGRecord(id: id, pid: pid, bounds: bounds,
                    onscreen: (row[kCGWindowIsOnscreen as String] as? Bool) ?? false)
}

private func cgWindows(_ deadline: Deadline) throws -> [CGRecord] {
    try cgWindowRows(deadline).compactMap(cgRecord)
}

// Only an empty exact query proves an unavailable backing surface. A returned
// row with missing metadata or another identity must never become an exclusion.
private func exactSurfaceRecord(_ rows: [[String: Any]], expected: CGRecord) throws -> CGRecord? {
    if rows.isEmpty { return nil }
    guard rows.count == 1, let record = cgRecord(rows[0]) else {
        throw failure("window_inventory_unproven", "Exact surface metadata is incomplete or duplicated")
    }
    guard record.id == expected.id, record.pid == expected.pid else {
        throw failure("target_changed", "Window identity changed during exact inventory lookup")
    }
    return record
}

// A scene worker binds one already-selected CG surface. It must not infer an
// empty app inventory or consult unrelated AX/SCK surfaces to initialize it.
private func selectedSurfaceRecord(_ rows: [[String: Any]], id: CGWindowID) throws -> CGRecord {
    guard !rows.isEmpty else { throw failure("target_changed", "Selected window surface is no longer available") }
    guard rows.count == 1, let record = cgRecord(rows[0]) else {
        throw failure("window_unproven", "Selected surface metadata is incomplete or duplicated")
    }
    guard record.id == id else { throw failure("target_changed", "Exact lookup returned another window surface") }
    return record
}

private func selectedSurfaceCandidate<Root>(_ rows: [[String: Any]], id: CGWindowID, pid: Int32,
    requireAssociation: Bool = false,
    birth: (Int32) throws -> UInt64?, associate: (CGRecord) throws -> Root?,
    refresh: (CGWindowID) throws -> [[String: Any]]) throws
    -> (record: CGRecord, title: String, association: (birth: UInt64, root: Root)?) {
    let record = try selectedSurfaceRecord(rows, id: id)
    let title = String((rows[0][kCGWindowName as String] as? String ?? "").prefix(512))
    // The caller verifies the logical app's birth before and after this read.
    // Same-PID backing surfaces require no AX availability/foreign attribution.
    if record.pid == pid && !requireAssociation { return (record, title, nil) }
    guard let before = try birth(record.pid) else {
        throw failure("stale_window", "Selected surface owner identity is unavailable")
    }
    guard let root = try associate(record) else {
        throw failure("stale_window", "Selected surface has no current proven association to this app")
    }
    let live = try selectedSurfaceRecord(refresh(id), id: id)
    guard live.pid == record.pid, live.bounds == record.bounds, live.onscreen == record.onscreen else {
        throw failure("target_changed", "Selected associated surface changed during attribution")
    }
    guard try birth(record.pid) == before else {
        throw failure("stale_window", "Selected surface owner process changed during attribution")
    }
    return (live, title, (before, root))
}

// Pure WindowServer row classification. An AX-free inventory never treats an
// inaccessible semantic tree as evidence that system surfaces are absent.
private func surfaceInventory(_ source: [[String: Any]], pid: Int32,
                              resolve: (CGRecord) throws -> CGRecord? = { $0 }) throws -> ([(CGRecord, String)], [String: Any]) {
        var counts = ["cg_app_raw": 0, "supported_count": 0, "excluded_unavailable_surface": 0,
                      "excluded_zero_area": 0, "invalid_metadata": 0, "duplicate_id": 0]
        var candidates: [(CGRecord, String)] = []
        var seen: Set<CGWindowID> = []
        for row in source where row[kCGWindowOwnerPID as String] as? Int32 == pid {
            counts["cg_app_raw"]! += 1
            guard row[kCGWindowLayer as String] is Int else {
                counts["invalid_metadata"]! += 1; continue
            }
            if let dictionary = row[kCGWindowBounds as String] as? NSDictionary,
               let bounds = CGRect(dictionaryRepresentation: dictionary),
               bounds.minX.isFinite, bounds.minY.isFinite,
               bounds.size.width.isFinite, bounds.size.height.isFinite,
               bounds.size.width >= 0, bounds.size.height >= 0,
               bounds.size.width == 0 || bounds.size.height == 0 {
                counts["excluded_zero_area"]! += 1; continue
            }
            guard let record = cgRecord(row) else { counts["invalid_metadata"]! += 1; continue }
            guard seen.insert(record.id).inserted else { counts["duplicate_id"]! += 1; continue }
            // The all-window list also contains retained backing stores after
            // close/orderOut. Exact lookup is the same proof used by actions;
            // absence is unavailable, not evidence of a different live window.
            guard let live = try resolve(record) else {
                counts["excluded_unavailable_surface"]! += 1; continue
            }
            guard live.id == record.id, live.pid == record.pid else {
                throw failure("target_changed", "Window owner changed during inventory")
            }
            candidates.append((live, String((row[kCGWindowName as String] as? String ?? "").prefix(512))))
            counts["supported_count"]! += 1
        }
        let coverage: [String: Any] = ["scope": "same_pid_application_surfaces", "diagnostics": counts]
        guard counts["invalid_metadata"] == 0, counts["duplicate_id"] == 0 else {
            throw failure("window_inventory_unproven", "System window metadata is incomplete",
                          details: ["inventory": coverage])
        }
        return (candidates, coverage)
}

// Keep explicitly excluded layer IDs so a mapped AX window on another layer is
// excluded, rather than being mislabeled as an unproven owner. Extra CG surfaces
// alone do not establish a missing AX window (one AX window may have several).
private func appCGInventory(_ rows: [[String: Any]], pid: Int32,
                            diagnostics: inout WindowInventoryDiagnostics) -> ([CGRecord], Set<CGWindowID>) {
    var records: [CGRecord] = []
    var excluded: Set<CGWindowID> = []
    for row in rows where row[kCGWindowOwnerPID as String] as? Int32 == pid {
        diagnostics.increment("cg_app_raw")
        guard let layer = row[kCGWindowLayer as String] as? Int else {
            diagnostics.increment("cg_invalid_metadata"); continue
        }
        if layer != 0 {
            diagnostics.increment("cg_non_layer_zero")
            if let id = row[kCGWindowNumber as String] as? UInt32, id > 0 { excluded.insert(id) }
        } else if let record = cgRecord(row) {
            records.append(record)
            diagnostics.increment("window_server_count")
        } else { diagnostics.increment("cg_invalid_metadata") }
    }
    return (records, excluded)
}

private typealias AXGetWindow = @convention(c) (AXUIElement, UnsafeMutablePointer<CGWindowID>) -> AXError
private final class ExactWindowSymbol: @unchecked Sendable {
    // Keep the framework loaded for the lifetime of the function pointer.
    private let handle: UnsafeMutableRawPointer?
    let function: AXGetWindow?

    init() {
        handle = dlopen("/System/Library/Frameworks/ApplicationServices.framework/Frameworks/HIServices.framework/HIServices", RTLD_LAZY)
        function = handle.flatMap { dlsym($0, "_AXUIElementGetWindow") }
            .map { unsafeBitCast($0, to: AXGetWindow.self) }
    }
}

private let exactWindowSymbol = ExactWindowSymbol()

private func traceSemanticFailure(_ fields: [String: Any]) {
    guard ProcessInfo.processInfo.environment["DTW_AX_READINESS_TRACE"] == "1" else { return }
    // Only native operation/attribute names, normalized roles and error codes.
    // Never include AX values, labels or the request's text.
    var record = fields
    record["worker_pid"] = getpid()
    record["main_thread"] = Thread.isMainThread
    record["uptime"] = ProcessInfo.processInfo.systemUptime
    if let data = try? JSONSerialization.data(withJSONObject: record, options: [.sortedKeys]) {
        FileHandle.standardError.write(Data("dtw_semantic_failure ".utf8) + data + Data("\n".utf8))
    }
}

private func axAttribute(_ element: AXUIElement, _ name: String, _ deadline: Deadline,
                         unsupportedIsAbsent: Bool = true) throws -> CFTypeRef? {
    try deadline.prepare(element)
    var value: CFTypeRef?
    let started = ProcessInfo.processInfo.systemUptime
    let result = AXUIElementCopyAttributeValue(element, name as CFString, &value)
    try deadline.check()
    if result == .noValue || (unsupportedIsAbsent && result == .attributeUnsupported) { return nil }
    guard result == .success else {
        let elapsed = Int((ProcessInfo.processInfo.systemUptime - started) * 1_000)
        traceSemanticFailure(["operation":"attribute", "attribute":name, "ax_error":result.rawValue,
                              "elapsed_ms":elapsed])
        throw failure("ax_unavailable", "AX attribute \(name) failed: \(result.rawValue)",
                      details: ["attribute":name, "ax_error":result.rawValue],
                      attributeFailure: AXAttributeFailure(name: name, error: result))
    }
    return value
}

private func optionalDescription(read: () throws -> String?) throws
    -> (text: String?, unavailable: Bool) {
    do { return (try read(), false) }
    catch let native as NativeFailure {
        // TextEdit exposes a valid text area/value but returns AXFailure for
        // AXDescription. Only this optional attribute/error pair is tolerated.
        guard native.code == "ax_unavailable",
              native.attributeFailure?.name == kAXDescriptionAttribute,
              native.attributeFailure?.error == .failure else { throw native }
        return (nil, true)
    }
}

private func axElement(_ value: CFTypeRef?) -> AXUIElement? {
    guard let value, CFGetTypeID(value) == AXUIElementGetTypeID() else { return nil }
    return (value as! AXUIElement)
}

private func axPID(_ element: AXUIElement, _ deadline: Deadline) throws -> Int32 {
    try deadline.prepare(element)
    var pid: pid_t = 0
    let result = AXUIElementGetPid(element, &pid)
    try deadline.check()
    guard result == .success else {
        throw failure("ax_unavailable", "AX process identity unavailable: \(result.rawValue)",
                      attributeFailure: AXAttributeFailure(name: "AXPID", error: result))
    }
    guard pid > 0 else { throw failure("ax_unavailable", "AX process identity unavailable") }
    return pid
}

// System AX can lack its global focused-application attribute while a live
// app still publishes an exact focused window. Only these typed global failures
// permit an independently proven WindowServer candidate, never a window guess.
private func systemFocusValue<Element>(_ result: AXError, element: Element?) throws -> Element {
    guard result == .success else {
        throw failure(result == .noValue ? "focus_unproven" : "ax_unavailable",
                      "System AX focused application failed: \(result.rawValue)",
                      details: ["attribute": kAXFocusedApplicationAttribute, "ax_error": result.rawValue],
                      attributeFailure: AXAttributeFailure(name: kAXFocusedApplicationAttribute, error: result),
                      focusAbsence: result == .noValue ? .application : nil)
    }
    guard let element else {
        throw failure("focus_unproven", "System AX focused application is not an AX application object")
    }
    return element
}

private struct FocusApplication<Element> {
    let element: Element
    let pid: Int32
    let generation: UInt64
    let fromCandidate: Bool
}

private func resolveFocusedApplication<Element>(system: () throws -> Element,
    candidate: () throws -> Element?, pid: (Element) throws -> Int32,
    birth: (Int32) throws -> UInt64?, frontmost: (Int32) throws -> Bool) throws -> FocusApplication<Element>? {
    let element: Element
    let fromCandidate: Bool
    do { element = try system(); fromCandidate = false }
    catch let error as NativeFailure where error.attributeFailure?.name == kAXFocusedApplicationAttribute
        && (error.attributeFailure?.error == .cannotComplete || error.attributeFailure?.error == .noValue) {
        guard let proposed = try candidate() else { throw error }
        element = proposed; fromCandidate = true
    }
    let process = try pid(element)
    guard process > 0, let generation = try birth(process), generation > 0 else {
        throw failure("focus_unproven", "Focused process identity is unavailable")
    }
    guard try frontmost(process) else {
        // A known target's negative PSN proof means it is not frontmost. An AX
        // success contradicting WindowServer must never select another source.
        if fromCandidate { return nil }
        throw failure("focus_unproven", "System AX and WindowServer disagree about the current foreground application",
                      details:["ax_pid":process], foregroundSnapshotMismatch:true)
    }
    guard try birth(process) == generation else {
        throw failure("focus_unproven", "Focused process identity changed during validation")
    }
    return FocusApplication(element: element, pid: process, generation: generation, fromCandidate: fromCandidate)
}

// Recheck app identity around the potentially blocking exact-window query.
// A candidate proven not frontmost is false; unreadable/malformed evidence keeps
// its error. Neither a sibling window nor a reused PID can authorize input.
private func exactInputFocus<Element>(expectedPID: Int32,
    focusedApplication: () throws -> FocusApplication<Element>?,
    windowMatches: (Element) throws -> Bool) throws -> Bool {
    guard let before = try focusedApplication(), before.pid == expectedPID else { return false }
    guard try windowMatches(before.element) else { return false }
    guard let after = try focusedApplication(), after.pid == expectedPID else { return false }
    guard after.generation == before.generation else {
        throw failure("focus_unproven", "Focused process identity changed during the window query")
    }
    return true
}

// The operation scope owns a logical window, not the lifetime of its old AX root.
// Replacing that root after an input (for example closing a document tab) does
// not make an unreadable old object evidence about today's foreground. This
// helper intentionally receives no retained AX object to query or rebind.
private func foregroundInputStillOwned<Element>(app: NativeApp, windowID: CGWindowID,
    invalidated: () -> Bool, focusedApplication: () throws -> FocusApplication<Element>?,
    currentWindowID: (Element) throws -> CGWindowID?) throws -> Bool {
    guard !invalidated() else { return false }
    let owned: Bool
    do {
        owned = try exactInputFocus(expectedPID: app.pid, focusedApplication: {
            guard let current = try focusedApplication(), current.generation == app.generation else { return nil }
            return current
        }, windowMatches: { try currentWindowID($0) == windowID })
    } catch {
        // A proven external choice ends this operation scope;
        // otherwise a failed current read remains unresolved, never "closed".
        if invalidated() { return false }
        throw error
    }
    return owned && !invalidated()
}

// Publish a continued input scope only after both current ownership and observer
// retarget succeed. Errors leave the prior operation scope intact;
// only a definite false result lets the caller end that old scope.
private func retargetForegroundInput<State>(_ prior: State, owned: () throws -> Bool,
    retarget: () throws -> Bool, update: (inout State) -> Void) throws -> State? {
    guard try owned(), try retarget() else { return nil }
    var next = prior
    update(&next)
    return next
}

// A sheet may be the exact AXFocusedWindow even though WindowServer activation
// must use its parent AXWindow. Never normalize the focus proof to that parent.
private func exactFocusedSurface<Element>(requested: Element, requestedWindow: CGWindowID,
                                          focused: Element, equal: (Element, Element) -> Bool,
                                          windowID: (Element) throws -> CGWindowID) throws -> Bool {
    try equal(requested, focused) && windowID(focused) == requestedWindow
}

// Finder publishes its desktop scroll area as AXFocusedWindow/AXWindows while
// it has no document windows. Prove that exact local non-window surface; it
// grants application commands only, never a window or text/pointer target.
private func windowlessFocusSurface<Element>(_ current: Element, pid: Int32, windows: [Element],
    owner: (Element) throws -> Int32, role: (Element) throws -> String?,
    equal: (Element, Element) -> Bool) throws -> Bool {
    guard !windows.isEmpty, windows.count < 129, windows.contains(where: { equal($0, current) }),
          try owner(current) == pid, try role(current) == kAXScrollAreaRole else { return false }
    return try windows.allSatisfy { try owner($0) == pid && role($0) == kAXScrollAreaRole }
}

private func nativeWindowlessFocusSurface(_ current: AXUIElement, pid: Int32, deadline: Deadline) throws -> Bool {
    guard try axAttribute(current, kAXRoleAttribute, deadline) as? String == kAXScrollAreaRole else { return false }
    let windows = try axList(AXUIElementCreateApplication(pid), kAXWindowsAttribute, limit: 129, deadline, required: true)
    return try windowlessFocusSurface(current, pid: pid, windows: windows,
        owner: { try axPID($0, deadline) }, role: { try axAttribute($0, kAXRoleAttribute, deadline) as? String }, equal: CFEqual)
}

private func resolveActivationWindow<Element>(_ surface: Element, pid: Int32,
                                              owner: (Element) throws -> Int32,
                                              role: (Element) throws -> String?,
                                              parent: (Element) throws -> Element?) throws -> Element? {
    var current = surface
    for _ in 0..<40 {
        guard try owner(current) == pid else { return nil }
        let currentRole = try role(current)
        if currentRole == kAXWindowRole { return current }
        if currentRole == kAXApplicationRole { return nil }
        guard let next = try parent(current) else { return nil }
        current = next
    }
    return nil
}

// Main-window changes may refer to the sheet's parent while the keyboard still
// belongs to the sheet. Only focused-window notifications name a focus change;
// other notifications cause a fresh sample instead of granting/invalidating it.
private func notificationNamesFocusedWindow(_ notification: String) -> Bool {
    notification == kAXFocusedWindowChangedNotification
}

// A script can follow a sheet or popup only through retained object ancestry.
// A sibling application window is an external choice, even with the same PID.
private func executionFocusFamilyMatches<Element>(_ surface: Element, anchor: Element, pid: Int32,
    equal: (Element, Element) -> Bool, owner: (Element) throws -> Int32,
    parent: (Element) throws -> Element?) throws -> Bool {
    guard try owner(surface) == pid, try owner(anchor) == pid else { return false }
    return try boundedAncestor(surface, is: anchor, equal: equal) { element in
        guard try owner(element) == pid else { return nil }
        return try parent(element)
    }
}


// Only a positive lifecycle postcondition can retire an execution anchor.
// Closing a descendant sheet does not terminate its logical root scope.
private func confirmedExecutionTerminal(operation: String, evidence: String?, postcondition: String?,
    sameApp: Bool, closedWindow: CGWindowID?, anchorWindow: CGWindowID) -> String? {
    guard sameApp, evidence == "confirmed" else { return nil }
    if (operation == "quit_app" || operation == "application_exited"), postcondition == "application_exited" { return postcondition }
    if operation == "close_window", postcondition == "window_closed", closedWindow == anchorWindow { return postcondition }
    return nil
}


private func coordinateMenuSurface(role: String?, associated: Bool) -> Bool {
    associated && role == kAXMenuRole
}

// AppKit discards a non-key window's first down for ordinary custom NSViews.
// Preserve directed input for native controls that accept first mouse. A proved
// custom receiver needs only a key window, not a physical pointer or a replay.
private func nativePointerReceiverNeedsKeyWindow(operation: String, button: String?, roles: [String]?,
                                                windowSubrole: String? = nil) -> Bool {
    // Nonstandard AXWindow surfaces include non-key child popups. Their native
    // ancestry does not prove that they can become key. Keep exact addressed
    // pointer delivery and its scene/point proof; keyboard focus is independent.
    if windowSubrole == kAXUnknownSubrole { return false }
    guard operation == "drag" || (operation == "click" && (button ?? "left") == "left"),
          let roles, roles.contains(kAXWindowRole) || roles.contains(kAXSheetRole) else { return false }
    if roles.contains("AXWebArea") { return true }
    let controls = [kAXButtonRole, kAXCheckBoxRole, kAXRadioButtonRole, kAXPopUpButtonRole,
                    kAXSliderRole, kAXScrollBarRole, kAXTextFieldRole]
    return !roles.contains(where: { controls.contains($0) })
}

private func ownedPointerReceiverPath(_ hit: AXUIElement, root: AXUIElement, pid: pid_t,
                                      deadline: Deadline) throws -> [(element: AXUIElement, role: String)]? {
    var current: AXUIElement? = hit
    var path: [(element: AXUIElement, role: String)] = []
    for _ in 0..<32 {
        guard let element = current else { return nil }
        var owner: pid_t = 0
        guard AXUIElementGetPid(element, &owner) == .success, owner == pid,
              let role = try axAttribute(element, kAXRoleAttribute, deadline) as? String else { return nil }
        path.append((element, role))
        if CFEqual(element, root) { return path }
        current = axElement(try axAttribute(element, kAXParentAttribute, deadline))
    }
    return nil
}

// Modal keyboard delivery is not proven by a matching key window. Keep this
// restriction distinct from permission to activate; the worker rejects the
// unproven route before preparation. Pointer input does not use this gate.
private func modalInputRequiresForeground(role: String?, modal: () throws -> Bool?) throws -> Bool {
    if role == kAXSheetRole { return true }
    guard role == kAXWindowRole else { return false }
    guard let value = try modal() else { throw failure("modal_state_unproven", "Input routing requires a typed AXModal state") }
    return value
}

// NSOpenPanel/NSSavePanel embed an NSRemoteView. Addressed pointer and keyboard events
// reach its host window but do not invoke the remote controls, even when the
// host is already active. Select the existing HID route before any payload.
// These native identifier/role pairs are established by real document probes;
// ordinary modal windows, unknown AX and other frameworks keep directed input.
private func nativeRemoteFilePanel(role: String?, identifier: String?) -> Bool {
    [kAXWindowRole, kAXSheetRole].contains(role ?? "") && ["open-panel", "save-panel"].contains(identifier ?? "")
}

private func backgroundRequiresForeground(_ window: AXUIElement?, deadline: Deadline) throws -> Bool {
    guard let window else { return false }
    let role = try axAttribute(window, kAXRoleAttribute, deadline) as? String
    return try modalInputRequiresForeground(role: role) {
        guard let value = try axAttribute(window, kAXModalAttribute, deadline),
              CFGetTypeID(value) == CFBooleanGetTypeID() else { return nil }
        return value as? Bool
    }
}

// Native dialogs remain keyboard receivers even while a background app's
// AXFocusedWindow still names its document. This is routing proof, not a grant
// to activate the application or a claim that background delivery cannot work.
private func nativeModalKeyboardReceiver(_ window: AXUIElement?, deadline: Deadline) throws -> Bool {
    guard let window else { return false }
    if try backgroundRequiresForeground(window, deadline: deadline) { return true }
    return try nativeRemoteFilePanel(
        role: axAttribute(window, kAXRoleAttribute, deadline) as? String,
        identifier: axAttribute(window, kAXIdentifierAttribute, deadline) as? String)
}

// A physical pointer requirement does not itself grant activation. Recheck at
// actual focus establishment as well as preparation; unreadable proof propagates
// without entering the activation branch.
private func activationRequired(allowed: Bool, isForeground: () throws -> Bool) throws -> Bool {
    if try isForeground() { return false }
    guard allowed else {
        throw failure("foreground_required", "This input has no proven capability to activate an inactive application")
    }
    return true
}

// Keep unavailable native proof distinct from a proven different front app.
private func frontProcessMatch(_ result: Int32) throws -> Bool {
    switch result {
    case 1: return true
    case 0: return false
    case -6 ... -3:
        // Only bounded read-only snapshot/activation confirmation may recover
        // this transient absence. It never authorizes input or another raise.
        throw failure("focus_unproven", "WindowServer foreground identity is unavailable",
                      details:["native_result":result], focusAbsence:.frontProcess)
    default:
        throw failure("focus_unproven", "WindowServer foreground identity cannot be queried",
                      details:["native_result":result])
    }
}
private func windowServerFrontmost(_ pid: Int32, _ deadline: Deadline) throws -> Bool {
    try deadline.check()
    let result = dtwFrontProcessMatches(pid)
    try deadline.check()
    if result < 0 { traceSemanticFailure(["operation":"front_process_read", "pid":pid, "native_result":result]) }
    return try frontProcessMatch(result)
}

private func frontProcessPID(_ result: Int32) throws -> Int32 {
    guard result > 0 else {
        throw failure("focus_unproven", "WindowServer foreground PID is unavailable or changed during lookup",
                      details:["native_result":result])
    }
    return result
}

private func foregroundCandidatePID(expectedPID: Int32?, fresh: () throws -> Int32) throws -> Int32 {
    if let expectedPID { return expectedPID }
    return try fresh()
}

private func windowServerForegroundPID(_ deadline: Deadline) throws -> Int32 {
    try deadline.check()
    let result = dtwFrontProcessPID()
    try deadline.check()
    if ProcessInfo.processInfo.environment["DTW_AX_READINESS_TRACE"] == "1" {
        // Diagnostic comparison only. A normal lookup never reads this cache,
        // and even a matching cached candidate cannot influence admission.
        let cached = NSWorkspace.shared.frontmostApplication?.processIdentifier
        traceSemanticFailure(["operation":"foreground_pid_lookup", "native_result":result,
                              "windowserver_pid":result > 0 ? result as Any : NSNull(),
                              "workspace_candidate_pid":cached as Any? ?? NSNull(),
                              "stable_psn_roundtrip":result > 0])
    }
    return try frontProcessPID(result)
}

private func nativeFocusedApplication(expectedPID: Int32? = nil,
                                      deadline: Deadline, traceStage: String? = nil) throws -> FocusApplication<AXUIElement>? {
    let context = RequestContext(deadline: deadline)
    let result: FocusApplication<AXUIElement>?
    do { result = try resolveFocusedApplication(system: {
        let system = AXUIElementCreateSystemWide()
        try deadline.prepare(system)
        var value: CFTypeRef?
        let started = ProcessInfo.processInfo.systemUptime
        let result = AXUIElementCopyAttributeValue(system, kAXFocusedApplicationAttribute as CFString, &value)
        if let traceStage {
            traceSemanticFailure(["operation":"focus_read_returned", "stage":traceStage,
                                  "attribute":kAXFocusedApplicationAttribute, "ax_error":result.rawValue,
                                  "elapsed_ms":(ProcessInfo.processInfo.systemUptime - started) * 1_000,
                                  "remaining_ms":(deadline.uptime - ProcessInfo.processInfo.systemUptime) * 1_000])
        }
        try deadline.check()
        if result != .success {
            traceSemanticFailure(["operation":"system_focus_read", "ax_error":result.rawValue])
        }
        return try systemFocusValue(result, element: axElement(value))
    }, candidate: {
        // Unknown prior focus uses fresh WindowServer identity, never the
        // resident AppKit cache. Known targets still use the exact requested
        // PID so a negative PSN proof means a real loss of target ownership.
        let pid = try foregroundCandidatePID(expectedPID: expectedPID,
            fresh: { try windowServerForegroundPID(deadline) })
        guard pid > 0 else { return nil }
        return AXUIElementCreateApplication(pid)
    }, pid: { try axPID($0, deadline) }, birth: { try context.startStamp($0) },
       frontmost: { try windowServerFrontmost($0, deadline) })
    } catch let error as NativeFailure where error.foregroundSnapshotMismatch {
        if ProcessInfo.processInfo.environment["DTW_AX_READINESS_TRACE"] == "1",
           ProcessInfo.processInfo.systemUptime < deadline.uptime {
            // Additional read-only diagnosis cannot choose a replacement source
            // or change the already-established mismatch outcome.
            let actual = dtwFrontProcessPID()
            traceSemanticFailure(["operation":"foreground_snapshot_mismatch",
                "ax_pid":error.details?["ax_pid"] ?? NSNull(), "windowserver_result":actual])
        }
        throw error
    }
    try deadline.check()
    return result
}

private func focusedApplicationStillCurrent<Element>(_ app: FocusApplication<Element>,
    birth: (Int32) throws -> UInt64?, frontmost: (Int32) throws -> Bool) throws -> Bool {
    try birth(app.pid) == app.generation && frontmost(app.pid) && birth(app.pid) == app.generation
}

private func focusedWindowValue<Element>(_ result: AXError, element: Element?) throws -> Element? {
    if result == .noValue { return nil }
    guard result == .success else {
        throw failure("ax_unavailable", "AX attribute \(kAXFocusedWindowAttribute) failed: \(result.rawValue)",
                      details: ["attribute":kAXFocusedWindowAttribute, "ax_error":result.rawValue],
                      attributeFailure: AXAttributeFailure(name: kAXFocusedWindowAttribute, error: result))
    }
    guard let element else { throw failure("focus_unproven", "Focused window is not an AX window object") }
    return element
}

// A missing AXFocusedWindow need not mean a missing keyboard receiver (e.g.
// Chromium's omnibox). Only an exact, same-owner focused control and AXWindow
// can fill that absence. A real focused window always wins over stale fields.
private func focusedWindowOrReceiver<Element>(_ primary: Element?, pid: Int32,
    receiver: () throws -> Element?, receiverWindow: (Element) throws -> Element?,
    owner: (Element) throws -> Int32) throws -> Element? {
    if let primary { return primary }
    guard let control = try receiver(), try owner(control) == pid,
          let window = try receiverWindow(control), try owner(window) == pid else { return nil }
    return window
}

private func nativeFocusedWindow(_ app: AXUIElement, pid: Int32,
                                  deadline: Deadline, traceStage: String? = nil) throws -> AXUIElement? {
    try deadline.prepare(app)
    let started = ProcessInfo.processInfo.systemUptime
    var value: CFTypeRef?
    let result = AXUIElementCopyAttributeValue(app, kAXFocusedWindowAttribute as CFString, &value)
    if let traceStage {
        traceSemanticFailure(["operation":"focus_read_returned", "stage":traceStage,
                              "attribute":kAXFocusedWindowAttribute, "ax_error":result.rawValue,
                              "elapsed_ms":(ProcessInfo.processInfo.systemUptime - started) * 1_000,
                              "remaining_ms":(deadline.uptime - ProcessInfo.processInfo.systemUptime) * 1_000])
    }
    try deadline.check()
    if result != .success && result != .noValue {
        traceSemanticFailure(["operation":"attribute", "attribute":kAXFocusedWindowAttribute,
                              "ax_error":result.rawValue,
                              "elapsed_ms":Int((ProcessInfo.processInfo.systemUptime - started) * 1_000)])
    }
    guard let window = try focusedWindowOrReceiver(focusedWindowValue(result, element: axElement(value)), pid: pid,
        receiver: { axElement(try axAttribute(app, kAXFocusedUIElementAttribute, deadline)) },
        receiverWindow: { axElement(try axAttribute($0, kAXWindowAttribute, deadline)) },
        owner: { try axPID($0, deadline) }) else { return nil }
    guard try axPID(window, deadline) == pid else {
        throw failure("focus_unproven", "Focused window belongs to another process")
    }
    return window
}

// A typed cannotComplete can follow the already-issued WindowServer raise.
// Do not issue another activation in that branch: only the existing exact,
// bounded read-only focus proof may permit the later requested input.
private func activationAfterRaise(_ result: AXError, activate: () throws -> Void) throws -> AXError? {
    switch result {
    case .success:
        try activate()
        return nil
    case .cannotComplete:
        return result
    default:
        throw failure("focus_failed", "AXRaise did not confirm the requested window")
    }
}

private func verifyAfterRaise<T>(_ unconfirmed: AXError?, proof: () throws -> T) throws -> T {
    do { return try proof() }
    catch let original as NativeFailure {
        guard let unconfirmed else { throw original }
        var details = original.details ?? [:]
        details["unconfirmed_raise"] = ["action":kAXRaiseAction, "ax_error":unconfirmed.rawValue]
        // The native bridge retains code/message; preserve the original raise
        // cause there too without classifying or recovering from message text.
        throw failure(original.code,
                      original.message + " [AXRaise unconfirmed: AXError=\(unconfirmed.rawValue)]",
                      details: details, attributeFailure: original.attributeFailure,
                      focusAbsence: original.focusAbsence, modalSnapshotExpired: original.modalSnapshotExpired,
                      foregroundSnapshotMismatch: original.foregroundSnapshotMismatch)
    }
}

// Used to confirm a pre-action snapshot or the one issued raise/activation. These polls are read-only:
// missing focus or a busy AX provider cannot activate again or replay input.
// Preserve the unresolved typed error when the readiness budget is exhausted.
private func waitForEstablishedFocus<T>(remaining: () -> TimeInterval,
                                        check: () throws -> Void,
                                        read: () throws -> T?,
                                        wait: (TimeInterval) -> Void) throws -> T {
    var firstTransient: NativeFailure?
    while remaining() > 0 {
        try check()
        if remaining() <= 0 { break }
        var ready: T?
        do {
            ready = try read()
            firstTransient = nil // A successful read proves AX has recovered, even if focus is still false.
        } catch let error as NativeFailure {
            let missing = error.code == "focus_unproven" && error.focusAbsence != nil
            let busyAX = error.code == "ax_unavailable" && error.attributeFailure?.error == .cannotComplete
            let expiredInventory = error.modalSnapshotExpired
                && error.code == "ax_unavailable" && error.attributeFailure?.error == .invalidUIElement
            guard missing || busyAX || expiredInventory else {
                throw error
            }
            // An available AX read with missing focus has recovered from a prior
            // AX failure. Likewise, an available app with no focused window must
            // not retain the obsolete "focused application unavailable" cause.
            if firstTransient == nil || firstTransient?.focusAbsence != error.focusAbsence {
                firstTransient = error
            }
        }
        // A read may block; neither successful stale proof nor a transient error
        // may hide cancellation, an expired request, or a replaced application.
        try check()
        let available = remaining()
        if available <= 0 { break }
        if let ready { return ready }
        wait(min(0.02, available))
    }
    try check()
    if let firstTransient { throw firstTransient }
    throw failure("focus_unproven", "The exact requested window did not become the focused window")
}

private func axWindowIdentity(_ element: AXUIElement, _ deadline: Deadline,
                              traceStage: String? = nil) throws -> (AXError, CGWindowID) {
    guard let function = exactWindowSymbol.function else {
        throw failure("unsupported_platform", "Exact AX window identity SPI is unavailable")
    }
    try deadline.prepare(element)
    var id: CGWindowID = 0
    let started = ProcessInfo.processInfo.systemUptime
    let result = function(element, &id)
    if let traceStage {
        traceSemanticFailure(["operation":"focus_read_returned", "stage":traceStage,
                              "attribute":"AXWindowID", "ax_error":result.rawValue,
                              "elapsed_ms":(ProcessInfo.processInfo.systemUptime - started) * 1_000,
                              "remaining_ms":(deadline.uptime - ProcessInfo.processInfo.systemUptime) * 1_000])
    }
    try deadline.check()
    return (result, id)
}

// Keep the external identity error unchanged. The private SPI status is
// evidence about this read, never an absence or permission to retry input
// validation or replace an old AX root.
private func requireAXWindowID(_ result: AXError, _ id: CGWindowID) throws -> CGWindowID {
    guard result == .success, id > 0 else {
        throw failure("window_unproven", "AX exact window identity unresolved: AXError=\(result.rawValue), id=\(id)",
                      attributeFailure: result == .cannotComplete
                        ? AXAttributeFailure(name: "AXWindowID", error: result) : nil)
    }
    return id
}

private func axWindowID(_ element: AXUIElement, _ deadline: Deadline,
                        traceStage: String? = nil) throws -> CGWindowID {
    let result: AXError
    let id: CGWindowID
    do { (result, id) = try axWindowIdentity(element, deadline, traceStage: traceStage) }
    catch {
        if let traceStage {
            traceSemanticFailure(["operation":"focus_window_identity", "stage":traceStage,
                                  "error":(error as? NativeFailure)?.code ?? "unknown"])
        }
        throw error
    }
    if result != .success || id == 0 {
        if let traceStage {
            traceSemanticFailure(["operation":"focus_window_identity", "stage":traceStage,
                                  "error":"window_unproven", "ax_error":result.rawValue, "window":id])
        }
    }
    return try requireAXWindowID(result, id)
}

private func axRect(_ element: AXUIElement, _ deadline: Deadline) throws -> CGRect? {
    guard let position = try axAttribute(element, kAXPositionAttribute, deadline),
          let size = try axAttribute(element, kAXSizeAttribute, deadline),
          CFGetTypeID(position) == AXValueGetTypeID(), CFGetTypeID(size) == AXValueGetTypeID() else { return nil }
    var point = CGPoint.zero; var extent = CGSize.zero
    guard AXValueGetValue(position as! AXValue, .cgPoint, &point),
          AXValueGetValue(size as! AXValue, .cgSize, &extent),
          [point.x, point.y, extent.width, extent.height].allSatisfy(\.isFinite),
          extent.width > 0, extent.height > 0 else { return nil }
    return CGRect(origin: point, size: extent)
}

private func standaloneTextControlIdentity(role: String?, parentRole: String?, pid: Int32,
    owner: Int32, parentOwner: Int32, window: CGWindowID, requested: CGWindowID) -> Bool {
    role == kAXTextFieldRole && parentRole == kAXApplicationRole && pid > 0
        && owner == pid && parentOwner == pid && window > 0 && window == requested
}

// Finder's inline editor is a real CG surface and a focused AXTextField, with
// AXApplication as its parent. It intentionally has no AXWindow/AXFocusedWindow.
// Retain the actual keyboard receiver rather than inventing a window ancestry.
// Its CG number is the same identity used for an ordinary CUA window. Text
// content bounds and optional AXEnabled metadata do not grant key authority.
private func standaloneTextControl(_ target: NativeTarget, record: CGRecord, deadline: Deadline) throws -> AXUIElement? {
    guard record.pid == target.app.pid, record.id == target.nativeID else { return nil }
    let app = AXUIElementCreateApplication(target.app.pid)
    guard let control = axElement(try axAttribute(app, kAXFocusedUIElementAttribute, deadline)),
          try axAttribute(control, kAXRoleAttribute, deadline) as? String == kAXTextFieldRole,
          let parent = axElement(try axAttribute(control, kAXParentAttribute, deadline)),
          try standaloneTextControlIdentity(role: axAttribute(control, kAXRoleAttribute, deadline) as? String,
            parentRole: axAttribute(parent, kAXRoleAttribute, deadline) as? String,
            pid: target.app.pid, owner: axPID(control, deadline), parentOwner: axPID(parent, deadline),
            window: axWindowID(control, deadline), requested: target.nativeID),
          try axAttribute(app, kAXFocusedWindowAttribute, deadline, unsupportedIsAbsent: false) == nil else { return nil }
    return control
}

private func expiredAXWindowIdentity(_ status: AXError, id: CGWindowID) -> Bool {
    id == 0 && (status == .illegalArgument || status == .invalidUIElement)
}

private func closedModalReturnAllowed(admitted: Bool, modal: Bool, anchor: CGWindowID,
    candidate: CGWindowID, known: Set<CGWindowID>, onscreen: Bool, expired: Bool) -> Bool {
    admitted && modal && anchor > 0 && candidate > 0 && candidate != anchor
        && known.contains(candidate) && !onscreen && expired
}

// Full native text is distinct from the bounded name/value summaries used by
// discovery. AXStringForRange is the platform fallback when AXValue is absent.
private func nativeText(_ element: AXUIElement, _ deadline: Deadline) throws -> String {
    let role = try axAttribute(element, kAXRoleAttribute, deadline) as? String ?? ""
    guard role == kAXStaticTextRole || supportsStringValueEditing(role) else {
        throw failure("unsupported_capability", "readText requires an AX text element, not a name or label")
    }
    let capacity = 1_048_576 // UTF-16 units retained for stable pagination.
    if let text = try axAttribute(element, kAXValueAttribute, deadline) as? String {
        guard (text as NSString).length <= capacity else {
            throw failure("resource_limit", "Native text exceeds the 1048576 UTF-16 unit snapshot budget; choose a smaller text element")
        }
        return text
    }
    guard let count = try axAttribute(element, kAXNumberOfCharactersAttribute, deadline) as? NSNumber,
          CFGetTypeID(count) != CFBooleanGetTypeID(), count.intValue >= 0 else {
        throw failure("unsupported_capability", "This text element exposes neither AXValue nor a native text range")
    }
    guard count.intValue <= capacity else {
        throw failure("resource_limit", "Native text exceeds the 1048576 UTF-16 unit snapshot budget; choose a smaller text element")
    }
    var range = CFRange(location: 0, length: count.intValue)
    guard let parameter = AXValueCreate(.cfRange, &range) else { throw failure("text_unavailable", "Cannot construct native text range") }
    try deadline.prepare(element)
    var value: CFTypeRef?
    let result = AXUIElementCopyParameterizedAttributeValue(element, kAXStringForRangeParameterizedAttribute as CFString,
                                                            parameter, &value)
    try deadline.check()
    if result == .parameterizedAttributeUnsupported || result == .attributeUnsupported || result == .notImplemented {
        throw failure("unsupported_capability", "The AX provider does not expose native text ranges")
    }
    guard result == .success, let text = value as? String else {
        throw failure("text_unavailable", "Native text range failed: \(result.rawValue)")
    }
    guard (text as NSString).length == count.intValue else {
        throw failure("stale_observation", "Native text changed while its range was read")
    }
    return text
}

// Only a read-only semantic query may translate missing AXWindows into a
// semantic gap. Input/modal validation keeps the original hard refusal.
private func readOnlySemantics<T>(_ read: () throws -> T) throws -> T {
    do { return try read() }
    catch let error as NativeFailure where error.code == "modal_state_unproven"
        && error.attributeFailure?.name == kAXWindowsAttribute
        && (error.attributeFailure?.error == .attributeUnsupported || error.attributeFailure?.error == .noValue) {
        throw failure("semantic_window_unavailable", error.message,
                      details: error.details, attributeFailure: error.attributeFailure)
    }
}

private func axList(_ element: AXUIElement, _ attribute: String, limit: Int,
                    _ deadline: Deadline, required: Bool = false) throws -> [AXUIElement] {
    try deadline.prepare(element)
    var value: CFTypeRef?
    // Keep the donor's single-value array read. The indexed-values API can
    // reject index zero for an empty array; an illegal argument is not proof
    // that the node has no children. Only the copied prefix is retained here.
    let result = AXUIElementCopyAttributeValue(element, attribute as CFString, &value)
    try deadline.check()
    if result == .attributeUnsupported || result == .noValue {
        if required { throw failure("modal_state_unproven", "Required AX inventory \(attribute) is unavailable",
                                    attributeFailure: AXAttributeFailure(name: attribute, error: result)) }
        return []
    }
    guard result == .success, let value, CFGetTypeID(value) == CFArrayGetTypeID() else {
        throw failure("ax_unavailable", "AX array \(attribute) failed: \(result.rawValue)",
                      attributeFailure: AXAttributeFailure(name: attribute, error: result))
    }
    let array = value as! CFArray
    var elements: [AXUIElement] = []
    for index in 0..<min(limit, CFArrayGetCount(array)) {
        guard let pointer = CFArrayGetValueAtIndex(array, index) else {
            throw failure("ax_unavailable", "AX array contained a null element")
        }
        let item = Unmanaged<AnyObject>.fromOpaque(pointer).takeUnretainedValue()
        guard CFGetTypeID(item) == AXUIElementGetTypeID() else {
            throw failure("ax_unavailable", "AX array contained a non-element")
        }
        elements.append(item as! AXUIElement)
    }
    // Swift CF bridging keeps strong AX references, equivalent to the donor's
    // copy_ax_windows CFRetain loop and AxSnapshot/RetainedElement ownership.
    return elements
}

private func actions(_ element: AXUIElement, _ deadline: Deadline) throws -> [String] {
    try deadline.prepare(element)
    var names: CFArray?
    let result = AXUIElementCopyActionNames(element, &names)
    try deadline.check()
    if result == .actionUnsupported || result == .noValue { return [] }
    guard result == .success else {
        traceSemanticFailure(["operation":"action_names", "ax_error":result.rawValue])
        throw failure("ax_unavailable", "AX action names failed: \(result.rawValue)")
    }
    return names as? [String] ?? []
}

// AXPress callbacks may synchronously enter modal processing. Read timeouts and
// a separate short action cap can expire after delivery but before the reply
// (see AXUIElementPerformAction's SDK contract). Use the caller's remaining
// action budget for one reply; the parent also bounds and cancels the worker.
// Neither a timeout nor another AX error permits replay or proves acceptance.
private func performSemanticPress(deadline: Deadline, actionName: String = "AXPress",
                                  now: () -> TimeInterval = { ProcessInfo.processInfo.systemUptime },
                                  preflight: () throws -> Void = {},
                                  setTimeout: (Float) -> AXError,
                                  dispatch: () throws -> AXError?) throws -> [String: Any] {
    guard deadline.uptime - now() > 0.001 else { throw failure("deadline_exceeded", "No AX action budget remains") }
    try preflight()
    let remaining = deadline.uptime - now()
    guard remaining > 0.001 else { throw failure("deadline_exceeded", "No AX action budget remains") }
    let configured = setTimeout(Float(remaining))
    guard configured == .success else {
        throw failure("ax_unavailable", "Cannot set AX action messaging deadline: \(configured.rawValue)",
                      attributeFailure: AXAttributeFailure(name: "AXMessagingTimeout", error: configured))
    }
    guard now() < deadline.uptime else { throw failure("deadline_exceeded", "Request deadline elapsed before AXPress") }
    guard let result = try dispatch() else { throw failure("closed", "Native input admission is closed") }
    // Preserve the provider's positive acknowledgement even if it arrived late.
    // Core separately records deadline/cancellation uncertainty and retains this
    // original provider receipt; acceptance does not prove the UI effect.
    if result == .success { return ["dispatch": "dispatched", "evidence": "unverified"] }
    if now() >= deadline.uptime {
        return ["dispatch": "unknown", "evidence": "unverified",
            "error": "deadline_exceeded", "message": "\(actionName) returned after the request deadline"]
    }
    return ["dispatch": "unknown", "evidence": "unverified", "error": "ax_action_failed",
            "message": "\(actionName) returned \(result.rawValue); inspect before another action"]
}

private func supportsStringValueEditing(_ role: String) -> Bool {
    // Some providers report writable string AXValue on structural and action
    // nodes. That alone does not establish an editable-text operation.
    [kAXTextFieldRole, kAXTextAreaRole, kAXComboBoxRole].contains(role)
}

private func textInputReceiver(role: String, editableValue: () throws -> Bool) rethrows -> Bool {
    if [kAXTextFieldRole, kAXTextAreaRole].contains(role) { return true }
    // AXComboBox also represents select-only controls. Focusability and the
    // role alone do not prove that this instance accepts text input.
    return try role == kAXComboBoxRole && editableValue()
}

private func textPressCapability(textReceiver: Bool, press: Bool,
                                 focusWritable: () throws -> Bool) rethrows -> NativePressCapability? {
    if try textReceiver && focusWritable() { return .focus }
    return press ? .action : nil
}

private enum WindowClassification: String {
    case supported, excluded = "excluded_scope"
    case pidUnproven = "ax_pid_unproven", roleUnproven = "ax_role_unproven", subroleUnproven = "ax_subrole_unproven"
}

// Closures preserve the existing short-circuit AX reads and allow pure negative
// controls. Missing/malformed metadata differs from an explicitly unsupported role.
private func classifyWindow(actualPID: Int32, expectedPID: Int32,
                            role: () throws -> String?, subrole: () throws -> String?,
                            identifier: () throws -> String?,
                            excluded: (String) -> Void = { _ in }) throws -> WindowClassification {
    guard actualPID == expectedPID else { return .pidUnproven }
    guard let role = try role(), !role.isEmpty else { return .roleUnproven }
    if role == kAXSheetRole { return .supported }
    guard role == kAXWindowRole else { excluded("excluded_non_window_role"); return .excluded }
    guard let subrole = try subrole(), !subrole.isEmpty else { return .subroleUnproven }
    guard [kAXStandardWindowSubrole, kAXDialogSubrole, kAXSystemDialogSubrole, kAXFloatingWindowSubrole,
           kAXUnknownSubrole].contains(subrole) else { excluded("excluded_non_standard_subrole"); return .excluded }
    _ = identifier // Identifiers name a surface; they do not make a chooser unsafe.
    return .supported
}

private func windowClassification(_ element: AXUIElement, pid: Int32, deadline: Deadline,
                                  excluded: (String) -> Void = { _ in }) throws -> WindowClassification {
    try classifyWindow(actualPID: axPID(element, deadline), expectedPID: pid,
                       role: { try axAttribute(element, kAXRoleAttribute, deadline) as? String },
                       subrole: { try axAttribute(element, kAXSubroleAttribute, deadline) as? String },
                       identifier: { try axAttribute(element, kAXIdentifierAttribute, deadline) as? String }, excluded: excluded)
}

private func ordinaryWindow(_ element: AXUIElement, pid: Int32, deadline: Deadline) throws -> Bool {
    try windowClassification(element, pid: pid, deadline: deadline) == .supported
}

private func requireNonModalWindow(_ element: AXUIElement, _ deadline: Deadline) throws {
    // AXModal is required for every AXWindow by AXAttributeConstants.h. Missing
    // or malformed state is not evidence that an underlying control is usable.
    guard let value = try axAttribute(element, kAXModalAttribute, deadline),
          CFGetTypeID(value) == CFBooleanGetTypeID(), let modal = value as? Bool else {
        throw failure("modal_state_unproven", "A window does not expose a Boolean AXModal state")
    }
    if modal { throw failure("unsupported_modal", "A modal blocks the selected window. Inspect the current app.look() view before choosing input for the related modal.") }
}

private func rejectModalSurface(_ element: AXUIElement, _ context: RequestContext) throws {
    try context.admitModalVisit()
    let deadline = context.deadline
    guard let role = try axAttribute(element, kAXRoleAttribute, deadline) as? String else {
        throw failure("modal_state_unproven", "An AX inventory element has no readable role")
    }
    if role == kAXSheetRole {
        throw failure("unsupported_modal", "An attached sheet blocks the selected window. Inspect the current app.look() view before choosing input for the related modal.")
    }
    if role == kAXWindowRole { try requireNonModalWindow(element, deadline) }
}

private enum FocusValidationPhase: String {
    case validation, preRaise = "pre_raise", postRaise = "post_raise"
}
private enum ModalReadScope: String {
    case appWindow = "app_window", appChild = "app_child"
    case targetRoot = "target_root", targetChild = "target_child"
}

private func modalReadFailure(_ original: NativeFailure, phase: FocusValidationPhase,
                              scope: ModalReadScope, expired: Bool = false,
                              refreshError: String? = nil) -> NativeFailure {
    var details = original.details ?? [:]
    details["validation_phase"] = phase.rawValue
    details["validation_scope"] = scope.rawValue
    if let refreshError { details["inventory_refresh_error"] = refreshError }
    var trace: [String: Any] = ["operation":"modal_validation", "phase":phase.rawValue,
        "scope":scope.rawValue, "code":original.code, "snapshot_expired":expired]
    if let attribute = original.attributeFailure {
        trace["attribute"] = attribute.name; trace["ax_error"] = attribute.error.rawValue
    }
    traceSemanticFailure(trace)
    return failure(original.code, original.message + " [" + phase.rawValue + "/" + scope.rawValue + "]",
                   details: details, attributeFailure: original.attributeFailure,
                   focusAbsence: original.focusAbsence, modalSnapshotExpired: expired)
}

// The pure policy seam cannot skip an unreadable element. It either preserves
// its error or marks the entire read snapshot expired for the existing focus
// poll to restart. No focus or input function is reachable from this helper.
private func readModalSnapshot<T>(phase: FocusValidationPhase, scope: ModalReadScope,
                                  isTarget: Bool, read: () throws -> T,
                                  checkTarget: () throws -> Void = {},
                                  parentContains: () throws -> Bool = { true }) throws -> T {
    do { return try read() }
    catch let original as NativeFailure {
        // A nested target-child error already has the most specific provenance.
        if original.details?["validation_scope"] != nil { throw original }
        guard phase == .postRaise, scope != .targetRoot, !isTarget,
              original.code == "ax_unavailable", original.attributeFailure?.error == .invalidUIElement else {
            throw modalReadFailure(original, phase: phase, scope: scope)
        }
        // Target validation is never downgraded to an auxiliary snapshot
        // error, even when its native failure has another AX status.
        try checkTarget()
        let contains: Bool
        do {
            contains = try parentContains()
        } catch let refresh as NativeFailure {
            // A deadline or actual target loss is stronger evidence than a
            // stale auxiliary object. An unreadable/incomplete parent is not.
            if ["deadline_exceeded", "native_stopping", "app_changed", "app_closed",
                "target_changed", "stale_window", "stale_observation"].contains(refresh.code) {
                throw modalReadFailure(refresh, phase: phase, scope: scope)
            }
            throw modalReadFailure(original, phase: phase, scope: scope, refreshError: refresh.code)
        }
        try checkTarget()
        throw modalReadFailure(original, phase: phase, scope: scope, expired: !contains)
    }
}

private struct FocusModalContext {
    let phase: FocusValidationPhase
    let originalTarget: AXUIElement?
    let checkTarget: () throws -> Void

    func inspect(_ element: AXUIElement, scope: ModalReadScope, context: RequestContext,
                 parentContains: () throws -> Bool) throws {
        // A missing retained target never grants non-target recovery.
        let knownTarget = originalTarget.map { CFEqual($0, element) }
        let isTarget = knownTarget ?? true
        try readModalSnapshot(phase: phase, scope: knownTarget == true ? .targetRoot : scope, isTarget: isTarget, read: {
            try rejectModalSurface(element, context)
        }, checkTarget: checkTarget, parentContains: parentContains)
    }
}

private func completeModalChildren(_ parent: AXUIElement, _ context: RequestContext) throws -> [AXUIElement] {
    // A single copied array proves absence without combining different child
    // page snapshots. Missing attributes, malformed arrays and a truncated
    // prefix are all insufficient; leave the original typed error intact.
    let children = try axList(parent, kAXChildrenAttribute, limit: 4_097, context.deadline, required: true)
    guard children.count <= 4_096 else {
        throw failure("modal_state_unproven", "Modal child inventory exceeds the supported limit")
    }
    return children
}

private func requireWindowWithoutSheet(_ element: AXUIElement, _ context: RequestContext,
                                      modal: FocusModalContext) throws {
    try readModalSnapshot(phase: modal.phase, scope: .targetRoot, isTarget: true, read: {
        try context.admitModalVisit()
        let deadline = context.deadline
        // A modal surface may itself be operated. Only its attached child modal
        // blocks this target; an unrelated sibling's sheet does not.
        // Some providers expose AXSheets, but it is not a public SDK constant.
        // Its absence is inconclusive: the standard AXChildren check is mandatory.
        if let sheets = try axAttribute(element, "AXSheets", deadline) {
            guard CFGetTypeID(sheets) == CFArrayGetTypeID() else {
                throw failure("modal_state_unproven", "AXSheets is not an array")
            }
            if CFArrayGetCount((sheets as! CFArray)) > 0 {
                throw failure("unsupported_modal", "An attached sheet blocks the selected window. Inspect the current app.look() view before choosing input for the related modal.")
            }
        }
        try inspectModalChildren(element, context: context) { child in
            try modal.inspect(child, scope: .targetChild, context: context) {
                try completeModalChildren(element, context).contains { CFEqual($0, child) }
            }
        }
    })
}

// Ported from CUA 0.38.0 exact_target's bounded sheet/parent traversal. Keep
// native AX objects: a title, matching rectangle or PID is not ancestry.
private func boundedAncestor<Element>(_ element: Element, is ancestor: Element, limit: Int = 40,
                                      equal: (Element, Element) -> Bool,
                                      parent: (Element) throws -> Element?) rethrows -> Bool {
    var current = element
    var visited: [Element] = []
    for _ in 0..<limit {
        if equal(current, ancestor) { return true }
        if visited.contains(where: { equal($0, current) }) { return false }
        visited.append(current)
        guard let next = try parent(current) else { return false }
        current = next
    }
    return false
}

private func axAncestor(_ element: AXUIElement, is ancestor: AXUIElement,
                        _ deadline: Deadline, limit: Int = 40) throws -> Bool {
    try boundedAncestor(element, is: ancestor, limit: limit, equal: CFEqual) {
        axElement(try axAttribute($0, kAXParentAttribute, deadline))
    }
}

private func retryableAXBusyFailure(_ error: NativeFailure) -> Bool {
    error.code == "ax_unavailable" && error.attributeFailure?.error == .cannotComplete
}

// Typed AX busy replies can restart a complete read-only inventory or ownership proof.
// A partial array is never resumed or merged. Cancellation, identity and the absolute caller deadline remain final.
private func retryCompleteAXRead<Value>(original: NativeFailure,
    remaining: () -> TimeInterval, check: () throws -> Void, read: () throws -> Value,
    wait: (TimeInterval) -> Void) throws -> Value {
    var latest = original
    while remaining() > 0 {
        try check()
        wait(min(0.02, max(0, remaining())))
        try check()
        guard remaining() > 0 else { break }
        do {
            let snapshot = try read()
            try check()
            if remaining() > 0 { return snapshot }
            break
        } catch let error as NativeFailure {
            if error.code == "deadline_exceeded", remaining() <= 0 { break }
            guard retryableAXBusyFailure(error) else { throw error }
            latest = error
        }
    }
    try check()
    throw latest
}

// Focus can become AX-busy again after a successful activation poll. Restart
// the complete read-only proof, never activation, payload, or a partial result.
private func readFocusSnapshot<Value>(remaining: () -> TimeInterval,
    check: () throws -> Void, read: () throws -> Value,
    wait: (TimeInterval) -> Void) throws -> Value {
    try check()
    do {
        let value = try read()
        try check()
        return value
    } catch let original as NativeFailure where retryableAXBusyFailure(original) {
        return try retryCompleteAXRead(original: original, remaining: remaining,
            check: check, read: read, wait: wait)
    }
}

private func readInventorySnapshot<Value>(_ app: NativeApp, _ context: RequestContext,
                                          read: (RequestContext) throws -> Value) throws -> Value {
    func check() throws {
        guard !dtwInputStopping() else { throw failure("native_stopping", "Window discovery was cancelled") }
        try context.deadline.check()
        try context.verify(app)
    }
    try check()
    do {
        let snapshot = try read(context)
        try check()
        return snapshot
    } catch let original as NativeFailure where retryableAXBusyFailure(original) {
        let deadline = context.deadline.limited(to: ProcessInfo.processInfo.systemUptime + 0.75)
        return try retryCompleteAXRead(original: original, remaining: {
            deadline.uptime - ProcessInfo.processInfo.systemUptime
        }, check: check, read: {
            try read(RequestContext(deadline: deadline))
        }, wait: { CFRunLoopRunInMode(.defaultMode, $0, false) })
    }
}

private func semanticWindowRoots(_ application: AXUIElement, _ deadline: Deadline,
                                 requestedID: CGWindowID? = nil) throws -> [AXUIElement] {
    var roots = try axList(application, kAXWindowsAttribute, limit: 129, deadline, required: true)
    guard roots.count <= 128 else { throw failure("window_limit", "AX window inventory exceeds the supported limit") }
    if let requestedID {
        for root in roots {
            do { if try axWindowID(root, deadline) == requestedID { return roots } }
            catch let error as NativeFailure where error.code == "window_unproven" { continue }
        }
    }
    let appChildren = try axList(application, kAXChildrenAttribute, limit: 129, deadline)
    guard appChildren.count <= 128 else { throw failure("window_limit", "Application surface inventory exceeds the supported limit") }
    for child in appChildren where !roots.contains(where: { CFEqual($0, child) }) {
        if try axAttribute(child, kAXRoleAttribute, deadline) as? String == kAXSheetRole {
            roots.append(child)
        }
    }
    if let requestedID {
        for root in roots {
            do { if try axWindowID(root, deadline) == requestedID { return roots } }
            catch let error as NativeFailure where error.code == "window_unproven" { continue }
        }
    }
    var index = 0
    while index < roots.count {
        let root = roots[index]; index += 1
        let sheets = try axList(root, "AXSheets", limit: 129, deadline)
        let children = try axList(root, kAXChildrenAttribute, limit: 4_097, deadline)
        guard children.count <= 4_096 else { throw failure("modal_state_unproven", "Modal child inventory exceeds the supported limit") }
        for child in sheets + children {
            guard !roots.contains(where: { CFEqual($0, child) }),
                  try axAttribute(child, kAXRoleAttribute, deadline) as? String == kAXSheetRole,
                  try axAncestor(child, is: root, deadline) else { continue }
            roots.append(child)
            guard roots.count <= 128 else { throw failure("window_limit", "AX window and sheet inventory exceeds the supported limit") }
        }
    }
    return roots
}

// A focused modal can operate itself despite another direct application-modal
// sibling. Focused UI is corroboration, not a second stable identity: nil means
// absent, false means a readable contradiction, and native errors stay errors.
private func permitsActiveModalSibling(targetIsModal: () throws -> Bool,
    targetIsDirectAppChild: () throws -> Bool, exactFocusedRoot: () throws -> Bool,
    focusedUIWithinTarget: () throws -> Bool?) throws -> Bool {
    guard try targetIsModal(), try targetIsDirectAppChild(), try exactFocusedRoot() else { return false }
    return try focusedUIWithinTarget() != false
}

private func permitsOtherModal(descendant: Bool, applicationModal: () throws -> Bool,
                               activeModalTarget: () throws -> Bool) throws -> Bool {
    if descendant {
        throw failure("target_blocked_by_modal", "An attached modal blocks the selected window. Inspect the current app.look() view before choosing input for the related modal.")
    }
    guard try applicationModal() else { return false }
    guard try activeModalTarget() else {
        throw failure("target_blocked_by_modal", "An application modal blocks the selected window. Inspect the current app.look() view before choosing input for the related modal.")
    }
    return true
}

private func recheckActiveModalSibling(_ used: Bool, proof: () throws -> Bool) throws {
    if used, try !proof() {
        throw failure("focus_changed", "Focused modal changed during validation; observe the current dialog before continuing")
    }
}

private func activeModalTarget(_ target: AXUIElement, application: AXUIElement,
                               pid: Int32, windowID: CGWindowID, deadline: Deadline) throws -> Bool {
    try permitsActiveModalSibling(targetIsModal: {
        guard try axPID(target, deadline) == pid else { return false }
        let role = try axAttribute(target, kAXRoleAttribute, deadline) as? String
        if role == kAXSheetRole { return true }
        guard role == kAXWindowRole else { return false }
        guard let raw = try axAttribute(target, kAXModalAttribute, deadline),
              CFGetTypeID(raw) == CFBooleanGetTypeID(), let value = raw as? Bool else {
            throw failure("modal_state_unproven", "Target has no readable Boolean AXModal state")
        }
        return value
    }, targetIsDirectAppChild: {
        guard let raw = try axAttribute(target, kAXParentAttribute, deadline) else { return false }
        guard let parent = axElement(raw) else { throw failure("modal_state_unproven", "Target AXParent is not an element") }
        return try CFEqual(parent, application) && axPID(parent, deadline) == pid
            && axAttribute(parent, kAXRoleAttribute, deadline) as? String == kAXApplicationRole
    }, exactFocusedRoot: {
        guard let raw = try axAttribute(application, kAXFocusedWindowAttribute, deadline) else { return false }
        guard let focused = axElement(raw) else { throw failure("modal_state_unproven", "AXFocusedWindow is not an element") }
        return try CFEqual(focused, target) && axPID(focused, deadline) == pid
            && axWindowID(target, deadline) == windowID && axWindowID(focused, deadline) == windowID
    }, focusedUIWithinTarget: {
        guard let raw = try axAttribute(application, kAXFocusedUIElementAttribute, deadline) else { return nil }
        guard let focused = axElement(raw) else { throw failure("modal_state_unproven", "AXFocusedUIElement is not an element") }
        // Some providers assign a control its own CG ID. Only its real parent
        // chain proves it belongs to this modal; never compare control CG IDs.
        return try boundedAncestor(focused, is: target, equal: CFEqual) { current in
            guard try axPID(current, deadline) == pid else { return nil }
            return axElement(try axAttribute(current, kAXParentAttribute, deadline))
        }
    })
}

private func requireNoBlockingModal(_ target: AXUIElement, roots: [AXUIElement], windowID: CGWindowID,
                                    context: RequestContext, modal: FocusModalContext? = nil) throws {
    let pid = try axPID(target, context.deadline)
    let application = AXUIElementCreateApplication(pid)
    var ignoredSibling = false
    func activeTargetProof() throws -> Bool {
        try readModalSnapshot(phase: modal?.phase ?? .validation, scope: .targetRoot, isTarget: true, read: {
            try activeModalTarget(target, application: application, pid: pid, windowID: windowID, deadline: context.deadline)
        })
    }
    var candidates = roots
    for child in try completeModalChildren(application, context)
        where !candidates.contains(where: { CFEqual($0, child) }) { candidates.append(child) }
    for other in candidates where !CFEqual(other, target) {
        try readModalSnapshot(phase: modal?.phase ?? .validation, scope: .appWindow,
            isTarget: false, read: {
            // An ancestor modal owns this target; it does not block its own sheet.
            if try axAncestor(target, is: other, context.deadline) { return }
            let role = try axAttribute(other, kAXRoleAttribute, context.deadline) as? String
            let isSheet = role == kAXSheetRole
            let isModal: Bool
            if isSheet { isModal = true }
            else if role == kAXWindowRole {
                guard let value = try axAttribute(other, kAXModalAttribute, context.deadline),
                      CFGetTypeID(value) == CFBooleanGetTypeID(), let value = value as? Bool else {
                    throw failure("modal_state_unproven", "Another window has no readable AXModal state")
                }
                isModal = value
            } else { isModal = false }
            guard isModal else { return }
            // Only a proven active modal may disregard a direct same-app
            // sibling. Descendants are rejected before any focus exemption.
            var parent: AXUIElement?
            let ignored = try permitsOtherModal(descendant: axAncestor(other, is: target, context.deadline), applicationModal: {
                parent = axElement(try axAttribute(other, kAXParentAttribute, context.deadline))
                guard let parent else { return false }
                return try axAttribute(parent, kAXRoleAttribute, context.deadline) as? String == kAXApplicationRole
            }, activeModalTarget: {
                guard let parent else { return false }
                return try CFEqual(parent, application) && axPID(parent, context.deadline) == pid
                    && axPID(other, context.deadline) == pid && activeTargetProof()
            })
            ignoredSibling = ignoredSibling || ignored
        }, checkTarget: { try modal?.checkTarget() }, parentContains: {
            let fresh = try axList(application, kAXWindowsAttribute, limit: 129, context.deadline, required: true)
            guard fresh.count <= 128 else { throw failure("window_limit", "AX window inventory exceeds the supported limit") }
            return try fresh.contains(where: { CFEqual($0, other) })
                || completeModalChildren(application, context).contains(where: { CFEqual($0, other) })
        })
    }
    try recheckActiveModalSibling(ignoredSibling, proof: activeTargetProof)
}

private func inspectModalChildren(_ element: AXUIElement, context: RequestContext,
                                  inspect: (AXUIElement) throws -> Void) throws {
    let count = try axChildCount(element, context.deadline, required: true)
    guard count <= 4_096 else {
        throw failure("modal_state_unproven", "Modal child inventory exceeds the supported limit")
    }
    var index = 0
    var previous: AXUIElement?
    while index < count {
        guard try axChildCount(element, context.deadline, required: true) == count else {
            throw failure("modal_state_unproven", "Modal child inventory changed during validation")
        }
        let start = previous == nil ? index : index - 1
        var children = try axChildRange(element, index: start, count: min(16 + index - start, count - start), context.deadline)
        if let previous {
            guard CFEqual(children[0], previous) else {
                throw failure("modal_state_unproven", "Modal child inventory order changed during validation")
            }
            children.removeFirst()
        }
        guard !children.isEmpty else {
            throw failure("modal_state_unproven", "Modal child range became empty during validation")
        }
        for child in children { try inspect(child) }
        index += children.count
        previous = children.last
    }
    guard try axChildCount(element, context.deadline, required: true) == count else {
        throw failure("modal_state_unproven", "Modal child inventory changed before validation completed")
    }
}

private struct WindowSlot: Hashable {
    let app: NativeApp
    let id: CGWindowID
}

private struct RegisteredWindow {
    let target: NativeTarget
    let element: AXUIElement
}

private func currentWindowBindings<Key: Hashable, Binding>(
    _ bindings: [Key: Binding], windows: [WindowSlot: NativeTarget],
    target: (Binding) -> NativeTarget
) -> [Key: Binding] {
    bindings.filter {
        let retained = target($0.value)
        return windows[WindowSlot(app: retained.app, id: retained.nativeID)] == retained
    }
}

private enum ScopedWindowCondition: String { case dialog, unblocked, closed }

// Closed waits may outlive their original process. Only positive kernel death
// can replace a live identity check, never an unreadable or reused PID.
private func verifyWindowWaitProcess(expected: UInt64, stamp: UInt64?,
    gone: () -> Bool, verifyLive: () throws -> Void) throws {
    if let stamp {
        guard stamp == expected else { throw failure("app_changed", "Window wait process identity was reused") }
        do { try verifyLive() }
        catch let error as NativeFailure where error.code == "app_changed" {
            guard gone() else { throw error }
        }
    } else {
        guard gone() else { throw failure("app_changed", "Window wait process identity is unavailable") }
    }
}

// An exact absence check never depends on AX readiness, a title, app inventory
// coverage or onscreen state. A retained zero-sized/hidden surface is still open.
private func exactWindowPresent(_ rows: [[String: Any]], id: CGWindowID, owner: Int32) throws -> Bool {
    guard !rows.isEmpty else { return false }
    guard rows.count == 1, let foundID = rows[0][kCGWindowNumber as String] as? UInt32,
          foundID != 0, let foundOwner = rows[0][kCGWindowOwnerPID as String] as? Int32, foundOwner > 0 else {
        throw failure("window_inventory_unproven", "Exact window presence metadata is incomplete or duplicated")
    }
    guard foundID == id, foundOwner == owner else {
        throw failure("target_changed", "Exact window presence returned a different owner or surface")
    }
    return true
}

// WindowServer can publish a growing sheet at zero area before it is ready.
// That is a present-but-unready surface, not malformed metadata or closure.
private func readyModalSurface(_ rows: [[String: Any]], id: CGWindowID) throws -> CGRecord? {
    guard !rows.isEmpty else { return nil }
    guard rows.count == 1, let owner = rows[0][kCGWindowOwnerPID as String] as? Int32, owner > 0,
          rows[0][kCGWindowLayer as String] is Int,
          let dictionary = rows[0][kCGWindowBounds as String] as? NSDictionary,
          let bounds = CGRect(dictionaryRepresentation: dictionary),
          bounds.minX.isFinite, bounds.minY.isFinite, bounds.width.isFinite, bounds.height.isFinite,
          bounds.width >= 0, bounds.height >= 0 else {
        throw failure("window_unproven", "Dialog surface metadata is incomplete or malformed")
    }
    _ = try exactWindowPresent(rows, id: id, owner: owner)
    if bounds.width == 0 || bounds.height == 0 { return nil }
    let record = try selectedSurfaceRecord(rows, id: id)
    return record.onscreen ? record : nil
}

// The caller has already proved every candidate's relation to the anchor. A
// parent modal is not actionable while another candidate descends from it.
private func terminalModalRoots<Root>(_ roots: [Root], equal: (Root, Root) -> Bool,
                                     descendant: (Root, Root) throws -> Bool) rethrows -> [Root] {
    try roots.filter { root in
        try !roots.contains { other in try !equal(root, other) && descendant(other, root) }
    }
}

private func windowProbeFailureReason(_ error: NativeFailure,
                                      checkCaller: () throws -> Void) throws -> String? {
    // Typed AX busy may settle on a fresh read, but a true caller deadline,
    // cancellation or process-identity failure always remains authoritative.
    try checkCaller()
    return windowProbePending(error)
}

private func windowProbePending(_ error: NativeFailure) -> String? {
    if error.attributeFailure?.error == .cannotComplete,
       error.code == "ax_unavailable" || (error.code == "window_unproven" && error.attributeFailure?.name == "AXWindowID") {
        return "ax_busy"
    }
    switch error.code {
    case "target_blocked_by_modal", "unsupported_modal": return "blocked_by_modal"
    case "semantic_window_unavailable": return "semantic_window_unavailable"
    case "focus_changed": return "focus_changed"
    default: return nil
    }
}

private struct AssociatedRoot {
    let element: AXUIElement
    let insetSheet: Bool

    func matches(_ other: AssociatedRoot) -> Bool {
        insetSheet == other.insetSheet && CFEqual(element, other.element)
    }
}

private struct SurfaceAssociation {
    let ownerPID: Int32
    let ownerBirth: UInt64
    // Public AX may proxy a service-owned surface into its client application.
    // Retain both identities; never relabel the WindowServer owner as the app.
    let client: AssociatedRoot
    var root: AXUIElement { client.element }
}

private enum AssociationProofScope {
    case full, inventory, sceneScrollGuard

    func eligible(sameOwner: Bool, role: String?, insetSheet: Bool) -> Bool {
        // Ordinary same-process windows are already in the CG inventory.
        // Do not launch a pixel proof for a root we will discard.
        self != .inventory || !sameOwner || insetSheet || role == kAXMenuRole
    }

    func provePixels(_ prove: () throws -> Bool) throws -> Bool {
        guard !dtwPassiveReads else { return false }
        // The leased Scene brackets its resident semantic guard with its own
        // visibility/stack/full association proof. This branch proves only a
        // fresh AX relation; it cannot register or replace an association.
        if self == .sceneScrollGuard { return true }
        return try prove()
    }
}

private func retainedAssociationMatches<Root>(_ retained: Root, ownerBirth: UInt64,
    birth: () throws -> UInt64?, root: () throws -> Root?, equal: (Root, Root) -> Bool) throws -> Bool {
    guard try birth() == ownerBirth, let current = try root(), equal(retained, current),
          try birth() == ownerBirth else { return false }
    return true
}

// Resident workers may retain AX state, but must never initialize SCK. The
// Rust owner delegates this synchronous proof to a short-lived scene owner and
// retains its global scene lease through exit. No hook means no pixel proof.
private final class AssociatedSurfaceProver: @unchecked Sendable {
    typealias Prove = @convention(c) (UnsafePointer<CChar>) -> UnsafeMutablePointer<CChar>?
    typealias Release = @convention(c) (UnsafeMutablePointer<CChar>) -> Void
    private let lock = NSLock()
    private var callbacks: (Prove, Release)?

    func set(_ prove: Prove?, _ release: Release?) {
        lock.lock(); defer { lock.unlock() }
        callbacks = prove.flatMap { prove in release.map { (prove, $0) } }
    }

    func prove(_ request: [String: Any]) throws -> Bool {
        lock.lock(); let current = callbacks; lock.unlock()
        guard let (prove, release) = current else {
            throw failure("association_unavailable", "Short-lived scene proof owner is unavailable")
        }
        let data = try JSONSerialization.data(withJSONObject: request, options: [.sortedKeys])
        guard let result = String(decoding: data, as: UTF8.self).withCString({ prove($0) }) else {
            throw failure("association_unavailable", "Scene proof returned no result")
        }
        defer { release(result) }
        let resultData = Data(String(cString: result).utf8)
        guard resultData.count <= 1_048_576,
              let reply = (try? JSONSerialization.jsonObject(with: resultData)) as? [String: Any] else {
            throw failure("invalid_response", "Scene proof returned malformed evidence")
        }
        if let code = reply["error"] as? String {
            throw failure(code, reply["message"] as? String ?? "Scene proof failed",
                          details: reply["details"] as? [String: Any])
        }
        guard reply.count == 1, let proven = reply["proven"] as? NSNumber,
              CFGetTypeID(proven) == CFBooleanGetTypeID() else {
            throw failure("invalid_response", "Scene proof did not return an exact boolean result")
        }
        return proven.boolValue
    }
}
private let associatedSurfaceProver = AssociatedSurfaceProver()

@_cdecl("dtw_set_associated_surface_prover")
public func dtwSetAssociatedSurfaceProver(
    _ prove: (@convention(c) (UnsafePointer<CChar>) -> UnsafeMutablePointer<CChar>?)?,
    _ release: (@convention(c) (UnsafeMutablePointer<CChar>) -> Void)?) {
    associatedSurfaceProver.set(prove, release)
}

private struct AssociatedPointSnapshot {
    let app: NativeApp
    let ownerPID: Int32
    let ownerBirth: UInt64
    let id: CGWindowID
    let bounds: CGRect
    let point: CGPoint

    init(_ request: [String: Any]) throws {
        app = try NativeApp(request["app"])
        guard let owner = request["surface_owner"] as? [String: Any] else {
            throw failure("invalid_request", "Associated surface owner is missing")
        }
        let pid = try integer(owner["pid"], "surface_owner.pid")
        ownerBirth = try integer(owner["generation"], "surface_owner.generation")
        let window = try integer(request["window_id"], "window_id")
        guard pid > 0, pid <= UInt64(Int32.max), ownerBirth > 0,
              window > 0, window <= UInt64(CGWindowID.max),
              let rect = request["bounds"] as? [Double], rect.count == 4, rect.allSatisfy({ $0.isFinite }),
              rect[2] > 0, rect[3] > 0,
              let x = request["screen_x"] as? Double, let y = request["screen_y"] as? Double,
              x.isFinite, y.isFinite else {
            throw failure("invalid_request", "Associated point identity or geometry is invalid")
        }
        ownerPID = Int32(pid); id = CGWindowID(window)
        bounds = CGRect(x: rect[0], y: rect[1], width: rect[2], height: rect[3])
        point = CGPoint(x: x, y: y)
        guard bounds.contains(point) else { throw failure("invalid_point", "Associated point is outside the exact surface") }
    }

    func validate(checkApp: (NativeApp) throws -> Void, birth: (Int32) throws -> UInt64?,
                  read: (CGWindowID) throws -> [[String: Any]]) throws {
        try checkApp(app)
        guard try birth(ownerPID) == ownerBirth else { throw failure("target_changed", "Associated surface owner changed") }
        let current = try selectedSurfaceRecord(read(id), id: id)
        guard current.pid == ownerPID, current.bounds == bounds, current.onscreen,
              try birth(ownerPID) == ownerBirth else {
            throw failure("target_changed", "Associated surface identity or geometry changed")
        }
        try checkApp(app)
    }

    func validate(_ context: RequestContext) throws {
        try validate(checkApp: { app in
            guard !dtwInputStopping() else { throw failure("native_stopping", "Associated surface proof was cancelled") }
            try context.deadline.check()
            try context.verify(app)
        }, birth: { try context.startStamp($0) }, read: { try cgWindowRows(context.deadline, only: $0) })
    }
}

private func checkedAssociatedPoint(check: () throws -> Void, prove: () throws -> Bool) throws -> Bool {
    try check()
    let result = try prove()
    try check()
    return result
}

private func delegatedAssociatedPoint(_ point: CGPoint, surface: CGRecord, app: NativeApp,
                                      _ context: RequestContext) throws -> Bool {
    guard !dtwInputStopping() else { throw failure("native_stopping", "Associated surface proof was cancelled") }
    try context.deadline.check()
    guard let birth = try context.startStamp(surface.pid) else {
        throw failure("target_changed", "Associated surface owner identity is unavailable")
    }
    let remaining = context.deadline.uptime - ProcessInfo.processInfo.systemUptime
    guard remaining > 0 else { throw failure("deadline_exceeded", "Associated surface proof deadline elapsed") }
    let request: [String: Any] = ["operation": "prove_associated_surface", "app": app.json,
        "surface_owner": ["pid": surface.pid, "generation": birth], "window_id": surface.id,
        "bounds": surface.coordinates, "screen_x": Double(point.x), "screen_y": Double(point.y),
        "deadline_uptime": context.deadline.uptime,
        "deadline_unix_ms": UInt64((Date().timeIntervalSince1970 + remaining) * 1_000)]
    let snapshot = try AssociatedPointSnapshot(request)
    return try checkedAssociatedPoint(check: { try snapshot.validate(context) },
                                     prove: { try associatedSurfaceProver.prove(request) })
}

// Only Scene.swift's private operation invokes this local SCK path. Its Rust
// caller must already own the global scene lease until the helper exits.
func dtwReadAssociatedSurfaceProof(_ request: [String: Any]) -> [String: Any] {
    do {
        guard let until = request["deadline_uptime"] as? Double, until.isFinite, until > 0 else {
            throw failure("invalid_request", "Associated surface proof has no monotonic deadline")
        }
        let context = RequestContext(deadline: try Deadline(request).limited(to: until))
        let snapshot = try AssociatedPointSnapshot(request)
        let proven = try checkedAssociatedPoint(check: { try snapshot.validate(context) }, prove: {
            dtwProveAssociatedSurfacePoint(snapshot.point, id: snapshot.id, pid: snapshot.ownerPID,
                                          bounds: snapshot.bounds, deadline: context.deadline.uptime)
        })
        return ["proven": proven]
    } catch let error as NativeFailure { return error.json }
    catch { return failure("native_error", String(describing: error)).json }
}

func associatedGeometry(_ ax: CGRect, _ surface: CGRect) -> Bool {
    abs(ax.minX - surface.minX) <= 2 && abs(ax.minY - surface.minY) <= 2 &&
        abs(ax.width - surface.width) <= 2 && abs(ax.height - surface.height) <= 2
}

private func insetSheetGeometry(_ sheet: CGRect, backing: CGRect) -> Bool {
    !sheet.isEmpty && backing.contains(sheet) && backing != sheet
        && abs(sheet.midX - backing.midX) <= 2 && abs(sheet.midY - backing.midY) <= 2
}

private func focusedInsetSheet(_ surface: CGRecord, app: NativeApp, _ deadline: Deadline) throws
    -> (element: AXUIElement, bounds: CGRect)? {
    guard surface.pid == app.pid, surface.onscreen,
          let sheet = axElement(try axAttribute(AXUIElementCreateApplication(app.pid), kAXFocusedWindowAttribute, deadline)),
          try axPID(sheet, deadline) == app.pid,
          try axAttribute(sheet, kAXRoleAttribute, deadline) as? String == kAXSheetRole,
          let rect = try axRect(sheet, deadline), insetSheetGeometry(rect, backing: surface.bounds) else { return nil }
    return (sheet, rect)
}

// A focused attached sheet can have an AX window number with no WindowServer
// row. Its visible same-process backing may include padding around the content.
// This finds a candidate. The caller must still prove the live hit and pixel.
private func attachedSheetForBacking(_ surface: CGRecord, app: NativeApp,
                                     _ context: RequestContext) throws -> AXUIElement? {
    let deadline = context.deadline
    guard let (sheet, rect) = try focusedInsetSheet(surface, app: app, deadline),
          let parent = axElement(try axAttribute(sheet, kAXParentAttribute, deadline)),
          try axPID(parent, deadline) == app.pid,
          try axAttribute(parent, kAXRoleAttribute, deadline) as? String == kAXWindowRole else { return nil }
    let parentID = try axWindowID(parent, deadline)
    let sheetID = try axWindowID(sheet, deadline)
    guard parentID != surface.id, sheetID != surface.id, parentID != sheetID,
          try cgWindowRows(deadline, only: sheetID).isEmpty,
          let parentCG = try readyModalSurface(cgWindowRows(deadline, only: parentID), id: parentID),
          parentCG.pid == app.pid, parentCG.bounds.contains(rect),
          try completeModalChildren(parent, context).contains(where: { CFEqual($0, sheet) }) else { return nil }
    return sheet
}

// Optional discovery has not established a logical-app relation at this point.
// A hit naming our app is not yet a complete surface ownership proof. Typed
// AX availability failures omit that unproven surface with partial coverage.
// Known-surface validation calls associatedClientRoot directly and stays strict.
private func unprovenAssociationProbe<Value>(check: () throws -> Void,
                                            read: () throws -> Value?) throws -> (Value?, Int32?) {
    do { return (try read(), nil) }
    catch let error as NativeFailure where ["association_unavailable", "ax_unavailable"].contains(error.code) {
        guard let axError = error.attributeFailure?.error,
              [AXError.failure, .cannotComplete, .invalidUIElement].contains(axError) else { throw error }
        // This optional proof has not authorized a surface. Losing its hit or
        // ancestors cannot invalidate independently proven WindowServer rows.
        // Retained-surface/input validation never uses this discovery wrapper.
        try check()
        return (nil, axError.rawValue)
    }
}

// Port of legacy DTW 79a097b app_view::discover/hit, tightened with exact
// WindowServer owner, kernel birth and retained AX object revalidation. Geometry
// is only one conjunction: a visible public AX hit must independently name the
// logical client. An unrelated same-title/service-name window grants nothing.
private func associatedClientRoot(_ surface: CGRecord, app: NativeApp,
                                   _ context: RequestContext,
                                   proofScope: AssociationProofScope = .full) throws -> AssociatedRoot? {
    guard !dtwPassiveReads, dtwAccessibilityGranted(request: true), surface.onscreen else { return nil }
    let points = [CGPoint(x: surface.bounds.midX, y: surface.bounds.midY),
                  CGPoint(x: surface.bounds.minX + min(12, surface.bounds.width / 3),
                          y: surface.bounds.minY + min(12, surface.bounds.height / 3)),
                  CGPoint(x: surface.bounds.maxX - min(12, surface.bounds.width / 3),
                          y: surface.bounds.maxY - min(12, surface.bounds.height / 3))]
    for point in points {
        let system = AXUIElementCreateSystemWide()
        try context.deadline.prepare(system)
        var hit: AXUIElement?
        let result = AXUIElementCopyElementAtPosition(system, Float(point.x), Float(point.y), &hit)
        try context.deadline.check()
        if [AXError.failure, .cannotComplete, .invalidUIElement].contains(result) {
            throw failure("association_unavailable", "Public AX surface attribution failed: \(result.rawValue)",
                          attributeFailure: AXAttributeFailure(name: "AXElementAtPosition", error: result))
        }
        guard result == .success, let hit, try axPID(hit, context.deadline) == app.pid else { continue }
        var cursor = hit
        for _ in 0..<40 {
            guard try axPID(cursor, context.deadline) == app.pid else { break }
            let role = try axAttribute(cursor, kAXRoleAttribute, context.deadline) as? String
            if [kAXWindowRole, kAXSheetRole, kAXMenuRole].contains(role ?? "") {
                guard let rect = try axRect(cursor, context.deadline) else { break }
                let insetSheet = role == kAXSheetRole && surface.pid == app.pid
                    && insetSheetGeometry(rect, backing: surface.bounds)
                guard proofScope.eligible(sameOwner: surface.pid == app.pid, role: role, insetSheet: insetSheet)
                    else { break }
                let matches: Bool
                if insetSheet {
                    matches = try rect.contains(point) && attachedSheetForBacking(surface, app: app, context)
                        .map { CFEqual($0, cursor) } == true
                } else {
                    matches = associatedGeometry(rect, surface.bounds)
                }
                if matches, try proofScope.provePixels({ try delegatedAssociatedPoint(point, surface: surface, app: app, context) }) {
                    try context.verify(app)
                    return AssociatedRoot(element: cursor, insetSheet: insetSheet)
                }
                break
            }
            if role == kAXApplicationRole || role == kAXMenuBarRole { break }
            guard let parent = axElement(try axAttribute(cursor, kAXParentAttribute, context.deadline)) else { break }
            cursor = parent
        }
    }
    return nil
}

private struct CandidateWindow {
    let cg: CGRecord
    let element: AXUIElement
    let title: String
}

// Roles have a small platform-independent vocabulary. The legacy display label
// retains native text where no normalized role is available.
private func semanticRole(_ role: String, subrole: String? = nil) -> String {
    if [kAXButtonRole, kAXRadioButtonRole].contains(role),
       subrole == NSAccessibility.Subrole.tabButtonSubrole.rawValue { return "tab" }
    switch role {
    case kAXButtonRole: return "button"
    case kAXCheckBoxRole: return "checkbox"
    case kAXSliderRole: return "slider"
    case kAXRadioButtonRole: return "radio_button"
    case kAXTextFieldRole: return "text_field"
    case kAXTextAreaRole: return "text_area"
    case kAXStaticTextRole: return "static_text"
    case kAXWindowRole: return "window"
    case kAXGroupRole: return "group"
    case kAXScrollAreaRole: return "scroll_area"
    case kAXImageRole: return "image"
    case kAXToolbarRole: return "toolbar"
    case NSAccessibility.Role.link.rawValue: return "link"
    case kAXTableRole: return "table"
    case kAXRowRole: return "row"
    case kAXCellRole: return "cell"
    case kAXListRole: return "list"
    case kAXTabGroupRole: return "tab_group"
    case kAXPopUpButtonRole: return "pop_up_button"
    case kAXMenuItemRole, kAXMenuBarItemRole: return "menu_item"
    case kAXMenuBarRole: return "menu_bar"
    case kAXMenuRole: return "menu"
    case kAXHeadingRole: return "heading"
    default: return "unknown"
    }
}

// The public preview and selector use the same fields. Native attribute reads
// can additionally match within their existing bounded search prefix.
private struct SemanticTextFields {
    let label: String
    let name: String?
    let value: String?

    init(role: String, title: String?, value: String?, description: String?, subrole: String? = nil) {
        // Standard window controls often publish no title or description. Use
        // their native identity, never button position/order, to name them.
        let chromeName: String?
        switch (role, subrole) {
        case (kAXButtonRole, "AXCloseButton"?): chromeName = "Close window"
        case (kAXButtonRole, "AXMinimizeButton"?): chromeName = "Minimize window"
        case (kAXButtonRole, "AXZoomButton"?): chromeName = "Zoom window"
        case (kAXButtonRole, "AXFullScreenButton"?): chromeName = "Full screen window"
        default: chromeName = nil
        }
        let labels = [title, value, description].compactMap { $0 }.filter { !$0.isEmpty }
        label = labels.isEmpty ? chromeName ?? String(String.UnicodeScalarView(role.unicodeScalars.prefix(256))) : labels.joined(separator: " | ")
        name = title?.isEmpty == false ? title : description?.isEmpty == false ? description : chromeName ?? description
        self.value = value
    }

    func matches(_ needle: String?) -> Bool {
        guard let needle else { return true }
        return [label, name, value].compactMap { $0 }.contains { semanticTextContains($0, needle: needle) }
    }
}

private func requireRetainedSemanticName(_ observed: String?, current: String?, unavailable: Bool) throws {
    let unchanged = observed.map { name in current?.utf8.elementsEqual(name.utf8) == true } ?? (current == nil)
    guard !unavailable && unchanged else {
        throw failure("target_changed", "The native accessible name changed or is unreadable before input")
    }
}

private func semanticTextContains(_ text: String, needle: String) -> Bool {
    let source = text as NSString
    return source.range(of: needle, options: [.caseInsensitive, .diacriticInsensitive],
                        range: NSRange(location: 0, length: min(source.length, 4_096))).location != NSNotFound
}

// Matching has its own observation-wide UTF-16 budget; published fields remain
// 256-scalar previews. A proven node match needs no further field searches.
private struct NativeTextSearchBudget {
    var remaining = 1_048_576

    mutating func search(_ text: String, needle: String) -> (matched: Bool, unsearched: Bool) {
        let source = text as NSString
        let length = min(source.length, remaining)
        remaining -= length
        let matched = source.range(of: needle, options: [.caseInsensitive, .diacriticInsensitive],
                                   range: NSRange(location: 0, length: length)).location != NSNotFound
        return (matched, length < source.length)
    }
}

private struct NativeNodeTextMatch {
    var matched: Bool
    private var unsearchedText = false
    var incomplete: Bool { !matched && unsearchedText }

    init(matched: Bool) {
        self.matched = matched
    }

    mutating func includePreview(_ fields: SemanticTextFields, needle: String?) {
        matched = matched || fields.matches(needle)
    }

    mutating func inspect(_ text: String, needle: String, budget: inout NativeTextSearchBudget) {
        guard !matched else { return }
        let result = budget.search(text, needle: needle)
        matched = result.matched
        unsearchedText = unsearchedText || result.unsearched
    }
}

private func finitePositiveRect(_ rect: CGRect) -> Bool {
    [rect.minX, rect.minY, rect.width, rect.height].allSatisfy(\.isFinite) && rect.width > 0 && rect.height > 0
}

// A region is a visible native-geometry scope, clipped by proven AXScrollArea
// viewports. Other containers do not promise clipping; never prune their trees.
private func regionExcludesScrollContents(role: String, bounds: CGRect?, region: CGRect) -> Bool {
    guard role == kAXScrollAreaRole, let bounds,
          finitePositiveRect(bounds), finitePositiveRect(region) else { return false }
    return !bounds.intersects(region)
}

private func visibleRegionIntersection(element: CGRect, region: CGRect, viewports: [CGRect]) -> CGRect? {
    guard finitePositiveRect(element), finitePositiveRect(region), viewports.allSatisfy(finitePositiveRect) else { return nil }
    var visible = element.intersection(region)
    for viewport in viewports { visible = visible.intersection(viewport) }
    return visible.isNull || visible.isEmpty ? nil : visible
}

private struct RegionElementProof<Element> {
    let region: CGRect
    let window: CGRect
    let element: CGRect
    let viewports: [(Element, CGRect)]
    func matches(_ live: Self, equal: (Element, Element) -> Bool) -> Bool {
        region == live.region && window == live.window && element == live.element &&
        viewports.count == live.viewports.count && zip(viewports, live.viewports).allSatisfy {
            equal($0.0.0, $0.1.0) && $0.0.1 == $0.1.1
        }
    }
}

// A derived query keeps the original window object even when readiness
// refreshes the window cache. Reparenting a retained child cannot rebind its ref.
private struct RetainedSubtree<Element, Root> {
    let element: Element
    let root: Root
    func checkedElement(in current: Root, equal: (Root, Root) -> Bool) throws -> Element {
        guard equal(root, current) else {
            throw failure("stale_observation", "Original AX root changed before subtree discovery; observe again")
        }
        return element
    }
}

// A locator's named row is a retained object, never a label looked up a second
// time during dispatch. AXChildren established reachability during discovery.
// Independently require AXParent to lead through that exact row to this root.
private func locatorLineage<Element>(_ child: Element, container: Element?, root: Element,
                                     equal: (Element, Element) -> Bool,
                                     parent: (Element) throws -> Element?) rethrows -> Bool {
    if let container, equal(child, container) { return false }
    var inside = container == nil
    let rooted = try boundedAncestor(child, is: root, equal: equal) { current in
        let next = try parent(current)
        if let container, let next, equal(next, container) { inside = true }
        return next
    }
    return rooted && inside
}

private func locatorTitleMatches(_ registered: String, surface: String?, accessible: String?) -> Bool {
    !registered.isEmpty && registered.unicodeScalars.count <= 256 &&
    surface?.utf8.elementsEqual(registered.utf8) == true &&
    accessible?.utf8.elementsEqual(registered.utf8) == true
}

// A matching surface title is insufficient when a tab or document is
// replaced in place. Keep AXDocument private to the worker, never in a
// public element, receipt, failure message or trace.
private func locatorDocument(_ raw: Any?) throws -> Data? {
    guard let raw else { return nil }
    guard let value = raw as? String, value.utf8.count <= 8192 else {
        throw failure("selector_unproven", "The document identifier could not be proven")
    }
    return Data(value.utf8)
}

private struct LocatorWindow<Root> {
    let root: Root
    let title: String
    let document: Data?

    func requireSame(root current: Root, title observed: String, document now: Data?,
                     equal: (Root, Root) -> Bool) throws {
        guard equal(root, current), title.utf8.elementsEqual(observed.utf8), document == now else {
            throw failure("scope_changed", "The original window or document changed")
        }
    }
}

private struct NativeLocatorScope {
    let window: LocatorWindow<AXUIElement>?
    let container: NativeElement?

    // An explicit timeout alone uses ordinary window discovery. At action
    // admission it still needs the original AX root, control and exact name,
    // even for timeout zero (no admission timestamp).
    static func forInput(_ request: [String: Any], retained: Self?) -> Self? {
        if let retained { return retained }
        guard request["_locator_input"] as? Bool == true else { return nil }
        return Self(window: nil, container: nil)
    }

    func proveChild(nameIncomplete: Bool, lineage: () throws -> Void, identity: () throws -> Void) throws {
        guard !nameIncomplete else {
            throw failure("selector_unproven", "The scoped control name is incomplete")
        }
        try lineage()
        try identity()
    }
}

private func requireSetterReadback(_ requested: String, actual: String, scope: NativeLocatorScope?,
                                   sameRoot: @autoclosure () -> Bool, proveControl: () throws -> Void) throws {
    if scope != nil {
        guard sameRoot() else { throw failure("scope_changed", "The original AX root changed after setValue") }
        try proveControl()
    }
    // Swift string equality preserves legacy canonical equivalence. A
    // locator's value must also satisfy the exact comparison in waitFor.
    guard scope == nil ? actual == requested : actual.utf8.elementsEqual(requested.utf8) else {
        throw failure("value_mismatch", "The native setter accepted the value but the same control reported a different value; inspect before another action")
    }
}

// The absence walk may span many pages. Its read-only validations allow
// sheets, so ask for fresh input admission after the walk, before AXPress.
private func locatorPressWindow<Window>(_ window: Window, verify: Bool,
                                        proveAbsence: () throws -> Void,
                                        validateForInput: () throws -> Window) throws -> Window {
    guard verify else { return window }
    try proveAbsence()
    return try validateForInput()
}

private enum NativePressCapability {
    case action, focus
    case selection(AXUIElement)

    var directlyPressable: Bool {
        if case .action = self { return true }
        return false
    }
}

private struct NativeElement {
    let id: UInt64
    let identity: UInt64
    let element: AXUIElement
    let label: String
    let role: String
    let name: String?
    let nameIncomplete: Bool
    let value: String?
    let valueTruncated: Bool
    let enabled: Bool?
    let pressCapability: NativePressCapability?
    var canPress: Bool { pressCapability != nil }
    let canSetValue: Bool
    let menuActions: [String]
    let regionProof: RegionElementProof<AXUIElement>?

    var json: [String: Any] {
        var row: [String: Any] = ["id": id, "identity": "ax:\(identity)", "rebind_identity": "ax:\(identity)", "label": label, "role": role,
         "name": name as Any? ?? NSNull(), "value": value as Any? ?? NSNull(),
         "enabled": enabled as Any? ?? NSNull(), "actions": (canPress ? ["press"] : []) + (canSetValue ? ["setValue"] : []) + menuActions, "can_press": canPress]
        // Missing AXEnabled does not disable text focus. pressable() admitted
        // this case only with owned text role and writable AXFocused proof.
        if canPress && enabled == nil { row["native_text_focus"] = true }
        if nameIncomplete { row["name_incomplete"] = true }
        if valueTruncated { row["value_truncated"] = true }
        return row
    }
}

// Geometry is sampled before the action and checked once before its first
// wheel. It proves the retained object's location, not unchanged content pixels.
struct ScrollAnchorGeometry {
    let element: CGRect
    let window: CGRect
    let point: CGPoint
    init(element: CGRect, window: CGRect, clipping: [CGRect] = []) throws {
        let values = [element.minX, element.minY, element.width, element.height,
                      window.minX, window.minY, window.width, window.height]
        guard values.allSatisfy(\.isFinite), element.width > 0, element.height > 0,
              window.width > 0, window.height > 0 else { throw failure("element_not_visible", "Scroll anchor has no finite visible geometry") }
        guard let visible = visibleRegionIntersection(element: element, region: window, viewports: clipping) else {
            throw failure("element_not_visible", "Scroll anchor is outside its window or proven region viewport")
        }
        self.element = element; self.window = window
        point = CGPoint(x: visible.midX, y: visible.midY)
    }
    func matches(element: CGRect, window: CGRect, point: CGPoint) -> Bool {
        self.element == element && self.window == window && self.point == point
    }
}
private func scrollRect(_ value: Any?, _ name: String) throws -> CGRect {
    guard let values = value as? [Double], values.count == 4,
          values.allSatisfy(\.isFinite), values[2] > 0, values[3] > 0 else {
        throw failure("invalid_request", "Invalid \(name) scroll geometry")
    }
    return CGRect(x: values[0], y: values[1], width: values[2], height: values[3])
}
func fixedScrollPoint(_ request: [String: Any], current: CGRect) throws -> CGPoint {
    guard request["bounds"] != nil else { return CGPoint(x: current.midX, y: current.midY) }
    guard try scrollRect(request["bounds"], "window") == current else {
        throw failure("stale_observation", "Scroll anchor window geometry changed; observe again")
    }
    guard let x = request["screen_x"] as? Double, let y = request["screen_y"] as? Double,
          x.isFinite, y.isFinite, x >= current.minX, y >= current.minY,
          x < current.maxX, y < current.maxY else { throw failure("invalid_point", "Bound scroll point is outside its window") }
    return CGPoint(x: x, y: y)
}
private func executionScopeCheck() -> UnsafeMutablePointer<CChar>? { dtw_execution_scope_check() }
private func executionScopeFree(_ value: UnsafeMutablePointer<CChar>) { dtw_execution_scope_free(value) }
private func executionScopeActive() -> Bool { dtw_execution_scope_active() }
private func admitExecutionScope() throws {
    guard let response = executionScopeCheck() else { return }
    defer { executionScopeFree(response) }
    guard let data = String(cString: response).data(using: .utf8),
          let value = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
          let code = value["error"] as? String, let message = value["message"] as? String else {
        throw failure("execution_scope_unavailable", "Execution foreground scope proof was unavailable")
    }
    throw failure(code, message)
}

private func scrollAnchorCheck() -> UnsafeMutablePointer<CChar>? { dtw_scroll_anchor_check() }
private func scrollAnchorFree(_ value: UnsafeMutablePointer<CChar>) { dtw_scroll_anchor_free(value) }
private func scrollAnchorPosted() { dtw_scroll_anchor_posted() }
private func admitScrollAnchor() throws {
    guard let response = scrollAnchorCheck() else { return }
    defer { scrollAnchorFree(response) }
    guard let data = String(cString: response).data(using: .utf8),
          let value = try JSONSerialization.jsonObject(with: data) as? [String: Any],
          let code = value["error"] as? String, let message = value["message"] as? String else {
        throw failure("scroll_anchor_unavailable", "Scroll anchor proof was unavailable")
    }
    throw failure(code, message)
}

private struct NativeObservation {
    let target: NativeTarget
    let root: AXUIElement
    let query: NativeQuery
    var discoveryRoot: AXUIElement? = nil
    var locatorScope: NativeLocatorScope? = nil
    var menuScope = false
    var textSnapshots: [UInt64: String] = [:]
    var textSearchBudget = NativeTextSearchBudget()
    var elements: [NativeElement] = []
    var pending: [DiscoveryFrame]
    var visited: [CFHashCode: [AXUIElement]] = [:]
    var visits = 0
    var edges = 0
    var buffered: NativeElement?
    var reason: String?

    mutating func note(_ value: String) { if reason == nil { reason = value } }
    mutating func enter(_ element: AXUIElement) -> Bool {
        let hash = CFHash(element)
        if visited[hash]?.contains(where: { CFEqual($0, element) }) == true { return false }
        visited[hash, default: []].append(element)
        visits += 1
        return true
    }
    mutating func deferVisit(_ element: AXUIElement) {
        let hash = CFHash(element)
        visited[hash]?.removeAll(where: { CFEqual($0, element) })
        if visited[hash]?.isEmpty == true { visited.removeValue(forKey: hash) }
        visits -= 1
    }
}

private func discoveryRole(_ raw: Any?, filtered: Bool, reason: inout String?) -> String {
    let role = raw as? String ?? ""
    // Missing AXRole can hide an additional match even on a non-leaf
    // or a deep page. Keep walking, but never certify uniqueness/absence.
    // AXUnknown is itself a reported role on AppKit wrapper nodes. Keep
    // traversing those wrappers and preserve the separate opaque-leaf test.
    if filtered, reason == nil, role.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
        reason = "unsupported_semantic_tree"
    }
    return role
}

private struct NativeQuery {
    let role: String?
    let text: String?
    let limit: Int
    let scope: [String: Any]

    // The Rust bridge sends an explicit default scope. Keep it equivalent to
    // the original omitted scope for bounded cold AX materialization reads.
    var isWindowScope: Bool { scope.isEmpty || ["window", "named_window"].contains(scope["kind"] as? String ?? "") }

    init(_ value: Any?) throws {
        if let value, !(value is [String: Any]) {
            throw failure("invalid_request", "Discovery query must be an object")
        }
        let object = value as? [String: Any] ?? [:]
        scope = object["scope"] as? [String: Any] ?? [:]
        if let kind = scope["kind"] as? String,
           !["window", "menu", "subtree", "region", "named_window", "descendants"].contains(kind) {
            throw failure("invalid_request", "Unknown discovery scope")
        }
        func optional(_ field: String) throws -> String? {
            guard let value = object[field], !(value is NSNull) else { return nil }
            guard let text = value as? String, !text.isEmpty,
                  text.unicodeScalars.count <= (field == "role" ? 64 : 256) else {
                throw failure("invalid_request", "Discovery \(field) exceeds its declared bound")
            }
            return text
        }
        role = try optional("role")
        text = try optional("text")
        let requested = try object["limit"].map { try integer($0, "query.limit") } ?? 40
        guard requested > 0, requested <= 100 else {
            throw failure("invalid_request", "Discovery limit must be in 1...100")
        }
        limit = Int(requested)
    }
}

// UTF-16 offsets match AX/NSString and are returned verbatim to callers. Never
// manufacture a replacement character by splitting a surrogate pair.
func textPage(_ text: String, offset: Int, limit: Int) throws -> (String, Int?) {
    let source = text as NSString
    guard offset >= 0, offset <= source.length, limit >= 2, limit <= 16_384 else {
        throw failure("invalid_text_range", "Text page offset or limit is outside its bounds")
    }
    func low(_ unit: unichar) -> Bool { (0xDC00...0xDFFF).contains(unit) }
    if offset < source.length, low(source.character(at: offset)) {
        throw failure("invalid_text_range", "Text offset splits a UTF-16 scalar")
    }
    var end = min(source.length, offset + limit)
    if end < source.length, low(source.character(at: end)) { end -= 1 }
    return (source.substring(with: NSRange(location: offset, length: end - offset)),
            end < source.length ? end : nil)
}

// Healthy providers stay on the bounded count/range path. Some AX servers
// implement only CopyAttributeValue(AXChildren); count/range support is not a
// prerequisite for a readable tree. The compatibility copy is request-local.
private enum DiscoveryFrame {
    case node(AXUIElement, Int, Int)
    case children(AXUIElement, Int, Int, Int?, AXUIElement?, required: Bool)
}

// A locator must distinguish an empty container from an unavailable branch,
// including during the initial, window-wide search for a named parent.
// Leaf controls and AppKit's AXUnknown wrappers can omit AXChildren.
private func discoveryRequiresChildren(_ role: String, filtered: Bool, descendantRoot: Bool) -> Bool {
    if descendantRoot { return true }
    guard filtered else { return false }
    switch role {
    case kAXWindowRole, kAXSheetRole, kAXGroupRole, kAXRowRole, kAXTableRole, kAXListRole, kAXCellRole,
         kAXScrollAreaRole, kAXToolbarRole, kAXTabGroupRole, "AXOutline", "AXSplitGroup",
         "AXBrowser", "AXColumn", "AXGrid", "AXWebArea":
        return true
    default: return false
    }
}

private func permitsAXArrayCopy(_ error: AXError) -> Bool {
    [.failure, .attributeUnsupported, .noValue, .notImplemented, .illegalArgument].contains(error)
}

private func requiresVisualInput(_ error: NativeFailure) -> Bool {
    ["semantic_window_unavailable", "semantic_not_ready", "ax_unavailable",
     "children_unavailable", "modal_state_unproven", "unsupported_modal"].contains(error.code)
}

private func copiedAXChildren(_ element: AXUIElement, _ deadline: Deadline,
                              required: Bool = false) throws -> CFArray {
    try deadline.prepare(element)
    var value: CFTypeRef?
    let result = AXUIElementCopyAttributeValue(element, kAXChildrenAttribute as CFString, &value)
    try deadline.check()
    return try checkedAXChildren(value, result: result, required: required)
}

private func checkedAXChildren(_ value: CFTypeRef?, result: AXError, required: Bool) throws -> CFArray {
    if result == .attributeUnsupported || result == .noValue {
        if required { throw failure("modal_state_unproven", "Required AXChildren inventory is unavailable") }
        return [] as CFArray
    }
    guard result == .success, let value, CFGetTypeID(value) == CFArrayGetTypeID() else {
        throw failure("children_unavailable", "AX children value failed: \(result.rawValue)",
                      attributeFailure: AXAttributeFailure(name: kAXChildrenAttribute, error: result))
    }
    let array = value as! CFArray
    guard CFArrayGetCount(array) <= 32_768 else {
        throw failure("children_unavailable", "Copied AXChildren exceeds the 32768-child compatibility budget")
    }
    return array
}

private func resolvedAXChildCount(result: AXError, count: Int, copy: () throws -> CFArray) throws -> Int {
    if result == .success, count >= 0 { return count }
    guard permitsAXArrayCopy(result) || result == .success else {
        throw failure("children_unavailable", "AX child count failed: \(result.rawValue)",
                      attributeFailure: AXAttributeFailure(name: kAXChildrenAttribute, error: result))
    }
    return CFArrayGetCount(try copy())
}

private func axChildCount(_ element: AXUIElement, _ deadline: Deadline, required: Bool = false) throws -> Int {
    try deadline.prepare(element)
    var count: CFIndex = 0
    let result = AXUIElementGetAttributeValueCount(element, kAXChildrenAttribute as CFString, &count)
    try deadline.check()
    return try resolvedAXChildCount(result: result, count: count) {
        try copiedAXChildren(element, deadline, required: required)
    }
}

private func axChildRange(_ element: AXUIElement, index: Int, count: Int,
                          _ deadline: Deadline) throws -> [AXUIElement] {
    precondition(index >= 0 && count > 0 && count <= 17)
    try deadline.prepare(element)
    var value: CFArray?
    let result = AXUIElementCopyAttributeValues(element, kAXChildrenAttribute as CFString,
                                               index, count, &value)
    try deadline.check()
    return try resolvedAXChildRange(result: result, value: value, index: index, count: count) {
        try copiedAXChildren(element, deadline, required: true)
    }
}

private func resolvedAXChildRange(result: AXError, value: CFArray?, index: Int, count: Int,
                                  copy: () throws -> CFArray) throws -> [AXUIElement] {
    let array: CFArray
    let start: Int
    if result != .success, permitsAXArrayCopy(result) {
        array = try copy()
        start = index
        guard start < CFArrayGetCount(array) else {
            throw failure("children_unavailable", "AX child range changed during compatibility read")
        }
    } else if result == .success, let value, CFGetTypeID(value) == CFArrayGetTypeID(),
              CFArrayGetCount(value) > 0, CFArrayGetCount(value) <= count {
        array = value
        start = 0
    } else {
        // An empty successful range is a coverage gap, never an empty subtree.
        throw failure("children_unavailable", "AX child range failed: \(result.rawValue)")
    }
    var children: [AXUIElement] = []
    for offset in start..<min(start + count, CFArrayGetCount(array)) {
        guard let pointer = CFArrayGetValueAtIndex(array, offset) else {
            throw failure("children_unavailable", "Null AX child")
        }
        let item = Unmanaged<AnyObject>.fromOpaque(pointer).takeUnretainedValue()
        guard CFGetTypeID(item) == AXUIElementGetTypeID() else {
            throw failure("children_unavailable", "Non-element AX child")
        }
        children.append(item as! AXUIElement)
    }
    return children
}

private enum SemanticReadinessDecision: String { case ready, pending, opaque, emptyContent }
private let semanticReadinessBudget: TimeInterval = 3
private struct SemanticEnablement {
    let manual: Bool
    let manualResult: Int32?
    let manualAttemptedAt: TimeInterval?
    let enhancedResult: Int32?
    let enhancedAttemptedAt: TimeInterval?
}

// AX opt-in changes the target process. Passive reads sample only the
// existing tree and never report a skipped setter as an OS failure.
private func semanticEnablement(passive: Bool, cached: SemanticEnablement?,
                                optIn: () throws -> SemanticEnablement) rethrows -> SemanticEnablement {
    if passive {
        return SemanticEnablement(manual: false, manualResult: nil, manualAttemptedAt: nil,
                                  enhancedResult: nil, enhancedAttemptedAt: nil)
    }
    if let cached { return cached }
    return try optIn()
}

// One read-only opportunity within an already-proven explicit-focus scope.
// Its clock is never a new AX enablement attempt or a focus-return obligation.
private struct FocusSemanticReadiness {
    private(set) var until: TimeInterval?
    private(set) var consumed = false
    mutating func arm(now: TimeInterval) {
        guard until == nil && !consumed else { return }
        until = now + semanticReadinessBudget
    }
    mutating func discard() { consumed = true }
    mutating func consume(shellOnly: Bool, complete: Bool, now: TimeInterval,
                          deadline: TimeInterval, audit: (TimeInterval) throws -> Bool) throws -> TimeInterval? {
        guard shellOnly && complete, !consumed, let until else { return nil }
        // An expired/failed attempt also spends the opportunity. No later
        // observe or repeated focus in this epoch can restart its deadline.
        consumed = true
        let bounded = min(until, deadline)
        guard now < bounded, try audit(bounded) else { return nil }
        return bounded
    }
}

// Either accepted opt-in may materialize asynchronously. Retain the first
// attempt's clock; reasserting the setter can restart the provider's debounce.
private func semanticMaterializationUntil(attemptedAt: TimeInterval?, now: TimeInterval) -> TimeInterval? {
    guard let attemptedAt, now < attemptedAt + semanticReadinessBudget else { return nil }
    return attemptedAt + semanticReadinessBudget
}

// A legacy setter can schedule materialization even when it returns
// notImplemented. Only its filtered, complete empty first page takes a second
// look; successful Manual uses the narrower structural-shell proof below.
private func emptySemanticRetryUntil(filtered: Bool, complete: Bool, matches: Int,
                                     enhancedAttemptedAt: TimeInterval?, now: TimeInterval) -> TimeInterval? {
    guard filtered, complete, matches == 0 else { return nil }
    return semanticMaterializationUntil(attemptedAt: enhancedAttemptedAt, now: now)
}

private func semanticMaterializationPending(until: TimeInterval?, now: TimeInterval,
                                            populated: Bool, check: () throws -> Void) throws -> Bool {
    guard let until else { return false }
    try check()
    return !populated && now < until
}

private func mergeWindowInventoryRows(all: [[String: Any]], visible: [[String: Any]]) -> [[String: Any]] {
    let ids = Set(visible.compactMap { $0[kCGWindowNumber as String] as? UInt32 })
    return visible + all.filter { row in
        guard let id = row[kCGWindowNumber as String] as? UInt32 else { return true }
        return !ids.contains(id)
    }
}

private func inputCreatedWindowAllowed(admitted: Bool, candidate: CGWindowID, known: Set<CGWindowID>) -> Bool {
    admitted && candidate > 0 && !known.contains(candidate)
}

private func semanticWindowDecoration(role: String, subrole: String?) -> Bool {
    guard role == kAXButtonRole, let subrole else { return false }
    return [kAXCloseButtonSubrole, kAXMinimizeButtonSubrole, kAXZoomButtonSubrole,
            kAXFullScreenButtonSubrole].contains(subrole)
}

// ScreenCaptureKit's indicator is composited, but is not the document/receiver.
// Require its native control identity in a single-child structural chain.
// A document title, dimensions or z-order never establish eligibility. AppKit
// exposes the exact internal control name as AXTitle on current macOS.
private func sharingIndicatorSurface<Element>(_ root: Element,
    role: (Element) throws -> String?, identifier: (Element) throws -> String?,
    description: (Element) throws -> String?, title: (Element) throws -> String?,
    children: (Element) throws -> [Element]) throws -> Bool {
    var element = root
    for _ in 0..<4 {
        let kind = try role(element)
        if kind == kAXButtonRole {
            return try identifier(element) == "WindowSharingSessionButton"
                || description(element) == "WindowSharingSessionButton"
                || title(element) == "WindowSharingSessionButton"
        }
        guard kind == kAXWindowRole || kind == kAXGroupRole else { return false }
        let next = try children(element)
        guard next.count == 1 else { return false }
        element = next[0]
    }
    return false
}

private struct SemanticReadinessSample {
    private var onlyStructure = true
    private var hasContainer = false
    var shellOnly: Bool { onlyStructure && hasContainer }
    var populatedWebArea = false
    var emptyWebArea = false
    var shallowUnknown = false
    var emptyContentGroup = false
    mutating func add(role: String, children: Int, depth: Int, parentRole: String,
                      decoration: Bool = false) {
        if !decoration {
            if [kAXWindowRole, kAXGroupRole, kAXScrollAreaRole, "AXSplitGroup"].contains(role) {
                hasContainer = hasContainer || role != kAXWindowRole
            } else { onlyStructure = false }
        }
        if role == "AXWebArea" {
            populatedWebArea = populatedWebArea || children > 0
            emptyWebArea = emptyWebArea || children == 0
        }
        if role == kAXGroupRole, children == 0, depth == 1, parentRole == kAXWindowRole { emptyContentGroup = true }
        let containers = ["", kAXWindowRole, kAXGroupRole, kAXScrollAreaRole, "AXSplitGroup", kAXUnknownRole]
        if (role.isEmpty || role == kAXUnknownRole), children == 0,
           depth <= 4, containers.contains(parentRole) { shallowUnknown = true }
    }
    func decision(manualOptIn: Bool, elapsed: TimeInterval,
                  materializationRemaining: TimeInterval? = nil, scanComplete: Bool = true,
                  passive: Bool = false) -> SemanticReadinessDecision {
        if populatedWebArea { return .ready }
        // A process requiring AX opt-in may expose just its native window
        // decorations. That cannot establish that its content is absent.
        if passive && onlyStructure { return .emptyContent }
        // Electron defers either opt-in. A completely scanned shell is not
        // ready merely because its empty containers are nested more deeply.
        // Only typed window decorations (and their descendants) are ignored;
        // any ordinary native control keeps the existing immediate path.
        if manualOptIn, let remaining = materializationRemaining, scanComplete && shellOnly {
            return remaining > 0 ? .pending : .emptyContent
        }
        // Process opt-in says nothing about this window's content. A browser's
        // native settings/dialog window need not contain an AXWebArea at all.
        if emptyWebArea { return .pending }
        if emptyContentGroup { return elapsed < 0.3 ? .pending : .emptyContent }
        if shallowUnknown { return elapsed < 0.3 ? .pending : .opaque }
        return .ready
    }
}

// One bounded observation epoch per worker, independent of request history.
// Notifications run on their own runloop: the Rust worker's main thread may be
// waiting for the next stdin frame while a script uses foreground input.
struct FocusEpoch {
    let initialPID: Int32
    let targetPID: Int32
    let targetWindow: CGWindowID?
    private(set) var reachedTarget: Bool
    private(set) var reachedWindow: Bool
    private(set) var invalidated = false
    private(set) var applicationInvalidated = false
    // Only sampled reads carry a revision. First reaching a target advances it
    // even when a notification arrives before explicit establishment. Native
    // notifications retain their ordering/evidence, including leave-return.
    private(set) var sampleRevision: UInt64 = 0
    init(initialPID: Int32, targetPID: Int32, targetWindow: CGWindowID? = nil) {
        self.initialPID = initialPID; self.targetPID = targetPID; self.targetWindow = targetWindow
        reachedTarget = initialPID == targetPID
        reachedWindow = targetWindow == nil
    }
    mutating func activated(_ pid: Int32) {
        if pid == targetPID {
            if !reachedTarget { sampleRevision &+= 1 }
            reachedTarget = true
        } else if reachedTarget || pid != initialPID { invalidated = true; applicationInvalidated = true }
    }
    mutating func admitsActivation(from currentPID: Int32) -> Bool {
        guard !invalidated else { return false }
        activated(currentPID)
        return !invalidated
    }
    mutating func focusedWindow(_ id: CGWindowID) {
        guard let targetWindow else { return }
        if id == targetWindow {
            if !reachedWindow { sampleRevision &+= 1 }
            reachedWindow = true
        } else if reachedWindow { invalidated = true }
    }
    mutating func sampled(_ pid: Int32, window: CGWindowID?, revision: UInt64) -> Bool {
        guard revision == sampleRevision else { return false }
        let wasInvalidated = invalidated
        activated(pid)
        // Continue recording app leave/return after window invalidation. A
        // fresh sample that first invalidates this epoch is still consumed,
        // so its caller can record the invalidation rather than hide it.
        guard !wasInvalidated else { return false }
        if targetPID == pid, let window { focusedWindow(window) }
        return true
    }
    mutating func established(_ pid: Int32, window: CGWindowID) {
        guard !invalidated else { return }
        // An AX sample started before exact establishment is not evidence of a
        // later external choice when its delayed result finally returns.
        sampleRevision &+= 1
        activated(pid)
        if targetPID == pid { focusedWindow(window) }
    }
    mutating func invalidate() { invalidated = true }
    mutating func retarget(_ pid: Int32, window: CGWindowID? = nil) -> Bool {
        guard !invalidated else { return false }
        if targetPID != pid || targetWindow != window {
            let nextRevision = sampleRevision &+ 1
            self = FocusEpoch(initialPID: targetPID, targetPID: pid, targetWindow: window)
            sampleRevision = nextRevision
        }
        return true
    }
}
private final class FocusActivationObserver: @unchecked Sendable {
    private let lock = NSLock()
    private var ready = false
    private var serial: UInt64 = 0
    private var epoch: FocusEpoch?
    private var windowFamily: ((AXUIElement, Deadline) throws -> Bool)?
    private var familyArmed = false
    private var observerRunLoop: CFRunLoop?
    private var pollTimer: Timer?
    // Only the observer thread owns these AX registrations, at most one PID.
    private var axObserver: AXObserver?
    private var observedPID: Int32?
    init() {
        Thread.detachNewThread { [self] in
            let center = NSWorkspace.shared.notificationCenter
            let token = center.addObserver(forName: NSWorkspace.didActivateApplicationNotification,
                                            object: nil, queue: nil) { [weak self] notification in
                guard let app = notification.userInfo?[NSWorkspace.applicationUserInfoKey] as? NSRunningApplication else { return }
                self?.activated(app.processIdentifier)
            }
            let timer = Timer(timeInterval: 0.02, repeats: true) { [weak self] timer in
                guard let self, self.isTracking else { timer.fireDate = .distantFuture; return }
                self.sampleFocus()
            }
            timer.fireDate = .distantFuture
            RunLoop.current.add(timer, forMode: .default)
            lock.lock(); observerRunLoop = CFRunLoopGetCurrent(); pollTimer = timer; ready = true; lock.unlock()
            withExtendedLifetime(token) { RunLoop.current.run() }
        }
    }
    private var isTracking: Bool {
        lock.lock(); defer { lock.unlock() }
        return epoch?.applicationInvalidated == false
    }
    private func activated(_ pid: Int32) {
        lock.lock(); defer { lock.unlock() }
        let before = epoch
        epoch?.activated(pid)
        if before?.invalidated == false && epoch?.invalidated == true {
            traceSemanticFailure(["operation":"focus_epoch_invalidated", "source":"activation_notification",
                                  "observed_pid":pid, "expected_pid":before!.targetPID])
        }
    }
    private func sampled(_ pid: Int32, window: CGWindowID?, token: UInt64, revision: UInt64,
                         source: String = "sample", sampleStarted: TimeInterval? = nil) {
        lock.lock(); defer { lock.unlock() }
        guard token == serial else { return }
        let before = epoch
        guard epoch?.sampled(pid, window: window, revision: revision) == true else {
            if before?.invalidated == false, before?.sampleRevision != revision {
                traceSemanticFailure(["operation":"focus_sample_expired", "sample_revision":revision,
                                      "current_revision":before!.sampleRevision, "source":source])
            }
            return
        }
        if before?.invalidated == false && epoch?.invalidated == true {
            var fields: [String: Any] = ["operation":"focus_epoch_invalidated", "source":source,
                                        "observed_pid":pid, "expected_pid":before!.targetPID]
            if let window { fields["observed_window"] = window }
            if let expected = before?.targetWindow { fields["expected_window"] = expected }
            if let sampleStarted { fields["sample_started_uptime"] = sampleStarted }
            fields["sample_finished_uptime"] = ProcessInfo.processInfo.systemUptime
            fields["reached_target_before_readback"] = before?.reachedTarget
            fields["reached_window_before_readback"] = before?.reachedWindow
            traceSemanticFailure(fields)
        }
    }
    private func sampleFocus() {
        let started = ProcessInfo.processInfo.systemUptime
        lock.lock(); let token = serial; let revision = epoch?.sampleRevision
        let family = familyArmed ? windowFamily : nil
        let needsWindow = epoch?.targetWindow != nil || family != nil; lock.unlock()
        guard let revision else { return }
        if !needsWindow {
            let pid = dtwFrontProcessPID()
            if pid > 0 { sampled(pid, window: nil, token: token, revision: revision, source: "sample_visual_application") }
            return
        }
        guard let deadline = try? Deadline(["deadline_unix_ms": UInt64((Date().timeIntervalSince1970 + 0.04) * 1_000)]) else { return }
        do {
            guard let app = try nativeFocusedApplication(deadline: deadline) else { return }
            var windowID: CGWindowID?
            do {
                let window = try nativeFocusedWindow(app.element, pid: app.pid, deadline: deadline)
                if let family, let window {
                    try checkFamily(window, deadline: deadline, token: token, revision: revision, matches: family)
                }
                windowID = try window.map { try axWindowID($0, deadline) }
            } catch {
                // Failed app-window evidence can never become a CG list-order
                // guess. A separately re-proven app may supply only PID evidence.
                windowID = nil
            }
            let context = RequestContext(deadline: deadline)
            guard try focusedApplicationStillCurrent(app, birth: { try context.startStamp($0) },
                frontmost: { try windowServerFrontmost($0, deadline) }) else { return }
            try deadline.check()
            sampled(app.pid, window: windowID, token: token, revision: revision,
                    source: windowID == nil ? "sample_application_only"
                        : (app.fromCandidate ? "sample_windowserver_application" : "sample"),
                    sampleStarted: started)
        } catch {
            // The total 40ms sample budget, permission errors and contradictory
            // identities are not another chance to select a convenient source.
            return
        }
    }
    private func checkFamily(_ window: AXUIElement, deadline: Deadline, token: UInt64, revision: UInt64,
                             matches: (AXUIElement, Deadline) throws -> Bool) throws {
        let pid = try axPID(window, deadline)
        lock.lock(); let relevant = token == serial && epoch?.sampleRevision == revision
            && epoch?.targetPID == pid && familyArmed; lock.unlock()
        guard relevant else { return }
        let matches = try matches(window, deadline)
        lock.lock(); defer { lock.unlock() }
        if token == serial, epoch?.sampleRevision == revision, !matches { epoch?.invalidate() }
    }
    private func windowNotification(_ element: AXUIElement, notification: String) {
        lock.lock(); let needsWindow = epoch?.targetWindow != nil
        let family = familyArmed ? windowFamily : nil
        let token = serial; let revision = epoch?.sampleRevision; lock.unlock()
        if let family, let revision, notificationNamesFocusedWindow(notification),
           let deadline = try? Deadline(["deadline_unix_ms": UInt64((Date().timeIntervalSince1970 + 0.04) * 1_000)]) {
            // Some providers name the registered application rather than the
            // changed window. Only an exact window callback carries history.
            guard let id = try? axWindowID(element, deadline), id > 0 else { sampleFocus(); return }
            // Retain callback identity, so sibling A -> B -> A cannot rearm a scope.
            do { try checkFamily(element, deadline: deadline, token: token, revision: revision, matches: family) }
            catch { sampleFocus() }
            return
        }
        if !needsWindow { sampleFocus(); return }
        guard notificationNamesFocusedWindow(notification) else { sampleFocus(); return }
        guard isTracking,
              let deadline = try? Deadline(["deadline_unix_ms": UInt64((Date().timeIntervalSince1970 + 0.04) * 1_000)]),
              let pid = try? axPID(element, deadline) else { return }
        // Callback elements retain the changed window, so B's queued event can
        // invalidate A -> B -> A even if the current focus has already returned.
        if let id = try? axWindowID(element, deadline) {
            lock.lock(); defer { lock.unlock() }
            let before = epoch
            if epoch?.targetPID == pid { epoch?.focusedWindow(id) }
            if before?.invalidated == false && epoch?.invalidated == true {
                var fields: [String: Any] = ["operation":"focus_epoch_invalidated", "source":"window_notification",
                                            "observed_pid":pid, "observed_window":id]
                if let expected = before?.targetWindow { fields["expected_window"] = expected }
                traceSemanticFailure(fields)
            }
        } else { sampleFocus() }
    }
    private func observeWindows(_ pid: Int32, on loop: CFRunLoop, deadline: Deadline) throws {
        let completed = DispatchSemaphore(value: 0)
        CFRunLoopPerformBlock(loop, CFRunLoopMode.defaultMode.rawValue) { [self] in
            defer { completed.signal() }
            if observedPID == pid { return }
            if let axObserver { CFRunLoopRemoveSource(loop, AXObserverGetRunLoopSource(axObserver), .defaultMode) }
            axObserver = nil; observedPID = nil
            var observer: AXObserver?
            guard AXObserverCreate(pid, { _, element, notification, context in
                guard let context else { return }
                Unmanaged<FocusActivationObserver>.fromOpaque(context).takeUnretainedValue().windowNotification(element, notification: notification as String)
            }, &observer) == .success, let observer else { return }
            let application = AXUIElementCreateApplication(pid)
            guard (try? deadline.prepare(application)) != nil else { return }
            var supported = false
            for notification in [kAXFocusedWindowChangedNotification, kAXMainWindowChangedNotification] {
                guard (try? deadline.prepare(application)) != nil else { break }
                if AXObserverAddNotification(observer, application, notification as CFString,
                    Unmanaged.passUnretained(self).toOpaque()) == .success { supported = true }
            }
            if supported {
                axObserver = observer; observedPID = pid
                CFRunLoopAddSource(loop, AXObserverGetRunLoopSource(observer), .defaultMode)
            }
        }
        CFRunLoopWakeUp(loop)
        let left = deadline.uptime - ProcessInfo.processInfo.systemUptime
        guard left > 0, completed.wait(timeout: .now() + left) == .success else {
            throw failure("deadline_exceeded", "Focus observation setup exceeded its call budget")
        }
        try deadline.check()
    }
    func begin(initialPID: Int32, targetPID: Int32, window: CGWindowID?, deadline: Deadline,
               family: ((AXUIElement, Deadline) throws -> Bool)? = nil) throws -> UInt64 {
        while true {
            lock.lock()
            if ready, let loop = observerRunLoop, let timer = pollTimer {
                serial &+= 1; epoch = FocusEpoch(initialPID: initialPID, targetPID: targetPID, targetWindow: window)
                windowFamily = family; familyArmed = false
                let token = serial; lock.unlock()
                do {
                    if window != nil || family != nil { try observeWindows(targetPID, on: loop, deadline: deadline) }
                } catch { end(token); throw error }
                CFRunLoopPerformBlock(loop, CFRunLoopMode.defaultMode.rawValue) { timer.fireDate = Date() }
                CFRunLoopWakeUp(loop)
                return token
            }
            lock.unlock(); try deadline.check(); Thread.sleep(forTimeInterval: 0.002)
        }
    }
    func established(_ token: UInt64, pid: Int32, window: CGWindowID) {
        lock.lock(); defer { lock.unlock() }
        guard token == serial else { return }
        epoch?.established(pid, window: window)
        familyArmed = true
        traceSemanticFailure(["operation":"focus_epoch_established", "pid":pid, "window":window,
                              "sample_revision":epoch?.sampleRevision as Any,
                              "uptime":ProcessInfo.processInfo.systemUptime])
    }
    func admitsActivation(_ token: UInt64, from currentPID: Int32) -> Bool {
        lock.lock(); defer { lock.unlock() }
        guard token == serial else { return false }
        return epoch?.admitsActivation(from: currentPID) == true
    }
    func invalidated(_ token: UInt64) -> Bool {
        lock.lock(); defer { lock.unlock() }
        return token != serial || epoch?.invalidated != false
    }
    func applicationInvalidated(_ token: UInt64) -> Bool {
        lock.lock(); defer { lock.unlock() }
        return token != serial || epoch?.applicationInvalidated != false
    }
    func retarget(_ token: UInt64, to pid: Int32, window: CGWindowID?, deadline: Deadline) throws -> Bool {
        lock.lock(); let loop = observerRunLoop; let valid = token == serial && epoch?.invalidated == false; lock.unlock()
        guard valid, let loop else { return false }
        if window != nil { try observeWindows(pid, on: loop, deadline: deadline) }
        lock.lock(); defer { lock.unlock() }
        guard token == serial, var current = epoch, current.retarget(pid, window: window) else { return false }
        epoch = current
        return true
    }
    func end(_ token: UInt64) {
        lock.lock(); defer { lock.unlock() }
        if token == serial { epoch = nil; windowFamily = nil; familyArmed = false }
    }
}

private struct ChromeWebHover {
    let point: CGPoint
    let area: AXUIElement
    let focused: Bool
}

// One in-flight CUA action owns this cache. Its original monotonic deadline is
// reused for every callback; a step can never establish or extend an admission.
private final class BackgroundInputValidation {
    let target: NativeTarget
    let deadlineMilliseconds: UInt64
    let keyboard: Bool
    let context: RequestContext
    let window: AXUIElement?
    let frameWindow: AXUIElement?
    let chromeHover: ChromeWebHover?
    let textTarget: NativeElement?
    private var children: [(element: AXUIElement, isWindow: Bool)] = []

    init(target: NativeTarget, deadlineMilliseconds: UInt64, keyboard: Bool,
         context: RequestContext, window: AXUIElement?, chromeHover: ChromeWebHover? = nil,
         textTarget: NativeElement? = nil, frameWindow: AXUIElement? = nil) {
        self.chromeHover = chromeHover
        self.frameWindow = frameWindow
        self.textTarget = textTarget
        self.target = target; self.deadlineMilliseconds = deadlineMilliseconds
        self.keyboard = keyboard; self.context = context; self.window = window
    }
    func matches(target: NativeTarget, deadlineMilliseconds: UInt64, keyboard: Bool) -> Bool {
        self.target == target && self.deadlineMilliseconds == deadlineMilliseconds && self.keyboard == keyboard
    }
    // A busy AX server is not proof that the window changed. Wait only for a
    // fresh read of the same target, never re-prime or replay an input event.
    // True identity/modal failures stop immediately and the original action
    // deadline remains authoritative throughout the bounded read recovery.
    static func waitForReadableTarget(remaining: () -> TimeInterval,
                                      check: () throws -> Void,
                                      read: () throws -> Void,
                                      wait: (TimeInterval) -> Void) throws {
        var firstTransient: NativeFailure?
        while remaining() > 0 {
            try check()
            if remaining() <= 0 { break }
            do {
                try read()
                try check()
                if remaining() > 0 { return }
                break
            } catch let error as NativeFailure {
                // Only the local read budget may expire here. The check below
                // still gives the original caller deadline/cancellation priority.
                if error.code == "deadline_exceeded", remaining() <= 0, firstTransient != nil { break }
                guard error.code == "ax_unavailable", error.attributeFailure?.error == .cannotComplete else {
                    throw error
                }
                if firstTransient == nil { firstTransient = error }
            }
            // A blocking read cannot hide closure, replacement, cancellation,
            // or the caller's deadline even when the AX provider stays busy.
            try check()
            let available = remaining()
            if available > 0 { wait(min(0.02, available)) }
        }
        try check()
        if let firstTransient { throw firstTransient }
        throw failure("ax_unavailable", "Target AX validation did not complete within its read budget")
    }

    func checkModalState(revalidate: () throws -> Void) throws {
        guard window != nil else { return }
        let started = ProcessInfo.processInfo.systemUptime
        let deadline = context.deadline.limited(to: started + 0.75)
        var samples = 0
        try Self.waitForReadableTarget(remaining: {
            deadline.uptime - ProcessInfo.processInfo.systemUptime
        }, check: {
            guard !dtwInputStopping() else { throw failure("native_stopping", "Input admission is closed") }
            try self.context.deadline.check()
            try revalidate()
        }, read: {
            samples += 1
            try self.readModalState(deadline)
        }, wait: { Thread.sleep(forTimeInterval: $0) })
        if samples > 1 {
            traceSemanticFailure(["operation":"background_validation_recovered", "samples":samples,
                                  "elapsed_ms":Int((ProcessInfo.processInfo.systemUptime - started) * 1_000)])
        }
    }

    private func readModalState(_ deadline: Deadline) throws {
        guard let window else { return }
        try requireNoBlockingModal(window,
            roots: semanticWindowRoots(AXUIElementCreateApplication(target.app.pid), deadline, requestedID: target.nativeID),
            windowID: target.nativeID, context: RequestContext(deadline: deadline))
        if let sheets = try axAttribute(window, "AXSheets", deadline) {
            guard CFGetTypeID(sheets) == CFArrayGetTypeID() else {
                throw failure("modal_state_unproven", "AXSheets is not an array")
            }
            guard CFArrayGetCount((sheets as! CFArray)) == 0 else {
                throw failure("unsupported_modal", "An attached sheet blocks the selected window. Inspect the current app.look() view before choosing input for the related modal.")
            }
        }
        // Refresh only the target's shallow child membership. Known control
        // objects need no repeated role lookup; newly attached sheets still stop
        // before another event. Nested AX content is never traversed here.
        let current = try axList(window, kAXChildrenAttribute, limit: 4_097, deadline, required: true)
        guard current.count <= 4_096 else {
            throw failure("modal_state_unproven", "Modal child inventory exceeds the supported limit")
        }
        var next: [(element: AXUIElement, isWindow: Bool)] = []
        for child in current {
            let isWindow: Bool
            if let retained = children.first(where: { CFEqual($0.element, child) }) {
                isWindow = retained.isWindow
            } else {
                guard let role = try axAttribute(child, kAXRoleAttribute, deadline) as? String else {
                    throw failure("modal_state_unproven", "An AX child has no readable role")
                }
                guard role != kAXSheetRole else {
                    throw failure("unsupported_modal", "An attached sheet blocks the selected window. Inspect the current app.look() view before choosing input for the related modal.")
                }
                isWindow = role == kAXWindowRole
            }
            if isWindow { try requireNonModalWindow(child, deadline) }
            next.append((child, isWindow))
        }
        children = next
        try deadline.check()
    }
}

// Launch policy is independent of whether a later input may need foreground.
private func applicationOpenConfiguration() -> NSWorkspace.OpenConfiguration {
    let configuration = NSWorkspace.OpenConfiguration()
    configuration.activates = false
    configuration.hides = false
    configuration.createsNewApplicationInstance = false
    configuration.allowsRunningApplicationSubstitution = false
    configuration.addsToRecentItems = false
    return configuration
}

private struct LaunchActivationHistory {
    let initialPID: Int32
    private var transitions: [Int32] = []

    init(initialPID: Int32) { self.initialPID = initialPID }

    mutating func activated(_ pid: Int32) {
        guard transitions.count < 8, pid != (transitions.last ?? initialPID) else { return }
        transitions.append(pid)
    }

    func permits(current: Int32, target: Int32, restorationRequested: Bool) -> Bool {
        // The only changes we can attribute to the launch are its own activation
        // and the one return we requested. Preserve even a short user switch.
        guard transitions.count < 8, current == initialPID || current == target else { return false }
        if transitions.isEmpty { return true }
        if transitions == [target] { return current == target || restorationRequested }
        return transitions == [target, initialPID] && restorationRequested && current == initialPID
    }
}

private struct LaunchPlacementTiming {
    let observeUntil: TimeInterval
    let finishBy: TimeInterval

    init(started: TimeInterval, requestEnd: TimeInterval) {
        let placementBudget = 0.30
        // Leave time for the original process-running readback.
        finishBy = min(started + 1 + placementBudget, requestEnd - 0.075)
        observeUntil = finishBy - placementBudget
    }

    func readyToPlace(at now: TimeInterval, stableSince: TimeInterval) -> Bool {
        now >= observeUntil && now - stableSince >= 0.15 && now < finishBy - 0.04
    }
}

private struct LaunchWindowOrder {
    struct Window: Equatable {
        let id: CGWindowID
        let pid: Int32
    }

    let windows: [Window]
    private let complete: Bool

    init(_ rows: [[String: Any]]) {
        let normalLayer = Int(CGWindowLevelForKey(.normalWindow))
        var complete = true
        windows = rows.compactMap { row in
            guard let layer = row[kCGWindowLayer as String] as? Int else { complete = false; return nil }
            guard layer == normalLayer, (row[kCGWindowIsOnscreen as String] as? Bool) != false else { return nil }
            guard let alpha = row[kCGWindowAlpha as String] as? Double, alpha.isFinite else {
                complete = false; return nil
            }
            guard alpha > 0 else { return nil }
            guard let id = row[kCGWindowNumber as String] as? UInt32, id > 0,
                  let pid = row[kCGWindowOwnerPID as String] as? Int32, pid > 0 else {
                complete = false; return nil
            }
            return Window(id: id, pid: pid)
        }
        self.complete = complete && Set(windows.map(\.id)).count == windows.count
    }

    func placing(_ pid: Int32, behind witness: Window) -> [Window]? {
        guard complete, let rank = windows.firstIndex(of: witness) else { return nil }
        let above = windows.prefix(upTo: rank)
        if !above.contains(where: { $0.pid == pid }) { return windows }
        // Moving the witness to the top can cross only windows of the launch.
        guard above.allSatisfy({ $0.pid == pid }) else { return nil }
        return [witness] + above + windows.suffix(from: rank + 1)
    }

    static func read(_ deadline: Deadline) throws -> LaunchWindowOrder {
        try deadline.check()
        guard let rows = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], 0)
            as? [[String: Any]] else { throw failure("window_order_unavailable", "WindowServer order is unavailable") }
        try deadline.check()
        let order = LaunchWindowOrder(rows)
        guard order.complete else { throw failure("window_order_unavailable", "WindowServer order has incomplete window metadata") }
        return order
    }
}

private func pauseLaunchObservation() {
    if CFRunLoopRunInMode(.defaultMode, 0.02, false) == .finished {
        Thread.sleep(forTimeInterval: 0.02)
    }
}

private func traceLaunchPlacement(_ status: String, fields: [String: Any] = [:]) {
    guard ProcessInfo.processInfo.environment["DTW_LAUNCH_TRACE"] == "1" else { return }
    var record = fields
    record["status"] = status
    if let data = try? JSONSerialization.data(withJSONObject: record, options: [.sortedKeys]) {
        FileHandle.standardError.write(Data("dtw_launch_placement ".utf8) + data + Data("\n".utf8))
    }
}

private final class LaunchDesktopGuard: @unchecked Sendable {
    private let lock = NSLock()
    private var history: LaunchActivationHistory
    private let initialPID: Int32
    private let initialBirth: UInt64
    private let witness: LaunchWindowOrder.Window?
    private let inputCounters: [UInt32]
    private var observation: NSObjectProtocol?
    private var restorationRequested = false

    init(_ context: RequestContext) throws {
        guard !Self.userInputHeld() else {
            throw failure("interrupted", "Hardware input was held at launch admission")
        }
        inputCounters = Self.userInputCounters()
        let pid = try windowServerForegroundPID(context.deadline)
        guard let birth = try context.startStamp(pid) else {
            throw failure("foreground_unavailable", "Launch could not bind the previous foreground process")
        }
        initialPID = pid
        initialBirth = birth
        let first = try? LaunchWindowOrder.read(context.deadline).windows.first
        witness = first?.pid == pid ? first : nil
        history = LaunchActivationHistory(initialPID: pid)
        observation = NSWorkspace.shared.notificationCenter.addObserver(forName: NSWorkspace.didActivateApplicationNotification,
            object: nil, queue: nil) { [weak self] notification in
            guard let self, let app = notification.userInfo?[NSWorkspace.applicationUserInfoKey] as? NSRunningApplication else { return }
            lock.lock(); defer { lock.unlock() }
            history.activated(app.processIdentifier)
        }
        guard try windowServerFrontmost(pid, context.deadline) else {
            throw failure("interrupted", "Foreground changed at launch admission")
        }
    }

    deinit {
        if let observation { NSWorkspace.shared.notificationCenter.removeObserver(observation) }
    }

    private static func userInputHeld() -> Bool {
        let modifiers: CGEventFlags = [.maskCommand, .maskControl, .maskAlternate, .maskShift, .maskSecondaryFn]
        return !CGEventSource.flagsState(.hidSystemState).intersection(modifiers).isEmpty
            || [CGMouseButton.left, .right, .center].contains { CGEventSource.buttonState(.hidSystemState, button: $0) }
    }

    private static func userInputCounters() -> [UInt32] {
        let types: [CGEventType] = [.leftMouseDown, .leftMouseUp, .leftMouseDragged,
                                    .rightMouseDown, .rightMouseUp, .rightMouseDragged,
                                    .otherMouseDown, .otherMouseUp, .otherMouseDragged,
                                    .keyDown, .keyUp, .flagsChanged, .scrollWheel]
        return types.map { CGEventSource.counterForEventType(.hidSystemState, eventType: $0) }
    }

    private func foreground(target: Int32, context: RequestContext) throws -> Int32 {
        guard !dtwInputStopping(), try context.startStamp(initialPID) == initialBirth else {
            throw failure("interrupted", "Launch foreground scope ended")
        }
        let current = try windowServerForegroundPID(context.deadline)
        guard !Self.userInputHeld(), Self.userInputCounters() == inputCounters else {
            throw failure("interrupted", "Hardware input occurred during launch")
        }
        guard try windowServerFrontmost(current, context.deadline) else {
            throw failure("interrupted", "Foreground changed while checking launch admission")
        }
        lock.lock(); defer { lock.unlock() }
        guard history.permits(current: current, target: target, restorationRequested: restorationRequested) else {
            throw failure("interrupted", "Foreground changed during launch")
        }
        return current
    }

    func place(_ app: NativeApp, context: RequestContext) throws -> String {
        let started = ProcessInfo.processInfo.systemUptime
        let timing = LaunchPlacementTiming(started: started, requestEnd: context.deadline.uptime)
        let deadline = context.deadline.limited(to: timing.finishBy)
        let placement = RequestContext(deadline: deadline)
        var prior: [CGWindowID] = []
        var unchangedSince = started
        while true {
            let front = try foreground(target: app.pid, context: placement)
            try placement.verify(app)
            if front == app.pid && !restorationRequested {
                guard let previous = NSRunningApplication(processIdentifier: initialPID),
                      try dtwWithInputAdmission({
                          guard try foreground(target: app.pid, context: placement) == app.pid else { return false }
                          restorationRequested = true
                          return previous.activate(options: [])
                      }) == true else {
                    throw failure("foreground_restore_unconfirmed", "Previous foreground activation could not be requested")
                }
            }
            let order = try LaunchWindowOrder.read(deadline)
            let owned = order.windows.filter { $0.pid == app.pid }.map(\.id)
            let now = ProcessInfo.processInfo.systemUptime
            if owned != prior { prior = owned; unchangedSince = now }
            // A stable window list does not settle activation. Keep observing
            // startup even if the first visible windows are already ordered.
            if front == initialPID, !prior.isEmpty, timing.readyToPlace(at: now, stableSince: unchangedSince) {
                return try placeBehindWitness(app, order: order, context: placement)
            }
            if deadline.uptime - now < 0.04 {
                guard front == initialPID else {
                    throw failure("foreground_restore_unconfirmed", "Previous foreground activation was not observed")
                }
                return prior.isEmpty ? "no_visible_windows" : "window_order_unsettled"
            }
            pauseLaunchObservation()
        }
    }

    private func placeBehindWitness(_ app: NativeApp, order: LaunchWindowOrder, context: RequestContext) throws -> String {
        guard let witness, let expected = order.placing(app.pid, behind: witness) else {
            throw failure("window_order_witness_unavailable", "The original foreground window cannot be raised without crossing unrelated windows")
        }
        if expected == order.windows { return "already_behind" }
        guard dtwAccessibilityGranted() else {
            throw failure("window_order_accessibility_unavailable", "Placement requires an existing Accessibility grant")
        }
        let deadline = context.deadline
        let foregroundApp = AXUIElementCreateApplication(witness.pid)
        func focusedWitness() throws -> AXUIElement? {
            guard let focused = try nativeFocusedWindow(foregroundApp, pid: witness.pid, deadline: deadline),
                  try axWindowID(focused, deadline) == witness.id else { return nil }
            return focused
        }
        guard let window = try focusedWitness(),
              try axAttribute(window, kAXRoleAttribute, deadline) as? String == kAXWindowRole,
              try actions(window, deadline).contains(kAXRaiseAction) else {
            throw failure("window_order_witness_unavailable", "The original foreground window has no exact focused raise action")
        }
        guard let raised = try dtwWithInputAdmission({
            try context.verify(app)
            guard let current = try focusedWitness(), CFEqual(current, window),
                  try LaunchWindowOrder.read(deadline).windows == order.windows else {
                throw failure("interrupted", "Foreground window or order changed before placement")
            }
            try deadline.prepare(window)
            guard try foreground(target: app.pid, context: context) == witness.pid else {
                throw failure("interrupted", "Foreground changed before placement")
            }
            return AXUIElementPerformAction(window, kAXRaiseAction as CFString)
        }) else { throw failure("interrupted", "Launch ordering admission is closed") }

        let until = min(deadline.uptime - 0.04, ProcessInfo.processInfo.systemUptime + 0.2)
        repeat {
            let after = try LaunchWindowOrder.read(deadline).windows
            if after == expected,
               let current = try focusedWitness(), CFEqual(current, window),
               try foreground(target: app.pid, context: context) == witness.pid {
                return "positioned_behind_witness"
            }
            // Never repeat AXRaise. An unchanged snapshot can briefly lag it.
            guard after == order.windows, ProcessInfo.processInfo.systemUptime < until else { break }
            pauseLaunchObservation()
        } while true
        throw failure("window_order_unconfirmed", "Launched windows were not observed behind the original foreground window",
                      details: ["ax_error": raised.rawValue])
    }
}

private final class NativeStore: @unchecked Sendable {
    let lock = NSLock()
    private let displayGuard = IdleDisplayGuard()
    private var confirmedEditor: (target: NativeTarget, root: AXUIElement, field: NativeElement)?
    private struct ForegroundInput {
        let activationEpoch: UInt64
        var target: NativeTarget
        var window: AXUIElement?
        var focusWindowID: CGWindowID
        var semanticReadiness = FocusSemanticReadiness()
        var executionScoped = false
    }
    private var foregroundInput: ForegroundInput?
    // Resident payloads and the observer share one monotonic window anchor.
    // A scope begun without windows binds its first concrete focused root once.
    private final class ExecutionFocusAnchor: @unchecked Sendable {
        private let lock = NSLock()
        private var root: AXUIElement?
        private var rootID: CGWindowID
        private var knownWindowIDs: Set<CGWindowID> = []
        private var inputAdmitted = false
        private var modal = false
        func configure(_ ids: Set<CGWindowID>) { lock.lock(); knownWindowIDs = ids; lock.unlock() }
        func admitInput() { lock.lock(); inputAdmitted = true; lock.unlock() }
        var hasInput: Bool { lock.lock(); defer { lock.unlock() }; return inputAdmitted }
        init(_ root: AXUIElement? = nil, id: CGWindowID = 0, modal: Bool = false) { self.root = root; rootID = id; self.modal = modal }
        var id: CGWindowID { lock.lock(); defer { lock.unlock() }; return rootID }
        var isEmpty: Bool { lock.lock(); defer { lock.unlock() }; return root == nil }
        func admitWindowlessTransition(from closed: CGWindowID) -> Bool {
            lock.lock(); defer { lock.unlock() }
            guard inputAdmitted, rootID == closed else { return false }
            root = nil; rootID = 0; modal = false
            return true
        }
        func matches(_ window: AXUIElement, pid: Int32, deadline: Deadline) throws -> Bool {
            lock.lock()
            var retained = root; var retainedID = rootID
            let priorModal = modal; let admitted = inputAdmitted; let known = knownWindowIDs
            lock.unlock()
            if try nativeWindowlessFocusSurface(window, pid: pid, deadline: deadline) {
                if retained == nil { return true }
                // A submitted close may return to the already-proved desktop.
                // A live/minimized document or a foreign/sibling window cannot.
                guard hasInput else { return false }
                guard try !cgWindows(deadline).contains(where: { $0.id == retainedID && $0.pid == pid && $0.onscreen }) else { return false }
                return admitWindowlessTransition(from: retainedID)
            }
            if retained == nil {
                guard let initial = try resolveActivationWindow(window, pid: pid,
                    owner: { try axPID($0, deadline) },
                    role: { try axAttribute($0, kAXRoleAttribute, deadline) as? String },
                    parent: { axElement(try axAttribute($0, kAXParentAttribute, deadline)) }) else { return false }
                let id = try axWindowID(initial, deadline)
                guard id > 0 else { return false }
                let initialModal = (try? nativeModalKeyboardReceiver(initial, deadline: deadline)) == true
                // AX IPC is outside the lock. The observer and resident may race
                // to discover the first window, but only one root can ever win.
                lock.lock()
                if root == nil { root = initial; rootID = id; modal = initialModal; knownWindowIDs.insert(id) }
                retained = root; retainedID = rootID
                lock.unlock()
            }
            guard let retained else { return false }
            // A sheet can hand back an equivalent live AX alias after its own
            // proxy expires. Check the exact live identity first; do not query
            // the retired proxy before accepting its equivalent focused root.
            if try axPID(window, deadline) == pid,
               try exactFocusedSurface(requested: retained, requestedWindow: retainedID,
                    focused: window, equal: CFEqual, windowID: { try axWindowID($0, deadline) }) { return true }
            // An admitted dismissal can close an app-modal window and reveal a
            // pre-existing document. CUA's exact current receiver remains the
            // destination. A live/minimized modal, a new/foreign window, or a
            // generic unavailable AX read never authorizes this transition.
            if admitted, priorModal, let currentID = try? axWindowID(window, deadline), known.contains(currentID),
               try ordinaryWindow(window, pid: pid, deadline: deadline) {
                let rows = try cgWindows(deadline)
                if rows.contains(where: { $0.id == currentID && $0.pid == pid && $0.onscreen }) {
                    let (status, retiredID) = try axWindowIdentity(retained, deadline)
                    if closedModalReturnAllowed(admitted: admitted, modal: priorModal, anchor: retainedID,
                        candidate: currentID, known: known,
                        onscreen: rows.contains(where: { $0.id == retainedID && $0.pid == pid && $0.onscreen }),
                        expired: expiredAXWindowIdentity(status, id: retiredID)) {
                        let currentModal = (try? nativeModalKeyboardReceiver(window, deadline: deadline)) == true
                        lock.lock(); defer { lock.unlock() }
                        guard rootID == retainedID else { return false }
                        root = window; rootID = currentID; modal = currentModal
                        return true
                    }
                }
            }
            do {
                guard try axWindowID(retained, deadline) == retainedID else { return false }
            } catch let error as NativeFailure {
                let currentID = try? axWindowID(window, deadline)
                throw failure(error.code, "Execution anchor \(retainedID), focused surface \(currentID ?? 0): \(error.message)",
                    attributeFailure: error.attributeFailure)
            }
            if try executionFocusFamilyMatches(window, anchor: retained, pid: pid,
                equal: CFEqual, owner: { try axPID($0, deadline) },
                parent: { axElement(try axAttribute($0, kAXParentAttribute, deadline)) }) { return true }
            // A submitted action can create a new top-level document. This is
            // distinct from selecting an already existing sibling window.
            guard let next = try resolveActivationWindow(window, pid: pid,
                owner: { try axPID($0, deadline) },
                role: { try axAttribute($0, kAXRoleAttribute, deadline) as? String },
                parent: { axElement(try axAttribute($0, kAXParentAttribute, deadline)) }) else { return false }
            let nextID = try axWindowID(next, deadline)
            lock.lock(); let allowed = inputCreatedWindowAllowed(admitted: inputAdmitted,
                candidate: nextID, known: knownWindowIDs); lock.unlock()
            guard allowed, try ordinaryWindow(next, pid: pid, deadline: deadline),
                  try cgWindows(deadline).contains(where: { $0.id == nextID && $0.pid == pid && $0.onscreen }) else { return false }
            let nextModal = (try? nativeModalKeyboardReceiver(next, deadline: deadline)) == true
            lock.lock()
            if inputCreatedWindowAllowed(admitted: inputAdmitted, candidate: nextID, known: knownWindowIDs) {
                root = next; rootID = nextID; modal = nextModal; knownWindowIDs.insert(nextID)
            }
            let selected = root; lock.unlock()
            guard let selected else { return false }
            return try executionFocusFamilyMatches(window, anchor: selected, pid: pid,
                equal: CFEqual, owner: { try axPID($0, deadline) },
                parent: { axElement(try axAttribute($0, kAXParentAttribute, deadline)) })
        }
    }
    private struct ExecutionFocus {
        let activationEpoch: UInt64
        let app: NativeApp
        let anchor: ExecutionFocusAnchor
        let initialWindowIDs: Set<CGWindowID>
        let nativeFilePanelTarget: NativeTarget?
        var target: NativeTarget?
        var invalidated = false
        var terminal: String?
    }
    // The resident keeps a monotonic foreground admission scope for the script.
    // Ending it only stops observation; desktop state is never restored.
    private var executionFocus: ExecutionFocus?
    private lazy var executionFocusObserver = FocusActivationObserver()
    private var backgroundValidation: BackgroundInputValidation?
    private lazy var focusObserver = FocusActivationObserver()
    private var windows: [WindowSlot: NativeTarget] = [:]
    private var registeredTitles: [WindowSlot: String] = [:]
    private var associatedSurfaces: [WindowSlot: SurfaceAssociation] = [:]
    private var semanticWindows: [WindowSlot: RegisteredWindow] = [:]
    // The supervisor serializes presses and their postcondition samples.
    // Only the last acknowledged verified press in this execution may pin one root.
    private var pressedWindow: (target: NativeTarget, window: LocatorWindow<AXUIElement>)?
    // Keep the original opt-in decision and raw diagnostics together so a
    // later query can distinguish cached enablement from a new setter attempt.
    private var enabledApps: [NativeApp: SemanticEnablement] = [:]
    private var observations: [String: NativeObservation] = [:]
    private var semanticIdentities: [CFHashCode: [(AXUIElement, UInt64)]] = [:]
    private var semanticIdentityCount = 0
    private func semanticIdentity(_ element: AXUIElement) throws -> UInt64 {
        let hash = CFHash(element)
        if let old = semanticIdentities[hash]?.first(where: { CFEqual($0.0,element) }) { return old.1 }
        if semanticIdentityCount >= 4096 { semanticIdentities.removeAll(); semanticIdentityCount = 0 }
        let id = try nextGeneration()
        semanticIdentities[hash,default:[]].append((element,id))
        semanticIdentityCount += 1
        return id
    }
    // Avoid deterministic generation-one reuse after worker restart. Runtime's
    // separate provider stamp is the authoritative cross-provider ref boundary.
    private var generation = UInt64.random(in: 1...UInt64(UInt32.max)) << 32

    private func nextGeneration() throws -> UInt64 {
        let (next, overflow) = generation.addingReportingOverflow(1)
        guard !overflow else { throw failure("registry_exhausted", "Window generations exhausted") }
        generation = next
        return next
    }

    // CGWindow.h defines CGWindowID as unique within the user session. The
    // registry adds this worker's generation and the kernel app birth stamp;
    // neither title, geometry nor an AX object's availability establishes identity.
    private func listWindows(_ app: NativeApp, _ context: RequestContext) throws -> [String: Any] {
        for attempt in 0..<3 {
            do { return try readInventorySnapshot(app, context) { try listWindowsSnapshot(app, $0) } }
            catch let error as NativeFailure where error.code == "window_inventory_changed" && attempt < 2 {
                // Only positive cross-source evidence permits repeating this
                // read. Never replay input or guess which window is current.
                try context.deadline.check(); try context.verify(app)
            }
        }
        throw failure("window_inventory_changed", "Window inventory did not stabilize")
    }

    private func registerSurface(_ record: CGRecord, title: String, app: NativeApp,
                                 association: SurfaceAssociation?) throws -> [String: Any] {
        let slot = WindowSlot(app: app, id: record.id)
        let previous = associatedSurfaces[slot]
        let sameAssociation: Bool
        if let previous, let association {
            sameAssociation = previous.ownerPID == association.ownerPID && previous.ownerBirth == association.ownerBirth
                && previous.client.matches(association.client)
        } else { sameAssociation = previous == nil && association == nil }
        let target = try (sameAssociation ? windows[slot] : nil)
            ?? NativeTarget(app: app, nativeID: record.id, generation: nextGeneration())
        windows[slot] = target
        registeredTitles[slot] = title
        associatedSurfaces[slot] = association
        return ["target": target.json, "title": title, "bounds": record.coordinates, "onscreen": record.onscreen]
    }

    private func reconcileWindowBindings() {
        // Compare only final target generations. A scoped bind leaves other
        // slots present, so their valid observations/AX roots remain usable.
        semanticWindows = currentWindowBindings(semanticWindows, windows: windows) { $0.target }
        registeredTitles = registeredTitles.filter { windows[$0.key] != nil }
        observations = currentWindowBindings(observations, windows: windows) { $0.target }
    }

    private func bindWindow(_ request: [String: Any], _ context: RequestContext) throws -> [String: Any] {
        let app = try NativeApp(request["app"])
        let rawID = try integer(request["native_id"], "native_id")
        guard rawID > 0, rawID <= UInt64(CGWindowID.max) else {
            throw failure("invalid_request", "Invalid selected window identity")
        }
        let id = CGWindowID(rawID)
        let insetSheet = request["inset_sheet"] as? Bool == true
        return try readInventorySnapshot(app, context) { current in
            let source = try cgWindowRows(current.deadline, only: id)
            let selected = try selectedSurfaceCandidate(source, id: id, pid: app.pid, requireAssociation: insetSheet,
                birth: { try current.startStamp($0) },
                associate: { record -> AssociatedRoot? in
                    guard let root = try associatedClientRoot(record, app: app, current),
                          !insetSheet || root.insetSheet else { return nil }
                    return root
                },
                refresh: { try cgWindowRows(current.deadline, only: $0) })
            let (_, baseCoverage) = try surfaceInventory(source, pid: app.pid)
            var coverage = baseCoverage
            coverage["scope"] = "selected_surface"
            coverage["associated_count"] = selected.association != nil && selected.record.pid != app.pid ? 1 : 0
            coverage["association_complete"] = false
            coverage["association_probe_failures"] = 0
            coverage["association_error_codes"] = [Int32]()
            try current.verify(app)
            try current.deadline.check()
            var association = selected.association.map {
                SurfaceAssociation(ownerPID: selected.record.pid, ownerBirth: $0.birth, client: $0.root)
            }
            let slot = WindowSlot(app: app, id: id)
            if association == nil, selected.record.pid == app.pid, let retained = windows[slot],
               let clientMenu = associatedSurfaces[slot] {
                // A scoped bind must not erase a client menu's proven AX root
                // merely because its backing surface has the same PID.
                _ = try validateSurface(retained, current)
                association = clientMenu
            }
            let row = try self.registerSurface(selected.record, title: selected.title, app: app, association: association)
            self.reconcileWindowBindings()
            return ["windows": [row], "coverage": coverage]
        }
    }

    private func listWindowsSnapshot(_ app: NativeApp, _ context: RequestContext) throws -> [String: Any] {
        try context.verify(app)
        let registeredApps = Set(windows.keys.map(\.app)).union(enabledApps.keys)
        var departed: Set<NativeApp> = []
        for owner in registeredApps where try context.hasExited(owner) { departed.insert(owner) }
        windows = windows.filter { !departed.contains($0.key.app) }
        enabledApps = enabledApps.filter { !departed.contains($0.key) }
        if let validation = backgroundValidation, departed.contains(validation.target.app) { backgroundValidation = nil }
        let allSource = try cgWindowRows(context.deadline)
        // optionAll includes hidden windows but does not promise z-order.
        // Only optionOnScreenOnly documents front-to-back ordering.
        guard let visibleSource = CGWindowListCopyWindowInfo([.optionOnScreenOnly,.excludeDesktopElements],0) as? [[String:Any]] else {
            throw failure("windows_unavailable", "Cannot establish visible app layering")
        }
        // A just-created visible window may not be in the earlier optionAll
        // snapshot. Prefer the newer visible records without losing hidden ones.
        let source = mergeWindowInventoryRows(all: allSource, visible: visibleSource)
        try context.deadline.check()
        var (candidates, coverage) = try surfaceInventory(source, pid: app.pid, resolve: { record in
            try exactSurfaceRecord(cgWindowRows(context.deadline, only: record.id), expected: record)
        })
        var associated: [CGWindowID: SurfaceAssociation] = [:]
        var associationErrors: [Int32] = []
        let onScreen = visibleSource.compactMap(cgRecord).filter(\.onscreen)
        // Optional attribution can capture other surfaces to establish pixel
        // ownership. A passive inventory only lists proven client windows.
        if !dtwPassiveReads, dtwAccessibilityGranted(request: true),
           let firstOwned = onScreen.firstIndex(where: { $0.pid == app.pid }) {
            // Associated sheets/menus are in front of their client window. Do
            // not probe unrelated hidden windows or applications behind it.
            // AppKit popup menus can own their CG surface in the client process
            // without appearing in AXWindows. Reuse the live AX/pixel proof of
            // service-owned menus for the frontmost same-process menu as well.
            let attributionCandidates = [onScreen[firstOwned]] + onScreen.prefix(firstOwned).filter { $0.pid != app.pid }
            for record in attributionCandidates {
                guard let birth = try context.startStamp(record.pid) else { continue }
                let (candidate, probeError) = try unprovenAssociationProbe(check: {
                    guard !dtwInputStopping() else { throw failure("native_stopping", "Window discovery was cancelled") }
                    try context.deadline.check()
                    try context.verify(app)
                }, read: {
                    try associatedClientRoot(record, app: app, context, proofScope: .inventory)
                })
                if let probeError {
                    associationErrors.append(probeError)
                    // Stop this optional phase after its first unavailable proof.
                    // More unrelated AX reads must not consume the entire call
                    // budget and discard already proven same-process surfaces.
                    break
                }
                guard let root = candidate, try context.startStamp(record.pid) == birth,
                      let live = try exactSurfaceRecord(cgWindowRows(context.deadline, only: record.id), expected: record),
                      live.bounds == record.bounds else { continue }
                let sameProcess = record.pid == app.pid
                if sameProcess, !root.insetSheet,
                   try axAttribute(root.element, kAXRoleAttribute, context.deadline) as? String != kAXMenuRole { continue }
                let alreadyListed = candidates.contains(where: { $0.0.id == record.id })
                if sameProcess && !alreadyListed { continue }
                guard associated[record.id] == nil,
                      !alreadyListed || sameProcess else {
                    throw failure("target_changed", "Associated surface identity duplicated during enumeration; list windows again")
                }
                associated[record.id] = SurfaceAssociation(ownerPID: record.pid, ownerBirth: birth, client: root)
                if !alreadyListed {
                    candidates.append((live, String((source.first { ($0[kCGWindowNumber as String] as? UInt32) == record.id }?[kCGWindowName as String] as? String ?? "").prefix(512))))
                }
            }
        }
        coverage["scope"] = "application_and_proven_associated_surfaces"
        // The coverage contract adds this count to the same-process inventory.
        // A client-owned menu gains an AX root, not an additional CG row.
        coverage["associated_count"] = associated.values.filter { $0.ownerPID != app.pid }.count
        coverage["association_complete"] = false
        coverage["association_probe_failures"] = associationErrors.count
        coverage["association_error_codes"] = associationErrors
        coverage["accessibility_available"] = dtwAccessibilityGranted()
        guard candidates.count <= 128 else { throw failure("window_limit", "More than 128 system window surfaces") }
        try context.verify(app)
        let active = Set(candidates.map { WindowSlot(app: app, id: $0.0.id) })
        windows = windows.filter { $0.key.app.pid != app.pid || ($0.key.app == app && active.contains($0.key)) }
        associatedSurfaces = associatedSurfaces.filter { windows[$0.key] != nil }
        // AX focus is an optional routing hint, never a surface ownership proof.
        // Omnibox/tooltip surfaces can be in front without receiving keys.
        var keyboardWindow: CGWindowID?
        var decorations: Set<CGWindowID> = []
        var modalReceivers: Set<CGWindowID> = []
        if !candidates.isEmpty && dtwAccessibilityGranted() {
            // This receiver selects subsequent keyboard payloads. It is not
            // an advisory decoration scan: sharing its former 100 ms budget
            // could silently redirect keys to a newly opened visual overlay.
            // Resolve focus first, with the existing bounded input-readiness
            // budget; auxiliary AX classification keeps its own short budget.
            let focusDeadline = context.deadline.limited(to: ProcessInfo.processInfo.systemUptime + 2)
            let application = AXUIElementCreateApplication(app.pid)
            do {
                if let focused = try nativeFocusedWindow(application, pid: app.pid, deadline: focusDeadline) {
                    let id = try axWindowID(focused, focusDeadline)
                    if candidates.contains(where: { $0.0.id == id }) { keyboardWindow = id }
                    else if let proxy = associated.first(where: { $0.value.client.insetSheet && CFEqual($0.value.root, focused) }) {
                        keyboardWindow = proxy.key
                    }
                    else if !source.contains(where: { ($0[kCGWindowNumber as String] as? UInt32) == id }),
                            try cgWindowRows(context.deadline, only: id).compactMap(cgRecord)
                                .contains(where: { $0.id == id && $0.pid == app.pid }) {
                        throw failure("window_inventory_changed", "A newly focused owned window appeared after the WindowServer snapshot")
                    }
                }
            } catch let error as NativeFailure where ["ax_unavailable", "window_unproven", "focus_unproven", "deadline_exceeded"].contains(error.code) {
                try context.deadline.check()
                try context.verify(app)
            }
            let hintDeadline = context.deadline.limited(to: ProcessInfo.processInfo.systemUptime + 0.1)
            do {
                // AXWindows can retain the parent while a descendant sheet has
                // its own CG surface. Its existing ancestry/owner proof also
                // supplies the routing hint; do not hide it behind its parent.
                for (id, association) in associated {
                    if try nativeModalKeyboardReceiver(association.root, deadline: hintDeadline) {
                        modalReceivers.insert(id)
                    }
                }
                let roots = try semanticWindowRoots(application, hintDeadline)
                for root in roots.prefix(128) {
                    guard let id = try? axWindowID(root, hintDeadline),
                          candidates.contains(where: { $0.0.id == id && $0.0.pid == app.pid }) else { continue }
                    if try nativeModalKeyboardReceiver(root, deadline: hintDeadline) { modalReceivers.insert(id) }
                    if try sharingIndicatorSurface(root,
                        role: { try axAttribute($0, kAXRoleAttribute, hintDeadline) as? String },
                        identifier: { try axAttribute($0, kAXIdentifierAttribute, hintDeadline) as? String },
                        description: { try axAttribute($0, kAXDescriptionAttribute, hintDeadline) as? String },
                        title: { try axAttribute($0, kAXTitleAttribute, hintDeadline) as? String },
                        children: { try axList($0, kAXChildrenAttribute, limit: 2, hintDeadline) }) {
                        decorations.insert(id)
                    }
                }
            } catch let error as NativeFailure where ["ax_unavailable", "window_unproven", "focus_unproven", "deadline_exceeded"].contains(error.code) {
                // A local hint timeout or unreadable AX must not poison CG reads.
                try context.deadline.check()
                try context.verify(app)
            }
        }
        var rows: [[String: Any]] = []
        for (record, title) in candidates {
            var row = try registerSurface(record, title: title, app: app, association: associated[record.id])
            row["scene"] = ["bounds": record.coordinates,
                            "rank": visibleSource.firstIndex { ($0[kCGWindowNumber as String] as? UInt32) == record.id } ?? (visibleSource.count + (source.firstIndex { ($0[kCGWindowNumber as String] as? UInt32) == record.id } ?? source.count))]
            if let keyboardWindow {
                var scene = row["scene"] as! [String: Any]
                scene["keyboard_focused"] = record.id == keyboardWindow
                row["scene"] = scene
            }
            if modalReceivers.contains(record.id) {
                var scene = row["scene"] as! [String: Any]
                scene["keyboard_modal"] = true
                row["scene"] = scene
            }
            if decorations.contains(record.id) {
                var scene = row["scene"] as! [String: Any]
                scene["semantic_candidate"] = false
                scene["keyboard_focused"] = false
                row["scene"] = scene
            }
            rows.append(row)
        }
        // Associated AX root replacement can keep the CG ID/owner while making
        // a new generation above. Retire caches against those final targets,
        // never against the old slot contents before generation assignment.
        reconcileWindowBindings()
        return ["windows": rows, "coverage": coverage]
    }

    private func probeWindowState(_ request: [String: Any], _ context: RequestContext) throws -> [String: Any] {
        let target = try NativeTarget(request["target"])
        guard let value = request["state"] as? String, let desired = ScopedWindowCondition(rawValue: value) else {
            throw failure("invalid_request", "Unsupported window condition")
        }
        let slot = WindowSlot(app: target.app, id: target.nativeID)
        guard windows[slot] == target else { throw failure("stale_window", "Window condition requires its registered target") }
        func check() throws {
            guard !dtwInputStopping() else { throw failure("native_stopping", "Window condition read was cancelled") }
            try context.deadline.check()
            try verifyWindowWaitApp(target.app, desired: desired, context)
        }
        try check()
        // The Runtime condition deadline only controls another probe. This
        // complete read retains its original call budget, including scoped SCK
        // helpers, which are reaped before the reply and any inter-probe wait.
        do {
            let result = try windowStateSnapshot(target, desired: desired, context)
            try check()
            return result
        } catch let error as NativeFailure {
            if let reason = try windowProbeFailureReason(error, checkCaller: check) {
                return ["status":"pending", "reason":reason]
            }
            throw error
        }
    }

    private func verifyWindowWaitApp(_ app: NativeApp, desired: ScopedWindowCondition,
                                     _ context: RequestContext) throws {
        guard desired == .closed else { try context.verify(app); return }
        try verifyWindowWaitProcess(expected: app.generation, stamp: context.startStamp(app.pid),
            gone: { kill(app.pid, 0) == -1 && errno == ESRCH }, verifyLive: { try context.verify(app) })
        try context.deadline.check()
    }

    private func windowStateSnapshot(_ target: NativeTarget, desired: ScopedWindowCondition,
                                     _ context: RequestContext) throws -> [String: Any] {
        let slot = WindowSlot(app: target.app, id: target.nativeID)
        let association = associatedSurfaces[slot]
        let ownerPID = association?.ownerPID ?? target.app.pid
        let ownerBirth = association?.ownerBirth ?? target.app.generation
        func checkOwner() throws {
            if desired == .closed {
                try verifyWindowWaitProcess(expected: ownerBirth, stamp: context.startStamp(ownerPID),
                    gone: { kill(ownerPID, 0) == -1 && errno == ESRCH }, verifyLive: {})
            } else if try context.startStamp(ownerPID) != ownerBirth {
                throw failure("stale_window", "Present window owner birth identity changed")
            }
        }
        try checkOwner()
        let present = try exactWindowPresent(cgWindowRows(context.deadline, only: target.nativeID),
                                             id: target.nativeID, owner: ownerPID)
        try verifyWindowWaitApp(target.app, desired: desired, context)
        try checkOwner()
        if !present {
            if desired == .closed {
                windows.removeValue(forKey: slot)
                associatedSurfaces.removeValue(forKey: slot)
                semanticWindows.removeValue(forKey: slot)
                observations = observations.filter { $0.value.target != target }
                return ["status":"closed"]
            }
            throw failure("target_changed", "Anchor window closed before the requested condition was proven")
        }
        if desired == .closed { return ["status":"pending", "reason":"window_present"] }
        guard dtwAccessibilityGranted(request: true) else { let error = dtwPermissionError("accessibility")
            throw failure("permission_required", error["message"] as! String, details: error["details"] as? [String: Any]) }
        let anchor = try validate(target, context, input: desired == .unblocked)
        guard anchor.cg.onscreen else { return ["status":"pending", "reason":"window_not_visible"] }
        if desired == .unblocked {
            let kind = try windowConditionKind(anchor.element, context.deadline)
            return ["status":"matched", "kind":kind, "relation":"same_window",
                    "windows":[["target":target.json, "title":anchor.title, "onscreen":true]]]
        }
        let application = AXUIElementCreateApplication(target.app.pid)
        var roots = try semanticWindowRoots(application, context.deadline)
        if !roots.contains(where: { CFEqual($0, anchor.element) }) { roots.append(anchor.element) }
        var related: [(root: AXUIElement, kind: String, relation: String)] = []
        for root in roots where !CFEqual(root, anchor.element) {
            guard try axPID(root, context.deadline) == target.app.pid else {
                throw failure("modal_state_unproven", "Modal root belongs to another AX application")
            }
            let kind = try windowConditionKind(root, context.deadline)
            guard kind != "window" else { continue }
            if try axAncestor(root, is: anchor.element, context.deadline) {
                related.append((root, kind, "child_modal"))
            } else if try !axAncestor(anchor.element, is: root, context.deadline),
                      let parent = axElement(try axAttribute(root, kAXParentAttribute, context.deadline)),
                      CFEqual(parent, application), try axPID(parent, context.deadline) == target.app.pid {
                // This is an AX-proven application-modal relation, never a
                // guessed relationship based on an empty title or CG ordering.
                related.append((root, kind, "application_modal"))
            }
        }
        let terminal = try terminalModalRoots(related, equal: { CFEqual($0.root, $1.root) },
            descendant: { try axAncestor($0.root, is: $1.root, context.deadline) })
        guard !terminal.isEmpty else { return ["status":"pending", "reason":"dialog_not_present"] }
        var ready: [(root: AXUIElement, kind: String, relation: String, record: CGRecord,
                     title: String, association: SurfaceAssociation?)] = []
        var unresolvedSurface = false
        for modal in terminal {
            guard let surface = try windowModalSurface(modal.root, anchor: target, context) else {
                unresolvedSurface = true; continue
            }
            do {
                try requireNoBlockingModal(modal.root, roots: roots, windowID: surface.record.id, context: context)
                let proof = FocusModalContext(phase: .validation, originalTarget: modal.root, checkTarget: {
                    try context.verify(target.app)
                    guard let live = try exactSurfaceRecord(cgWindowRows(context.deadline, only: surface.record.id), expected: surface.record),
                          live.bounds == surface.record.bounds, live.onscreen else {
                        throw failure("target_changed", "Modal surface changed during condition validation")
                    }
                })
                try requireWindowWithoutSheet(modal.root, context, modal: proof)
            } catch let error as NativeFailure where ["target_blocked_by_modal", "unsupported_modal"].contains(error.code) {
                continue
            }
            ready.append((modal.root, modal.kind, modal.relation, surface.record, surface.title, surface.association))
        }
        guard !unresolvedSurface, ready.count == 1, let chosen = ready.first else {
            return ["status":"pending", "reason":unresolvedSurface || ready.isEmpty ? "dialog_not_ready" : "ambiguous_dialog"]
        }
        // Recheck the original anchor and the selected live root/owner. A new
        // ordinary window or another process cannot be adopted as its dialog.
        _ = try validateSurface(target, context)
        guard try axPID(chosen.root, context.deadline) == target.app.pid,
              let live = try exactSurfaceRecord(cgWindowRows(context.deadline, only: chosen.record.id), expected: chosen.record),
              live.bounds == chosen.record.bounds, live.onscreen else {
            throw failure("target_changed", "Dialog changed before publication")
        }
        if let associated = chosen.association,
           try context.startStamp(associated.ownerPID) != associated.ownerBirth {
            throw failure("stale_window", "Associated dialog owner changed before publication")
        }
        let relationStillValid: Bool
        if chosen.relation == "child_modal" {
            relationStillValid = try axAncestor(chosen.root, is: anchor.element, context.deadline)
        } else {
            relationStillValid = try axElement(axAttribute(chosen.root, kAXParentAttribute, context.deadline))
                .map { CFEqual($0, application) } ?? false
        }
        guard relationStillValid else { throw failure("stale_window", "Dialog relation changed before publication") }
        try context.verify(target.app)
        try context.deadline.check()
        let selectedSlot = WindowSlot(app: target.app, id: chosen.record.id)
        if let old = semanticWindows[selectedSlot], !CFEqual(old.element, chosen.root) {
            windows.removeValue(forKey: selectedSlot)
        }
        let row = try registerSurface(live, title: chosen.title, app: target.app, association: chosen.association)
        reconcileWindowBindings()
        if let selected = windows[selectedSlot] {
            semanticWindows[selectedSlot] = RegisteredWindow(target: selected, element: chosen.root)
        }
        return ["status":"matched", "kind":chosen.kind, "relation":chosen.relation, "windows":[row]]
    }

    private func windowConditionKind(_ root: AXUIElement, _ deadline: Deadline) throws -> String {
        let role = try axAttribute(root, kAXRoleAttribute, deadline) as? String
        if role == kAXSheetRole { return "sheet" }
        guard role == kAXWindowRole else { return "window" }
        guard let raw = try axAttribute(root, kAXModalAttribute, deadline),
              CFGetTypeID(raw) == CFBooleanGetTypeID(), let modal = raw as? Bool else {
            throw failure("modal_state_unproven", "Window has no readable Boolean modal state")
        }
        return modal ? "dialog" : "window"
    }

    private func windowModalSurface(_ root: AXUIElement, anchor: NativeTarget, _ context: RequestContext) throws
        -> (record: CGRecord, title: String, association: SurfaceAssociation?)? {
        let id = try axWindowID(root, context.deadline)
        if id != anchor.nativeID {
            let rows = try cgWindowRows(context.deadline, only: id)
            if !rows.isEmpty {
                guard let selected = try readyModalSurface(rows, id: id) else { return nil }
                if selected.pid == anchor.app.pid {
                    return (selected, String((rows[0][kCGWindowName as String] as? String ?? "").prefix(512)), nil)
                }
            }
        }
        // Some client AX roots describe a service-owned backing surface, while
        // AXWindowID names the logical parent. Geometry only narrows candidates;
        // fresh public AX ancestry + visible pixel proof must return THIS root.
        guard let rect = try axRect(root, context.deadline) else { return nil }
        let rows = try cgWindowRows(context.deadline)
        let candidates = rows.compactMap(cgRecord).filter {
            $0.id != anchor.nativeID && $0.onscreen && associatedGeometry(rect, $0.bounds)
        }
        guard candidates.count <= 128 else { throw failure("window_limit", "Modal backing surface candidates exceed the supported limit") }
        var proven: [(record: CGRecord, title: String, association: SurfaceAssociation?)] = []
        for candidate in candidates {
            guard let birth = try context.startStamp(candidate.pid),
                  let associatedRoot = try associatedClientRoot(candidate, app: anchor.app, context),
                  CFEqual(associatedRoot.element, root),
                  try context.startStamp(candidate.pid) == birth,
                  let live = try exactSurfaceRecord(cgWindowRows(context.deadline, only: candidate.id), expected: candidate),
                  live.bounds == candidate.bounds, live.onscreen else { continue }
            let title = String((rows.first { ($0[kCGWindowNumber as String] as? UInt32) == live.id }?[kCGWindowName as String] as? String ?? "").prefix(512))
            proven.append((live, title, SurfaceAssociation(ownerPID: live.pid, ownerBirth: birth, client: associatedRoot)))
        }
        return proven.count == 1 ? proven[0] : nil
    }

    fileprivate func validateSurface(_ target: NativeTarget, _ context: RequestContext,
                                     associationScope: AssociationProofScope = .full) throws -> CGRecord {
        let slot = WindowSlot(app: target.app, id: target.nativeID)
        guard windows[slot] == target else { throw failure("stale_window", "Surface was not registered in this worker generation") }
        try context.verify(target.app)
        let records = try cgWindowRows(context.deadline, only: target.nativeID).compactMap(cgRecord)
            .filter { $0.id == target.nativeID }
        let association = associatedSurfaces[slot]
        guard records.count == 1, let record = records.first,
              record.pid == (association?.ownerPID ?? target.app.pid) else {
            windows.removeValue(forKey: slot)
            semanticWindows.removeValue(forKey: slot)
            observations = observations.filter { $0.value.target != target }
            throw failure("target_changed", "WindowServer no longer proves the requested surface owner")
        }
        if let association {
            guard try retainedAssociationMatches(association.client, ownerBirth: association.ownerBirth,
                birth: { try context.startStamp(association.ownerPID) },
                root: { try associatedClientRoot(record, app: target.app, context, proofScope: associationScope) },
                equal: { $0.matches($1) }) else {
                throw failure("stale_window", "Associated surface owner or public AX client relation changed; list windows again")
            }
        }
        try context.verify(target.app)
        return record
    }

    private func surfaceOwner(_ target: NativeTarget) -> [String: Any] {
        let associated = associatedSurfaces[WindowSlot(app: target.app, id: target.nativeID)]
        return ["pid": associated?.ownerPID ?? target.app.pid,
                "generation": associated?.ownerBirth ?? target.app.generation]
    }

    private func isInsetSheet(_ target: NativeTarget) -> Bool {
        associatedSurfaces[WindowSlot(app: target.app, id: target.nativeID)]?.client.insetSheet == true
    }

    private func inputFramework(_ target: NativeTarget, _ context: RequestContext) throws -> String {
        guard let owner = try context.app(target.app.pid), owner.app == target.app else {
            throw failure("app_changed", "Input application incarnation changed")
        }
        let bundle = URL(fileURLWithPath: owner.metadata.path)
        let frameworks = bundle.appendingPathComponent("Contents/Frameworks")
        let known = ["Electron Framework.framework", "Chromium Framework.framework",
                     "Google Chrome Framework.framework", "Google Chrome Beta Framework.framework",
                     "Google Chrome Dev Framework.framework", "Google Chrome Canary Framework.framework",
                     "Microsoft Edge Framework.framework", "Brave Browser Framework.framework"]
        if known.contains(where: { FileManager.default.fileExists(atPath: frameworks.appendingPathComponent($0).path) }) {
            return "chromium"
        }
        if ["QtCore.framework", "Qt6Core.framework", "QtGui.framework"].contains(where: {
            FileManager.default.fileExists(atPath: frameworks.appendingPathComponent($0).path)
        }) { return "qt" }
        let info = Bundle(url: bundle)?.infoDictionary ?? [:]
        if info["NSPrincipalClass"] as? String == "NSApplication"
            || info["NSMainNibFile"] is String || info["NSMainStoryboardFile"] is String { return "appkit" }
        return "unknown"
    }

    fileprivate func validate(_ target: NativeTarget, _ context: RequestContext,
                              input: Bool = true, phase: FocusValidationPhase = .validation,
                              originalTarget: AXUIElement? = nil,
                              associationScope: AssociationProofScope = .full) throws -> CandidateWindow {
        try readInventorySnapshot(target.app, context) { snapshot in
            try validateSnapshot(target, snapshot, input: input, phase: phase,
                                 originalTarget: originalTarget, associationScope: associationScope)
        }
    }

    private func validateSnapshot(_ target: NativeTarget, _ context: RequestContext,
                                  input: Bool, phase: FocusValidationPhase,
                                  originalTarget: AXUIElement?, associationScope: AssociationProofScope) throws -> CandidateWindow {
        let slot = WindowSlot(app: target.app, id: target.nativeID)
        let record = try validateSurface(target, context, associationScope: associationScope)
        guard dtwAccessibilityGranted(request: true) else { let error = dtwPermissionError("accessibility")
            throw failure("permission_required", error["message"] as! String, details: error["details"] as? [String: Any]) }
        let associated = associatedSurfaces[slot]
        func controlCandidate() throws -> CandidateWindow? {
            guard associated == nil,
                  let control = try standaloneTextControl(target, record: record, deadline: context.deadline) else { return nil }
            if let retained = semanticWindows[slot], !CFEqual(retained.element, control) {
                throw failure("stale_observation", "Focused native text control changed; observe again")
            }
            try context.verify(target.app)
            semanticWindows[slot] = RegisteredWindow(target: target, element: control)
            return CandidateWindow(cg: record, element: control, title: "")
        }
        var current: [AXUIElement]
        do { current = try semanticWindowRoots(AXUIElementCreateApplication(target.app.pid), context.deadline, requestedID: target.nativeID) }
        catch let original as NativeFailure {
            if original.attributeFailure?.name == kAXWindowsAttribute,
               let error = original.attributeFailure?.error,
               [AXError.cannotComplete, .attributeUnsupported, .noValue].contains(error),
               let candidate = try controlCandidate() { return candidate }
            throw original
        }
        if let associated, !current.contains(where: { CFEqual($0, associated.root) }) {
            current.append(associated.root)
        }
        func matchesSurface(_ element: AXUIElement) throws -> Bool {
            if let associated { return CFEqual(element, associated.root) }
            return try axWindowID(element, context.deadline) == target.nativeID
        }
        func supportedRoot(_ element: AXUIElement) throws -> Bool {
            if let associated {
                return try CFEqual(element, associated.root) && axPID(element, context.deadline) == target.app.pid
            }
            return try ordinaryWindow(element, pid: target.app.pid, deadline: context.deadline)
        }
        func checkOriginalTarget() throws {
            guard phase == .postRaise else { return }
            // Prove the retained target root first. A replacement target AX
            // object must never be mistaken for an expired auxiliary popup.
            guard let originalTarget, current.contains(where: { CFEqual($0, originalTarget) }) else {
                throw failure("stale_observation", "Target AX root changed during focus establishment")
            }
            let targetStillValid = try readModalSnapshot(phase: phase, scope: .targetRoot, isTarget: true, read: {
                try matchesSurface(originalTarget) && supportedRoot(originalTarget)
            })
            guard targetStillValid else {
                throw failure("stale_observation", "Target AX root identity changed during focus establishment")
            }
        }
        try checkOriginalTarget()
        let modal = FocusModalContext(phase: phase, originalTarget: originalTarget, checkTarget: {
            guard !dtwInputStopping() else { throw failure("native_stopping", "Native input admission is closing") }
            _ = try self.validateSurface(target, context, associationScope: associationScope)
            try checkOriginalTarget()
        })
        var matched: [AXUIElement] = []
        for element in current {
            do {
                if try matchesSurface(element) { matched.append(element) }
            } catch let error as NativeFailure where error.code == "window_unproven" { continue }
        }
        guard matched.count == 1, let element = matched.first else {
            if let candidate = try controlCandidate() { return candidate }
            throw failure("semantic_window_unavailable",
                          matched.isEmpty ? "No AX window is proven for this system surface" : "Multiple AX windows match this system surface",
                          details: ["ax_matches": matched.count])
        }
        let ordinary = try readModalSnapshot(phase: phase, scope: .targetRoot, isTarget: true, read: {
            try supportedRoot(element)
        })
        guard ordinary else {
            if let candidate = try controlCandidate() { return candidate }
            throw failure("semantic_window_unavailable", "The matching AX window has an unsupported or unreadable role or owner")
        }
        if let retained = semanticWindows[slot], !CFEqual(retained.element, element) {
            throw failure("stale_observation", "AX window identity changed; observe this surface again")
        }
        if input {
            try requireNoBlockingModal(element, roots: current, windowID: target.nativeID, context: context, modal: modal)
            try requireWindowWithoutSheet(element, context, modal: modal)
        }
        try context.verify(target.app)
        try context.deadline.check()
        semanticWindows[slot] = RegisteredWindow(target: target, element: element)
        return CandidateWindow(cg: record, element: element, title: "")
    }

    private func owned(_ element: AXUIElement, by window: AXUIElement,
                       target: NativeTarget, deadline: Deadline) throws -> Bool {
        guard try axPID(element, deadline) == target.app.pid else { return false }
        if let attributed = axElement(try axAttribute(element, kAXWindowAttribute, deadline)) {
            guard try axPID(attributed, deadline) == target.app.pid else { return false }
            if !CFEqual(attributed, window) {
                guard try [kAXSheetRole, kAXMenuRole].contains(axAttribute(window, kAXRoleAttribute, deadline) as? String ?? ""),
                      try axAncestor(window, is: attributed, deadline) else { return false }
            }
        } else if try menuOwned(element, target: target, deadline: deadline) { return true }
        // A sheet is a distinct operation root. Stop at it rather than silently
        // treating a dialog control as a control of its blocked parent window.
        var cursor = element
        for _ in 0..<40 {
            guard try axPID(cursor, deadline) == target.app.pid else { return false }
            if CFEqual(cursor, window) {
                if let associated = associatedSurfaces[WindowSlot(app: target.app, id: target.nativeID)] {
                    return CFEqual(cursor, associated.root)
                }
                return try axWindowID(cursor, deadline) == target.nativeID
            }
            let role = try axAttribute(cursor, kAXRoleAttribute, deadline) as? String
            if [kAXWindowRole, kAXApplicationRole, kAXSheetRole, kAXMenuRole, kAXMenuBarRole].contains(role ?? "") { return false }
            guard let parent = axElement(try axAttribute(cursor, kAXParentAttribute, deadline)) else { return false }
            cursor = parent
        }
        return false
    }

    private func menuDestinationBound(_ target: NativeTarget, deadline: Deadline) throws -> Bool {
        let application = AXUIElementCreateApplication(target.app.pid)
        func windowID(_ attribute: String) throws -> CGWindowID? {
            guard let raw = try axAttribute(application, attribute, deadline) else { return nil }
            guard let window = axElement(raw), try axPID(window, deadline) == target.app.pid else {
                throw failure("focus_unproven", "App menu destination is not an owned AX window")
            }
            return try axWindowID(window, deadline)
        }
        return try menuDestinationMatches(requested: target.nativeID,
            focused: windowID(kAXFocusedWindowAttribute), main: windowID(kAXMainWindowAttribute))
    }

    private func menuOwned(_ element: AXUIElement, target: NativeTarget, deadline: Deadline) throws -> Bool {
        let application = AXUIElementCreateApplication(target.app.pid)
        guard let bar = axElement(try axAttribute(application, kAXMenuBarAttribute, deadline)) else { return false }
        var current = element
        for _ in 0..<40 {
            guard try axPID(current, deadline) == target.app.pid else { return false }
            if CFEqual(current, bar) { return true }
            let role = try axAttribute(current, kAXRoleAttribute, deadline) as? String
            if [kAXWindowRole, kAXSheetRole, kAXApplicationRole].contains(role ?? "") { return false }
            guard let parent = axElement(try axAttribute(current, kAXParentAttribute, deadline)) else { return false }
            current = parent
        }
        return false
    }


    // CUA input/ax_actions.rs (96b18ccd): select the nearest collection
    // container, not its label. Copyright (c) 2026 Cua AI, Inc., MIT.
    // DTW additionally requires writable selection and retains the exact
    // container with the observed label; no pointer fallback follows a write.
    private func selectionContainer(_ element: AXUIElement, role: String, window: AXUIElement,
                                    target: NativeTarget, deadline: Deadline) throws -> AXUIElement? {
        let containers = ["AXRow", "AXCell", "AXListItem", "AXImage"]
        guard (containers + [kAXTextFieldRole, kAXStaticTextRole]).contains(role) else { return nil }
        var cursor = element
        var seen: [AXUIElement] = []
        for _ in 0..<8 {
            guard !seen.contains(where: { CFEqual($0, cursor) }) else { return nil }
            seen.append(cursor)
            let currentRole = try axAttribute(cursor, kAXRoleAttribute, deadline) as? String ?? ""
            if containers.contains(currentRole),
               try axAttribute(cursor, kAXSelectedAttribute, deadline) is Bool {
                try deadline.prepare(cursor)
                var writable = DarwinBoolean(false)
                let status = AXUIElementIsAttributeSettable(cursor, kAXSelectedAttribute as CFString, &writable)
                try deadline.check()
                if status == .success && writable.boolValue,
                   try owned(cursor, by: window, target: target, deadline: deadline) { return cursor }
                if ![.success, .attributeUnsupported, .noValue].contains(status) {
                    throw failure("ax_unavailable", "Collection selection writability unavailable",
                                  attributeFailure: AXAttributeFailure(name: kAXSelectedAttribute, error: status))
                }
            }
            if CFEqual(cursor, window) { return nil }
            guard let parent = axElement(try axAttribute(cursor, kAXParentAttribute, deadline)) else { return nil }
            cursor = parent
        }
        return nil
    }

    private func pressCapability(_ element: AXUIElement, role: String, enabled: Bool?, window: AXUIElement,
                                 target: NativeTarget, deadline: Deadline,
                                 declaredActions: (() throws -> [String])? = nil) throws -> NativePressCapability? {
        guard ![kAXWindowRole, kAXApplicationRole].contains(role), enabled != false,
              try owned(element, by: window, target: target, deadline: deadline) else { return nil }
        if enabled == true,
           let container = try selectionContainer(element, role: role, window: window, target: target, deadline: deadline) {
            return .selection(container)
        }
        let press = try (declaredActions?() ?? actions(element, deadline)).contains(kAXPressAction) && enabled == true
        let textReceiver = try textInputReceiver(role: role) {
            try settable(element, role: role, enabled: enabled == true, window: window, target: target, deadline: deadline)
        }
        return try textPressCapability(textReceiver: textReceiver, press: press) {
            try deadline.prepare(element)
            var writable = DarwinBoolean(false)
            let result = AXUIElementIsAttributeSettable(element, kAXFocusedAttribute as CFString, &writable)
            try deadline.check()
            if result == .attributeUnsupported || result == .noValue { return false }
            guard result == .success else {
                throw failure("ax_unavailable", "Control focus writability unavailable",
                              attributeFailure: AXAttributeFailure(name: kAXFocusedAttribute, error: result))
            }
            return writable.boolValue
        }
    }

    private func settable(_ element: AXUIElement, role: String, enabled: Bool, window: AXUIElement,
                          target: NativeTarget, deadline: Deadline) throws -> Bool {
        guard enabled, supportsStringValueEditing(role),
              try owned(element, by: window, target: target, deadline: deadline),
              try axAttribute(element, kAXValueAttribute, deadline) is String else { return false }
        try deadline.prepare(element)
        var settable = DarwinBoolean(false)
        let result = AXUIElementIsAttributeSettable(element, kAXValueAttribute as CFString, &settable)
        try deadline.check()
        if result == .attributeUnsupported || result == .noValue { return false }
        guard result == .success else {
            traceSemanticFailure(["operation":"attribute_settable", "attribute":kAXValueAttribute, "ax_error":result.rawValue])
            throw failure("ax_unavailable", "AXValue writability unavailable")
        }
        return settable.boolValue
    }

    private func protectedLocatorField(_ element: AXUIElement, _ deadline: Deadline) throws -> Bool {
        if try axAttribute(element, kAXSubroleAttribute, deadline) as? String == kAXSecureTextFieldSubrole {
            return true
        }
        guard let protected = try axAttribute(element, "AXProtectedContent", deadline) else { return false }
        return CFGetTypeID(protected) != CFBooleanGetTypeID() || (protected as? Bool) != false
    }

    private func regionElementProof(_ element: AXUIElement, root: AXUIElement, target: NativeTarget,
                                    region: CGRect, bounds: CGRect, deadline: Deadline) throws -> RegionElementProof<AXUIElement>? {
        guard let rect = try axRect(element, deadline) else {
            throw failure("geometry_unavailable", "Region candidate has no finite native geometry")
        }
        var viewports: [(AXUIElement, CGRect)] = []
        var cursor = element
        var visited: [AXUIElement] = []
        for _ in 0..<40 {
            guard try axPID(cursor, deadline) == target.app.pid,
                  !visited.contains(where: { CFEqual($0, cursor) }) else {
                throw failure("stale_observation", "Region candidate ancestry changed")
            }
            if CFEqual(cursor, root) {
                guard visibleRegionIntersection(element: rect, region: region, viewports: viewports.map { $0.1 }) != nil else { return nil }
                return RegionElementProof(region: region, window: bounds, element: rect, viewports: viewports)
            }
            visited.append(cursor)
            guard let role = try axAttribute(cursor, kAXRoleAttribute, deadline) as? String else {
                throw failure("geometry_unavailable", "Region ancestor role is unavailable; clipping cannot be proven")
            }
            if role == kAXScrollAreaRole {
                guard let viewport = try axRect(cursor, deadline) else {
                    throw failure("geometry_unavailable", "Region scroll viewport has no finite native geometry")
                }
                viewports.append((cursor, viewport))
            }
            guard let parent = axElement(try axAttribute(cursor, kAXParentAttribute, deadline)) else {
                throw failure("stale_observation", "Region candidate left its original root")
            }
            cursor = parent
        }
        throw failure("stale_observation", "Region ancestor proof exceeds its bounded scope")
    }

    private func validateRegionElement(_ element: NativeElement, root: AXUIElement, target: NativeTarget,
                                       bounds: CGRect, deadline: Deadline) throws {
        guard let expected = element.regionProof else { return }
        do {
            guard expected.window == bounds,
                  let current = try regionElementProof(element.element, root: root, target: target,
                    region: expected.region, bounds: bounds, deadline: deadline),
                  expected.matches(current, equal: CFEqual) else {
                throw failure("stale_observation", "Region element or its scroll viewport moved or changed; observe the region again")
            }
        } catch let error as NativeFailure where error.code == "geometry_unavailable"
            || error.attributeFailure?.error == .invalidUIElement {
            throw failure("stale_observation", "Region element or viewport geometry is no longer available; observe again")
        }
    }

    private func proveLocatorTitle(_ title: String, root: AXUIElement, target: NativeTarget,
                                   deadline: Deadline, initial: Bool = false) throws {
        let rows = try cgWindowRows(deadline, only: target.nativeID)
        guard rows.count == 1, let record = cgRecord(rows[0]),
              record.id == target.nativeID, record.pid == target.app.pid,
              try axWindowID(root, deadline) == target.nativeID,
              try axAttribute(root, kAXRoleAttribute, deadline) as? String == kAXWindowRole,
              try locatorTitleMatches(title, surface: rows[0][kCGWindowName as String] as? String,
                    accessible: axAttribute(root, kAXTitleAttribute, deadline) as? String) else {
            throw failure(initial ? "selector_unproven" : "scope_changed",
                          "The complete native window title and AX window could not be confirmed")
        }
    }

    private func proveLocatorLineage(_ child: AXUIElement, in observation: NativeObservation,
                                     deadline: Deadline) throws {
        guard let scope = observation.locatorScope else { return }
        guard try locatorLineage(child, container: scope.container?.element, root: observation.root,
                                 equal: CFEqual, parent: { current in
            guard try axPID(current, deadline) == observation.target.app.pid,
                  let role = try axAttribute(current, kAXRoleAttribute, deadline) as? String,
                  ![kAXWindowRole, kAXApplicationRole, kAXSheetRole, kAXMenuRole, kAXMenuBarRole].contains(role)
            else { return nil }
            return axElement(try axAttribute(current, kAXParentAttribute, deadline))
        }) else {
            throw failure("scope_changed", "The retained control left its named container or window")
        }
    }

    private func proveLocatorScope(_ observation: NativeObservation, child: NativeElement? = nil,
                                   deadline: Deadline) throws {
        guard let scope = observation.locatorScope else { return }
        do {
            if let window = scope.window {
                try proveLocatorTitle(window.title, root: observation.root, target: observation.target, deadline: deadline)
                try window.requireSame(root: observation.root, title: window.title,
                    document: locatorDocument(axAttribute(observation.root, kAXDocumentAttribute, deadline)),
                    equal: CFEqual)
            }
            if let child {
                try scope.proveChild(nameIncomplete: child.nameIncomplete, lineage: {
                    try self.proveLocatorLineage(child.element, in: observation, deadline: deadline)
                }, identity: {
                    try self.validateRetainedName(child, deadline: deadline)
                })
            }
            if let container = scope.container {
                guard try owned(container.element, by: observation.root, target: observation.target, deadline: deadline) else {
                    throw failure("scope_changed", "The named container left its observed window")
                }
                // Check the business label last. Virtualized rows can change it
                // in place while retaining both the AX group and the button.
                try validateRetainedName(container, deadline: deadline)
            }
        } catch let error as NativeFailure where error.code == "target_changed"
            || error.attributeFailure?.error == .invalidUIElement {
            throw failure("scope_changed", "The retained locator identity, role or name changed; observe again")
        }
    }

    private func discoveryPage(_ observation: inout NativeObservation,
                               binding: String, context: RequestContext) throws -> [String: Any] {
        let window = try validate(observation.target, context, input: false)
        guard CFEqual(window.element, observation.root) else {
            throw failure("target_changed", "Discovery root was replaced")
        }
        try proveLocatorScope(observation, deadline: context.deadline)
        if observation.locatorScope == nil, let scoped = observation.discoveryRoot,
           try !owned(scoped, by: window.element, target: observation.target, deadline: context.deadline) {
            throw failure("stale_observation", "Discovery subtree or menu left its original scope")
        }
        let region: CGRect?
        if observation.query.scope["kind"] as? String == "region" {
            guard try scrollRect(observation.query.scope["bounds"], "source window") == window.cg.bounds else {
                throw failure("stale_observation", "Region source window moved; capture again")
            }
            region = try scrollRect(observation.query.scope["rect"], "region")
        } else { region = nil }
        // Cooperative page budget is separate from the enclosing RPC deadline.
        // A stuck AX provider is still terminated by the parent worker owner.
        let pageDeadline = context.deadline.limited(to: ProcessInfo.processInfo.systemUptime + 0.75)
        var rows: [NativeElement] = []
        // Reserve the array delimiters and one optional focus hint before
        // packing rows. Rust enforces the same 12 KiB cap on the final page.
        var bytes = 2 + #","focused":true"#.utf8.count
        var work = 0
        func rowBytes(_ row: NativeElement) throws -> Int {
            try JSONSerialization.data(withJSONObject: row.json).count + 1
        }
        if let buffered = observation.buffered {
            rows.append(buffered)
            observation.elements.append(buffered)
            bytes += try rowBytes(buffered)
            observation.buffered = nil
        }
        pageLoop: while !observation.pending.isEmpty && rows.count < observation.query.limit && work < 256 {
            if ProcessInfo.processInfo.systemUptime >= pageDeadline.uptime { break }
            if observation.visits >= 8_192 || observation.elements.count >= 4_096 || observation.edges >= 32_768 {
                observation.note("scan_limit")
                observation.pending.removeAll()
                break
            }
            work += 1
            let frame = observation.pending.removeLast()
            switch frame {
            case let .node(element, depth, attempt):
                guard observation.enter(element) else { continue }
                var scheduledChildren = false
                var nodeRole = "unknown"
                do {
                    guard try axPID(element, pageDeadline) == observation.target.app.pid else {
                        observation.note("ownership_unproven")
                        continue
                    }
                    let rawRole = try axAttribute(element, kAXRoleAttribute, pageDeadline)
                    let role = discoveryRole(rawRole, filtered: observation.query.role != nil, reason: &observation.reason)
                    nodeRole = semanticRole(role)
                    if !CFEqual(element, observation.root), [kAXSheetRole, kAXWindowRole].contains(role) { continue }
                    if !observation.menuScope,
                       [kAXMenuRole, kAXMenuBarRole].contains(role),
                       !CFEqual(element, observation.root) { continue }
                    if let region, role == kAXScrollAreaRole {
                        var viewport: CGRect?
                        do { viewport = try axRect(element, pageDeadline) }
                        catch let error as NativeFailure where error.code == "ax_unavailable" {
                            // Pruning is optional. Unavailable geometry takes the
                            // full traversal; matching descendants still need a
                            // complete ancestor clipping proof before publication.
                        }
                        if regionExcludesScrollContents(role: role, bounds: viewport, region: region) { continue }
                    }
                    if role == kAXGroupRole, depth == 1,
                       try axChildCount(element, pageDeadline, required: false) == 0 {
                        observation.note("content_unproven")
                    }
                    if (role.isEmpty || role == kAXUnknownRole), depth <= 4,
                       try axChildCount(element, pageDeadline, required: false) == 0 {
                        observation.note("unsupported_semantic_tree")
                    }
                    let descendantRoot = depth == 0 && observation.locatorScope?.container != nil
                    let requireChildren = discoveryRequiresChildren(role,
                        filtered: observation.query.role != nil || observation.locatorScope != nil,
                        descendantRoot: descendantRoot)
                    observation.pending.append(.children(element, depth, 0, nil, nil, required: requireChildren))
                    scheduledChildren = true
                    // Public subtree discovery includes its root. A locator
                    // scoped to a named container must consider descendants only.
                    if descendantRoot { continue }
                    let subrole = [kAXButtonRole, kAXRadioButtonRole].contains(role)
                        ? try axAttribute(element, kAXSubroleAttribute, pageDeadline) as? String : nil
                    let normalizedRole = semanticRole(role, subrole: subrole)
                    // A nonmatching parent is still traversed. Expensive name,
                    // value and pressability reads are needed only for matches.
                    if let required = observation.query.role, required != normalizedRole { continue }
                    var textMatch = NativeNodeTextMatch(matched: observation.query.text == nil)
                    var truncated = Set<String>()
                    func text(_ attribute: String) throws -> String? {
                        let value = try axAttribute(element, attribute, pageDeadline)
                        guard let text = (value as? String) ?? (value as? NSNumber)?.stringValue else { return nil }
                        if let needle = observation.query.text {
                            textMatch.inspect(text, needle: needle, budget: &observation.textSearchBudget)
                            try pageDeadline.check()
                        }
                        let preview = text.unicodeScalars.prefix(257)
                        if preview.count > 256 { truncated.insert(attribute) }
                        return String(String.UnicodeScalarView(preview.prefix(256)))
                    }
                    let title = try text(kAXTitleAttribute)
                    let protected = try observation.locatorScope != nil && supportsStringValueEditing(role)
                        && protectedLocatorField(element, pageDeadline)
                    let value = try protected ? nil : text(kAXValueAttribute)
                    let descriptionRead = try optionalDescription { try text(kAXDescriptionAttribute) }
                    if descriptionRead.unavailable && !textMatch.matched { observation.note("node_unavailable") }
                    let nameIncomplete = title?.isEmpty == false
                        ? truncated.contains(kAXTitleAttribute)
                        : descriptionRead.unavailable || truncated.contains(kAXDescriptionAttribute)
                    let fields = SemanticTextFields(role: role, title: title, value: value,
                        description: descriptionRead.text, subrole: subrole)
                    textMatch.includePreview(fields, needle: observation.query.text)
                    guard textMatch.matched else {
                        if textMatch.incomplete { observation.note("text_limit") }
                        continue
                    }
                    // Only possible text/role matches need a visible-region
                    // proof. A native scroll viewport clips its descendants;
                    // this is not WindowServer occlusion or pixel evidence.
                    let regionProof: RegionElementProof<AXUIElement>?
                    if let region {
                        regionProof = try regionElementProof(element, root: observation.root,
                            target: observation.target, region: region, bounds: window.cg.bounds, deadline: pageDeadline)
                        guard regionProof != nil else { continue }
                    } else { regionProof = nil }
                    let rawEnabled = try axAttribute(element, kAXEnabledAttribute, pageDeadline)
                    let enabled: Bool? = rawEnabled.flatMap {
                        CFGetTypeID($0) == CFBooleanGetTypeID() ? ($0 as? Bool) : nil
                    }
                    // Advisory support only. Press performs full modal, current
                    // ownership and enabled-state checks immediately before input.
                    var declared: [String]?
                    func currentActions() throws -> [String] {
                        if let declared { return declared }
                        let names = try actions(element, pageDeadline)
                        declared = names
                        return names
                    }
                    var press = try pressCapability(element, role: role, enabled: enabled,
                                                 window: window.element, target: observation.target,
                                                 deadline: pageDeadline, declaredActions: currentActions)
                    // No selection of a parent row or focus-only substitute.
                    if observation.locatorScope != nil, press?.directlyPressable != true { press = nil }
                    var menuActions: [String] = []
                    if enabled == true, !observation.menuScope, ![kAXMenuRole, kAXMenuItemRole, kAXMenuBarItemRole].contains(role),
                       let names = try declared ?? (press != nil ? currentActions() : nil) {
                        if names.contains(kAXShowMenuAction) { menuActions.append("showMenu") }
                        if role == kAXPopUpButtonRole, names.contains(kAXShowMenuAction),
                           try !webTextValueControl(element, root: window.element, target: observation.target, deadline: pageDeadline) {
                            menuActions.append("selectOption")
                        }
                    }
                    let row = NativeElement(id: UInt64(observation.elements.count + 1), identity: try semanticIdentity(element), element: element,
                                            label: fields.label, role: normalizedRole, name: fields.name,
                                            nameIncomplete: nameIncomplete, value: fields.value,
                                            valueTruncated: truncated.contains(kAXValueAttribute),
                                            enabled: enabled, pressCapability: press,
                                            canSetValue: try !protected && (observation.locatorScope == nil || !truncated.contains(kAXValueAttribute))
                                                && settable(element, role: role, enabled: enabled == true, window: window.element, target: observation.target, deadline: pageDeadline),
                                            menuActions: menuActions, regionProof: regionProof)
                    let size = try rowBytes(row)
                    if bytes + size > 12 * 1_024 {
                        observation.buffered = row
                        break
                    }
                    rows.append(row)
                    observation.elements.append(row)
                    bytes += size
                } catch {
                    traceSemanticFailure(["operation":"node", "role":nodeRole, "depth":depth,
                                          "code":(error as? NativeFailure)?.code ?? "internal"])
                    if let native = error as? NativeFailure, native.code == "deadline_exceeded",
                       ProcessInfo.processInfo.systemUptime < context.deadline.uptime, attempt == 0 {
                        // Yield rather than lose the node at a page boundary.
                        // One fresh-page retry is enough to distinguish boundary
                        // pressure from an individually unresponsive node.
                        if scheduledChildren { observation.pending.removeLast() }
                        observation.deferVisit(element)
                        observation.pending.append(.node(element, depth, 1))
                        break pageLoop
                    }
                    // One unreadable/changing node must not hide other branches.
                    // The saved child frame, if any, is visited on a later page.
                    observation.note((error as? NativeFailure)?.code == "geometry_unavailable" ? "geometry_unavailable" : "node_unavailable")
                }
            case let .children(element, depth, index, expectedCount, previous, required):
                do {
                    let count = try axChildCount(element, pageDeadline, required: required)
                    if let expectedCount, expectedCount != count { observation.note("tree_changed") }
                    guard index < count else { continue } // Includes count == 0.
                    guard depth < 64 else { observation.note("depth_limit"); continue }
                    // Overlap one element to detect common insertion/reorder
                    // races. AX has no cross-page snapshot guarantee; even a
                    // successful walk is explicitly a live traversal.
                    let start = previous == nil ? index : index - 1
                    var children = try axChildRange(element, index: start,
                                                     count: min(16 + (index - start), count - start), pageDeadline)
                    if let previous {
                        if !CFEqual(children[0], previous) { observation.note("tree_changed") }
                        children.removeFirst()
                    }
                    guard !children.isEmpty else { observation.note("tree_changed"); continue }
                    observation.edges += children.count
                    guard observation.pending.count + children.count + 1 <= 256 else {
                        observation.note("frontier_limit")
                        observation.pending.removeAll()
                        break
                    }
                    observation.pending.append(.children(element, depth, index + children.count, count,
                                                         children.last, required: required))
                    observation.pending.append(contentsOf: children.reversed().map { .node($0, depth + 1, 0) })
                } catch {
                    if let native = error as? NativeFailure, native.code == "deadline_exceeded",
                       ProcessInfo.processInfo.systemUptime < context.deadline.uptime {
                        observation.pending.append(frame)
                        break pageLoop
                    }
                    observation.note("children_unavailable")
                }
            }
            if observation.buffered != nil { break }
        }
        let final = try validate(observation.target, context, input: false)
        guard CFEqual(final.element, observation.root) else {
            throw failure("target_changed", "Discovery root changed during page construction")
        }
        if observation.locatorScope == nil, let scoped = observation.discoveryRoot,
           try !owned(scoped, by: final.element, target: observation.target, deadline: context.deadline) {
            throw failure("stale_observation", "Discovery subtree or menu changed during page construction")
        }
        for row in rows {
            try proveLocatorLineage(row.element, in: observation, deadline: context.deadline)
            try validateRegionElement(row, root: final.element, target: observation.target,
                                      bounds: final.cg.bounds, deadline: context.deadline)
        }
        try proveLocatorScope(observation, deadline: context.deadline)
        try context.deadline.check()
        let hasMore = !observation.pending.isEmpty || observation.buffered != nil
        // One optional focus sample per page, never a per-row AX query.
        // This is a hint for the model. Typing requires a fresh exact match.
        let focused = rows.isEmpty ? nil : try? axElement(axAttribute(
            AXUIElementCreateApplication(observation.target.app.pid), kAXFocusedUIElementAttribute,
            context.deadline.limited(to: ProcessInfo.processInfo.systemUptime + 0.05)))
        var elements = rows.map(\.json)
        if let focused, let index = rows.firstIndex(where: { CFEqual($0.element, focused) }) {
            elements[index]["focused"] = true
        }
        return ["target": observation.target.json, "binding": binding, "elements": elements,
                "discovery": ["has_more": hasMore, "complete": !hasMore && observation.reason == nil,
                              "reason": observation.reason as Any? ?? NSNull(), "visited": observation.visits]]
    }

    private func focusReadinessCurrent(_ scope: ForegroundInput, _ deadline: Deadline) throws -> Bool {
        guard !dtwInputStopping() else { throw failure("native_stopping", "Semantic materialization was cancelled") }
        try deadline.check()
        guard let current = foregroundInput, current.activationEpoch == scope.activationEpoch,
              current.target == scope.target else { return false }
        return try ownsForegroundInput(scope, deadline, traceStage: "semantic.foreground_readiness")
    }

    private func consumeFocusReadiness(_ target: NativeTarget, shellOnly: Bool, complete: Bool,
                                       _ deadline: Deadline) throws -> (ForegroundInput, TimeInterval)? {
        guard let scope = foregroundInput, scope.target == target else { return nil }
        var opportunity = scope.semanticReadiness
        // NativeStore's lock covers this call. Publish consumption even when a
        // current-focus read throws; never recreate a missing input scope.
        defer { foregroundInput?.semanticReadiness = opportunity }
        guard let until = try opportunity.consume(shellOnly: shellOnly, complete: complete,
            now: ProcessInfo.processInfo.systemUptime, deadline: deadline.uptime, audit: { until in
                try self.focusReadinessCurrent(scope, deadline.limited(to: until))
            }) else { return nil }
        return (scope, until)
    }

    // Source: CUA 0.38.0 AX enablement. Opt-in is process-scoped, but readiness
    // is sampled for every new query. No bundle-name classifier or whole-page
    // loading assertion is used. Unknown custom leaves remain explicitly partial.
    private func prepareSemantics(_ target: NativeTarget, _ context: RequestContext,
                                  materializationUntil: TimeInterval? = nil) throws -> String? {
        _ = try validateSurface(target, context)
        guard dtwAccessibilityGranted(request: true) else { let error = dtwPermissionError("accessibility")
            throw failure("permission_required", error["message"] as! String, details: error["details"] as? [String: Any]) }
        let enablementCached = enabledApps[target.app] != nil
        let enablement = try semanticEnablement(passive: dtwPassiveReads, cached: enabledApps[target.app]) {
            let application = AXUIElementCreateApplication(target.app.pid)
            try context.deadline.prepare(application)
            let manualAttemptedAt = ProcessInfo.processInfo.systemUptime
            var result = AXUIElementSetAttributeValue(application, "AXManualAccessibility" as CFString, kCFBooleanTrue)
            let manualResult = result.rawValue
            let manual = result == .success
            var enhancedResult: Int32?
            var enhancedAttemptedAt: TimeInterval?
            if result != .success {
                let attemptedAt = ProcessInfo.processInfo.systemUptime
                try context.deadline.prepare(application)
                result = AXUIElementSetAttributeValue(application, "AXEnhancedUserInterface" as CFString, kCFBooleanTrue)
                enhancedResult = result.rawValue
                if result == .success { enhancedAttemptedAt = attemptedAt }
            }
            try context.deadline.check()
            // These application opt-ins are optional capabilities. Their AX
            // errors say nothing about ordinary window/tree readability. The
            // actual reads below still prove permission, identity and coverage.
            try context.verify(target.app)
            let enablement = SemanticEnablement(manual: manual, manualResult: manualResult,
                                                manualAttemptedAt: manual ? manualAttemptedAt : nil,
                                                enhancedResult: enhancedResult, enhancedAttemptedAt: enhancedAttemptedAt)
            enabledApps[target.app] = enablement
            return enablement
        }
        let started = ProcessInfo.processInfo.systemUptime
        // Keep the first successful Manual poke's clock in the birth-keyed
        // cache. Reading another window/query never restarts its debounce.
        let manualUntil = enablement.manualAttemptedAt.map { $0 + semanticReadinessBudget }
        let manualWaitUntil = semanticMaterializationUntil(attemptedAt: enablement.manualAttemptedAt, now: started)
        var until = min(context.deadline.uptime, started + semanticReadinessBudget,
                        materializationUntil ?? .greatestFiniteMagnitude, manualWaitUntil ?? .greatestFiniteMagnitude)
        // An expired attempt still classifies a fresh, complete shell as
        // unproven. Only its remaining time can extend a readonly wait; later
        // queries scan once without another poke or a restarted budget.
        var readiness = context.deadline.limited(to: until)
        var foregroundReadiness: ForegroundInput?
        var samples = 0
        var probedEmptyRoots: [AXUIElement] = []
        var last: [[String: Any]] = []
        var lastPending = false
        var lastManualShellPending = false
        var waitedOnReady = false
        var lastFlags: [String: Bool] = [:]
        var lastScanTruncated = false
        let tracing = ProcessInfo.processInfo.environment["DTW_AX_READINESS_TRACE"] == "1"
        func trace(_ decision: String) {
            guard tracing else { return }
            let value: [String: Any] = ["decision":decision, "samples":samples,
                "elapsed_ms":Int((ProcessInfo.processInfo.systemUptime-started)*1000),
                "manual_opt_in":enablement.manual,
                "enablement_cached":enablementCached,
                "manual_setter_result":enablement.manualResult as Any? ?? NSNull(),
                "enhanced_setter_result":enablement.enhancedResult as Any? ?? NSNull(),
                "materialization_recheck":materializationUntil != nil,
                "foreground_readiness":foregroundReadiness != nil,
                "readiness_flags":lastFlags, "scan_truncated":lastScanTruncated, "nodes":last]
            if let data = try? JSONSerialization.data(withJSONObject: value, options: [.sortedKeys]) {
                FileHandle.standardError.write(Data("dtw_semantic_readiness ".utf8) + data + Data("\n".utf8))
            }
        }
        func materializationPending(until: TimeInterval?, populated: Bool = false) throws -> Bool {
            try semanticMaterializationPending(until: until,
                now: ProcessInfo.processInfo.systemUptime, populated: populated, check: {
                    guard !dtwInputStopping() else { throw failure("native_stopping", "Semantic materialization was cancelled") }
                    try context.deadline.check()
                })
        }
        do {
            while ProcessInfo.processInfo.systemUptime < until {
                _ = try materializationPending(until: manualUntil ?? materializationUntil)
                let window = try validate(target, context, input: false)
                // Breadth-first and bounded: inspect container roots before a
                // wide toolbar's descendants. Healthy providers stay paged;
                // count/range failures use the capped compatibility copy.
                var queue: [(AXUIElement, Int, String, Bool)] = [(window.element, 0, "", false)]
                var index = 0
                var sample = SemanticReadinessSample()
                last = []
                lastScanTruncated = false
                while index < queue.count && index < 400 {
                    let (element, depth, parentRole, parentDecoration) = queue[index]; index += 1
                    let role = try axAttribute(element, kAXRoleAttribute, readiness) as? String ?? ""
                    var decoration = parentDecoration
                    if (manualUntil != nil || dtwPassiveReads) && role == kAXButtonRole && !decoration {
                        let value = try axAttribute(element, kAXSubroleAttribute, readiness)
                        guard value == nil || value is String else {
                            throw failure("ax_unavailable", "Native window decoration subrole was not a string")
                        }
                        decoration = semanticWindowDecoration(role: role, subrole: value as? String)
                    }
                    let count = try axChildCount(element, readiness, required: false)
                    sample.add(role: role, children: count, depth: depth, parentRole: parentRole, decoration: decoration)
                    var node: [String: Any] = ["role":role,"children":count,"depth":depth,"parent":parentRole,
                                             "window_decoration":decoration]
                    // Count alone may expose a remote WebKit placeholder. Read
                    // one actual child slot to ask the provider to materialize
                    // this exact content root; never copy the entire child array.
                    if role == kAXGroupRole, depth == 1, parentRole == kAXWindowRole, count == 0,
                       !probedEmptyRoots.contains(where: { CFEqual($0, element) }) {
                        probedEmptyRoots.append(element)
                        try readiness.prepare(element)
                        var child: CFArray?
                        let result = AXUIElementCopyAttributeValues(element, kAXChildrenAttribute as CFString, 0, 1, &child)
                        try readiness.check()
                        node["child_probe_error"] = result.rawValue
                        node["child_probe_count"] = child.map(CFArrayGetCount) ?? 0
                    }
                    if last.count < 32 { last.append(node) }
                    if role == "AXWebArea" && count > 0 { break }
                    if depth < 10 && role != kAXMenuBarRole && count > 0 {
                        var offset = 0
                        let admitted = min(count, max(0, 400-queue.count))
                        if admitted < count { lastScanTruncated = true }
                        while offset < admitted {
                            let children = try axChildRange(element, index: offset, count: min(16, admitted-offset), readiness)
                            queue.append(contentsOf: children.map { ($0, depth+1, role, decoration) }); offset += children.count
                        }
                    } else if depth >= 10 && role != kAXMenuBarRole && count > 0 {
                        lastScanTruncated = true
                    }
                }
                if index >= 400 && index < queue.count { lastScanTruncated = true }
                lastFlags = ["populated_web_area":sample.populatedWebArea,
                    "empty_web_area":sample.emptyWebArea, "shallow_unknown":sample.shallowUnknown,
                    "empty_content_group":sample.emptyContentGroup, "shell_only":sample.shellOnly]
                samples += 1
                _ = try materializationPending(until: manualUntil, populated: sample.populatedWebArea)
                let sampledAt = ProcessInfo.processInfo.systemUptime
                var decision = sample.decision(manualOptIn: enablement.manual,
                    elapsed: sampledAt-started,
                    materializationRemaining: manualUntil.map { $0-sampledAt }, scanComplete: !lastScanTruncated,
                    passive: dtwPassiveReads)
                lastPending = decision != .ready
                // Expiry during this final sample must not turn an observed
                // shell into ready. Preserve the attempt even at zero budget.
                lastManualShellPending = manualUntil != nil && !lastScanTruncated && sample.shellOnly
                if decision == .emptyContent, lastManualShellPending, foregroundReadiness == nil,
                   let (scope, opportunityUntil) = try consumeFocusReadiness(target,
                       shellOnly: sample.shellOnly, complete: !lastScanTruncated, context.deadline) {
                    foregroundReadiness = scope
                    until = min(until, opportunityUntil)
                    readiness = context.deadline.limited(to: until)
                }
                if foregroundReadiness != nil, lastManualShellPending {
                    decision = sample.decision(manualOptIn: enablement.manual, elapsed: sampledAt-started,
                        materializationRemaining: until-ProcessInfo.processInfo.systemUptime, scanComplete: true)
                }
                // A fresh ready tree does not depend on foreground. Only
                // additional waiting needs the still-owned exact scope.
                if let scope = foregroundReadiness, decision == .pending, samples > 1,
                   try !focusReadinessCurrent(scope, readiness) {
                    trace("foreground_readiness_lost")
                    return "content_unproven"
                }
                lastPending = decision != .ready
                waitedOnReady = try decision == .ready && materializationPending(until: materializationUntil,
                    populated: sample.populatedWebArea)
                if samples == 1 { trace(waitedOnReady ? "materialization_pending" : decision.rawValue) }
                switch decision {
                case .ready:
                    if waitedOnReady { break }
                    if samples > 1 { trace("ready") }
                    return nil
                case .opaque: trace("unsupported_semantic_tree"); return "unsupported_semantic_tree"
                case .emptyContent: trace("content_unproven"); return "content_unproven"
                case .pending: break
                }
                CFRunLoopRunInMode(.defaultMode, min(0.05, max(0, until-ProcessInfo.processInfo.systemUptime)), false)
            }
        } catch let error as NativeFailure where error.code == "deadline_exceeded" {
            try context.deadline.check()
        }
        _ = try materializationPending(until: manualUntil ?? materializationUntil)
        try context.deadline.check()
        if lastManualShellPending {
            trace("content_unproven")
            return "content_unproven"
        }
        // This bounded second look does not require web content in a native
        // window. A still-readable, genuinely empty native tree remains valid.
        if materializationUntil != nil && (waitedOnReady || samples == 0) {
            trace("materialization_window_elapsed")
            return nil
        }
        trace(lastPending ? "semantic_not_ready" : "probe_budget_exhausted")
        throw failure("semantic_not_ready", "Native accessibility roots remained unproven within the readiness budget; capture remains available")
    }

    private func observe(_ request: [String: Any], _ context: RequestContext) throws -> [String: Any] {
        let target = try NativeTarget(request["target"])
        traceSemanticFailure(["operation":"observe_start", "window":target.nativeID])
        let query = try NativeQuery(request["query"])
        let source: RetainedSubtree<NativeElement, AXUIElement>?
        let sourceInMenu: Bool
        let kind = query.scope["kind"] as? String
        var locatorScope: NativeLocatorScope?
        if kind == "subtree" || kind == "descendants" {
            guard let binding = query.scope["binding"] as? String,
                  let prior = observations[binding], prior.target == target,
                  let retained = prior.elements.first(where: { $0.id == (try? integer(query.scope["element"], "scope.element")) }) else {
                throw failure("stale_observation", "Subtree source reference is no longer retained")
            }
            source = RetainedSubtree(element: retained, root: prior.root)
            sourceInMenu = prior.menuScope
            if kind == "descendants" {
                guard prior.query.isWindowScope, !prior.menuScope,
                      prior.pending.isEmpty, prior.buffered == nil, prior.reason == nil,
                      !retained.nameIncomplete, retained.name?.isEmpty == false else {
                    throw failure("selector_unproven", "Named container needs a complete window query and name")
                }
                locatorScope = NativeLocatorScope(window: prior.locatorScope?.window, container: retained)
            }
        } else {
            source = nil
            sourceInMenu = false
        }
        guard observations.count < 8 else {
            throw failure("registry_exhausted", "At most eight live semantic queries may be retained")
        }
        semanticWindows.removeValue(forKey: WindowSlot(app: target.app, id: target.nativeID))
        let readinessReason = query.scope["kind"] as? String == "menu" ? nil : try prepareSemantics(target, context)
        let window = try validate(target, context, input: false)
        if kind == "named_window" {
            guard let title = registeredTitles[WindowSlot(app: target.app, id: target.nativeID)] else {
                throw failure("selector_unproven", "Named window has no registered title")
            }
            try proveLocatorTitle(title, root: window.element, target: target, deadline: context.deadline, initial: true)
            let document = try locatorDocument(axAttribute(window.element, kAXDocumentAttribute, context.deadline))
            if query.scope["after_press"] as? Bool == true {
                guard let pinned = pressedWindow, pinned.target == target else {
                    throw failure("scope_changed", "No original press window is retained")
                }
                try pinned.window.requireSame(root: window.element, title: title, document: document, equal: CFEqual)
            }
            locatorScope = NativeLocatorScope(window: LocatorWindow(root: window.element, title: title,
                                                                    document: document), container: nil)
        }
        let root: AXUIElement
        if query.scope["kind"] as? String == "menu" {
            guard let bar = axElement(try axAttribute(AXUIElementCreateApplication(target.app.pid), kAXMenuBarAttribute, context.deadline)),
                  try axPID(bar, context.deadline) == target.app.pid else {
                throw failure("semantic_menu_unavailable", "The application has no proven AX menu bar")
            }
            root = bar
        } else if let source {
            let source = try source.checkedElement(in: window.element, equal: CFEqual)
            try validateRegionElement(source, root: window.element, target: target,
                                      bounds: window.cg.bounds, deadline: context.deadline)
            guard try owned(source.element, by: window.element, target: target, deadline: context.deadline) else {
                throw failure("stale_observation", "Subtree source left the original window")
            }
            root = source.element
        } else { root = window.element }
        if try sharingIndicatorSurface(window.element,
            role: { try axAttribute($0, kAXRoleAttribute, context.deadline) as? String },
            identifier: { try axAttribute($0, kAXIdentifierAttribute, context.deadline) as? String },
            description: { try axAttribute($0, kAXDescriptionAttribute, context.deadline) as? String },
            title: { try axAttribute($0, kAXTitleAttribute, context.deadline) as? String },
            children: { try axList($0, kAXChildrenAttribute, limit: 2, context.deadline) }) {
            throw failure("non_content_surface", "This native sharing indicator is not application content")
        }
        let binding = UUID().uuidString
        var observation = NativeObservation(target: target, root: window.element, query: query,
                                            discoveryRoot: CFEqual(root, window.element) ? nil : root,
                                            locatorScope: locatorScope,
                                            menuScope: query.scope["kind"] as? String == "menu" || sourceInMenu,
                                            pending: [.node(root, 0, 0)])
        observation.reason = readinessReason
        var page = try discoveryPage(&observation, binding: binding, context: context)
        let complete = observation.pending.isEmpty && observation.buffered == nil && observation.reason == nil
        if query.isWindowScope, let until = emptySemanticRetryUntil(filtered: query.role != nil || query.text != nil,
            complete: complete, matches: observation.elements.count,
            enhancedAttemptedAt: enabledApps[target.app]?.enhancedAttemptedAt,
            now: ProcessInfo.processInfo.systemUptime) {
            let reason = try prepareSemantics(target, context, materializationUntil: until)
            let refreshed = try validate(target, context, input: false)
            if locatorScope != nil && !CFEqual(refreshed.element, window.element) {
                throw failure("scope_changed", "The named AX window changed during initial discovery")
            }
            observation = NativeObservation(target: target, root: refreshed.element, query: query,
                                            locatorScope: locatorScope,
                                            pending: [.node(refreshed.element, 0, 0)])
            observation.reason = reason
            page = try discoveryPage(&observation, binding: binding, context: context)
        }
        observations[binding] = observation
        return page
    }

    // A successful sample describes one unrotated display and one unobscured
    // application window. Helpers, sheets and cross-display layouts cannot
    // establish this restricted projection.
    private func visualSample(_ request: [String: Any], _ context: RequestContext) throws -> [String: Any] {
        let target = try NativeTarget(request["target"])
        let record = try validateSurface(target, context)
        let unknown = failure("geometry_unavailable", "A stable visual surface could not be proved")
        guard record.pid == target.app.pid, record.onscreen,
              let ids = request["elements"] as? [Any], ids.count <= 80 else { throw unknown }
        var regions: [[String: Any]] = []
        if let binding = request["binding"] as? String {
            guard let observation = observations[binding], observation.target == target,
                  observation.query.isWindowScope, !observation.menuScope else { throw unknown }
            let window = try validate(target, context, input: false)
            guard CFEqual(window.element, observation.root), window.cg.bounds == record.bounds,
                  try axWindowID(window.element, context.deadline) == target.nativeID,
                  try axAttribute(window.element, kAXRoleAttribute, context.deadline) as? String == kAXWindowRole,
                  try axRect(window.element, context.deadline) == record.bounds else { throw unknown }
            let desktop = AXUIElementCreateSystemWide()
            for raw in ids {
                let id = try integer(raw, "element")
                guard let retained = observation.elements.first(where: { $0.id == id }) else { throw unknown }
                guard retained.role == "button", retained.pressCapability?.directlyPressable == true,
                      !retained.nameIncomplete, retained.name?.isEmpty == false,
                      try !protectedLocatorField(retained.element, context.deadline),
                      try owned(retained.element, by: window.element, target: target, deadline: context.deadline),
                      let proof = try regionElementProof(retained.element, root: window.element, target: target,
                        region: record.bounds, bounds: record.bounds, deadline: context.deadline),
                      record.bounds.contains(proof.element),
                      proof.viewports.allSatisfy({ $0.1.contains(proof.element) }) else { continue }
                try validateRetainedName(retained, deadline: context.deadline)
                let rect = proof.element
                let inset = rect.insetBy(dx: min(2, rect.width / 4), dy: min(2, rect.height / 4))
                let probes = [CGPoint(x: rect.midX, y: rect.midY), CGPoint(x: inset.minX, y: inset.minY),
                              CGPoint(x: inset.maxX, y: inset.minY), CGPoint(x: inset.minX, y: inset.maxY),
                              CGPoint(x: inset.maxX, y: inset.maxY)]
                let visible = try probes.allSatisfy { point in
                    try context.deadline.prepare(desktop)
                    var hit: AXUIElement?
                    guard AXUIElementCopyElementAtPosition(desktop, Float(point.x), Float(point.y), &hit) == .success,
                          let hit, CFEqual(hit, retained.element) else { return false }
                    return true
                }
                if visible {
                    regions.append(["element": id, "bounds": [rect.minX, rect.minY, rect.width, rect.height]])
                }
            }
        } else if !ids.isEmpty { throw unknown }
        try context.deadline.check()
        var displays = [CGDirectDisplayID](repeating: 0, count: 2)
        var count: UInt32 = 0
        guard CGGetActiveDisplayList(2, &displays, &count) == .success, count == 1,
              let display = displays.first, display != 0, CGDisplayRotation(display) == 0,
              let mode = CGDisplayCopyDisplayMode(display), mode.pixelWidth > 0, mode.pixelHeight > 0 else {
            throw failure("visual_display_unproven", "A single unrotated display is required for frame matching")
        }
        let area = CGDisplayBounds(display)
        guard area.contains(record.bounds),
              Double(mode.pixelWidth) / area.width == Double(mode.pixelHeight) / area.height,
              let stack = dtwVisualStackToken(id: record.id, pid: record.pid, bounds: record.bounds,
                    display: area, scale: Double(mode.pixelWidth) / area.width, deadline: context.deadline.uptime) else {
            throw failure("visual_stack_unproven", "Could not prove the window was completely unobscured")
        }
        try context.verify(target.app)
        try context.deadline.check()
        return ["target": target.json, "stack_token": stack, "bounds": record.coordinates,
                "display": display, "display_bounds": [area.minX, area.minY, area.width, area.height],
                "pixel_width": mode.pixelWidth, "pixel_height": mode.pixelHeight, "regions": regions]
    }

    // Optional recovery hints. Restrict to nearby named group ancestors of
    // ambiguous buttons on the same retained window. Never sample AXValue.
    private func groupHints(_ request: [String: Any], _ context: RequestContext) throws -> [String: Any] {
        let target = try NativeTarget(request["target"])
        let empty: [String: Any] = ["target": target.json]
        guard let token = request["binding"] as? String, let page = observations[token],
              page.target == target, page.query.isWindowScope, !page.menuScope,
              let ids = request["elements"] as? [Any], ids.count == 2 else { return empty }
        let window = try validate(target, context, input: false)
        guard CFEqual(window.element, page.root) else { return empty }
        var nodes: [AXUIElement] = []
        for raw in ids {
            let id = try integer(raw, "element")
            guard let item = page.elements.first(where: { $0.id == id }), item.role == "button",
                  !item.nameIncomplete, item.name?.isEmpty == false,
                  try axPID(item.element, context.deadline) == target.app.pid else { return empty }
            try validateRetainedName(item, deadline: context.deadline)
            nodes.append(item.element)
        }
        // Identical intermediate groups ("Row actions") provide no hint.
        // Walk the two group chains together and stop at the first difference.
        for _ in 0..<4 {
            var groups: [String] = []
            for index in nodes.indices {
                guard let group = axElement(try axAttribute(nodes[index], kAXParentAttribute, context.deadline)),
                      try axPID(group, context.deadline) == target.app.pid,
                      try axAttribute(group, kAXRoleAttribute, context.deadline) as? String == kAXGroupRole,
                      try owned(group, by: page.root, target: target, deadline: context.deadline) else { return empty }
                let title = try axAttribute(group, kAXTitleAttribute, context.deadline) as? String
                let name = title?.isEmpty == false ? title : try axAttribute(group, kAXDescriptionAttribute, context.deadline) as? String
                guard let name, !name.isEmpty, name.unicodeScalars.prefix(81).count <= 80 else { return empty }
                groups.append(name)
                nodes[index] = group
            }
            if CFEqual(nodes[0], nodes[1]) { return empty }
            if groups[0] != groups[1] { return ["target": target.json, "groups": groups] }
        }
        return empty
    }

    private func readText(_ request: [String: Any], _ context: RequestContext) throws -> [String: Any] {
        guard let binding = request["binding"] as? String, var observation = observations[binding] else {
            throw failure("stale_observation", "Text source observation is no longer retained")
        }
        let target = try NativeTarget(request["target"])
        let id = try integer(request["element"], "element")
        guard target == observation.target, let retained = observation.elements.first(where: { $0.id == id }) else {
            throw failure("stale_observation", "Text source is not part of this observation")
        }
        let window = try validate(target, context, input: false)
        guard CFEqual(window.element, observation.root),
              try owned(retained.element, by: window.element, target: target, deadline: context.deadline) else {
            throw failure("stale_observation", "Text source object or ancestry changed")
        }
        try validateRegionElement(retained, root: window.element, target: target,
                                  bounds: window.cg.bounds, deadline: context.deadline)
        let snapshot: String
        if let previous = observation.textSnapshots[id] {
            guard try nativeText(retained.element, context.deadline) == previous else {
                observations.removeValue(forKey: binding)
                throw failure("stale_observation", "Text changed between pages; observe and read again")
            }
            snapshot = previous
        } else {
            snapshot = try nativeText(retained.element, context.deadline)
            let retainedUnits = observation.textSnapshots.values.reduce(0) { $0 + ($1 as NSString).length }
            guard retainedUnits + (snapshot as NSString).length <= 2_097_152 else {
                throw failure("resource_limit", "This observation's native text snapshots exceed the 2097152 UTF-16 unit budget; observe a smaller subtree")
            }
        }
        let rawOffset = try integer(request["offset"] ?? 0, "offset")
        let rawLimit = try integer(request["limit"] ?? 4_096, "limit")
        guard let offset = Int(exactly: rawOffset), let limit = Int(exactly: rawLimit) else { throw failure("invalid_request", "Text range exceeds integer bounds") }
        let (text, next) = try textPage(snapshot, offset: offset, limit: limit)
        let final = try validate(target, context, input: false)
        guard CFEqual(window.element, final.element),
              try owned(retained.element, by: final.element, target: target, deadline: context.deadline),
              try nativeText(retained.element, context.deadline) == snapshot else {
            throw failure("stale_observation", "Text or source changed during page construction")
        }
        try validateRegionElement(retained, root: final.element, target: target,
                                  bounds: final.cg.bounds, deadline: context.deadline)
        observation.textSnapshots[id] = snapshot
        observations[binding] = observation
        return ["target": target.json, "text": text, "offset": offset,
                "next_offset": next as Any? ?? NSNull(), "total_length": (snapshot as NSString).length, "unit": "utf16"]
    }

    private func observeNext(_ request: [String: Any], _ context: RequestContext) throws -> [String: Any] {
        guard let binding = request["binding"] as? String,
              var observation = observations.removeValue(forKey: binding) else {
            throw failure("stale_observation", "Discovery query was retired or consumed")
        }
        guard observation.target == (try NativeTarget(request["target"])) else {
            throw failure("target_changed", "Discovery query belongs to another target")
        }
        guard !observation.pending.isEmpty || observation.buffered != nil else {
            throw failure("stale_observation", "Discovery query has no remaining pages")
        }
        let page = try discoveryPage(&observation, binding: binding, context: context)
        observations[binding] = observation
        return page
    }

    // Chrome's macOS renderer can track a different point inside the current
    // foreground document while the real cursor stays over that document.
    private func chromeWebHover(_ target: NativeTarget, point: CGPoint,
                                context: RequestContext) throws -> ChromeWebHover? {
        guard let cursor = CGEvent(source: nil)?.location else { return nil }
        let window = try validate(target, context, input: false)
        guard window.cg.pid == target.app.pid, window.cg.bounds.contains(point),
              window.cg.bounds.contains(cursor),
              try axAttribute(window.element, kAXSubroleAttribute, context.deadline) as? String == kAXStandardWindowSubrole else {
            return nil
        }
        let desktop = AXUIElementCreateSystemWide()
        try context.deadline.prepare(desktop)
        func webArea(at point: CGPoint) throws -> AXUIElement? {
            var hit: AXUIElement?
            guard AXUIElementCopyElementAtPosition(desktop, Float(point.x), Float(point.y), &hit) == .success,
                  let hit else { return nil }
            return try ownedPointerReceiverPath(hit, root: window.element, pid: target.app.pid, deadline: context.deadline)?
                .first(where: { $0.role == "AXWebArea" })?.element
        }
        guard let cursorArea = try webArea(at: cursor), let area = try webArea(at: point),
              CFEqual(cursorArea, area) else { return nil }
        let hasFocus = try windowServerFrontmost(target.app.pid, context.deadline) &&
            focused(target, window.element, context.deadline)
        return ChromeWebHover(point: point, area: area, focused: hasFocus)
    }

    private func focused(_ target: NativeTarget, _ root: AXUIElement, _ deadline: Deadline,
                         traceStage: String? = nil) throws -> Bool {
        try focused(target.app.pid, root,
                    windowID: axWindowID(root, deadline, traceStage: traceStage.map { "\($0).requested" }),
                    deadline, traceStage: traceStage)
    }

    // Parent resolution is only for activation/raise. The exact requested
    // surface remains the focus proof.
    private func activationRoot(_ surface: AXUIElement, pid: Int32, deadline: Deadline,
                                failureCode: String = "focus_unproven") throws -> AXUIElement {
        guard let root = try resolveActivationWindow(surface, pid: pid,
            owner: { try axPID($0, deadline) },
            role: { try axAttribute($0, kAXRoleAttribute, deadline) as? String },
            parent: { axElement(try axAttribute($0, kAXParentAttribute, deadline)) }) else {
            throw failure(failureCode, "Surface has no proven logical application window for activation")
        }
        return root
    }

    private func focused(_ pid: Int32, _ root: AXUIElement?, windowID: CGWindowID,
                         _ deadline: Deadline, traceStage: String? = nil) throws -> Bool {
        try exactInputFocus(expectedPID: pid, focusedApplication: {
            try nativeFocusedApplication(expectedPID: pid, deadline: deadline, traceStage: traceStage)
        }, windowMatches: { app in
            guard let root else {
                throw failure("focus_unproven", "Requested window has no exact AX focus identity")
            }
            guard let window = try nativeFocusedWindow(app, pid: pid, deadline: deadline,
                                                       traceStage: traceStage) else {
                throw missingFocus(.window)
            }
            return try exactFocusedSurface(requested: root, requestedWindow: windowID,
                                           focused: window, equal: CFEqual,
                                           windowID: { try axWindowID($0, deadline,
                                               traceStage: traceStage.map { "\($0).current" }) })
        })
    }

    // A private image comparison predates input. No foreground activation
    // or app-local key-window preparation may replace its receiver.
    private func requireFrameFocus(_ target: NativeTarget, _ window: AXUIElement,
                                   _ context: RequestContext) throws {
        guard try windowServerFrontmost(target.app.pid, context.deadline),
              try focused(target, window, context.deadline) else {
            throw failure("stale_scene", "The checked window must already be the focused receiver")
        }
    }

    private func ownsForegroundInput(_ scope: ForegroundInput, _ deadline: Deadline,
                                   traceStage: String) throws -> Bool {
        if scope.window == nil {
            _ = try validateSurface(scope.target, RequestContext(deadline: deadline))
            return try !focusObserver.invalidated(scope.activationEpoch)
                && windowServerFrontmost(scope.target.app.pid, deadline)
        }
        let started = ProcessInfo.processInfo.systemUptime
        var completed = false
        traceSemanticFailure(["operation":"focus_ownership", "stage":traceStage, "phase":"begin",
                              "remaining_ms":(deadline.uptime - started) * 1_000])
        defer {
            traceSemanticFailure(["operation":"focus_ownership", "stage":traceStage, "phase":"end",
                                  "completed":completed,
                                  "elapsed_ms":(ProcessInfo.processInfo.systemUptime - started) * 1_000,
                                  "remaining_ms":(deadline.uptime - ProcessInfo.processInfo.systemUptime) * 1_000])
        }
        let owned = try foregroundInputStillOwned(app: scope.target.app, windowID: scope.focusWindowID,
            invalidated: { focusObserver.invalidated(scope.activationEpoch) }, focusedApplication: {
                try nativeFocusedApplication(expectedPID: scope.target.app.pid, deadline: deadline,
                                             traceStage: traceStage)
            }, currentWindowID: { app in
                guard let current = try nativeFocusedWindow(app, pid: scope.target.app.pid, deadline: deadline,
                                                            traceStage: traceStage) else {
                    return nil
                }
                return try axWindowID(current, deadline, traceStage: traceStage)
            })
        completed = true
        return owned
    }

    fileprivate func validateVisualInput(_ target: NativeTarget, _ context: RequestContext) throws {
        guard dtwAccessibilityGranted() else {
            let error = dtwPermissionError("accessibility")
            throw failure("permission_required", error["message"] as! String, details: error["details"] as? [String: Any])
        }
        guard let scope = foregroundInput, scope.target == target else {
            throw failure("focus_changed", "Visual foreground admission changed; inspect before another input")
        }
        try requireExecutionForeground(["_execution_foreground": scope.executionScoped], target, context)
        guard try ownsForegroundInput(scope, context.deadline, traceStage: "visual.pixel") else {
            throw failure("focus_changed", "Visual foreground admission changed; inspect before another input")
        }
    }

    private func trackForegroundInput(_ target: NativeTarget, _ window: AXUIElement?, _ context: RequestContext,
                             allowActivation: Bool = true,
                              executionScoped: Bool = false) throws {
        guard !dtwInputStopping() else { throw failure("native_stopping", "Input admission is closing") }
        if !allowActivation {
            guard try windowServerFrontmost(target.app.pid, context.deadline),
                  try window.map({ try focused(target, $0, context.deadline) }) ?? true else {
                throw failure("focus_changed", "Execution foreground changed; activation is forbidden")
            }
        }
        let focusID = try window.map { try axWindowID($0, context.deadline) } ?? target.nativeID
        if let prior = foregroundInput {
            if let continued = try retargetForegroundInput(prior, owned: {
                try ownsForegroundInput(prior, context.deadline, traceStage: "retarget.current_foreground")
            }, retarget: {
                try focusObserver.retarget(prior.activationEpoch, to: target.app.pid,
                                           window: window == nil ? nil : focusID, deadline: context.deadline)
            }, update: { next in
                if next.target != target { next.semanticReadiness.discard() }
                next.target = target; next.window = window; next.focusWindowID = focusID
                next.executionScoped = prior.executionScoped || executionScoped
            }) {
                foregroundInput = continued
                return
            }
            // An external choice ends the old input scope permanently. A later
            // explicit focus starts from the user's new foreground, never the
            // prior target remembered by an earlier focus in this script.
            focusObserver.end(prior.activationEpoch); foregroundInput = nil
        }
        try context.deadline.check()
        let initialPID = dtwFrontProcessPID()
        guard initialPID > 0 else { throw failure("focus_unproven", "Current foreground application is unavailable") }
        let epoch = try focusObserver.begin(initialPID: initialPID, targetPID: target.app.pid,
                                            window: window == nil ? nil : focusID, deadline: context.deadline)
        foregroundInput = ForegroundInput(activationEpoch: epoch, target: target,
            window: window, focusWindowID: focusID, executionScoped: executionScoped)
    }

    private func establishVisualFocus(_ target: NativeTarget, _ context: RequestContext,
                                      allowActivation: Bool, changed: inout Bool) throws -> CGRecord {
        let surface = try validateSurface(target, context)
        guard dtwAccessibilityGranted(request: true) else {
            let error = dtwPermissionError("accessibility")
            throw failure("permission_required", error["message"] as! String, details: error["details"] as? [String: Any])
        }
        guard let scope = foregroundInput, scope.target == target,
              !focusObserver.invalidated(scope.activationEpoch) else {
            throw failure("focus_changed", "Visual input lost its admitted foreground scope")
        }
        if try activationRequired(allowed: allowActivation, isForeground: {
            try windowServerFrontmost(target.app.pid, context.deadline)
        }) {
            guard let _: Bool = try dtwWithInputAdmission({
                try context.deadline.check()
                changed = true
                // A foreign sheet/menu ID cannot be made key in its logical
                // client process. AppKit activation handles that relationship;
                // the following surface/hit proof must still survive it.
                if surface.pid == target.app.pid && !dtwSetVisualFrontProcess(target.app.pid, target.nativeID) {
                    throw failure("focus_failed", "WindowServer did not accept visual foreground activation")
                }
                guard let app = NSRunningApplication(processIdentifier: target.app.pid),
                      app.activate(options: []) else {
                    throw failure("focus_failed", "AppKit did not accept visual application activation")
                }
                return true
            }) else { throw failure("native_stopping", "Native input admission is closed") }
        }
        let until = min(context.deadline.uptime, ProcessInfo.processInfo.systemUptime + 0.75)
        while true {
            try context.deadline.check()
            guard !dtwInputStopping(), !focusObserver.invalidated(scope.activationEpoch) else {
                throw failure("focus_changed", "Foreground changed while admitting visual input")
            }
            let current = try validateSurface(target, context)
            if try windowServerFrontmost(target.app.pid, context.deadline) {
                focusObserver.established(scope.activationEpoch, pid: target.app.pid, window: target.nativeID)
                return current
            }
            guard ProcessInfo.processInfo.systemUptime < until else {
                throw failure("focus_unproven", "Visual application foreground could not be confirmed")
            }
            CFRunLoopRunInMode(.defaultMode, 0.01, false)
        }
    }

    private func establishFocus(_ target: NativeTarget, _ context: RequestContext, changed: inout Bool,
                                request: [String: Any], allowActivation: Bool = true) throws -> CandidateWindow {
        let window = try validate(target, context, phase: .preRaise)
        if try coordinateMenuSurface(role: axAttribute(window.element, kAXRoleAttribute, context.deadline) as? String,
            associated: associatedSurfaces[WindowSlot(app: target.app, id: target.nativeID)] != nil) {
            // The association and real surface owner have just been verified.
            // A menu has no AXWindow to raise; only the existing exact visible-
            // pixel path may proceed, with its own live owner and hit proof.
            throw failure("semantic_window_unavailable", "This associated menu has no AXWindow focus target; use its verified pixel route")
        }
        if !allowActivation {
            guard try windowServerFrontmost(target.app.pid, context.deadline),
                  try focused(target, window.element, context.deadline) else {
                throw failure("focus_changed", "Execution foreground changed; activation is forbidden")
            }
            try trackForegroundInput(target, window.element, context, allowActivation: false)
            guard let scope = foregroundInput, !focusObserver.invalidated(scope.activationEpoch) else {
                throw failure("focus_changed", "Execution foreground proof was invalidated")
            }
            focusObserver.established(scope.activationEpoch, pid: target.app.pid,
                                      window: try axWindowID(window.element, context.deadline))
            return window
        }
        let focusWindow = try activationRoot(window.element, pid: target.app.pid, deadline: context.deadline)
        let focusID = try axWindowID(focusWindow, context.deadline)
        let focusedSurfaceID = try axWindowID(window.element, context.deadline)
        guard let focusRecord = try cgWindows(context.deadline).first(where: { $0.id == focusID }),
              focusRecord.pid == target.app.pid else {
            throw failure("focus_unproven", "Logical focus window has no matching WindowServer owner")
        }
        // CUA can establish app-local key/AX focus without raising a window.
        // AX focus alone cannot short-circuit a physical foreground transition.
        // Only fresh WindowServer and exact AX proof can skip activation.
        func trace(_ phase: String) {
            guard ProcessInfo.processInfo.environment["DTW_AX_READINESS_TRACE"] == "1" else { return }
            let line = "dtw_focus_transition pid=\(target.app.pid) window=\(target.nativeID) activation_window=\(focusID) phase=\(phase)\n"
            FileHandle.standardError.write(Data(line.utf8))
        }
        // Retain the existing epoch even if an external switch invalidated it.
        // Reopening it here would authorize a second activation in the same call.
        if foregroundInput?.target != target {
            try trackForegroundInput(target, window.element, context)
        }
        guard let scope = foregroundInput else { throw failure("focus_unproven", "No admitted focus transition") }
        func checkActivation(requireTarget: Bool) throws {
            try context.verify(target.app)
            let current = try windowServerForegroundPID(context.deadline)
            guard focusObserver.admitsActivation(scope.activationEpoch, from: current),
                  executionFocus.map({ executionFocusObserver.admitsActivation($0.activationEpoch, from: current) }) != false,
                  !requireTarget || current == target.app.pid else {
                throw failure("focus_changed", "Foreground changed during focus preparation")
            }
        }
        let appInFront = try windowServerFrontmost(target.app.pid, context.deadline)
        if appInFront, try focused(target, window.element, context.deadline) {
            guard try windowServerFrontmost(target.app.pid, context.deadline),
                  try focused(target, window.element, context.deadline),
                  try windowServerFrontmost(target.app.pid, context.deadline),
                  !focusObserver.invalidated(scope.activationEpoch) else {
                throw failure("focus_changed", "Foreground changed after the exact in-place target was captured. Refresh the target before continuing")
            }
            try checkActivation(requireTarget: true)
            guard !dtwInputStopping() else { throw failure("native_stopping", "Native input admission is closing") }
            focusObserver.established(scope.activationEpoch, pid: target.app.pid, window: focusedSurfaceID)
            trace("already_at_exact_target")
            return window
        }
        try context.deadline.prepare(focusWindow)
        // Read-only AX preflight is outside admission. The worker's cross-process
        // input owner still covers all focus checks and the ensuing input.
        var unconfirmedRaise: AXError?
        guard let _: Bool = try dtwWithInputAdmission({
            try checkActivation(requireTarget: false)
            // Use CUA's exact-window primitive even when hover starts the
            // execution. App-only activation can leave AppKit without a key
            // window for menu shortcuts later in the same execution.
            trace("front_process_requested")
            let accepted = try locatorFocusEffect(request, changed: &changed) {
                dtwSetFrontProcess(target.app.pid, focusID)
            }
            guard accepted else {
                throw failure("focus_failed", "WindowServer did not accept exact foreground activation")
            }
            trace("front_process_returned")
            try checkActivation(requireTarget: true)
            trace("raise_requested")
            let raiseStarted = ProcessInfo.processInfo.systemUptime
            let raised = try locatorFocusEffect(request, changed: &changed) {
                AXUIElementPerformAction(focusWindow, kAXRaiseAction as CFString)
            }
            traceSemanticFailure(["operation":"focus_raise", "phase":"returned", "pid":target.app.pid,
                "window":target.nativeID, "activation_window":focusID, "ax_error":raised.rawValue,
                "elapsed_ms":(ProcessInfo.processInfo.systemUptime - raiseStarted) * 1_000])
            if raised != .success {
                traceSemanticFailure(["operation":"focus_raise", "phase":"establish", "pid":target.app.pid,
                                      "window":target.nativeID, "activation_window":focusID, "ax_error":raised.rawValue])
            }
            unconfirmedRaise = try activationAfterRaise(raised) {
                try checkActivation(requireTarget: true)
                // WindowServer plus exact AX focus is already sufficient on
                // many apps. Keep Cocoa activation for a receiver still settling.
                let ready: Bool
                do {
                    ready = try focused(target, window.element,
                        context.deadline.limited(to: ProcessInfo.processInfo.systemUptime + 0.1))
                } catch let error as NativeFailure where error.focusAbsence != nil || error.code == "deadline_exceeded" {
                    ready = false
                }
                try checkActivation(requireTarget: true)
                guard !dtwInputStopping() else { throw failure("native_stopping", "Input closed after raising the window") }
                if ready { trace("activation_already_confirmed"); return }
                trace("activate_requested")
                guard let app = NSRunningApplication(processIdentifier: target.app.pid),
                      try locatorFocusEffect(request, changed: &changed, { app.activate(options: []) }) else {
                    throw failure("focus_failed", "Application activation was not accepted")
                }
                trace("activate_returned")
            }
            return true
        }) else { throw failure("native_stopping", "Native input admission is closed") }
        // Do not start another poll after 750ms. A poll already in flight keeps
        // the request's absolute deadline and each AX read's 200ms timeout.
        let until = min(context.deadline.uptime, ProcessInfo.processInfo.systemUptime + 0.75)
        let established = try verifyAfterRaise(unconfirmedRaise) {
            try waitForEstablishedFocus(remaining: {
                until - ProcessInfo.processInfo.systemUptime
            }, check: {
                try context.deadline.check()
                guard !dtwInputStopping() else { throw failure("native_stopping", "Native input admission is closing") }
                try checkActivation(requireTarget: true)
            }, read: {
                trace("post_raise_validate_begin")
                let live: CandidateWindow
                do { live = try validate(target, context, phase: .postRaise, originalTarget: window.element) }
                catch {
                    traceSemanticFailure(["operation":"focus_validation", "phase":"post_raise_failed",
                        "pid":target.app.pid, "window":target.nativeID, "activation_window":focusID,
                        "error":(error as? NativeFailure)?.code ?? "unknown",
                        "attribute":(error as? NativeFailure)?.attributeFailure?.name ?? "",
                        "ax_error":(error as? NativeFailure)?.attributeFailure?.error.rawValue ?? 0])
                    throw error
                }
                trace("post_raise_validate_returned")
                return try focused(target, live.element, context.deadline) ? live : nil
            }, wait: { interval in
                CFRunLoopRunInMode(.defaultMode, interval, false)
            })
        }
        trace("focus_established")
        if let scope = foregroundInput { focusObserver.established(scope.activationEpoch, pid: target.app.pid, window: focusedSurfaceID) }
        return established
    }


    private func executionFamily(_ window: AXUIElement, _ scope: ExecutionFocus, _ deadline: Deadline) throws -> Bool {
        try scope.anchor.matches(window, pid: scope.app.pid, deadline: deadline)
    }

    // Application commands can continue only in the fully proved windowless
    // state after an admitted close. A live-anchor sibling selection and app
    // leave/return still invalidate input ownership.
    private func closedAnchorOwnership(_ scope: ExecutionFocus, _ context: RequestContext,
                                                  requireWindowless: Bool = false) throws -> Bool? {
        guard scope.anchor.id > 0 else { return nil }
        let rows = try cgWindows(context.deadline)
        let oldOnscreen = rows.contains(where: { $0.id == scope.anchor.id && $0.pid == scope.app.pid && $0.onscreen })
        traceSemanticFailure(["operation":"closed_anchor_ownership", "stage":"cg_liveness",
            "anchor":scope.anchor.id, "onscreen":oldOnscreen,
            "scope_invalidated":scope.invalidated,
            "application_invalidated":executionFocusObserver.applicationInvalidated(scope.activationEpoch)])
        guard !oldOnscreen else { return nil }
        // AppKit can retain a closed NSWindow and its offscreen CG record.
        // Offscreen alone is not closure: require the complete live AX inventory
        // to exclude the old root as well, preserving hidden/minimized windows.
        guard let inventory = try listWindows(scope.app, context)["windows"] as? [[String: Any]] else {
            throw failure("focus_unproven", "Closed-anchor inventory is unavailable")
        }
        if requireWindowless, !scope.anchor.hasInput || !inventory.isEmpty { return false }
        let liveIDs = try inventory.map { try NativeTarget($0["target"]).nativeID }
        traceSemanticFailure(["operation":"closed_anchor_ownership", "stage":"live_inventory",
            "anchor":scope.anchor.id, "live_ids":liveIDs, "initial_ids":Array(scope.initialWindowIDs)])
        guard !liveIDs.contains(scope.anchor.id) else { return nil }
        guard !scope.invalidated, !executionFocusObserver.applicationInvalidated(scope.activationEpoch) else { return false }
        try context.verify(scope.app)
        guard let app = try nativeFocusedApplication(expectedPID: scope.app.pid, deadline: context.deadline),
              app.pid == scope.app.pid, app.generation == scope.app.generation else { return false }
        if let window = try nativeFocusedWindow(app.element, pid: scope.app.pid, deadline: context.deadline) {
            if inventory.isEmpty, try nativeWindowlessFocusSurface(window, pid: scope.app.pid, deadline: context.deadline) {
                // Exact local desktop focus is the windowless state, not a window ID.
            } else {
                let root = try activationRoot(window, pid: scope.app.pid, deadline: context.deadline)
                let id = try axWindowID(root, context.deadline)
                guard scope.anchor.hasInput,
                      rows.contains(where: { $0.id == id && $0.pid == scope.app.pid }) else { return false }
            }
        } else {
            guard inventory.isEmpty else { return false }
        }
        try context.verify(scope.app)
        return try windowServerFrontmost(scope.app.pid, context.deadline)
            && !executionFocusObserver.applicationInvalidated(scope.activationEpoch)
    }

    private func ownsExecutionFocus(_ scope: ExecutionFocus, _ context: RequestContext) throws -> Bool {
        let until = min(context.deadline.uptime, ProcessInfo.processInfo.systemUptime + 0.75)
        return try readFocusSnapshot(remaining: { until - ProcessInfo.processInfo.systemUptime },
            check: { try context.deadline.check(); try context.verify(scope.app) },
            read: { try self.executionFocusOwnershipSnapshot(scope, context) },
            wait: { CFRunLoopRunInMode(.defaultMode, $0, false) })
    }

    private func executionFocusOwnershipSnapshot(_ scope: ExecutionFocus, _ context: RequestContext) throws -> Bool {
        guard !scope.invalidated, !executionFocusObserver.invalidated(scope.activationEpoch) else { return false }
        try context.verify(scope.app)
        let owned = try exactInputFocus(expectedPID: scope.app.pid, focusedApplication: { () throws -> FocusApplication<AXUIElement>? in
            guard let app = try nativeFocusedApplication(expectedPID: scope.app.pid, deadline: context.deadline),
                  app.generation == scope.app.generation else { return nil }
            return app
        }, windowMatches: { application in
            guard let current = try nativeFocusedWindow(application, pid: scope.app.pid, deadline: context.deadline) else {
                if scope.anchor.isEmpty { return true }
                let closedID = scope.anchor.id
                if scope.anchor.hasInput,
                   try self.closedAnchorOwnership(scope, context, requireWindowless: true) == true {
                    return scope.anchor.admitWindowlessTransition(from: closedID)
                }
                throw missingFocus(.window)
            }
            return try self.executionFamily(current, scope, context.deadline)
        })
        return owned && !executionFocusObserver.invalidated(scope.activationEpoch)
    }

    private func requireExecutionForeground(_ request: [String: Any], _ target: NativeTarget,
                                            _ context: RequestContext) throws {
        try requireExecutionForeground(request, target.app, context)
    }

    private func requireExecutionForeground(_ request: [String: Any], _ app: NativeApp,
                                            _ context: RequestContext) throws {
        guard executionFocus != nil || request["_execution_foreground"] as? Bool == true || executionScopeActive() else { return }
        if let scope = executionFocus {
            // Resident payloads validate locally. Calling their own guard IPC
            // while holding NativeStore.lock would recurse into this store.
            guard scope.app == app, scope.terminal == nil, try ownsExecutionFocus(scope, context) else {
                executionFocus?.invalidated = true
                throw failure("focus_changed", "Execution foreground scope changed; further payloads are forbidden")
            }
        } else {
            // Every new child payload queries the resident's monotonic epoch.
            // A foreground app returning after a user choice cannot rearm it.
            try admitExecutionScope()
        }
        try context.verify(app)
        guard try windowServerFrontmost(app.pid, context.deadline) else {
            throw failure("focus_changed", "Execution foreground changed before scene input; activation is forbidden")
        }
        try context.verify(app)
    }

    private func validateExecutionFocus(_ request: [String: Any], _ context: RequestContext) throws -> [String: Any] {
        guard let raw = request["target"] as? [String: Any] else { throw failure("invalid_request", "Missing execution focus target") }
        let app = try NativeApp(raw["app"])
        let until = min(context.deadline.uptime, ProcessInfo.processInfo.systemUptime + 0.75)
        return try readFocusSnapshot(remaining: { until - ProcessInfo.processInfo.systemUptime },
            check: { try context.deadline.check(); try context.verify(app) },
            read: { try self.executionFocusAdmissionSnapshot(request, context) },
            wait: { CFRunLoopRunInMode(.defaultMode, $0, false) })
    }

    private func executionFocusAdmissionSnapshot(_ request: [String: Any], _ context: RequestContext) throws -> [String: Any] {
        guard let rawTarget = request["target"] as? [String: Any] else {
            throw failure("invalid_request", "Missing execution focus target")
        }
        let app = try NativeApp(rawTarget["app"])
        guard var scope = executionFocus else { throw failure("focus_changed", "No execution foreground scope is active") }
        guard scope.app == app, scope.terminal == nil, try ownsExecutionFocus(scope, context) else {
            executionFocus?.invalidated = true
            throw failure("focus_changed", "Execution foreground scope changed externally; it cannot be reacquired")
        }
        if rawTarget["native_id"] == nil {
            return ["scope_active": true, "target": ["app": app.json]]
        }
        let target = try NativeTarget(rawTarget)
        // A scene's private payload callback already holds Scene ownership.
        // Revalidate retained owner/root identity without launching a second
        // pixel-proof child that would wait on the caller's own Scene lease.
        let associationScope: AssociationProofScope = request["_execution_scope_callback"] as? Bool == true
            ? .sceneScrollGuard : .full
        let window = try validate(target, context, input: false, associationScope: associationScope)
        // A visible first window may not yet be key. Prove key focus before
        // binding an empty execution anchor.
        guard try focused(target, window.element, context.deadline),
              try executionFamily(window.element, scope, context.deadline),
              try ownsExecutionFocus(scope, context) else {
            executionFocus?.invalidated = true
            throw failure("focus_changed", "Requested surface is not the exact owned execution foreground")
        }
        scope.target = target
        if request["requested_input"] as? String == "click" {
            let filePanel = scope.nativeFilePanelTarget == target || (try? nativeRemoteFilePanel(
                role: axAttribute(window.element, kAXRoleAttribute, context.deadline) as? String,
                identifier: axAttribute(window.element, kAXIdentifierAttribute, context.deadline) as? String)) == true
            try context.deadline.check()
            // The resident owns the anchor; the scene child cannot mark it.
            // Optional panel metadata never blocks an otherwise proven click.
            if filePanel { scope.anchor.admitInput() }
        }
        executionFocus = scope
        return ["scope_active": true, "target": target.json,
                "bounds": window.cg.coordinates, "surface_owner": surfaceOwner(target)]
    }

    private func beginExecutionFocus(_ request: [String: Any]) -> [String: Any] {
        var changed = false
        var stage = "preflight"
        do {
            let context = try RequestContext(request)
            if executionFocus != nil {
                return try validateExecutionFocus(request, context).merging(
                    ["dispatch": "dispatched", "evidence": "unverified"]) { _, new in new }
            }
            guard let raw = request["target"] as? [String: Any] else { throw failure("invalid_request", "Missing focus target") }
            let app = try NativeApp(raw["app"])
            try context.verify(app)
            let target: NativeTarget?
            let window: CandidateWindow?
            let anchor: ExecutionFocusAnchor
            if raw["native_id"] != nil {
                let selected = try NativeTarget(raw)
                let candidate = try validate(selected, context, input: false)
                let root = try activationRoot(candidate.element, pid: app.pid, deadline: context.deadline)
                target = selected; window = candidate
                anchor = ExecutionFocusAnchor(root, id: try axWindowID(root, context.deadline),
                    modal: (try? nativeModalKeyboardReceiver(root, deadline: context.deadline)) == true)
            } else {
                // A missing AX attribute is not proof of a windowless app.
                // Reuse the full owning inventory before any activation.
                let inventory = try listWindows(app, context)
                guard let rows = inventory["windows"] as? [[String: Any]], rows.isEmpty else {
                    throw failure("target_changed", "Application gained a window before windowless focus; observe again")
                }
                target = nil; window = nil; anchor = ExecutionFocusAnchor()
            }
            let initialWindowIDs = Set(try cgWindows(context.deadline).filter { $0.pid == app.pid }.map(\.id))
            anchor.configure(initialWindowIDs)
            let initialPID = dtwFrontProcessPID()
            guard initialPID > 0 else { throw failure("focus_unproven", "Current foreground application is unavailable") }
            let epoch = try executionFocusObserver.begin(initialPID: initialPID, targetPID: app.pid,
                window: nil, deadline: context.deadline, family: { surface, deadline in
                    try anchor.matches(surface, pid: app.pid, deadline: deadline)
                })
            executionFocus = ExecutionFocus(activationEpoch: epoch, app: app,
                anchor: anchor, initialWindowIDs: initialWindowIDs,
                nativeFilePanelTarget: request["reason"] as? String == "native_open_panel_click" ? target : nil,
                target: target)
            do {
                try checkLocatorAdmission(request)
                if let target, let window {
                    stage = "capture_target"
                    try trackForegroundInput(target, window.element, context)
                    stage = "establish_target"
                    _ = try establishFocus(target, context, changed: &changed, request: request)
                } else {
                    guard !executionFocusObserver.invalidated(epoch) else {
                        throw failure("focus_changed", "Foreground changed before windowless activation")
                    }
                    if try !windowServerFrontmost(app.pid, context.deadline) {
                        try context.verify(app)
                        guard let application = NSRunningApplication(processIdentifier: app.pid), !application.isTerminated else {
                            throw failure("app_changed", "Windowless application exited before focus")
                        }
                        guard try locatorFocusEffect(request, changed: &changed, { application.activate(options: []) }) else {
                            throw failure("focus_unproven", "Windowless application activation was not accepted")
                        }
                    }
                    let until = min(context.deadline.uptime, ProcessInfo.processInfo.systemUptime + 0.5)
                    while try !windowServerFrontmost(app.pid, context.deadline) {
                        try context.verify(app)
                        guard !executionFocusObserver.invalidated(epoch) else { throw failure("focus_changed", "Windowless activation lost ownership") }
                        guard ProcessInfo.processInfo.systemUptime < until else { throw failure("focus_unproven", "Windowless application focus did not settle") }
                        CFRunLoopRunInMode(.defaultMode, 0.005, false)
                    }
                }
            } catch {
                throw error
            }
            executionFocusObserver.established(epoch, pid: app.pid, window: anchor.id)
            stage = "validate_established_target"
            let result = try validateExecutionFocus(request, context)
            return result.merging(["dispatch": "dispatched", "evidence": "unverified"]) { _, new in new }
        } catch let error as NativeFailure {
            return error.json.merging(["message": "Execution foreground preparation at \(stage): \(error.message)",
                                       "dispatch": changed ? "unknown" : "not_dispatched", "evidence": "unverified",
                                       "scope_active": executionFocus != nil]) { _, new in new }
        } catch {
            return ["error": "native_error", "message": String(describing: error),
                    "dispatch": changed ? "unknown" : "not_dispatched", "evidence": "unverified",
                    "scope_active": executionFocus != nil]
        }
    }






    // A newly opened native panel can temporarily answer cannotComplete for
    // AXFocusedWindow. Re-read only the full ownership proof under the original
    // cleanup budget; no activation, payload or restoration is replayed.




    fileprivate func endInputScope() {
        if let scope = foregroundInput { focusObserver.end(scope.activationEpoch) }
        foregroundInput = nil
        backgroundValidation = nil
    }

    fileprivate func endExecution() -> [String: Any] {
        pressedWindow = nil
        displayGuard.finish()
        confirmedEditor = nil
        endInputScope()
        if let scope = executionFocus { executionFocusObserver.end(scope.activationEpoch) }
        executionFocus = nil
        return ["ended": true]
    }

    private func appKeypress(_ request: [String:Any]) -> [String:Any] {
        var changed=false
        var pending:NativePendingInput?
        func finished(_ value:[String:Any])->[String:Any] {
            guard let pending,!dtwFinishInput(pending) else{return value}
            return ["dispatch":changed ? "unknown":"not_dispatched","evidence":"unverified","error":"input_release_unproven","message":"Application shortcut releases were not confirmed"]
        }
        do {
            let context=try RequestContext(request)
            let app=try NativeApp((request["target"] as? [String:Any])?["app"])
            try context.verify(app)
            guard dtwAccessibilityGranted(request:true) else {let e=dtwPermissionError("accessibility");throw failure("permission_required",e["message"] as! String)}
            let onlyFocus = request["operation"] as? String == "focus_app"
            let keys = request["keys"] as? [String] ?? []
            guard onlyFocus || dtwChordPlan(keys) != nil else {throw failure("invalid_keys","Unsupported application shortcut")}
            guard CGEventSource.flagsState(.combinedSessionState).intersection([.maskCommand,.maskControl,.maskAlternate,.maskShift]).isEmpty else {throw failure("input_busy","Session modifiers are held")}
            if request["_execution_foreground"] as? Bool != true {
                let inventory = try listWindows(app, context)
                guard let windows = inventory["windows"] as? [[String: Any]], windows.isEmpty else {
                    throw failure("target_changed", "Application gained a window; observe before application input")
                }
                guard request["_defer_foreground"] as? Bool == true else { throw failure("foreground_required", "Application input requires a script foreground scope") }
                return ["dispatch":"not_dispatched", "evidence":"unverified",
                        "foreground_plan":["reason":onlyFocus ? "explicit_focus" : "windowless_application", "visual":false]]
            }
            try requireExecutionForeground(request, app, context)
            guard try windowServerFrontmost(app.pid, context.deadline) else { throw failure("focus_changed", "Application foreground changed") }
            if onlyFocus { return ["dispatch":"dispatched", "evidence":"confirmed", "postcondition":"application_focused"] }
            guard let source=CGEventSource(stateID:.privateState),let chord=dtwChord(keys,source:source) else {throw failure("input_unavailable","Cannot prepare application shortcut")}
            func check() throws {
                try context.deadline.check();try context.verify(app)
                guard !dtwInputStopping() else {throw failure("native_stopping","Application shortcut stopped")}
                try requireExecutionForeground(request, app, context)
                guard dtwFrontProcessMatches(app.pid)==1 else {throw failure("focus_changed","Application foreground changed before shortcut delivery")}
            }
            try check()
            guard let input=dtwTrackInput(source:source,eventTypes:[.keyUp,.flagsChanged]) else {throw failure("native_stopping","Application shortcut admission closed")}
            pending=input
            guard let _:Bool=try dtwWithInputAdmission({
                self.executionFocus?.anchor.admitInput()
                var pressed:[NativeKeyPair]=[]
                defer {for pair in pressed.reversed(){dtwPostKey(pair.up,input:input)}}
                for pair in chord {try check();changed=true;dtwPostKey(pair.down,input:input);pressed.append(pair);Thread.sleep(forTimeInterval:0.005)}
                return true
            }) else {throw failure("native_stopping","Application shortcut admission closed")}
            try context.deadline.check()
            return finished(["dispatch":"dispatched","evidence":"unverified"])
        } catch let e as NativeFailure {return finished(e.json.merging(["dispatch":changed ? "unknown":"not_dispatched","evidence":"unverified"]){_,new in new})}
        catch {return finished(["dispatch":changed ? "unknown":"not_dispatched","evidence":"unverified","error":"native_error","message":String(describing:error)])}
    }

    private func windowInput(_ request: [String: Any]) -> [String: Any] {
        var changed = false
        var pendingInput: NativePendingInput?
        func finished(_ result: [String: Any]) -> [String: Any] {
            guard let pendingInput, !dtwFinishInput(pendingInput) else { return result }
            // Keep a primary error if one already exists. The gate retains its
            // cleanup failure and will report an unclean worker shutdown too.
            if result["error"] != nil { return result }
            return ["dispatch": changed ? "unknown" : "not_dispatched", "evidence": "unverified",
                    "error": "input_release_unproven", "message": "Posted input releases were not confirmed within the cleanup budget"]
        }
        do {
            let context = try RequestContext(request)
            let target = try NativeTarget(request["target"])
            let operation = request["operation"] as? String ?? ""
            let text = request["text"] as? String
            var chord: [NativeKeyPair]?
            var keyboardSource: CGEventSource?
            var scroll: (Int32, Int32)?
            if operation == "type_text" {
                guard let text, !text.isEmpty, text.utf8.count <= 16_384 else { throw failure("invalid_text", "text must contain 1..16384 UTF-8 bytes") }
                guard let source = CGEventSource(stateID: .privateState) else { throw failure("input_unavailable", "Cannot create Unicode input source") }
                keyboardSource = source
            } else if operation == "keypress" {
                guard let keys = request["keys"] as? [String], dtwChordPlan(keys) != nil else { throw failure("invalid_keys", "Unsupported chord; use modifiers followed by one named key") }
                guard let source = CGEventSource(stateID: .privateState), let events = dtwChord(keys, source: source) else { throw failure("input_unavailable", "Cannot allocate keyboard events and their releases") }
                keyboardSource = source
                chord = events
            } else if operation == "scroll" {
                func delta(_ name: String) throws -> Int32 {
                    guard let value = dtwWheelSteps(request[name]) else { throw failure("invalid_scroll", "Scroll requires integer wheel steps between -100 and 100") }
                    return value
                }
                scroll = (try delta("delta_x"), try delta("delta_y"))
                guard scroll!.0 != 0 || scroll!.1 != 0 else { throw failure("invalid_scroll", "Scroll requires a nonzero delta") }
            } else if operation != "focus" { throw failure("invalid_request", "Unknown window input operation") }
            let physicalModifiers: CGEventFlags = [.maskCommand, .maskControl, .maskAlternate, .maskShift]
            guard CGEventSource.flagsState(.combinedSessionState).intersection(physicalModifiers).isEmpty else {
                throw failure("input_busy", "Session modifiers are already held; no synthetic input was admitted")
            }
            let visual = request["visual"] as? Bool == true
            let executionScoped = request["_execution_foreground"] as? Bool == true || executionScopeActive()
            let allowActivation = !executionScoped && request["_frame_check"] as? Bool != true
                && request["_allow_activation"] as? Bool != false
            let window: CandidateWindow? = visual ? nil : try establishFocus(target, context, changed: &changed,
                                                                           request: request, allowActivation: allowActivation)
            let surface = try window?.cg ?? establishVisualFocus(target, context,
                allowActivation: allowActivation, changed: &changed)
            if executionScoped { foregroundInput?.executionScoped = true }
            let receiver = try textTarget(request, target: target, window: window, context: context)
            observations = observations.filter { $0.value.target != target }
            func check(focus: Bool = true, context: RequestContext = context) throws {
                try context.deadline.check()
                if dtwInputStopping() { throw failure("native_stopping", "Input stopped after releasing admitted keys") }
                try requireExecutionForeground(request, target, context)
                if focus {
                    try context.verify(target.app)
                    if visual {
                        try validateVisualInput(target, context)
                    } else if let window {
                        if associatedSurfaces[WindowSlot(app: target.app, id: target.nativeID)] != nil {
                            _ = try validateSurface(target, context)
                        }
                        guard try focused(target, window.element, context.deadline) else {
                            throw failure("focus_changed", "Exact focused window changed before the next input event. Re-observe the target window before continuing; earlier input may have partial effects, so do not replay the entire text or chord")
                        }
                        if let receiver {
                            // Make exact editor identity the last AX read before dispatch.
                            try checkTextTarget(receiver, target: target, root: window.element, deadline: context.deadline)
                        } else if keyboardSource != nil,
                           let destination = axElement(try axAttribute(AXUIElementCreateApplication(target.app.pid),
                                                                       kAXFocusedUIElementAttribute, context.deadline)),
                           try !owned(destination, by: window.element, target: target, deadline: context.deadline) {
                            throw failure("focus_changed", "Keyboard destination left the exact target surface, possibly for a dialog; observe again before continuing")
                        }
                    }
                }
            }
            try check()
            if let keyboardSource {
                guard let input = dtwTrackInput(source: keyboardSource, eventTypes: [.keyUp, .flagsChanged]) else {
                    throw failure("native_stopping", "Native input admission is closed")
                }
                pendingInput = input
            }
            if operation == "type_text", let text, let source = keyboardSource, let input = pendingInput {
                for scalar in dtwTextScalars(text) {
                    // No AX read is counted as active input; closing the gate
                    // while preflight blocks refuses the later down entirely.
                    try check()
                    guard let pair = dtwUnicodePair(scalar, source: source) else { throw failure("input_unavailable", "Cannot allocate Unicode key release") }
                    try check(focus: false)
                    guard dtwWithPairedInput(press: {
                        changed = true; dtwPostKey(pair.down, input: input)
                    }, release: { dtwPostKey(pair.up, input: input) }, between: {
                        Thread.sleep(forTimeInterval: 0.003)
                    }) else { throw failure("native_stopping", "Native input admission is closed") }
                }
            } else if operation == "keypress", let chord, let input = pendingInput {
                // Hold admission through release of exactly the posted prefix.
                guard let _: Bool = try dtwWithInputAdmission({
                    self.executionFocus?.anchor.admitInput()
                    var pressed: [NativeKeyPair] = []
                    defer {
                        for pair in pressed.reversed() { dtwPostKey(pair.up, input: input) }
                    }
                    for pair in chord {
                        let code = CGKeyCode(pair.down.getIntegerValueField(.keyboardEventKeycode))
                        if receiver != nil, dtwModifierFlag(code: code) == nil {
                            // A modifier can change first responder within this window.
                            // Bound the live proof while held and leave time for release.
                            let deadline = context.deadline.limited(to: ProcessInfo.processInfo.systemUptime + 0.1)
                            do {
                                try check(context: RequestContext(deadline: deadline))
                                try deadline.check()
                                if dtwInputStopping() { throw failure("native_stopping", "Input admission closed") }
                            } catch let error as NativeFailure where !pressed.isEmpty {
                                throw failure(error.code, "Only modifiers were posted. The main key was not sent. " + error.message,
                                              details: error.details)
                            }
                        } else {
                            try check(focus: false)
                        }
                        changed = true
                        dtwPostKey(pair.down, input: input); pressed.append(pair)
                        Thread.sleep(forTimeInterval: 0.005)
                    }
                    return true
                }) else { throw failure("native_stopping", "Native input admission is closed") }
            } else if let (dx, dy) = scroll {
                let point = try fixedScrollPoint(request, current: surface.bounds)
                guard let source = CGEventSource(stateID: .privateState) else {
                    throw failure("input_unavailable", "Cannot allocate scroll event source")
                }
                guard let proof = dtwProveSurfacePoint(point, id: target.nativeID, pid: surface.pid,
                                                       bounds: surface.bounds, deadline: context.deadline.uptime,
                                                       overlayCandidates: dtwSceneOverlayCandidates(request)) else {
                    try check(focus: false)
                    throw failure("target_occluded", "Scroll point is not a proven visible point of the target window")
                }
                try check()
                guard proof.matchesCurrent() else { throw failure("stale_observation", "Scroll hit stack changed during focus validation") }
                guard let positioned = dtwWithInputAdmission({
                    dtwPreparePhysicalPointer(point, changed: &changed)
                }) else { throw failure("native_stopping", "Native input admission is closed") }
                guard positioned else { throw failure("input_unavailable", "Cannot position scroll pointer") }
                guard dtwSettleInput(seconds: 0.04, deadline: context.deadline.uptime) else {
                    try check(focus: false)
                    throw failure("deadline_exceeded", "Insufficient budget for pointer routing before scroll")
                }
                try check()
                guard proof.matchesCurrent(requirePointer: true) else { throw failure("stale_observation", "Scroll target, hit stack or pointer changed before dispatch") }
                // Construct the wheel only for the settled pointer. The owned
                // cross-window control loses an early-constructed event even
                // after setting its location; do not reuse or replay that event.
                guard let event = CGEvent(scrollWheelEvent2Source: source, units: .line, wheelCount: 2,
                                          wheel1: -dy, wheel2: -dx, wheel3: 0) else {
                    throw failure("input_unavailable", "Cannot allocate scroll event")
                }
                guard let input = dtwTrackInput(source: source, eventTypes: [.scrollWheel]) else {
                    throw failure("native_stopping", "Native input admission is closed")
                }
                pendingInput = input
                try admitScrollAnchor()
                try check()
                guard proof.matchesCurrent(requirePointer: true) else {
                    throw failure("stale_observation", "Scroll target or pointer changed during anchor validation")
                }
                guard let _: Bool = try dtwWithInputAdmission({
                    try check(focus: false)
                    event.location = point; event.flags = []
                    input.posted(eventType: CGEventType.scrollWheel.rawValue)
                    changed = true
                    event.post(tap: .cghidEventTap)
                    scrollAnchorPosted()
                    dtwPresentPostedPointer(point, kind: 3)
                    return true
                }) else { throw failure("native_stopping", "Native input admission is closed") }
            }
            // A completed input may have closed its window or opened a modal.
            // Keep cancellation/deadline checks, but do not turn that effect
            // into an error by requiring the old AX focus again. A focus-only
            // operation still has to prove its requested focus postcondition.
            if operation == "focus" { try check(focus: false) }
            else {
                try context.deadline.check()
                if dtwInputStopping() { throw failure("native_stopping", "Input stopped after releasing admitted keys") }
            }
            if operation == "focus", var scope = foregroundInput, scope.target == target,
               !focusObserver.invalidated(scope.activationEpoch) {
                scope.semanticReadiness.arm(now: ProcessInfo.processInfo.systemUptime)
                foregroundInput = scope
            }
            return finished(operation == "focus"
                ? ["dispatch":"dispatched", "evidence":"confirmed", "postcondition":"window_focused"]
                : ["dispatch":"dispatched", "evidence":"unverified"])
        } catch let error as NativeFailure {
            return finished(error.json.merging(["dispatch": changed ? "unknown" : "not_dispatched", "evidence": "unverified"]) { _, new in new })
        } catch {
            return finished(["dispatch": changed ? "unknown" : "not_dispatched", "evidence": "unverified", "error": "native_error", "message": String(describing: error)])
        }
    }

    private func scrollAnchor(_ request: [String: Any], _ context: RequestContext, validating: Bool) throws -> [String: Any] {
        guard let token = request["binding"] as? String, let observation = observations[token] else {
            throw failure("stale_observation", "Scroll anchor binding was retired or consumed")
        }
        let target = try NativeTarget(request["target"])
        guard observation.target == target else { throw failure("target_changed", "Scroll binding belongs to another window") }
        let id = try integer(request["element"], "element")
        guard let retained = observation.elements.first(where: { $0.id == id }) else {
            throw failure("stale_observation", "Scroll anchor is absent from its retained observation")
        }
        // Only the live resident guard omits pixel acquisition: its Scene
        // caller already owns the scene lease and rechecks the same point after
        // this RPC. Initial resolve and every normal action retain full proof.
        let associationScope: AssociationProofScope = validating ? .sceneScrollGuard : .full
        do {
            let window = try validate(target, context, associationScope: associationScope)
            guard CFEqual(window.element, observation.root),
                  try owned(retained.element, by: window.element, target: target, deadline: context.deadline) else {
                throw failure("stale_observation", "Retained scroll object or its exact window ancestry changed")
            }
            try validateRegionElement(retained, root: window.element, target: target,
                                      bounds: window.cg.bounds, deadline: context.deadline)
            func elementRect() throws -> CGRect {
                guard let rawPosition = try axAttribute(retained.element, kAXPositionAttribute, context.deadline),
                  let rawSize = try axAttribute(retained.element, kAXSizeAttribute, context.deadline),
                  CFGetTypeID(rawPosition) == AXValueGetTypeID(), CFGetTypeID(rawSize) == AXValueGetTypeID() else {
                    throw failure("element_not_visible", "Retained scroll object has no readable position/size")
                }
                let position = unsafeBitCast(rawPosition, to: AXValue.self)
                let size = unsafeBitCast(rawSize, to: AXValue.self)
                var origin = CGPoint.zero; var extent = CGSize.zero
                guard AXValueGetType(position) == .cgPoint, AXValueGetValue(position, .cgPoint, &origin),
                  AXValueGetType(size) == .cgSize, AXValueGetValue(size, .cgSize, &extent) else {
                    throw failure("element_not_visible", "Retained scroll object geometry is unavailable")
                }
                return CGRect(origin: origin, size: extent)
            }
            let clipping = retained.regionProof.map { [$0.region] + $0.viewports.map { $0.1 } } ?? []
            let geometry = try ScrollAnchorGeometry(element: elementRect(), window: window.cg.bounds, clipping: clipping)
            if validating {
                let expectedElement = try scrollRect(request["element_bounds"], "element")
                let expectedWindow = try scrollRect(request["bounds"], "window")
                let point = try fixedScrollPoint(request, current: expectedWindow)
                guard geometry.matches(element: expectedElement, window: expectedWindow, point: point) else {
                    throw failure("stale_observation", "Retained scroll anchor geometry changed before the first wheel")
                }
            }
            let final = try validate(target, context, associationScope: associationScope)
            guard CFEqual(final.element, observation.root), final.cg.bounds == geometry.window,
                  try owned(retained.element, by: final.element, target: target, deadline: context.deadline),
                  try geometry.matches(element: elementRect(), window: final.cg.bounds, point: geometry.point) else {
                throw failure("stale_observation", "Scroll anchor ownership changed during its read")
            }
            try validateRegionElement(retained, root: final.element, target: target,
                                      bounds: final.cg.bounds, deadline: context.deadline)
            try context.deadline.check()
            return ["target": target.json, "bounds": final.cg.coordinates, "surface_owner": surfaceOwner(target),
                    "element_bounds": [geometry.element.minX, geometry.element.minY, geometry.element.width, geometry.element.height],
                    "screen_x": geometry.point.x, "screen_y": geometry.point.y]
        } catch let error as NativeFailure where error.attributeFailure?.error == .invalidUIElement {
            throw failure("stale_observation", "The retained scroll AX object no longer exists; observe again")
        }
    }

    private func validateRetainedName(_ element: NativeElement, deadline: Deadline) throws {
        let role = try axAttribute(element.element, kAXRoleAttribute, deadline) as? String ?? ""
        let subrole = [kAXButtonRole, kAXRadioButtonRole].contains(role)
            ? try axAttribute(element.element, kAXSubroleAttribute, deadline) as? String : nil
        guard semanticRole(role, subrole: subrole) == element.role else {
            throw failure("target_changed", "The native role changed before input")
        }
        guard !element.nameIncomplete else { return }
        func read(_ attribute: String) throws -> String? {
            let raw = try axAttribute(element.element, attribute, deadline)
            return (raw as? String) ?? (raw as? NSNumber)?.stringValue
        }
        let title = try read(kAXTitleAttribute)
        let description: (text: String?, unavailable: Bool) = title?.isEmpty == false
            ? (nil, false)
            : try optionalDescription { try read(kAXDescriptionAttribute) }
        let fields = SemanticTextFields(role: role, title: title, value: nil, description: description.text, subrole: subrole)
        try requireRetainedSemanticName(element.name, current: fields.name, unavailable: description.unavailable)
    }

    // Re-use the normal, bounded AX walk without publishing a capability.
    // The controller has already rejected a pre-existing receipt. Refresh
    // that proof here, after the app lease and any foreground preparation.
    private func proveFinalAbsence(_ request: [String: Any], in source: NativeObservation,
                                   context: RequestContext) throws {
        guard let raw = request["_locator_absent"] else { return }
        let unproven = failure("condition_unproven", "Could not recheck receipt absence before the press")
        guard let predicate = raw as? [String: Any], let role = predicate["role"] as? String,
              let name = predicate["name"] as? String, !name.isEmpty, name.unicodeScalars.count <= 256,
              let window = source.locatorScope?.window, !window.title.isEmpty else { throw unproven }
        try checkLocatorAdmission(request)
        let query = try NativeQuery(["role": role, "limit": 80, "scope": ["kind": "named_window"]])
        var sample = NativeObservation(target: source.target, root: source.root, query: query,
                                       locatorScope: NativeLocatorScope(window: window, container: nil),
                                       pending: [.node(source.root, 0, 0)])
        let binding = UUID().uuidString
        for _ in 0..<128 {
            try checkLocatorAdmission(request)
            guard !dtwInputStopping() else { throw failure("native_stopping", "Receipt check cancelled") }
            let offset = sample.elements.count
            do {
                _ = try discoveryPage(&sample, binding: binding, context: context)
            } catch let error as NativeFailure where ["native_stopping", "screen_locked", "deadline_exceeded",
                                                       "permission_denied", "target_changed", "scope_changed"].contains(error.code) {
                throw error
            } catch {
                throw unproven
            }
            for row in sample.elements.dropFirst(offset) {
                guard !row.nameIncomplete, row.role.utf8.elementsEqual(role.utf8) else { throw unproven }
                if let observed = row.name, observed.utf8.elementsEqual(name.utf8) {
                    throw failure("condition_already_true", "The receipt appeared before the press")
                }
            }
            guard sample.reason == nil else { throw unproven }
            if sample.pending.isEmpty && sample.buffered == nil { return }
        }
        throw unproven
    }

    // Called again after optional foreground preparation and cue resolution,
    // just before the first setter or AXPress. Never re-resolve a changed row.
    private func proveLocatorInput(_ observation: NativeObservation, _ request: [String: Any], element: NativeElement,
                                   window: CandidateWindow, setter: Bool, deadline: Deadline) throws {
        guard observation.locatorScope != nil || request["_locator_input"] as? Bool == true else { return }
        try checkLocatorAdmission(request)
        guard CFEqual(window.element, observation.root), element.enabled == true,
              let enabled = try axAttribute(element.element, kAXEnabledAttribute, deadline),
              CFGetTypeID(enabled) == CFBooleanGetTypeID(), enabled as? Bool == true else {
            throw failure("scope_changed", "The retained control or its enabled state changed before input")
        }
        if setter {
            guard element.canSetValue, !element.valueTruncated, let observed = element.value,
                  try !protectedLocatorField(element.element, deadline),
                  let role = try axAttribute(element.element, kAXRoleAttribute, deadline) as? String,
                  try settable(element.element, role: role, enabled: true, window: window.element,
                               target: observation.target, deadline: deadline),
                  let current = try axAttribute(element.element, kAXValueAttribute, deadline) as? String,
                  current.utf8.elementsEqual(observed.utf8) else {
                throw failure("scope_changed", "The scoped field value or writability changed before input")
            }
        } else {
            guard element.pressCapability?.directlyPressable == true,
                  try actions(element.element, deadline).contains(kAXPressAction) else {
                throw failure("scope_changed", "The retained control no longer supports a direct press")
            }
        }
        try proveLocatorScope(observation, child: element, deadline: deadline)
        try deadline.check()
    }

    private func validateEditableMeaning(_ element: NativeElement, role: String, deadline: Deadline) throws {
        func preview(_ attribute: String) throws -> String? {
            let raw = try axAttribute(element.element, attribute, deadline)
            guard let value = (raw as? String) ?? (raw as? NSNumber)?.stringValue else { return nil }
            return String(String.UnicodeScalarView(value.unicodeScalars.prefix(256)))
        }
        let description = try optionalDescription { try preview(kAXDescriptionAttribute) }
        let fields = try SemanticTextFields(role: role, title: preview(kAXTitleAttribute),
            value: preview(kAXValueAttribute), description: description.text)
        guard semanticRole(role) == element.role, fields.name == element.name, fields.value == element.value else {
            throw failure("target_changed", "Editable control changed before semantic focus")
        }
    }

    private func webTextValueControl(_ element: AXUIElement, root: AXUIElement,
                                     target: NativeTarget, deadline: Deadline) throws -> Bool {
        var cursor = element
        var web = false
        for _ in 0..<40 {
            guard try axPID(cursor, deadline) == target.app.pid else { break }
            if CFEqual(cursor, root) { return web }
            if try axAttribute(cursor, kAXRoleAttribute, deadline) as? String == "AXWebArea" { web = true }
            guard let parent = axElement(try axAttribute(cursor, kAXParentAttribute, deadline)) else { break }
            cursor = parent
        }
        throw failure("target_changed", "Text control no longer belongs to its observed root")
    }

    private func valueReceiverMatches(_ element: AXUIElement, target: NativeTarget,
                                      deadline: Deadline) throws -> Bool {
        let application = AXUIElementCreateApplication(target.app.pid)
        guard let receiver = axElement(try axAttribute(application, kAXFocusedUIElementAttribute, deadline)) else { return false }
        return try axPID(receiver, deadline) == target.app.pid && CFEqual(receiver, element)
    }

    // Targeted typing pins an already focused editor. It must never acquire
    // another field by clicking, moving focus or following a name match.
    private func textTarget(_ request: [String: Any], target: NativeTarget,
                            window: CandidateWindow?, context: RequestContext) throws -> NativeElement? {
        let implicit = request["_use_confirmed_editor"] as? Bool == true
        guard implicit || request["binding"] != nil || request["element"] != nil else { return nil }
        guard let window else {
            throw failure("focus_changed", "The editor's window is unavailable. Inspect the app before typing")
        }
        let field: NativeElement
        if implicit {
            guard let last = confirmedEditor, last.target == target, CFEqual(last.root, window.element) else {
                throw failure("focus_changed", "The editor's window changed after the click. Inspect the app before typing")
            }
            field = last.field
        } else {
            guard let binding = request["binding"] as? String,
                  let observation = observations[binding], observation.target == target,
                  CFEqual(observation.root, window.element) else {
                throw failure("stale_observation", "The text target lost its retained window binding")
            }
            let id = try integer(request["element"], "element")
            guard let observed = observation.elements.first(where: { $0.id == id }),
                  case .focus? = observed.pressCapability, observed.enabled != false else {
                throw failure("element_not_editable", "Targeted typing needs a focusable text control")
            }
            field = observed
        }
        let role = try axAttribute(field.element, kAXRoleAttribute, context.deadline) as? String ?? ""
        guard try textInputReceiver(role: role, editableValue: {
            try settable(field.element, role: role, enabled: field.enabled == true,
                         window: window.element, target: target, deadline: context.deadline)
        }) else { throw failure("element_not_editable", "Text editing capability changed") }
        try validateRegionElement(field, root: window.element, target: target,
                                  bounds: window.cg.bounds, deadline: context.deadline)
        try validateEditableMeaning(field, role: role, deadline: context.deadline)
        try checkTextTarget(field, target: target, root: window.element, deadline: context.deadline)
        return field
    }

    private func checkTextTarget(_ field: NativeElement, target: NativeTarget, root: AXUIElement,
                                 deadline: Deadline) throws {
        try validateRetainedName(field, deadline: deadline)
        guard try owned(field.element, by: root, target: target, deadline: deadline),
              try axAttribute(field.element, kAXEnabledAttribute, deadline) as? Bool != false,
              try valueReceiverMatches(field.element, target: target, deadline: deadline) else {
            throw failure("focus_changed", "The exact text target is not focused. Inspect the field before further input")
        }
    }

    private struct SemanticCueAnchor {
        let action: AXUIElement
        let root: AXUIElement
        let window: CGRecord
        let frame: CGRect

        func matches(_ current: CandidateWindow) -> Bool {
            CFEqual(root, current.element) && window.id == current.cg.id && window.pid == current.cg.pid &&
                window.bounds == current.cg.bounds && current.cg.onscreen
        }
    }

    private func semanticCueDeadline(_ deadline: Deadline) -> Deadline? {
        let now = ProcessInfo.processInfo.systemUptime
        let readBudget: TimeInterval = 0.1
        // Leave room for the action or receipt even if optional AX reads use
        // their entire messaging budget. Near the deadline, omit the cue.
        guard deadline.uptime - now > readBudget + 0.050 else { return nil }
        return deadline.limited(to: now + readBudget)
    }

    private func prepareSemanticCue(_ request: [String: Any], observation: NativeObservation,
                                    action: AXUIElement, window: CandidateWindow,
                                    deadline: Deadline) -> SemanticCueAnchor? {
        guard let enabled = request["_semantic_presentation"] as? NSNumber,
              CFGetTypeID(enabled) == CFBooleanGetTypeID(), enabled.boolValue,
              !observation.menuScope, window.cg.onscreen,
              window.cg.id == observation.target.nativeID, window.cg.pid == observation.target.app.pid,
              CFEqual(window.element, observation.root), let budget = semanticCueDeadline(deadline),
              let frame = try? axRect(action, budget) else { return nil }
        // Action admission already proves this retained receiver. Record its
        // original frame; do the more expensive hit/visibility work only on ACK.
        return SemanticCueAnchor(action: action, root: window.element, window: window.cg, frame: frame)
    }

    private func semanticCueScopeBoundary(_ role: String) -> Bool {
        [kAXWindowRole, kAXApplicationRole, kAXSheetRole, kAXMenuRole, kAXMenuBarRole,
         kAXMenuItemRole, kAXMenuBarItemRole].contains(role)
    }

    private func semanticCuePoint(_ anchor: SemanticCueAnchor, deadline: Deadline) throws -> CGPoint? {
        guard let path = try ownedPointerReceiverPath(anchor.action, root: anchor.root, pid: anchor.window.pid, deadline: deadline),
              let rootRole = path.last?.role, [kAXWindowRole, kAXSheetRole].contains(rootRole),
              !path.dropLast().contains(where: { semanticCueScopeBoundary($0.role) }),
              try axRect(anchor.action, deadline) == anchor.frame else { return nil }
        var viewports: [CGRect] = []
        for ancestor in path.dropFirst() where ancestor.role == kAXScrollAreaRole {
            guard let viewport = try axRect(ancestor.element, deadline) else { return nil }
            viewports.append(viewport)
        }
        guard let visible = visibleRegionIntersection(element: anchor.frame, region: anchor.window.bounds,
                                                        viewports: viewports) else { return nil }
        var display: CGDirectDisplayID = 0
        var count: UInt32 = 0
        guard CGGetDisplaysWithRect(visible, 1, &display, &count) == .success, count == 1 else { return nil }
        let clipped = visible.intersection(CGDisplayBounds(display))
        guard finitePositiveRect(clipped) else { return nil }
        // AX takes floats. Check and publish the same coordinate it tested.
        let point = CGPoint(x: CGFloat(Float(clipped.midX)), y: CGFloat(Float(clipped.midY)))
        return clipped.contains(point) ? point : nil
    }

    private func attachSemanticCue(to result: inout [String: Any], anchor: SemanticCueAnchor?,
                                   request: [String: Any], target: NativeTarget, readbackWindow: CandidateWindow?,
                                   collectionSelection: Bool = false, deadline: Deadline) {
        guard request["_semantic_presentation"] as? Bool == true,
              result["dispatch"] as? String == "dispatched", result["error"] == nil else { return }
        var stage = "anchor"
        defer {
            if result["_semantic_cue"] == nil { traceSemanticFailure(["operation":"semantic_target", "stage": stage]) }
        }
        guard let anchor, readbackWindow.map(anchor.matches) ?? true,
              let budget = semanticCueDeadline(deadline) else { return }
        do {
            stage = "receiver"
            let context = RequestContext(deadline: budget)
            guard try context.startStamp(target.app.pid) == target.app.generation,
                  let window = axElement(try axAttribute(anchor.action, kAXWindowAttribute, budget)),
                  CFEqual(window, anchor.root), try axWindowID(window, budget) == anchor.window.id,
                  let point = try semanticCuePoint(anchor, deadline: budget) else { return }
            stage = "hit"
            let application = AXUIElementCreateApplication(target.app.pid)
            try budget.prepare(application)
            var hit: AXUIElement?
            guard AXUIElementCopyElementAtPosition(application, Float(point.x), Float(point.y), &hit) == .success,
                  let hit else { return }
            try budget.check()
            if !CFEqual(hit, anchor.action) {
                // Providers may return a cell or label inside the exact row
                // whose AXSelected attribute was written.
                guard collectionSelection,
                      let path = try ownedPointerReceiverPath(hit, root: anchor.action, pid: target.app.pid, deadline: budget),
                      !path.dropLast().contains(where: { semanticCueScopeBoundary($0.role) }) else { return }
            }
            try budget.check()
            // App-scoped AX proves the receiver. Scene's on-screen stack
            // also proves visibility and filters only verified cursor windows.
            stage = "visibility"
            guard dtwSemanticCueSurfaceIsTopmost(at: point, id: anchor.window.id, pid: target.app.pid,
                    bounds: anchor.window.bounds, overlayCandidates: dtwSceneOverlayCandidates(request)),
                  try context.startStamp(target.app.pid) == target.app.generation else { return }
            try budget.check()
            result["_semantic_cue"] = ["pid": UInt32(target.app.pid), "birth": target.app.generation,
                "window": anchor.window.id, "bounds": anchor.window.coordinates, "point": [Double(point.x), Double(point.y)]]
        } catch let error as NativeFailure {
            stage += ":" + error.code
        } catch { /* Optional presentation cannot rewrite an action receipt. */ }
    }

    private func setValue(_ request: [String: Any]) -> [String: Any] {
        var dispatched = false
        var setterAcknowledged = false
        do {
            guard let binding = request["binding"] as? String,
                  var observation = observations.removeValue(forKey: binding) else { throw failure("stale_observation", "Native observation was retired or consumed") }
            observation.locatorScope = NativeLocatorScope.forInput(request, retained: observation.locatorScope)
            let context = try RequestContext(request)
            let target = try NativeTarget(request["target"])
            observations = observations.filter { $0.value.target != target }
            guard observation.target == target else { throw failure("target_changed", "Binding belongs to another target") }
            let id = try integer(request["element"], "element")
            guard let value = request["value"] as? String, value.utf8.count <= 16_384 else { throw failure("invalid_value", "value exceeds the supported string limit") }
            guard let element = observation.elements.first(where: { $0.id == id }), element.canSetValue else { throw failure("element_not_settable", "The observed element did not advertise setValue") }
            let window = try validate(target, context)
            guard CFEqual(window.element, observation.root) else {
                throw failure("stale_observation", "Original AX root changed before setValue; observe again")
            }
            try proveLocatorInput(observation, request, element: element, window: window, setter: true, deadline: context.deadline)
            let enabled = try axAttribute(element.element, kAXEnabledAttribute, context.deadline) as? Bool == true
            let role = try axAttribute(element.element, kAXRoleAttribute, context.deadline) as? String ?? ""
            guard try settable(element.element, role: role, enabled: enabled, window: window.element, target: target, deadline: context.deadline) else { throw failure("element_not_settable", "Current AXValue writability or ownership changed") }
            try validateRegionElement(element, root: window.element, target: target,
                                      bounds: window.cg.bounds, deadline: context.deadline)
            // Web AX setters can acknowledge a different, still-focused DOM
            // control. Bind the exact receiver before the first value payload.
            // Independent native controls keep their existing background setter.
            let webControl = try webTextValueControl(element.element, root: window.element,
                                                     target: target, deadline: context.deadline)
            let cueAnchor = prepareSemanticCue(request, observation: observation, action: element.element,
                                               window: window, deadline: context.deadline)
            if webControl {
                try validateEditableMeaning(element, role: role, deadline: context.deadline)
                if try !valueReceiverMatches(element.element, target: target, deadline: context.deadline) {
                    if try !focused(target, window.element, context.deadline) {
                        observations[binding] = observation
                        return ["dispatch":"not_dispatched", "evidence":"unverified",
                                "foreground_plan":["reason":"semantic_value_focus", "visual":false]]
                    }
                    guard let focus = try dtwWithInputAdmission({
                        try self.requireExecutionForeground(request, target, context)
                        if observation.locatorScope == nil {
                            try self.validateRetainedName(element, deadline: context.deadline)
                        }
                        try self.proveLocatorInput(observation, request, element: element, window: window, setter: true,
                                                   deadline: context.deadline)
                        try checkLocatorAdmission(request)
                        self.executionFocus?.anchor.admitInput()
                        dispatched = true
                        return AXUIElementSetAttributeValue(element.element, kAXFocusedAttribute as CFString, kCFBooleanTrue)
                    }), focus == .success else {
                        throw failure("text_focus_unconfirmed", "The intended text control could not be focused; no value payload was sent")
                    }
                    let focusDeadline = context.deadline.limited(to: ProcessInfo.processInfo.systemUptime + 0.25)
                    do {
                        let _: Bool = try waitForEstablishedFocus(remaining: {
                            focusDeadline.uptime - ProcessInfo.processInfo.systemUptime
                        }, check: {
                            try focusDeadline.check(); try context.verify(target.app)
                            try self.requireExecutionForeground(request, target, context)
                        }, read: {
                            try self.valueReceiverMatches(element.element, target: target, deadline: focusDeadline) ? true : nil
                        }, wait: { CFRunLoopRunInMode(.defaultMode, $0, false) })
                    } catch let error as NativeFailure where error.code == "focus_unproven" && error.focusAbsence == nil {
                        throw failure("text_focus_unconfirmed", "The exact intended text receiver was not confirmed; no value payload was sent")
                    }
                }
            }
            let ready = try validate(target, context)
            guard try owned(element.element, by: ready.element, target: target, deadline: context.deadline) else {
                throw failure("target_changed", "Text control ancestry changed before value input")
            }
            try context.deadline.prepare(element.element)
            guard let result = try dtwWithInputAdmission({
                try self.requireExecutionForeground(request, target, context)
                if webControl, try !self.valueReceiverMatches(element.element, target: target, deadline: context.deadline) {
                    throw failure("target_changed", "The exact text receiver changed before value input; no value payload was sent")
                }
                if observation.locatorScope == nil {
                    try self.validateRetainedName(element, deadline: context.deadline)
                }
                try self.proveLocatorInput(observation, request, element: element, window: ready, setter: true,
                                           deadline: context.deadline)
                try checkLocatorAdmission(request)
                self.executionFocus?.anchor.admitInput()
                dispatched = true
                return AXUIElementSetAttributeValue(element.element, kAXValueAttribute as CFString, value as CFString)
            }) else { throw failure("native_stopping", "Native input admission is closed") }
            guard result == .success else { throw failure("ax_action_failed", "AXValue update returned \(result.rawValue); inspect before another action") }
            setterAcknowledged = true
            try context.deadline.check()
            let current = try validate(target, context)
            guard try owned(element.element, by: current.element, target: target, deadline: context.deadline),
                  let actual = try axAttribute(element.element, kAXValueAttribute, context.deadline) as? String else {
                throw failure("value_unconfirmed", "The native setter accepted the value but its control could not be read back")
            }
            try requireSetterReadback(value, actual: actual, scope: observation.locatorScope,
                                      sameRoot: CFEqual(current.element, observation.root)) {
                try self.proveLocatorScope(observation, child: element, deadline: context.deadline)
            }
            var receipt: [String: Any] = ["dispatch": "dispatched", "evidence": "confirmed", "postcondition": "element_value_set"]
            if let cueAnchor, cueAnchor.matches(ready) {
                attachSemanticCue(to: &receipt, anchor: cueAnchor, request: request, target: target,
                                  readbackWindow: current, deadline: context.deadline)
            }
            return receipt
        } catch let error as NativeFailure {
            return error.json.merging(["dispatch": setterAcknowledged ? "dispatched" : dispatched ? "unknown" : "not_dispatched",
                                       "evidence": error.code == "value_mismatch" ? "mismatch" : "unverified"]) { _, new in new }
        } catch { return ["dispatch": setterAcknowledged ? "dispatched" : dispatched ? "unknown" : "not_dispatched", "evidence": "unverified", "error": "native_error", "message": String(describing: error)] }
    }

    private func lifecycle(_ request: [String: Any]) -> [String: Any] {
        var attempted = false
        do {
            let context = try RequestContext(request)
            let operation = request["operation"] as? String ?? ""
            if operation == "launch_app" {
                guard let identifier = request["app_id"] as? String else { throw failure("invalid_request", "Missing application target") }
                let (metadata, running) = try context.resolveApplication(identifier)
                guard request["application_key"] as? String == metadata.path else {
                    throw failure("target_changed", "Installed application changed before launch admission")
                }
                if !running.isEmpty {
                    return ["dispatch": "not_dispatched", "evidence": "confirmed",
                            "postcondition": "application_running", "apps": running.map(\.json)]
                }
                let completion = ApplicationOpenCompletion()
                let configuration = applicationOpenConfiguration()
                let desktop = Result { try LaunchDesktopGuard(context) }
                var openingStamp: UInt64 = 0
                try context.deadline.check()
                guard dtwWithInputAdmission({
                    attempted = true
                    openingStamp = UInt64(Date().timeIntervalSince1970 * 1_000_000)
                    NSWorkspace.shared.openApplication(at: URL(fileURLWithPath: metadata.path),
                        configuration: configuration) { application, error in completion.set(application, error) }
                    return true
                }) == true else { throw failure("native_stopping", "Application launch admission is closed") }
                while !completion.finished {
                    try context.deadline.check()
                    RunLoop.current.run(until: Date().addingTimeInterval(0.02))
                }
                guard let opened = completion.application, completion.error == nil,
                      let proven = try context.app(opened.processIdentifier),
                      proven.metadata.path == metadata.path,
                      proven.metadata.identifier == metadata.identifier else {
                    throw failure("launch_unconfirmed", "Launch returned without a proven matching process; inspect before new work")
                }
                try context.verify(proven.app)
                // NSWorkspace may reuse an instance that appeared between the
                // running inventory and dispatch. Only place a proven new birth.
                if proven.app.generation >= openingStamp {
                    do { traceLaunchPlacement(try desktop.get().place(proven.app, context: context)) }
                    catch let error as NativeFailure {
                        var fields = error.details ?? [:]
                        fields["reason"] = error.message
                        traceLaunchPlacement(error.code, fields: fields)
                    }
                    catch { traceLaunchPlacement("placement_unconfirmed") }
                    try context.verify(proven.app)
                } else {
                    traceLaunchPlacement("reused_process")
                }
                return ["dispatch": "dispatched", "evidence": "confirmed",
                        "postcondition": "application_running", "apps": [proven.json]]
            }
            let target = operation == "close_window" ? try NativeTarget(request["target"]) : nil
            let app = try target?.app ?? NativeApp((request["target"] as? [String: Any])?["app"])
            if try context.hasExited(app) {
                if let target, try !cgWindowRows(context.deadline, only: target.nativeID).isEmpty {
                    throw failure("target_changed", "An exited process does not prove the selected backing surface disappeared")
                }
                return ["dispatch": "not_dispatched", "evidence": "confirmed",
                        "postcondition": operation == "quit_app" ? "application_exited" : "window_closed"]
            }
            try context.verify(app)
            if operation == "quit_app" {
                guard let application = NSRunningApplication(processIdentifier: app.pid) else {
                    throw failure("app_unproven", "Cannot bind the verified application for normal termination")
                }
                guard let accepted = try dtwWithInputAdmission({
                    try self.requireExecutionForeground(request, app, context)
                    attempted = true
                    return application.terminate()
                }), accepted else {
                    throw failure("quit_unconfirmed", "Normal termination request was not confirmed; inspect application state")
                }
            } else if let target {
                let window = try validate(target, context)
                guard let close = axElement(try axAttribute(window.element, kAXCloseButtonAttribute, context.deadline)),
                      try owned(close, by: window.element, target: target, deadline: context.deadline),
                      try actions(close, context.deadline).contains(kAXPressAction) else {
                    throw failure("close_unsupported", "Exact window has no proven accessible close action")
                }
                _ = try validate(target, context)
                try context.deadline.prepare(close)
                guard let result = try dtwWithInputAdmission({
                    try self.requireExecutionForeground(request, target, context)
                    attempted = true
                    return AXUIElementPerformAction(close, kAXPressAction as CFString)
                }), result == .success else { throw failure("close_unconfirmed", "Window close may have been delivered; inspect its state") }
            } else { throw failure("invalid_request", "Unknown lifecycle operation") }
            // A bounded readback may end with a save dialog, an application
            // refusal or delayed termination. None permits another dispatch.
            let waitUntil = Date().addingTimeInterval(2)
            repeat {
                try context.deadline.check()
                let exited = try context.hasExited(app)
                let closed: Bool
                if let target {
                    if !exited { try context.verify(app) }
                    closed = try cgWindowRows(context.deadline, only: target.nativeID).isEmpty
                } else { closed = exited }
                if closed {
                    return ["dispatch": "dispatched", "evidence": "confirmed",
                            "postcondition": operation == "quit_app" ? "application_exited" : "window_closed"]
                }
                RunLoop.current.run(until: Date().addingTimeInterval(0.02))
            } while Date() < waitUntil
            return ["dispatch": "dispatched", "evidence": "unverified"]
        } catch let error as NativeFailure {
            return error.json.merging(["dispatch": attempted ? "unknown" : "not_dispatched",
                                       "evidence": "unverified"]) { _, new in new }
        } catch {
            return ["dispatch": attempted ? "unknown" : "not_dispatched", "evidence": "unverified",
                    "error": "lifecycle_failed", "message": String(describing: error)]
        }
    }

    private func exactMenuChildren(_ parent: AXUIElement, target: NativeTarget,
                                   deadline: Deadline) throws -> [AXUIElement] {
        let children = try axList(parent, kAXChildrenAttribute, limit: 257, deadline)
        guard children.count <= 256 else {
            throw failure("unsupported_capability", "Menu has too many exposed children to prove uniqueness")
        }
        for child in children {
            guard try axPID(child, deadline) == target.app.pid else {
                throw failure("target_changed", "The native menu child belongs to a different application")
            }
        }
        return children
    }

    private func exactMenuTitle(_ title: String, under parent: AXUIElement, role: String,
                                target: NativeTarget, deadline: Deadline) throws -> [AXUIElement] {
        try exactMenuChildren(parent, target: target, deadline: deadline).filter { item in
            guard try axAttribute(item, kAXRoleAttribute, deadline) as? String == role else { return false }
            guard let value = try axAttribute(item, kAXTitleAttribute, deadline) else { return false }
            guard let name = value as? String else {
                throw failure("unsupported_capability", "Menu item title has an unsupported native type")
            }
            return name.utf8.elementsEqual(title.utf8)
        }
    }

    private func appMenuCommand(_ path: [String], target: NativeTarget, deadline: Deadline) throws -> AXUIElement {
        let application = AXUIElementCreateApplication(target.app.pid)
        guard let bar = axElement(try axAttribute(application, kAXMenuBarAttribute, deadline)),
              try axPID(bar, deadline) == target.app.pid,
              try axAttribute(bar, kAXRoleAttribute, deadline) as? String == kAXMenuBarRole else {
            throw failure("unsupported_capability", "The selected application exposes no owned native menu bar")
        }
        var parent = bar
        for (index, title) in path.enumerated() {
            let role = index == 0 ? kAXMenuBarItemRole : kAXMenuItemRole
            let matches = try exactMenuTitle(title, under: parent, role: role, target: target, deadline: deadline)
            guard let item = matches.first else {
                throw failure("menu_path_not_found", "No exposed native menu item matches path segment \(index + 1)")
            }
            guard matches.count == 1 else {
                throw failure("menu_path_ambiguous", "Multiple native menu items match path segment \(index + 1)")
            }
            guard try axAncestor(item, is: bar, deadline) else {
                throw failure("target_changed", "The menu item no longer belongs to the selected app menu")
            }
            guard let enabled = try axAttribute(item, kAXEnabledAttribute, deadline) as? Bool else {
                throw failure("unsupported_capability", "Enablement is unavailable for native menu path segment \(index + 1)")
            }
            guard enabled else { throw failure("menu_item_disabled", "Native menu path segment \(index + 1) is disabled") }
            let children = try exactMenuChildren(item, target: target, deadline: deadline)
            if index == path.count - 1 {
                guard children.isEmpty, try actions(item, deadline).contains(kAXPressAction) else {
                    throw failure("unsupported_capability", "The final native menu item is not an invokable command")
                }
                return item
            }
            guard children.count == 1, let menu = children.first,
                  try axAttribute(menu, kAXRoleAttribute, deadline) as? String == kAXMenuRole,
                  try axAncestor(menu, is: item, deadline) else {
                throw failure("unsupported_capability", "The native submenu is unavailable in the current menu tree")
            }
            parent = menu
        }
        throw failure("invalid_request", "Missing native menu path")
    }

    private func scopedAXAction(_ action: String, element: AXUIElement, request: [String: Any],
                                target: NativeTarget, context: RequestContext,
                                verifyReady: () throws -> Void) throws -> [String: Any] {
        try performSemanticPress(deadline: context.deadline, actionName: action, preflight: {
            try self.requireExecutionForeground(request, target, context)
            try context.verify(target.app)
            try verifyReady()
        }, setTimeout: {
            AXUIElementSetMessagingTimeout(element, $0)
        }, dispatch: {
            dtwWithInputAdmission {
                self.executionFocus?.anchor.admitInput()
                return AXUIElementPerformAction(element, action as CFString)
            }
        })
    }

    private func invokeMenu(_ request: [String: Any]) -> [String: Any] {
        do {
            guard let path = request["path"] as? [String], (2...16).contains(path.count),
                  path.allSatisfy({ !$0.isEmpty && $0.unicodeScalars.count <= 256 && !$0.contains("\0") }) else {
                throw failure("invalid_request", "Expected a bounded path of native menu titles")
            }
            let context = try RequestContext(request)
            let target = try NativeTarget(request["target"])
            let window = try validate(target, context)
            guard try menuDestinationBound(target, deadline: context.deadline) else {
                throw failure("unsupported_capability", "The selected window is not the proven document menu context")
            }
            let item = try appMenuCommand(path, target: target, deadline: context.deadline)
            let current = try validate(target, context)
            let currentItem = try appMenuCommand(path, target: target, deadline: context.deadline)
            guard CFEqual(window.element, current.element), CFEqual(item, currentItem) else {
                throw failure("target_changed", "The document window or its menu command changed before dispatch")
            }
            observations = observations.filter { $0.value.target != target }
            return try scopedAXAction(kAXPressAction, element: item, request: request, target: target, context: context) {
                guard try self.menuDestinationBound(target, deadline: context.deadline) else {
                    throw failure("target_changed", "The document menu context changed before dispatch")
                }
            }
        } catch {
            return menuRefusal(error)
        }
    }

    private func menuRefusal(_ error: Error) -> [String: Any] {
        let failure = (error as? NativeFailure)?.json ?? ["error": "native_error", "message": String(describing: error)]
        return failure.merging(["dispatch": "not_dispatched", "evidence": "unverified"]) { _, new in new }
    }

    private func windowMenuElement(_ request: [String: Any], capability: String,
                                   context: RequestContext, target: NativeTarget) throws -> (NativeElement, CandidateWindow) {
        guard let binding = request["binding"] as? String,
              let observation = observations.removeValue(forKey: binding) else {
            throw failure("stale_observation", "Native observation was retired or consumed")
        }
        guard observation.target == target else { throw failure("target_changed", "Binding belongs to another target") }
        observations = observations.filter { $0.value.target != target }
        let identifier = try integer(request["element"], "element")
        guard !observation.menuScope,
              let element = observation.elements.first(where: { $0.id == identifier }),
              element.menuActions.contains(capability) else {
            throw failure("unsupported_capability", "The observed element does not expose this native menu operation")
        }
        let window = try validate(target, context)
        guard CFEqual(window.element, observation.root),
              try owned(element.element, by: window.element, target: target, deadline: context.deadline),
              try axAncestor(element.element, is: window.element, context.deadline) else {
            throw failure("stale_observation", "The native element or its exact window changed")
        }
        try validateRegionElement(element, root: window.element, target: target,
                                  bounds: window.cg.bounds, deadline: context.deadline)
        guard try axAttribute(element.element, kAXEnabledAttribute, context.deadline) as? Bool == true else {
            throw failure("unsupported_capability", "The native menu control is disabled or its state is unavailable")
        }
        return (element, window)
    }

    private func showMenu(_ request: [String: Any]) -> [String: Any] {
        do {
            let context = try RequestContext(request)
            let target = try NativeTarget(request["target"])
            let (element, window) = try windowMenuElement(request, capability: "showMenu", context: context, target: target)
            return try scopedAXAction(kAXShowMenuAction, element: element.element,
                                          request: request, target: target, context: context) {
                guard try actions(element.element, context.deadline).contains(kAXShowMenuAction),
                      try self.focused(target, window.element, context.deadline) else {
                    throw failure("unsupported_capability", "showMenu requires a focused window and the element's current AXShowMenu declaration")
                }
            }
        } catch {
            return menuRefusal(error)
        }
    }

    private func popupMenu(_ popup: AXUIElement, target: NativeTarget,
                           deadline: Deadline) throws -> AXUIElement? {
        let children = try exactMenuChildren(popup, target: target, deadline: deadline)
        guard !children.isEmpty else { return nil }
        guard children.count == 1, let menu = children.first,
              try axAttribute(menu, kAXRoleAttribute, deadline) as? String == kAXMenuRole else {
            throw failure("unsupported_capability", "The pop-up does not expose the supported native menu structure")
        }
        return menu
    }

    private func visibleMenuWindows(_ target: NativeTarget, deadline: Deadline) throws -> [CGRecord] {
        let layer = Int(CGWindowLevelForKey(.popUpMenuWindow))
        return try cgWindowRows(deadline).compactMap { row in
            guard row[kCGWindowOwnerPID as String] as? Int32 == target.app.pid,
                  row[kCGWindowLayer as String] as? Int == layer,
                  row[kCGWindowIsOnscreen as String] as? Bool == true else { return nil }
            guard let menu = cgRecord(row) else {
                throw failure("window_inventory_unproven", "Native menu window metadata is incomplete")
            }
            return menu
        }
    }

    private func selectOption(_ request: [String: Any]) -> [String: Any] {
        do {
            guard let option = request["option"] as? String, !option.isEmpty, option.unicodeScalars.count <= 256,
                  !option.contains("\0") else { throw failure("invalid_request", "Expected a bounded native option title") }
            let context = try RequestContext(request)
            let target = try NativeTarget(request["target"])
            let (element, window) = try windowMenuElement(request, capability: "selectOption", context: context, target: target)
            let popup = element.element
            let deadline = context.deadline
            guard try axAttribute(popup, kAXRoleAttribute, deadline) as? String == kAXPopUpButtonRole,
                  try !webTextValueControl(popup, root: window.element, target: target, deadline: deadline),
                  try axAttribute(popup, kAXValueAttribute, deadline) is String,
                  try actions(popup, deadline).contains(kAXShowMenuAction) else {
                throw failure("unsupported_capability", "selectOption requires a native pop-up button with a readable selection and AXShowMenu")
            }
            guard let result = try dtwWithInputAdmission({
                try self.selectPopupOption(option, popup: popup, request: request, target: target,
                                           window: window.element, context: context)
            }) else { throw failure("closed", "Native input admission is closed") }
            return result
        } catch {
            return menuRefusal(error)
        }
    }

    private func selectPopupOption(_ option: String, popup: AXUIElement, request: [String: Any],
                                    target: NativeTarget, window: AXUIElement, context: RequestContext) throws -> [String: Any] {
        let clock = ProcessInfo.processInfo
        let deadline = context.deadline
        // AXShowMenu may wait in AppKit menu tracking. Leave enough
        // time for a bound read and exact AXCancel before the caller expires.
        let work = deadline.limited(to: min(clock.systemUptime + 0.85, deadline.uptime - 0.4))
        let dispatchContext = RequestContext(deadline: work)
        try requireExecutionForeground(request, target, dispatchContext)
        try dispatchContext.verify(target.app)
        guard try owned(popup, by: window, target: target, deadline: work),
              try focused(target, window, work) else {
            throw failure("focus_changed", "The native pop-up window is not the current foreground receiver")
        }
        guard try visibleMenuWindows(target, deadline: work).isEmpty else {
            throw failure("native_menu_already_open", "The application already has a visible native menu")
        }
        try work.limited(to: work.uptime - 0.25).check()
        try work.prepare(popup)
        executionFocus?.anchor.admitInput()
        let opened = AXUIElementPerformAction(popup, kAXShowMenuAction as CFString)
        var trackedMenu: (element: AXUIElement, window: CGWindowID)?
        var result: [String: Any]
        do {
            while clock.systemUptime < work.uptime {
                try context.verify(target.app)
                let windows = try visibleMenuWindows(target, deadline: work)
                if windows.count == 1, let surface = windows.first,
                   let menu = try popupMenu(popup, target: target, deadline: work),
                   let bounds = try axRect(menu, work), surface.bounds.contains(CGPoint(x: bounds.midX, y: bounds.midY)) {
                    if let trackedMenu {
                        guard trackedMenu.window == surface.id, CFEqual(trackedMenu.element, menu) else {
                            throw failure("target_changed", "The original native option menu was replaced")
                        }
                    } else {
                        trackedMenu = (menu, surface.id)
                    }
                    if try !exactMenuChildren(menu, target: target, deadline: work).isEmpty { break }
                }
                guard [.success, .cannotComplete].contains(opened) else { break }
                Thread.sleep(forTimeInterval: 0.02)
            }
            guard let trackedMenu else {
                throw failure("unsupported_capability", "The native pop-up did not expose a tracked option menu")
            }
            let menu = trackedMenu.element
            let items = try exactMenuTitle(option, under: menu, role: kAXMenuItemRole, target: target, deadline: work)
            guard let item = items.first else { throw failure("option_not_found", "No native option has the requested exact title") }
            guard items.count == 1 else { throw failure("option_ambiguous", "Multiple native options have that title") }
            guard try axAttribute(item, kAXEnabledAttribute, work) as? Bool == true else {
                throw failure("option_disabled", "The matching native option is disabled or its enablement is unavailable")
            }
            guard try actions(menu, work).contains(kAXCancelAction) else {
                throw failure("unsupported_capability", "The native option menu does not declare AXCancel")
            }
            result = try scopedAXAction(kAXPressAction, element: item, request: request,
                                            target: target, context: dispatchContext) {
                guard try self.owned(popup, by: window, target: target, deadline: work),
                      let current = try self.popupMenu(popup, target: target, deadline: work), CFEqual(current, menu) else {
                    throw failure("target_changed", "The exact native pop-up or menu changed before selection")
                }
                let liveItems = try self.exactMenuTitle(option, under: current, role: kAXMenuItemRole,
                                                       target: target, deadline: work)
                guard liveItems.count == 1, let liveItem = liveItems.first, CFEqual(liveItem, item),
                      try axAttribute(item, kAXEnabledAttribute, work) as? Bool == true else {
                    throw failure("target_changed", "Option identity, title or enabled state changed before selection")
                }
                guard try actions(item, work).contains(kAXPressAction),
                      try self.exactMenuChildren(item, target: target, deadline: work).isEmpty else {
                    throw failure("unsupported_capability", "The native option does not expose a single invokable leaf action")
                }
                guard try self.focused(target, window, work),
                      try self.visibleMenuWindows(target, deadline: work).map(\.id) == [trackedMenu.window] else {
                    throw failure("target_changed", "The native pop-up window or visible menu changed before selection")
                }
            }
        } catch {
            result = menuRefusal(error)
        }
        do {
            let cleanup = deadline.limited(to: min(clock.systemUptime + 0.3, deadline.uptime))
            try context.verify(target.app)
            let visible = try visibleMenuWindows(target, deadline: cleanup)
            if !visible.isEmpty {
                guard let trackedMenu, visible.map(\.id) == [trackedMenu.window],
                      let live = try popupMenu(popup, target: target, deadline: cleanup), CFEqual(trackedMenu.element, live),
                      try owned(popup, by: window, target: target, deadline: cleanup),
                      try actions(live, cleanup).contains(kAXCancelAction) else {
                    throw failure("menu_cleanup_unconfirmed", "An open menu could not be identified as the native pop-up's tracked menu")
                }
                try cleanup.prepare(live)
                _ = AXUIElementPerformAction(live, kAXCancelAction as CFString)
                while try !visibleMenuWindows(target, deadline: cleanup).isEmpty {
                    Thread.sleep(forTimeInterval: 0.02)
                }
            } else if trackedMenu == nil && opened == .cannotComplete {
                throw failure("menu_cleanup_unconfirmed", "AXShowMenu timed out without a proven menu transition")
            }
        } catch {
            // Do not make a failed choice look retryable if its preparatory
            // menu is still tracking or could not be checked.
            if result["dispatch"] as? String == "not_dispatched" { result["dispatch"] = "unknown" }
            let cleanup = failure("menu_cleanup_unconfirmed", "The native pop-up could not be confirmed closed: \(error)")
            result["cleanup_error"] = cleanup.json
            if result["error"] == nil {
                result["error"] = cleanup.code
                result["message"] = cleanup.message
            }
            return result
        }
        if result["dispatch"] as? String == "dispatched" {
            do {
                try context.verify(target.app)
                guard try owned(popup, by: window, target: target, deadline: deadline),
                      let value = try axAttribute(popup, kAXValueAttribute, deadline) as? String,
                      value.utf8.elementsEqual(option.utf8) else {
                    throw failure("option_unconfirmed", "The exact native pop-up did not report the selected title")
                }
                result["evidence"] = "confirmed"
                result["postcondition"] = "option_selected"
            } catch {
                result["error"] = "option_unconfirmed"
                result["message"] = "Option input was dispatched without verified selection: \(error)"
            }
        }
        return result
    }

    // AppKit menu tracking can commit its highlighted item even when addressed
    // mouse events name another row (a mouseMoved primer does not fix this).
    // A menu or an inset sheet with a separate backing window can use AXPress
    // at a proven point. Addressing that backing window can miss the AX receiver.
    private func tryNativePointPress(_ request: [String: Any]) -> [String: Any] {
        guard let options = NativeClickOptions(request), options.button == .left,
              options.count == 1, !options.hasModifiers else {
            return ["native_point": true, "dispatch": "not_dispatched", "evidence": "unverified",
                    "error": "unsupported_capability", "message": "Native point press requires an unmodified left click"]
        }
        do {
            let context = try RequestContext(request)
            let target = try NativeTarget(request["target"])
            let surface = try validateSurface(target, context)
            guard let x = request["screen_x"] as? Double, let y = request["screen_y"] as? Double,
                  x.isFinite, y.isFinite, surface.bounds.contains(CGPoint(x: x, y: y)) else {
                throw failure("invalid_point", "Point is outside its current surface")
            }
            let point = CGPoint(x: x, y: y)
            let client: AssociatedRoot?
            do { client = try associatedClientRoot(surface, app: target.app, context) }
            catch let error as NativeFailure where ["ax_unavailable", "association_unavailable"].contains(error.code) {
                client = nil
            }
            guard let client else {
                let sheet = try? focusedInsetSheet(surface, app: target.app, context.deadline)
                if isInsetSheet(target) || sheet?.bounds.contains(point) == true {
                    throw failure("semantic_window_unavailable", "The focused sheet's visible backing surface could not be verified; no input was dispatched")
                }
                return ["native_point": false]
            }
            let root = client.element
            guard try client.insetSheet || axAttribute(root, kAXRoleAttribute, context.deadline) as? String == kAXMenuRole else {
                return ["native_point": false]
            }
            let source = client.insetSheet ? AXUIElementCreateSystemWide() : AXUIElementCreateApplication(target.app.pid)
            let role = client.insetSheet ? kAXButtonRole : kAXMenuItemRole
            func hitControl() throws -> (element: AXUIElement, bounds: CGRect)? {
                try context.deadline.prepare(source)
                var hit: AXUIElement?
                let status = AXUIElementCopyElementAtPosition(source, Float(x), Float(y), &hit)
                try context.deadline.check()
                guard status == .success, let hit, try axPID(hit, context.deadline) == target.app.pid,
                      try axAttribute(hit, kAXRoleAttribute, context.deadline) as? String == role,
                      try axAncestor(hit, is: root, context.deadline),
                      let bounds = try axRect(hit, context.deadline), bounds.contains(point),
                      try axAttribute(hit, kAXEnabledAttribute, context.deadline) as? Bool == true,
                      try actions(hit, context.deadline).contains(kAXPressAction) else { return nil }
                return (hit, bounds)
            }
            guard let hit = try hitControl() else {
                throw failure("element_not_pressable", "Point has no proven enabled control on this surface; no input was dispatched")
            }
            var result = try scopedAXAction(kAXPressAction, element: hit.element, request: request,
                                            target: target, context: context) {
                if request["_frame_check"] as? Bool == true {
                    try self.requireFrameFocus(target, root, context)
                }
                let current = try self.validateSurface(target, context)
                guard current.bounds == surface.bounds,
                      let live = try associatedClientRoot(current, app: target.app, context), client.matches(live) else {
                    throw failure("target_changed", "Surface changed before its point press")
                }
                if client.insetSheet {
                    guard try delegatedAssociatedPoint(point, surface: current, app: target.app, context),
                          let newHit = try hitControl(), CFEqual(hit.element, newHit.element), hit.bounds == newHit.bounds else {
                        throw failure("target_changed", "Sheet button or its visible point changed before press")
                    }
                } else {
                    guard try axAncestor(hit.element, is: live.element, context.deadline),
                          try axRect(hit.element, context.deadline) == hit.bounds else {
                        throw failure("target_changed", "Menu item changed before its point press")
                    }
                }
                try self.requireExecutionForeground(request, target, context)
            }
            result["native_point"] = true
            result["point_kind"] = client.insetSheet ? "sheet" : "menu"
            return result
        } catch let error as NativeFailure {
            return error.json.merging(["native_point": true, "dispatch": "not_dispatched", "evidence": "unverified"]) { _, new in new }
        } catch {
            return ["native_point": true, "dispatch": "not_dispatched", "evidence": "unverified",
                    "error": "native_error", "message": String(describing: error)]
        }
    }

    // Escape on an inset sheet uses its native cancel button. Keep acknowledgement
    // of that press independent of any later observation of the sheet.
    private func trySheetCancel(_ request: [String: Any]) -> [String: Any] {
        guard let keys = request["keys"] as? [String], keys.count == 1,
              dtwKeyCode(keys[0]) == dtwKeyCode("ESC") else { return ["native_cancel": false] }
        do {
            let context = try RequestContext(request)
            let target = try NativeTarget(request["target"])
            let window = try validate(target, context)
            guard isInsetSheet(target) else {
                throw failure("target_changed", "The selected sheet is no longer available")
            }
            func cancelButton(_ root: AXUIElement) throws -> AXUIElement? {
                let deadline = context.deadline
                guard try windowServerFrontmost(target.app.pid, deadline), try focused(target, root, deadline),
                      let button = axElement(try axAttribute(root, kAXCancelButtonAttribute, deadline)),
                      try owned(button, by: root, target: target, deadline: deadline),
                      try axAttribute(button, kAXRoleAttribute, deadline) as? String == kAXButtonRole,
                      try axAttribute(button, kAXEnabledAttribute, deadline) as? Bool == true,
                      try actions(button, deadline).contains(kAXPressAction) else { return nil }
                return button
            }
            guard let button = try cancelButton(window.element) else {
                throw failure("element_not_pressable", "The focused sheet has no verified enabled Cancel button; Escape was not dispatched")
            }
            observations = observations.filter { $0.value.target != target }
            return try scopedAXAction(kAXPressAction, element: button, request: request, target: target, context: context) {
                let live = try self.validate(target, context)
                guard CFEqual(live.element, window.element), let current = try cancelButton(live.element),
                      CFEqual(current, button) else {
                    throw failure("target_changed", "Sheet or its Cancel button changed before Escape")
                }
            }
        } catch {
            return menuRefusal(error)
        }
    }

    private func press(_ request: [String: Any]) -> [String: Any] {
        pressedWindow = nil
        do {
            guard let binding = request["binding"] as? String,
                  var observation = observations.removeValue(forKey: binding) else {
                throw failure("stale_observation", "Native observation was retired or consumed")
            }
            observation.locatorScope = NativeLocatorScope.forInput(request, retained: observation.locatorScope)
            let context = try RequestContext(request)
            let target = try NativeTarget(request["target"])
            observations = observations.filter { $0.value.target != target }
            let id = try integer(request["element"], "element")
            guard observation.target == target else { throw failure("target_changed", "Binding belongs to another target") }
            guard let element = observation.elements.first(where: { $0.id == id }), element.canPress else {
                throw failure("element_not_pressable", "Element is absent or outside the supported press subset")
            }
            let window = try validate(target, context)
            guard CFEqual(window.element, observation.root) else {
                throw failure("stale_observation", "Original AX root changed before press; observe again")
            }
            try proveLocatorInput(observation, request, element: element, window: window, setter: false, deadline: context.deadline)
            let role = try axAttribute(element.element, kAXRoleAttribute, context.deadline) as? String ?? ""
            let enabled = try axAttribute(element.element, kAXEnabledAttribute, context.deadline) as? Bool
            let menuAction = try menuOwned(element.element, target: target, deadline: context.deadline)
            guard let capability = try pressCapability(element.element, role: role, enabled: enabled, window: window.element,
                                                       target: target, deadline: context.deadline) else {
                throw failure("element_not_pressable", "Current role, enabled state, ancestry or AXPress support changed")
            }
            let focusText: Bool
            let selection: AXUIElement?
            switch (element.pressCapability, capability) {
            case (.action?, .action): focusText = false; selection = nil
            case (.focus?, .focus): focusText = true; selection = nil
            case (.selection(let observed)?, .selection(let current)):
                guard CFEqual(observed, current) else { throw failure("target_changed", "Collection item changed before selection") }
                focusText = false; selection = current
            default: throw failure("target_changed", "Semantic press capability changed; observe again")
            }
            let textReceiver = try selection == nil && textInputReceiver(role: role) {
                try settable(element.element, role: role, enabled: enabled == true, window: window.element,
                             target: target, deadline: context.deadline)
            }
            if textReceiver || selection != nil {
                try validateEditableMeaning(element, role: role, deadline: context.deadline)
            }
            let webTextReceiver = try textReceiver && webTextValueControl(element.element,
                root: window.element, target: target, deadline: context.deadline)
            let modalPress = try selection == nil && backgroundRequiresForeground(window.element, deadline: context.deadline)
            let menuNeedsForeground = try menuAction && !menuDestinationBound(target, deadline: context.deadline)
            if webTextReceiver || modalPress || menuNeedsForeground {
                if try !focused(target, window.element, context.deadline) {
                    // This entire preflight is read-only. Retain just this exact
                    // credential for the one post-activation action.
                    observations[binding] = observation
                    return ["dispatch":"not_dispatched", "evidence":"unverified",
                            "foreground_plan":["reason":webTextReceiver ? "semantic_text_focus" : menuNeedsForeground ? "native_menu_press" : "native_modal_press", "visual":false]]
                }
            }
            let finalWindow = try validate(target, context)
            guard try owned(element.element, by: finalWindow.element, target: target, deadline: context.deadline) else {
                throw failure("target_changed", "Element ancestry changed before dispatch")
            }
            try validateRegionElement(element, root: finalWindow.element, target: target,
                                      bounds: finalWindow.cg.bounds, deadline: context.deadline)
            let actionElement = selection ?? element.element
            var cueAnchor: SemanticCueAnchor?
            var result = try performSemanticPress(deadline: context.deadline,
                actionName: selection != nil ? "AXSelected" : focusText ? "AXFocus" : "AXPress", preflight: {
                try self.requireExecutionForeground(request, target, context)
                if menuAction {
                    let ready = try menuNeedsForeground
                        ? self.focused(target, finalWindow.element, context.deadline)
                        : self.menuDestinationBound(target, deadline: context.deadline)
                    guard ready else { throw failure("target_changed", "App menu destination changed before dispatch") }
                }
                if observation.locatorScope == nil {
                    try self.validateRetainedName(element, deadline: context.deadline)
                }
                if !menuAction {
                    cueAnchor = self.prepareSemanticCue(request, observation: observation, action: actionElement,
                                                        window: finalWindow, deadline: context.deadline)
                }
                let ready = try locatorPressWindow(finalWindow, verify: request["_locator_absent"] != nil,
                    proveAbsence: {
                        try self.proveFinalAbsence(request, in: observation, context: context)
                    }, validateForInput: {
                        let current = try self.validate(target, context, input: true)
                        try self.requireExecutionForeground(request, target, context)
                        return current
                    })
                try self.proveLocatorInput(observation, request, element: element, window: ready, setter: false,
                                           deadline: context.deadline)
            }, setTimeout: {
                AXUIElementSetMessagingTimeout(actionElement, $0)
            }, dispatch: {
                // The gate refuses before entry. Once entered, AX may already
                // have delivered effects, regardless of its eventual error.
                return try dtwWithInputAdmission {
                    try checkLocatorAdmission(request)
                    self.executionFocus?.anchor.admitInput()
                    if let selection {
                        return AXUIElementSetAttributeValue(selection, kAXSelectedAttribute as CFString, kCFBooleanTrue)
                    }
                    if focusText {
                        return AXUIElementSetAttributeValue(element.element, kAXFocusedAttribute as CFString, kCFBooleanTrue)
                    }
                    return AXUIElementPerformAction(element.element, kAXPressAction as CFString)
                }
            })
            if result["dispatch"] as? String == "dispatched", request["_locator_absent"] != nil,
               let pinned = observation.locatorScope?.window {
                pressedWindow = (target, pinned)
            }
            var readbackWindow: CandidateWindow?
            if textReceiver, result["dispatch"] as? String == "dispatched" {
                do {
                    let deadline = context.deadline.limited(to: ProcessInfo.processInfo.systemUptime + 0.25)
                    let _: Bool = try waitForEstablishedFocus(remaining: {
                        deadline.uptime - ProcessInfo.processInfo.systemUptime
                    }, check: {
                        try deadline.check(); try context.verify(target.app)
                        try self.requireExecutionForeground(request, target, context)
                    }, read: {
                        let current = try self.validate(target, context)
                        guard CFEqual(current.element, observation.root),
                              try self.owned(element.element, by: current.element, target: target, deadline: deadline) else {
                            throw failure("target_changed", "Text receiver ancestry changed after focus input")
                        }
                        guard try self.valueReceiverMatches(element.element, target: target, deadline: deadline) else { return nil }
                        readbackWindow = current
                        return true
                    }, wait: { CFRunLoopRunInMode(.defaultMode, $0, false) })
                    result["evidence"] = "confirmed"
                    result["postcondition"] = "element_focused"
                    confirmedEditor = (target, observation.root, element)
                } catch {
                    // A positive AX reply already proved dispatch. A missing
                    // receiver postcondition cannot erase that provider receipt.
                    result["evidence"] = "unverified"
                    result["error"] = "text_focus_unconfirmed"
                    result["message"] = "Text focus was dispatched but the exact receiver was not confirmed; inspect before new input: \(error)"
                }
            } else if let selection, result["dispatch"] as? String == "dispatched" {
                do {
                    let currentWindow = try validate(target, context)
                    guard try owned(selection, by: currentWindow.element, target: target, deadline: context.deadline),
                          try axAttribute(selection, kAXSelectedAttribute, context.deadline) as? Bool == true else {
                        result["error"] = "selection_unconfirmed"
                        result["message"] = "Collection selection was dispatched but its selected state was not confirmed; inspect before another action"
                        return result
                    }
                    readbackWindow = currentWindow
                    result["evidence"] = "confirmed"
                    result["postcondition"] = "element_selected"
                } catch {
                    result["error"] = "selection_unconfirmed"
                    result["message"] = "Collection selection readback failed after dispatch: \(error)"
                }
            }
            attachSemanticCue(to: &result, anchor: cueAnchor, request: request, target: target,
                              readbackWindow: readbackWindow, collectionSelection: selection != nil, deadline: context.deadline)
            return result
        } catch let error as NativeFailure {
            return error.json.merging(["dispatch": "not_dispatched", "evidence": "unverified"]) { _, new in new }
        } catch {
            return ["dispatch": "not_dispatched", "evidence": "unverified",
                    "error": "native_error", "message": String(describing: error)]
        }
    }

    func call(_ request: [String: Any]) -> [String: Any] {
        let operation = request["operation"] as? String ?? ""
        do {
            // Cleanup has no input side effect and must work after a deadline.
            if operation == "release" {
                guard let binding = request["binding"] as? String else {
                    throw failure("invalid_request", "Missing native binding")
                }
                return ["released": observations.removeValue(forKey: binding) != nil]
            }
            if operation == "end_input_scope" {
                endInputScope()
                return ["ended": true]
            }
            if operation == "end_execution" { return endExecution() }
            // Only active input gets a bounded assertion. Observations,
            // waits and idle MCP connections never acquire or renew one.
            if request["_defer_foreground"] as? Bool == true || operation == "begin_execution_focus" ||
                (operation == "validate_background" && request["consume"] as? Bool == true) {
                displayGuard.begin()
            }
            if operation == "begin_execution_focus" { return beginExecutionFocus(request) }
            if operation == "press" { return press(request) }
            if operation == "try_native_point_press" { return tryNativePointPress(request) }
            if operation == "try_sheet_cancel" { return trySheetCancel(request) }
            if operation == "set_value" { return setValue(request) }
            if operation == "invoke_menu" { return invokeMenu(request) }
            if operation == "show_menu" { return showMenu(request) }
            if operation == "select_option" { return selectOption(request) }
            if ["focus", "type_text", "keypress", "scroll"].contains(operation) { return windowInput(request) }
            let context = try RequestContext(request)
            switch operation {
            case "prepare_foreground":
                let target = try NativeTarget(request["target"])
                let surface = try validateSurface(target, context)
                let window: CandidateWindow?
                if request["_frame_check"] as? Bool == true {
                    guard request["_allow_activation"] as? Bool == false else {
                        throw failure("stale_scene", "A checked image cannot authorize application activation")
                    }
                    let current = try validate(target, context, input: false)
                    try requireFrameFocus(target, current.element, context)
                    window = current
                } else if request["visual"] as? Bool == true { window = nil }
                else {
                    do { window = try validate(target, context) }
                    catch let error as NativeFailure where error.code == "semantic_window_unavailable" { window = nil }
                }
                let isMenu = try window.map { try axAttribute($0.element, kAXRoleAttribute, context.deadline) as? String == kAXMenuRole } ?? false
                if isMenu && request["_frame_check"] as? Bool == true {
                    throw failure("stale_scene", "A checked image cannot authorize a process-only menu click")
                }
                try requireExecutionForeground(request, target, context)
                let executionScoped = request["_execution_foreground"] as? Bool == true || executionScopeActive()
                try trackForegroundInput(target, isMenu ? nil : window?.element, context,
                                allowActivation: !executionScoped && request["_allow_activation"] as? Bool != false,
                                executionScoped: executionScoped)
                return ["prepared": true,
                        "target": target.json, "bounds": surface.coordinates, "surface_owner": surfaceOwner(target)]
            case "validate_execution_focus": return try validateExecutionFocus(request, context)
            case "validate_background":
                let target = try NativeTarget(request["target"])
                try requireExecutionForeground(request, target, context)
                let milliseconds = try integer(request["deadline_unix_ms"], "deadline_unix_ms")
                let keyboard = request["keyboard"] as? Bool == true
                if request["step"] as? Bool == true {
                    guard let validation = backgroundValidation,
                          validation.matches(target: target, deadlineMilliseconds: milliseconds, keyboard: keyboard) else {
                        throw failure("invalid_request", "Background input step has no matching admitted action")
                    }
                    let current = try validateSurface(target, validation.context)
                    guard dtwAccessibilityGranted() else {throw failure("permission_required","Accessibility access is no longer granted")}
                    if let frameWindow = validation.frameWindow {
                        try requireFrameFocus(target, frameWindow, validation.context)
                    }
                    if let admitted = validation.chromeHover {
                        guard let live = try chromeWebHover(target, point: admitted.point, context: validation.context),
                              live.focused, CFEqual(admitted.area, live.area) else {
                            throw failure("target_changed", "Chrome hover lost its focused web area or the cursor left that area")
                        }
                    }
                    try validation.checkModalState { _ = try self.validateSurface(target, validation.context) }
                    if let field = validation.textTarget, let root = validation.window {
                        try checkTextTarget(field, target: target, root: root, deadline: validation.context.deadline)
                    }
                    try validation.context.verify(target.app)
                    try requireExecutionForeground(request, target, validation.context)
                    let modal = try nativeModalKeyboardReceiver(validation.window, deadline: validation.context.deadline)
                    if !keyboard && modal {
                        throw failure("background_route_changed", "The addressed middle-click receiver became modal")
                    }
                    return ["target": target.json, "bounds": current.coordinates, "surface_owner": surfaceOwner(target),
                            "background_requires_foreground": modal]
                }
                backgroundValidation = nil
                if !keyboard {
                    let current = try validateSurface(target, context)
                    let checkedFrame = request["_frame_check"] as? Bool == true
                    guard dtwAccessibilityGranted(request: !checkedFrame) else {
                        let error = dtwPermissionError("accessibility", passive: checkedFrame)
                        throw failure("permission_required", error["message"] as! String, details:error["details"] as? [String:Any])
                    }
                    let frameWindow = checkedFrame ? try validate(target, context, input: false) : nil
                    if let frameWindow { try requireFrameFocus(target, frameWindow.element, context) }
                    // AX is optional for ordinary visual input. Only a proven
                    // native Open panel selects its separately verified route.
                    let framework = try inputFramework(target, context)
                    var openPanel = false
                    var pointerKeyWindow = false
                    var middleClickWindow: AXUIElement?
                    if framework == "appkit", let window = frameWindow ?? (try? validate(target, context, input: false)) {
                        openPanel = nativeRemoteFilePanel(
                            role: (try? axAttribute(window.element, kAXRoleAttribute, context.deadline)) as? String,
                            identifier: (try? axAttribute(window.element, kAXIdentifierAttribute, context.deadline)) as? String)
                        // Ordinary AppKit is the only established addressed middle receiver.
                        if request["pointer_operation"] as? String == "click",
                           request["pointer_button"] as? String == "middle",
                           current.pid == target.app.pid, !openPanel,
                           associatedSurfaces[WindowSlot(app: target.app, id: target.nativeID)] == nil,
                           (try? axAttribute(window.element, kAXRoleAttribute, context.deadline)) as? String == kAXWindowRole,
                           (try? axAttribute(window.element, kAXSubroleAttribute, context.deadline)) as? String == kAXStandardWindowSubrole,
                           (try? nativeModalKeyboardReceiver(window.element, deadline: context.deadline)) == false {
                            middleClickWindow = window.element
                        }
                        if request["_execution_foreground"] as? Bool != true,
                           let operation = request["pointer_operation"] as? String,
                           operation == "drag" || (operation == "click" && (request["pointer_button"] as? String ?? "left") == "left"),
                           let point = request["pointer_point"] as? [Double], point.count == 2,
                           point.allSatisfy({ $0.isFinite }), current.bounds.contains(CGPoint(x: point[0], y: point[1])) {
                            var hit: AXUIElement?
                            try context.deadline.prepare(AXUIElementCreateApplication(target.app.pid))
                            if AXUIElementCopyElementAtPosition(AXUIElementCreateApplication(target.app.pid),
                                Float(point[0]), Float(point[1]), &hit) == .success, let hit,
                               let path = try? ownedPointerReceiverPath(hit, root: window.element,
                                    pid: target.app.pid, deadline: context.deadline),
                               nativePointerReceiverNeedsKeyWindow(operation: operation,
                                    button: request["pointer_button"] as? String, roles: path.map { $0.role },
                                    windowSubrole: (try? axAttribute(window.element, kAXSubroleAttribute, context.deadline)) as? String) {
                                pointerKeyWindow = try !(windowServerFrontmost(target.app.pid, context.deadline)
                                    && focused(target, window.element, context.deadline))
                            }
                        }
                    }
                    var hover: ChromeWebHover?
                    if framework == "chromium", request["pointer_operation"] as? String == "move",
                       try context.app(target.app.pid)?.metadata.identifier == "com.google.Chrome",
                       let xy = request["pointer_point"] as? [Double], xy.count == 2,
                       xy.allSatisfy({ $0.isFinite }) {
                        hover = try? chromeWebHover(target, point: CGPoint(x: xy[0], y: xy[1]), context: context)
                    }
                    try context.deadline.check()
                    try requireExecutionForeground(request, target, context)
                    if request["consume"] as? Bool == true {
                        backgroundValidation = BackgroundInputValidation(target:target, deadlineMilliseconds:milliseconds,
                            keyboard:false, context:context, window:middleClickWindow,
                            chromeHover: hover.flatMap { $0.focused ? $0 : nil }, frameWindow: frameWindow?.element)
                    }
                    return ["target":target.json,"bounds":current.coordinates,"surface_owner":surfaceOwner(target),
                            "input_framework":framework,"native_open_panel":openPanel,
                            "inset_sheet":isInsetSheet(target),
                            "ordinary_appkit_middle_receiver":middleClickWindow != nil,
                            "pointer_key_window_required":pointerKeyWindow,
                            "chrome_web_hover":hover.map { $0.focused ? "directed" : "needs_focus" } as Any? ?? NSNull(),
                            "chromium":framework == "chromium"]
                }
                // Missing or unreadable AX/modal proof stays an error. It cannot
                // grant activation or replace the exact keyboard destination.
                let current = try validateSurface(target, context)
                let candidate = try validate(target, context)
                let window = candidate.element
                let framework = try inputFramework(target, context)
                let openPanel = try framework == "appkit" && nativeRemoteFilePanel(
                    role: axAttribute(window, kAXRoleAttribute, context.deadline) as? String,
                    identifier: axAttribute(window, kAXIdentifierAttribute, context.deadline) as? String)
                let result: [String: Any] = ["target": target.json, "bounds": current.coordinates,
                    "surface_owner": surfaceOwner(target), "input_framework": framework,
                    "native_open_panel": openPanel, "inset_sheet": isInsetSheet(target),
                    "background_requires_foreground": try nativeModalKeyboardReceiver(window,
                        deadline: context.deadline)]
                if request["consume"] as? Bool == true {
                    let field = try textTarget(request, target: target, window: candidate, context: context)
                    let validation = BackgroundInputValidation(target: target, deadlineMilliseconds: milliseconds,
                        keyboard: keyboard, context: context, window: window, textTarget: field)
                    try validation.checkModalState { _ = try self.validateSurface(target, validation.context) }
                    // A clean capability decline may still take the foreground
                    // route. Preserve only this credential for its live check.
                    let retained = request["binding"] as? String
                    observations = observations.filter { $0.value.target != target || $0.key == retained }
                    try context.verify(target.app)
                    backgroundValidation = validation
                }
                try requireExecutionForeground(request, target, context)
                return result
            case "validate_input_owner":
                let app = try NativeApp(request["app"])
                try context.verify(app)
                if let owner = request["surface_owner"] as? [String:Any] {
                    let pid = try integer(owner["pid"], "surface owner PID")
                    let birth = try integer(owner["generation"], "surface owner generation")
                    guard pid > 0, pid <= UInt64(Int32.max), try context.startStamp(Int32(pid)) == birth else {
                        throw failure("app_changed", "Original input surface owner changed")
                    }
                }
                return ["app": app.json]
            case "resolve_app":
                guard let identifier = request["app_id"] as? String else { throw failure("invalid_request", "Missing application target") }
                return try context.applicationTarget(identifier)
            case "launch_app", "quit_app", "close_window":
                let result = lifecycle(request)
                if let scope = executionFocus, let rawTarget = request["target"] as? [String: Any],
                   let app = try? NativeApp(rawTarget["app"]) {
                    let closedWindow = (try? NativeTarget(rawTarget))?.nativeID
                    if let terminal = confirmedExecutionTerminal(operation: operation,
                        evidence: result["evidence"] as? String, postcondition: result["postcondition"] as? String,
                        sameApp: scope.app == app, closedWindow: closedWindow, anchorWindow: scope.anchor.id) {
                        executionFocus?.terminal = terminal
                    }
                }
                return result
            case "keypress_app", "focus_app": return appKeypress(request)
            case "catalog": return try context.catalog()
            case "discover_apps": return try context.discoverApplications()
            case "application_exited":
                let app = try NativeApp(request["app"])
                let exited = try context.hasExited(app)
                if exited, try context.startStamp(app.pid) != nil {
                    throw failure("app_changed", "A different process incarnation occupies the original PID")
                }
                if !exited { try context.verify(app) }
                if exited, let scope = executionFocus,
                   let terminal = confirmedExecutionTerminal(operation: operation,
                    evidence: "confirmed", postcondition: "application_exited",
                    sameApp: scope.app == app, closedWindow: nil, anchorWindow: scope.anchor.id) {
                    // An AX button can finish a previously pending quit. The
                    // same positive kernel proof used by the final view ends
                    // this exact input scope; never validate/raise its dead root.
                    executionFocus?.terminal = terminal
                }
                return ["exited": exited]
            case "windows": return try listWindows(NativeApp(request["app"]), context)
            case "bind_window": return try bindWindow(request, context)
            case "probe_window_state": return try probeWindowState(request, context)
            case "observe": return try readOnlySemantics { try observe(request, context) }
            case "observe_next": return try readOnlySemantics { try observeNext(request, context) }
            case "visual_sample": return try readOnlySemantics { try visualSample(request, context) }
            case "group_hints": return try groupHints(request, context)
            case "read_text": return try readText(request, context)
            case "resolve_scroll_anchor": return try scrollAnchor(request, context, validating: false)
            case "validate_scroll_anchor": return try scrollAnchor(request, context, validating: true)
            case "validate":
                let target = try NativeTarget(request["target"])
                let current = try validateSurface(target, context)
                return ["target": target.json, "bounds": current.coordinates, "surface_owner": surfaceOwner(target),
                        "inset_sheet": isInsetSheet(target)]
            default: throw failure("invalid_request", "Unknown native operation")
            }
        } catch let error as NativeFailure {
            if operation == "press" {
                return error.json.merging(["dispatch": "not_dispatched", "evidence": "unverified"]) { _, new in new }
            }
            return error.json
        } catch { return failure("native_error", String(describing: error)).json }
    }
}

private let nativeStore = NativeStore()

// Stop execution observers without changing foreground, window order or pointer.
@_cdecl("dtw_end_execution")
public func dtwEndExecution(_ timeoutMilliseconds: UInt32) -> Bool {
    let until = ProcessInfo.processInfo.systemUptime + Double(timeoutMilliseconds) / 1_000
    while !nativeStore.lock.try() {
        if ProcessInfo.processInfo.systemUptime >= until { return false }
        Thread.sleep(forTimeInterval: 0.005)
    }
    defer { nativeStore.lock.unlock() }
    _ = nativeStore.endExecution()
    return true
}

// Scene.swift calls this immediately before its own admitted pixel dispatch.
// Every pixel operation requires the same typed target as the semantic provider.
func dtwValidatePixelTarget(_ request: [String: Any]) -> [String: Any]? {
    nativeStore.lock.lock()
    defer { nativeStore.lock.unlock() }
    do {
        let context = try RequestContext(request)
        let target = try NativeTarget(request["target"])
        let surface = try nativeStore.validateSurface(target, context)
        guard let owner = request["surface_owner"] as? [String: Any],
              let pid = owner["pid"] as? Int32, pid == surface.pid,
              let birth = owner["generation"] as? UInt64,
              try context.startStamp(pid) == birth else {
            throw failure("target_changed", "Actual surface owner changed before pixel input")
        }
        try nativeStore.validateVisualInput(target, context)
        return nil
    } catch let error as NativeFailure { return error.json }
    catch { return failure("native_error", String(describing: error)).json }
}

@_cdecl("dtw_native_call")
public func dtwNativeCall(_ input: UnsafePointer<CChar>?) -> UnsafeMutablePointer<CChar>? {
    autoreleasepool {
        let result: [String: Any]
        if let input, let data = String(cString: input).data(using: .utf8),
           data.count <= 1_048_576,
           let request = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any] {
            nativeStore.lock.lock()
            result = dtwWithReadLimit(request) { nativeStore.call(request) }
            nativeStore.lock.unlock()
        } else { result = failure("invalid_request", "Native request must be a JSON object under 1 MiB").json }
        guard let data = try? JSONSerialization.data(withJSONObject: result, options: [.sortedKeys]) else {
            return strdup("{\"error\":\"native_error\",\"message\":\"Native response serialization failed\"}")
        }
        return strdup(String(decoding: data, as: UTF8.self))
    }
}

@_cdecl("dtw_native_free")
public func dtwNativeFree(_ pointer: UnsafeMutablePointer<CChar>?) { free(pointer) }

// A native title bar is a window-manager operation, not a content drag. The
// close control and AX hit establish the title strip; labels/rectangles alone
// never identify another application's window. Position is set exactly once.
func dtwMoveNativeTitlebar(_ request: [String:Any], destinationVisible: (CGRect)->Bool) -> [String:Any]? {
    nativeStore.lock.lock()
    defer { nativeStore.lock.unlock() }
    var attempted = false
    do {
        let context = try RequestContext(request)
        let target = try NativeTarget(request["target"])
        let window = try nativeStore.validate(target,context,input:false)
        guard let path=request["path"] as? [[String:Double]],let first=path.first,let last=path.last,
              let x=first["x"],let y=first["y"],let endX=last["x"],let endY=last["y"],
              let close=axElement(try axAttribute(window.element,kAXCloseButtonAttribute,context.deadline)),
              let button=try axRect(close,context.deadline),
              let rect=try axRect(window.element,context.deadline),
              button.minY >= rect.minY,button.maxY <= rect.minY+80,
              y >= button.minY,y <= button.maxY,x > button.maxX+12,x < rect.maxX-12 else { return nil }
        var hit: AXUIElement?
        try context.deadline.prepare(AXUIElementCreateApplication(target.app.pid))
        guard AXUIElementCopyElementAtPosition(AXUIElementCreateApplication(target.app.pid),Float(x),Float(y),&hit) == .success,
              let hit else { return nil }
        let title=axElement(try axAttribute(window.element,kAXTitleUIElementAttribute,context.deadline))
        guard CFEqual(hit,window.element) || title.map({CFEqual(hit,$0)}) == true else { return nil }
        var settable: DarwinBoolean = false
        try context.deadline.prepare(window.element)
        guard AXUIElementIsAttributeSettable(window.element,kAXPositionAttribute as CFString,&settable) == .success,settable.boolValue else {
            return ["dispatch":"not_dispatched","evidence":"unverified","error":"window_move_unsupported","message":"This proven title bar has no writable native window position"]
        }
        var point=CGPoint(x:rect.minX+endX-x,y:rect.minY+endY-y)
        guard destinationVisible(CGRect(origin:point,size:rect.size)) else {
            return ["dispatch":"not_dispatched","evidence":"unverified","error":"display_proof_unavailable","message":"Window movement must remain fully on one display"]
        }
        guard let value=AXValueCreate(.cgPoint,&point) else { throw failure("input_unavailable","Cannot prepare native window position") }
        _ = try nativeStore.validate(target,context,input:false)
        try context.deadline.check()
        guard let result=dtwWithInputAdmission({attempted=true;return AXUIElementSetAttributeValue(window.element,kAXPositionAttribute as CFString,value)}),result == .success else {
            throw failure("window_move_unconfirmed","Native position may have changed; inspect the returned window bounds")
        }
        return ["dispatch":"dispatched","evidence":"unverified","route":"native_window_position"]
    } catch let error as NativeFailure {
        if !attempted && requiresVisualInput(error) { return nil }
        return error.json.merging(["dispatch":attempted ? "unknown":"not_dispatched","evidence":"unverified"]){_,new in new}
    } catch { return ["dispatch":attempted ? "unknown":"not_dispatched","evidence":"unverified","error":"native_error","message":String(describing:error)] }
}
