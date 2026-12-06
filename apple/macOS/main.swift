// Wisp for macOS: laid out as Wisp on the desktop (Linux): back, forward and
// reload, the address bar, and the ☰ menu, short, with Privacy & security,
// Plugins and More opening beside it.

import AppKit
import WebKit

final class BrowserWindow: NSWindowController, NSTextFieldDelegate, WKNavigationDelegate, NSMenuDelegate {
    private let web = WKWebView(frame: .zero, configuration: WebViews.configuration())
    private let bar = NSTextField()
    private let menuButton = NSButton(title: "☰", target: nil, action: nil)

    convenience init() {
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 1200, height: 800),
                              styleMask: [.titled, .closable, .miniaturizable, .resizable], backing: .buffered, defer: false)
        window.title = "Wisp"
        window.center()
        self.init(window: window)
        build()
    }

    private func button(_ symbol: String, _ fallback: String, _ tip: String, _ action: Selector) -> NSButton {
        let b: NSButton
        if #available(macOS 11.0, *), let image = NSImage(systemSymbolName: symbol, accessibilityDescription: tip) {
            b = NSButton(image: image, target: self, action: action)
        } else {
            b = NSButton(title: fallback, target: self, action: action)
        }
        b.bezelStyle = .texturedRounded
        b.toolTip = tip
        return b
    }

    private func build() {
        web.navigationDelegate = self
        web.allowsBackForwardNavigationGestures = true
        bar.placeholderString = "Search or enter address"
        bar.delegate = self
        bar.target = self
        bar.action = #selector(go)
        menuButton.target = self
        menuButton.action = #selector(showMenu)
        menuButton.bezelStyle = .texturedRounded
        menuButton.toolTip = "Menu"

        let toolbar = NSStackView(views: [
            button("chevron.left", "‹", "Back (⌘[)", #selector(back)),
            button("chevron.right", "›", "Forward (⌘])", #selector(forward)),
            button("arrow.clockwise", "↻", "Reload (⌘R)", #selector(reload)),
            bar,
            menuButton,
        ])
        toolbar.spacing = 6
        toolbar.edgeInsets = NSEdgeInsets(top: 6, left: 8, bottom: 6, right: 8)
        let content = NSStackView(views: [toolbar, web])
        content.orientation = .vertical
        content.spacing = 0
        content.setHuggingPriority(.defaultLow, for: .horizontal)
        window?.contentView = content
        web.translatesAutoresizingMaskIntoConstraints = false
        NSLayoutConstraint.activate([
            toolbar.widthAnchor.constraint(equalTo: content.widthAnchor),
            web.widthAnchor.constraint(equalTo: content.widthAnchor),
        ])

        let home = WispCore.config()["homepage"] as? String ?? ""
        if let url = URL(string: home), url.scheme == "https" {
            web.load(URLRequest(url: url))
        }
    }

    @objc func back() { web.goBack() }
    @objc func forward() { web.goForward() }
    @objc func reload() { web.reload() }
    @objc func focusBar() { window?.makeFirstResponder(bar) }

    @objc private func go() {
        let text = bar.stringValue.trimmingCharacters(in: .whitespaces)
        if !text.isEmpty, let url = WebViews.resolve(text) {
            web.load(URLRequest(url: url))
            window?.makeFirstResponder(web)
        }
    }

    func webView(_ webView: WKWebView, decidePolicyFor action: WKNavigationAction, decisionHandler: @escaping (WKNavigationActionPolicy) -> Void) {
        if action.targetFrame?.isMainFrame == true, let url = action.request.url?.absoluteString {
            let clean = WebViews.cleaned(url)
            if clean != url, let u = URL(string: clean) {
                decisionHandler(.cancel)
                webView.load(URLRequest(url: u))
                return
            }
        }
        decisionHandler(.allow)
    }

    func webView(_ webView: WKWebView, didCommit navigation: WKNavigation!) {
        bar.stringValue = webView.url?.absoluteString ?? ""
    }

    func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
        window?.title = webView.title?.isEmpty == false ? webView.title! : "Wisp"
        guard let url = webView.url?.absoluteString, url.hasPrefix("http") else { return }
        try? WispCore.shared.recordVisit(url: url, title: webView.title ?? "")
    }

    // ---- the ☰ menu ----

    @objc private func showMenu() {
        let menu = NSMenu()
        menu.addItem(item("History", #selector(showHistory)))
        menu.addItem(toggle("Show bookmarks bar", "show_bookmarks_bar", true))
        menu.addItem(.separator())
        let privacy = NSMenu(title: "Privacy & security")
        privacy.addItem(toggle("Remember history", "save_history", false))
        privacy.addItem(toggle("Reopen tabs on start", "restore_tabs", false))
        let more = NSMenu(title: "More")
        more.addItem(toggle("Dark browser (pages unchanged)", "dark_ui", false))
        for (title, sub) in [("Privacy & security", privacy), ("More", more)] {
            let i = NSMenuItem(title: title, action: nil, keyEquivalent: "")
            i.submenu = sub
            menu.addItem(i)
        }
        menu.addItem(.separator())
        menu.addItem(item("Clear cookies, site data and history", #selector(clearData)))
        menu.addItem(.separator())
        menu.addItem(NSMenuItem(title: "Quit Wisp", action: #selector(NSApplication.terminate(_:)), keyEquivalent: "q"))
        menu.popUp(positioning: nil, at: NSPoint(x: 0, y: menuButton.bounds.height + 4), in: menuButton)
    }

    private func item(_ title: String, _ action: Selector) -> NSMenuItem {
        let i = NSMenuItem(title: title, action: action, keyEquivalent: "")
        i.target = self
        return i
    }

    private func toggle(_ title: String, _ key: String, _ fallback: Bool) -> NSMenuItem {
        let i = item(title, #selector(flip(_:)))
        i.representedObject = key
        i.state = WispCore.bool(key, fallback) ? .on : .off
        return i
    }

    @objc private func flip(_ sender: NSMenuItem) {
        guard let key = sender.representedObject as? String else { return }
        let on = sender.state != .on
        WispCore.set([key: on])
        if key == "save_history" && !on { try? WispCore.shared.clearHistory() }
    }

    @objc private func clearData() {
        WebViews.clearEverything {}
    }

    @objc private func showHistory() {
        let menu = NSMenu()
        let visits = (try? WispCore.shared.history()) ?? []
        if visits.isEmpty {
            menu.addItem(NSMenuItem(title: "Nothing kept", action: nil, keyEquivalent: ""))
        }
        for v in visits.prefix(30) {
            let i = item(v.title.isEmpty ? v.url : v.title, #selector(openHistory(_:)))
            i.representedObject = v.url
            menu.addItem(i)
        }
        menu.popUp(positioning: nil, at: NSPoint(x: 0, y: menuButton.bounds.height + 4), in: menuButton)
    }

    @objc private func openHistory(_ sender: NSMenuItem) {
        if let s = sender.representedObject as? String, let u = URL(string: s) { web.load(URLRequest(url: u)) }
    }
}

final class AppDelegate: NSObject, NSApplicationDelegate {
    private var windows: [BrowserWindow] = []

    func applicationDidFinishLaunching(_ notification: Notification) {
        _ = WispCore.shared
        NSApp.mainMenu = mainMenu()
        let w = BrowserWindow()
        windows.append(w)
        w.showWindow(nil)
        NSApp.activate(ignoringOtherApps: true)
    }

    func applicationWillTerminate(_ notification: Notification) {
        try? WispCore.shared.saveNow()
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool { true }

    /// The menu bar: macOS's own (Quit, and Edit, which the address bar's
    /// ⌘C and ⌘V need), and the browser's keys.
    private func mainMenu() -> NSMenu {
        let bar = NSMenu()
        func menu(_ title: String, _ items: [NSMenuItem]) {
            let m = NSMenu(title: title)
            items.forEach(m.addItem)
            let top = NSMenuItem(title: title, action: nil, keyEquivalent: "")
            top.submenu = m
            bar.addItem(top)
        }
        func item(_ title: String, _ action: Selector, _ key: String) -> NSMenuItem {
            NSMenuItem(title: title, action: action, keyEquivalent: key)
        }
        menu("Wisp", [item("Quit Wisp", #selector(NSApplication.terminate(_:)), "q")])
        menu("Edit", [
            item("Undo", Selector(("undo:")), "z"),
            item("Cut", #selector(NSText.cut(_:)), "x"),
            item("Copy", #selector(NSText.copy(_:)), "c"),
            item("Paste", #selector(NSText.paste(_:)), "v"),
            item("Select All", #selector(NSText.selectAll(_:)), "a"),
        ])
        menu("View", [
            item("Back", #selector(BrowserWindow.back), "["),
            item("Forward", #selector(BrowserWindow.forward), "]"),
            item("Reload", #selector(BrowserWindow.reload), "r"),
            item("Open Location", #selector(BrowserWindow.focusBar), "l"),
        ])
        return bar
    }
}

let app = NSApplication.shared
let delegate = AppDelegate()
app.delegate = delegate
app.setActivationPolicy(.regular)
app.run()
