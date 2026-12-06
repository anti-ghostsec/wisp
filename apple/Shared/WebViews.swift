// The web views Wisp makes on macOS and iOS (WebKit's WKWebView: on iOS the
// only engine Apple allows), set up as Wisp's are elsewhere: a private
// session by default (nothing from browsing kept), the plugins' scripts,
// styles and blockers, the security level, the route, tracking parameters
// taken off links, and addresses typed into the bar resolved by the core.

import Foundation
import WebKit

enum WebViews {
    /// One store for every tab: in memory unless Keep cookies and site
    /// data is on (it takes effect at the next start), so a private
    /// session leaves nothing behind.
    static let store: WKWebsiteDataStore = {
        let s: WKWebsiteDataStore = WispCore.bool("persistent_profile", false) ? .default() : .nonPersistent()
        Proxy.apply(to: s)
        return s
    }()

    /// Whether pages can load now: on the Tor route, only through its
    /// proxy, never around it.
    static var routeBlocked: Bool { AppleSettings.route == .socks && !Proxy.supported }

    static func configuration() -> WKWebViewConfiguration {
        let c = WKWebViewConfiguration()
        c.websiteDataStore = store
        c.userContentController = PluginHost.shared.content
        c.setURLSchemeHandler(PluginHost.shared, forURLScheme: PluginHost.scheme)
        c.defaultWebpagePreferences = preferences()
        #if os(iOS)
        c.allowsInlineMediaPlayback = true
        c.mediaTypesRequiringUserActionForPlayback = .all
        c.dataDetectorTypes = []
        #endif
        return c
    }

    /// The security level and the JavaScript setting, for a page about to load.
    static func preferences() -> WKWebpagePreferences {
        let p = WKWebpagePreferences()
        let level = AppleSettings.level
        p.allowsContentJavaScript = level != .safest && WispCore.bool("javascript", true)
        if #available(iOS 16.0, macOS 13.0, *) {
            p.isLockdownModeEnabled = level != .standard
        }
        return p
    }

    /// What to load for text typed into the address bar: an address, or a
    /// search with the search engine set.
    static func resolve(_ text: String) -> URL? {
        let resolved = (try? WispCore.shared.resolveInput(text: text)) ?? text
        return URL(string: cleaned(resolved))
    }

    /// `url` without tracking parameters (unless that's turned off).
    static func cleaned(_ url: String) -> String {
        guard WispCore.bool("strip_tracking_params", true) else { return url }
        return stripTracking(url: url) ?? url
    }

    /// The address to load in place of `url` in a main frame, if any:
    /// without tracking parameters, and over HTTPS when HTTPS only is on.
    static func replacement(for url: URL) -> URL? {
        var s = url.absoluteString
        if url.scheme == "http" && WispCore.bool("https_only", true) {
            s = "https" + s.dropFirst(4)
        }
        s = cleaned(s)
        return s == url.absoluteString ? nil : URL(string: s)
    }

    static func isWeb(_ url: URL?) -> Bool { url?.scheme == "https" || url?.scheme == "http" }

    /// Clear cookies, site data and history, as Wisp does elsewhere.
    static func clearEverything(_ done: @escaping () -> Void) {
        try? WispCore.shared.clearHistory()
        store.removeData(ofTypes: WKWebsiteDataStore.allWebsiteDataTypes(), modifiedSince: .distantPast, completionHandler: done)
    }

    /// Cookies and site data only (a new route: nothing of the old one goes along).
    static func clearSiteData(_ done: @escaping () -> Void) {
        store.removeData(ofTypes: WKWebsiteDataStore.allWebsiteDataTypes(), modifiedSince: .distantPast, completionHandler: done)
    }

    /// A short description of the page's address for a tab or title.
    static func label(title: String?, url: URL?) -> String {
        if let t = title, !t.isEmpty { return t }
        if let u = url, u.absoluteString != "about:blank" { return u.host ?? u.absoluteString }
        return "New tab"
    }
}
