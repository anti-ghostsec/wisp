// Wisp for iOS: the lists the ☰ menu opens (tabs, history, downloads,
// settings, plugins), as Android's dialogs have them.

import UIKit
import WebKit

class ListScreen: UITableViewController {
    init(title: String) {
        super.init(style: .insetGrouped)
        self.title = title
    }

    required init?(coder: NSCoder) { fatalError() }

    override func viewDidLoad() {
        super.viewDidLoad()
        navigationItem.rightBarButtonItem = UIBarButtonItem(barButtonSystemItem: .done, target: self, action: #selector(done))
    }

    @objc func done() { dismiss(animated: true) }

    func cell(_ style: UITableViewCell.CellStyle = .subtitle) -> UITableViewCell {
        let c = UITableViewCell(style: style, reuseIdentifier: nil)
        c.textLabel?.numberOfLines = 2
        c.detailTextLabel?.textColor = .secondaryLabel
        return c
    }

    func toggle(_ on: Bool, _ changed: @escaping (Bool) -> Void) -> UISwitch {
        let s = UISwitch()
        s.isOn = on
        s.addAction(UIAction { [weak s] _ in changed(s?.isOn ?? false) }, for: .valueChanged)
        return s
    }
}

// ---- tabs ----

final class TabsViewController: ListScreen {
    private weak var browser: BrowserViewController?

    init(browser: BrowserViewController) {
        self.browser = browser
        super.init(title: "Tabs")
    }

    required init?(coder: NSCoder) { fatalError() }

    override func viewDidLoad() {
        super.viewDidLoad()
        navigationItem.leftBarButtonItem = UIBarButtonItem(title: "New tab", style: .plain, target: self, action: #selector(newTab))
    }

    @objc private func newTab() {
        dismiss(animated: true) { [weak browser] in browser?.newTab() }
    }

    private var tabs: [Tab] { browser?.allTabs ?? [] }

    override func tableView(_ tableView: UITableView, numberOfRowsInSection section: Int) -> Int { tabs.count }

    override func tableView(_ tableView: UITableView, cellForRowAt indexPath: IndexPath) -> UITableViewCell {
        let tab = tabs[indexPath.row]
        let c = cell()
        c.textLabel?.text = (tab === browser?.currentTabItem ? "▸ " : "") + tab.title
        c.detailTextLabel?.text = BrowserViewController.display(tab.url)
        let close = UIButton(type: .system)
        close.setTitle("✕", for: .normal)
        close.titleLabel?.font = .systemFont(ofSize: 20)
        close.frame = CGRect(x: 0, y: 0, width: 44, height: 44)
        close.accessibilityLabel = "Close tab"
        close.addAction(UIAction { [weak self, weak tab] _ in
            guard let self = self, let tab = tab else { return }
            self.browser?.close(tab)
            self.tableView.reloadData()
        }, for: .touchUpInside)
        c.accessoryView = close
        return c
    }

    override func tableView(_ tableView: UITableView, didSelectRowAt indexPath: IndexPath) {
        let tab = tabs[indexPath.row]
        browser?.select(tab)
        dismiss(animated: true)
    }

    override func tableView(_ tableView: UITableView, commit style: UITableViewCell.EditingStyle, forRowAt indexPath: IndexPath) {
        browser?.close(tabs[indexPath.row])
        tableView.reloadData()
    }
}

// ---- history ----

final class HistoryViewController: ListScreen {
    private weak var browser: BrowserViewController?
    private var visits: [Visit] = []
    private let when: DateFormatter = {
        let f = DateFormatter()
        f.dateStyle = .short
        f.timeStyle = .short
        return f
    }()

    init(browser: BrowserViewController) {
        self.browser = browser
        super.init(title: "History")
    }

    required init?(coder: NSCoder) { fatalError() }

