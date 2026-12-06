// What Wisp on Apple's systems keeps beside wisp-core's settings: the
// security level, the route (straight out, or through Tor or another SOCKS
// proxy), the duress password's slow hash, and whether screenshots of Wisp
// are allowed. One small file, readable only by you, in Wisp's own folder.

import CommonCrypto
import Foundation
import Network
import Security
import WebKit

enum Level: String, CaseIterable {
    case standard, safer, safest

    var name: String {
        switch self {
        case .standard: return "Standard"
        case .safer: return "Safer"
        case .safest: return "Safest"
        }
    }

    var detail: String {
        switch self {
        case .standard: return "Everything works, fastest."
        case .safer: return "Lockdown Mode for pages: no JIT compilers (most browser exploits go through them), no WebAssembly, WebGL, PDF previews or rarely used fonts and image formats. Heavy sites are slower. Needs iOS 16 or macOS 13."
        case .safest: return "Also no JavaScript at all. Many sites break."
        }
    }
}

enum Route: String, CaseIterable {
    case direct, socks

    var name: String {
        switch self {
        case .direct: return "Direct"
        case .socks: return "Tor (SOCKS proxy)"
        }
    }
}

enum AppleSettings {
    private static var url: URL { WispCore.supportDir.appendingPathComponent("config/apple.json") }
    private static var cache: [String: Any]?
    private static let lock = NSRecursiveLock()

    private static func load() -> [String: Any] {
        lock.lock()
        defer { lock.unlock() }
        if let c = cache { return c }
        let obj = (try? Data(contentsOf: url)).flatMap { try? JSONSerialization.jsonObject(with: $0) as? [String: Any] } ?? [:]
        cache = obj
        return obj
    }

    static func get(_ key: String) -> Any? { load()[key] }

    static func set(_ key: String, _ value: Any?) {
        lock.lock()
        defer { lock.unlock() }
        var obj = load()
        obj[key] = value
        cache = obj
        guard let data = try? JSONSerialization.data(withJSONObject: obj) else { return }
        try? data.write(to: url, options: [.atomic, .completeFileProtection])
        try? FileManager.default.setAttributes([.posixPermissions: 0o600], ofItemAtPath: url.path)
    }

    static var level: Level {
        get { Level(rawValue: get("level") as? String ?? "") ?? .standard }
        set { set("level", newValue.rawValue) }
    }

    static var route: Route {
        get { Route(rawValue: get("route") as? String ?? "") ?? .direct }
        set { set("route", newValue.rawValue) }
    }

    /// host:port of the SOCKS proxy: Tor's own port unless you change it.
    static var proxy: String {
        get { get("proxy") as? String ?? "127.0.0.1:9050" }
        set { set("proxy", newValue) }
    }

    static var screenshots: Bool {
        get { get("screenshots") as? Bool ?? false }
        set { set("screenshots", newValue) }
    }
}

/// The route's proxy, for pages and for wisp-core's own requests (sync).
enum Proxy {
    static var endpoint: (host: String, port: UInt16)? {
        guard AppleSettings.route == .socks else { return nil }
        let parts = AppleSettings.proxy.split(separator: ":")
        guard parts.count == 2, let port = UInt16(parts[1]) else { return nil }
        return (String(parts[0]), port)
    }

    /// Whether this system can send pages through a proxy (iOS 17, macOS 14).
    static var supported: Bool {
        if #available(iOS 17.0, macOS 14.0, *) { return true }
        return false
    }

