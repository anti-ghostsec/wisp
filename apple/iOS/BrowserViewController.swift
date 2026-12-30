// Wisp for iOS: the browser screen, laid out as Wisp for Android's: the
// address bar on top with the tab count and the ☰ menu, the page under it.
// The menu is Android's: Forward, Reload, New tab, the plugins' Bookmarks
// and Passwords, Downloads and History; then Privacy & security and More,
// opening beside it.

import UIKit
import WebKit

final class Tab {
    let web: WKWebView
    var observers: [NSKeyValueObservation] = []
    init(web: WKWebView) { self.web = web }
    var title: String { WebViews.label(title: web.title, url: web.url) }
    var url: URL? { web.url }
}

/// Wisp's own colours, light or dark, as on Android.
enum Palette {
    private static func pick(_ light: UIColor, _ dark: UIColor) -> UIColor {
        UIColor { $0.userInterfaceStyle == .dark ? dark : light }
    }
    static let background = pick(.white, UIColor(red: 0x12 / 255, green: 0x12 / 255, blue: 0x14 / 255, alpha: 1))
    static let bar = pick(UIColor(white: 0xc0 / 255, alpha: 1), UIColor(red: 0x2a / 255, green: 0x2a / 255, blue: 0x2f / 255, alpha: 1))
    static let field = pick(.white, UIColor(red: 0x1c / 255, green: 0x1c / 255, blue: 0x20 / 255, alpha: 1))
    static let text = pick(.black, UIColor(red: 0xec / 255, green: 0xec / 255, blue: 0xee / 255, alpha: 1))
    static let notice = pick(UIColor(red: 1, green: 1, blue: 0xe1 / 255, alpha: 1), UIColor(red: 0x3b / 255, green: 0x35 / 255, blue: 0x20 / 255, alpha: 1))
}

final class BrowserViewController: UIViewController, UITextFieldDelegate, WKNavigationDelegate, WKUIDelegate, PluginUI {
    private let bar = UITextField()
    private let tabsButton = UIButton(type: .system)
    private let menuButton = UIButton(type: .system)
    private let progress = UIProgressView(progressViewStyle: .bar)
    private let notice = UIStackView()
    private let noticeText = UILabel()
    private let stage = UIView()
    private let top = UIView()

    private var tabs: [Tab] = []
    private var current: Tab?
    private var ready = false
    private var hiddenAt: Date?
    private var cover: UIView?
    private static let relockAfter: TimeInterval = 5 * 60

