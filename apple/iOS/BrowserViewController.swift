// Wisp for iOS: the browser screen, laid out as Wisp for Android's: the
// address bar on top, the page, and the ☰ menu (short, with Privacy &
// security and More as submenus).

import UIKit
import WebKit

final class BrowserViewController: UIViewController, UITextFieldDelegate, WKNavigationDelegate {
    private let bar = UITextField()
    private let menuButton = UIButton(type: .system)
    private let progress = UIProgressView(progressViewStyle: .bar)
    private var web: WKWebView!
    private var observers: [NSKeyValueObservation] = []

    override func viewDidLoad() {
        super.viewDidLoad()
        view.backgroundColor = .systemBackground
        web = WKWebView(frame: .zero, configuration: WebViews.configuration())
        web.navigationDelegate = self
        web.allowsBackForwardNavigationGestures = true

        bar.placeholder = "Search or enter address"
        bar.borderStyle = .roundedRect
        bar.keyboardType = .webSearch
        bar.returnKeyType = .go
        bar.autocapitalizationType = .none
        bar.autocorrectionType = .no
        bar.clearButtonMode = .whileEditing
        bar.delegate = self

        menuButton.setTitle("☰", for: .normal)
        menuButton.titleLabel?.font = .systemFont(ofSize: 22)
        menuButton.accessibilityLabel = "Menu"
        menuButton.showsMenuAsPrimaryAction = true
        menuButton.menu = makeMenu()

        let top = UIStackView(arrangedSubviews: [bar, menuButton])
        top.spacing = 8
        for v in [top, progress, web!] as [UIView] {
            v.translatesAutoresizingMaskIntoConstraints = false
            view.addSubview(v)
        }
        let g = view.safeAreaLayoutGuide
        NSLayoutConstraint.activate([
            top.topAnchor.constraint(equalTo: g.topAnchor, constant: 6),
            top.leadingAnchor.constraint(equalTo: g.leadingAnchor, constant: 8),
            top.trailingAnchor.constraint(equalTo: g.trailingAnchor, constant: -8),
            menuButton.widthAnchor.constraint(equalToConstant: 40),
            progress.topAnchor.constraint(equalTo: top.bottomAnchor, constant: 6),
            progress.leadingAnchor.constraint(equalTo: view.leadingAnchor),
            progress.trailingAnchor.constraint(equalTo: view.trailingAnchor),
            web.topAnchor.constraint(equalTo: progress.bottomAnchor),
            web.leadingAnchor.constraint(equalTo: view.leadingAnchor),
            web.trailingAnchor.constraint(equalTo: view.trailingAnchor),
            web.bottomAnchor.constraint(equalTo: view.bottomAnchor),
        ])
        observers.append(web.observe(\.estimatedProgress) { [weak self] w, _ in
            self?.progress.progress = Float(w.estimatedProgress)
            self?.progress.isHidden = w.estimatedProgress >= 1
        })
        observers.append(web.observe(\.url) { [weak self] w, _ in
            guard let self = self, !self.bar.isEditing else { return }
            self.bar.text = w.url?.absoluteString
        })

        let home = WispCore.config()["homepage"] as? String ?? ""
        if let url = URL(string: home), url.scheme == "https" {
            web.load(URLRequest(url: url))
        }
    }

    // ---- the address bar ----

    func textFieldDidBeginEditing(_ field: UITextField) {
        // Everything selected, so what's typed or pasted replaces it.
        DispatchQueue.main.async { field.selectAll(nil) }
    }

    func textFieldShouldReturn(_ field: UITextField) -> Bool {
        if let text = field.text, !text.trimmingCharacters(in: .whitespaces).isEmpty, let url = WebViews.resolve(text) {
            web.load(URLRequest(url: url))
        }
        field.resignFirstResponder()
        return true
    }

    // ---- pages ----

    func webView(_ webView: WKWebView, decidePolicyFor action: WKNavigationAction, decisionHandler: @escaping (WKNavigationActionPolicy) -> Void) {
        // Links with tracking parameters are loaded without them.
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

    func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
        guard let url = webView.url?.absoluteString, url.hasPrefix("http") else { return }
        try? WispCore.shared.recordVisit(url: url, title: webView.title ?? "")
    }

    // ---- the ☰ menu, as on Android ----

    private func makeMenu() -> UIMenu {
        let privacy = UIMenu(title: "Privacy & security", children: [
            toggle("Remember history", key: "save_history", fallback: false),
            UIAction(title: "Clear cookies, site data and history", attributes: .destructive) { [weak self] _ in
                WebViews.clearEverything { self?.menuButton.menu = self?.makeMenu() }
            },
        ])
        let more = UIMenu(title: "More", children: [
            UIAction(title: "About Wisp") { [weak self] _ in self?.about() },
        ])
        return UIMenu(children: [
            UIAction(title: "Forward", image: UIImage(systemName: "chevron.forward")) { [weak self] _ in self?.web.goForward() },
            UIAction(title: "Reload", image: UIImage(systemName: "arrow.clockwise")) { [weak self] _ in self?.web.reload() },
            UIAction(title: "History", image: UIImage(systemName: "clock")) { [weak self] _ in self?.showHistory() },
            privacy,
            more,
        ])
    }

    private func toggle(_ title: String, key: String, fallback: Bool) -> UIAction {
        let on = WispCore.bool(key, fallback)
        return UIAction(title: title, state: on ? .on : .off) { [weak self] _ in
            WispCore.set([key: !on])
            if key == "save_history" && on { try? WispCore.shared.clearHistory() }
            self?.menuButton.menu = self?.makeMenu()
        }
    }

    private func showHistory() {
        let visits = (try? WispCore.shared.history()) ?? []
        let sheet = UIAlertController(title: "History", message: visits.isEmpty ? "Nothing kept." : nil, preferredStyle: .actionSheet)
        for v in visits.prefix(20) {
            sheet.addAction(UIAlertAction(title: v.title.isEmpty ? v.url : v.title, style: .default) { [weak self] _ in
                if let u = URL(string: v.url) { self?.web.load(URLRequest(url: u)) }
            })
        }
        sheet.addAction(UIAlertAction(title: "Close", style: .cancel))
        sheet.popoverPresentationController?.sourceView = menuButton
        present(sheet, animated: true)
    }

    private func about() {
        let a = UIAlertController(title: "Wisp", message: "A private web browser. Nothing from browsing is kept unless you ask.", preferredStyle: .alert)
        a.addAction(UIAlertAction(title: "OK", style: .default))
        present(a, animated: true)
    }
}
