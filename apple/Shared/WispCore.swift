// wisp-core on macOS and iOS: the same Rust core as Wisp for Android and
// the desktop (settings, the vault, history, sync, plugins), through the
// same UniFFI bindings (android/rust), generated for Swift by
// apple/build-apple.sh.

import Foundation

/// What the core asks of the app: its HTTP (sync), sent with nothing kept:
/// no cookies, no cache, no credentials stored. Along the route, as pages.
final class AppleHost: Host {
    weak var core: Core?
    private let lock = NSLock()
    private var session: URLSession?
    private var sessionRoute = ""

    private func current() -> URLSession {
        lock.lock()
        defer { lock.unlock() }
        let route = AppleSettings.route.rawValue + AppleSettings.proxy
        if let s = session, sessionRoute == route { return s }
        let c = URLSessionConfiguration.ephemeral
        c.httpCookieStorage = nil
        c.httpShouldSetCookies = false
        c.urlCache = nil
        c.urlCredentialStorage = nil
        c.requestCachePolicy = .reloadIgnoringLocalCacheData
        Proxy.apply(to: c)
        session?.finishTasksAndInvalidate()
        let s = URLSession(configuration: c)
        session = s
        sessionRoute = route
        return s
    }

    func http(id: UInt64, method: String, url: String, body: String?) {
        guard let u = URL(string: url), u.scheme == "https" else {
            core?.httpDone(id: id, status: 0, body: Data(), error: "not an https address")
            return
        }
        // Never around the proxy: on the Tor route without a proxy this
        // system can use, nothing goes out.
        if AppleSettings.route == .socks && !Proxy.supported {
            core?.httpDone(id: id, status: 0, body: Data(), error: "the Tor route needs iOS 17 or macOS 14")
            return
        }
        var r = URLRequest(url: u)
        r.httpMethod = method
        if let body = body {
            r.httpBody = Data(body.utf8)
            r.setValue("application/json", forHTTPHeaderField: "Content-Type")
        }
        current().dataTask(with: r) { [weak self] data, response, error in
            let status = UInt16(clamping: (response as? HTTPURLResponse)?.statusCode ?? 0)
            self?.core?.httpDone(id: id, status: status, body: data ?? Data(), error: error?.localizedDescription)
        }.resume()
    }
}

enum WispCore {
    static let supportDir = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0].appendingPathComponent("Wisp")
    static let cachesDir = FileManager.default.urls(for: .cachesDirectory, in: .userDomainMask)[0].appendingPathComponent("Wisp")

    /// The one core of the app, started on first use.
    static let shared: Core = {
        let fm = FileManager.default
        let config = supportDir.appendingPathComponent("config")
        let data = supportDir.appendingPathComponent("data")
        for dir in [config, data, cachesDir] {
            try? fm.createDirectory(at: dir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        }
        let plugins = Bundle.main.resourceURL?.appendingPathComponent("plugins").path ?? ""
        let host = AppleHost()
        let core = Core(configDir: config.path, dataDir: data.path, cacheDir: cachesDir.path, pluginDir: plugins, host: host)
        host.core = core
        return core
    }()

    /// The settings, as config.json has them.
    static func config() -> [String: Any] {
        guard let json = try? shared.configJson(), let obj = try? JSONSerialization.jsonObject(with: Data(json.utf8)) as? [String: Any] else {
            return [:]
        }
        return obj
    }

    /// Change some settings (saved by the core); why not, if it refused.
    @discardableResult
    static func set(_ changes: [String: Any]) -> String? {
        guard let data = try? JSONSerialization.data(withJSONObject: changes), let json = String(data: data, encoding: .utf8) else { return nil }
        do {
            try shared.setConfig(changes: json)
            return nil
        } catch {
            return PluginHost.message(error)
        }
    }

    static func bool(_ key: String, _ fallback: Bool) -> Bool {
        config()[key] as? Bool ?? fallback
    }

    /// The start page, if one is set; otherwise tabs start empty.
    static var home: URL? {
        let h = config()["homepage"] as? String ?? ""
        guard let u = URL(string: h), u.scheme == "https" || u.scheme == "http" else { return nil }
        return u
    }

    /// Run `work` off the main thread, then `done` with why it failed (nil
    /// if it didn't) on it.
    static func background(_ work: @escaping () throws -> Void, _ done: @escaping (String?) -> Void) {
        DispatchQueue.global(qos: .userInitiated).async {
            var why: String?
            do { try work() } catch { why = PluginHost.message(error) }
            DispatchQueue.main.async { done(why) }
        }
    }
}

/// The settings under ☰ → More → Settings, as on Android.
struct Setting {
    let label: String
    let key: String
    let fallback: Bool
    let restart: Bool

    static let all = [
        Setting(label: "HTTPS only", key: "https_only", fallback: true, restart: false),
        Setting(label: "Remove tracking parameters", key: "strip_tracking_params", fallback: true, restart: false),
        Setting(label: "JavaScript", key: "javascript", fallback: true, restart: false),
        Setting(label: "Save history", key: "save_history", fallback: false, restart: false),
        Setting(label: "Reopen tabs", key: "restore_tabs", fallback: false, restart: false),
        Setting(label: "Keep cookies and site data", key: "persistent_profile", fallback: false, restart: true),
    ]
}