    static func apply(to store: WKWebsiteDataStore) {
        if #available(iOS 17.0, macOS 14.0, *) {
            if let e = endpoint, let port = NWEndpoint.Port(rawValue: e.port) {
                store.proxyConfigurations = [ProxyConfiguration(socksv5Proxy: .hostPort(host: NWEndpoint.Host(e.host), port: port))]
            } else {
                store.proxyConfigurations = []
            }
        }
    }

    static func apply(to config: URLSessionConfiguration) {
        if #available(iOS 17.0, macOS 14.0, *) {
            if let e = endpoint, let port = NWEndpoint.Port(rawValue: e.port) {
                config.proxyConfigurations = [ProxyConfiguration(socksv5Proxy: .hostPort(host: NWEndpoint.Host(e.host), port: port))]
            }
        }
    }

    /// Whether something answers at the proxy's address (Tor, Orbot).
    static func check(_ done: @escaping (Bool) -> Void) {
        guard let e = endpoint, let port = NWEndpoint.Port(rawValue: e.port) else { return done(true) }
        let c = NWConnection(host: NWEndpoint.Host(e.host), port: port, using: .tcp)
        var finished = false
        func finish(_ ok: Bool) {
            guard !finished else { return }
            finished = true
            c.cancel()
            DispatchQueue.main.async { done(ok) }
        }
        c.stateUpdateHandler = { state in
            switch state {
            case .ready: finish(true)
            case .failed, .waiting: finish(false)
            default: break
            }
        }
        c.start(queue: .global())
        DispatchQueue.global().asyncAfter(deadline: .now() + 3) { finish(false) }
    }
}

/// A second password that, typed where Wisp asks for its password, wipes
/// everything Wisp keeps on this device and closes it. Only a slow hash of
/// it is kept.
enum Duress {
    private static let rounds: UInt32 = 310_000

    static var isSet: Bool { AppleSettings.get("duress") != nil }

    static func set(_ password: String?) {
        guard let pw = password, !pw.isEmpty else { return AppleSettings.set("duress", nil) }
        let salt = random(16)
        AppleSettings.set("duress", salt.base64EncodedString() + ":" + derive(pw, salt).base64EncodedString())
    }

    /// Slow: off the main thread.
    static func matches(_ password: String) -> Bool {
        guard let kept = AppleSettings.get("duress") as? String else { return false }
        let parts = kept.split(separator: ":").map(String.init)
        guard parts.count == 2, let salt = Data(base64Encoded: parts[0]), let want = Data(base64Encoded: parts[1]) else { return false }
        let got = derive(password, salt)
        guard got.count == want.count else { return false }
        return zip(got, want).reduce(0) { $0 | ($1.0 ^ $1.1) } == 0
    }

    static func random(_ n: Int) -> Data {
        var d = Data(count: n)
        _ = d.withUnsafeMutableBytes { SecRandomCopyBytes(kSecRandomDefault, n, $0.baseAddress!) }
        return d
    }

    private static func derive(_ password: String, _ salt: Data) -> Data {
        var out = Data(count: 32)
        let pw = Array(password.utf8).map { Int8(bitPattern: $0) }
        _ = out.withUnsafeMutableBytes { o in
            salt.withUnsafeBytes { s in
                CCKeyDerivationPBKDF(CCPBKDFAlgorithm(kCCPBKDF2), pw, pw.count,
                                     s.bindMemory(to: UInt8.self).baseAddress, salt.count,
                                     CCPseudoRandomAlgorithm(kCCPRFHmacAlgSHA256), rounds,
                                     o.bindMemory(to: UInt8.self).baseAddress, 32)
            }
        }
        return out
    }

    /// Everything Wisp keeps here, gone: the vault (logins, bookmarks,
    /// history, tabs, sync login), settings, downloads, cookies and site
    /// data. Wisp closes, and starts as new. What's on the sync service
    /// stays there.
    static func wipe() -> Never {
        let fm = FileManager.default
        let gone = [WispCore.supportDir, WispCore.cachesDir, Downloads.folder]
        for dir in gone { try? fm.removeItem(at: dir) }
        let done = DispatchSemaphore(value: 0)
        DispatchQueue.main.async {
            WKWebsiteDataStore.default().removeData(ofTypes: WKWebsiteDataStore.allWebsiteDataTypes(), modifiedSince: .distantPast) {
                done.signal()
            }
        }
        if !Thread.isMainThread { _ = done.wait(timeout: .now() + 3) }
        // WebKit's own caches for the app.
        if let lib = fm.urls(for: .libraryDirectory, in: .userDomainMask).first {
            for sub in ["WebKit", "Caches", "Cookies", "HTTPStorages", "Saved Application State"] {
                try? fm.removeItem(at: lib.appendingPathComponent(sub))
            }
        }
        exit(0)
    }
}
