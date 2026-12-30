package io.github.wisp.browser

import android.app.Activity
import android.app.AlertDialog
import android.content.ActivityNotFoundException
import android.content.ContentValues
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.Environment
import android.os.Handler
import android.os.Looper
import android.provider.MediaStore
import android.text.InputType
import android.view.Gravity
import android.view.KeyEvent
import android.view.View
import android.view.ViewGroup
import android.view.WindowManager
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputMethodManager
import android.widget.ArrayAdapter
import android.widget.Button
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.ListView
import android.widget.PopupMenu
import android.widget.ProgressBar
import android.widget.TextView
import android.widget.Toast
import org.json.JSONArray
import org.json.JSONObject
import org.mozilla.geckoview.AllowOrDeny
import org.mozilla.geckoview.ContentBlocking
import org.mozilla.geckoview.GeckoResult
import org.mozilla.geckoview.GeckoRuntimeSettings
import org.mozilla.geckoview.GeckoSession
import org.mozilla.geckoview.GeckoSession.ContentDelegate
import org.mozilla.geckoview.GeckoSession.NavigationDelegate
import org.mozilla.geckoview.GeckoSession.PermissionDelegate
import org.mozilla.geckoview.GeckoSession.ProgressDelegate
import org.mozilla.geckoview.GeckoView
import org.mozilla.geckoview.MediaSession
import org.mozilla.geckoview.StorageController
import org.mozilla.geckoview.WebRequestError
import org.mozilla.geckoview.WebResponse
import uniffi.wisp_ffi.SavedTab
import java.io.File
import java.net.InetSocketAddress
import java.net.Socket
import java.util.concurrent.Executors

private const val PICK_FILES = 1
private const val RELOCK_AFTER_MS = 5 * 60_000L
private const val OLD_AFTER_DAYS = 60
/** The same words as desktop Wisp's ☰ menu. */
private const val DARK_LABEL = "Dark browser (pages unchanged)"
/** A new tab to type an address or search into (a search with nothing typed yet). */
private const val TYPE = "wisp:type"
/** How long a tab a page opened has to show a page before it's dropped. */
private const val POPUP_WAIT_MS = 15_000L

class MainActivity : Activity(), Plugins.Ui {
    private lateinit var gecko: GeckoView
    private lateinit var address: EditText
    private lateinit var tabsButton: Button
    private lateinit var progress: ProgressBar
    private lateinit var notice: LinearLayout
    private lateinit var top: LinearLayout
    private lateinit var root: LinearLayout
    private lateinit var bar: LinearLayout
    /** Wisp's own colours: light or dark (see [Palette]). */
    private var palette = Palette(false)
    private val work = Executors.newSingleThreadExecutor()
    private val main = Handler(Looper.getMainLooper())
    private var ready = false
    private var starting = false
    private var fullScreen = false
    /** Links handed to Wisp before it was ready. */
    private val waiting = mutableListOf<String>()

    private val prefs get() = Engine.prefs(this)

    override fun onCreate(savedInstanceState: Bundle?) {
        // Why Wisp closed last time, if it crashed: before anything that
        // could crash again, so it can be read and copied.
        CrashNote.install(this)
        CrashNote.take(this)?.let { note ->
            super.onCreate(savedInstanceState)
            CrashNote.show(this, note) { recreate() }
            return
        }
        palette = Palette.of(this)
        palette.apply(this)
        super.onCreate(savedInstanceState)
        // A picture shared last time (Share image) isn't kept.
        work.execute { File(cacheDir, "share").deleteRecursively() }
        // Older Wisps kept the sites allowed pop-ups on disk.
        prefs.edit().remove("popups_allowed").apply()
        applyScreenPrivacy()
        buildUi()
        Engine.start(this)
        // What a Wisp that was killed while on Tor left of Tor's files in the clear.
        if (Engine.route(this) != Engine.Route.TOR) Tor.sealIdle(this)
        Plugins.ui = this
        Engine.onRoute = { set -> routeKnown(set) }
        Tabs.delegates = { tab, session -> connect(tab, session) }
        intent?.let { linkOf(it) }?.let { waiting += it }
        askVault { Engine.afterPrefs { Engine.installExtensions(this) { onReady() } } }
    }

    private fun onReady() {
        if (ready || starting) return
        starting = true
        applyConsole()
        work.execute { runCatching { Engine.core.syncWarmUp() } }
        // The route's settings (Tor's proxy among them) are in force before
        // the first page loads.
        startRoute {
            ready = true
            if (Tabs.list.isEmpty()) {
                val saved = runCatching { Engine.core.loadTabs() }.getOrDefault(emptyList())
                saved.forEach { Tabs.list += Tab(it.url, it.title) }
            }
            waiting.forEach { open(it) }
            waiting.clear()
            if (Tabs.list.isEmpty()) openTab(home(), true) else show(Tabs.current ?: Tabs.list.last())
            startSuspendTimer()
            warnIfOld()
            askLevel()
        }
    }

    /** ☰ → More → Check for updates: now, along the route (over Tor when on Tor). */
    private fun checkUpdates() {
        if (Engine.route(this) == Engine.Route.TOR && !Tor.ready) {
            Toast.makeText(this, "Tor isn't connected yet: check again once it is", Toast.LENGTH_LONG).show()
            return
        }
        Toast.makeText(this, "Checking for updates…", Toast.LENGTH_SHORT).show()
        Updates.check(this) { release, error ->
            when {
                release != null -> offerUpdate(release)
                error != null -> Toast.makeText(this, "Couldn't check: $error", Toast.LENGTH_LONG).show()
                else -> Toast.makeText(this, "This Wisp is the newest", Toast.LENGTH_SHORT).show()
            }
        }
    }

    private fun offerUpdate(release: Updates.Release) {
        SecureDialog(this)
            .setTitle("A newer Wisp is out")
            .setMessage("${release.tag} is out. Download it (about 100 MB${if (Engine.route(this) == Engine.Route.TOR) ", over Tor" else ""}) and install it? It's installed only if it's signed with Wisp's key, and Android asks you first. Your data stays.")
            .setPositiveButton("Download") { _, _ ->
                showNotice("Downloading the update…")
                Updates.install(this, release, { text -> showNotice(text) }) { error ->
                    hideNotice()
                    if (error != null) Toast.makeText(this, "Update: $error", Toast.LENGTH_LONG).show()
                }
            }
            .setNegativeButton("Not now", null)
            .show()
    }

    /**
     * Say so when Wisp's browser engine (GeckoView, which gets security
     * fixes every few weeks) is more than 60 days old, at most once a week,
     * on any route: the weekly update check runs only on Tor.
     */
    private fun warnIfOld() {
        val built = runCatching {
            java.text.SimpleDateFormat("yyyyMMddHHmmss", java.util.Locale.ROOT).apply { timeZone = java.util.TimeZone.getTimeZone("UTC") }
                .parse(org.mozilla.geckoview.BuildConfig.MOZ_APP_BUILDID)!!.time
        }.getOrNull() ?: return
        val now = System.currentTimeMillis()
        val days = (now - built) / 86_400_000L
        if (days < OLD_AFTER_DAYS || now - prefs.getLong("old_warned", 0) < 7 * 86_400_000L) return
        prefs.edit().putLong("old_warned", now).apply()
        SecureDialog(this)
            .setTitle("This Wisp is out of date")
            .setMessage("Its browser engine (GeckoView ${org.mozilla.geckoview.BuildConfig.MOZ_APP_VERSION}) is $days days old and may lack fixes for security holes that sites can use. Get the newest one: ☰ → More → Check for updates.")
            .setPositiveButton("OK", null)
            .show()
    }

    /**
     * Once: fast pages or the safer engine. Safer is what Wisp uses until
     * told otherwise, but nothing said it was why heavy sites crawl. Closing
     * the question without an answer asks again next time.
     */
    private fun askLevel() {
        if (Engine.levelChosen(this)) return
        fun choose(level: Engine.Level) {
            Engine.setLevel(this, level)
            Engine.applyPrefs(this)
            if (level != Engine.running) restartWisp(intent?.let { linkOf(it) })
        }
        SecureDialog(this)
            .setTitle("Faster pages?")
            .setMessage(
                "Wisp runs websites' scripts without JIT compilers, because most browser exploits go through them. That makes heavy sites and web apps slow.\n\n" +
                    "Faster turns the compilers on, as other browsers do. WebGL and WebRTC stay off unless you turn them on.\n\n" +
                    "Wisp restarts for Faster. You can change this at any time: ☰ → Privacy & security → Security level.",
            )
            .setPositiveButton("Faster") { _, _ -> choose(Engine.Level.STANDARD) }
            .setNegativeButton("Stay safer") { _, _ -> choose(Engine.Level.SAFER) }
            .show()
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        val link = linkOf(intent) ?: return
        if (ready) open(link) else waiting += link
    }

    /**
     * What another app handed Wisp: a link
     * to open, a search, or [TYPE]: a new tab with the keyboard up.
     */
    private fun linkOf(intent: Intent): String? = when (intent.action) {
        // Web addresses only: an app naming Wisp itself could hand it any
        // other kind (file:, javascript:, resource:, ...).
        Intent.ACTION_VIEW -> intent.dataString?.takeIf { it.substringBefore(':').lowercase() in setOf("http", "https") }
        // A search too: whatever it says, only ever a web address or a
        // search for the text.
        Intent.ACTION_WEB_SEARCH, Intent.ACTION_SEARCH ->
            intent.getStringExtra(android.app.SearchManager.QUERY)?.trim()?.takeIf { it.isNotEmpty() }
                ?.let { uniffi.wisp_ffi.resolveSearch(it, Engine.config.optString("search_url")) } ?: TYPE
        else -> null
    }

