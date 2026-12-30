// Wisp for macOS, laid out as Wisp on the desktop: back, forward and
// reload, the address bar, the plugins' toolbar buttons (bookmark this
// page, bookmarks, saved passwords) and the ☰ menu; the bookmarks bar
// under it, then the tabs, then the page. The ☰ menu is desktop Wisp's:
// History, Share page…, Show bookmarks bar; Privacy & security, Plugins
// and More opening beside it; Wisp password…, Clear cookies…, Sync
// account…, Settings…, Quit.

import AppKit
import WebKit

final class Tab {
    let web: PageView
    var observers: [NSKeyValueObservation] = []
    init(web: PageView) { self.web = web }
    var title: String { WebViews.label(title: web.title, url: web.url) }
    var url: URL? { web.url }
}

/// A page, with the plugins' items in its right-click menu.
final class PageView: WKWebView {
    weak var browser: BrowserWindow?

    override func willOpenMenu(_ menu: NSMenu, with event: NSEvent) {
        super.willOpenMenu(menu, with: event)
        browser?.addPluginItems(to: menu, in: self)
    }
}

final class BrowserWindow: NSWindowController, NSWindowDelegate, NSTextFieldDelegate, WKNavigationDelegate, WKUIDelegate, PluginUI {
    private let bar = NSTextField()
    private let menuButton = NSButton(title: "☰", target: nil, action: nil)
    private let pluginButtons = NSStackView()
    private let bookmarksBar = NSStackView()
    private let bookmarksRow = NSView()
    private let tabStrip = DropStack()
    private let notice = NSStackView()
    private let progress = NSProgressIndicator()
    private let stage = NSView()

    private var tabs: [Tab] = []
    private var current: Tab?
    private var ready = false
    private var popover: NSPopover?

