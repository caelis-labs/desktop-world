// An isolated non-persistent viewer for the unmodified review-desk fixture.
// No DOM bridge, injected scripts, input helpers, or application data.
import AppKit
import WebKit

let folder = URL(fileURLWithPath: CommandLine.arguments[1], isDirectory: true)
let source = URL(string: CommandLine.arguments[2])!
guard source.scheme == "http",
      source.host == "127.0.0.1", source.port != nil else { exit(2) }

final class Viewer: NSObject, NSApplicationDelegate, WKNavigationDelegate {
    let window = NSWindow(contentRect: NSRect(x: 140, y: 110, width: 920, height: 720),
                          styleMask: [.titled, .closable, .resizable], backing: .buffered, defer: false)

    func applicationDidFinishLaunching(_ notice: Notification) {
        let config = WKWebViewConfiguration()
        config.websiteDataStore = .nonPersistent()
        let browser = WKWebView(frame: .zero, configuration: config)
        browser.navigationDelegate = self
        window.title = "Review desk · Q4"
        window.isReleasedWhenClosed = false
        window.contentView = browser
        window.makeKeyAndOrderFront(nil)
        browser.load(URLRequest(url: source))
        Timer.scheduledTimer(withTimeInterval: 0.05, repeats: true) { _ in
            if FileManager.default.fileExists(atPath: folder.appendingPathComponent("quit").path) {
                NSApp.terminate(nil)
            }
        }
    }

    func webView(_ webView: WKWebView, decidePolicyFor navigationAction: WKNavigationAction,
                 decisionHandler: @escaping (WKNavigationActionPolicy) -> Void) {
        decisionHandler(navigationAction.request.url == source ? .allow : .cancel)
    }

    func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
        let state: [String: Any] = ["pid": getpid(), "ready": window.isVisible && webView.url == source]
        try! JSONSerialization.data(withJSONObject: state)
            .write(to: folder.appendingPathComponent("state.json"), options: .atomic)
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool { true }
}

let app = NSApplication.shared
app.setActivationPolicy(.regular)
let viewer = Viewer()
app.delegate = viewer
app.run()