    private fun open(link: String) {
        if (link != TYPE) return openTab(link, true)
        // A blank tab to type into, unless the one showing is blank already.
        val tab = Tabs.current
        if (tab == null || tab.url != "about:blank") openTab("about:blank", true) else show(tab)
        address.setText("")
        address.requestFocus()
        address.post {
            (getSystemService(INPUT_METHOD_SERVICE) as InputMethodManager).showSoftInput(address, InputMethodManager.SHOW_IMPLICIT)
        }
    }

    /** When Wisp went to the background, for locking the vault again. */
    private var hiddenAt = 0L

    override fun onResume() {
        super.onResume()
        val away = hiddenAt.takeIf { it > 0 }?.let { System.currentTimeMillis() - it } ?: 0L
        hiddenAt = 0L
        // A Wisp password locks again after five minutes away.
        if (ready && away > RELOCK_AFTER_MS && runCatching { Engine.core.vaultLock() }.getOrDefault(false)) relock()
    }

    /**
     * Locked again: what the vault holds goes out of sight, not just behind
     * a dialog. Every tab closes (the list was saved to the vault as Wisp
     * went to the background), the Passwords and Bookmarks pages with
     * them, and Wisp shows an empty tab. Unlocking brings the tabs back;
     * "Not now" leaves you browsing without them.
     */
    private fun relock() {
        closeAllTabs()
        openTab("about:blank", true)
        unlockVault {
            if (!runCatching { Engine.core.vaultStatus().unlocked }.getOrDefault(false)) return@unlockVault
            val saved = runCatching { Engine.core.loadTabs() }.getOrDefault(emptyList())
            if (saved.isEmpty()) return@unlockVault
            closeAllTabs()
            saved.forEach { Tabs.list += Tab(it.url, it.title) }
            show(Tabs.list.last())
        }
    }

    /** Out of sight, History closes: it isn't left open past the lock. */
    override fun onStop() {
        super.onStop()
        history?.dismiss()
    }

    override fun onPause() {
        super.onPause()
        hiddenAt = System.currentTimeMillis()
        if (!ready) return
        saveTabs()
    }

    /** Write down what's open (if tabs are kept) and everything unsaved, then run [after] off the UI thread. */
    private fun saveTabs(after: () -> Unit = {}) {
        val tabs = Tabs.list.filter { isWebPage(it.url) }.map { SavedTab(it.url, it.title) }
        work.execute {
            runCatching { Engine.core.saveTabs(tabs) }
            runCatching { Engine.core.saveNow() }
            after()
        }
    }

    // ---- the window ----

    private fun dp(n: Int) = (n * resources.displayMetrics.density).toInt()

