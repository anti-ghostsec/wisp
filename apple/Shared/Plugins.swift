// Wisp's plugins on macOS and iOS, run as desktop Wisp runs them (it's
// WebKit there too): each plugin's scripts in a world of its own with the
// `wisp` API, its style sheets, its content-blocker rules, and its pages at
// wisp-plugin://<id>/<file>. Calls that keep data (storage, session values,
// synced bookmarks and logins) go to wisp-core, which scopes them by the
// address of the frame that asked, as WebKit reports it (never what the
// page says), so a web page gets only its own site's logins. VidGrab, which
// runs a program on the computer, isn't among them.

import Foundation
import WebKit

/// What plugins can ask of the browser around them.
protocol PluginUI: AnyObject {
    func openTab(_ url: URL, focus: Bool)
    func go(_ url: URL)
    /// { url, title } of the current tab.
    func currentTab() -> [String: Any]
    func notify(_ title: String, _ body: String)
    func copy(_ text: String, secret: Bool)
    /// Plugins were turned on or off: menus, toolbars and colours again.
    func pluginsChanged()
}

struct ContentScript {
    var matches: [String] = []
    var excludes: [String] = []
    var js: [String] = []
    var css: [String] = []
    var atStart = false
    var allFrames = false
    var pageWorld = false
}

final class Plugin {
    let id: String
    let name: String
    let description: String
    let dir: URL
    let scripts: [ContentScript]
    let blocklists: [String]
    var info: PluginInfo

    init?(dir: URL, info: PluginInfo) {
        guard let data = try? Data(contentsOf: dir.appendingPathComponent("plugin.json")),
              let m = try? JSONSerialization.jsonObject(with: data) as? [String: Any] else { return nil }
        self.dir = dir
        self.info = info
        id = info.id
        name = info.name
        description = info.description
        blocklists = m["blocklists"] as? [String] ?? []
        scripts = (m["content_scripts"] as? [[String: Any]] ?? []).map { s in
            var c = ContentScript()
            c.matches = s["matches"] as? [String] ?? []
            c.excludes = s["exclude_matches"] as? [String] ?? []
            c.js = s["js"] as? [String] ?? []
            c.css = s["css"] as? [String] ?? []
            c.atStart = (s["run_at"] as? String) == "document_start"
            c.allFrames = s["all_frames"] as? Bool ?? false
            c.pageWorld = (s["world"] as? String) == "page"
            return c
        }
    }

    var world: WKContentWorld { .world(name: "wisp-plugin-" + id) }
    var handler: String { "wisp_" + id.replacingOccurrences(of: "-", with: "_") }
    var pagePrefix: String { "wisp-plugin://\(id)/" }

    /// A file of the plugin, never outside its folder.
    func file(_ path: String) -> URL? {
        let clean = path.split(separator: "/").filter { $0 != ".." && $0 != "." && !$0.isEmpty }.joined(separator: "/")
        guard !clean.isEmpty else { return nil }
        let url = dir.appendingPathComponent(clean).standardizedFileURL
        guard url.path.hasPrefix(dir.standardizedFileURL.path + "/") else { return nil }
        return url
    }

    func read(_ path: String) -> String? {
        file(path).flatMap { try? String(contentsOf: $0, encoding: .utf8) }
    }
}

final class PluginHost: NSObject, WKScriptMessageHandlerWithReply, WKURLSchemeHandler {
    static let shared = PluginHost()
    static let scheme = "wisp-plugin"

    weak var ui: PluginUI?
    /// One for every tab, so a plugin turned on or off reaches them all.
    let content = WKUserContentController()
    private(set) var plugins: [Plugin] = []
    private var rules: [String: WKContentRuleList] = [:]
    private var handlers: Set<String> = []
    private let work = DispatchQueue(label: "wisp.plugins", attributes: .concurrent)

    private var ready = false
    private var waiting: [() -> Void] = []

    /// Run `f` once the plugins' blockers are compiled and their scripts in
    /// place, so the first pages don't load without them.
    func whenReady(_ f: @escaping () -> Void) {
        if ready { f() } else { waiting.append(f) }
    }

    func start() {
        let base = Bundle.main.resourceURL?.appendingPathComponent("plugins")
        let infos = (try? WispCore.shared.plugins()) ?? []
        plugins = infos.compactMap { info in
            base.flatMap { Plugin(dir: $0.appendingPathComponent(info.id), info: info) }
        }
        compileRules {
            self.apply()
            self.ready = true
            let w = self.waiting
            self.waiting = []
            w.forEach { $0() }
        }
    }

