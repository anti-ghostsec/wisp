// wisp-core on macOS and iOS: the same Rust core as Wisp for Android and
// the desktop (settings, the vault, history, sync, plugins), through the
// same UniFFI bindings (android/rust), generated for Swift by
// apple/build-apple.sh.

import Foundation

/// What the core asks of the app: its HTTP (sync), sent with nothing kept:
/// no cookies, no cache, no credentials stored.
final class AppleHost: Host {
    weak var core: Core?
    private let session: URLSession = {
        let c = URLSessionConfiguration.ephemeral
        c.httpCookieStorage = nil
        c.httpShouldSetCookies = false
        c.urlCache = nil
        c.urlCredentialStorage = nil
        c.requestCachePolicy = .reloadIgnoringLocalCacheData
        return URLSession(configuration: c)
    }()

    func http(id: UInt64, method: String, url: String, body: String?) {
        guard let u = URL(string: url), u.scheme == "https" else {
            core?.httpDone(id: id, status: 0, body: Data(), error: "not an https address")
            return
        }
        var r = URLRequest(url: u)
        r.httpMethod = method
        if let body = body {
            r.httpBody = Data(body.utf8)
            r.setValue("application/json", forHTTPHeaderField: "Content-Type")
        }
        session.dataTask(with: r) { [weak self] data, response, error in
            let status = UInt16(clamping: (response as? HTTPURLResponse)?.statusCode ?? 0)
            self?.core?.httpDone(id: id, status: status, body: data ?? Data(), error: error?.localizedDescription)
        }.resume()
    }
}

enum WispCore {
    /// The one core of the app, started on first use.
    static let shared: Core = {
        let fm = FileManager.default
        let support = fm.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0].appendingPathComponent("Wisp")
        let caches = fm.urls(for: .cachesDirectory, in: .userDomainMask)[0].appendingPathComponent("Wisp")
        let config = support.appendingPathComponent("config")
        let data = support.appendingPathComponent("data")
        for dir in [config, data, caches] {
            try? fm.createDirectory(at: dir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        }
        let plugins = Bundle.main.resourceURL?.appendingPathComponent("plugins").path ?? ""
        let host = AppleHost()
        let core = Core(configDir: config.path, dataDir: data.path, cacheDir: caches.path, pluginDir: plugins, host: host)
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

    /// Change some settings (saved by the core).
    static func set(_ changes: [String: Any]) {
        guard let data = try? JSONSerialization.data(withJSONObject: changes), let json = String(data: data, encoding: .utf8) else { return }
        try? shared.setConfig(changes: json)
    }

    static func bool(_ key: String, _ fallback: Bool) -> Bool {
        config()[key] as? Bool ?? fallback
    }
}
