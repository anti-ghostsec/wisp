// The web views Wisp makes on macOS and iOS (WebKit's WKWebView: on iOS the
// only engine Apple allows), set up as Wisp's are elsewhere: a private
// session by default (nothing from browsing kept), tracking parameters
// taken off links, and addresses typed into the bar resolved by the core.

import Foundation
import WebKit

enum WebViews {
    /// One store for every tab: in memory unless the persistent profile is
    /// on (Settings), so a private session leaves nothing behind.
    static let store: WKWebsiteDataStore = {
        WispCore.bool("persistent_profile", false) ? .default() : .nonPersistent()
    }()

    static func configuration() -> WKWebViewConfiguration {
        let c = WKWebViewConfiguration()
        c.websiteDataStore = store
        if #available(iOS 14.0, macOS 11.0, *) {
            c.defaultWebpagePreferences.allowsContentJavaScript = true
        }
        #if os(iOS)
        c.allowsInlineMediaPlayback = true
        c.mediaTypesRequiringUserActionForPlayback = .all
        c.dataDetectorTypes = []
        #endif
        return c
    }

    /// What to load for text typed into the address bar: an address, or a
    /// search with the search engine set.
    static func resolve(_ text: String) -> URL? {
        let resolved = (try? WispCore.shared.resolveInput(text: text)) ?? text
        return URL(string: cleaned(resolved))
    }

    /// `url` without tracking parameters.
    static func cleaned(_ url: String) -> String {
        stripTracking(url: url) ?? url
    }

    /// Clear cookies, site data and history, as Wisp does elsewhere.
    static func clearEverything(_ done: @escaping () -> Void) {
        try? WispCore.shared.clearHistory()
        store.removeData(ofTypes: WKWebsiteDataStore.allWebsiteDataTypes(), modifiedSince: .distantPast, completionHandler: done)
    }
}