    var enabled: [Plugin] { plugins.filter { $0.info.enabled } }

    func get(_ id: String) -> Plugin? { plugins.first { $0.id == id } }

    /// Whether Wisp itself is dark because of a plugin (Dark Mode).
    var wantsDark: Bool { enabled.contains { $0.info.colorScheme == "dark" } }

    func setEnabled(_ id: String, _ on: Bool) {
        try? WispCore.shared.setPluginEnabled(id: id, enabled: on)
        let infos = (try? WispCore.shared.plugins()) ?? []
        for p in plugins {
            if let i = infos.first(where: { $0.id == p.id }) { p.info = i }
        }
        apply()
        ui?.pluginsChanged()
    }

    // ---- scripts, styles and rules ----

    private func compileRules(_ done: @escaping () -> Void) {
        guard let store = WKContentRuleListStore.default() else { return done() }
        let group = DispatchGroup()
        for p in plugins {
            for (i, list) in p.blocklists.enumerated() {
                guard let json = p.read(list) else { continue }
                let name = "wisp-\(p.id)-\(i)"
                group.enter()
                store.compileContentRuleList(forIdentifier: name, encodedContentRuleList: json) { compiled, _ in
                    DispatchQueue.main.async {
                        if let compiled = compiled { self.rules[name] = compiled }
                        group.leave()
                    }
                }
            }
        }
        group.notify(queue: .main, execute: done)
    }

    /// Every enabled plugin's scripts, styles and rules, in place of the
    /// last ones. Pages pick them up as they load.
    func apply() {
        content.removeAllUserScripts()
        content.removeAllContentRuleLists()
        for p in enabled {
            if !handlers.contains(p.handler) {
                content.addScriptMessageHandler(self, contentWorld: p.world, name: p.handler)
                handlers.insert(p.handler)
            }
            install(p)
            for (name, list) in rules where name.hasPrefix("wisp-\(p.id)-") {
                content.add(list)
            }
        }
    }

    private func install(_ p: Plugin) {
        var preludeAdded = false
        for s in p.scripts {
            let time: WKUserScriptInjectionTime = s.atStart ? .atDocumentStart : .atDocumentEnd
            let test = Self.matchTest(s.matches, s.excludes)
            if !s.pageWorld && !s.js.isEmpty && !preludeAdded {
                content.addUserScript(WKUserScript(source: prelude(p), injectionTime: .atDocumentStart, forMainFrameOnly: false, in: p.world))
                preludeAdded = true
            }
            for file in s.js {
                guard let src = p.read(file) else { continue }
                // Only on the addresses the plugin asks for (WebKit on
                // Apple's systems has no list of them for a script).
                let wrapped = "if (\(test)) {\n\(src)\n}\n//# sourceURL=\(p.pagePrefix)\(file)"
                content.addUserScript(WKUserScript(source: wrapped, injectionTime: time, forMainFrameOnly: !s.allFrames,
                                                   in: s.pageWorld ? .page : p.world))
            }
            for file in s.css {
                guard let css = p.read(file), let quoted = Self.json(css) else { continue }
                // A style sheet of its own, added from a world pages can't see.
                let js = """
                if (\(test)) {
                  const add = () => {
                    const s = document.createElement("style");
                    s.textContent = \(quoted);
                    (document.head || document.documentElement).appendChild(s);
                  };
                  if (document.documentElement) add(); else document.addEventListener("DOMContentLoaded", add, { once: true });
                }
                """
                content.addUserScript(WKUserScript(source: js, injectionTime: time, forMainFrameOnly: !s.allFrames, in: .world(name: "wisp-styles")))
            }
        }
    }

    /// A JavaScript test of `location.href` against match patterns
    /// (`*://*/*`, `https://www.youtube.com/*`, `wisp-plugin://passwords/*`).
    static func matchTest(_ matches: [String], _ excludes: [String]) -> String {
        func regex(_ pattern: String) -> String {
            if pattern == "<all_urls>" { return "^(https?|wisp-plugin)://" }
            var out = "^"
            for ch in pattern {
                switch ch {
                case "*": out += ".*"
                case ".", "?", "+", "(", ")", "[", "]", "{", "}", "^", "$", "|", "\\", "/": out += "\\" + String(ch)
                default: out.append(ch)
                }
            }
            // `*://` means http or https only.
            out = out.replacingOccurrences(of: "^.*:\\/\\/", with: "^https?:\\/\\/")
            return out + "$"
        }
        let yes = matches.isEmpty ? "false" : matches.map { "/\(regex($0))/.test(location.href)" }.joined(separator: " || ")
        let no = excludes.map { "/\(regex($0))/.test(location.href)" }.joined(separator: " || ")
        return no.isEmpty ? "(\(yes))" : "(\(yes)) && !(\(no))"
    }