    override func viewDidLoad() {
        super.viewDidLoad()
        buildUi()
        PluginHost.shared.ui = self
        PluginHost.shared.start()
        repaint()
        let nc = NotificationCenter.default
        nc.addObserver(self, selector: #selector(willResign), name: UIApplication.willResignActiveNotification, object: nil)
        nc.addObserver(self, selector: #selector(didBecomeActive), name: UIApplication.didBecomeActiveNotification, object: nil)
        nc.addObserver(self, selector: #selector(didEnterBackground), name: UIApplication.didEnterBackgroundNotification, object: nil)
        Downloads.changed = { [weak self] in self?.refreshMenu() }
    }

    override func viewDidAppear(_ animated: Bool) {
        super.viewDidAppear(animated)
        repaint()
        guard !ready, presentedViewController == nil else { return }
        askVault { PluginHost.shared.whenReady { [weak self] in self?.onReady() } }
    }

    private func onReady() {
        guard !ready else { return }
        ready = true
        DispatchQueue.global().async { try? WispCore.shared.syncWarmUp() }
        checkRoute()
        let saved = (try? WispCore.shared.loadTabs()) ?? []
        for t in saved {
            if let u = URL(string: t.url) { openTab(u, focus: false) }
        }
        if tabs.isEmpty { newTab() } else { show(tabs[tabs.count - 1]) }
    }

    // ---- the window ----

    private func buildUi() {
        view.backgroundColor = Palette.background
        top.backgroundColor = Palette.bar

        bar.placeholder = "Search or address"
        bar.borderStyle = .roundedRect
        bar.backgroundColor = Palette.field
        bar.textColor = Palette.text
        bar.keyboardType = .webSearch
        bar.returnKeyType = .go
        bar.autocapitalizationType = .none
        bar.autocorrectionType = .no
        bar.spellCheckingType = .no
        bar.smartDashesType = .no
        bar.smartQuotesType = .no
        bar.textContentType = .URL
        bar.clearButtonMode = .whileEditing
        bar.delegate = self

        tabsButton.setTitle("1", for: .normal)
        tabsButton.titleLabel?.font = .systemFont(ofSize: 15, weight: .semibold)
        tabsButton.layer.borderWidth = 1.5
        tabsButton.layer.cornerRadius = 5
        tabsButton.layer.borderColor = UIColor.label.cgColor
        tabsButton.setTitleColor(.label, for: .normal)
        tabsButton.accessibilityLabel = "Tabs"
        tabsButton.addTarget(self, action: #selector(showTabs), for: .touchUpInside)

        menuButton.setTitle("☰", for: .normal)
        menuButton.setTitleColor(.label, for: .normal)
        menuButton.titleLabel?.font = .systemFont(ofSize: 24)
        menuButton.accessibilityLabel = "Menu"
        menuButton.showsMenuAsPrimaryAction = true
        if #available(iOS 15.0, *) {
            menuButton.menu = UIMenu(children: [UIDeferredMenuElement.uncached { [weak self] done in done(self?.menuItems() ?? []) }])
        } else {
            refreshMenu()
        }

        noticeText.numberOfLines = 0
        noticeText.font = .systemFont(ofSize: 14)
        noticeText.textColor = Palette.text
        notice.axis = .horizontal
        notice.spacing = 8
        notice.alignment = .center
        notice.isLayoutMarginsRelativeArrangement = true
        notice.layoutMargins = UIEdgeInsets(top: 4, left: 10, bottom: 4, right: 6)
        notice.backgroundColor = Palette.notice
        notice.isHidden = true

        let row = UIStackView(arrangedSubviews: [bar, tabsButton, menuButton])
        row.spacing = 8
        row.alignment = .center
        let column = UIStackView(arrangedSubviews: [row, progress, notice])
        column.axis = .vertical
        column.spacing = 4
        for v in [top, column, stage] as [UIView] { v.translatesAutoresizingMaskIntoConstraints = false }
        view.addSubview(top)
        view.addSubview(stage)
        top.addSubview(column)
        let g = view.safeAreaLayoutGuide
        NSLayoutConstraint.activate([
            top.topAnchor.constraint(equalTo: view.topAnchor),
            top.leadingAnchor.constraint(equalTo: view.leadingAnchor),
            top.trailingAnchor.constraint(equalTo: view.trailingAnchor),
            column.topAnchor.constraint(equalTo: g.topAnchor, constant: 6),
            column.leadingAnchor.constraint(equalTo: g.leadingAnchor, constant: 8),
            column.trailingAnchor.constraint(equalTo: g.trailingAnchor, constant: -6),
            column.bottomAnchor.constraint(equalTo: top.bottomAnchor, constant: -2),
            tabsButton.widthAnchor.constraint(equalToConstant: 30),
            tabsButton.heightAnchor.constraint(equalToConstant: 28),
            menuButton.widthAnchor.constraint(equalToConstant: 36),
            bar.heightAnchor.constraint(equalToConstant: 38),
            progress.heightAnchor.constraint(equalToConstant: 2),
            stage.topAnchor.constraint(equalTo: top.bottomAnchor),
            stage.leadingAnchor.constraint(equalTo: view.leadingAnchor),
            stage.trailingAnchor.constraint(equalTo: view.trailingAnchor),
            stage.bottomAnchor.constraint(equalTo: view.bottomAnchor),
        ])
    }

    /// The tabs button's edge, in the phone's light or dark colours.
    private func repaint() {
        tabsButton.layer.borderColor = UIColor.label.resolvedColor(with: traitCollection).cgColor
    }

    override func traitCollectionDidChange(_ previous: UITraitCollection?) {
        super.traitCollectionDidChange(previous)
        tabsButton.layer.borderColor = UIColor.label.resolvedColor(with: traitCollection).cgColor
    }

    private func showNotice(_ text: String, _ buttons: [(String, () -> Void)] = []) {
        notice.arrangedSubviews.forEach { $0.removeFromSuperview() }
        noticeText.text = text
        notice.addArrangedSubview(noticeText)
        for (title, run) in buttons {
            notice.addArrangedSubview(button(title) { [weak self] in self?.hideNotice(); run() })
        }
        notice.addArrangedSubview(button("✕") { [weak self] in self?.hideNotice() })
        notice.isHidden = false
    }

    private func hideNotice() { notice.isHidden = true }

    private func button(_ title: String, _ run: @escaping () -> Void) -> UIButton {
        let b = UIButton(type: .system)
        b.setTitle(title, for: .normal)
        b.addAction(UIAction { _ in run() }, for: .touchUpInside)
        b.setContentHuggingPriority(.required, for: .horizontal)
        b.setContentCompressionResistancePriority(.required, for: .horizontal)
        return b
    }

    /// A short message at the bottom that goes by itself.
    func toast(_ text: String) {
        let label = PaddedLabel()
        label.text = text
        label.numberOfLines = 0
        label.textColor = .white
        label.backgroundColor = UIColor(white: 0.15, alpha: 0.92)
        label.layer.cornerRadius = 8
        label.clipsToBounds = true
        label.font = .systemFont(ofSize: 14)
        label.textAlignment = .center
        label.translatesAutoresizingMaskIntoConstraints = false
        view.addSubview(label)
        NSLayoutConstraint.activate([
            label.centerXAnchor.constraint(equalTo: view.centerXAnchor),
            label.widthAnchor.constraint(lessThanOrEqualTo: view.widthAnchor, constant: -40),
            label.bottomAnchor.constraint(equalTo: view.safeAreaLayoutGuide.bottomAnchor, constant: -24),
        ])
        UIView.animate(withDuration: 0.3, delay: 3, options: []) { label.alpha = 0 } completion: { _ in label.removeFromSuperview() }
    }

    // ---- coming and going ----

    /// What's on screen is covered before iOS takes its picture for the
    /// app switcher, unless screenshots of Wisp are allowed.
    @objc private func willResign() {
        guard !AppleSettings.screenshots, cover == nil, let window = view.window else { return }
        let c = UIView(frame: window.bounds)
        c.backgroundColor = Palette.background
        c.autoresizingMask = [.flexibleWidth, .flexibleHeight]
        let name = UILabel()
        name.text = "Wisp"
        name.font = .systemFont(ofSize: 28, weight: .semibold)
        name.textColor = .secondaryLabel
        name.sizeToFit()
        name.center = c.center
        name.autoresizingMask = [.flexibleTopMargin, .flexibleBottomMargin, .flexibleLeftMargin, .flexibleRightMargin]
        c.addSubview(name)
        window.addSubview(c)
        cover = c
    }

    @objc private func didEnterBackground() {
        hiddenAt = Date()
        guard ready else { return }
        let saved = tabs.compactMap { t -> SavedTab? in
            guard let u = t.url, WebViews.isWeb(u) else { return nil }
            return SavedTab(url: u.absoluteString, title: t.web.title ?? "")
        }
        DispatchQueue.global().async {
            try? WispCore.shared.saveTabs(tabs: saved)
            try? WispCore.shared.saveNow()
        }
    }

    @objc private func didBecomeActive() {
        cover?.removeFromSuperview()
        cover = nil
        let away = hiddenAt.map { Date().timeIntervalSince($0) } ?? 0
        hiddenAt = nil
        // A Wisp password locks again after five minutes away.
        if ready, away > Self.relockAfter, (try? WispCore.shared.vaultLock()) == true { relock() }
    }

    /// Locked again: every tab closes (the list was saved to the vault as
    /// Wisp went to the background); unlocking brings them back.
    private func relock() {
        presentedViewController?.dismiss(animated: false)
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

    // ---- tabs ----

    private func makeTab(_ config: WKWebViewConfiguration? = nil) -> Tab {
        let web = WKWebView(frame: .zero, configuration: config ?? WebViews.configuration())
        web.navigationDelegate = self
        web.uiDelegate = self
        web.allowsBackForwardNavigationGestures = true
        web.allowsLinkPreview = false
        web.backgroundColor = Palette.background
        web.isOpaque = false
        let tab = Tab(web: web)
        tab.observers = [
            web.observe(\.estimatedProgress) { [weak self, weak tab] w, _ in
                guard let self = self, tab === self.current else { return }
                self.progress.progress = Float(w.estimatedProgress)
                self.progress.isHidden = !w.isLoading
            },
            web.observe(\.isLoading) { [weak self, weak tab] w, _ in
                guard let self = self, tab === self.current else { return }
                self.progress.isHidden = !w.isLoading
            },
            web.observe(\.url) { [weak self, weak tab] w, _ in
                guard let self = self, tab === self.current, !self.bar.isEditing else { return }
                self.bar.text = Self.display(w.url)
            },
            web.observe(\.canGoForward) { [weak self] _, _ in self?.refreshMenu() },
        ]
        return tab
    }

    static func display(_ url: URL?) -> String {
        guard let u = url, u.absoluteString != "about:blank" else { return "" }
        return u.absoluteString
    }

    func newTab() {
        if let home = WispCore.home { openTab(home, focus: true) } else { show(insert(makeTab())) }
    }

    private func insert(_ tab: Tab) -> Tab {
        let at = current.flatMap { c in tabs.firstIndex { $0 === c } }.map { $0 + 1 } ?? tabs.count
        tabs.insert(tab, at: min(at, tabs.count))
        updateCount()
        return tab
    }

    func openTab(_ url: URL, focus: Bool) {
        let tab = insert(makeTab())
        load(url, in: tab)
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
        bar.text = Self.display(w.url)
        progress.isHidden = !w.isLoading
        progress.progress = Float(w.estimatedProgress)
        updateCount()
        refreshMenu()
        if w.url == nil && !w.isLoading { bar.becomeFirstResponder() } else { bar.resignFirstResponder() }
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
        updateCount()
    }

    func closeAll() {
        for t in tabs {
            t.observers.removeAll()
            t.web.stopLoading()
            t.web.removeFromSuperview()
        }
        tabs.removeAll()
        current = nil
        updateCount()
    }

    private func updateCount() {
        tabsButton.setTitle(tabs.count > 99 ? "∞" : String(tabs.count), for: .normal)
    }

    var allTabs: [Tab] { tabs }
    var currentTabItem: Tab? { current }

    func select(_ tab: Tab) { show(tab) }

    @objc private func showTabs() {
        let list = TabsViewController(browser: self)
        present(UINavigationController(rootViewController: list), animated: true)
    }

    // ---- loading ----

    private func load(_ url: URL, in tab: Tab) {
        tab.web.load(URLRequest(url: url))
    }

    func textFieldDidBeginEditing(_ field: UITextField) {
        // Everything selected, so what's typed or pasted replaces it.
        DispatchQueue.main.async { field.selectAll(nil) }
    }

    func textFieldShouldReturn(_ field: UITextField) -> Bool {
        let text = (field.text ?? "").trimmingCharacters(in: .whitespaces)
        field.resignFirstResponder()
        guard !text.isEmpty else { return true }
        let search = WispCore.config()["search_url"] as? String ?? ""
        let resolved = resolveAddress(text: text, searchUrl: search)
        switch resolved {
        case "wisp:history": showHistory()
        case "wisp:start": if let h = WispCore.home { go(h) }
        default: if let u = WebViews.resolve(text) { go(u) }
        }
        return true
    }

    func go(_ url: URL) {
        guard let tab = current else { return openTab(url, focus: true) }
        load(url, in: tab)
    }

    func webView(_ webView: WKWebView, decidePolicyFor action: WKNavigationAction, preferences: WKWebpagePreferences,
                 decisionHandler: @escaping (WKNavigationActionPolicy, WKWebpagePreferences) -> Void) {
        let level = WebViews.preferences()
        preferences.allowsContentJavaScript = level.allowsContentJavaScript
        if #available(iOS 16.0, *) { preferences.isLockdownModeEnabled = level.isLockdownModeEnabled }
        guard let url = action.request.url else { return decisionHandler(.cancel, preferences) }
        let main = action.targetFrame?.isMainFrame ?? true
        // A file one of Wisp's own pages made (an export of your bookmarks or passwords).
        if #available(iOS 14.5, *), url.scheme == "blob", action.shouldPerformDownload, webView.url?.scheme == PluginHost.scheme {
            return decisionHandler(.download, preferences)
        }
        if url.scheme == PluginHost.scheme || url.scheme == "about" || url.scheme == "blob" || url.scheme == "data" {
            return decisionHandler(.allow, preferences)
        }
        if !WebViews.isWeb(url) {
            decisionHandler(.cancel, preferences)
            if main { askAppLink(url, from: webView.url) }
            return
        }
        if WebViews.routeBlocked {
            decisionHandler(.cancel, preferences)
            showNotice("The Tor route needs iOS 17: nothing loads until the route is Direct", [("Route", { [weak self] in self?.showRoute() })])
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
        guard !response.canShowMIMEType || Self.isAttachment(response.response), response.isForMainFrame else {
            return decisionHandler(.allow)
        }
        guard #available(iOS 14.5, *) else {
            toast("Downloading needs iOS 14.5")
            return decisionHandler(.cancel)
        }
        let name = response.response.suggestedFilename ?? "download"
        let size = response.response.expectedContentLength > 0
            ? " (" + ByteCountFormatter.string(fromByteCount: response.response.expectedContentLength, countStyle: .file) + ")" : ""
        let a = UIAlertController(title: "Download", message: name + size, preferredStyle: .alert)
        a.addAction(UIAlertAction(title: "Cancel", style: .cancel) { _ in decisionHandler(.cancel) })
        a.addAction(UIAlertAction(title: "Download", style: .default) { _ in decisionHandler(.download) })
        present(a, animated: true)
    }

    private static func isAttachment(_ r: URLResponse) -> Bool {
        let d = (r as? HTTPURLResponse)?.value(forHTTPHeaderField: "Content-Disposition") ?? ""
        return d.lowercased().hasPrefix("attachment")
    }

    @available(iOS 14.5, *)
    func webView(_ webView: WKWebView, navigationResponse: WKNavigationResponse, didBecome download: WKDownload) {
        download.delegate = DownloadDelegate.shared
        toast("Downloading: see ☰ → Downloads")
    }

    @available(iOS 14.5, *)
    func webView(_ webView: WKWebView, navigationAction: WKNavigationAction, didBecome download: WKDownload) {
        download.delegate = DownloadDelegate.shared
        toast("Downloading: see ☰ → Downloads")
    }

    func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
        guard let url = webView.url, WebViews.isWeb(url) else { return }
        let title = webView.title ?? ""
        DispatchQueue.global().async { try? WispCore.shared.recordVisit(url: url.absoluteString, title: title) }
    }

    func webView(_ webView: WKWebView, didFailProvisionalNavigation navigation: WKNavigation!, withError error: Error) {
        let e = error as NSError
        guard e.code != NSURLErrorCancelled, webView === current?.web else { return }
        if AppleSettings.route == .socks {
            showNotice("Couldn't load: \(e.localizedDescription). Is Tor running at \(AppleSettings.proxy)?", [("Route", { [weak self] in self?.showRoute() })])
        } else {
            showNotice("Couldn't load: \(e.localizedDescription)")
        }
    }

    func webViewWebContentProcessDidTerminate(_ webView: WKWebView) {
        webView.reload()
    }

    /// Pages that open windows (links to a new tab, window.open) get a tab.
    func webView(_ webView: WKWebView, createWebViewWith configuration: WKWebViewConfiguration,
                 for action: WKNavigationAction, windowFeatures: WKWindowFeatures) -> WKWebView? {
        let tab = insert(makeTab(configuration))
        show(tab)
        return tab.web
    }

    func webViewDidClose(_ webView: WKWebView) {
        if let t = tabs.first(where: { $0.web === webView }) { close(t) }
    }

    private func askAppLink(_ url: URL, from page: URL?) {
        let site = page.flatMap { WispCore.shared.siteOf(url: $0.absoluteString) }.flatMap { $0.isEmpty ? nil : $0 } ?? "This page"
        let a = UIAlertController(title: "Open in another app?", message: "\(site) wants to open \(url.scheme ?? "a"): link\n\(url.absoluteString.prefix(200))", preferredStyle: .alert)
        a.addAction(UIAlertAction(title: "Cancel", style: .cancel))
        a.addAction(UIAlertAction(title: "Open", style: .default) { _ in UIApplication.shared.open(url) })
        present(a, animated: true)
    }

    // ---- pages' own dialogs ----

    func webView(_ webView: WKWebView, runJavaScriptAlertPanelWithMessage message: String, initiatedByFrame frame: WKFrameInfo,
                 completionHandler: @escaping () -> Void) {
        let a = UIAlertController(title: frame.request.url?.host, message: message, preferredStyle: .alert)
        a.addAction(UIAlertAction(title: "OK", style: .default) { _ in completionHandler() })
        presentOr(a) { completionHandler() }
    }

    func webView(_ webView: WKWebView, runJavaScriptConfirmPanelWithMessage message: String, initiatedByFrame frame: WKFrameInfo,
                 completionHandler: @escaping (Bool) -> Void) {
        let a = UIAlertController(title: frame.request.url?.host, message: message, preferredStyle: .alert)
        a.addAction(UIAlertAction(title: "Cancel", style: .cancel) { _ in completionHandler(false) })
        a.addAction(UIAlertAction(title: "OK", style: .default) { _ in completionHandler(true) })
        presentOr(a) { completionHandler(false) }
    }

    func webView(_ webView: WKWebView, runJavaScriptTextInputPanelWithPrompt prompt: String, defaultText: String?,
                 initiatedByFrame frame: WKFrameInfo, completionHandler: @escaping (String?) -> Void) {
        let a = UIAlertController(title: frame.request.url?.host, message: prompt, preferredStyle: .alert)
        a.addTextField { $0.text = defaultText }
        a.addAction(UIAlertAction(title: "Cancel", style: .cancel) { _ in completionHandler(nil) })
        a.addAction(UIAlertAction(title: "OK", style: .default) { _ in completionHandler(a.textFields?.first?.text) })
        presentOr(a) { completionHandler(nil) }
    }

    private func presentOr(_ a: UIViewController, _ otherwise: () -> Void) {
        if presentedViewController == nil { present(a, animated: true) } else { otherwise() }
    }

    // ---- long-press on links and pictures ----

    func webView(_ webView: WKWebView, contextMenuConfigurationForElement info: WKContextMenuElementInfo,
                 completionHandler: @escaping (UIContextMenuConfiguration?) -> Void) {
        guard let link = info.linkURL else { return completionHandler(nil) }
        var items: [UIMenuElement] = [
            UIAction(title: "Open in new tab", image: UIImage(systemName: "plus.square.on.square")) { [weak self] _ in self?.openTab(link, focus: false); self?.toast("Opened in a new tab") },
            UIAction(title: "Open", image: UIImage(systemName: "arrow.right")) { [weak self] _ in self?.go(link) },
            UIAction(title: "Copy link", image: UIImage(systemName: "doc.on.doc")) { [weak self] _ in self?.copy(link.absoluteString, secret: false) },
            UIAction(title: "Share link…", image: UIImage(systemName: "square.and.arrow.up")) { [weak self] _ in self?.share([link]) },
        ]
        for p in PluginHost.shared.enabled {
            for m in p.info.contextMenu where m.contexts.contains("link") {
                items.append(UIAction(title: m.label) { [weak self] _ in
                    PluginHost.shared.emit(p.id, in: webView, "context-menu", ["id": m.id, "pageUrl": webView.url?.absoluteString ?? "",
                                                                             "pageTitle": webView.title ?? "", "linkUrl": link.absoluteString])
                    _ = self
                })
            }
        }
        completionHandler(UIContextMenuConfiguration(identifier: nil, previewProvider: nil) { _ in
            UIMenu(title: link.absoluteString, children: items)
        })
    }

    private func share(_ items: [Any]) {
        let s = UIActivityViewController(activityItems: items, applicationActivities: nil)
        s.popoverPresentationController?.sourceView = menuButton
        present(s, animated: true)
    }

    // ---- PluginUI ----

    func currentTab() -> [String: Any] {
        ["url": current?.url?.absoluteString ?? "", "title": current?.web.title ?? ""]
    }

    func notify(_ title: String, _ body: String) { toast(body.isEmpty ? title : "\(title): \(body)") }

    func copy(_ text: String, secret: Bool) {
        if secret {
            // Kept off other devices (Universal Clipboard), and cleared
            // after 45 seconds if it's still there.
            UIPasteboard.general.setItems([[UIPasteboard.typeAutomatic: text]],
                                          options: [.localOnly: true, .expirationDate: Date().addingTimeInterval(45)])
        } else {
            UIPasteboard.general.string = text
        }
        toast("Copied")
    }

    func pluginsChanged() {
        repaint()
        refreshMenu()
    }

    // ---- the ☰ menu, as on Android ----

    private func refreshMenu() {
        if #available(iOS 15.0, *) { return }
        menuButton.menu = UIMenu(children: menuItems())
    }

    private func act(_ title: String, _ image: String? = nil, _ run: @escaping () -> Void) -> UIAction {
        UIAction(title: title, image: image.flatMap { UIImage(systemName: $0) }) { _ in
            // After the menu has gone.
            DispatchQueue.main.async(execute: run)
        }
    }

    private func menuItems() -> [UIMenuElement] {
        var top: [UIMenuElement] = []
        let web = current?.web
        if web?.canGoBack == true { top.append(act("Back", "chevron.backward") { web?.goBack() }) }
        if web?.canGoForward == true { top.append(act("Forward", "chevron.forward") { web?.goForward() }) }
        top.append(act("Reload", "arrow.clockwise") { web?.reload() })
        top.append(act("New tab", "plus") { [weak self] in self?.newTab() })
        let plugins = PluginHost.shared.enabled
        // Plugins that sit in desktop Wisp's toolbar (bookmarks, passwords)
        // are here; the ones kept in its ☰ menu go under More.
        for p in plugins where p.info.toolbar {
            for a in p.info.actions { top.append(act(a.label) { [weak self] in self?.runAction(p, a) }) }
        }
        let running = Downloads.running
        top.append(act(running > 0 ? "Downloads (\(running))" : "Downloads", "arrow.down.circle") { [weak self] in self?.showDownloads() })
        top.append(act("History", "clock") { [weak self] in self?.showHistory() })

        let privacy = UIMenu(title: "Privacy & security", image: UIImage(systemName: "lock"), children: [
            act("Security level: \(AppleSettings.level.name)") { [weak self] in self?.showLevel() },
            act("Route: \(AppleSettings.route.name)") { [weak self] in self?.showRoute() },
            act("Wisp password") { [weak self] in self?.changePassword() },
            act("Duress password") { [weak self] in self?.askDuress() },
            act("Wipe everything…") { [weak self] in self?.askWipe() },
        ])
        var more: [UIMenuElement] = []
        for p in plugins where !p.info.toolbar {
            for a in p.info.actions { more.append(act(a.label) { [weak self] in self?.runAction(p, a) }) }
        }
        if let u = current?.url, WebViews.isWeb(u) {
            more.append(act("Share page…", "square.and.arrow.up") { [weak self] in self?.share([u]) })
        }
        more += [
            act("Settings", "gearshape") { [weak self] in self?.showSettings() },
            act("Plugins", "puzzlepiece") { [weak self] in self?.showPlugins() },
            act("Sync account…", "arrow.triangle.2.circlepath") { [weak self] in self?.showSync() },
            act("Close all tabs", "xmark.square") { [weak self] in self?.closeAll(); self?.newTab() },
        ]
        let moreMenu = UIMenu(title: "More", image: UIImage(systemName: "ellipsis.circle"), children: more)
        return [UIMenu(options: .displayInline, children: top), privacy, moreMenu]
    }

    private func runAction(_ p: Plugin, _ a: PluginAction) {
        if let page = a.page {
            // A tab of its own, at full size (without ?tab=, which tells a
            // plugin's page it's in a small pop-up under a toolbar button).
            if let u = URL(string: p.pagePrefix + page) { openTab(u, focus: true) }
            return
        }
        PluginHost.shared.emit(p.id, in: current?.web, "action",
                               ["id": a.id, "url": current?.url?.absoluteString ?? NSNull(), "title": current?.web.title ?? NSNull()])
    }

    // ---- screens ----

    private func sheet(_ vc: UIViewController) {
        present(UINavigationController(rootViewController: vc), animated: true)
    }

    func showHistory() { sheet(HistoryViewController(browser: self)) }
    private func showDownloads() { sheet(DownloadsViewController()) }
    private func showSettings() { sheet(SettingsViewController()) }
    private func showPlugins() { sheet(PluginsViewController()) }

    private func showLevel() {
        let a = UIAlertController(title: "Security level",
                                  message: Level.allCases.map { "\($0.name): \($0.detail)" }.joined(separator: "\n\n"),
                                  preferredStyle: .actionSheet)
        for level in Level.allCases {
            let mark = level == AppleSettings.level ? "✓ " : ""
            a.addAction(UIAlertAction(title: mark + level.name, style: .default) { [weak self] _ in
                AppleSettings.level = level
                if level != .standard, #unavailable(iOS 16.0) {
                    self?.toast("\(level.name): Lockdown Mode for pages needs iOS 16; here only JavaScript changes")
                } else {
                    self?.toast("\(level.name): pages use it as they load or reload")
                }
            })
        }
        a.addAction(UIAlertAction(title: "Cancel", style: .cancel))
        a.popoverPresentationController?.sourceView = menuButton
        present(a, animated: true)
    }

    func showRoute() {
        let a = UIAlertController(title: "Route", message: """
            Direct: straight out, through your VPN if one is on (Orbot's VPN mode sends everything through Tor this way).

            Tor: only through a Tor SOCKS proxy (Tor's own port, 127.0.0.1:9050, or one you give), never around it. Needs iOS 17. Tabs close and site data is cleared when the route changes.
            """, preferredStyle: .actionSheet)
        for route in Route.allCases {
            let mark = route == AppleSettings.route ? "✓ " : ""
            a.addAction(UIAlertAction(title: mark + route.name, style: .default) { [weak self] _ in
                if route == .socks { self?.askProxy() } else { self?.switchRoute(.direct) }
            })
        }
        a.addAction(UIAlertAction(title: "Cancel", style: .cancel))
        a.popoverPresentationController?.sourceView = menuButton
        present(a, animated: true)
    }

    private func askProxy() {
        guard Proxy.supported else {
            toast("The Tor route needs iOS 17. On older iOS, use Orbot's VPN mode with the Direct route.")
            return
        }
        let a = UIAlertController(title: "Tor's SOCKS proxy", message: "host:port", preferredStyle: .alert)
        a.addTextField { f in
            f.text = AppleSettings.proxy
            f.keyboardType = .URL
            f.autocapitalizationType = .none
            f.autocorrectionType = .no
        }
        a.addAction(UIAlertAction(title: "Cancel", style: .cancel))
        a.addAction(UIAlertAction(title: "Use", style: .default) { [weak self] _ in
            let text = a.textFields?.first?.text?.trimmingCharacters(in: .whitespaces) ?? ""
            let parts = text.split(separator: ":")
            guard parts.count == 2, UInt16(parts[1]) != nil, !parts[0].isEmpty else {
                self?.toast("Type it as host:port, like 127.0.0.1:9050")
                return
            }
            AppleSettings.proxy = text
            self?.switchRoute(.socks)
        })
        present(a, animated: true)
    }

    private func switchRoute(_ route: Route) {
        AppleSettings.route = route
        Proxy.apply(to: WebViews.store)
        closeAll()
        WebViews.clearSiteData { [weak self] in
            self?.newTab()
            self?.toast("Tabs closed and site data cleared for the new route")
            self?.checkRoute()
        }
    }

    private func checkRoute() {
        guard AppleSettings.route == .socks else { return hideNotice() }
        guard Proxy.supported else {
            return showNotice("The Tor route needs iOS 17: nothing loads until the route is Direct", [("Route", { [weak self] in self?.showRoute() })])
        }
        Proxy.check { [weak self] up in
            if up { self?.hideNotice() } else {
                self?.showNotice("Nothing answers at \(AppleSettings.proxy): pages won't load until Tor is running there",
                                 [("Try again", { [weak self] in self?.checkRoute() }), ("Route", { [weak self] in self?.showRoute() })])
            }
        }
    }

    private func askWipe() {
        let a = UIAlertController(title: "Wipe everything?", message: "Every tab, your history, the vault with your saved passwords, bookmarks and sync login, cookies, site data, downloads and settings are deleted from this device, and Wisp closes. This can't be undone. What's on your sync service stays there.", preferredStyle: .alert)
        a.addAction(UIAlertAction(title: "Cancel", style: .cancel))
        a.addAction(UIAlertAction(title: "Wipe", style: .destructive) { _ in Duress.wipe() })
        present(a, animated: true)
    }

    // ---- the vault: saved logins, bookmarks, history and tabs ----

    private func passwordAlert(_ title: String, _ message: String?, fields: [String]) -> UIAlertController {
        let a = UIAlertController(title: title, message: message, preferredStyle: .alert)
        for f in fields {
            a.addTextField { t in
                t.placeholder = f
                t.isSecureTextEntry = true
                t.textContentType = .oneTimeCode // never offered to a password manager
                t.autocorrectionType = .no
            }
        }
        return a
    }

    private func vaultWork(_ what: String, _ work: @escaping () throws -> Void, _ done: @escaping (String?) -> Void) {
        let wait = UIAlertController(title: nil, message: what, preferredStyle: .alert)
        present(wait, animated: true) {
            WispCore.background(work) { why in wait.dismiss(animated: true) { done(why) } }
        }
    }

    /// Before the first tab: the vault is set up or unlocked, as on
    /// Android. Put off, Wisp runs as if nothing were kept.
    private func askVault(_ then: @escaping () -> Void) {
        guard let status = try? WispCore.shared.vaultStatus() else { return then() }
        if status.downgraded {
            let a = UIAlertController(title: "Your Wisp password is gone", message: "Wisp's vault had a password and now has none, but Wisp didn't remove it: something else replaced the file. Use it without a password only if you did that yourself.", preferredStyle: .alert)
            a.addAction(UIAlertAction(title: "Not now", style: .cancel) { _ in then() })
            a.addAction(UIAlertAction(title: "Use it anyway", style: .destructive) { _ in try? WispCore.shared.vaultAcceptDowngrade(); then() })
            present(a, animated: true)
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
        let a = UIAlertController(title: "Wisp's vault is damaged", message: "The file that holds the key to what Wisp keeps can't be read. Your saved logins, bookmarks, history and tabs are still on this device, but can't be opened without it, and nothing has been changed.\n\nStarting over sets up a new, empty vault; what's there now is kept under other names. Logins and bookmarks you sync come back once you connect your sync account again.", preferredStyle: .alert)
        a.addAction(UIAlertAction(title: "Not now", style: .cancel) { _ in then() })
        a.addAction(UIAlertAction(title: "Start over", style: .destructive) { [weak self] _ in self?.setupVault(then) })
        present(a, animated: true)
    }

    private func setupVault(_ then: @escaping () -> Void) {
        let a = passwordAlert("Choose a Wisp password", "It locks your saved logins, bookmarks, history and tabs on this device. Without one they're still kept, sealed with a key stored beside them.", fields: ["Password", "Password again"])
        a.addAction(UIAlertAction(title: "No password", style: .cancel) { [weak self] _ in
            self?.vaultWork("Setting up…", { try Self.newVault(nil) }) { _ in then() }
        })
        a.addAction(UIAlertAction(title: "Use password", style: .default) { [weak self] _ in
            let one = a.textFields?[0].text ?? "", two = a.textFields?[1].text ?? ""
            if one.isEmpty || one != two {
                self?.toast(one.isEmpty ? "Type a password, or choose No password" : "The passwords differ")
                self?.setupVault(then)
                return
            }
            self?.vaultWork("Setting up…", { try Self.newVault(one) }) { why in
                if let why = why { self?.toast(why) }
                then()
            }
        })
        present(a, animated: true)
    }

    private func unlockVault(_ then: @escaping () -> Void) {
        if (try? WispCore.shared.vaultStatus().damaged) == true { return damagedVault(then) }
        let a = passwordAlert("Unlock Wisp", nil, fields: ["Wisp password"])
        a.addAction(UIAlertAction(title: "Not now", style: .cancel) { _ in then() })
        a.addAction(UIAlertAction(title: "Unlock", style: .default) { [weak self] _ in
            let typed = a.textFields?.first?.text ?? ""
            self?.vaultWork("Unlocking…", {
                // The duress password: everything goes, and Wisp closes.
                if Duress.isSet && Duress.matches(typed) { Duress.wipe() }
                try WispCore.shared.vaultUnlock(password: typed)
            }) { why in
                if let why = why {
                    self?.toast(why)
                    self?.unlockVault(then)
                } else {
                    then()
                }
            }
        })
        present(a, animated: true)
    }

    private func changePassword() {
        guard let status = try? WispCore.shared.vaultStatus() else { return }
        if !status.unlocked { return unlockVault {} }
        let a = passwordAlert("Wisp password", nil, fields: ["New password", "New password again"])
        a.addAction(UIAlertAction(title: "Cancel", style: .cancel))
        if status.hasPassword {
            a.addAction(UIAlertAction(title: "Remove password", style: .destructive) { [weak self] _ in
                self?.vaultWork("Changing…", { try WispCore.shared.vaultSetPassword(password: nil) }) { self?.toast($0 ?? "Password removed") }
            })
        }
        a.addAction(UIAlertAction(title: "Change", style: .default) { [weak self] _ in
            let one = a.textFields?[0].text ?? "", two = a.textFields?[1].text ?? ""
            guard !one.isEmpty, one == two else { self?.toast(one.isEmpty ? "Type a password" : "The passwords differ"); return }
            self?.vaultWork("Changing…", { try WispCore.shared.vaultSetPassword(password: one) }) { self?.toast($0 ?? "Password changed") }
        })
        present(a, animated: true)
    }

    /// A second password that wipes everything when typed where Wisp asks
    /// for its password. Only with a Wisp password: without one, Wisp
    /// never asks.
    private func askDuress() {
        guard let status = try? WispCore.shared.vaultStatus() else { return }
        guard status.hasPassword else {
            return toast("Choose a Wisp password first: Wisp asks for it, and the duress password goes in its place")
        }
        if !status.unlocked { return unlockVault {} }
        let a = passwordAlert("Duress password", "Typed where Wisp asks for its password, it wipes everything on this device at once (logins, bookmarks, history, tabs, downloads, cookies, settings) and closes Wisp, which then starts as new. What's on your sync service stays there.", fields: ["Duress password", "Duress password again"])
        a.addAction(UIAlertAction(title: "Cancel", style: .cancel))
        if Duress.isSet {
            a.addAction(UIAlertAction(title: "Remove", style: .destructive) { [weak self] _ in
                Duress.set(nil)
                self?.toast("Duress password removed")
            })
        }
        a.addAction(UIAlertAction(title: Duress.isSet ? "Change" : "Set", style: .default) { [weak self] _ in
            let one = a.textFields?[0].text ?? "", two = a.textFields?[1].text ?? ""
            guard !one.isEmpty, one == two else { self?.toast(one.isEmpty ? "Type a password" : "The passwords differ"); return }
            var same = false
            self?.vaultWork("Setting it…", {
                // Never the Wisp password itself, or unlocking would wipe.
                same = (try? WispCore.shared.vaultUnlock(password: one)) != nil
                if !same { Duress.set(one) }
            }) { _ in self?.toast(same ? "That's your Wisp password: choose another" : "Duress password set") }
        })
        present(a, animated: true)
    }

    // ---- the sync account ----

    /// The xBrowserSync account bookmarks and passwords sync with, as on
    /// desktop and Android: the same ID and password on each device share them.
    private func showSync(status: String? = nil) {
        guard (try? WispCore.shared.vaultStatus().unlocked) == true else {
            toast("Unlock Wisp first: the sync login is kept in its vault")
            return unlockVault { [weak self] in self?.showSync() }
        }
        let account = try? WispCore.shared.syncAccount()
        let message = status ?? (account != nil ? "Connected." :
            "Not set up: bookmarks and passwords stay on this device, and no sync service is contacted. \"Create new\" makes an account on the service above; \"Use this account\" connects to yours. Either sends what's kept here, encrypted.")
        let a = UIAlertController(title: "Sync account", message: message, preferredStyle: .alert)
        a.addTextField { f in
            f.placeholder = "Service"
            f.text = account?.service ?? defaultSyncService()
            f.keyboardType = .URL
            f.autocapitalizationType = .none
            f.autocorrectionType = .no
        }
        a.addTextField { f in
            f.placeholder = "Sync ID"
            f.text = account?.id
            f.autocapitalizationType = .none
            f.autocorrectionType = .no
        }
        a.addTextField { f in
            f.placeholder = "Password"
            f.text = account?.password
            f.isSecureTextEntry = true
            f.textContentType = .oneTimeCode
        }
        a.addAction(UIAlertAction(title: "Close", style: .cancel))
        a.addAction(UIAlertAction(title: "Create new", style: .default) { [weak self] _ in
            let service = a.textFields?[0].text ?? ""
            self?.vaultWork("Creating account…", { _ = try WispCore.shared.syncCreateAccount(service: service) }) { why in
                self?.showSync(status: why.map { "Couldn't create an account: \($0)" } ?? "Created and connected. Use this sync ID and password on your other devices.")
            }
        })
        a.addAction(UIAlertAction(title: "Use this account", style: .default) { [weak self] _ in
            let f = a.textFields ?? []
            let service = f[0].text ?? "", id = f[1].text ?? "", pw = f[2].text ?? ""
            guard !id.isEmpty, !pw.isEmpty else { self?.showSync(status: "Enter a sync ID and password."); return }
            self?.vaultWork("Checking…", { try WispCore.shared.syncUseAccount(service: service, id: id, password: pw) }) { why in
                self?.showSync(status: why.map { "Couldn't use this account: \($0)" } ?? "Connected. Bookmarks and passwords now sync with this account.")
            }
        })
        present(a, animated: true)
    }
}

final class PaddedLabel: UILabel {
    override func drawText(in rect: CGRect) { super.drawText(in: rect.insetBy(dx: 12, dy: 8)) }
    override var intrinsicContentSize: CGSize {
        let s = super.intrinsicContentSize
        return CGSize(width: s.width + 24, height: s.height + 16)
    }
}
