package io.github.wisp.browser

import org.json.JSONObject
import org.mozilla.geckoview.GeckoSession
import org.mozilla.geckoview.GeckoSessionSettings

/**
 * A tab: its session (created when the tab is first shown, as on desktop
 * Wisp, where background tabs wait), its address and title, and what's
 * kept while it's unloaded (suspended after a while in the background).
 */
class Tab(var url: String, var title: String = "") {
    val id = nextId++
    private var _session: GeckoSession? = null
    /** Back/forward history and form state, kept when the tab unloads. */
    var state: GeckoSession.SessionState? = null
    var progress = 100
    var canGoBack = false
    var canGoForward = false
    var secure = false
    /** When it was last shown, or played something: its time until it's unloaded counts from then. */
    var lastShown = System.currentTimeMillis()
    /** Playing video or music: it isn't unloaded, whatever tab is shown. */
    var playing = false
        set(on) {
            if (field && !on) lastShown = System.currentTimeMillis()
            field = on
        }
    /** Open, but its page not asked for yet: the route isn't set. */
    var waiting = false
        private set
    /**
     * A tab a page opened (a target=_blank link, a pop-up after a click)
     * that hasn't shown a page yet: kept out of the tab list until it does,
     * and dropped unseen if it doesn't (blocked as an ad, failed, still
     * blank), so ad tabs that would only show a black page never appear.
     */
    var pending = false
    var failed = false
    /** The tab it was opened from, while it's pending. */
    var openedFrom: Tab? = null

    val loaded get() = _session != null
    val session: GeckoSession get() = _session ?: open()

    /** Created, opened and given its first address (or its kept state). */
    private fun open(): GeckoSession {
        val s = create()
        s.open(Engine.runtime)
        Plugins.attachAll(s)
        waiting = true
        // What it is by then: another address may have been typed meanwhile.
        Engine.whenRouted {
            if (_session === s) {
                waiting = false
                val kept = state
                if (kept != null) s.restoreState(kept) else s.loadUri(url)
            }
        }
        return s
    }

    /** A session for a page's new window: GeckoView opens and loads it itself. */
    fun forPopup(): GeckoSession {
        val s = create()
        Plugins.attachAll(s)
        return s
    }

    private fun create(): GeckoSession {
        val settings = GeckoSessionSettings.Builder()
            .usePrivateMode(!Engine.config.optBoolean("persistent_profile", false))
            .useTrackingProtection(true)
            // Playing tabs keep playing in the background, as on desktop.
            .suspendMediaWhenInactive(false)
            .apply { Engine.config.optString("user_agent").takeIf { it.isNotEmpty() && it != "null" }?.let { userAgentOverride(it) } }
            .build()
        val s = GeckoSession(settings)
        _session = s
        Tabs.delegates?.invoke(this, s)
        return s
    }

    /** Unload: the page goes, its history stays. */
    fun suspend() {
        val s = _session ?: return
        _session = null
        playing = false
        s.close()
        Engine.forgetUploads(id)
    }

    fun close() {
        _session?.close()
        _session = null
        Engine.forgetUploads(id)
    }

    fun json() = JSONObject().put("id", id).put("url", url).put("title", title)

    companion object {
        private var nextId = 1L
    }
}

object Tabs {
    val list = mutableListOf<Tab>()
    var current: Tab? = null
    /** Tabs pages opened that haven't shown a page yet, so aren't in [list]. */
    val pending = mutableListOf<Tab>()
    /** Sets a new session's delegates (the activity's). */
    var delegates: ((Tab, GeckoSession) -> Unit)? = null

    fun all() = list.filter { it.loaded }

    fun of(session: GeckoSession) = list.find { it.loaded && it.session == session }
}