    static func json(_ value: Any) -> String? {
        guard let data = try? JSONSerialization.data(withJSONObject: [value]), let s = String(data: data, encoding: .utf8) else { return nil }
        return String(s.dropFirst().dropLast())
    }

    /// The `wisp` API in the plugin's world, as desktop Wisp has it.
    private func prelude(_ p: Plugin) -> String {
        let meta = Self.json(["id": p.id, "name": p.name]) ?? "{}"
        return """
        (() => {
          if (globalThis.wisp) return;
          const handler = window.webkit && window.webkit.messageHandlers[\(Self.json(p.handler) ?? "\"\"")];
          const call = async (op, args = {}) => {
            if (!handler) throw new Error("wisp API unavailable");
            return handler.postMessage({ op, args });
          };
          const listeners = {};
          const handlers = [];
          const store = (prefix) => Object.freeze({
            get: (key) => call(prefix + ".get", { key }),
            set: (key, value) => call(prefix + ".set", { key, value }),
            remove: (key) => call(prefix + ".remove", { key }),
            keys: () => call(prefix + ".keys"),
          });
          const no = (what) => () => Promise.reject(new Error(what + " isn't available on this system"));
          globalThis.wisp = Object.freeze({
            plugin: Object.freeze(\(meta)),
            browser: Object.freeze({ gpuCompositing: true }),
            storage: store("storage"),
            session: store("session"),
            sync: Object.freeze({
              list: (prefix) => call("sync.list", { prefix }),
              add: (entry) => call("sync.add", { entry }),
              update: (id, fields) => call("sync.update", { id, fields }),
              remove: (id) => call("sync.remove", { id }),
              move: (id, target, after = false) => call("sync.move", { id, target, after }),
              status: () => call("sync.status"),
            }),
            runtime: Object.freeze({ sendMessage: no("runtime.sendMessage"), broadcast: (message) => call("runtime.broadcast", { message }) }),
            onMessage: (fn) => { handlers.push(fn); },
            native: Object.freeze({ post: no("native"), close: no("native") }),
            action: Object.freeze({ setBadge: () => Promise.resolve(null) }),
            downloads: Object.freeze({ start: (url) => call("downloads.start", { url }) }),
            cookies: Object.freeze({ netscape: no("cookies.netscape") }),
            openPath: no("openPath"),
            clipboard: Object.freeze({ write: (text, { secret = false } = {}) => call("clipboard.write", { text: String(text), secret: !!secret }) }),
            tabs: Object.freeze({
              open: (url) => call("tabs.open", { url }),
              current: () => call("tabs.current"),
              go: (url) => call("tabs.go", { url }),
            }),
            notify: (title, body = "") => call("notify", { title, body }),
            log: (...parts) => call("log", { message: parts.map(String).join(" ") }),
            on: (type, fn) => { (listeners[type] = listeners[type] || []).push(fn); },
            _handle: async (message) => {
              for (const fn of handlers) { const r = await fn(message); if (r !== undefined) return r; }
              return null;
            },
            _emit: (type, data) => {
              for (const fn of listeners[type] || []) { try { fn(data); } catch (e) { console.error(e); } }
            },
          });
        })();
        """
    }

    // ---- calls from plugins ----