    override func viewDidLoad() {
        super.viewDidLoad()
        navigationItem.leftBarButtonItem = UIBarButtonItem(title: "Clear history", style: .plain, target: self, action: #selector(clear))
        DispatchQueue.global().async {
            let v = Array(((try? WispCore.shared.history()) ?? []).prefix(500))
            DispatchQueue.main.async {
                self.visits = v
                self.tableView.reloadData()
            }
        }
    }

    @objc private func clear() {
        try? WispCore.shared.clearHistory()
        visits = []
        tableView.reloadData()
    }

    override func tableView(_ tableView: UITableView, numberOfRowsInSection section: Int) -> Int { max(visits.count, 1) }

    override func tableView(_ tableView: UITableView, cellForRowAt indexPath: IndexPath) -> UITableViewCell {
        let c = cell()
        guard !visits.isEmpty else {
            c.textLabel?.text = WispCore.bool("save_history", false) ? "No history yet" : "History is off: turn on Save history in Settings"
            c.textLabel?.textColor = .secondaryLabel
            c.selectionStyle = .none
            return c
        }
        let v = visits[indexPath.row]
        c.textLabel?.text = v.title.isEmpty ? v.url : v.title
        c.detailTextLabel?.text = when.string(from: Date(timeIntervalSince1970: TimeInterval(v.last))) + "  " + v.url
        return c
    }

    override func tableView(_ tableView: UITableView, didSelectRowAt indexPath: IndexPath) {
        guard !visits.isEmpty, let u = URL(string: visits[indexPath.row].url) else { return }
        dismiss(animated: true) { [weak browser] in browser?.openTab(u, focus: true) }
    }
}

// ---- downloads ----

final class DownloadsViewController: ListScreen {
    private var files: [URL] = []
    private var timer: Timer?

    init() { super.init(title: "Downloads") }

    required init?(coder: NSCoder) { fatalError() }

    override func viewDidLoad() {
        super.viewDidLoad()
        reload()
        timer = Timer.scheduledTimer(withTimeInterval: 1, repeats: true) { [weak self] _ in
            if Downloads.running > 0 { self?.reload() }
        }
    }

    override func viewDidDisappear(_ animated: Bool) {
        super.viewDidDisappear(animated)
        timer?.invalidate()
    }

    private func reload() {
        files = Downloads.files()
        tableView.reloadData()
    }

    override func numberOfSections(in tableView: UITableView) -> Int { 2 }

    override func tableView(_ tableView: UITableView, titleForHeaderInSection section: Int) -> String? {
        section == 0 ? (Downloads.jobs.isEmpty ? nil : "Now") : "Kept in Wisp"
    }

    override func tableView(_ tableView: UITableView, titleForFooterInSection section: Int) -> String? {
        section == 1 ? "Only Wisp can read these, and Wipe deletes them. Tap one to open it in another app or save it to Files." : nil
    }

    override func tableView(_ tableView: UITableView, numberOfRowsInSection section: Int) -> Int {
        section == 0 ? Downloads.jobs.count : max(files.count, 1)
    }

    override func tableView(_ tableView: UITableView, cellForRowAt indexPath: IndexPath) -> UITableViewCell {
        let c = cell()
        if indexPath.section == 0 {
            let job = Downloads.jobs[indexPath.row]
            c.textLabel?.text = job.name
            if let why = job.failed {
                c.detailTextLabel?.text = "Failed: \(why)"
            } else if let p = job.progress, p.totalUnitCount > 0 {
                c.detailTextLabel?.text = "\(Int(p.fractionCompleted * 100))% of " + ByteCountFormatter.string(fromByteCount: p.totalUnitCount, countStyle: .file)
            } else {
                c.detailTextLabel?.text = "Downloading…"
            }
            c.selectionStyle = .none
            return c
        }
        guard !files.isEmpty else {
            c.textLabel?.text = "No downloads"
            c.textLabel?.textColor = .secondaryLabel
            c.selectionStyle = .none
            return c
        }
        let f = files[indexPath.row]
        c.textLabel?.text = f.lastPathComponent
        let size = (try? f.resourceValues(forKeys: [.fileSizeKey]).fileSize).map { ByteCountFormatter.string(fromByteCount: Int64($0), countStyle: .file) } ?? ""
        c.detailTextLabel?.text = size
        return c
    }

