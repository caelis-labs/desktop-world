// No GUI, TCC access, live WindowServer rows, captures or input operations.
import CoreGraphics
import Foundation

@main struct WitnessVisibilityTests {
    static func image(_ side: Int, _ order: CGBitmapInfo, _ alpha: CGImageAlphaInfo, _ offset: Int,
                      opaque: Bool = false) -> CGImage {
        let stride = side * 4 + 16
        var data = Data(repeating: 17, count: stride * side)
        for y in 0..<side {
            for x in 0..<side { data[y * stride + x * 4 + offset] = 0 }
        }
        if opaque { data[(side - 1) * stride + (side - 1) * 4 + offset] = 1 }
        return CGImage(width: side, height: side, bitsPerComponent: 8, bitsPerPixel: 32, bytesPerRow: stride,
                       space: CGColorSpaceCreateDeviceRGB(),
                       bitmapInfo: order.union(CGBitmapInfo(rawValue: alpha.rawValue)),
                       provider: CGDataProvider(data: data as CFData)!, decode: nil,
                       shouldInterpolate: false, intent: .defaultIntent)!
    }

    static func main() {
        for n in [8, 16] {
            let layouts: [(CGBitmapInfo, CGImageAlphaInfo, Int)] = [
                (.byteOrder32Little, .premultipliedFirst, 3), (.byteOrder32Big, .premultipliedLast, 3),
                (.byteOrder32Little, .premultipliedLast, 0), (.byteOrder32Big, .premultipliedFirst, 0)]
            for (order, alpha, offset) in layouts {
                precondition(WitnessVisibility.clearAlpha(image(n, order, alpha, offset), side: n))
                precondition(!WitnessVisibility.clearAlpha(image(n, order, alpha, offset, opaque: true), side: n))
                precondition(!WitnessVisibility.clearAlpha(image(n, order, alpha, offset), side: n * 2))
            }
            precondition(!WitnessVisibility.clearAlpha(image(n, .byteOrder32Little, .noneSkipFirst, 3), side: n))
        }
        let screen = CGRect(x: 0, y: 0, width: 1200, height: 900)
        let target = CGRect(x: 500, y: 200, width: 300, height: 180)
        let scope = WitnessVisibility(pid: 100, id: 5, destination: CGPoint(x: 600, y: 300), display: screen, scale: 2)
        func row(_ pid: Int32, _ id: UInt32, _ layer: Int, _ rect: CGRect) -> [String: Any] {
            [kCGWindowOwnerPID as String: pid, kCGWindowNumber as String: id, kCGWindowLayer as String: layer,
             kCGWindowAlpha as String: 1.0, kCGWindowBounds as String: rect.dictionaryRepresentation]
        }
        let own = row(100, 5, 0, target)
        let full = row(101, 6, 20, screen)
        let cursor = row(102, 7, Int(CGWindowLevelForKey(.cursorWindow)), scope.region)
        let server = URL(fileURLWithPath: "/System/Library/PrivateFrameworks/SkyLight.framework/Resources/WindowServer")
            .resolvingSymlinksInPath().standardizedFileURL.path
        func classify(_ rows: [[String: Any]], path: String? = nil, birth: UInt64? = 1)
            -> [WitnessVisibility.Surface]? {
            scope.classify(rows, birth: { _ in birth }, executable: { _ in path })
        }
        let expected = classify([full, own])
        precondition(expected?.count == 2)
        precondition(classify([cursor, full, own], path: server) == expected)
        precondition(classify([cursor, full, own], path: "/tmp/WindowServer") == nil)
        precondition(classify([cursor, own]) == nil)
        precondition(classify([row(102, 7, 20, scope.region), own], path: server) == nil)
        precondition(classify([row(101, 6, 20, target), own]) == nil)
        precondition(classify([row(100, 6, 20, screen), own]) == nil)
        precondition(classify([full, row(103, 5, 0, target)]) == nil)
        precondition(classify([full]) == nil)
        precondition(classify([full, own], birth: nil) == nil)
        precondition(classify([full, own], birth: 2) != expected)
        precondition(classify([own, full]) != expected)
        let cover = WitnessVisibility.Occluder(pid: 500, birth: 17, id: 12)
        let partial = row(500, 12, 0, target.offsetBy(dx: 90, dy: 36))
        func covered(_ rows: [[String: Any]], birth: UInt64? = 17) -> Bool {
            cover.overlaps(pid: 100, id: 5, rows: rows, processBirth: birth)
        }
        precondition(covered([full, partial, own]))
        precondition(!covered([own, partial]))
        precondition(!covered([partial, own], birth: 18))
        precondition(!covered([partial, own], birth: nil))
        precondition(!covered([partial, partial, own]))
        precondition(!covered([row(501, 12, 0, target.offsetBy(dx: 90, dy: 36)), own]))
        precondition(!covered([row(500, 13, 0, target.offsetBy(dx: 90, dy: 36)), own]))
        precondition(!covered([row(500, 12, 0, screen), own]))
        precondition(!covered([row(500, 12, 0, target.offsetBy(dx: 300, dy: 0)), own]))
        precondition(!covered([row(500, 12, 0, target.offsetBy(dx: 285, dy: 0)), own]))
        var faded = partial
        faded[kCGWindowAlpha as String] = 0.4
        precondition(!covered([faded, own]))
        print("Synthetic visibility controls passed")
    }
}