    func userContentController(_ controller: WKUserContentController, didReceive message: WKScriptMessage,
                               replyHandler: @escaping (Any?, String?) -> Void) {
        guard let p = plugins.first(where: { $0.handler == message.name && $0.info.enabled }),
              let msg = message.body as? [String: Any], let op = msg["op"] as? String else {
            return replyHandler(nil, "bad message")
        }
        let args = msg["args"] as? [String: Any] ?? [:]
        // Which page asked, from WebKit: the frame's own address.
        let page = message.frameInfo.request.url?.absoluteString ?? message.webView?.url?.absoluteString
        let ownPage = page?.hasPrefix(p.pagePrefix) ?? false
        let argsJSON = (try? JSONSerialization.data(withJSONObject: args)).flatMap { String(data: $0, encoding: .utf8) } ?? "{}"
        work.async {
            do {
                if let value = try WispCore.shared.pluginCall(id: p.id, op: op, args: argsJSON, pageUrl: page, ownPage: ownPage) {
                    let parsed = try? JSONSerialization.jsonObject(with: Data(value.utf8), options: [.fragmentsAllowed])
                    DispatchQueue.main.async { replyHandler(parsed is NSNull ? nil : parsed, nil) }
                } else {
                    DispatchQueue.main.async {
                        do { replyHandler(try self.hostCall(p, op, args, ownPage: ownPage), nil) } catch { replyHandler(nil, "\(error)") }
                    }
                }
            } catch {
                DispatchQueue.main.async { replyHandler(nil, Self.message(error)) }
            }
        }
    }

    struct Refused: Error, CustomStringConvertible { let description: String }

    private func hostCall(_ p: Plugin, _ op: String, _ args: [String: Any], ownPage: Bool) throws -> Any? {
        func need(_ perm: String) throws {
            guard p.info.permissions.contains(perm) else { throw Refused(description: "plugin '\(p.id)' lacks the \"\(perm)\" permission") }
        }
        func web(_ key: String) throws -> URL {
            guard let s = args[key] as? String, let u = URL(string: s), u.scheme == "https" || u.scheme == "http" else {
                throw Refused(description: "\(op) only accepts http(s) URLs")
            }
            return u
        }
        switch op {
        case "tabs.open":
            try need("tabs")
            guard let s = args["url"] as? String, let u = URL(string: s) else { throw Refused(description: "missing \"url\"") }
            let own = s.hasPrefix(p.pagePrefix)
            guard own || u.scheme == "https" || u.scheme == "http" else {
                throw Refused(description: "tabs.open only accepts http(s) URLs and the plugin's own pages")
            }
            ui?.openTab(u, focus: own)
            return nil
        case "tabs.go":
            try need("tabs")
            ui?.go(try web("url"))
            return nil
        case "tabs.current":
            try need("tabs")
            return ui?.currentTab()
        case "clipboard.write":
            try need("clipboard")
            ui?.copy(args["text"] as? String ?? "", secret: args["secret"] as? Bool ?? false)
            return nil
        case "notify":
            try need("notifications")
            ui?.notify(args["title"] as? String ?? p.name, args["body"] as? String ?? "")
            return nil
        case "downloads.start":
            try need("downloads")
            ui?.openTab(try web("url"), focus: false)
            return nil
        case "runtime.broadcast":
            return nil
        case "log":
            return nil
        default:
            throw Refused(description: "unknown wisp API call \"\(op)\"")
        }
    }

    static func message(_ error: Error) -> String {
        if let e = error as? WispError {
            switch e {
            case .Failed(let m): return m
            }
        }
        return "\(error)"
    }

    /// Send event `type` to plugin `id`'s scripts in `web`.
    func emit(_ id: String, in web: WKWebView?, _ type: String, _ data: [String: Any]) {
        guard let p = get(id), p.info.enabled, let web = web else { return }
        web.callAsyncJavaScript("globalThis.wisp && globalThis.wisp._emit(t, d)", arguments: ["t": type, "d": data],
                                in: nil, in: p.world, completionHandler: nil)
    }

    // ---- wisp-plugin://<id>/<file> ----

    func webView(_ webView: WKWebView, start task: WKURLSchemeTask) {
        guard let url = task.request.url, let id = url.host, let p = get(id), p.info.enabled,
              let file = p.file(url.path), let data = try? Data(contentsOf: file) else {
            task.didFailWithError(URLError(.fileDoesNotExist))
            return
        }
        let types = ["html": "text/html", "js": "text/javascript", "css": "text/css", "svg": "image/svg+xml",
                     "json": "application/json", "png": "image/png"]
        let mime = types[file.pathExtension.lowercased()] ?? "application/octet-stream"
        let headers = ["Content-Type": mime + (mime.hasPrefix("text/") ? "; charset=utf-8" : ""),
                       "Content-Length": String(data.count)]
        let response = HTTPURLResponse(url: url, statusCode: 200, httpVersion: "HTTP/1.1", headerFields: headers)!
        task.didReceive(response)
        task.didReceive(data)
        task.didFinish()
    }

    func webView(_ webView: WKWebView, stop task: WKURLSchemeTask) {}
}