    convenience init() {
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 1200, height: 800),
                              styleMask: [.titled, .closable, .miniaturizable, .resizable], backing: .buffered, defer: false)
        window.title = "Wisp"
        window.center()
        window.tabbingMode = .disallowed
        self.init(window: window)
        window.delegate = self
        build()
        PluginHost.shared.ui = self
    }

    private func button(_ symbol: String, _ fallback: String, _ tip: String, _ action: Selector) -> NSButton {
        let b: NSButton
        if let image = NSImage(systemSymbolName: symbol, accessibilityDescription: tip) {
            b = NSButton(image: image, target: self, action: action)
        } else {
            b = NSButton(title: fallback, target: self, action: action)
        }
        b.bezelStyle = .texturedRounded
        b.toolTip = tip
        return b
    }

    private func build() {
        bar.placeholderString = "Search or address"
        bar.delegate = self
        bar.target = self
        bar.action = #selector(goTyped)
        bar.lineBreakMode = .byTruncatingTail
        bar.cell?.isScrollable = true
        bar.setContentHuggingPriority(.defaultLow, for: .horizontal)
        menuButton.target = self
        menuButton.action = #selector(showMenu)
        menuButton.bezelStyle = .texturedRounded
        menuButton.toolTip = "Menu"
        pluginButtons.spacing = 4

        let toolbar = NSStackView(views: [
            button("chevron.left", "‹", "Back (⌘[)", #selector(back)),
            button("chevron.right", "›", "Forward (⌘])", #selector(forward)),
            button("arrow.clockwise", "↻", "Reload (⌘R)", #selector(reload)),
            bar,
            pluginButtons,
            menuButton,
        ])
        toolbar.spacing = 6
        toolbar.edgeInsets = NSEdgeInsets(top: 6, left: 8, bottom: 6, right: 8)

        bookmarksBar.spacing = 2
        bookmarksBar.edgeInsets = NSEdgeInsets(top: 0, left: 8, bottom: 4, right: 8)
        bookmarksBar.translatesAutoresizingMaskIntoConstraints = false
        bookmarksRow.addSubview(bookmarksBar)
        NSLayoutConstraint.activate([
            bookmarksBar.leadingAnchor.constraint(equalTo: bookmarksRow.leadingAnchor),
            bookmarksBar.topAnchor.constraint(equalTo: bookmarksRow.topAnchor),
            bookmarksBar.bottomAnchor.constraint(equalTo: bookmarksRow.bottomAnchor),
            bookmarksBar.trailingAnchor.constraint(lessThanOrEqualTo: bookmarksRow.trailingAnchor),
        ])

        notice.spacing = 8
        notice.edgeInsets = NSEdgeInsets(top: 4, left: 10, bottom: 4, right: 8)
        notice.wantsLayer = true
        notice.layer?.backgroundColor = NSColor.systemYellow.withAlphaComponent(0.18).cgColor
        notice.isHidden = true

        tabStrip.spacing = 2
        tabStrip.edgeInsets = NSEdgeInsets(top: 2, left: 6, bottom: 2, right: 6)
        tabStrip.dropped = { [weak self] url in self?.openTab(url, focus: true) }
        tabStrip.registerForDraggedTypes([.URL, .string])

        progress.style = .bar
        progress.isIndeterminate = false
        progress.minValue = 0
        progress.maxValue = 1
        progress.controlSize = .small
        progress.isHidden = true

        let content = NSStackView(views: [toolbar, bookmarksRow, notice, tabStrip, progress, stage])
        content.orientation = .vertical
        content.spacing = 0
        content.alignment = .leading
        window?.contentView = content
        for v in [toolbar, bookmarksRow, notice, tabStrip, progress, stage] as [NSView] {
            v.translatesAutoresizingMaskIntoConstraints = false
            v.widthAnchor.constraint(equalTo: content.widthAnchor).isActive = true
        }
        progress.heightAnchor.constraint(equalToConstant: 3).isActive = true
        stage.setContentHuggingPriority(.defaultLow, for: .vertical)
        stage.setContentCompressionResistancePriority(.defaultLow, for: .vertical)
    }

    func start() {
        refreshChrome()
        askVault { PluginHost.shared.whenReady { [weak self] in self?.onReady() } }
    }

    private func onReady() {
        guard !ready else { return }
        ready = true
        DispatchQueue.global().async { try? WispCore.shared.syncWarmUp() }
        checkRoute()
        for t in (try? WispCore.shared.loadTabs()) ?? [] {
            if let u = URL(string: t.url) { openTab(u, focus: false) }
        }
        if tabs.isEmpty { newTab() } else { show(tabs[tabs.count - 1]) }
        refreshBookmarks()
    }

    // ---- what's around the page ----

    /// Toolbar buttons, the bookmarks bar, light or dark.
    func refreshChrome() {
        NSApp.appearance = WispCore.bool("dark_ui", false) ? NSAppearance(named: .darkAqua) : nil
        bookmarksRow.isHidden = !WispCore.bool("show_bookmarks_bar", true)
        pluginButtons.arrangedSubviews.forEach { $0.removeFromSuperview() }
        for p in PluginHost.shared.enabled where p.info.toolbar {
            for a in p.info.actions {
                let b = button(Self.symbol(for: a), String(a.label.prefix(1)), a.label, #selector(pluginButton(_:)))
                b.identifier = NSUserInterfaceItemIdentifier(p.id + "\u{1f}" + a.id)
                pluginButtons.addArrangedSubview(b)
            }
        }
    }

    /// The plugin's icon, as the nearest of macOS's own symbols.
    private static func symbol(for a: PluginAction) -> String {
        switch a.id {
        case "toggle": return "star"
        case "list": return a.label.lowercased().contains("password") ? "key" : "book"
        case "pick": return "nosign"
        default: return "puzzlepiece"
        }
    }

    @objc private func pluginButton(_ sender: NSButton) {
        guard let parts = sender.identifier?.rawValue.split(separator: "\u{1f}").map(String.init), parts.count == 2,
              let p = PluginHost.shared.get(parts[0]), let a = p.info.actions.first(where: { $0.id == parts[1] }) else { return }
        runAction(p, a, from: sender)
    }

    func runAction(_ p: Plugin, _ a: PluginAction, from anchor: NSView? = nil) {
        if let page = a.page {
            // Under its toolbar button, as desktop Wisp shows it (?tab= tells
            // the page it's in a pop-up); from a menu, a tab of its own.
            if let anchor = anchor, let u = URL(string: p.pagePrefix + page + "?tab=1") {
                showPopup(u, from: anchor)
            } else if let u = URL(string: p.pagePrefix + page) {
                openTab(u, focus: true)
            }
            return
        }
        PluginHost.shared.emit(p.id, in: current?.web, "action",
                               ["id": a.id, "url": current?.url?.absoluteString ?? NSNull(), "title": current?.web.title ?? NSNull()])
        if p.id == "bookmarks" {
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.8) { [weak self] in self?.refreshBookmarks() }
        }
    }

    private func showPopup(_ url: URL, from anchor: NSView) {
        popover?.close()
        let web = PageView(frame: NSRect(x: 0, y: 0, width: 420, height: 520), configuration: WebViews.configuration())
        web.browser = self
        web.navigationDelegate = self
        web.uiDelegate = self
        web.load(URLRequest(url: url))
        let vc = NSViewController()
        vc.view = web
        let p = NSPopover()
        p.contentViewController = vc
        p.behavior = .transient
        p.contentSize = web.frame.size
        p.show(relativeTo: anchor.bounds, of: anchor, preferredEdge: .maxY)
        popover = p
    }

    /// The bookmarks bar, from the Bookmarks plugin's synced entries.
    func refreshBookmarks() {
        guard PluginHost.shared.get("bookmarks")?.info.enabled == true else {
            bookmarksBar.arrangedSubviews.forEach { $0.removeFromSuperview() }
            return
        }
        DispatchQueue.global().async {
            let json = (try? WispCore.shared.pluginCall(id: "bookmarks", op: "sync.list", args: "{\"prefix\":\"b_\"}", pageUrl: nil, ownPage: true)) ?? nil
            let list = json.flatMap { try? JSONSerialization.jsonObject(with: Data($0.utf8)) as? [[String: Any]] } ?? []
            DispatchQueue.main.async { self.fillBookmarks(list) }
        }
    }

    private func fillBookmarks(_ marks: [[String: Any]]) {
        bookmarksBar.arrangedSubviews.forEach { $0.removeFromSuperview() }
        let shown = marks.compactMap { b -> (String, URL)? in
            guard let s = b["url"] as? String, let u = URL(string: s) else { return nil }
            let name = (b["name"] as? String)?.trimmingCharacters(in: .whitespaces) ?? ""
            return (name.isEmpty ? s : name, u)
        }
        if shown.isEmpty {
            let hint = NSTextField(labelWithString: "Bookmarks you add (⌘D) show up here")
            hint.textColor = .secondaryLabelColor
            hint.font = .systemFont(ofSize: 11)
            bookmarksBar.addArrangedSubview(hint)
        }
        for (name, url) in shown.prefix(40) {
            let b = NSButton(title: String(name.prefix(22)) + (name.count > 22 ? "…" : ""), target: self, action: #selector(openBookmark(_:)))
            b.bezelStyle = .recessed
            b.showsBorderOnlyWhileMouseInside = true
            b.font = .systemFont(ofSize: 11)
            b.toolTip = "\(name)\n\(url.absoluteString)"
            b.identifier = NSUserInterfaceItemIdentifier(url.absoluteString)
            bookmarksBar.addArrangedSubview(b)
        }
    }

    @objc private func openBookmark(_ sender: NSButton) {
        guard let s = sender.identifier?.rawValue, let u = URL(string: s) else { return }
        if NSEvent.modifierFlags.contains(.command) { openTab(u, focus: false) } else { go(u) }
    }

    private func showNotice(_ text: String, _ buttons: [(String, () -> Void)] = []) {
        notice.arrangedSubviews.forEach { $0.removeFromSuperview() }
        let label = NSTextField(wrappingLabelWithString: text)
        label.setContentHuggingPriority(.defaultLow, for: .horizontal)
        notice.addArrangedSubview(label)
        for (title, run) in buttons {
            notice.addArrangedSubview(ClosureButton(title) { [weak self] in self?.notice.isHidden = true; run() })
        }
        notice.addArrangedSubview(ClosureButton("✕") { [weak self] in self?.notice.isHidden = true })
        notice.isHidden = false
    }

    // ---- tabs ----

    private func makeTab(_ config: WKWebViewConfiguration? = nil) -> Tab {
        let web = PageView(frame: .zero, configuration: config ?? WebViews.configuration())
        web.browser = self
        web.navigationDelegate = self
        web.uiDelegate = self
        web.allowsBackForwardNavigationGestures = true
        web.allowsMagnification = true
        let tab = Tab(web: web)
        tab.observers = [
            web.observe(\.estimatedProgress) { [weak self, weak tab] w, _ in
                guard let self = self, tab === self.current else { return }
                self.progress.doubleValue = w.estimatedProgress
                self.progress.isHidden = !w.isLoading
            },
            web.observe(\.isLoading) { [weak self, weak tab] w, _ in
                guard let self = self, tab === self.current else { return }
                self.progress.isHidden = !w.isLoading
            },
            web.observe(\.url) { [weak self, weak tab] w, _ in
                guard let self = self, tab === self.current, self.window?.firstResponder !== self.bar.currentEditor() else { return }
                self.bar.stringValue = Self.display(w.url)
            },
            web.observe(\.title) { [weak self, weak tab] w, _ in
                guard let self = self else { return }
                self.refreshTabs()
                if tab === self.current { self.window?.title = WebViews.label(title: w.title, url: w.url) }
            },
        ]
        return tab
    }

    static func display(_ url: URL?) -> String {
        guard let u = url, u.absoluteString != "about:blank" else { return "" }
        return u.absoluteString
    }

    @objc func newTab() {
        if let home = WispCore.home { openTab(home, focus: true) } else { show(insert(makeTab())) }
    }

    private func insert(_ tab: Tab) -> Tab {
        let at = current.flatMap { c in tabs.firstIndex { $0 === c } }.map { $0 + 1 } ?? tabs.count
        tabs.insert(tab, at: min(at, tabs.count))
        refreshTabs()
        return tab
    }

    func openTab(_ url: URL, focus: Bool) {
        let tab = insert(makeTab())
        tab.web.load(URLRequest(url: url))
        if focus { show(tab) }
    }

    private func show(_ tab: Tab) {
        current?.web.removeFromSuperview()
        current = tab
        let w = tab.web
        w.translatesAutoresizingMaskIntoConstraints = false
        stage.addSubview(w)
        NSLayoutConstraint.activate([
            w.topAnchor.constraint(equalTo: stage.topAnchor),
            w.leadingAnchor.constraint(equalTo: stage.leadingAnchor),
            w.trailingAnchor.constraint(equalTo: stage.trailingAnchor),
            w.bottomAnchor.constraint(equalTo: stage.bottomAnchor),
        ])
        bar.stringValue = Self.display(w.url)
        window?.title = tab.title
        progress.isHidden = !w.isLoading
        refreshTabs()
        window?.makeFirstResponder(w.url == nil && !w.isLoading ? bar : w)
    }

    func close(_ tab: Tab) {
        guard let i = tabs.firstIndex(where: { $0 === tab }) else { return }
        tabs.remove(at: i)
        tab.observers.removeAll()
        tab.web.stopLoading()
        tab.web.removeFromSuperview()
        if current === tab {
            current = nil
            if tabs.isEmpty { newTab() } else { show(tabs[max(0, i - 1)]) }
        }
        refreshTabs()
    }

    @objc func closeTab() {
        if let c = current { close(c) }
    }

    func closeAll() {
        for t in tabs {
            t.observers.removeAll()
            t.web.stopLoading()
            t.web.removeFromSuperview()
        }
        tabs.removeAll()
        current = nil
        refreshTabs()
    }

    @objc func nextTab() { step(1) }
    @objc func previousTab() { step(-1) }

    private func step(_ by: Int) {
        guard let c = current, let i = tabs.firstIndex(where: { $0 === c }), tabs.count > 1 else { return }
        show(tabs[(i + by + tabs.count) % tabs.count])
    }

    private func refreshTabs() {
        tabStrip.arrangedSubviews.forEach { $0.removeFromSuperview() }
        for tab in tabs {
            let title = tab.title
            let b = ClosureButton(String(title.prefix(28)) + (title.count > 28 ? "…" : "")) { [weak self, weak tab] in
                if let tab = tab { self?.show(tab) }
            }
            b.setButtonType(.pushOnPushOff)
            b.bezelStyle = .recessed
            b.state = tab === current ? .on : .off
            b.toolTip = title
            b.font = .systemFont(ofSize: 11)
            let x = ClosureButton("✕") { [weak self, weak tab] in if let tab = tab { self?.close(tab) } }
            x.bezelStyle = .inline
            x.isBordered = false
            x.font = .systemFont(ofSize: 10)
            x.toolTip = "Close tab (⌘W)"
            let pair = NSStackView(views: [b, x])
            pair.spacing = 0
            tabStrip.addArrangedSubview(pair)
        }
        let plus = ClosureButton("+") { [weak self] in self?.newTab() }
        plus.bezelStyle = .inline
        plus.isBordered = false
        plus.toolTip = "New tab (⌘T)"
        tabStrip.addArrangedSubview(plus)
    }

    // ---- loading ----

    @objc func back() { current?.web.goBack() }
    @objc func forward() { current?.web.goForward() }
    @objc func reload() { current?.web.reload() }
    @objc func focusBar() { window?.makeFirstResponder(bar) }

    @objc private func goTyped() {
        let text = bar.stringValue.trimmingCharacters(in: .whitespaces)
        guard !text.isEmpty else { return }
        let resolved = resolveAddress(text: text, searchUrl: WispCore.config()["search_url"] as? String ?? "")
        switch resolved {
        case "wisp:history": showHistory()
        case "wisp:start": if let h = WispCore.home { go(h) }
        default: if let u = WebViews.resolve(text) { go(u) }
        }
        if let w = current?.web { window?.makeFirstResponder(w) }
    }

    func go(_ url: URL) {
        guard let tab = current else { return openTab(url, focus: true) }
        tab.web.load(URLRequest(url: url))
    }

    func webView(_ webView: WKWebView, decidePolicyFor action: WKNavigationAction, preferences: WKWebpagePreferences,
                 decisionHandler: @escaping (WKNavigationActionPolicy, WKWebpagePreferences) -> Void) {
        let level = WebViews.preferences()
        preferences.allowsContentJavaScript = level.allowsContentJavaScript
        if #available(macOS 13.0, *) { preferences.isLockdownModeEnabled = level.isLockdownModeEnabled }
        guard let url = action.request.url else { return decisionHandler(.cancel, preferences) }
        let main = action.targetFrame?.isMainFrame ?? true
        // A file one of Wisp's own pages made (an export of your bookmarks or passwords).
        if #available(macOS 11.3, *), url.scheme == "blob", action.shouldPerformDownload, webView.url?.scheme == PluginHost.scheme {
            return decisionHandler(.download, preferences)
        }
        if url.scheme == PluginHost.scheme || url.scheme == "about" || url.scheme == "blob" || url.scheme == "data" {
            return decisionHandler(.allow, preferences)
        }
        if !WebViews.isWeb(url) {
            decisionHandler(.cancel, preferences)
            if main { askAppLink(url) }
            return
        }
        if WebViews.routeBlocked {
            decisionHandler(.cancel, preferences)
            showNotice("The Tor route needs macOS 14: nothing loads until the route is Direct")
            return
        }
        // ⌘-click: a new tab in the background.
        if main, action.navigationType == .linkActivated, action.modifierFlags.contains(.command) {
            decisionHandler(.cancel, preferences)
            openTab(url, focus: false)
            return
        }
        if main, let better = WebViews.replacement(for: url) {
            decisionHandler(.cancel, preferences)
            webView.load(URLRequest(url: better))
            return
        }
        decisionHandler(.allow, preferences)
    }

    func webView(_ webView: WKWebView, decidePolicyFor response: WKNavigationResponse,
                 decisionHandler: @escaping (WKNavigationResponsePolicy) -> Void) {
        let disposition = (response.response as? HTTPURLResponse)?.value(forHTTPHeaderField: "Content-Disposition") ?? ""
        guard response.isForMainFrame, !response.canShowMIMEType || disposition.lowercased().hasPrefix("attachment") else {
            return decisionHandler(.allow)
        }
        guard #available(macOS 11.3, *) else { return decisionHandler(.cancel) }
        let name = response.response.suggestedFilename ?? "download"
        let size = response.response.expectedContentLength > 0
            ? " (" + ByteCountFormatter.string(fromByteCount: response.response.expectedContentLength, countStyle: .file) + ")" : ""
        let a = NSAlert()
        a.messageText = "Download \(name)\(size)?"
        a.informativeText = "It's saved in your Downloads folder."
        a.addButton(withTitle: "Download")
        a.addButton(withTitle: "Cancel")
        decisionHandler(a.runModal() == .alertFirstButtonReturn ? .download : .cancel)
    }

    @available(macOS 11.3, *)
    func webView(_ webView: WKWebView, navigationResponse: WKNavigationResponse, didBecome download: WKDownload) {
        download.delegate = DownloadDelegate.shared
    }

    @available(macOS 11.3, *)
    func webView(_ webView: WKWebView, navigationAction: WKNavigationAction, didBecome download: WKDownload) {
        download.delegate = DownloadDelegate.shared
    }

    func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
        guard let url = webView.url, WebViews.isWeb(url) else { return }
        let title = webView.title ?? ""
        DispatchQueue.global().async { try? WispCore.shared.recordVisit(url: url.absoluteString, title: title) }
    }

    func webView(_ webView: WKWebView, didFailProvisionalNavigation navigation: WKNavigation!, withError error: Error) {
        let e = error as NSError
        guard e.code != NSURLErrorCancelled, webView === current?.web else { return }
        let tor = AppleSettings.route == .socks ? " Is Tor running at \(AppleSettings.proxy)?" : ""
        showNotice("Couldn't load: \(e.localizedDescription).\(tor)")
    }

    func webViewWebContentProcessDidTerminate(_ webView: WKWebView) { webView.reload() }

    func webView(_ webView: WKWebView, createWebViewWith configuration: WKWebViewConfiguration,
                 for action: WKNavigationAction, windowFeatures: WKWindowFeatures) -> WKWebView? {
        let tab = insert(makeTab(configuration))
        show(tab)
        return tab.web
    }

    func webViewDidClose(_ webView: WKWebView) {
        if let t = tabs.first(where: { $0.web === webView }) { close(t) }
    }

    private func askAppLink(_ url: URL) {
        let a = NSAlert()
        a.messageText = "Open in another app?"
        a.informativeText = String(url.absoluteString.prefix(200))
        a.addButton(withTitle: "Open")
        a.addButton(withTitle: "Cancel")
        if a.runModal() == .alertFirstButtonReturn { NSWorkspace.shared.open(url) }
    }

    func webView(_ webView: WKWebView, runJavaScriptAlertPanelWithMessage message: String, initiatedByFrame frame: WKFrameInfo,
                 completionHandler: @escaping () -> Void) {
        let a = NSAlert()
        a.messageText = frame.request.url?.host ?? "Wisp"
        a.informativeText = message
        a.runModal()
        completionHandler()
    }

    func webView(_ webView: WKWebView, runJavaScriptConfirmPanelWithMessage message: String, initiatedByFrame frame: WKFrameInfo,
                 completionHandler: @escaping (Bool) -> Void) {
        let a = NSAlert()
        a.messageText = frame.request.url?.host ?? "Wisp"
        a.informativeText = message
        a.addButton(withTitle: "OK")
        a.addButton(withTitle: "Cancel")
        completionHandler(a.runModal() == .alertFirstButtonReturn)
    }

    func webView(_ webView: WKWebView, runJavaScriptTextInputPanelWithPrompt prompt: String, defaultText: String?,
                 initiatedByFrame frame: WKFrameInfo, completionHandler: @escaping (String?) -> Void) {
        let a = NSAlert()
        a.messageText = frame.request.url?.host ?? "Wisp"
        a.informativeText = prompt
        let field = NSTextField(frame: NSRect(x: 0, y: 0, width: 300, height: 24))
        field.stringValue = defaultText ?? ""
        a.accessoryView = field
        a.addButton(withTitle: "OK")
        a.addButton(withTitle: "Cancel")
        completionHandler(a.runModal() == .alertFirstButtonReturn ? field.stringValue : nil)
    }

    func webView(_ webView: WKWebView, runOpenPanelWith parameters: WKOpenPanelParameters, initiatedByFrame frame: WKFrameInfo,
                 completionHandler: @escaping ([URL]?) -> Void) {
        let p = NSOpenPanel()
        p.allowsMultipleSelection = parameters.allowsMultipleSelection
        p.canChooseDirectories = parameters.allowsDirectories
        p.begin { completionHandler($0 == .OK ? p.urls : nil) }
    }

    /// The plugins' right-click items (Fill saved login…, Block element…).
    func addPluginItems(to menu: NSMenu, in web: PageView) {
        var added = false
        for p in PluginHost.shared.enabled {
            for m in p.info.contextMenu where !m.contexts.isEmpty {
                if !added { menu.addItem(.separator()); added = true }
                let i = ClosureMenuItem(m.label) { [weak web] in
                    PluginHost.shared.emit(p.id, in: web, "context-menu", ["id": m.id, "pageUrl": web?.url?.absoluteString ?? "",
                                                                         "pageTitle": web?.title ?? ""])
                }
                menu.addItem(i)
            }
        }
    }

    // ---- PluginUI ----

    func currentTab() -> [String: Any] {
        ["url": current?.url?.absoluteString ?? "", "title": current?.web.title ?? ""]
    }

    func notify(_ title: String, _ body: String) {
        showNotice(body.isEmpty ? title : "\(title): \(body)")
    }

    func copy(_ text: String, secret: Bool) {
        let pb = NSPasteboard.general
        pb.clearContents()
        pb.setString(text, forType: .string)
        guard secret else { return }
        // Marked so clipboard managers don't keep it, and cleared after
        // 45 seconds if it's still there.
        pb.setString("", forType: NSPasteboard.PasteboardType("org.nspasteboard.ConcealedType"))
        let count = pb.changeCount
        DispatchQueue.main.asyncAfter(deadline: .now() + 45) {
            if pb.changeCount == count { pb.clearContents() }
        }
    }

    func pluginsChanged() {
        refreshChrome()
        refreshBookmarks()
    }

    // ---- coming and going ----

    func saveTabs() {
        guard ready else { return }
        let saved = tabs.compactMap { t -> SavedTab? in
            guard let u = t.url, WebViews.isWeb(u) else { return nil }
            return SavedTab(url: u.absoluteString, title: t.web.title ?? "")
        }
        try? WispCore.shared.saveTabs(tabs: saved)
    }

    /// Locked again (five minutes away): tabs close; unlocking brings them back.
    func relock() {
        saveTabs()
        closeAll()
        newTab()
        unlockVault { [weak self] in
            guard let self = self, (try? WispCore.shared.vaultStatus().unlocked) == true else { return }
            let saved = (try? WispCore.shared.loadTabs()) ?? []
            guard !saved.isEmpty else { return }
            self.closeAll()
            for t in saved { if let u = URL(string: t.url) { self.openTab(u, focus: false) } }
            if let last = self.tabs.last { self.show(last) } else { self.newTab() }
        }
    }

    // ---- the ☰ menu, as desktop Wisp's ----

    @objc private func showMenu() {
        let menu = NSMenu()
        menu.autoenablesItems = false
        let mode = NSMenuItem(title: Self.modeText(), action: nil, keyEquivalent: "")
        mode.isEnabled = false
        menu.addItem(mode)
        menu.addItem(.separator())
        menu.addItem(ClosureMenuItem("History") { [weak self] in self?.showHistory() })
        if let u = current?.url, WebViews.isWeb(u) {
            menu.addItem(ClosureMenuItem("Share page…") { [weak self] in
                guard let self = self else { return }
                NSSharingServicePicker(items: [u]).show(relativeTo: self.menuButton.bounds, of: self.menuButton, preferredEdge: .minY)
            })
        }
        menu.addItem(toggle("Show bookmarks bar", "show_bookmarks_bar", true) { [weak self] _ in self?.refreshChrome() })
        menu.addItem(.separator())

        let privacy = NSMenu()
        privacy.addItem(toggle("Remember history", "save_history", false) { on in if !on { try? WispCore.shared.clearHistory() } })
        privacy.addItem(toggle("Reopen tabs on start", "restore_tabs", false))
        privacy.addItem(.separator())
        let levels = NSMenu()
        for level in Level.allCases {
            let i = ClosureMenuItem(level.name) { [weak self] in
                AppleSettings.level = level
                self?.showNotice("\(level.name): pages use it as they load or reload")
            }
            i.state = level == AppleSettings.level ? .on : .off
            i.toolTip = level.detail
            levels.addItem(i)
        }
        privacy.addItem(sub("Security level", levels))
        let routes = NSMenu()
        for route in Route.allCases {
            let i = ClosureMenuItem(route == .socks ? "Tor (SOCKS proxy)…" : route.name) { [weak self] in
                if route == .socks { self?.askProxy() } else { self?.switchRoute(.direct) }
            }
            i.state = route == AppleSettings.route ? .on : .off
            routes.addItem(i)
        }
        privacy.addItem(sub("Route", routes))
        privacy.addItem(.separator())
        privacy.addItem(ClosureMenuItem("Duress password…") { [weak self] in self?.askDuress() })
        privacy.addItem(ClosureMenuItem("Wipe everything…") { [weak self] in self?.askWipe() })

        let plugins = NSMenu()
        for p in PluginHost.shared.plugins {
            let i = ClosureMenuItem(p.name) { PluginHost.shared.setEnabled(p.id, !p.info.enabled) }
            i.state = p.info.enabled ? .on : .off
            i.toolTip = p.description
            plugins.addItem(i)
        }

        let more = NSMenu()
        for p in PluginHost.shared.enabled where !p.info.toolbar {
            for a in p.info.actions { more.addItem(ClosureMenuItem(a.label) { [weak self] in self?.runAction(p, a) }) }
        }
        if more.numberOfItems > 0 { more.addItem(.separator()) }
        more.addItem(toggle("Dark browser (pages unchanged)", "dark_ui", false) { [weak self] _ in self?.refreshChrome() })
        more.addItem(ClosureMenuItem(Downloads.running > 0 ? "Downloads (\(Downloads.running))" : "Downloads") {
            NSWorkspace.shared.open(Downloads.folder)
        })

        menu.addItem(sub("Privacy & security", privacy))
        menu.addItem(sub("Plugins", plugins))
        menu.addItem(sub("More", more))
        menu.addItem(.separator())
        menu.addItem(ClosureMenuItem("Wisp password…") { [weak self] in self?.changePassword() })
        menu.addItem(ClosureMenuItem("Clear cookies, site data and history") { WebViews.clearEverything {} })
        menu.addItem(.separator())
        menu.addItem(ClosureMenuItem("Sync account…") { [weak self] in self?.showSync() })
        menu.addItem(ClosureMenuItem("Settings…") { [weak self] in self?.showSettings() })
        menu.addItem(.separator())
        menu.addItem(NSMenuItem(title: "Quit Wisp", action: #selector(NSApplication.terminate(_:)), keyEquivalent: ""))
        menu.popUp(positioning: nil, at: NSPoint(x: 0, y: menuButton.bounds.height + 4), in: menuButton)
    }

    static func modeText() -> String {
        if WispCore.bool("persistent_profile", false) { return "Persistent profile: cookies and site data are kept" }
        var kept: [String] = []
        if WispCore.bool("save_history", false) { kept.append("history") }
        if WispCore.bool("restore_tabs", false) { kept.append("tabs") }
        return kept.isEmpty ? "Private session: nothing from browsing is written to disk"
            : "Private session; \(kept.joined(separator: " and ")) kept, encrypted"
    }

    private func sub(_ title: String, _ menu: NSMenu) -> NSMenuItem {
        let i = NSMenuItem(title: title, action: nil, keyEquivalent: "")
        i.submenu = menu
        return i
    }

    private func toggle(_ title: String, _ key: String, _ fallback: Bool, _ after: ((Bool) -> Void)? = nil) -> NSMenuItem {
        let on = WispCore.bool(key, fallback)
        let i = ClosureMenuItem(title) {
            WispCore.set([key: !on])
            after?(!on)
        }
        i.state = on ? .on : .off
        return i
    }

    func showHistory() {
        let menu = NSMenu()
        let visits = (try? WispCore.shared.history()) ?? []
        if visits.isEmpty {
            let i = NSMenuItem(title: WispCore.bool("save_history", false) ? "No history yet" : "History is off: turn on ☰ → Privacy & security → Remember history",
                               action: nil, keyEquivalent: "")
            i.isEnabled = false
            menu.addItem(i)
        }
        for v in visits.prefix(40) {
            let title = v.title.isEmpty ? v.url : v.title
            let i = ClosureMenuItem(String(title.prefix(70))) { [weak self] in if let u = URL(string: v.url) { self?.openTab(u, focus: true) } }
            i.toolTip = v.url
            menu.addItem(i)
        }
        if !visits.isEmpty {
            menu.addItem(.separator())
            menu.addItem(ClosureMenuItem("Clear history") { try? WispCore.shared.clearHistory() })
        }
        menu.popUp(positioning: nil, at: NSPoint(x: 0, y: menuButton.bounds.height + 4), in: menuButton)
    }

    // ---- dialogs ----

    private func alert(_ title: String, _ text: String = "", _ buttons: [String], fields: [(String, Bool, String)] = []) -> (Int, [String]) {
        let a = NSAlert()
        a.messageText = title
        a.informativeText = text
        buttons.forEach { a.addButton(withTitle: $0) }
        var inputs: [NSTextField] = []
        if !fields.isEmpty {
            let stack = NSStackView()
            stack.orientation = .vertical
            stack.alignment = .leading
            for (placeholder, secret, value) in fields {
                let f: NSTextField = secret ? NSSecureTextField() : NSTextField()
                f.placeholderString = placeholder
                f.stringValue = value
                f.translatesAutoresizingMaskIntoConstraints = false
                f.widthAnchor.constraint(equalToConstant: 280).isActive = true
                stack.addArrangedSubview(f)
                inputs.append(f)
            }
            stack.frame = NSRect(x: 0, y: 0, width: 280, height: CGFloat(fields.count) * 30)
            a.accessoryView = stack
            a.window.initialFirstResponder = inputs.first
        }
        let r = a.runModal().rawValue - NSApplication.ModalResponse.alertFirstButtonReturn.rawValue
        return (r, inputs.map { $0.stringValue })
    }

    private func say(_ text: String) {
        _ = alert(text, "", ["OK"])
    }

    private func work(_ what: String, _ job: @escaping () throws -> Void, _ done: @escaping (String?) -> Void) {
        window?.title = what
        WispCore.background(job) { [weak self] why in
            self?.window?.title = self?.current?.title ?? "Wisp"
            done(why)
        }
    }

    private func askVault(_ then: @escaping () -> Void) {
        guard let status = try? WispCore.shared.vaultStatus() else { return then() }
        if status.downgraded {
            let (r, _) = alert("Your Wisp password is gone", "Wisp's vault had a password and now has none, but Wisp didn't remove it: something else replaced the file. Use it without a password only if you did that yourself.", ["Not now", "Use it anyway"])
            if r == 1 { try? WispCore.shared.vaultAcceptDowngrade() }
            then()
        } else if !status.exists {
            setupVault(then)
        } else if !status.unlocked {
            unlockVault(then)
        } else {
            then()
        }
    }

    /// The first vault, or one in place of a damaged one (which is kept
    /// under another name).
    private static func newVault(_ password: String?) throws {
        if try WispCore.shared.vaultStatus().damaged {
            try WispCore.shared.vaultStartOver(password: password)
        } else {
            try WispCore.shared.vaultCreate(password: password)
        }
    }

    /// The vault's file can't be read: nothing is replaced unless you say so.
    private func damagedVault(_ then: @escaping () -> Void) {
        let (r, _) = alert("Wisp's vault is damaged", "The file that holds the key to what Wisp keeps can't be read. Your saved logins, bookmarks, history and tabs are still on this Mac, but can't be opened without it, and nothing has been changed.\n\nStarting over sets up a new, empty vault; what's there now is kept under other names. Logins and bookmarks you sync come back once you connect your sync account again.", ["Not now", "Start over"])
        if r == 1 { setupVault(then) } else { then() }
    }

    private func setupVault(_ then: @escaping () -> Void) {
        let (r, f) = alert("Choose a Wisp password", "It locks your saved logins, bookmarks, history and tabs on this Mac. Without one they're still kept, sealed with a key stored beside them.",
                           ["Use password", "No password"], fields: [("Password", true, ""), ("Password again", true, "")])
        if r == 1 {
            return work("Setting up…", { try Self.newVault(nil) }) { _ in then() }
        }
        guard !f[0].isEmpty, f[0] == f[1] else {
            say(f[0].isEmpty ? "Type a password, or choose No password" : "The passwords differ")
            return setupVault(then)
        }
        work("Setting up…", { try Self.newVault(f[0]) }) { [weak self] why in
            if let why = why { self?.say(why) }
            then()
        }
    }

    private func unlockVault(_ then: @escaping () -> Void) {
        if (try? WispCore.shared.vaultStatus().damaged) == true { return damagedVault(then) }
        let (r, f) = alert("Unlock Wisp", "", ["Unlock", "Not now"], fields: [("Wisp password", true, "")])
        guard r == 0 else { return then() }
        let typed = f[0]
        work("Unlocking…", {
            // The duress password: everything goes, and Wisp closes.
            if Duress.isSet && Duress.matches(typed) { Duress.wipe() }
            try WispCore.shared.vaultUnlock(password: typed)
        }) { [weak self] why in
            if let why = why {
                self?.say(why)
                self?.unlockVault(then)
            } else {
                then()
            }
        }
    }

    private func changePassword() {
        guard let status = try? WispCore.shared.vaultStatus() else { return }
        if !status.unlocked { return unlockVault {} }
        var buttons = ["Change", "Cancel"]
        if status.hasPassword { buttons.append("Remove password") }
        let (r, f) = alert("Wisp password", "", buttons, fields: [("New password", true, ""), ("New password again", true, "")])
        if r == 2 {
            return work("Changing…", { try WispCore.shared.vaultSetPassword(password: nil) }) { [weak self] in self?.say($0 ?? "Password removed") }
        }
        guard r == 0 else { return }
        guard !f[0].isEmpty, f[0] == f[1] else { return say(f[0].isEmpty ? "Type a password" : "The passwords differ") }
        work("Changing…", { try WispCore.shared.vaultSetPassword(password: f[0]) }) { [weak self] in self?.say($0 ?? "Password changed") }
    }

    private func askDuress() {
        guard let status = try? WispCore.shared.vaultStatus() else { return }
        guard status.hasPassword else {
            return say("Choose a Wisp password first: Wisp asks for it, and the duress password goes in its place")
        }
        if !status.unlocked { return unlockVault {} }
        var buttons = [Duress.isSet ? "Change" : "Set", "Cancel"]
        if Duress.isSet { buttons.append("Remove") }
        let (r, f) = alert("Duress password", "Typed where Wisp asks for its password, it wipes everything Wisp keeps on this Mac at once (logins, bookmarks, history, tabs, cookies, settings) and closes Wisp, which then starts as new. Your Downloads folder isn't touched. What's on your sync service stays there.",
                           buttons, fields: [("Duress password", true, ""), ("Duress password again", true, "")])
        if r == 2 {
            Duress.set(nil)
            return say("Duress password removed")
        }
        guard r == 0 else { return }
        guard !f[0].isEmpty, f[0] == f[1] else { return say(f[0].isEmpty ? "Type a password" : "The passwords differ") }
        var same = false
        let pw = f[0]
        work("Setting it…", {
            // Never the Wisp password itself, or unlocking would wipe.
            same = (try? WispCore.shared.vaultUnlock(password: pw)) != nil
            if !same { Duress.set(pw) }
        }) { [weak self] _ in self?.say(same ? "That's your Wisp password: choose another" : "Duress password set") }
    }

    private func askWipe() {
        let (r, _) = alert("Wipe everything?", "Every tab, your history, the vault with your saved passwords, bookmarks and sync login, cookies, site data and settings are deleted from this Mac, and Wisp closes. This can't be undone. Your Downloads folder isn't touched. What's on your sync service stays there.", ["Cancel", "Wipe"])
        if r == 1 { Duress.wipe() }
    }

    private func askProxy() {
        guard Proxy.supported else { return say("The Tor route needs macOS 14.") }
        let (r, f) = alert("Tor's SOCKS proxy", "Pages go only through it, never around it. Tor Browser's is 127.0.0.1:9150; Tor's own (brew install tor) is 127.0.0.1:9050. Tabs close and site data is cleared when the route changes.",
                           ["Use", "Cancel"], fields: [("host:port", false, AppleSettings.proxy)])
        guard r == 0 else { return }
        let text = f[0].trimmingCharacters(in: .whitespaces)
        let parts = text.split(separator: ":")
        guard parts.count == 2, UInt16(parts[1]) != nil, !parts[0].isEmpty else { return say("Type it as host:port, like 127.0.0.1:9050") }
        AppleSettings.proxy = text
        switchRoute(.socks)
    }

    private func switchRoute(_ route: Route) {
        AppleSettings.route = route
        Proxy.apply(to: WebViews.store)
        closeAll()
        WebViews.clearSiteData { [weak self] in
            self?.newTab()
            self?.checkRoute()
        }
    }

    private func checkRoute() {
        guard AppleSettings.route == .socks else { return notice.isHidden = true }
        Proxy.check { [weak self] up in
            if up { self?.notice.isHidden = true } else {
                self?.showNotice("Nothing answers at \(AppleSettings.proxy): pages won't load until Tor is running there",
                                 [("Try again", { [weak self] in self?.checkRoute() })])
            }
        }
    }

    private func showSync(status: String? = nil) {
        guard (try? WispCore.shared.vaultStatus().unlocked) == true else {
            return unlockVault { [weak self] in
                if (try? WispCore.shared.vaultStatus().unlocked) == true { self?.showSync() }
            }
        }
        let account = try? WispCore.shared.syncAccount()
        let text = status ?? (account != nil ? "Connected." :
            "Not set up: bookmarks and passwords stay on this Mac, and no sync service is contacted. \"Create new\" makes an account on the service above; \"Use this account\" connects to yours. Either sends what's kept here, encrypted.")
        let (r, f) = alert("Sync account", text, ["Use this account", "Create new", "Close"],
                           fields: [("Service", false, account?.service ?? defaultSyncService()), ("Sync ID", false, account?.id ?? ""),
                                    ("Password", true, account?.password ?? "")])
        switch r {
        case 0:
            guard !f[1].isEmpty, !f[2].isEmpty else { return showSync(status: "Enter a sync ID and password.") }
            work("Checking…", { try WispCore.shared.syncUseAccount(service: f[0], id: f[1], password: f[2]) }) { [weak self] why in
                self?.showSync(status: why.map { "Couldn't use this account: \($0)" } ?? "Connected. Bookmarks and passwords now sync with this account.")
                self?.refreshBookmarks()
            }
        case 1:
            work("Creating account…", { _ = try WispCore.shared.syncCreateAccount(service: f[0]) }) { [weak self] why in
                self?.showSync(status: why.map { "Couldn't create an account: \($0)" } ?? "Created and connected. Use this sync ID and password on your other devices.")
            }
        default:
            break
        }
    }

    private func showSettings() {
        let a = NSAlert()
        a.messageText = "Settings"
        a.informativeText = "Cross-site cookies and trackers are always blocked (WebKit's Intelligent Tracking Prevention). Keep cookies and site data takes effect when Wisp next starts."
        let stack = NSStackView()
        stack.orientation = .vertical
        stack.alignment = .leading
        var boxes: [(Setting, NSButton)] = []
        for s in Setting.all {
            let b = NSButton(checkboxWithTitle: s.label, target: nil, action: nil)
            b.state = WispCore.bool(s.key, s.fallback) ? .on : .off
            stack.addArrangedSubview(b)
            boxes.append((s, b))
        }
        stack.frame = NSRect(x: 0, y: 0, width: 300, height: CGFloat(boxes.count) * 22)
        a.accessoryView = stack
        a.addButton(withTitle: "Save")
        a.addButton(withTitle: "Cancel")
        guard a.runModal() == .alertFirstButtonReturn else { return }
        var changes: [String: Any] = [:]
        for (s, b) in boxes where (b.state == .on) != WispCore.bool(s.key, s.fallback) {
            changes[s.key] = b.state == .on
        }
        guard !changes.isEmpty else { return }
        if let why = WispCore.set(changes) { say(why) }
        if changes["save_history"] as? Bool == false { try? WispCore.shared.clearHistory() }
    }

    // ---- the window ----

    func windowDidBecomeKey(_ notification: Notification) { refreshBookmarks() }
}

/// A button that runs a closure.
final class ClosureButton: NSButton {
    private var run: () -> Void = {}

    convenience init(_ title: String, _ run: @escaping () -> Void) {
        self.init(title: title, target: nil, action: nil)
        self.run = run
        target = self
        action = #selector(fire)
        bezelStyle = .rounded
    }

    @objc private func fire() { run() }
}

/// A menu item that runs a closure.
final class ClosureMenuItem: NSMenuItem {
    private var run: () -> Void = {}

    convenience init(_ title: String, _ run: @escaping () -> Void) {
        self.init(title: title, action: #selector(fire), keyEquivalent: "")
        self.run = run
        target = self
    }

    @objc private func fire() { run() }
}

/// The tab strip: links and addresses dropped on it open in a new tab.
final class DropStack: NSStackView {
    var dropped: ((URL) -> Void)?

    override func draggingEntered(_ sender: NSDraggingInfo) -> NSDragOperation { url(sender) != nil ? .copy : [] }

    override func performDragOperation(_ sender: NSDraggingInfo) -> Bool {
        guard let u = url(sender) else { return false }
        dropped?(u)
        return true
    }

    private func url(_ info: NSDraggingInfo) -> URL? {
        let pb = info.draggingPasteboard
        if let u = (pb.readObjects(forClasses: [NSURL.self]) as? [URL])?.first, WebViews.isWeb(u) { return u }
        if let s = pb.string(forType: .string), let u = WebViews.resolve(s.trimmingCharacters(in: .whitespacesAndNewlines)) { return u }
        return nil
    }
}

final class AppDelegate: NSObject, NSApplicationDelegate {
    private var browser: BrowserWindow?
    private var hiddenAt: Date?

    func applicationDidFinishLaunching(_ notification: Notification) {
        _ = WispCore.shared
        PluginHost.shared.start()
        NSApp.mainMenu = mainMenu()
        let w = BrowserWindow()
        browser = w
        w.showWindow(nil)
        NSApp.activate(ignoringOtherApps: true)
        w.start()
    }

    func applicationDidResignActive(_ notification: Notification) {
        hiddenAt = Date()
        browser?.saveTabs()
        DispatchQueue.global().async { try? WispCore.shared.saveNow() }
    }

    func applicationDidBecomeActive(_ notification: Notification) {
        let away = hiddenAt.map { Date().timeIntervalSince($0) } ?? 0
        hiddenAt = nil
        // A Wisp password locks again after five minutes away.
        if away > 5 * 60, (try? WispCore.shared.vaultLock()) == true { browser?.relock() }
    }

    func applicationWillTerminate(_ notification: Notification) {
        browser?.saveTabs()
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
        func item(_ title: String, _ action: Selector, _ key: String, _ mods: NSEvent.ModifierFlags = .command) -> NSMenuItem {
            let i = NSMenuItem(title: title, action: action, keyEquivalent: key)
            i.keyEquivalentModifierMask = mods
            return i
        }
        menu("Wisp", [
            item("Hide Wisp", #selector(NSApplication.hide(_:)), "h"),
            .separator(),
            item("Quit Wisp", #selector(NSApplication.terminate(_:)), "q"),
        ])
        menu("File", [
            item("New Tab", #selector(BrowserWindow.newTab), "t"),
            item("Close Tab", #selector(BrowserWindow.closeTab), "w"),
            item("Open Location", #selector(BrowserWindow.focusBar), "l"),
        ])
        menu("Edit", [
            item("Undo", Selector(("undo:")), "z"),
            item("Redo", Selector(("redo:")), "z", [.command, .shift]),
            .separator(),
            item("Cut", #selector(NSText.cut(_:)), "x"),
            item("Copy", #selector(NSText.copy(_:)), "c"),
            item("Paste", #selector(NSText.paste(_:)), "v"),
            item("Select All", #selector(NSText.selectAll(_:)), "a"),
        ])
        menu("View", [
            item("Back", #selector(BrowserWindow.back), "["),
            item("Forward", #selector(BrowserWindow.forward), "]"),
            item("Reload", #selector(BrowserWindow.reload), "r"),
            .separator(),
            item("Next Tab", #selector(BrowserWindow.nextTab), "\t", .control),
            item("Previous Tab", #selector(BrowserWindow.previousTab), "\t", [.control, .shift]),
            item("History", #selector(BrowserWindow.historyKey), "y"),
        ])
        menu("Bookmarks", [
            item("Bookmark This Page", #selector(BrowserWindow.bookmarkKey), "d"),
            item("Bookmarks", #selector(BrowserWindow.bookmarksKey), "o", [.command, .shift]),
        ])
        return bar
    }
}

extension BrowserWindow {
    @objc func historyKey() { showHistory() }

    @objc func bookmarkKey() { pluginKey("bookmarks", "toggle") }
    @objc func bookmarksKey() { pluginKey("bookmarks", "list") }

    private func pluginKey(_ id: String, _ action: String) {
        guard let p = PluginHost.shared.get(id), p.info.enabled, let a = p.info.actions.first(where: { $0.id == action }) else { return }
        runAction(p, a)
    }
}

let app = NSApplication.shared
let delegate = AppDelegate()
app.delegate = delegate
app.setActivationPolicy(.regular)
app.run()