    override func tableView(_ tableView: UITableView, didSelectRowAt indexPath: IndexPath) {
        guard indexPath.section == 1, !files.isEmpty else { return }
        let share = UIActivityViewController(activityItems: [files[indexPath.row]], applicationActivities: nil)
        share.popoverPresentationController?.sourceView = tableView.cellForRow(at: indexPath)
        present(share, animated: true)
    }

    override func tableView(_ tableView: UITableView, canEditRowAt indexPath: IndexPath) -> Bool {
        indexPath.section == 1 && !files.isEmpty
    }

    override func tableView(_ tableView: UITableView, commit style: UITableViewCell.EditingStyle, forRowAt indexPath: IndexPath) {
        try? FileManager.default.removeItem(at: files[indexPath.row])
        reload()
    }
}

// ---- settings ----

final class SettingsViewController: ListScreen {
    init() { super.init(title: "Settings") }

    required init?(coder: NSCoder) { fatalError() }

    override func numberOfSections(in tableView: UITableView) -> Int { 2 }

    override func tableView(_ tableView: UITableView, numberOfRowsInSection section: Int) -> Int {
        section == 0 ? Setting.all.count : 1
    }

    override func tableView(_ tableView: UITableView, titleForFooterInSection section: Int) -> String? {
        section == 0
            ? "Cross-site cookies and trackers are always blocked here (WebKit's Intelligent Tracking Prevention). Keep cookies and site data takes effect when Wisp next starts."
            : "Off: what's on screen is covered when you leave Wisp, so the app switcher's picture of it shows nothing."
    }

    override func tableView(_ tableView: UITableView, cellForRowAt indexPath: IndexPath) -> UITableViewCell {
        let c = cell(.default)
        c.selectionStyle = .none
        if indexPath.section == 1 {
            c.textLabel?.text = "Show Wisp in the app switcher"
            c.accessoryView = toggle(AppleSettings.screenshots) { AppleSettings.screenshots = $0 }
            return c
        }
        let s = Setting.all[indexPath.row]
        c.textLabel?.text = s.label
        c.accessoryView = toggle(WispCore.bool(s.key, s.fallback)) { [weak self] on in
            if let why = WispCore.set([s.key: on]) {
                let a = UIAlertController(title: nil, message: why, preferredStyle: .alert)
                a.addAction(UIAlertAction(title: "OK", style: .default))
                self?.present(a, animated: true)
            }
            if s.key == "save_history" && !on { try? WispCore.shared.clearHistory() }
        }
        return c
    }
}

// ---- plugins ----

final class PluginsViewController: ListScreen {
    init() { super.init(title: "Plugins") }

    required init?(coder: NSCoder) { fatalError() }

    private var plugins: [Plugin] { PluginHost.shared.plugins }

    override func tableView(_ tableView: UITableView, numberOfRowsInSection section: Int) -> Int { plugins.count }

    override func tableView(_ tableView: UITableView, titleForFooterInSection section: Int) -> String? {
        "Reload pages to apply. Only the plugins that come with Wisp run here."
    }

    override func tableView(_ tableView: UITableView, cellForRowAt indexPath: IndexPath) -> UITableViewCell {
        let p = plugins[indexPath.row]
        let c = cell()
        c.selectionStyle = .none
        c.textLabel?.text = p.name
        c.detailTextLabel?.text = p.description
        c.detailTextLabel?.numberOfLines = 0
        c.accessoryView = toggle(p.info.enabled) { on in PluginHost.shared.setEnabled(p.id, on) }
        return c
    }
}