    private fun buildUi() {
        root = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        top = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        bar = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setPadding(dp(4), dp(4), dp(4), dp(4))
        }
        address = EditText(this).private().apply {
            setSingleLine()
            hint = "Search or address"
            setPadding(dp(8), dp(8), dp(8), dp(8))
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_URI or InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS
            imeOptions = EditorInfo.IME_ACTION_GO or EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING
            setSelectAllOnFocus(true)
            setOnEditorActionListener { _, action, event ->
                if (action == EditorInfo.IME_ACTION_GO || event?.keyCode == KeyEvent.KEYCODE_ENTER) {
                    go(text.toString(), typed = true)
                    true
                } else false
            }
        }
        tabsButton = Button(this).apply { text = "1"; setOnClickListener { showTabs() } }
        val menu = Button(this).apply { text = "☰"; setOnClickListener { showMenu(it) } }
        bar.addView(address, LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f))
        bar.addView(tabsButton, LinearLayout.LayoutParams(dp(52), ViewGroup.LayoutParams.WRAP_CONTENT))
        bar.addView(menu, LinearLayout.LayoutParams(dp(52), ViewGroup.LayoutParams.WRAP_CONTENT))
        progress = ProgressBar(this, null, android.R.attr.progressBarStyleHorizontal).apply { max = 100; visibility = View.GONE }
        notice = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setPadding(dp(8), dp(2), dp(4), dp(2))
            visibility = View.GONE
        }
        top.addView(bar)
        top.addView(progress, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, dp(3)))
        top.addView(notice)
        gecko = GeckoView(this).apply {
            // Android's autofill (a phone maker's password manager, Google's)
            // never sees what's typed into pages: Wisp keeps its own logins.
            setAutofillEnabled(false)
            importantForAutofill = View.IMPORTANT_FOR_AUTOFILL_NO_EXCLUDE_DESCENDANTS
        }
        root.importantForAutofill = View.IMPORTANT_FOR_AUTOFILL_NO_EXCLUDE_DESCENDANTS
        root.addView(top)
        root.addView(gecko, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, 0, 1f))
        // Android draws apps under its bars: keep clear of them and of the keyboard.
        root.setOnApplyWindowInsetsListener { v, insets ->
            if (Build.VERSION.SDK_INT >= 30) {
                val bars = insets.getInsets(android.view.WindowInsets.Type.systemBars() or android.view.WindowInsets.Type.ime())
                v.setPadding(bars.left, if (fullScreen) 0 else bars.top, bars.right, bars.bottom)
            } else {
                @Suppress("DEPRECATION")
                v.setPadding(insets.systemWindowInsetLeft, insets.systemWindowInsetTop, insets.systemWindowInsetRight, insets.systemWindowInsetBottom)
            }
            insets
        }
        paint()
        // Until the first page draws, its space in the same colour (not a white flash).
        gecko.coverUntilFirstPaint(palette.background)
        setContentView(root)
    }

    /** The window in [palette]'s colours. */
    private fun paint() {
        root.setBackgroundColor(palette.background)
        bar.setBackgroundColor(palette.bar)
        address.setTextColor(palette.text)
        address.setHintTextColor(palette.faint)
        address.setBackgroundColor(palette.field)
        notice.setBackgroundColor(palette.notice)
        for (i in 0 until notice.childCount) (notice.getChildAt(i) as? TextView)?.takeIf { it !is Button }?.setTextColor(palette.text)
        for (row in listOf(bar, notice)) for (i in 0 until row.childCount) (row.getChildAt(i) as? Button)?.let(palette::dress)
    }

    /** Light or dark again, if that changed (*Dark browser*, or the phone's dark mode). */
    private fun repaint() {
        val now = Palette.of(this)
        if (now.dark == palette.dark) return
        palette = now
        palette.apply(this)
        paint()
    }

    override fun onConfigurationChanged(newConfig: android.content.res.Configuration) {
        super.onConfigurationChanged(newConfig)
        repaint()
    }

    /** What the notice showing does if it goes without an answer. */
    private var onNoticeGone: () -> Unit = {}

    /** The notice gone, unanswered. */
    private fun hideNotice() {
        notice.visibility = View.GONE
        val gone = onNoticeGone
        onNoticeGone = {}
        gone()
    }

    /**
     * A bar under the toolbar: a message and buttons; any button closes it.
     * [dismissed]: what closing it some other way (✕, Back, another notice) means.
     */
    private fun showNotice(text: String, vararg buttons: Pair<String, () -> Unit>, dismissed: () -> Unit = {}) {
        // A question still open when another notice takes its place: closed, as if dismissed.
        val before = onNoticeGone
        onNoticeGone = dismissed
        before()
        notice.removeAllViews()
        notice.addView(TextView(this).apply { this.text = text; setTextColor(palette.text) },
            LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f))
        for ((label, run) in buttons.toList() + ("✕" to dismissed)) {
            notice.addView(Button(this).apply {
                this.text = label
                setOnClickListener {
                    notice.visibility = View.GONE
                    onNoticeGone = {}
                    run()
                }
            })
        }
        notice.visibility = View.VISIBLE
    }

    private fun home(): String = Engine.config.optString("homepage").let { if (it.isEmpty() || it == "wisp:start") "about:blank" else it }

    // ---- tabs ----

    override fun context(): Context = this

    override fun openTab(url: String, focus: Boolean) {
        val tab = Tab(url)
        val at = Tabs.current?.let { Tabs.list.indexOf(it) + 1 } ?: Tabs.list.size
        Tabs.list.add(at.coerceIn(0, Tabs.list.size), tab)
        if (focus) show(tab) else updateTabCount()
    }

    override fun go(url: String) {
        val tab = Tabs.current ?: return openTab(url, true)
        tab.url = url
        if (tab.waiting) {
            // Loaded once the route is set, in place of what it had.
            tab.state = null
            if (Engine.routeFailed) showRouteFailed()
            return
        }
        tab.session.loadUri(url)
    }

    override fun currentTab(): JSONObject = Tabs.current?.json() ?: JSONObject()

    private fun show(tab: Tab) {
        val old = Tabs.current
        if (old != null && old != tab) {
            // Its time until it's unloaded counts from now.
            old.lastShown = System.currentTimeMillis()
            if (old.loaded) old.session.setActive(false)
        }
        Tabs.current = tab
        tab.lastShown = System.currentTimeMillis()
        val s = tab.session
        if (gecko.session != s) {
            gecko.releaseSession()
            gecko.setSession(s)
        }
        s.setActive(true)
        if (tab.url == "about:blank") {
            address.setText("")
            address.requestFocus()
        } else {
            address.clearFocus()
            address.setText(Plugins.displayUrl(tab.url))
        }
        progress.visibility = if (tab.progress < 100) View.VISIBLE else View.GONE
        updateTabCount()
    }

    /** A tab a page opened has shown a page: into the list, and to the
     * front if you're still on the tab that opened it. */
    private fun reveal(tab: Tab) {
        if (!tab.pending) return
        tab.pending = false
        Tabs.pending.remove(tab)
        val from = tab.openedFrom
        tab.openedFrom = null
        val at = from?.let { Tabs.list.indexOf(it) }?.takeIf { it >= 0 }?.plus(1) ?: Tabs.list.size
        Tabs.list.add(at, tab)
        if (from == null || from == Tabs.current) show(tab) else updateTabCount()
    }

    /** A tab a page opened that never showed a page goes, as if never opened. */
    private fun dropPending(tab: Tab) {
        if (!tab.pending) return
        tab.pending = false
        Tabs.pending.remove(tab)
        tab.openedFrom = null
        runCatching { tab.close() }
    }

    private fun closeTab(tab: Tab) {
        val i = Tabs.list.indexOf(tab)
        Tabs.list.remove(tab)
        if (Tabs.current == tab) {
            Tabs.current = null
            gecko.releaseSession()
            if (Tabs.list.isEmpty()) openTab(home(), true) else show(Tabs.list[(i - 1).coerceIn(0, Tabs.list.size - 1)])
        }
        tab.close()
        updateTabCount()
    }

    private fun updateTabCount() {
        tabsButton.text = Tabs.list.size.toString()
    }

    private fun showTabs() {
        lateinit var dialog: AlertDialog
        val list = ListView(this)
        val adapter = object : ArrayAdapter<Tab>(this, 0, Tabs.list) {
            override fun getView(position: Int, convertView: View?, parent: ViewGroup): View {
                val tab = getItem(position)!!
                return LinearLayout(context).apply {
                    orientation = LinearLayout.HORIZONTAL
                    gravity = Gravity.CENTER_VERTICAL
                    setPadding(dp(12), dp(4), dp(4), dp(4))
                    val label = (if (tab == Tabs.current) "▸ " else "") + tab.title.ifEmpty { tab.url }
                    addView(TextView(context).apply { text = label; maxLines = 2; textSize = 16f },
                        LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f))
                    addView(Button(context).apply {
                        text = "✕"
                        isFocusable = false
                        setOnClickListener { closeTab(tab); notifyDataSetChanged() }
                    })
                }
            }
        }
        list.adapter = adapter
        list.setOnItemClickListener { _, _, position, _ -> show(Tabs.list[position]); dialog.dismiss() }
        dialog = SecureDialog(this)
            .setTitle("Tabs")
            .setView(list)
            .setPositiveButton("New tab") { _, _ -> openTab(home(), true) }
            .setNegativeButton("Close", null)
            .show()
    }

    /**
     * Background tabs unload after `suspend_tabs_after_minutes`; they keep
     * their history. One that's playing stays, and its time counts from when
     * it stops.
     */
    private fun startSuspendTimer() {
        main.postDelayed(object : Runnable {
            override fun run() {
                val minutes = Engine.config.optInt("suspend_tabs_after_minutes", 15)
                val now = System.currentTimeMillis()
                Tabs.list.filter {
                    it.loaded && uniffi.wisp_ffi.shouldUnloadTab(maxOf(minutes, 0).toUInt(), maxOf(now - it.lastShown, 0L).toULong(), it == Tabs.current, it.playing)
                }.forEach { it.suspend() }
                main.postDelayed(this, 60_000)
            }
        }, 60_000)
    }

    // ---- loading ----

    private fun go(text: String, typed: Boolean) {
        val t = text.trim()
        if (t.isEmpty()) return
        (getSystemService(INPUT_METHOD_SERVICE) as InputMethodManager).hideSoftInputFromWindow(address.windowToken, 0)
        address.clearFocus()
        val url = if (typed) uniffi.wisp_ffi.resolveAddress(t, Engine.config.optString("search_url")) else t
        when (url) {
            "wisp:history" -> return showHistory()
            "wisp:start" -> return go(home())
        }
        go(Plugins.pageUrl(url) ?: url)
    }

    private fun isWebPage(url: String) = url.startsWith("https://") || url.startsWith("http://")

    /** A page may load once the route is set, and not at all if Gecko refused it. */
    private fun alongRoute(): GeckoResult<AllowOrDeny> {
        if (Engine.routeOpen) return GeckoResult.fromValue(AllowOrDeny.ALLOW)
        val answer = GeckoResult<AllowOrDeny>()
        Engine.askRoute { set -> answer.complete(if (set) AllowOrDeny.ALLOW else AllowOrDeny.DENY) }
        return answer
    }

    /** The message about the route's settings is up. */
    private var routeNotice = false

    /**
     * Gecko has the route's settings, or refused them. Refused: every tab
     * stops there and then (their pages would go on loading some other way),
     * and nothing loads until they're set. Tabs keep their addresses, and
     * load by themselves once it works.
     */
    private fun routeKnown(set: Boolean) {
        if (set) {
            if (!routeNotice) return
            routeNotice = false
            hideNotice()
            if (Engine.route(this) == Engine.Route.TOR && !Tor.ready) showConnecting()
            return
        }
        Tabs.pending.toList().forEach { dropPending(it) }
        val current = Tabs.current
        if (Tabs.list.any { it.loaded && !it.waiting }) {
            gecko.releaseSession()
            Tabs.list.forEach { it.suspend() }
            if (current != null) show(current)
        }
        showRouteFailed()
    }

    private fun showRouteFailed() {
        showNotice(
            "Wisp couldn't set how pages reach the internet (route: ${routeName(Engine.route(this))}), so nothing loads: it could go around the route",
            "Try again" to { startRoute() },
        )
        routeNotice = true
    }

    private fun connect(tab: Tab, session: GeckoSession) {
        session.navigationDelegate = object : NavigationDelegate {
            override fun onLocationChange(session: GeckoSession, url: String?, perms: MutableList<PermissionDelegate.ContentPermission>, hasUserGesture: Boolean) {
                // (The blank page of a tab still waiting for the route isn't its address.)
                if (tab.waiting) return
                tab.url = url ?: return
                if (tab.pending && !tab.failed && isWebPage(url)) reveal(tab)
                if (tab == Tabs.current && !address.hasFocus()) address.setText(if (url == "about:blank") "" else Plugins.displayUrl(url))
                if (isWebPage(url)) work.execute { runCatching { Engine.core.recordVisit(url, tab.title) } }
            }

            override fun onCanGoBack(session: GeckoSession, canGoBack: Boolean) {
                tab.canGoBack = canGoBack
            }

            override fun onCanGoForward(session: GeckoSession, canGoForward: Boolean) {
                tab.canGoForward = canGoForward
            }

            override fun onLoadRequest(session: GeckoSession, request: NavigationDelegate.LoadRequest): GeckoResult<AllowOrDeny> {
                val uri = request.uri
                if (Engine.core.isAppLink(uri)) {
                    askAppLink(uri, tab.url)
                    return GeckoResult.fromValue(AllowOrDeny.DENY)
                }
                // Tracking parameters off before anything is sent.
                val clean = if (Engine.config.optBoolean("strip_tracking_params", true)) uniffi.wisp_ffi.stripTracking(uri) else null
                if (clean != null && clean != uri) {
                    session.loadUri(clean)
                    return GeckoResult.fromValue(AllowOrDeny.DENY)
                }
                return alongRoute()
            }

            override fun onSubframeLoadRequest(session: GeckoSession, request: NavigationDelegate.LoadRequest): GeckoResult<AllowOrDeny> =
                if (Engine.core.isAppLink(request.uri)) GeckoResult.fromValue(AllowOrDeny.DENY) else alongRoute()

            override fun onNewSession(session: GeckoSession, uri: String): GeckoResult<GeckoSession>? {
                // GeckoView loads it by itself: not without the route.
                if (!Engine.routeOpen) return null
                // Links with target=_blank, and pop-ups Gecko let through (a
                // click opened them), load out of sight: the tab appears once
                // its page does (`reveal`), and goes unseen if it never does.
                val opened = Tab(uri)
                opened.pending = true
                opened.openedFrom = tab
                Tabs.pending += opened
                val s = opened.forPopup()
                main.postDelayed({ dropPending(opened) }, POPUP_WAIT_MS)
                return GeckoResult.fromValue(s)
            }

            override fun onLoadError(session: GeckoSession, uri: String?, error: WebRequestError): GeckoResult<String>? {
                // Blocked as an ad, or failed, before it was ever shown.
                if (tab.pending) {
                    tab.failed = true
                    main.post { dropPending(tab) }
                }
                return null
            }
        }
        session.progressDelegate = object : ProgressDelegate {
            override fun onPageStart(session: GeckoSession, url: String) {
                tab.progress = 0
                if (tab == Tabs.current) progress.visibility = View.VISIBLE
            }

            override fun onProgressChange(session: GeckoSession, p: Int) {
                tab.progress = p
                if (tab == Tabs.current) progress.progress = p
            }

            override fun onPageStop(session: GeckoSession, success: Boolean) {
                tab.progress = 100
                if (tab == Tabs.current) progress.visibility = View.GONE
            }

            override fun onSecurityChange(session: GeckoSession, info: ProgressDelegate.SecurityInformation) {
                tab.secure = info.isSecure
            }

            override fun onSessionStateChange(session: GeckoSession, state: GeckoSession.SessionState) {
                if (!tab.waiting) tab.state = state
            }
        }
        // Video and music, which keep playing in the background.
        session.mediaSessionDelegate = object : MediaSession.Delegate {
            override fun onPlay(session: GeckoSession, media: MediaSession) {
                if (tab.loaded && tab.session == session) tab.playing = true
            }

            override fun onPause(session: GeckoSession, media: MediaSession) = stopped(session)

            override fun onStop(session: GeckoSession, media: MediaSession) = stopped(session)

            override fun onDeactivated(session: GeckoSession, media: MediaSession) = stopped(session)

            private fun stopped(session: GeckoSession) {
                if (tab.loaded && tab.session == session) tab.playing = false
            }
        }
        session.contentDelegate = object : ContentDelegate {
            override fun onTitleChange(session: GeckoSession, title: String?) {
                if (tab.waiting) return
                tab.title = title.orEmpty()
                val url = tab.url
                if (isWebPage(url) && !title.isNullOrEmpty()) work.execute { runCatching { Engine.core.setTitle(url, title) } }
            }

            override fun onCloseRequest(session: GeckoSession) = closeTab(tab)

            override fun onFullScreen(session: GeckoSession, fullScreen: Boolean) = setFullScreen(fullScreen)

            override fun onContextMenu(session: GeckoSession, screenX: Int, screenY: Int, element: ContentDelegate.ContextElement) =
                contextMenu(tab, element)

            override fun onExternalResponse(session: GeckoSession, response: WebResponse) = askDownload(response)

            override fun onCrash(session: GeckoSession) = tab.suspend()

            override fun onKill(session: GeckoSession) = tab.suspend()
        }
        session.permissionDelegate = object : PermissionDelegate {
            // Location, camera, microphone, notifications, ...: denied, as on
            // desktop. Protected (DRM) video: asked. Muted autoplay: allowed,
            // as in Firefox (players that start muted, previews); with sound,
            // a video waits for a tap.
            override fun onContentPermissionRequest(session: GeckoSession, perm: PermissionDelegate.ContentPermission): GeckoResult<Int> =
                when (perm.permission) {
                    PermissionDelegate.PERMISSION_MEDIA_KEY_SYSTEM_ACCESS -> askDrm(perm.uri)
                    PermissionDelegate.PERMISSION_AUTOPLAY_INAUDIBLE -> GeckoResult.fromValue(PermissionDelegate.ContentPermission.VALUE_ALLOW)
                    else -> GeckoResult.fromValue(PermissionDelegate.ContentPermission.VALUE_DENY)
                }

            override fun onAndroidPermissionsRequest(session: GeckoSession, permissions: Array<out String>?, callback: PermissionDelegate.Callback) =
                callback.reject()

            override fun onMediaPermissionRequest(
                session: GeckoSession,
                uri: String,
                video: Array<out PermissionDelegate.MediaSource>?,
                audio: Array<out PermissionDelegate.MediaSource>?,
                callback: PermissionDelegate.MediaCallback,
            ) = callback.reject()
        }
        session.promptDelegate = Prompts(this, tab)
    }

    /**
     * Sites let play protected video this run. Kept in memory only, as the
     * sites allowed pop-ups are: a list on disk would say which sites you use.
     */
    private val drmAllowed = HashSet<String>()

    /**
     * A site asking to play protected (DRM) video: Netflix, Disney+, Prime
     * Video and most paid streaming won't play without it. Android's
     * Widevine plays it, which lets the site tell this phone from others,
     * so it's asked, as Firefox does.
     */
    private fun askDrm(uri: String): GeckoResult<Int> {
        val host = Uri.parse(uri).host ?: uri
        if (host in drmAllowed) return GeckoResult.fromValue(PermissionDelegate.ContentPermission.VALUE_ALLOW)
        val answer = GeckoResult<Int>()
        var answered = false
        fun reply(allow: Boolean) {
            if (answered) return
            answered = true
            if (allow) drmAllowed += host
            answer.complete(if (allow) PermissionDelegate.ContentPermission.VALUE_ALLOW else PermissionDelegate.ContentPermission.VALUE_DENY)
        }
        showNotice(
            "$host wants to play protected (DRM) video. Android's Widevine plays it, and it lets the site recognise this phone.",
            "Allow" to { reply(true) },
            "Block" to { reply(false) },
            dismissed = { reply(false) },
        )
        return answer
    }

    private fun askAppLink(uri: String, page: String) {
        val scheme = uri.substringBefore(':').lowercase()
        val allowed = Engine.config.optJSONArray("allowed_app_links")
        val known = allowed?.let { a -> (0 until a.length()).map { a.optString(it) } }.orEmpty()
        val open = {
            try {
                startActivity(Intent(Intent.ACTION_VIEW, Uri.parse(uri)).addCategory(Intent.CATEGORY_BROWSABLE))
            } catch (e: ActivityNotFoundException) {
                Toast.makeText(this, "No app opens $scheme: links", Toast.LENGTH_LONG).show()
            }
        }
        if (scheme in known) return open()
        val from = Engine.core.siteOf(page).ifEmpty { "This page" }
        showNotice("$from wants to open a $scheme: link in another app",
            "Open" to open,
            "Always open" to {
                runCatching { Engine.core.setConfig(JSONObject().put("allowed_app_links", JSONArray(known + scheme)).toString()) }
                Engine.reloadConfig()
                open()
            })
    }

    private fun setFullScreen(on: Boolean) {
        fullScreen = on
        top.visibility = if (on) View.GONE else View.VISIBLE
        if (on) window.addFlags(WindowManager.LayoutParams.FLAG_FULLSCREEN) else window.clearFlags(WindowManager.LayoutParams.FLAG_FULLSCREEN)
    }

    @Deprecated("Deprecated in Java")
    override fun onBackPressed() {
        val tab = Tabs.current
        when {
            fullScreen && tab != null -> tab.session.exitFullScreen()
            notice.visibility == View.VISIBLE -> hideNotice()
            tab != null && tab.canGoBack -> tab.session.goBack()
            else -> @Suppress("DEPRECATION") super.onBackPressed()
        }
    }

    // ---- long-press menu ----

    private fun contextMenu(tab: Tab, el: ContentDelegate.ContextElement) {
        val items = mutableListOf<Pair<String, () -> Unit>>()
        val link = el.linkUri
        val media = el.srcUri?.takeIf { el.type != ContentDelegate.ContextElement.TYPE_NONE }
        if (link != null) {
            items += "Open in new tab" to { openTab(link, false) }
            items += "Copy link" to { copy(link) }
        }
        val image = media?.takeIf { el.type == ContentDelegate.ContextElement.TYPE_IMAGE }
        if (image != null) {
            items += "Save image" to { withImage(tab, image) { response -> save(response, imageName(response)) } }
            items += "Share image" to { withImage(tab, image) { response -> shareImage(response) } }
        }
        if (media != null) items += "Open media in new tab" to { openTab(media, false) }
        val contexts = buildSet {
            add("page")
            if (link != null) add("link")
            if (media != null) add("media")
        }
        for (p in Engine.plugins.filter { it.enabled && Engine.extensions.containsKey(it.id) }) {
            for (item in p.contextMenu.filter { m -> m.contexts.any { it in contexts } }) {
                items += item.label to {
                    val data = JSONObject().put("id", item.id).put("tabId", tab.id).put("pageUrl", tab.url).put("pageTitle", tab.title)
                        .put("linkUrl", link ?: JSONObject.NULL).put("mediaUrl", media ?: JSONObject.NULL)
                    Plugins.emit(p.id, tab.session, "context-menu", data)
                }
            }
        }
        if (items.isEmpty()) return
        SecureDialog(this)
            // A data: address is the whole picture: too long for a title.
            .setTitle(link ?: media?.let { if (it.startsWith("data:")) "Picture" else it } ?: tab.title)
            .setItems(items.map { it.first }.toTypedArray()) { _, i -> items[i].second() }
            .show()
    }

    /**
     * The picture at `url`, fetched as the page fetched it (see
     * [Engine.mediaGet]), or decoded when it's a data: address. A blob: one
     * lives only inside the page, out of reach from here.
     */
    private fun withImage(tab: Tab, url: String, then: (WebResponse) -> Unit) {
        val fail = { why: String -> Toast.makeText(this, "Couldn't get the picture: $why", Toast.LENGTH_LONG).show() }
        when {
            url.startsWith("data:") -> {
                val head = url.substringAfter("data:").substringBefore(',')
                val payload = url.substringAfter(',', "")
                val bytes = runCatching {
                    if (head.endsWith(";base64")) android.util.Base64.decode(payload, android.util.Base64.DEFAULT)
                    else Uri.decode(payload).toByteArray()
                }.getOrNull() ?: return fail("the page's copy of it is damaged")
                val mime = head.substringBefore(';').ifEmpty { "image/png" }
                then(
                    WebResponse.Builder(url).statusCode(200).addHeader("Content-Type", mime)
                        .addHeader("Content-Length", bytes.size.toString()).body(bytes.inputStream()).build(),
                )
            }
            url.startsWith("https://") || url.startsWith("http://") -> {
                val private = !Engine.config.optBoolean("persistent_profile", false)
                Engine.mediaGet(url, tab.url, private).accept({ response ->
                    when {
                        response == null -> fail("no answer")
                        response.statusCode !in 200..299 -> {
                            work.execute { runCatching { response.body?.close() } }
                            fail("the site answered ${response.statusCode}")
                        }
                        else -> then(response)
                    }
                }, { e -> fail(e?.message ?: "the request failed") })
            }
            else -> fail("it exists only inside this page")
        }
    }

    /** A picture's file name, with the extension its type calls for. */
    private fun imageName(response: WebResponse): String {
        val name = if (response.uri.startsWith("data:")) "image" else fileName(response)
        val mime = response.headers["Content-Type"]?.substringBefore(';')?.trim().orEmpty()
        val ext = android.webkit.MimeTypeMap.getSingleton().getExtensionFromMimeType(mime) ?: return name
        val has = name.substringAfterLast('.', "")
        return if (has.isNotEmpty() && has.length <= 5) name else "$name.$ext"
    }

    /**
     * Share a picture with another app (Android's share sheet). It's written
     * to Wisp's cache, lent to the app picked, and deleted with the next
     * picture shared or by Wipe.
     */
    private fun shareImage(response: WebResponse) {
        val name = imageName(response)
        val mime = response.headers["Content-Type"]?.substringBefore(';')?.trim()?.takeIf { it.startsWith("image/") } ?: "image/*"
        work.execute {
            val dir = File(cacheDir, "share")
            val result = runCatching {
                dir.listFiles()?.forEach { it.delete() }
                dir.mkdirs()
                val file = File(dir, name)
                val input = response.body ?: error("the site sent nothing")
                input.use { i ->
                    file.outputStream().use { o ->
                        val buf = ByteArray(64 * 1024)
                        var total = 0L
                        while (true) {
                            val n = i.read(buf)
                            if (n < 0) break
                            total += n
                            if (total > 64L * 1024 * 1024) error("it's bigger than 64 MB: save it instead")
                            o.write(buf, 0, n)
                        }
                    }
                }
                file
            }
            main.post {
                result.onSuccess { file ->
                    val uri = androidx.core.content.FileProvider.getUriForFile(this, "$packageName.files", file)
                    val send = Intent(Intent.ACTION_SEND).setType(mime).putExtra(Intent.EXTRA_STREAM, uri)
                        .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
                    send.clipData = android.content.ClipData.newRawUri(name, uri)
                    try {
                        startActivity(Intent.createChooser(send, null))
                    } catch (e: ActivityNotFoundException) {
                        Toast.makeText(this, "No app takes pictures shared to it", Toast.LENGTH_LONG).show()
                    }
                }.onFailure { e ->
                    dir.listFiles()?.forEach { it.delete() }
                    Toast.makeText(this, "Couldn't share the picture: ${e.message ?: e}", Toast.LENGTH_LONG).show()
                }
            }
        }
    }

    private fun copy(text: String) {
        val clipboard = getSystemService(android.content.ClipboardManager::class.java)
        clipboard.setPrimaryClip(android.content.ClipData.newPlainText("link", text))
    }

    // ---- the ☰ menu ----

    /**
     * The ☰ menu: what's used every day at the top; privacy and security
     * settings, and everything else, in a submenu each.
     */
    private fun showMenu(anchor: View) {
        val popup = PopupMenu(this, anchor)
        val actions = mutableMapOf<Int, () -> Unit>()
        var next = 1
        fun add(menu: android.view.Menu, label: String, run: () -> Unit) {
            actions[next] = run
            menu.add(0, next++, 0, label)
        }
        val top = popup.menu
        val tab = Tabs.current
        if (tab?.canGoForward == true) add(top, "Forward") { tab.session.goForward() }
        add(top, "Reload") { tab?.session?.reload() }
        add(top, "New tab") { openTab(home(), true) }
        val plugins = Engine.plugins.filter { it.enabled && Engine.extensions.containsKey(it.id) }
        // Plugins that sit in desktop Wisp's toolbar (bookmarks, passwords)
        // are at the top; the ones kept in its ☰ menu go under More.
        for (p in plugins.filter { it.toolbar }) {
            for (a in p.actions) add(top, a.label) { runAction(p.id, a.id, a.page) }
        }
        val running = Downloads.jobs.count { it.state == Downloads.State.RUNNING }
        add(top, if (running > 0) "Downloads ($running)" else "Downloads") { startActivity(Intent(this, DownloadsActivity::class.java)) }
        add(top, "History") { showHistory() }

        val privacy = top.addSubMenu("Privacy & security")
        add(privacy, "Security level: ${levelName(Engine.level(this))}") { showLevel() }
        add(privacy, "Route: ${routeName(Engine.route(this))}") { showRoute() }
        add(privacy, "Tor bridges: ${bridgesName(Tor.bridges(this))}") { showBridges() }
        add(privacy, "Wisp password") { changePassword() }
        add(privacy, "Duress password") { askDuress() }
        add(privacy, "Wipe everything…") { askWipe() }

        val more = top.addSubMenu("More")
        for (p in plugins.filter { !it.toolbar }) {
            for (a in p.actions) add(more, a.label) { runAction(p.id, a.id, a.page) }
        }
        add(more, "Settings") { showSettings() }
        add(more, DARK_LABEL) {
            Palette.choose(this, !palette.dark)
            repaint()
        }
        more.getItem(more.size() - 1).setCheckable(true).setChecked(palette.dark)
        if (prefs.getBoolean("page_console", false)) add(more, "Page console") { showConsole() }
        add(more, "Plugins") { showPlugins() }
        add(more, "Sync account…") { showSync() }
        add(more, "Check for updates") { checkUpdates() }
        add(more, "Close all tabs") {
            closeAllTabs()
            openTab(home(), true)
        }
        popup.setOnMenuItemClickListener { item -> actions[item.itemId]?.let { it(); true } ?: false }
        popup.show()
    }

    private fun runAction(plugin: String, action: String, page: String?) {
        val tab = Tabs.current
        if (page != null) {
            val base = Engine.extensions[plugin]?.metaData?.baseUrl ?: return
            // A tab of its own, at full size: without ?tab=, which tells a
            // plugin's page it's in a small pop-up under a toolbar button
            // (desktop Wisp's), the Passwords and Bookmarks pages laid out
            // half as wide as the phone.
            openTab(base + page, true)
            return
        }
        val data = JSONObject().put("id", action).put("url", tab?.url ?: JSONObject.NULL).put("title", tab?.title ?: JSONObject.NULL)
        Plugins.emit(plugin, tab?.session, "action", data)
    }

    /** History, while it's up. */
    private var history: HistoryScreen? = null

    private fun showHistory() {
        work.execute {
            val visits = runCatching { Engine.core.history() }.getOrDefault(emptyList()).take(5000)
            main.post {
                if (visits.isEmpty()) {
                    val why = if (Engine.config.optBoolean("save_history", false)) "No history yet" else "History is off: turn on Save history in Settings"
                    Toast.makeText(this, why, Toast.LENGTH_LONG).show()
                    return@post
                }
                if (isFinishing || isDestroyed || hiddenAt > 0) return@post
                history?.dismiss()
                history = HistoryScreen(this, palette, visits, { openTab(it, true) }) { work.execute { runCatching { Engine.core.clearHistory() } } }
                    .apply { setOnDismissListener { history = null }; show() }
            }
        }
    }

    // ---- settings ----

    private class Setting(val label: String, val key: String, val default: Boolean, val restart: Boolean = false)

    private val settings = listOf(
        Setting("HTTPS only", "https_only", true),
        Setting("Remove tracking parameters", "strip_tracking_params", true),
        Setting("Block cross-site cookies", "block_third_party_cookies", true),
        Setting("Tracking protection", "tracking_prevention", true, restart = true),
        Setting("JavaScript", "javascript", true),
        Setting("WebGL (Standard level only)", "webgl", false),
        Setting("WebRTC (Standard level, not on Tor)", "webrtc", false),
        Setting("Save history", "save_history", false),
        Setting("Reopen tabs", "restore_tabs", false),
        Setting("Keep cookies and site data", "persistent_profile", false, restart = true),
    )

    private fun showSettings() {
        val cfg = Engine.config
        val labels = (settings.map { it.label } + DARK_LABEL + "Allow screenshots of Wisp" + "Page console (for finding why a site fails)").toTypedArray()
        val checked = (settings.map { cfg.optBoolean(it.key, it.default) } + palette.dark + prefs.getBoolean("screenshots", false) + prefs.getBoolean("page_console", false)).toBooleanArray()
        val before = checked.copyOf()
        SecureDialog(this)
            .setTitle("Settings")
            .setMultiChoiceItems(labels, checked) { _, i, on -> checked[i] = on }
            .setPositiveButton("Save") { _, _ ->
                val changes = JSONObject()
                settings.forEachIndexed { i, s -> if (checked[i] != before[i]) changes.put(s.key, checked[i]) }
                val dark = checked[settings.size]
                val screenshots = checked[settings.size + 1]
                val console = checked[settings.size + 2]
                val restart = settings.indices.any { checked[it] != before[it] && settings[it].restart }
                try {
                    if (changes.length() > 0) Engine.core.setConfig(changes.toString())
                } catch (e: Exception) {
                    Toast.makeText(this, e.message, Toast.LENGTH_LONG).show()
                }
                prefs.edit().putBoolean("screenshots", screenshots).putBoolean("page_console", console).apply()
                // Only when changed: until then Wisp is as the phone is.
                if (dark != before[settings.size]) Palette.choose(this, dark)
                repaint()
                applyScreenPrivacy()
                applyConsole()
                Engine.reloadConfig()
                applyLive()
                if (restart) Toast.makeText(this, "Some changes take effect when Wisp next starts", Toast.LENGTH_LONG).show()
            }
            .setNegativeButton("Cancel", null)
            .show()
    }

    /** What GeckoView can change while it runs; pages pick it up as they reload. */
    private fun applyLive() {
        val cfg = Engine.config
        val s = Engine.runtime.settings
        s.setAllowInsecureConnections(if (cfg.optBoolean("https_only", true)) GeckoRuntimeSettings.HTTPS_ONLY else GeckoRuntimeSettings.ALLOW_ALL)
        val cb = s.contentBlocking
        val behavior = Engine.cookieBehavior(cfg)
        cb.setCookieBehavior(behavior)
        cb.setCookieBehaviorPrivateMode(behavior)
        cb.setQueryParameterStrippingEnabled(cfg.optBoolean("strip_tracking_params", true))
        cb.setQueryParameterStrippingPrivateBrowsingEnabled(cfg.optBoolean("strip_tracking_params", true))
        Engine.applyPrefs(this)
    }

    // ---- page console ----

    /**
     * Pages' console messages (errors, media errors) into Android's log,
     * where Wisp can show them: only while Page console is on, as they
     * name the pages you visit.
     */
    private fun applyConsole() {
        val debuggable = applicationInfo.flags and android.content.pm.ApplicationInfo.FLAG_DEBUGGABLE != 0
        runCatching { Engine.runtime.settings.setConsoleOutputEnabled(debuggable || prefs.getBoolean("page_console", false)) }
    }

    /** ☰ → More → Page console: the last of what pages (and their video) reported. */
    private fun showConsole() {
        work.execute {
            val text = runCatching {
                // Wisp's own log only: Android shows an app nothing else.
                val p = ProcessBuilder("logcat", "-d", "-v", "time", "-t", "3000", "*:W", "GeckoConsole:V")
                    .redirectErrorStream(true).start()
                val lines = p.inputStream.bufferedReader().readLines()
                p.waitFor()
                lines.filter { l ->
                    "GeckoConsole" in l || "Gecko" in l || "Media" in l || "media" in l || "Codec" in l || " E/" in l || " F/" in l
                }.takeLast(400).joinToString("\n")
            }.getOrElse { "Couldn't read the log: ${it.message}" }
                .ifEmpty { "Nothing yet: open the site that fails, try to play its video, then come back here." }
            main.post {
                val view = TextView(this).apply {
                    setText(text)
                    setTextIsSelectable(true)
                    textSize = 11f
                    typeface = android.graphics.Typeface.MONOSPACE
                    val pad = (12 * resources.displayMetrics.density).toInt()
                    setPadding(pad, pad, pad, pad)
                }
                SecureDialog(this)
                    .setTitle("Page console")
                    .setView(android.widget.ScrollView(this).apply { addView(view) })
                    .setPositiveButton("Copy") { _, _ ->
                        val clip = getSystemService(android.content.ClipboardManager::class.java)
                        clip?.setPrimaryClip(android.content.ClipData.newPlainText("Wisp page console", text))
                        Toast.makeText(this, "Copied", Toast.LENGTH_SHORT).show()
                    }
                    .setNegativeButton("Close", null)
                    .show()
            }
        }
    }

    // ---- screen privacy, security level, route, wipe ----

    /** No screenshots of Wisp, and a blank card in the recent apps, unless allowed. */
    private fun applyScreenPrivacy() {
        if (prefs.getBoolean("screenshots", false)) window.clearFlags(WindowManager.LayoutParams.FLAG_SECURE)
        else window.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
    }

    private fun levelName(level: Engine.Level) = when (level) {
        Engine.Level.STANDARD -> "Standard"
        Engine.Level.SAFER -> "Safer"
        Engine.Level.SAFEST -> "Safest"
    }

    private fun showLevel() {
        val levels = Engine.Level.entries
        val labels = arrayOf(
            "Standard\nEverything works, fastest. WebGPU, asm.js and rarely used font formats are still off.",
            "Safer\nNo JIT compilers (most browser exploits go through them), no WebAssembly, WebGL, WebRTC or MathML. Heavy sites are slower.",
            "Safest\nAlso no JavaScript at all and only the phone's own fonts. Many sites break.",
        )
        SecureDialog(this)
            .setTitle("Security level")
            .setSingleChoiceItems(labels, levels.indexOf(Engine.level(this))) { dialog, i ->
                Engine.setLevel(this, levels[i])
                Engine.applyPrefs(this)
                dialog.dismiss()
                if (levels[i] == Engine.running) {
                    Toast.makeText(this, "Security level: ${levelName(levels[i])}", Toast.LENGTH_SHORT).show()
                } else {
                    offerRestart(levels[i])
                }
            }
            .setNegativeButton("Cancel", null)
            .show()
    }

    private fun offerRestart(level: Engine.Level) {
        val tabs = if (Engine.config.optBoolean("restore_tabs", false)) "Your tabs open again." else "Your open tabs close."
        SecureDialog(this)
            .setTitle("Restart Wisp?")
            .setMessage("${levelName(level)} is only in force once Wisp restarts. Until then pages may still run at ${levelName(Engine.running)}. $tabs")
            .setPositiveButton("Restart now") { _, _ -> restartWisp() }
            .setNegativeButton("Later", null)
            .show()
    }

    /**
     * End Wisp, its pages' processes with it, and start it again. [link]:
     * one another app had just handed it. Never the page that was open:
     * Android would keep its address in the recent apps.
     */
    private fun restartWisp(link: String? = null) = saveTabs {
        main.post {
            val again = Intent.makeRestartActivityTask(android.content.ComponentName(this, MainActivity::class.java))
            if (link != null) again.setAction(Intent.ACTION_VIEW).setData(Uri.parse(link))
            startActivity(again)
            Runtime.getRuntime().exit(0)
        }
    }

    private fun routeName(route: Engine.Route) = when (route) {
        Engine.Route.DIRECT -> "direct"
        Engine.Route.TOR -> "Tor"
        Engine.Route.ORBOT -> "Orbot"
    }

    private fun showRoute() {
        val routes = Engine.Route.entries
        val labels = arrayOf(
            "Direct\nStraight out, through your VPN if one is on.",
            "Tor (built in)\nEverything goes through Tor, names looked up there too. Slower; nothing loads until it's connected.",
            "Orbot\nThrough the Orbot app's Tor instead, if you run it. Wisp can't tell Orbot from another app listening on its port (9050), so the built-in Tor is safer.",
        )
        SecureDialog(this)
            .setTitle("Route")
            .setSingleChoiceItems(labels, routes.indexOf(Engine.route(this))) { dialog, i ->
                dialog.dismiss()
                if (routes[i] == Engine.route(this)) return@setSingleChoiceItems
                SecureDialog(this)
                    .setTitle("Switch to ${routeName(routes[i])}?")
                    .setMessage("Every tab closes and cookies and site data are cleared first, so no site you had open sees you arrive by the other route.")
                    .setPositiveButton("Switch") { _, _ -> switchRoute(routes[i]) }
                    .setNegativeButton("Cancel", null)
                    .show()
            }
            .setNegativeButton("Cancel", null)
            .show()
    }

    private fun bridgesName(kind: Tor.Bridges) = when (kind) {
        Tor.Bridges.NONE -> "none"
        Tor.Bridges.OBFS4 -> "obfs4"
        Tor.Bridges.SNOWFLAKE -> "Snowflake"
        Tor.Bridges.MEEK -> "meek"
        Tor.Bridges.CUSTOM -> "your own"
    }

    /**
     * Bridges for the built-in Tor, where Tor itself is blocked: the Tor
     * Project's built-in ones, or lines of your own (from
     * bridges.torproject.org, its Telegram bot or email address, or a friend).
     */
    private fun showBridges() {
        val kinds = Tor.Bridges.entries
        val labels = arrayOf(
            "None\nStraight to the Tor network. Fine where Tor isn't blocked.",
            "obfs4 (built in)\nLooks like random noise. Works in many places; the built-in bridges are well known and blocked in some.",
            "Snowflake (built in)\nThrough volunteers' browsers, set up via a CDN. Often works where others are blocked, e.g. China and Iran. Slower.",
            "meek (built in)\nLooks like visits to a big CDN. Slow, but hard to block.",
            "Your own bridges\nobfs4, webtunnel, Snowflake or meek lines you got yourself: the hardest to block.",
        )
        SecureDialog(this)
            .setTitle("Tor bridges")
            .setSingleChoiceItems(labels, kinds.indexOf(Tor.bridges(this))) { dialog, i ->
                dialog.dismiss()
                if (kinds[i] == Tor.Bridges.CUSTOM) return@setSingleChoiceItems askCustomBridges()
                Tor.setBridges(this, kinds[i], Tor.customBridges(this))
                restartTor()
            }
            .setNegativeButton("Cancel", null)
            .show()
    }

    private fun askCustomBridges() {
        val field = EditText(this).private().apply {
            hint = "obfs4 1.2.3.4:443 FINGERPRINT cert=… iat-mode=0"
            setText(Tor.customBridges(this@MainActivity))
            minLines = 3
            textSize = 13f
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_MULTI_LINE or InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS
            imeOptions = EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING
        }
        SecureDialog(this)
            .setTitle("Your own bridges")
            .setMessage("One bridge line per line. Get some at bridges.torproject.org, from @GetBridgesBot on Telegram, or by emailing bridges@torproject.org.")
            .setView(form(field))
            .setPositiveButton("Use") { _, _ ->
                val text = field.text.toString()
                if (Tor.parse(text).isEmpty()) {
                    Toast.makeText(this, "No bridge lines Wisp can use in that", Toast.LENGTH_LONG).show()
                } else {
                    Tor.setBridges(this, Tor.Bridges.CUSTOM, text)
                    restartTor()
                }
            }
            .setNegativeButton("Cancel", null)
            .show()
    }

    /** New bridges take effect now when on Tor (and at the next start otherwise). */
    private fun restartTor() {
        if (Engine.route(this) != Engine.Route.TOR) {
            Toast.makeText(this, "Used when the route is Tor", Toast.LENGTH_SHORT).show()
            return
        }
        Tor.stop(this)
        startRoute()
    }

    /**
     * Nothing a site had on one route follows you onto another: every tab's
     * session is closed (background ones too, so none keeps running with its
     * cookies), cookies, site storage and caches go, and a new tab opens only
     * once Gecko has the new route's settings.
     */
    private fun switchRoute(route: Engine.Route) {
        closeAllTabs()
        Engine.shutRoute()
        Engine.setRoute(this, route)
        val fresh = { startRoute { if (Tabs.list.isEmpty()) openTab(home(), true) } }
        Engine.runtime.storageController.clearData(StorageController.ClearFlags.ALL).accept({ fresh() }, { fresh() })
        Toast.makeText(this, "Tabs closed and site data cleared for the new route", Toast.LENGTH_SHORT).show()
    }

    /** Close every tab (and its session), leaving none open. */
    private fun closeAllTabs() {
        Tabs.pending.toList().forEach { dropPending(it) }
        Tabs.list.toList().forEach { it.close() }
        Tabs.list.clear()
        Tabs.current = null
        gecko.releaseSession()
        updateTabCount()
    }

    /**
     * Start (or stop) the built-in Tor for the route, and point Gecko at it;
     * [then] runs once Gecko has the route's settings.
     */
    private fun startRoute(then: () -> Unit = {}) {
        val route = Engine.route(this)
        if (route != Engine.Route.TOR) Tor.stop(this)
        Engine.applyPrefs(this).accept({ then() }, { then() })
        when (route) {
            Engine.Route.ORBOT -> checkOrbot()
            Engine.Route.TOR -> {
                if (!Tor.ready) showConnecting()
                Tor.start(this) { status ->
                    main.post {
                        // Gecko couldn't be pointed at Tor: that message stays.
                        if (Engine.routeFailed) return@post
                        when (status) {
                            org.torproject.jni.TorService.STATUS_ON -> {
                                hideNotice()
                                Toast.makeText(this, "Connected to Tor", Toast.LENGTH_SHORT).show()
                                Tabs.current?.takeIf { it.progress < 100 || it.url != "about:blank" }?.session?.reload()
                                // The weekly update check, only ever over Tor.
                                if (Updates.due(this)) Updates.check(this) { release, _ -> if (release != null) offerUpdate(release) }
                            }
                            org.torproject.jni.TorService.STATUS_STARTING -> {}
                            Tor.BRIDGES_FAILED -> showNotice("Tor's bridges didn't start, so Tor wasn't started either", "Bridges" to { showBridges() })
                            else -> showNotice("Tor isn't connected: pages won't load until it is", "Try again" to { Tor.stop(this); startRoute() })
                        }
                    }
                }
            }
            Engine.Route.DIRECT -> {}
        }
    }

    private fun showConnecting() =
        showNotice(if (Tor.bridges(this) == Tor.Bridges.NONE) "Connecting to Tor… pages load once it's connected" else "Connecting to Tor through bridges… pages load once it's connected")

    /**
     * Wipe everything Wisp keeps: tabs, history, the vault (saved logins,
     * bookmarks and the sync login on this phone), cookies, site data and
     * settings, as Android's own "Clear storage" does. Synced copies on the
     * sync service stay there.
     */
    private fun askWipe() {
        SecureDialog(this)
            .setTitle("Wipe everything?")
            .setMessage("Every tab, your history, the vault with your saved passwords, bookmarks and sync login, cookies, site data and settings are deleted from this phone, and Wisp closes. This can't be undone. Your downloads go too, except copies you saved to the phone or shared. What's on your sync service stays there.")
            .setPositiveButton("Wipe") { _, _ ->
                (getSystemService(ACTIVITY_SERVICE) as android.app.ActivityManager).clearApplicationUserData()
            }
            .setNegativeButton("Cancel", null)
            .show()
    }

    /**
     * Orbot listens on 127.0.0.1:9050 while it runs; without it pages don't
     * load (never around it). Any app can listen on that port, and Wisp
     * can't tell which one does: the route's description says so.
     */
    private fun checkOrbot() {
        work.execute {
            val up = runCatching { Socket().use { it.connect(InetSocketAddress("127.0.0.1", Engine.ORBOT_PORT), 1500) }; true }.getOrDefault(false)
            if (up) return@execute
            main.post {
                showNotice("Orbot isn't running: pages won't load until it is",
                    "Start Orbot" to {
                        try {
                            sendBroadcast(Intent("org.torproject.android.intent.action.START").setPackage("org.torproject.android"))
                            startActivity(packageManager.getLaunchIntentForPackage("org.torproject.android")!!)
                        } catch (e: Exception) {
                            Toast.makeText(this, "Orbot isn't installed", Toast.LENGTH_LONG).show()
                        }
                    })
            }
        }
    }

    private fun showPlugins() {
        val list = Engine.plugins
        val labels = list.map { it.name }.toTypedArray()
        val checked = list.map { it.enabled }.toBooleanArray()
        SecureDialog(this)
            .setTitle("Plugins")
            .setMultiChoiceItems(labels, checked) { _, i, on -> checked[i] = on }
            .setPositiveButton("Save") { _, _ ->
                val changed = list.indices.filter { checked[it] != list[it].enabled }
                if (changed.isEmpty()) return@setPositiveButton
                for (i in changed.drop(1)) Engine.core.setPluginEnabled(list[i].id, checked[i])
                Engine.setPluginEnabled(this, list[changed[0]].id, checked[changed[0]]) {
                    Toast.makeText(this, "Reload pages to apply", Toast.LENGTH_SHORT).show()
                }
            }
            .setNegativeButton("Cancel", null)
            .show()
    }

    // ---- the sync account ----

    /**
     * The xBrowserSync account bookmarks and passwords sync with, as on
     * desktop (☰ → Sync account…): the same ID and password on each device
     * share them.
     */
    private fun showSync() {
        if (!Engine.core.vaultStatus().unlocked) {
            Toast.makeText(this, "Unlock Wisp first: the sync login is kept in its vault", Toast.LENGTH_LONG).show()
            return unlockVault { showSync() }
        }
        val account = runCatching { Engine.core.syncAccount() }.getOrNull()
        fun field(hint: String, text: String) = EditText(this).private().apply {
            this.hint = hint
            setText(text)
            setSingleLine()
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS
            imeOptions = EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING
        }
        val service = field("Service", account?.service ?: uniffi.wisp_ffi.defaultSyncService())
        val id = field("Sync ID", account?.id ?: "")
        val password = passwordField("Password").apply { setText(account?.password ?: "") }
        val show = android.widget.CheckBox(this).apply {
            text = "Show password"
            setOnCheckedChangeListener { _, on ->
                password.inputType = InputType.TYPE_CLASS_TEXT or
                    (if (on) InputType.TYPE_TEXT_VARIATION_VISIBLE_PASSWORD else InputType.TYPE_TEXT_VARIATION_PASSWORD)
            }
        }
        val status = TextView(this).apply {
            text = if (account != null) "Connected." else
                "Not set up: bookmarks and passwords stay on this phone, and no sync service is contacted. \"Create new\" makes an account on the service above; \"Use this account\" connects to yours. Either sends what's kept here, encrypted."
        }
        val dialog = SecureDialog(this)
            .setTitle("Sync account")
            .setMessage("Bookmarks and passwords are encrypted on this phone and synced with xBrowserSync. Enter the same sync ID and password as on your other devices to share them.")
            .setView(form(service, id, password, show, status))
            .setPositiveButton("Use this account", null)
            .setNeutralButton("Create new", null)
            .setNegativeButton("Close", null)
            .show()
        val use = dialog.getButton(AlertDialog.BUTTON_POSITIVE)
        val create = dialog.getButton(AlertDialog.BUTTON_NEUTRAL)
        fun busy(on: Boolean) {
            use.isEnabled = !on
            create.isEnabled = !on
        }
        use.setOnClickListener {
            val (svc, sid, pw) = Triple(service.text.toString().trim(), id.text.toString().trim(), password.text.toString())
            if (sid.isEmpty() || pw.isEmpty()) {
                status.text = "Enter a sync ID and password."
                return@setOnClickListener
            }
            busy(true)
            status.text = "Checking…"
            work.execute {
                val e = runCatching { Engine.core.syncUseAccount(svc, sid, pw) }.exceptionOrNull()
                main.post {
                    busy(false)
                    status.text = if (e == null) "Connected. Bookmarks and passwords now sync with this account."
                    else "Couldn't use this account: ${e.message}"
                }
            }
        }
        create.setOnClickListener {
            busy(true)
            status.text = "Creating account…"
            val svc = service.text.toString().trim()
            work.execute {
                val r = runCatching { Engine.core.syncCreateAccount(svc) }
                main.post {
                    busy(false)
                    r.onSuccess {
                        id.setText(it.id)
                        password.setText(it.password)
                        status.text = "New account created. Keep the ID and password to sync your other devices."
                    }.onFailure { status.text = "Couldn't create an account: ${it.message}" }
                }
            }
        }
    }

    // ---- file pickers ----

    private var pickFile: ((List<Uri>?) -> Unit)? = null
    private var pickRequest = PICK_FILES

    /** Choose files for a page (`<input type=file>`, a plugin's Import…). */
    fun chooseFiles(mimeTypes: Array<String>?, multiple: Boolean, done: (List<Uri>?) -> Unit) {
        pickFile?.invoke(null)
        pickFile = done
        // Android's names for files don't always match a page's list (a CSV
        // can be text/comma-separated-values): only pictures, video and sound
        // narrow the picker; otherwise every file is offered, and the page
        // checks what it gets.
        val media = mimeTypes.orEmpty().filter { it.contains('/') }
        val types = if (media.isNotEmpty() && media.all { it.startsWith("image/") || it.startsWith("video/") || it.startsWith("audio/") }) media else emptyList()
        val intent = Intent(Intent.ACTION_OPEN_DOCUMENT).addCategory(Intent.CATEGORY_OPENABLE).apply {
            type = if (types.size == 1) types[0] else "*/*"
            if (types.size > 1) putExtra(Intent.EXTRA_MIME_TYPES, types.toTypedArray())
            putExtra(Intent.EXTRA_ALLOW_MULTIPLE, multiple)
        }
        // Android's own file picker, or on a phone without one any app that
        // can hand over a file.
        for (action in listOf(Intent.ACTION_OPEN_DOCUMENT, Intent.ACTION_GET_CONTENT)) {
            // A request nobody can answer also comes back as cancelled, later:
            // a number each, so it isn't taken for the next one's answer.
            pickRequest = if (pickRequest == PICK_FILES) PICK_FILES + 1 else PICK_FILES
            try {
                @Suppress("DEPRECATION")
                startActivityForResult(intent.setAction(action), pickRequest)
                return
            } catch (e: ActivityNotFoundException) {
                continue
            }
        }
        pickFile = null
        Toast.makeText(this, "No app on this phone can choose a file", Toast.LENGTH_LONG).show()
        done(null)
    }

    @Deprecated("Deprecated in Java")
    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
        @Suppress("DEPRECATION")
        super.onActivityResult(requestCode, resultCode, data)
        if (requestCode != pickRequest) return
        val done = pickFile ?: return
        pickFile = null
        if (resultCode != RESULT_OK || data == null) return done(null)
        val clip = data.clipData
        val uris = if (clip != null) (0 until clip.itemCount).map { clip.getItemAt(it).uri } else listOfNotNull(data.data)
        done(uris.ifEmpty { null })
    }

    // ---- downloads ----

    private fun fileName(response: WebResponse): String {
        val disposition = response.headers["Content-Disposition"] ?: response.headers["content-disposition"]
        val fromHeader = disposition?.let { Regex("filename\\*?=(?:UTF-8'')?\"?([^\";]+)").find(it)?.groupValues?.get(1) }
        if (fromHeader == null && response.uri.startsWith("blob:")) {
            // Made by the page, whose address for it is only a number.
            val mime = (response.headers["Content-Type"] ?: response.headers["content-type"])?.substringBefore(';')?.trim()
            val ext = android.webkit.MimeTypeMap.getSingleton().getExtensionFromMimeType(mime) ?: return "download"
            return "download.$ext"
        }
        val raw = fromHeader ?: Uri.parse(response.uri).lastPathSegment ?: "download"
        return Uri.decode(raw).replace(Regex("[/\\\\:*?\"<>|\\x00-\\x1f]"), "_").trim('.', ' ').ifEmpty { "download" }.take(120)
    }

    private fun askDownload(response: WebResponse) {
        val name = fileName(response)
        val size = response.headers["Content-Length"]?.toLongOrNull()?.let { " (${android.text.format.Formatter.formatShortFileSize(this, it)})" } ?: ""
        SecureDialog(this)
            .setTitle("Download")
            .setMessage("Download $name$size into Wisp?" + (Uri.parse(response.uri).host?.let { "\n\nFrom $it" } ?: ""))
            .setPositiveButton("Save") { _, _ -> save(response, name) }
            .setNegativeButton("Cancel") { _, _ -> work.execute { runCatching { response.body?.close() } } }
            .show()
    }

    private fun save(response: WebResponse, name: String) {
        // Android 13 and later ask before an app shows notifications: the
        // download's progress shows in one (and in ☰ → Downloads either way).
        if (Build.VERSION.SDK_INT >= 33 &&
            checkSelfPermission(android.Manifest.permission.POST_NOTIFICATIONS) != android.content.pm.PackageManager.PERMISSION_GRANTED &&
            !prefs.getBoolean("asked_notifications", false)
        ) {
            prefs.edit().putBoolean("asked_notifications", true).apply()
            requestPermissions(arrayOf(android.Manifest.permission.POST_NOTIFICATIONS), 2)
        }
        Downloads.start(this, response, name)
        Toast.makeText(this, "Downloading $name: see ☰ → Downloads", Toast.LENGTH_SHORT).show()
    }

    // ---- the vault ----

    private fun passwordField(hint: String) = EditText(this).private().apply {
        this.hint = hint
        inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_PASSWORD
        imeOptions = EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING
    }

    private fun form(vararg views: View) = LinearLayout(this).apply {
        orientation = LinearLayout.VERTICAL
        setPadding(dp(20), dp(8), dp(20), 0)
        views.forEach { addView(it) }
    }

    /** Slow vault work (Argon2id) off the UI thread, then `done` with its error, if any. */
    private fun vaultWork(what: String, f: () -> Unit, done: (String?) -> Unit) {
        val wait = SecureDialog(this).setMessage(what).setCancelable(false).show()
        work.execute {
            val error = runCatching(f).exceptionOrNull()?.let { it.message ?: it.toString() }
            main.post { wait.dismiss(); done(error) }
        }
    }

    /**
     * Before the first tab: the vault (saved logins, bookmarks, history and
     * tabs) is set up or unlocked, as on desktop. Put off, Wisp runs as if
     * nothing were kept.
     */
    private fun askVault(then: () -> Unit) {
        val status = Engine.core.vaultStatus()
        when {
            status.downgraded -> SecureDialog(this)
                .setTitle("Your Wisp password is gone")
                .setMessage("Wisp's vault had a password and now has none, but Wisp didn't remove it: something else replaced the file. Use it without a password only if you did that yourself.")
                .setPositiveButton("Use it anyway") { _, _ -> Engine.core.vaultAcceptDowngrade(); then() }
                .setNegativeButton("Not now") { _, _ -> then() }
                .setCancelable(false)
                .show()
            !status.exists -> setupVault(then)
            !status.unlocked -> unlockVault(then)
            else -> then()
        }
    }

    /** The first vault, or one in place of a damaged one (which is kept under another name). */
    private fun newVault(password: String?) =
        if (Engine.core.vaultStatus().damaged) Engine.core.vaultStartOver(password) else Engine.core.vaultCreate(password)

    /** The vault's file can't be read: nothing is replaced unless you say so. */
    private fun damagedVault(then: () -> Unit) {
        SecureDialog(this)
            .setTitle("Wisp's vault is damaged")
            .setMessage("The file that holds the key to what Wisp keeps can't be read. Your saved logins, bookmarks, history and tabs are still on this phone, but can't be opened without it, and nothing has been changed.\n\nStarting over sets up a new, empty vault; what's there now is kept under other names. Logins and bookmarks you sync come back once you connect your sync account again.")
            .setPositiveButton("Start over") { _, _ -> setupVault(then) }
            .setNegativeButton("Not now") { _, _ -> then() }
            .setCancelable(false)
            .show()
    }

    private fun setupVault(then: () -> Unit) {
        val one = passwordField("Password")
        val two = passwordField("Password again")
        SecureDialog(this)
            .setTitle("Choose a Wisp password")
            .setMessage("It locks your saved logins, bookmarks, history and tabs on this phone. Without one they're still kept, sealed with a key stored beside them.")
            .setView(form(one, two))
            .setCancelable(false)
            .setPositiveButton("Use password") { _, _ ->
                val pw = one.text.toString()
                when {
                    pw.isEmpty() -> { Toast.makeText(this, "Type a password, or choose No password", Toast.LENGTH_LONG).show(); setupVault(then) }
                    pw != two.text.toString() -> { Toast.makeText(this, "The passwords differ", Toast.LENGTH_LONG).show(); setupVault(then) }
                    else -> vaultWork("Setting up…", { newVault(pw) }) { e -> if (e != null) Toast.makeText(this, e, Toast.LENGTH_LONG).show(); then() }
                }
            }
            .setNegativeButton("No password") { _, _ -> vaultWork("Setting up…", { newVault(null) }) { _ -> then() } }
            .show()
    }

    private fun unlockVault(then: () -> Unit) {
        if (Engine.core.vaultStatus().damaged) return damagedVault(then)
        val field = passwordField("Wisp password")
        SecureDialog(this)
            .setTitle("Unlock Wisp")
            .setView(form(field))
            .setCancelable(false)
            .setPositiveButton("Unlock") { _, _ ->
                val typed = field.text.toString()
                vaultWork("Unlocking…", {
                    // The duress password: everything goes, and Wisp closes.
                    if (Duress.isSet(this) && Duress.matches(this, typed)) Duress.wipe(this)
                    Engine.core.vaultUnlock(typed)
                }) { e ->
                    if (e != null) {
                        Toast.makeText(this, e, Toast.LENGTH_LONG).show()
                        unlockVault(then)
                    } else then()
                }
            }
            .setNegativeButton("Not now") { _, _ -> then() }
            .show()
    }

    /**
     * A second password that wipes everything when typed where Wisp asks
     * for its password ([Duress]). Only with a Wisp password: without one,
     * Wisp never asks.
     */
    private fun askDuress() {
        val status = Engine.core.vaultStatus()
        if (!status.hasPassword) {
            Toast.makeText(this, "Choose a Wisp password first: Wisp asks for it, and the duress password goes in its place", Toast.LENGTH_LONG).show()
            return
        }
        if (!status.unlocked) return unlockVault {}
        val one = passwordField("Duress password")
        val two = passwordField("Duress password again")
        SecureDialog(this)
            .setTitle("Duress password")
            .setMessage("Typed where Wisp asks for its password, it wipes everything on this phone at once (logins, bookmarks, history, tabs, downloads, cookies, settings) and closes Wisp, which then starts as new. What's on your sync service stays there. Long-pressing Wisp's icon offers \"Wipe Wisp now\" too.")
            .setView(form(one, two))
            .setPositiveButton(if (Duress.isSet(this)) "Change" else "Set") { _, _ ->
                val pw = one.text.toString()
                when {
                    pw.isEmpty() -> Toast.makeText(this, "Type a password", Toast.LENGTH_LONG).show()
                    pw != two.text.toString() -> Toast.makeText(this, "The passwords differ", Toast.LENGTH_LONG).show()
                    else -> {
                        val wait = SecureDialog(this).setMessage("Setting it…").setCancelable(false).show()
                        work.execute {
                            // Never the Wisp password itself, or unlocking would wipe.
                            val same = runCatching { Engine.core.vaultUnlock(pw) }.isSuccess
                            if (!same) Duress.set(this, pw)
                            main.post {
                                wait.dismiss()
                                Toast.makeText(this, if (same) "That's your Wisp password: choose another" else "Duress password set", Toast.LENGTH_LONG).show()
                            }
                        }
                    }
                }
            }
            .apply {
                if (Duress.isSet(this@MainActivity)) setNeutralButton("Remove") { _, _ ->
                    Duress.set(this@MainActivity, null)
                    Toast.makeText(this@MainActivity, "Duress password removed", Toast.LENGTH_SHORT).show()
                }
            }
            .setNegativeButton("Cancel", null)
            .show()
    }

    private fun changePassword() {
        val status = Engine.core.vaultStatus()
        if (!status.unlocked) return unlockVault {}
        val one = passwordField("New password")
        val two = passwordField("New password again")
        SecureDialog(this)
            .setTitle("Wisp password")
            .setView(form(one, two))
            .setPositiveButton("Change") { _, _ ->
                val pw = one.text.toString()
                if (pw.isEmpty() || pw != two.text.toString()) {
                    Toast.makeText(this, if (pw.isEmpty()) "Type a password" else "The passwords differ", Toast.LENGTH_LONG).show()
                } else {
                    vaultWork("Changing…", { Engine.core.vaultSetPassword(pw) }) { e -> Toast.makeText(this, e ?: "Password changed", Toast.LENGTH_LONG).show() }
                }
            }
            .apply {
                if (status.hasPassword) setNeutralButton("Remove password") { _, _ ->
                    vaultWork("Changing…", { Engine.core.vaultSetPassword(null) }) { e -> Toast.makeText(this@MainActivity, e ?: "Password removed", Toast.LENGTH_LONG).show() }
                }
            }
            .setNegativeButton("Cancel", null)
            .show()
    }
}
