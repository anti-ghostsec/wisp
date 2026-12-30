//! Browser windows and tabs.

use crate::config::Config;
use crate::downloads::{self, Downloads};
use crate::icons;
use crate::plugins::{self, PluginHost, PluginUi};
use crate::privacy;
use crate::useragent;
use crate::state::{SavedTab, Store};
use crate::sync::{self, Account, Sync};
use crate::tooltip::PageTip;
use crate::vault;
use crate::bigcopy;
use crate::share;
use crate::update;
use gtk::prelude::*;
use gtk::{gdk, gio, glib};
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::future::Future;
use std::pin::Pin;
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};
use webkit6::prelude::*;
use webkit6::{
    FindOptions, LoadEvent, NavigationPolicyDecision, NavigationType, NetworkSession, PolicyDecisionType, Settings,
    URISchemeRequest, UserContentManager, WebContext, WebView, WebViewSessionState,
    WebsiteDataTypes,
};

/// State shared by every window: one network session, one web context and
/// one content manager keep memory use flat no matter how many tabs are open.
pub struct Shared {
    pub app: gtk::Application,
    pub config: RefCell<Config>,
    settings: Settings,
    session: NetworkSession,
    context: WebContext,
    ucm: UserContentManager,
    pub plugins: Rc<PluginHost>,
    sync: Rc<Sync>,
    /// Sites the user allowed to open cross-site pop-ups this session.
    popup_allowed: RefCell<HashSet<String>>,
    /// Sites (host and port, see `privacy::http_site`) the user explicitly
    /// allowed to load over plain HTTP this session.
    http_allowed: RefCell<HashSet<String>>,
    /// Whether the content filter lets .onion addresses through (only while
    /// they'd go to Tor).
    onion_open: Cell<bool>,
    /// Whether pages' languages have been set once (see `update_https_filter`).
    languages_set: Cell<bool>,
    /// Goes in the history page's "Clear history" link: only that page
    /// knows it, so no other page can clear history by opening the link.
    history_token: String,
    views: RefCell<Vec<glib::WeakRef<WebView>>>,
    /// With `shared_web_process`, the views new tabs and new plugin views
    /// share a web process with. Plugins get one of their own, so a page
    /// busy loading in a tab doesn't hold up their buttons and pop-ups.
    tab_anchor: RefCell<glib::WeakRef<WebView>>,
    plugin_anchor: RefCell<glib::WeakRef<WebView>>,
    downloads: Rc<Downloads>,
    /// Optional history and saved tabs.
    pub state: Rc<Store>,
    session_save_queued: Cell<bool>,
    /// Whether the video or sound just right-clicked plays on a loop, as
    /// page_fixes.js says it (None: not said, or no media there).
    media_loop: Cell<Option<bool>>,
    /// A drag is in progress somewhere in Wisp.
    drag_active: Cell<bool>,
    /// The bookmarks bars are to be rebuilt (sync data changed).
    bar_queued: Cell<bool>,
    /// What a drop decided, run once the drag has fully ended (see `after_drag`).
    after_drag: RefCell<Vec<Box<dyn FnOnce()>>>,
    /// Owns every open window; widget callbacks only hold weak references.
    windows: RefCell<Vec<Rc<BrowserWindow>>>,
}

struct UiBridge(Weak<Shared>);

impl PluginUi for UiBridge {
    fn open_tab(&self, url: &str, focus: bool) {
        if let Some(win) = self.0.upgrade().and_then(|s| s.last_window()) {
            win.new_tab(Some(url), None, focus);
        }
    }

    fn notify(&self, title: &str, body: &str) {
        if let Some(shared) = self.0.upgrade() {
            let n = gio::Notification::new(title);
            n.set_body(Some(body));
            shared.app.send_notification(None, &n);
        }
    }

    fn plugins_changed(&self) {
        if let Some(shared) = self.0.upgrade() {
            shared.install_plugin_accels();
            for win in shared.windows.borrow().iter() {
                win.rebuild_plugin_bar();
            }
        }
    }

    fn hidden_view(&self) -> WebView {
        let shared = self.0.upgrade().expect("plugins outlive the browser");
        let view = shared.new_web_view(None, true);
        shared.views.borrow_mut().push(view.downgrade());
        view
    }

    fn views(&self) -> Vec<WebView> {
        self.0.upgrade().map(|s| s.views.borrow().iter().filter_map(|w| w.upgrade()).collect()).unwrap_or_default()
    }

    fn current_tab(&self) -> serde_json::Value {
        let tab = self.0.upgrade().and_then(|s| s.last_window()).and_then(|w| w.current_tab());
        match tab {
            Some(t) => serde_json::json!({ "id": t.id, "url": *t.uri.borrow(), "title": *t.title.borrow() }),
            None => serde_json::Value::Null,
        }
    }

    fn go(&self, url: &str) {
        let Some(win) = self.0.upgrade().and_then(|s| s.last_window()) else { return };
        match win.current_tab() {
            Some(tab) => win.navigate(&tab, url),
            None => {
                win.new_tab(Some(url), None, true);
            }
        }
    }

    fn download(&self, url: &str) {
        if let Some(shared) = self.0.upgrade() {
            shared.session.download_uri(url);
        }
    }

    fn open_path(&self, path: &std::path::Path) -> bool {
        match self.0.upgrade().and_then(|s| s.last_window()) {
            Some(win) => {
                win.open_path(path);
                true
            }
            None => crate::launch::open(path),
        }
    }

    fn native_allowed(&self, key: &str) -> bool {
        self.0.upgrade().is_some_and(|s| s.config.borrow().allowed_native_helpers.iter().any(|k| k == key))
    }

    fn allow_native(&self, key: &str) {
        if let Some(shared) = self.0.upgrade() {
            let mut cfg = shared.config.borrow_mut();
            cfg.allowed_native_helpers.push(key.to_string());
            cfg.save();
        }
    }

    fn ask(&self, message: String, detail: String, buttons: &[&str]) -> Pin<Box<dyn Future<Output = Option<i32>>>> {
        let parent = self.0.upgrade().and_then(|s| s.app.active_window().or_else(|| s.last_window().map(|w| w.window.clone().upcast())));
        let dialog = gtk::AlertDialog::builder()
            .message(message)
            .detail(detail)
            .buttons(buttons)
            .cancel_button(0)
            .default_button(0)
            .modal(true)
            .build();
        Box::pin(async move { dialog.choose_future(parent.as_ref()).await.ok() })
    }
}

impl Shared {
    pub fn new(app: &gtk::Application, cfg: Config) -> Rc<Shared> {
        let session = privacy::network_session(&cfg);
        let context = privacy::web_context(&cfg);
        let settings = privacy::settings(&cfg);
        let ucm = UserContentManager::new();
        // Big copies go to Wisp's own clipboard sender (see bigcopy.rs); the
        // handler is seen only by Wisp's page fixes, in their own world.
        if bigcopy::available() {
            ucm.register_script_message_handler("wispcopy", Some("wisp-page-fixes"));
            ucm.connect_script_message_received(Some("wispcopy"), |_, value| {
                if value.is_string() {
                    bigcopy::copy(value.to_str().to_string());
                }
            });
        }
        let sync = Sync::new();
        sync.warm_up();
        let plugins = PluginHost::new(&cfg, &ucm, sync.clone(), &session);
        let shared = Rc::new(Shared {
            app: app.clone(),
            config: RefCell::new(cfg),
            settings,
            session,
            context,
            ucm,
            plugins,
            sync,
            popup_allowed: RefCell::new(HashSet::new()),
            http_allowed: RefCell::new(HashSet::new()),
            onion_open: Cell::new(false),
            languages_set: Cell::new(false),
            history_token: random_token(),
            views: RefCell::new(Vec::new()),
            tab_anchor: RefCell::default(),
            plugin_anchor: RefCell::default(),
            downloads: Downloads::new(),
            state: Store::new(),
            session_save_queued: Cell::new(false),
            media_loop: Cell::new(None),
            drag_active: Cell::new(false),
            bar_queued: Cell::new(false),
            after_drag: RefCell::new(Vec::new()),
            windows: RefCell::new(Vec::new()),
        });
        shared.watch_downloads();
        // The right-clicked video's Loop, said before its menu is made, so
        // the menu can show it's on. Only Wisp's page fixes see the handler.
        shared.ucm.register_script_message_handler("wisploop", Some("wisp-page-fixes"));
        let weak = Rc::downgrade(&shared);
        shared.ucm.connect_script_message_received(Some("wisploop"), move |_, value| {
            if let Some(shared) = weak.upgrade() {
                shared.media_loop.set(value.is_boolean().then(|| value.to_boolean()));
            }
        });
        let weak = Rc::downgrade(&shared);
        shared.sync.connect_changed(move || {
            let Some(shared) = weak.upgrade() else { return };
            // Once for changes that come together (an import, a sync).
            if shared.bar_queued.replace(true) {
                return;
            }
            let again = Rc::downgrade(&shared);
            shared.after_drag(move || {
                if let Some(shared) = again.upgrade() {
                    shared.bar_queued.set(false);
                    for win in shared.windows.borrow().iter() {
                        win.rebuild_bookmarks_bar();
                    }
                }
            });
        });
        shared.plugins.set_ui(Rc::new(UiBridge(Rc::downgrade(&shared))));
        shared.plugins.sync_backgrounds();
        shared.register_scheme();
        shared.update_https_filter(|| {});
        watch_onion_route(&shared);
        shared.install_accels();
        // Nothing saved or opened through Wisp goes into GTK's list of
        // recent files (recently-used.xbel), which other apps show.
        if let Some(settings) = gtk::Settings::default() {
            settings.set_gtk_recent_files_enabled(false);
            settings.set_gtk_recent_files_max_age(0);
            // Pages aren't told to go dark, whatever GTK is set to: only
            // Wisp's own window does (`dark_ui`).
            settings.set_gtk_application_prefer_dark_theme(false);
        }
        install_css();
        apply_dark_ui(shared.config.borrow().dark_ui);
        shared.install_plugin_accels();
        shared
    }

    /// Run `f` once no drag is in progress (soon, if none is), so the item
    /// being dragged isn't rebuilt under the pointer.
    fn after_drag(&self, f: impl FnOnce() + 'static) {
        if self.drag_active.get() {
            self.after_drag.borrow_mut().push(Box::new(f));
        } else {
            glib::idle_add_local_once(f);
        }
    }

    /// Drag-to-reorder inside `container`, whose children are the items:
    /// pressing `handle` and moving the pointer drags `item`, a line marks
    /// where it will land, and releasing calls `on_drop(target, after)`.
    /// Done with a plain pointer gesture inside the window rather than GTK
    /// drag-and-drop, which goes through the X11 drag protocol, a pointer
    /// grab and a separate drag-image window; with some window managers a
    /// second drag that way froze input and then brought Wisp down.
    fn reorderable(
        self: &Rc<Self>,
        handle: &impl IsA<gtk::Widget>,
        item: &impl IsA<gtk::Widget>,
        container: &impl IsA<gtk::Widget>,
        vertical: bool,
        on_drop: impl Fn(gtk::Widget, bool) + 'static,
    ) {
        // Weak: the container holds the handle, which holds this.
        let container = container.clone().upcast::<gtk::Widget>().downgrade();
        let zones = move |_: &gtk::graphene::Point| container.upgrade().map(|container| DropZone { container, vertical, area: None }).into_iter().collect();
        self.reorderable_zones(handle, item, zones, on_drop);
    }

    /// Like `reorderable`, across several containers, which may sit in
    /// popovers (the bookmarks bar and its » menu). `zones` is asked for
    /// them on every pointer move, with the pointer in window coordinates.
    fn reorderable_zones(
        self: &Rc<Self>,
        handle: &impl IsA<gtk::Widget>,
        item: &impl IsA<gtk::Widget>,
        zones: impl Fn(&gtk::graphene::Point) -> Vec<DropZone> + 'static,
        on_drop: impl Fn(gtk::Widget, bool) + 'static,
    ) {
        const MARKS: [&str; 4] = ["wisp-drop-before", "wisp-drop-after", "wisp-drop-above", "wisp-drop-below"];
        let clear = |w: &gtk::Widget| MARKS.iter().for_each(|m| w.remove_css_class(m));
        let (handle, item) = (handle.clone().upcast::<gtk::Widget>(), item.clone().upcast::<gtk::Widget>());
        // (moving, current target and side)
        let state = Rc::new(RefCell::new((false, None::<(gtk::Widget, bool)>)));
        let gesture = gtk::GestureDrag::builder().button(1).build();

        // Weak: `handle` holds the gesture, and with it these handlers; a
        // strong reference would keep every bookmark ever shown alive.
        let (st, me, it, h) = (state.clone(), Rc::downgrade(self), item.downgrade(), handle.downgrade());
        gesture.connect_drag_update(move |g, dx, dy| {
            let (Some(it), Some(h)) = (it.upgrade(), h.upgrade()) else { return };
            let mut s = st.borrow_mut();
            if !s.0 {
                if dx.hypot(dy) < 8.0 {
                    return;
                }
                // A drag, not a click: the item's click gestures stand down.
                s.0 = true;
                g.set_state(gtk::EventSequenceState::Claimed);
                if let Some(me) = me.upgrade() {
                    me.drag_active.set(true);
                }
                it.add_css_class("wisp-dragging");
            }
            let Some((sx, sy)) = g.start_point() else { return };
            let Some(p) = to_window(&h, &gtk::graphene::Point::new((sx + dx) as f32, (sy + dy) as f32)) else { return };
            let mut found = None;
            for zone in zones(&p) {
                let c = &zone.container;
                if !c.is_mapped() {
                    continue;
                }
                if let Some(area) = &zone.area {
                    match from_window(area, &p) {
                        Some(q) if area.contains(q.x() as f64, q.y() as f64) => {}
                        _ => continue,
                    }
                }
                let Some(q) = from_window(c, &p) else { continue };
                let pos = if zone.vertical { q.y() } else { q.x() };
                let mut child = c.first_child();
                while let Some(ch) = child {
                    // The dragged item, or its twin on the bar or in the menu.
                    if ch != it && ch.widget_name() != it.widget_name() && ch.is_visible()
                        && let Some(b) = ch.compute_bounds(c) {
                            let (start, len) = if zone.vertical { (b.y(), b.height()) } else { (b.x(), b.width()) };
                            if pos >= start && pos < start + len {
                                let after = pos > start + len / 2.0;
                                found = Some((ch.clone(), after, MARKS[zone.vertical as usize * 2 + after as usize]));
                            }
                        }
                    child = ch.next_sibling();
                }
                // Past the last item of a list: after it.
                if found.is_none() && zone.area.is_some() {
                    let mut last = c.last_child();
                    while let Some(l) = last.clone().filter(|l| *l == it || l.widget_name() == it.widget_name() || !l.is_visible()) {
                        last = l.prev_sibling();
                    }
                    if let Some(l) = last.filter(|l| l.compute_bounds(c).is_some_and(|b| pos >= if zone.vertical { b.y() } else { b.x() })) {
                        found = Some((l, true, MARKS[zone.vertical as usize * 2 + 1]));
                    }
                }
                if found.is_some() {
                    break;
                }
            }
            if let Some((old, _)) = s.1.take() {
                clear(&old);
            }
            if let Some((t, after, mark)) = found {
                t.add_css_class(mark);
                s.1 = Some((t, after));
            }
        });

        let on_drop = Rc::new(on_drop);
        let (st, me, it) = (state, Rc::downgrade(self), item.downgrade());
        gesture.connect_drag_end(move |_, _, _| {
            let target = {
                let mut s = st.borrow_mut();
                if !s.0 {
                    return;
                }
                s.0 = false;
                s.1.take()
            };
            if let Some(it) = it.upgrade() {
                it.remove_css_class("wisp-dragging");
            }
            if let Some((t, _)) = &target {
                clear(t);
            }
            let (Some(me), on_drop) = (me.upgrade(), on_drop.clone()) else { return };
            // After the gesture has fully finished.
            glib::idle_add_local_once(move || {
                if let Some((t, after)) = target {
                    on_drop(t, after);
                }
                me.drag_active.set(false);
                let jobs: Vec<_> = me.after_drag.borrow_mut().drain(..).collect();
                for job in jobs {
                    job();
                }
            });
        });
        handle.add_controller(gesture);
    }

    /// A web view with Wisp's session, settings and plugins, sharing the web
    /// process of `related` (or of the other tabs, when that's configured).
    fn new_web_view(&self, related: Option<&WebView>, plugin: bool) -> WebView {
        self.views.borrow_mut().retain(|w| w.upgrade().is_some());
        let shared = self.config.borrow().shared_web_process;
        let slot = if plugin { &self.plugin_anchor } else { &self.tab_anchor };
        let anchor = related.cloned().or_else(|| if shared { slot.borrow().upgrade() } else { None });
        let view = match &anchor {
            // The builder does not inherit the content manager from the related
            // view (only webkit_web_view_new_with_related_view does), so pass it
            // explicitly or plugins silently miss every tab but the first.
            Some(r) => WebView::builder()
                .related_view(r)
                .user_content_manager(&self.ucm)
                .settings(&self.settings)
                .build(),
            None => WebView::builder()
                .network_session(&self.session)
                .web_context(&self.context)
                .user_content_manager(&self.ucm)
                .settings(&self.settings)
                .build(),
        };
        if shared && anchor.is_none() {
            slot.borrow().set(Some(&view));
        }
        // Each page loaded gets its plugins' keys (which page asks, for the
        // plugin API), tabs, plugin pages and background pages alike.
        let plugins = Rc::downgrade(&self.plugins);
        view.connect_load_changed(move |v, event| {
            if let (LoadEvent::Committed, Some(plugins)) = (event, plugins.upgrade()) {
                plugins.page_loaded(v);
            }
        });
        view
    }

    /// All plugins in the user's order (☰ menu); ones never placed keep
    /// their discovery order after the rest.
    fn ordered_plugins(&self) -> Vec<Rc<plugins::Plugin>> {
        let order = self.config.borrow().plugin_order.clone();
        let mut list = self.plugins.plugins.clone();
        list.sort_by_key(|p| order.iter().position(|id| *id == p.manifest.id).unwrap_or(usize::MAX));
        list
    }

    fn in_toolbar(&self, p: &plugins::Plugin) -> bool {
        let cfg = self.config.borrow();
        let id = &p.manifest.id;
        if p.manifest.toolbar { !cfg.toolbar_hidden.contains(id) } else { cfg.toolbar_shown.contains(id) }
    }

    fn set_in_toolbar(&self, p: &plugins::Plugin, show: bool) {
        let mut cfg = self.config.borrow_mut();
        let id = &p.manifest.id;
        cfg.toolbar_hidden.retain(|x| x != id);
        cfg.toolbar_shown.retain(|x| x != id);
        if show && !p.manifest.toolbar {
            cfg.toolbar_shown.push(id.clone());
        } else if !show && p.manifest.toolbar {
            cfg.toolbar_hidden.push(id.clone());
        }
        cfg.save();
    }

    fn rebuild_plugin_bars(&self) {
        for win in self.windows.borrow().iter() {
            win.rebuild_plugin_bar();
        }
    }

    /// Save the open tabs shortly (when restoring tabs is on).
    fn save_session_soon(self: &Rc<Self>) {
        if !self.config.borrow().restore_tabs || self.session_save_queued.replace(true) {
            return;
        }
        let weak = Rc::downgrade(self);
        glib::timeout_add_local_once(Duration::from_millis(1500), move || {
            if let Some(shared) = weak.upgrade() {
                shared.save_session_now();
            }
        });
    }

    pub fn save_session_now(&self) {
        self.session_save_queued.set(false);
        if !self.config.borrow().restore_tabs {
            return;
        }
        let windows: Vec<Vec<SavedTab>> = self.windows.borrow().iter().map(|w| w.saved_tabs()).filter(|t| !t.is_empty()).collect();
        // Closing the last window keeps the tabs it had, to reopen next time.
        if !windows.is_empty() {
            self.state.save_session(&windows);
        }
    }

    /// Reopen the windows and tabs of the last session; returns the last
    /// window opened, or None when there's nothing to restore.
    pub fn restore_session(self: &Rc<Self>) -> Option<Rc<BrowserWindow>> {
        if !self.config.borrow().restore_tabs {
            return None;
        }
        let mut last = None;
        for tabs in self.state.load_session().iter().filter(|t| !t.is_empty()) {
            let win = BrowserWindow::new(self, &[tabs[0].0.clone()]);
            // The others load when you switch to them.
            for (uri, title) in &tabs[1..] {
                win.add_lazy_tab(uri, title);
            }
            last = Some(win);
        }
        last
    }

    /// A window to put the Wisp password box on at start, before anything
    /// is open: one blank tab, filled by `fill_after_unlock`.
    pub fn waiting_window(self: &Rc<Self>) -> Rc<BrowserWindow> {
        BrowserWindow::new(self, &["about:blank".to_string()])
    }

    fn watch_downloads(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        self.session.connect_download_started(move |_, download| {
            let Some(shared) = weak.upgrade() else { return };
            // The window of the tab that started it, else the newest one.
            let view = download.web_view();
            let windows = shared.windows.borrow().clone();
            let win = windows
                .iter()
                .find(|w| view.as_ref().is_some_and(|v| w.tabs.borrow().iter().any(|t| t.view.borrow().as_ref() == Some(v))))
                .or(windows.last())
                .cloned();
            let (ask, dir) = {
                let cfg = shared.config.borrow();
                let dir = cfg.download_dir.as_ref().map(std::path::PathBuf::from).unwrap_or_else(downloads::default_dir);
                (cfg.ask_download_location, dir)
            };
            let parent = win.as_ref().map(|w| w.window.clone().upcast::<gtk::Window>());
            shared.downloads.add(download, parent, ask, dir);
            if let Some(win) = win {
                // Shown once the file has a name, so the save dialog comes first.
                let w = Rc::downgrade(&win);
                download.connect_created_destination(move |_, _| {
                    if let Some(win) = w.upgrade() {
                        win.downloads_button.popup();
                    }
                });
            }
        });
        let weak = Rc::downgrade(self);
        self.downloads.connect_changed(move || {
            if let Some(shared) = weak.upgrade() {
                for win in shared.windows.borrow().iter() {
                    win.refresh_downloads();
                }
            }
        });
    }

    fn register_scheme(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        self.context.register_uri_scheme("wisp", move |req: &URISchemeRequest| {
            let Some(shared) = weak.upgrade() else { return };
            let html = match req.path().as_deref() {
                Some("start") | Some("") | None => start_page(&shared.config.borrow()),
                Some("history") => {
                    // Only the history page itself may clear history: its
                    // link carries a token no other page can know.
                    let clear = format!("?clear={}", shared.history_token);
                    if req.uri().is_some_and(|u| u.ends_with(&clear)) {
                        shared.state.clear_history();
                    }
                    history_page(&shared)
                }
                Some(other) => format!("<h1>Unknown page: wisp:{}</h1>", html_escape(other)),
            };
            let bytes = glib::Bytes::from_owned(html.into_bytes());
            let len = bytes.len() as i64;
            let stream = gio::MemoryInputStream::from_bytes(&bytes);
            req.finish(&stream, len, Some("text/html"));
        });
        let weak = Rc::downgrade(self);
        self.context.register_uri_scheme(plugins::PAGE_SCHEME, move |req: &URISchemeRequest| {
            let Some(shared) = weak.upgrade() else { return };
            // wisp-plugin://<plugin id>/<file>
            let uri = req.uri().map(|u| u.to_string()).unwrap_or_default();
            let rest = uri.split_once("://").map_or("", |(_, r)| r);
            let rest = rest.split(['?', '#']).next().unwrap_or("");
            let (id, path) = rest.split_once('/').unwrap_or((rest, ""));
            let path = if path.is_empty() { "index.html" } else { path };
            // Only to the plugin's own pages, or as the page being opened:
            // a web page can't load, frame or probe plugin files.
            let from = req.web_view().and_then(|v| v.uri()).map(|u| u.to_string());
            if from.as_deref() != Some(uri.as_str()) && !may_open_plugin_page(from.as_deref(), &uri) {
                req.finish_error(&mut glib::Error::new(gio::IOErrorEnum::PermissionDenied, "plugin pages are for Wisp and the plugin only"));
                return;
            }
            if path == plugins::BACKGROUND_PAGE && shared.plugins.get(id).is_some_and(|p| p.enabled.get() && p.has_background()) {
                let html = glib::Bytes::from_static(b"<!doctype html><meta charset=utf-8><title>background</title>");
                let len = html.len() as i64;
                req.finish(&gio::MemoryInputStream::from_bytes(&html), len, Some("text/html"));
                return;
            }
            let file = shared.plugins.page_file(id, path);
            match file.as_ref().and_then(|f| std::fs::read(f).ok()) {
                Some(data) => {
                    let bytes = glib::Bytes::from_owned(data);
                    let stream = gio::MemoryInputStream::from_bytes(&bytes);
                    let mime = plugins::mime_for(file.as_deref().unwrap());
                    req.finish(&stream, bytes.len() as i64, Some(mime));
                }
                None => req.finish_error(&mut glib::Error::new(
                    gio::IOErrorEnum::NotFound,
                    "no such plugin page (is the plugin enabled?)",
                )),
            }
        });
        // Only Wisp itself (the address bar, its tabs and windows) and pages
        // of the same scheme may open, frame or load these: a web page that
        // could would learn which plugins you have, or lay Wisp's own pages
        // under its clicks.
        if let Some(sec) = self.context.security_manager() {
            for scheme in ["wisp", plugins::PAGE_SCHEME] {
                sec.register_uri_scheme_as_secure(scheme);
                sec.register_uri_scheme_as_no_access(scheme);
            }
            // Not for plugin pages: their origin is then opaque, and they
            // couldn't load their own style sheets and pictures. The
            // handler above and the navigation checks keep web pages out.
            sec.register_uri_scheme_as_display_isolated("wisp");
        }
    }

    fn install_accels(&self) {
        let accels: &[(&str, &[&str])] = &[
            ("win.new-tab", &["<Ctrl>t"]),
            ("win.new-window", &["<Ctrl>n"]),
            ("win.close-tab", &["<Ctrl>w"]),
            ("win.focus-url", &["<Ctrl>l", "F6", "<Alt>d"]),
            ("win.reload", &["<Ctrl>r", "F5"]),
            ("win.back", &["<Alt>Left"]),
            ("win.forward", &["<Alt>Right"]),
            ("win.find", &["<Ctrl>f"]),
            ("win.next-tab", &["<Ctrl>Tab", "<Ctrl>Page_Down"]),
            ("win.prev-tab", &["<Ctrl><Shift>Tab", "<Ctrl>Page_Up"]),
            ("win.zoom-in", &["<Ctrl>plus", "<Ctrl>equal"]),
            ("win.zoom-out", &["<Ctrl>minus"]),
            ("win.zoom-reset", &["<Ctrl>0"]),
            ("win.inspector", &["<Ctrl><Shift>i", "F12"]),
            ("win.quit", &["<Ctrl>q"]),
            ("win.fullscreen", &["F11"]),
            ("win.toggle-bookmarks-bar", &["<Ctrl><Shift>b"]),
            ("win.history", &["<Ctrl>h"]),
        ];
        for (action, keys) in accels {
            self.app.set_accels_for_action(action, keys);
        }
    }

    /// Keyboard shortcuts declared by plugin actions; cleared for disabled plugins.
    fn install_plugin_accels(&self) {
        for p in &self.plugins.plugins {
            for a in &p.manifest.actions {
                let Some(shortcut) = &a.shortcut else { continue };
                let name = plugin_action_name(&p.manifest.id, &a.id);
                let keys: &[&str] = if p.enabled.get() { &[shortcut.as_str()] } else { &[] };
                self.app.set_accels_for_action(&name, keys);
            }
        }
    }

    /// Plugins of your own left out for having a built-in plugin's id: say
    /// so. The built-in one is always used, since a plugin with its id would
    /// get everything it has, such as your saved data for it.
    pub fn ask_about_shadowed_plugins(self: &Rc<Self>) {
        for (id, dir) in self.plugins.shadowed.clone() {
            let builtin = self.plugins.get(&id).map(|p| p.manifest.name.clone()).unwrap_or_else(|| id.clone());
            let dialog = gtk::AlertDialog::builder()
                .message(format!("Using the built-in {builtin} plugin"))
                .detail(format!(
                    "{} has the same id as the built-in {builtin} plugin (\"{id}\"), so it was left out. A plugin with that id would get everything the built-in one has, such as your saved data for it.\n\nTo use it, give it an id of its own in its plugin.json.",
                    dir.display()
                ))
                .build();
            dialog.show(self.last_window().map(|w| w.window.clone()).as_ref());
        }
    }

    /// Plugins of your own that would be on but that you haven't allowed
    /// yet, or that declare something new: ask about each.
    pub fn ask_about_new_plugins(self: &Rc<Self>) {
        let waiting = self.plugins.to_review(&self.config.borrow());
        for p in waiting {
            self.review_plugin(&p, |_| {});
        }
    }

    /// Ask before a plugin of your own runs, showing what it declares it
    /// will do. Nobody has checked it, so it's off unless you say so;
    /// `done(true)` once it's allowed and on.
    pub fn review_plugin(self: &Rc<Self>, p: &Rc<plugins::Plugin>, done: impl FnOnce(bool) + 'static) {
        let name = p.manifest.name.clone();
        let id = p.manifest.id.clone();
        if let Some(why) = self.plugins.refused(&id) {
            let dialog = gtk::AlertDialog::builder()
                .message(format!("{name} can't be turned on"))
                .detail(format!("A signing key is set (plugin_signing_key), and this plugin isn't signed with it: {why}."))
                .buttons(["Close"])
                .build();
            dialog.show(self.last_window().map(|w| w.window.clone()).as_ref());
            return done(false);
        }
        let declared: Vec<String> = p.manifest.declaration().iter().map(|l| format!("• {l}")).collect();
        let changed = self.config.borrow().approved_plugins.contains_key(&id);
        let dialog = gtk::AlertDialog::builder()
            .message(if changed { format!("{name} changed what it may do") } else { format!("Turn on {name}?") })
            .detail(format!(
                "{}\n\nIt says it will:\n{}\n\nNobody has checked this plugin: it comes from your own plugins folder, not with Wisp. Turn it on only if you trust where it came from.",
                p.dir.display(),
                declared.join("\n")
            ))
            .buttons(["Keep Off", "Turn On"])
            .cancel_button(0)
            .default_button(0)
            .build();
        let shared = self.clone();
        let parent = self.last_window().map(|w| w.window.clone());
        dialog.choose(parent.as_ref(), None::<&gio::Cancellable>, move |choice| {
            if choice == Ok(1) {
                shared.plugins.approve(&id, &shared.config);
                shared.plugins.set_enabled(&id, true, &shared.config);
                done(true);
            } else {
                // Off until you turn it on yourself: not asked at every start.
                let mut cfg = shared.config.borrow_mut();
                cfg.plugins.insert(id, false);
                cfg.save();
                drop(cfg);
                done(false);
            }
        });
    }

    /// Open links handed over by another launch (an app opening a file or
    /// link) as tabs of the window in use, the first one shown.
    pub fn open_in_tabs(&self, uris: &[String]) -> Option<Rc<BrowserWindow>> {
        let active = self.app.active_window();
        let win = self
            .windows
            .borrow()
            .iter()
            .find(|w| active.as_ref() == Some(w.window.upcast_ref::<gtk::Window>()))
            .cloned()
            .or_else(|| self.last_window())?;
        for (i, uri) in uris.iter().enumerate() {
            win.new_tab(Some(uri), None, i == 0);
        }
        win.window.present();
        Some(win)
    }

    fn last_window(&self) -> Option<Rc<BrowserWindow>> {
        self.windows.borrow().last().cloned()
    }

    /// Any live view, used as `related-view` so new tabs share its web process.
    fn rewrite(&self, uri: &str) -> Option<String> {
        let allowed = self.http_allowed.borrow();
        privacy::rewrite_url(uri, &self.config.borrow(), |site| allowed.contains(site))
    }

    /// Bring Wisp's own content filter (the one that upgrades http://, and
    /// blocks `<a ping>`) in line with the HTTPS-only setting and the sites
    /// allowed over HTTP; `then` runs once it's in force.
    fn update_https_filter(self: &Rc<Self>, then: impl FnOnce() + 'static) {
        let plugins = self.plugins.clone();
        let guard = plugins.hold_filters();
        let me = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let onion_open = onion_proxied().await;
            // The settings as they are now, after the wait: a later call
            // that got here first is never undone with older ones.
            let Some(me) = me.upgrade() else { return };
            let was_open = me.onion_open.replace(onion_open);
            if was_open != onion_open || !me.languages_set.replace(true) {
                // Over Tor, pages get the language most Tor users send
                // (as Tor Browser does), not this computer's.
                let langs = if onion_open { vec!["en-US".to_string()] } else { system_languages() };
                let langs: Vec<&str> = langs.iter().map(String::as_str).collect();
                me.context.set_preferred_languages(&langs);
            }
            let block_onion = !onion_open;
            let mut allowed: Vec<String> = me.http_allowed.borrow().iter().cloned().collect();
            allowed.sort();
            let rules = privacy::own_filter(me.config.borrow().https_only, &allowed, block_onion);
            drop(me);
            plugins.set_own_filter(Some(rules)).await;
            drop(guard);
            then();
        });
    }

    /// Put changed settings into force, as far as they can be without a
    /// restart. Turning history or tabs off deletes what was kept.
    fn settings_changed(self: &Rc<Self>, old: &Config, new: &Config) {
        if old.show_bookmarks_bar != new.show_bookmarks_bar {
            for win in self.windows.borrow().iter() {
                win.bookmarks_row.set_visible(new.show_bookmarks_bar && !win.window.is_fullscreen());
            }
        }
        if old.dark_ui != new.dark_ui {
            apply_dark_ui(new.dark_ui);
        }
        if old.save_history && !new.save_history {
            self.state.clear_history();
        }
        if !old.restore_tabs && new.restore_tabs {
            self.save_session_soon();
        } else if old.restore_tabs && !new.restore_tabs {
            self.state.clear_session();
        }
        let s = &self.settings;
        s.set_enable_javascript(new.javascript);
        s.set_enable_webgl(new.webgl);
        s.set_enable_webrtc(new.webrtc);
        s.set_enable_media_stream(new.webrtc);
        s.set_enable_html5_database(new.site_databases);
        s.set_enable_page_cache(!new.low_memory_cache);
        if old.user_agent != new.user_agent {
            s.set_user_agent(useragent::resolve(new.user_agent.as_deref()).as_deref());
            self.plugins.set_ua_script(useragent::page_script(new.user_agent.as_deref()));
        }
        if old.https_only != new.https_only {
            self.update_https_filter(|| {});
        }
    }

    /// A link as it's shared: without its tracking parameters, if they're
    /// taken off pages.
    fn link_to_share(&self, uri: &str) -> String {
        let strip = self.config.borrow().strip_tracking_params;
        strip.then(|| privacy::strip_params(uri)).flatten().unwrap_or_else(|| uri.to_string())
    }

    /// Turn what the user typed into a URI.
    fn resolve_input(&self, text: &str) -> String {
        wisp_core::address::resolve_input(text, &self.config.borrow().search_url)
    }
}

/// Whether .onion addresses go through a SOCKS proxy (Tor, set as the
/// system's proxy), which looks their names up itself. Otherwise they're
/// refused: going direct, the system's DNS servers would be asked for them,
/// and an HTTP proxy (Clash, a company proxy) would ask its own. Asked
/// again for each .onion page and every few seconds (see `watch_onion_route`).
pub(crate) async fn onion_proxied() -> bool {
    gio::ProxyResolver::default()
        .lookup_future("http://wisp-check.onion/")
        .await
        .is_ok_and(|proxies| proxies.first().is_some_and(|p| onion_capable(p)))
}

/// A proxy that resolves names itself and is what Tor offers.
/// Every few seconds: if Tor (as the system's proxy) came or went, open or
/// close .onion addresses in the content filter, so a page's pictures and
/// scripts at .onion hosts never go direct once Tor is gone.
fn watch_onion_route(shared: &Rc<Shared>) {
    let me = Rc::downgrade(shared);
    let checking = Rc::new(Cell::new(false));
    glib::timeout_add_seconds_local(3, move || {
        let Some(shared) = me.upgrade() else { return glib::ControlFlow::Break };
        if !checking.replace(true) {
            let checking = checking.clone();
            glib::spawn_future_local(async move {
                let ok = onion_proxied().await;
                checking.set(false);
                if shared.onion_open.get() != ok {
                    shared.update_https_filter(|| {});
                }
            });
        }
        glib::ControlFlow::Continue
    });
}

/// This computer's languages as pages are told them ("en-GB", "en"), as
/// WebKit works them out by itself.
fn system_languages() -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for name in glib::language_names() {
        let name = name.as_str();
        if name == "C" || name == "POSIX" || name.contains(['.', '@']) {
            continue;
        }
        let tag = name.replace('_', "-");
        if !out.contains(&tag) {
            out.push(tag);
        }
    }
    if out.is_empty() {
        out.push("en-US".into());
    }
    out
}

fn onion_capable(proxy: &str) -> bool {
    let scheme = proxy.split_once("://").map(|(s, _)| s.to_ascii_lowercase()).unwrap_or_default();
    matches!(scheme.as_str(), "socks" | "socks5" | "socks5h" | "socks4a")
}

pub(crate) fn is_onion(host: &str) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    host == "onion" || host.ends_with(".onion")
}

/// The one use of "Continue over HTTP" a "secure connection failed" page
/// has. Its link is `wisp-allow-http:<token>`: a page that opens such a
/// link itself can't know the token, so it can't allow anything.
struct HttpOffer {
    token: String,
    /// The http:// address to load, and to allow (its host and port).
    http_uri: String,
    /// The address the tab shows while the failure page is up.
    shown_uri: String,
}

pub struct Tab {
    /// Unique for the run; plugins see it as tabId.
    id: u64,
    page: gtk::Box,
    /// The tab's button in the tab strip.
    header: gtk::Box,
    label: gtk::Label,
    view: RefCell<Option<WebView>>,
    uri: RefCell<String>,
    title: RefCell<String>,
    state: RefCell<Option<WebViewSessionState>>,
    /// When it was last shown, or busy (playing, loading) in the background.
    last_active: Cell<Instant>,
    /// Original http:// URL when we upgraded the current load to https://.
    upgraded_from: RefCell<Option<String>>,
    /// While the tab shows the "secure connection failed" page: what its
    /// "Continue over HTTP" link may do.
    http_offer: RefCell<Option<HttpOffer>>,
    /// Playing in the background: its view sits on the window's stage,
    /// unseen, instead of in its page (see `park`).
    parked: Cell<bool>,
    /// The tab this one was opened from, as a pop-up or in the background.
    opened_from: Cell<Option<u64>>,
    /// A tab a page opened (a pop-up, a target=_blank link) that hasn't
    /// shown a page yet: kept out of the strip until it does, and dropped
    /// unseen if it doesn't (blocked as an ad, failed, left blank). Ad
    /// pop-ups the filter stops then leave nothing behind.
    pending: Cell<bool>,
}

pub struct BrowserWindow {
    shared: Rc<Shared>,
    window: gtk::ApplicationWindow,
    notebook: gtk::Notebook,
    /// Holds the notebook, and above it, unseen, the views of background
    /// tabs that are playing (`park`).
    stage: gtk::Overlay,
    /// Pages' tooltips, drawn in the window (tooltip.rs).
    page_tip: Rc<PageTip>,
    /// Our own tab strip (the notebook's is hidden), so "+" can sit right
    /// after the last tab.
    strip: gtk::Box,
    strip_scroll: gtk::ScrolledWindow,
    /// Tab being dragged to a new position.

    entry: gtk::Entry,
    back: gtk::Button,
    forward: gtk::Button,
    find_bar: gtk::SearchBar,
    find_entry: gtk::SearchEntry,
    /// Buttons for actions of enabled plugins.
    plugin_bar: gtk::Box,
    downloads_button: gtk::MenuButton,
    downloads_icon: gtk::DrawingArea,
    downloads_popover: gtk::Popover,
    /// Toolbar and tab strip, hidden in fullscreen.
    chrome: Vec<gtk::Widget>,
    bookmarks_bar: gtk::Box,
    /// The bar plus its » menu; what gets shown and hidden.
    bookmarks_row: gtk::Box,
    bookmarks_scroll: gtk::ScrolledWindow,
    bookmarks_overflow: gtk::MenuButton,
    /// (widget, id, name, url) of each bookmark on the bar, for the » menu.
    bookmark_items: RefCell<Vec<(gtk::Widget, i64, String, String)>>,
    /// (id, name, url) of the bookmarks the bar was last built with.
    bar_shows: RefCell<Option<Vec<(i64, String, String)>>>,
    popup_bar: gtk::Revealer,
    popup_label: gtk::Label,
    /// (url, opener site) of the last blocked pop-up.
    blocked_popup: RefCell<Option<(String, String)>>,
    /// The plugin pop-up ("plugin/action") whose page is still loading.
    plugin_popup_loading: RefCell<Option<String>>,
    tabs: RefCell<Vec<Rc<Tab>>>,
}

impl BrowserWindow {
    pub fn new(shared: &Rc<Shared>, uris: &[String]) -> Rc<BrowserWindow> {
        let window = gtk::ApplicationWindow::builder()
            .application(&shared.app)
            .default_width(1100)
            .default_height(750)
            .title("Wisp")
            .build();
        // Each browser window is a group of its own, which its dialogs join:
        // without one, GTK stops every Wisp window while any has a dialog up,
        // and that one can be out of sight behind the window you're using.
        gtk::WindowGroup::new().add_window(&window);

        // A plain toolbar instead of a GtkHeaderBar: the window manager keeps
        // its own title bar, so there is only one set of window controls.
        let toolbar = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        toolbar.set_margin_top(4);
        toolbar.set_margin_bottom(4);
        toolbar.set_margin_start(4);
        toolbar.set_margin_end(4);
        let back = icon_button("go-previous-symbolic", "Back (Alt+Left)", "win.back");
        let forward = icon_button("go-next-symbolic", "Forward (Alt+Right)", "win.forward");
        let reload = icon_button("view-refresh-symbolic", "Reload (Ctrl+R)", "win.reload");
        toolbar.append(&back);
        toolbar.append(&forward);
        toolbar.append(&reload);

        let entry = gtk::Entry::builder()
            .hexpand(true)
            .placeholder_text("Search or enter address")
            .input_purpose(gtk::InputPurpose::Url)
            .build();
        toolbar.append(&entry);
        // Right of the address bar, as in Firefox; shown once something has
        // been downloaded.
        let downloads_popover = gtk::Popover::new();
        let downloads_icon = shared.downloads.icon();
        let downloads_button = gtk::MenuButton::builder()
            .child(&downloads_icon)
            .tooltip_text("Downloads")
            .popover(&downloads_popover)
            .visible(!shared.downloads.is_empty())
            .build();
        toolbar.append(&downloads_button);
        // On FerroOS: share this page with another program (its Share box).
        if share::available() {
            let share_button = gtk::Button::builder()
                .child(&icons::from_svg(icons::SHARE).unwrap())
                .tooltip_text("Share page")
                .action_name("win.share-page")
                .build();
            toolbar.append(&share_button);
        }
        let plugin_bar = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        toolbar.append(&plugin_bar);

        let menu = gtk::MenuButton::builder()
            .icon_name("open-menu-symbolic")
            .tooltip_text("Plugins and settings")
            .build();
        toolbar.append(&menu);

        let find_entry = gtk::SearchEntry::builder().placeholder_text("Find in page").build();
        let find_bar = gtk::SearchBar::builder().child(&find_entry).show_close_button(true).build();
        find_bar.connect_entry(&find_entry);

        let notebook = gtk::Notebook::builder()
            .show_border(false)
            .show_tabs(false)
            .vexpand(true)
            .build();
        // The tab strip is always visible so it never appears out of nowhere.
        let strip = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        let strip_scroll = gtk::ScrolledWindow::builder()
            .child(&strip)
            .hscrollbar_policy(gtk::PolicyType::External)
            .vscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_width(true)
            .build();
        // The strip scrolls only to the tab being shown (`highlight_tab`),
        // not to wherever the keyboard focus lands: closing a tab takes the
        // focus from its close button, which would scroll it to the start.
        if let Some(viewport) = strip_scroll.child().and_downcast::<gtk::Viewport>() {
            viewport.set_scroll_to_focus(false);
        }
        // The mouse wheel scrolls through tabs that don't fit.
        let wheel = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::BOTH_AXES);
        let adj = strip_scroll.hadjustment();
        wheel.connect_scroll(move |_, dx, dy| {
            adj.set_value(adj.value() + (dx + dy) * 40.0);
            glib::Propagation::Stop
        });
        strip_scroll.add_controller(wheel);
        let new_tab = gtk::Button::builder()
            .child(&icons::from_svg(icons::NEW_TAB).unwrap())
            .tooltip_text("New tab (Ctrl+T)")
            .action_name("win.new-tab")
            .css_classes(["flat", "wisp-new-tab"])
            .valign(gtk::Align::Center)
            .build();
        let tab_bar = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        tab_bar.add_css_class("wisp-tabs");
        tab_bar.append(&strip_scroll);
        tab_bar.append(&new_tab);
        // Double-click on the empty part of the bar opens a tab, as in most browsers.
        let blank = gtk::Box::builder().hexpand(true).build();
        let double = gtk::GestureClick::builder().button(1).build();
        double.connect_pressed(|g, n, _, _| {
            if n == 2 {
                let _ = g.widget().and_then(|w| w.activate_action("win.new-tab", None).ok());
            }
        });
        blank.add_controller(double);
        tab_bar.append(&blank);

        let popup_label = gtk::Label::builder().xalign(0.0).hexpand(true).ellipsize(gtk::pango::EllipsizeMode::End).build();
        let popup_box = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        popup_box.set_margin_start(8);
        popup_box.set_margin_end(4);
        popup_box.set_margin_top(2);
        popup_box.set_margin_bottom(2);
        popup_box.append(&gtk::Image::from_icon_name("dialog-warning-symbolic"));
        popup_box.append(&popup_label);
        for (label, action) in [("Open", "win.popup-open"), ("Allow on this site", "win.popup-allow")] {
            popup_box.append(&gtk::Button::builder().label(label).action_name(action).build());
        }
        let dismiss = icon_button("window-close-symbolic", "Dismiss", "win.popup-dismiss");
        dismiss.add_css_class("flat");
        popup_box.append(&dismiss);
        let popup_bar = gtk::Revealer::builder().child(&popup_box).reveal_child(false).build();

        let bookmarks_bar = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        bookmarks_bar.add_css_class("wisp-bookmarks");
        let bookmarks_scroll = gtk::ScrolledWindow::builder()
            .child(&bookmarks_bar)
            .hscrollbar_policy(gtk::PolicyType::External)
            .vscrollbar_policy(gtk::PolicyType::Never)
            .hexpand(true)
            .build();
        // Bookmarks keep their natural width; what doesn't fit scrolls (mouse
        // wheel) and is listed under », as in Firefox.
        if let Some(viewport) = bookmarks_scroll.child().and_downcast::<gtk::Viewport>() {
            viewport.set_hscroll_policy(gtk::ScrollablePolicy::Natural);
        }
        let wheel = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::BOTH_AXES);
        let adj = bookmarks_scroll.hadjustment();
        wheel.connect_scroll(move |_, dx, dy| {
            adj.set_value(adj.value() + (dx + dy) * 40.0);
            glib::Propagation::Stop
        });
        bookmarks_scroll.add_controller(wheel);
        let overflow_popover = gtk::Popover::new();
        let overflow = gtk::MenuButton::builder()
            .child(&gtk::Label::new(Some("»")))
            .tooltip_text("More bookmarks")
            .has_frame(false)
            .popover(&overflow_popover)
            .opacity(0.0)
            .can_target(false)
            .build();
        // Only faded in and out: showing and hiding it would change the
        // room left for bookmarks, which can flip whether they fit, forever.
        let adj = bookmarks_scroll.hadjustment();
        let o = overflow.clone();
        adj.connect_changed(move |a| {
            let needed = a.upper() > a.page_size() + 1.0;
            o.set_opacity(if needed { 1.0 } else { 0.0 });
            o.set_can_target(needed);
        });
        let bookmarks_row = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .visible(shared.config.borrow().show_bookmarks_bar)
            .build();
        bookmarks_row.append(&bookmarks_scroll);
        bookmarks_row.append(&overflow);

        let vbox = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let separator = gtk::Separator::new(gtk::Orientation::Horizontal);
        let chrome = vec![toolbar.clone().upcast(), separator.clone().upcast(), tab_bar.clone().upcast()];
        vbox.append(&toolbar);
        vbox.append(&bookmarks_row);
        vbox.append(&separator);
        vbox.append(&popup_bar);
        vbox.append(&find_bar);
        vbox.append(&tab_bar);
        let stage = gtk::Overlay::builder().child(&notebook).vexpand(true).build();
        vbox.append(&stage);
        let page_tip = PageTip::new(&window, &stage);
        window.set_child(Some(&vbox));

        let win = Rc::new(BrowserWindow {
            shared: shared.clone(),
            window,
            notebook,
            stage,
            page_tip,
            strip,
            strip_scroll,

            entry,
            back,
            forward,
            find_bar,
            find_entry,
            plugin_bar,
            downloads_button,
            downloads_icon,
            downloads_popover,
            chrome,
            bookmarks_bar,
            bookmarks_row,
            bookmarks_scroll,
            bookmarks_overflow: overflow.clone(),
            bookmark_items: RefCell::new(Vec::new()),
            bar_shows: RefCell::new(None),
            popup_bar,
            popup_label,
            blocked_popup: RefCell::new(None),
            plugin_popup_loading: RefCell::new(None),
            tabs: RefCell::new(Vec::new()),
        });
        win.rebuild_plugin_bar();
        win.refresh_downloads();
        win.rebuild_bookmarks_bar();
        let w = Rc::downgrade(&win);
        overflow_popover.connect_show(move |p| {
            if let Some(win) = w.upgrade() {
                p.set_child(Some(&win.hidden_bookmarks_list(p)));
            }
        });
        shared.windows.borrow_mut().push(win.clone());
        let w = Rc::downgrade(&win);
        win.window.connect_close_request(move |_| {
            if let Some(win) = w.upgrade() {
                win.shared.windows.borrow_mut().retain(|x| !Rc::ptr_eq(x, &win));
                win.shared.save_session_soon();
                let tabs = std::mem::take(&mut *win.tabs.borrow_mut());
                for tab in tabs {
                    if let Some(view) = tab.view.borrow_mut().take() {
                        retire_view(&view);
                    }
                }
            }
            glib::Propagation::Proceed
        });
        menu.set_popover(Some(&win.build_menu()));
        win.connect_signals();
        win.install_actions();
        win.start_suspend_timer();

        if uris.is_empty() {
            win.new_tab(None, None, true);
        } else {
            for u in uris {
                win.new_tab(Some(&shared.resolve_input(u)), None, true);
            }
            win.notebook.set_current_page(Some(0));
        }
        win.window.present();
        win
    }

    fn connect_signals(self: &Rc<Self>) {
        // Fullscreen (F11, the window button, or a video) shows only the page.
        let w = Rc::downgrade(self);
        self.window.connect_fullscreened_notify(move |window| {
            if let Some(win) = w.upgrade() {
                for widget in &win.chrome {
                    widget.set_visible(!window.is_fullscreen());
                }
                let bar = win.shared.config.borrow().show_bookmarks_bar;
                win.bookmarks_row.set_visible(bar && !window.is_fullscreen());
            }
        });
        let w = Rc::downgrade(self);
        self.downloads_popover.connect_show(move |_| {
            if let Some(win) = w.upgrade() {
                win.shared.downloads.seen();
                win.refresh_downloads();
            }
        });
        let w = Rc::downgrade(self);
        self.entry.connect_activate(move |e| {
            let Some(win) = w.upgrade() else { return };
            let uri = win.shared.resolve_input(&e.text());
            if let Some(tab) = win.current_tab() {
                win.navigate(&tab, &uri);
                win.view_of(&tab).grab_focus();
            }
        });
        // The first click into the address bar (left or right) selects the
        // whole address, so typing or pasting replaces it; a click once it's
        // focused places the cursor.
        let click = gtk::GestureClick::new();
        click.set_button(0);
        click.set_propagation_phase(gtk::PropagationPhase::Capture);
        let e = self.entry.clone();
        click.connect_pressed(move |g, _, _, _| {
            if !e.state_flags().contains(gtk::StateFlags::FOCUS_WITHIN) {
                e.grab_focus();
                e.select_region(0, -1);
                if g.current_button() == gtk::gdk::BUTTON_PRIMARY {
                    g.set_state(gtk::EventSequenceState::Claimed);
                }
            }
        });
        self.entry.add_controller(click);
        // Pasting into the address as it's shown (not typed in) replaces it,
        // however the cursor got there: pasted beside it, the address and
        // what was pasted went together, and Enter opened neither.
        if let Some(text) = self.entry.delegate().and_downcast::<gtk::Text>() {
            let w = Rc::downgrade(self);
            text.connect_paste_clipboard(move |_| {
                if let Some(win) = w.upgrade()
                    && win.entry.selection_bounds().is_none()
                    && win.bar_unedited()
                {
                    win.entry.select_region(0, -1);
                }
            });
        }
        self.install_bar_menu();
        // Text (or a link) dragged from a page onto the address bar opens in
        // a new tab: the link, or a search for the text, as other browsers do.
        let drop = gtk::DropTarget::new(glib::Type::STRING, gtk::gdk::DragAction::COPY | gtk::gdk::DragAction::MOVE);
        drop.set_propagation_phase(gtk::PropagationPhase::Capture);
        let e = self.entry.clone();
        // Text dragged within the address bar itself is moved there, as before.
        drop.connect_accept(move |_, _| !(e.has_focus() && e.selection_bounds().is_some()));
        let w = Rc::downgrade(self);
        drop.connect_drop(move |_, value, _, _| {
            let (Some(win), Ok(text)) = (w.upgrade(), value.get::<String>()) else { return false };
            win.open_dropped(&text)
        });
        self.entry.add_controller(drop);
        // And the same onto the tab bar (a tab, "+" or the space beside
        // them): a new tab with the link, or a search for the text. (Tabs
        // are reordered by a gesture, not a drag of text, so that stays.)
        let drop = gtk::DropTarget::new(glib::Type::STRING, gtk::gdk::DragAction::COPY | gtk::gdk::DragAction::MOVE);
        let w = Rc::downgrade(self);
        drop.connect_drop(move |_, value, _, _| {
            let (Some(win), Ok(text)) = (w.upgrade(), value.get::<String>()) else { return false };
            win.open_dropped(&text)
        });
        // chrome: toolbar, separator, tab bar.
        if let Some(tab_bar) = self.chrome.get(2) {
            tab_bar.add_controller(drop);
        }

        let w = Rc::downgrade(self);
        self.notebook.connect_switch_page(move |nb, page, _| {
            let Some(win) = w.upgrade() else { return };
            // Still the tab being left (this runs before the switch): its time
            // until it's unloaded counts from now, and if it's playing, it
            // carries on playing.
            if let Some(old) = nb.current_page().and_then(|n| nb.nth_page(Some(n))).and_then(|p| win.tab_for_page(&p))
                && old.page != *page
            {
                old.last_active.set(Instant::now());
                if old.view.borrow().as_ref().is_some_and(|v| v.is_playing_audio()) {
                    win.park(&old);
                }
            }
            if let Some(tab) = win.tab_for_page(page) {
                win.unpark(&tab);
                win.highlight_tab(&tab);
                tab.last_active.set(Instant::now());
                // Restores the tab if it was suspended.
                win.view_of(&tab);
                win.sync_chrome(&tab);
            }
        });

        let w = Rc::downgrade(self);
        self.find_entry.connect_search_changed(move |e| {
            if let Some(fc) = w.upgrade().and_then(|win| win.current_view()).and_then(|v| v.find_controller()) {
                let text = e.text();
                if text.is_empty() {
                    fc.search_finish();
                } else {
                    let opts = FindOptions::CASE_INSENSITIVE | FindOptions::WRAP_AROUND;
                    fc.search(&text, opts.bits(), u32::MAX);
                }
            }
        });
        let w = Rc::downgrade(self);
        self.find_entry.connect_activate(move |_| {
            if let Some(fc) = w.upgrade().and_then(|win| win.current_view()).and_then(|v| v.find_controller()) {
                fc.search_next();
            }
        });
        let w = Rc::downgrade(self);
        self.find_bar.connect_search_mode_enabled_notify(move |bar| {
            if !bar.is_search_mode()
                && let Some(fc) = w.upgrade().and_then(|win| win.current_view()).and_then(|v| v.find_controller()) {
                    fc.search_finish();
                }
        });
    }

    fn install_actions(self: &Rc<Self>) {
        type WindowAction = Box<dyn Fn(&Rc<BrowserWindow>)>;
        let add = |name: &str, f: WindowAction| {
            let action = gio::SimpleAction::new(name, None);
            let w = Rc::downgrade(self);
            action.connect_activate(move |_, _| {
                if let Some(win) = w.upgrade() {
                    f(&win);
                }
            });
            self.window.add_action(&action);
        };
        add("paste-and-go", Box::new(|w| {
            let clipboard = w.entry.clipboard();
            let w = Rc::downgrade(w);
            // A password copied from Wisp (or a password manager) is marked
            // secret, and is never pasted here.
            if clipboard.formats().contain_mime_type("x-kde-passwordManagerHint") {
                return;
            }
            glib::spawn_future_local(async move {
                let Ok(Some(text)) = clipboard.read_text_future().await else { return };
                let Some(win) = w.upgrade() else { return };
                // One line: what was copied from a page often ends in a newline.
                let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
                if text.is_empty() {
                    return;
                }
                win.entry.set_text(&text);
                // Text that could be a password or a key isn't sent anywhere
                // (a DNS server, a search engine) until the person presses Enter.
                if wisp_core::address::paste_can_go(&text) {
                    win.entry.emit_activate();
                } else {
                    win.entry.grab_focus();
                    win.entry.set_position(-1);
                }
            });
        }));
        add("share-page", Box::new(|w| {
            let Some(uri) = w.current_view().and_then(|v| v.uri()).map(|u| u.to_string()) else { return };
            if !(uri.starts_with("https://") || uri.starts_with("http://")) {
                return w.share_failed("Only web pages can be shared.".into());
            }
            if let Err(e) = share::link(&w.shared.link_to_share(&uri)) {
                w.share_failed(e);
            }
        }));
        add("new-tab", Box::new(|w| {
            w.new_tab(None, None, true);
            w.entry.grab_focus();
        }));
        // Closes every window, including ones on other workspaces.
        add("quit", Box::new(|w| w.shared.app.quit()));
        add("new-window", Box::new(|w| {
            BrowserWindow::new(&w.shared, &[]);
        }));
        add("close-tab", Box::new(|w| {
            if let Some(tab) = w.current_tab() {
                w.close_tab(&tab);
            }
        }));
        add("focus-url", Box::new(|w| {
            w.entry.grab_focus();
            w.entry.select_region(0, -1);
        }));
        add("reload", Box::new(|w| {
            if let Some(v) = w.current_view() {
                v.reload();
            }
        }));
        add("back", Box::new(|w| {
            if let Some(v) = w.current_view() {
                v.go_back();
            }
        }));
        add("forward", Box::new(|w| {
            if let Some(v) = w.current_view() {
                v.go_forward();
            }
        }));
        add("find", Box::new(|w| {
            w.find_bar.set_search_mode(true);
            w.find_entry.grab_focus();
        }));
        add("next-tab", Box::new(|w| w.cycle_tab(1)));
        add("prev-tab", Box::new(|w| w.cycle_tab(-1)));
        add("zoom-in", Box::new(|w| w.zoom(Some(1.1))));
        add("zoom-out", Box::new(|w| w.zoom(Some(1.0 / 1.1))));
        add("zoom-reset", Box::new(|w| w.zoom(None)));
        add("inspector", Box::new(|w| {
            // Off until asked for (privacy.rs): from now on, for this run.
            w.shared.settings.set_enable_developer_extras(true);
            if let Some(i) = w.current_view().and_then(|v| v.inspector()) {
                i.show();
            }
        }));
        add("sync-account", Box::new(|w| w.show_sync_dialog()));
        add("toggle-bookmarks-bar", Box::new(|w| {
            let show = {
                let mut cfg = w.shared.config.borrow_mut();
                cfg.show_bookmarks_bar = !cfg.show_bookmarks_bar;
                cfg.save();
                cfg.show_bookmarks_bar
            };
            for win in w.shared.windows.borrow().iter() {
                win.bookmarks_row.set_visible(show && !win.window.is_fullscreen());
            }
        }));
        add("history", Box::new(|w| {
            w.new_tab(Some("wisp:history"), None, true);
        }));
        add("fullscreen", Box::new(|w| {
            if w.window.is_fullscreen() {
                w.window.unfullscreen();
            } else {
                w.window.fullscreen();
            }
        }));
        add("popup-open", Box::new(|w| {
            if let Some((url, _)) = w.blocked_popup.borrow_mut().take()
                && !url.is_empty() {
                    w.new_tab(Some(&url), None, true);
                }
            w.popup_bar.set_reveal_child(false);
        }));
        add("popup-allow", Box::new(|w| {
            if let Some((url, site)) = w.blocked_popup.borrow_mut().take() {
                w.shared.popup_allowed.borrow_mut().insert(site);
                if !url.is_empty() {
                    w.new_tab(Some(&url), None, true);
                }
            }
            w.popup_bar.set_reveal_child(false);
        }));
        add("popup-dismiss", Box::new(|w| {
            w.blocked_popup.borrow_mut().take();
            w.popup_bar.set_reveal_child(false);
        }));

        // "plugin-id/action-id"
        let action = gio::SimpleAction::new("plugin-action", Some(glib::VariantTy::STRING));
        let w = Rc::downgrade(self);
        action.connect_activate(move |_, param| {
            let (Some(win), Some(target)) = (w.upgrade(), param.and_then(|p| p.str())) else { return };
            if let Some((plugin, action)) = target.split_once('/') {
                win.run_plugin_action(plugin, action);
            }
        });
        self.window.add_action(&action);
    }

    pub fn run_plugin_action(self: &Rc<Self>, plugin_id: &str, action_id: &str) {
        let Some(p) = self.shared.plugins.get(plugin_id).filter(|p| p.enabled.get()) else { return };
        let Some(action) = p.manifest.actions.iter().find(|a| a.id == action_id) else { return };
        if let Some(page) = &action.page {
            self.new_tab(Some(&p.page_url(page)), None, true);
            return;
        }
        if let Some(page) = &action.popup {
            // Its helper is asked about first: that question, coming up
            // over the pop-up, closed it.
            let (win, p, page, target) = (Rc::downgrade(self), p.clone(), page.clone(), format!("{plugin_id}/{action_id}"));
            let plugins = self.shared.plugins.clone();
            glib::spawn_future_local(async move {
                if plugins.settle_helper(&p).await
                    && let Some(win) = win.upgrade()
                {
                    win.show_plugin_popup(&p, &page, &target);
                }
            });
            return;
        }
        let Some(tab) = self.current_tab() else { return };
        let view = self.view_of(&tab);
        let data = serde_json::json!({
            "id": action.id,
            "url": view.uri().map(|u| u.to_string()),
            "title": view.title().map(|t| t.to_string()),
        });
        let js = format!("globalThis.wisp && wisp._emit('action', {data});");
        view.evaluate_javascript(&js, Some(&p.world()), None, None::<&gio::Cancellable>, |_| {});
    }

    /// Show buttons for the actions of every enabled plugin.
    fn rebuild_plugin_bar(&self) {
        while let Some(child) = self.plugin_bar.first_child() {
            self.plugin_bar.remove(&child);
        }
        for p in self.shared.ordered_plugins().iter().filter(|p| p.enabled.get() && self.shared.in_toolbar(p)) {
            for a in &p.manifest.actions {
                let tooltip = match &a.shortcut {
                    Some(s) => format!("{} ({})", a.label, shortcut_label(s)),
                    None => a.label.clone(),
                };
                let button = plugin_action_button(p, a, &tooltip);
                if let Some(text) = self.shared.plugins.badge(&p.manifest.id) {
                    add_badge(&button, &text);
                }
                self.plugin_bar.append(&button);
            }
        }
    }

    fn show_blocked_popup(&self, url: &str, opener_site: &str) {
        let dest = privacy::scheme_and_host(url).map(|(_, h)| h.to_string()).unwrap_or_else(|| "a blank page".into());
        self.popup_label.set_text(&format!("Blocked a pop-up from {opener_site} to {dest}"));
        *self.blocked_popup.borrow_mut() = Some((url.to_string(), opener_site.to_string()));
        self.popup_bar.set_reveal_child(true);
    }

    fn show_sync_dialog(self: &Rc<Self>) {
        let dialog = gtk::Window::builder()
            .transient_for(&self.window)
            .modal(true)
            .title("Sync account")
            .default_width(480)
            .resizable(false)
            .build();
        let vbox = gtk::Box::new(gtk::Orientation::Vertical, 10);
        for m in ["top", "bottom", "start", "end"] {
            match m {
                "top" => vbox.set_margin_top(16),
                "bottom" => vbox.set_margin_bottom(16),
                "start" => vbox.set_margin_start(16),
                _ => vbox.set_margin_end(16),
            }
        }
        let intro = gtk::Label::builder()
            .label("Bookmarks and passwords are encrypted on this device and synced with xBrowserSync. \
                    Enter the same sync ID and password on another device to share them. \
                    The password is all that keeps the service from reading them: if you choose \
                    your own, make it long (the one Wisp makes is random).")
            .wrap(true)
            .xalign(0.0)
            .max_width_chars(56)
            .build();
        vbox.append(&intro);

        let grid = gtk::Grid::builder().row_spacing(6).column_spacing(10).build();
        let service = gtk::Entry::builder().hexpand(true).build();
        let id = gtk::Entry::builder().hexpand(true).build();
        let password = gtk::PasswordEntry::builder().show_peek_icon(true).hexpand(true).build();
        for (row, (label, widget)) in [
            ("Service", service.upcast_ref::<gtk::Widget>()),
            ("Sync ID", id.upcast_ref()),
            ("Password", password.upcast_ref()),
        ]
        .into_iter()
        .enumerate()
        {
            grid.attach(&gtk::Label::builder().label(label).xalign(1.0).build(), 0, row as i32, 1, 1);
            grid.attach(widget, 1, row as i32, 1, 1);
        }
        vbox.append(&grid);

        let status = gtk::Label::builder().wrap(true).xalign(0.0).max_width_chars(56).build();
        status.add_css_class("dim-label");
        match self.shared.sync.account() {
            Some(a) => {
                service.set_text(&a.service);
                id.set_text(&a.id);
                password.set_text(&a.password);
                status.set_text("Connected.");
            }
            None => {
                service.set_text(sync::DEFAULT_SERVICE);
                status.set_text(
                    "Not set up: bookmarks and passwords stay on this computer, and no sync service \
                     is contacted. \"Create new account\" makes one on the service above; \"Use this \
                     account\" connects to yours. Either sends what's kept here, encrypted.",
                );
            }
        }
        vbox.append(&status);

        let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        buttons.set_halign(gtk::Align::End);
        // Once connected, a new account replaces this one, with everything in
        // it: the old ID and password then open nothing.
        let connected = self.shared.sync.account().is_some();
        let create = gtk::Button::with_label(if connected { "Replace ID and password" } else { "Create new account" });
        if connected {
            create.set_tooltip_text(Some(
                "Moves your bookmarks and passwords to a new sync ID and password, and erases the copy under the \
                 old ones. Use it if someone may know them. Other devices need the new ones.",
            ));
        }
        let use_it = gtk::Button::with_label("Use this account");
        use_it.add_css_class("suggested-action");
        let close = gtk::Button::with_label("Close");
        buttons.append(&create);
        buttons.append(&use_it);
        buttons.append(&close);
        vbox.append(&buttons);
        dialog.set_child(Some(&vbox));

        let d = dialog.clone();
        close.connect_clicked(move |_| d.close());

        let busy = {
            let (create, use_it) = (create.clone(), use_it.clone());
            move |on: bool| {
                create.set_sensitive(!on);
                use_it.set_sensitive(!on);
            }
        };
        let (sync_, st, svc, idf, pw, b) =
            (self.shared.sync.clone(), status.clone(), service.clone(), id.clone(), password.clone(), busy.clone());
        create.connect_clicked(move |_| {
            let (sync_, st, svc, idf, pw, b) = (sync_.clone(), st.clone(), svc.clone(), idf.clone(), pw.clone(), b.clone());
            b(true);
            let replacing = sync_.account().is_some();
            st.set_text(if replacing { "Moving everything to a new ID and password…" } else { "Creating account…" });
            glib::spawn_future_local(async move {
                let result = if replacing {
                    sync_.replace_account().await
                } else {
                    sync_.create_account(&svc.text()).await.map(|a| (a, None))
                };
                match result {
                    Ok((a, warning)) => {
                        svc.set_text(&a.service);
                        idf.set_text(&a.id);
                        pw.set_text(&a.password);
                        st.set_text(&match (replacing, warning) {
                            (false, _) => "New account created. Keep the ID and password to sync other devices.".to_string(),
                            (true, None) => "Replaced. The old ID and password open nothing now. Enter the new ones on your other devices.".to_string(),
                            (true, Some(w)) => format!("Moved to the new ID and password, but {w}. Try again later."),
                        });
                    }
                    Err(e) if replacing => st.set_text(&format!("Nothing was changed: {e}")),
                    Err(e) => st.set_text(&format!("Could not create account: {e}")),
                }
                b(false);
            });
        });
        let (sync_, st, b) = (self.shared.sync.clone(), status.clone(), busy);
        use_it.connect_clicked(move |_| {
            let account = Account {
                service: service.text().trim().to_string(),
                id: id.text().trim().to_string(),
                password: password.text().to_string(),
            };
            if account.id.is_empty() || account.password.is_empty() {
                st.set_text("Enter a sync ID and password.");
                return;
            }
            let (sync_, st, b) = (sync_.clone(), st.clone(), b.clone());
            b(true);
            st.set_text("Checking…");
            glib::spawn_future_local(async move {
                match sync_.use_account(account).await {
                    Ok(()) => st.set_text("Connected. Bookmarks and passwords now sync with this account."),
                    Err(e) => st.set_text(&format!("Could not use this account: {e}")),
                }
                b(false);
            });
        });
        dialog.present();
    }

    /// The ☰ menu: a short menu, as on Android. What's used most is on it;
    /// the rest is in submenus (Privacy & security, Plugins, More) that open
    /// beside it, as Android's do, rather than one long panel.
    fn build_menu(self: &Rc<Self>) -> gtk::Popover {
        self.install_menu_actions();
        let item = |label: &str, action: &str| gio::MenuItem::new(Some(label), Some(action));
        let custom = |id: &str| {
            let i = gio::MenuItem::new(None, None);
            i.set_attribute_value("custom", Some(&id.to_variant()));
            i
        };
        let section = |items: &[gio::MenuItem]| {
            let m = gio::Menu::new();
            for i in items {
                m.append_item(i);
            }
            m
        };

        let identify = gio::Menu::new();
        for preset in useragent::PRESETS {
            let i = item(preset.label, "win.user-agent");
            i.set_attribute_value("target", Some(&format!("preset:{}", preset.id).to_variant()));
            identify.append_item(&i);
        }
        let custom_ua = item("Custom…", "win.user-agent");
        custom_ua.set_attribute_value("target", Some(&"custom".to_variant()));
        identify.append_item(&custom_ua);
        let privacy = gio::Menu::new();
        privacy.append_section(
            None,
            &section(&[
                item("Remember history", "win.opt-history"),
                item("Reopen tabs on start", "win.opt-restore-tabs"),
                item("Allow site databases", "win.opt-databases"),
                item("Safer JavaScript (slower; after a restart)", "win.opt-no-jit"),
            ]),
        );
        privacy.append_submenu(Some("Identify as"), &identify);

        let plugins = gio::Menu::new();
        plugins.append_item(&custom("plugins"));
        plugins.append_section(None, &section(&[item("Install plugin…", "win.menu-install-plugin"), item("Open plugin folder", "win.open-plugin-folder")]));

        let more = gio::Menu::new();
        more.append_section(None, &section(&[item("Dark browser (pages unchanged)", "win.opt-dark-ui")]));
        more.append_section(
            None,
            &section(&[
                item("Draw video on the graphics card (after a restart)", "win.opt-gpu-video"),
                item("Decode video on the graphics card (after a restart)", "win.opt-gpu-decode"),
            ]),
        );

        let menu = gio::Menu::new();
        menu.append_item(&custom("mode"));
        let mut first = vec![item("History", "win.history")];
        if share::available() {
            first.push(item("Share page…", "win.share-page"));
        }
        first.push(item("Show bookmarks bar", "win.opt-bookmarks-bar"));
        menu.append_section(None, &section(&first));
        let subs = gio::Menu::new();
        subs.append_submenu(Some("Privacy & security"), &privacy);
        subs.append_submenu(Some("Plugins"), &plugins);
        subs.append_submenu(Some("More"), &more);
        menu.append_section(None, &subs);
        menu.append_section(
            None,
            &section(&[item("Wisp password…", "win.menu-password"), item("Clear cookies, site data and history", "win.clear-data")]),
        );
        menu.append_section(
            None,
            &section(&[item("Sync account…", "win.menu-sync"), item("Settings…", "win.menu-settings"), item("Check for updates…", "win.menu-updates")]),
        );
        menu.append_section(None, &section(&[item("Quit Wisp", "win.quit")]));

        // Submenus open beside the menu (NESTED), each its own popover.
        let popover = gtk::PopoverMenu::from_model_full(&menu, gtk::PopoverMenuFlags::NESTED);
        // What's kept of browsing, in a line at the top.
        let mode_label = gtk::Label::builder()
            .wrap(true)
            .max_width_chars(36)
            .xalign(0.0)
            .css_classes(["dim-label"])
            .margin_start(8)
            .margin_end(8)
            .margin_top(4)
            .margin_bottom(4)
            .build();
        popover.add_child(&mode_label, "mode");
        let plugin_list = gtk::Box::new(gtk::Orientation::Vertical, 2);
        plugin_list.set_margin_start(6);
        plugin_list.set_margin_end(6);
        // The plugin list is in the Plugins submenu: its own popover, inside
        // this one's widgets.
        if !add_menu_child(&popover, &plugin_list, "plugins") {
            eprintln!("wisp: the ☰ menu has no place for the plugin list");
        }
        // Other windows may have changed settings and plugins since.
        let w = Rc::downgrade(self);
        popover.connect_show(move |_| {
            let Some(win) = w.upgrade() else { return };
            mode_label.set_text(&mode_text(&win.shared.config.borrow()));
            win.sync_menu_states();
            win.fill_plugin_list(&plugin_list);
        });
        popover.upcast()
    }

    /// The ☰ menu's actions: a tick for each setting (saved at once), which
    /// browser to identify as, and the items that open a window (they wait
    /// for the menu to close first: opened over a menu still up, a window
    /// could fail to come up in any browser window but the first).
    fn install_menu_actions(self: &Rc<Self>) {
        type Set = fn(&Rc<Shared>, bool);
        let toggles: [(&str, Set); 8] = [
            ("opt-bookmarks-bar", |shared, on| {
                shared.config.borrow_mut().show_bookmarks_bar = on;
                for win in shared.windows.borrow().iter() {
                    win.bookmarks_row.set_visible(on && !win.window.is_fullscreen());
                }
            }),
            ("opt-dark-ui", |shared, on| {
                shared.config.borrow_mut().dark_ui = on;
                apply_dark_ui(on);
            }),
            // Turning history or tabs off deletes what was kept.
            ("opt-history", |shared, on| {
                shared.config.borrow_mut().save_history = on;
                if !on {
                    shared.state.clear_history();
                }
            }),
            ("opt-restore-tabs", |shared, on| {
                shared.config.borrow_mut().restore_tabs = on;
                if on {
                    shared.save_session_soon();
                } else {
                    shared.state.clear_session();
                }
            }),
            // IndexedDB, which some web apps need; in a private session kept
            // in memory and deleted when Wisp quits.
            ("opt-databases", |shared, on| {
                shared.config.borrow_mut().site_databases = on;
                shared.settings.set_enable_html5_database(on);
            }),
            // Without the JIT compiler, which most browser exploits go through.
            ("opt-no-jit", |shared, on| shared.config.borrow_mut().no_jit = on),
            // Untick if videos play black while their sound works.
            ("opt-gpu-video", |shared, on| shared.config.borrow_mut().gpu_video = on),
            // Untick if videos stop or flash (some drivers' decoders).
            ("opt-gpu-decode", |shared, on| shared.config.borrow_mut().gpu_decode = on),
        ];
        for (name, set) in toggles {
            let action = gio::SimpleAction::new_stateful(name, None, &false.to_variant());
            let w = Rc::downgrade(self);
            action.connect_change_state(move |a, value| {
                let (Some(win), Some(on)) = (w.upgrade(), value.and_then(|v| v.get::<bool>())) else { return };
                a.set_state(&on.to_variant());
                set(&win.shared, on);
                win.shared.config.borrow().save();
            });
            self.window.add_action(&action);
        }

        let ua = gio::SimpleAction::new_stateful("user-agent", Some(glib::VariantTy::STRING), &String::new().to_variant());
        let w = Rc::downgrade(self);
        ua.connect_change_state(move |a, value| {
            let (Some(win), Some(chosen)) = (w.upgrade(), value.and_then(|v| v.get::<String>())) else { return };
            if chosen == "custom" {
                glib::idle_add_local_once(move || win.ask_custom_user_agent());
            } else {
                a.set_state(&chosen.to_variant());
                win.set_user_agent(Some(chosen));
            }
        });
        self.window.add_action(&ua);

        type Later = fn(&Rc<BrowserWindow>);
        let later: [(&str, Later); 5] = [
            ("menu-password", |win| win.ask_wisp_password()),
            ("menu-install-plugin", |win| win.install_plugin()),
            ("menu-sync", |win| gtk::gio::prelude::ActionGroupExt::activate_action(&win.window, "sync-account", None)),
            ("menu-settings", |win| win.show_settings()),
            ("menu-updates", |win| win.show_update_dialog(None)),
        ];
        for (name, run) in later {
            let action = gio::SimpleAction::new(name, None);
            let w = Rc::downgrade(self);
            action.connect_activate(move |_, _| {
                let Some(win) = w.upgrade() else { return };
                glib::idle_add_local_once(move || run(&win));
            });
            self.window.add_action(&action);
        }

        let open_folder = gio::SimpleAction::new("open-plugin-folder", None);
        let w = Rc::downgrade(self);
        open_folder.connect_activate(move |_, _| {
            let dir = plugins::user_plugin_dir();
            let _ = std::fs::create_dir_all(&dir);
            if let Some(win) = w.upgrade() {
                win.open_path(&dir);
            }
        });
        self.window.add_action(&open_folder);

        let clear = gio::SimpleAction::new("clear-data", None);
        let sh = Rc::downgrade(&self.shared);
        clear.connect_activate(move |_, _| {
            let Some(shared) = sh.upgrade() else { return };
            shared.state.clear_history();
            shared.state.clear_session();
            // What sites were let do this run goes too: plain HTTP, pop-ups.
            shared.http_allowed.borrow_mut().clear();
            shared.popup_allowed.borrow_mut().clear();
            shared.update_https_filter(|| {});
            if let Some(mgr) = shared.session.website_data_manager() {
                mgr.clear(WebsiteDataTypes::ALL, glib::TimeSpan::from_seconds(0), None::<&gio::Cancellable>, |_| {});
            }
        });
        self.window.add_action(&clear);
    }

    /// The ☰ menu's ticks as the settings are now.
    fn sync_menu_states(&self) {
        let cfg = self.shared.config.borrow().clone();
        for (name, on) in [
            ("opt-bookmarks-bar", cfg.show_bookmarks_bar),
            ("opt-dark-ui", cfg.dark_ui),
            ("opt-history", cfg.save_history),
            ("opt-restore-tabs", cfg.restore_tabs),
            ("opt-databases", cfg.site_databases),
            ("opt-no-jit", cfg.no_jit),
            ("opt-gpu-video", cfg.gpu_video),
            ("opt-gpu-decode", cfg.gpu_decode),
        ] {
            if let Some(a) = self.window.lookup_action(name).and_downcast::<gio::SimpleAction>() {
                a.set_state(&on.to_variant());
            }
        }
        let chosen = match useragent::preset_of(cfg.user_agent.as_deref()) {
            Some(id) => format!("preset:{id}"),
            None => "custom".to_string(),
        };
        if let Some(a) = self.window.lookup_action("user-agent").and_downcast::<gio::SimpleAction>() {
            a.set_state(&chosen.to_variant());
        }
    }

    /// Set, change or remove the password that locks saved passwords,
    /// bookmarks, history and tabs; or unlock them if that was put off.
    fn ask_wisp_password(self: &Rc<Self>) {
        let v = vault::get();
        let kind = if !v.exists() {
            vault::Ask::Setup
        } else if !v.is_open() {
            vault::Ask::Unlock
        } else {
            vault::Ask::Change
        };
        let shared = self.shared.clone();
        vault::ask(&shared.app.clone(), Some(self.window.upcast_ref()), kind, move |ok| {
            if ok {
                // Bookmarks (and the bar) come back now it's open.
                shared.sync.warm_up();
            }
        });
    }

    /// The ☰ menu's plugins, in toolbar order: drag ⠿ to reorder, "Toolbar"
    /// shows or hides a plugin's buttons (hidden ones get them here instead),
    /// the switch turns the plugin on or off.
    fn set_user_agent(&self, setting: Option<String>) {
        let shared = &self.shared;
        {
            let mut cfg = shared.config.borrow_mut();
            cfg.user_agent = setting.clone();
            cfg.save();
        }
        let ua = useragent::resolve(setting.as_deref());
        shared.settings.set_user_agent(ua.as_deref());
        shared.plugins.set_ua_script(useragent::page_script(setting.as_deref()));
    }

    fn ask_custom_user_agent(self: &Rc<Self>) {
        let current = self.shared.config.borrow().user_agent.clone().filter(|s| !s.starts_with("preset:"));
        let entry = gtk::Entry::builder()
            .text(current.unwrap_or_else(|| useragent::resolve(None).unwrap_or_default()))
            .width_chars(60)
            .build();
        let dialog = gtk::Window::builder()
            .title("Custom user agent")
            .transient_for(&self.window)
            .modal(true)
            .resizable(false)
            .build();
        let save = gtk::Button::builder().label("Use").css_classes(["suggested-action"]).build();
        let cancel = gtk::Button::with_label("Cancel");
        let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        buttons.set_halign(gtk::Align::End);
        buttons.append(&cancel);
        buttons.append(&save);
        let vbox = gtk::Box::new(gtk::Orientation::Vertical, 8);
        vbox.set_margin_top(12);
        vbox.set_margin_bottom(12);
        vbox.set_margin_start(12);
        vbox.set_margin_end(12);
        vbox.append(&gtk::Label::builder().label("What Wisp tells sites it is, from the next page on:").xalign(0.0).build());
        vbox.append(&entry);
        vbox.append(&buttons);
        dialog.set_child(Some(&vbox));
        let d = dialog.clone();
        cancel.connect_clicked(move |_| d.close());
        let (d, w, e) = (dialog.clone(), Rc::downgrade(self), entry.clone());
        let use_it = move || {
            let text = e.text().trim().to_string();
            if let Some(win) = w.upgrade() {
                win.set_user_agent((!text.is_empty()).then_some(text).or(Some("preset:webkit".into())));
            }
            d.close();
        };
        let u = use_it.clone();
        save.connect_clicked(move |_| u());
        entry.connect_activate(move |_| use_it());
        dialog.present();
    }

    fn fill_plugin_list(self: &Rc<Self>, list: &gtk::Box) {
        while let Some(child) = list.first_child() {
            list.remove(&child);
        }
        let plugins = self.shared.ordered_plugins();
        if plugins.is_empty() {
            list.append(&gtk::Label::new(Some("No plugins installed")));
        }
        for p in plugins {
            let id = p.manifest.id.clone();
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            row.add_css_class("wisp-plugin-row");
            let handle = gtk::Label::builder().label("⠿").css_classes(["dim-label"]).tooltip_text("Drag to change the order of toolbar buttons").build();
            row.append(&handle);
            let text = format!("{} {}", p.manifest.name, p.manifest.version);
            let name = gtk::Label::builder().label(text.trim()).xalign(0.0).hexpand(true).tooltip_text(p.manifest.description.as_str()).build();
            row.append(&name);
            let missing = self.shared.plugins.missing_lists(&id);
            if !missing.is_empty() && p.enabled.get() {
                let why: Vec<String> = missing.iter().map(|(list, why)| format!("{list} isn't in use: {why}.")).collect();
                let warn = gtk::Label::builder()
                    .label(format!("⚠ {} list{} missing", missing.len(), if missing.len() == 1 { "" } else { "s" }))
                    .tooltip_text(why.join("\n"))
                    .css_classes(["warning"])
                    .build();
                row.append(&warn);
            }
            if !p.manifest.actions.is_empty() {
                let in_toolbar = self.shared.in_toolbar(&p);
                if !in_toolbar && p.enabled.get() {
                    // Kept out of the toolbar: its buttons live here.
                    for a in &p.manifest.actions {
                        let b = plugin_action_button(&p, a, &a.label);
                        b.add_css_class("flat");
                        row.append(&b);
                    }
                }
                let toolbar = gtk::CheckButton::builder().label("Toolbar").active(in_toolbar).tooltip_text("Show this plugin's buttons in the toolbar").build();
                let (w, l, plugin) = (Rc::downgrade(self), list.clone(), p.clone());
                toolbar.connect_toggled(move |c| {
                    let Some(win) = w.upgrade() else { return };
                    win.shared.set_in_toolbar(&plugin, c.is_active());
                    win.shared.rebuild_plugin_bars();
                    let (win, l) = (win.clone(), l.clone());
                    glib::idle_add_local_once(move || win.fill_plugin_list(&l));
                });
                row.append(&toolbar);
            }
            let switch = gtk::Switch::builder().active(p.enabled.get()).valign(gtk::Align::Center).build();
            let (w, l, pid, plugin) = (Rc::downgrade(self), list.clone(), id.clone(), p.clone());
            switch.connect_state_set(move |_, on| {
                // Not allowed yet: ask first, and stay off unless allowed.
                if on && !plugin.trusted.get() {
                    if let Some(win) = w.upgrade() {
                        let (w2, l) = (Rc::downgrade(&win), l.clone());
                        win.shared.review_plugin(&plugin, move |allowed| {
                            let Some(win) = w2.upgrade() else { return };
                            if allowed && let Some(v) = win.current_view() {
                                v.reload();
                            }
                            glib::idle_add_local_once(move || win.fill_plugin_list(&l));
                        });
                    }
                    return glib::Propagation::Stop;
                }
                if let Some(win) = w.upgrade() {
                    win.shared.plugins.set_enabled(&pid, on, &win.shared.config);
                    if let Some(v) = win.current_view() {
                        v.reload();
                    }
                    let l = l.clone();
                    glib::idle_add_local_once(move || win.fill_plugin_list(&l));
                }
                glib::Propagation::Proceed
            });
            row.append(&switch);

            row.set_widget_name(&format!("plugin:{id}"));
            let (w, l, moved) = (Rc::downgrade(self), list.clone(), id.clone());
            self.shared.reorderable(&handle, &row, list, true, move |target, after| {
                let Some(win) = w.upgrade() else { return };
                let Some(target_id) = target.widget_name().strip_prefix("plugin:").map(str::to_string) else { return };
                let mut order: Vec<String> = win.shared.ordered_plugins().iter().map(|p| p.manifest.id.clone()).collect();
                order.retain(|x| *x != moved);
                let at = order.iter().position(|x| *x == target_id).unwrap_or(order.len());
                order.insert((at + after as usize).min(order.len()), moved.clone());
                {
                    let mut cfg = win.shared.config.borrow_mut();
                    cfg.plugin_order = order;
                    cfg.save();
                }
                win.shared.rebuild_plugin_bars();
                win.fill_plugin_list(&l);
            });
            list.append(&row);
        }
    }

    // ---- tabs ----

    /// A new tab; its view, unless it's a link opened in the background,
    /// which loads only once it's first shown.
    pub fn new_tab(self: &Rc<Self>, uri: Option<&str>, related: Option<&WebView>, focus: bool) -> Option<WebView> {
        self.open_tab(uri, related, focus, None)
    }

    /// A tab for a page's own pop-up, which WebKit fills: it has a view.
    fn new_popup_tab(self: &Rc<Self>, related: &WebView) -> WebView {
        let view = self.open_tab(None, Some(related), false, None).expect("a pop-up's tab has a view");
        let Some(tab) = self.tabs.borrow().last().cloned() else { return view };
        // Out of sight until its page commits (see `Tab::pending` and the
        // load handlers); never anything to see after this long, it goes.
        tab.pending.set(true);
        tab.header.set_visible(false);
        let (w, t) = (Rc::downgrade(self), Rc::downgrade(&tab));
        glib::timeout_add_local_once(Duration::from_secs(POPUP_WAIT_SECS), move || {
            if let (Some(win), Some(tab)) = (w.upgrade(), t.upgrade())
                && tab.pending.get()
            {
                win.close_tab(&tab);
            }
        });
        view
    }

    /// A tab a page opened has shown a page: into the strip, and to the
    /// front if you're still on the tab that opened it.
    fn reveal_pending(self: &Rc<Self>, tab: &Rc<Tab>) {
        if !tab.pending.replace(false) {
            return;
        }
        tab.header.set_visible(true);
        let from_current = self.current_tab().is_some_and(|c| Some(c.id) == tab.opened_from.get());
        if from_current && let Some(n) = self.notebook.page_num(&tab.page) {
            self.notebook.set_current_page(Some(n));
        }
        self.shared.save_session_soon();
    }

    /// The window opened while the vault was asked for (see
    /// `Shared::waiting_window`), once it's open or put off: `uris` if any,
    /// else the last session's tabs (its other windows beside this one),
    /// else a new tab. The blank tab it held goes.
    pub fn fill_after_unlock(self: &Rc<Self>, uris: &[String]) {
        let blank: Vec<Rc<Tab>> = self.tabs.borrow().clone();
        let shared = self.shared.clone();
        if crate::vault::get().is_open() {
            // Bookmarks (and the bar) come now it's open.
            shared.sync.warm_up();
        }
        let saved: Vec<Vec<(String, String)>> = if uris.is_empty() && shared.config.borrow().restore_tabs {
            shared.state.load_session().into_iter().filter(|t| !t.is_empty()).collect()
        } else {
            Vec::new()
        };
        if !uris.is_empty() {
            for (i, u) in uris.iter().enumerate() {
                self.new_tab(Some(&shared.resolve_input(u)), None, i == 0);
            }
        } else if let Some((first, others)) = saved.split_first() {
            self.new_tab(Some(&first[0].0), None, true);
            for (uri, title) in &first[1..] {
                self.add_lazy_tab(uri, title);
            }
            for tabs in others {
                let win = BrowserWindow::new(&shared, &[tabs[0].0.clone()]);
                for (uri, title) in &tabs[1..] {
                    win.add_lazy_tab(uri, title);
                }
            }
        } else {
            self.new_tab(None, None, true);
        }
        for tab in blank {
            self.close_tab(&tab);
        }
        self.window.present();
    }

    /// The GTK window, to put a dialog on.
    pub fn gtk_window(&self) -> gtk::Window {
        self.window.clone().upcast()
    }

    /// A restored tab at the end of the strip that loads when first shown.
    pub fn add_lazy_tab(self: &Rc<Self>, uri: &str, title: &str) {
        self.open_tab(Some(uri), None, false, Some(title));
    }

    fn open_tab(self: &Rc<Self>, uri: Option<&str>, related: Option<&WebView>, focus: bool, lazy: Option<&str>) -> Option<WebView> {
        // Pop-ups and background tabs go next to the current tab; new and
        // restored tabs at the end.
        let next_to_current = lazy.is_none() && (related.is_some() || !focus);
        // A link opened in the background waits until you first look at it:
        // five videos opened at once would otherwise all load, play and
        // buffer together, and take the whole computer with them.
        let rewritten = uri.filter(|u| !u.is_empty()).map(|u| self.shared.rewrite(u).unwrap_or_else(|| u.to_string()));
        let lazy = match (&rewritten, lazy) {
            (Some(_), None) if related.is_none() && !focus => Some(""),
            _ => lazy,
        };
        let uri = if lazy.is_some() { rewritten.as_deref().or(uri) } else { uri };
        let page = gtk::Box::new(gtk::Orientation::Vertical, 0);
        // Every tab as wide as the others, whatever its title: a tab whose
        // page loads and gets a longer title doesn't push the rest along
        // the strip, away from where you were looking.
        let label = gtk::Label::builder()
            .label("New Tab")
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .width_chars(18)
            .max_width_chars(18)
            .xalign(0.0)
            .build();
        let tab_header = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        tab_header.add_css_class("wisp-tab");
        let tab = Rc::new(Tab {
            id: next_tab_id(),
            page: page.clone(),
            header: tab_header.clone(),
            label: label.clone(),
            view: RefCell::new(None),
            uri: RefCell::new(String::new()),
            title: RefCell::new(String::new()),
            state: RefCell::new(None),
            last_active: Cell::new(Instant::now()),
            upgraded_from: RefCell::new(None),
            http_offer: RefCell::new(None),
            parked: Cell::new(false),
            opened_from: Cell::new(None),
            pending: Cell::new(false),
        });

        tab_header.set_widget_name(&format!("tab:{}", tab.id));
        tab_header.append(&label);
        let close = gtk::Button::from_icon_name("window-close-symbolic");
        close.add_css_class("flat");
        let w = Rc::downgrade(self);
        let t = Rc::downgrade(&tab);
        close.connect_clicked(move |_| {
            if let (Some(win), Some(tab)) = (w.upgrade(), t.upgrade()) {
                win.close_tab(&tab);
            }
        });
        tab_header.append(&close);
        // Middle-click on a tab closes it.
        let middle = gtk::GestureClick::builder().button(2).build();
        let w = Rc::downgrade(self);
        let t = Rc::downgrade(&tab);
        middle.connect_released(move |_, _, _, _| {
            if let (Some(win), Some(tab)) = (w.upgrade(), t.upgrade()) {
                win.close_tab(&tab);
            }
        });
        tab_header.add_controller(middle);
        let select = gtk::GestureClick::builder().button(1).build();
        let w = Rc::downgrade(self);
        let t = Rc::downgrade(&tab);
        // A press on the close button isn't a press to switch: switching
        // first would take the click from it, so closing a tab you're not
        // on would only switch to it.
        let close_button = close.downgrade();
        select.connect_pressed(move |g, _, x, y| {
            let on_close = close_button.upgrade().is_some_and(|c| {
                g.widget().and_then(|h| h.pick(x, y, gtk::PickFlags::DEFAULT)).is_some_and(|p| p == c || p.is_ancestor(&c))
            });
            if on_close {
                return;
            }
            if let (Some(win), Some(tab)) = (w.upgrade(), t.upgrade())
                && let Some(n) = win.notebook.page_num(&tab.page) {
                    win.notebook.set_current_page(Some(n));
                }
        });
        tab_header.add_controller(select);
        self.make_draggable(&tab);

        let view = match lazy {
            None => Some(self.create_view(&tab, related)),
            Some(title) => {
                *tab.uri.borrow_mut() = uri.unwrap_or_default().to_string();
                let shown = if title.is_empty() { short_address(uri.unwrap_or_default()) } else { title };
                *tab.title.borrow_mut() = shown.to_string();
                tab.label.set_text(shown);
                tab.label.set_tooltip_text(Some(shown));
                None
            }
        };
        self.tabs.borrow_mut().push(tab.clone());
        // After the current tab and the tabs already opened from it, so
        // links opened one after another line up in the order you opened them.
        let idx = if next_to_current {
            let current = self.current_tab();
            tab.opened_from.set(current.as_ref().map(|c| c.id));
            self.current_index().map(|i| {
                let mut at = i + 1;
                while let Some(t) = self.notebook.nth_page(Some(at)).and_then(|p| self.tab_for_page(&p))
                    && t.opened_from.get().is_some()
                    && t.opened_from.get() == tab.opened_from.get()
                {
                    at += 1;
                }
                at
            })
        } else {
            None
        };
        let n = self.notebook.insert_page(&page, None::<&gtk::Widget>, idx);
        self.strip.append(&tab.header);
        self.order_strip();

        if related.is_none() && lazy.is_none() {
            let home = self.shared.config.borrow().homepage.clone();
            self.navigate(&tab, uri.unwrap_or(&home));
        }
        if focus {
            self.notebook.set_current_page(Some(n));
        }
        self.shared.save_session_soon();
        view
    }

    /// This window's tabs worth reopening, in order.
    fn saved_tabs(&self) -> Vec<SavedTab> {
        (0..self.notebook.n_pages())
            .filter_map(|n| self.notebook.nth_page(Some(n)).and_then(|p| self.tab_for_page(&p)))
            .filter(|t| !t.pending.get())
            .map(|t| (t.uri.borrow().clone(), t.title.borrow().clone()))
            .filter(|(uri, _)| !uri.is_empty() && uri != "wisp:start" && !uri.starts_with("wisp-plugin:"))
            .collect()
    }

    fn create_view(self: &Rc<Self>, tab: &Rc<Tab>, related: Option<&WebView>) -> WebView {
        let shared = &self.shared;
        let view = shared.new_web_view(related, false);
        view.set_vexpand(true);
        shared.views.borrow_mut().push(view.downgrade());
        self.connect_view(tab, &view);
        self.watch_parked(tab, &view);
        tab.page.append(&view);
        *tab.view.borrow_mut() = Some(view.clone());
        view
    }

    fn connect_view(self: &Rc<Self>, tab: &Rc<Tab>, view: &WebView) {
        self.page_tip.watch(view);
        // Video, audio and subtitles the page loads, for plugins that asked ("media").
        let (w, t) = (Rc::downgrade(self), Rc::downgrade(tab));
        view.connect_resource_load_started(move |v, resource, _| {
            let Some(win) = w.upgrade() else { return };
            if !win.shared.plugins.wants_media() {
                return;
            }
            let (w, t, page) = (w.clone(), t.clone(), v.uri().map(|u| u.to_string()));
            resource.connect_response_notify(move |r| {
                let (Some(win), Some(tab), Some(res)) = (w.upgrade(), t.upgrade(), r.response()) else { return };
                let url = res.uri().map(|u| u.to_string()).unwrap_or_default();
                let mime = res.mime_type().map(|m| m.to_string()).unwrap_or_default();
                if is_media(&url, &mime) {
                    let data = serde_json::json!({
                        "tabId": tab.id, "url": url, "mime": mime,
                        "size": res.content_length(), "pageUrl": page,
                    });
                    win.shared.plugins.media_event(&data);
                }
            });
        });
        let w = Rc::downgrade(self);
        view.connect_context_menu(move |view, menu, hit| {
            // Empty: the page shows a menu of its own (YouTube's player).
            // Plugins' items added to it made a second menu over the page's.
            if menu.n_items() == 0 {
                return true;
            }
            if let Some(win) = w.upgrade() {
                clear_menu_of_pointer(view);
                adjust_media_menu(menu, win.shared.media_loop.take());
                win.adjust_link_menu(menu, hit);
                win.add_plugin_menu_items(view, menu, hit);
            }
            false
        });
        let w = Rc::downgrade(self);
        let t = Rc::downgrade(tab);
        view.connect_title_notify(move |v| {
            let (Some(win), Some(tab)) = (w.upgrade(), t.upgrade()) else { return };
            let title = v.title().map(|s| s.to_string()).filter(|s| !s.is_empty());
            let title = title.unwrap_or_else(|| tab.uri.borrow().clone());
            tab.label.set_text(&title);
            tab.label.set_tooltip_text(Some(&title));
            if win.shared.config.borrow().save_history
                && let Some(uri) = v.uri().filter(|u| u.starts_with("https://") || u.starts_with("http://")) {
                    win.shared.state.set_title(&uri, &title);
                }
            *tab.title.borrow_mut() = title;
            win.shared.save_session_soon();
            if win.is_current(&tab) {
                win.sync_chrome(&tab);
            }
        });

        let w = Rc::downgrade(self);
        let t = Rc::downgrade(tab);
        view.connect_uri_notify(move |v| {
            let (Some(win), Some(tab)) = (w.upgrade(), t.upgrade()) else { return };
            *tab.uri.borrow_mut() = v.uri().map(|s| s.to_string()).unwrap_or_default();
            if win.is_current(&tab) {
                win.sync_chrome(&tab);
            }
        });

        let w = Rc::downgrade(self);
        let t = Rc::downgrade(tab);
        view.connect_estimated_load_progress_notify(move |v| {
            let (Some(win), Some(tab)) = (w.upgrade(), t.upgrade()) else { return };
            if win.is_current(&tab) {
                let p = v.estimated_load_progress();
                win.entry.set_progress_fraction(if p >= 1.0 { 0.0 } else { p });
            }
        });

        let w = Rc::downgrade(self);
        let t = Rc::downgrade(tab);
        view.connect_load_changed(move |v, event| {
            let (Some(win), Some(tab)) = (w.upgrade(), t.upgrade()) else { return };
            if std::env::var_os("WISP_DEBUG").is_some() {
                eprintln!("wisp: load {event:?} {}", v.uri().unwrap_or_default());
            }
            crate::perf::load_event(event);
            match event {
                // load-changed fires for the main frame only, which is exactly
                // where HTTPS upgrades and tracking-param stripping belong.
                LoadEvent::Started | LoadEvent::Redirected => {
                    let Some(uri) = v.uri() else { return };
                    // Going somewhere else: the failure page's offer is over.
                    if tab.http_offer.borrow().as_ref().is_some_and(|o| o.shown_uri != uri) {
                        *tab.http_offer.borrow_mut() = None;
                    }
                    if let Some(clean) = win.shared.rewrite(&uri) {
                        if uri.starts_with("http://") && clean.starts_with("https://") {
                            *tab.upgraded_from.borrow_mut() = Some(uri.to_string());
                        }
                        v.stop_loading();
                        v.load_uri(&clean);
                    }
                }
                LoadEvent::Committed => {
                    if v.uri().is_some_and(|u| !u.is_empty() && u != "about:blank") {
                        win.reveal_pending(&tab);
                    }
                    if v.uri().is_some_and(|u| u.starts_with("https://")) {
                        *tab.upgraded_from.borrow_mut() = None;
                    }
                    win.shared.save_session_soon();
                    let data = serde_json::json!({ "tabId": tab.id, "url": v.uri().map(|u| u.to_string()) });
                    win.shared.plugins.tab_event("tab-updated", &data);
                }
                LoadEvent::Finished => {
                    if win.shared.config.borrow().save_history
                        && let Some(uri) = v.uri().filter(|u| u.starts_with("https://") || u.starts_with("http://")) {
                            let title = v.title().map(|t| t.to_string()).unwrap_or_default();
                            win.shared.state.record(&uri, &title);
                        }
                }
                _ => {}
            }
            if win.is_current(&tab) {
                win.sync_chrome(&tab);
            }
        });

        // A certificate that doesn't check out: no way around it, and no
        // plain-HTTP offer either (an attacker in the middle would want
        // exactly that).
        let t = Rc::downgrade(tab);
        view.connect_load_failed_with_tls_errors(move |v, failing_uri, _, errors| {
            if let Some(tab) = t.upgrade() {
                *tab.http_offer.borrow_mut() = None;
            }
            v.load_alternate_html(&certificate_failed_page(failing_uri, errors), failing_uri, None);
            true
        });

        // A tab opened from a page (a pop-up, a link to a new tab) whose
        // first address the content filter blocks (an ad, a tracker) is
        // closed again rather than left showing WebKit's error page.
        let w = Rc::downgrade(self);
        let t = Rc::downgrade(tab);
        view.connect_load_failed(move |v, _, _, error| {
            let (Some(win), Some(tab)) = (w.upgrade(), t.upgrade()) else { return false };
            // Not yet shown (a pop-up): any failure but a cancelled load
            // (a redirect replacing it) and it goes, never seen.
            let unseen = tab.pending.get() && !is_cancellation(error);
            let blocked_first = tab.opened_from.get().is_some()
                && v.back_forward_list().and_then(|l| l.back_item()).is_none()
                && is_content_blocked(error);
            if !unseen && !blocked_first {
                return false;
            }
            let (w, t) = (Rc::downgrade(&win), Rc::downgrade(&tab));
            glib::idle_add_local_once(move || {
                if let (Some(win), Some(tab)) = (w.upgrade(), t.upgrade()) {
                    win.close_tab(&tab);
                }
            });
            true
        });

        let t = Rc::downgrade(tab);
        view.connect_load_failed(move |v, _, failing_uri, error| {
            let Some(tab) = t.upgrade() else { return false };
            let Some(original) = tab.upgraded_from.borrow().clone() else { return false };
            let same_host = privacy::scheme_and_host(failing_uri).map(|(_, h)| h)
                == privacy::scheme_and_host(&original).map(|(_, h)| h);
            if !failing_uri.starts_with("https://") || !same_host || is_cancellation(error) {
                return false;
            }
            let token = random_token();
            v.load_alternate_html(&https_failed_page(&original, error.message(), &token), failing_uri, None);
            *tab.http_offer.borrow_mut() = Some(HttpOffer { token, http_uri: original, shown_uri: failing_uri.to_string() });
            true
        });

        let w = Rc::downgrade(self);
        let t = Rc::downgrade(tab);
        view.connect_decide_policy(move |v, decision, kind| {
            let (Some(win), Some(tab)) = (w.upgrade(), t.upgrade()) else { return false };
            if kind != PolicyDecisionType::NavigationAction {
                return false;
            }
            let Some(nav) = decision.downcast_ref::<NavigationPolicyDecision>() else { return false };
            let Some(action) = nav.navigation_action() else { return false };
            let Some(uri) = action.request().and_then(|r| r.uri()) else { return false };

            // A web page can't take the tab to a plugin's page (which has
            // the plugin's API). Wisp can (the address bar, plugin buttons
            // set the tab's address first), and so can Back and Reload.
            let replay = matches!(action.navigation_type(), NavigationType::BackForward | NavigationType::Reload);
            if uri.starts_with(plugins::PAGE_SCHEME) && !replay && *tab.uri.borrow() != uri.as_str()
                && !may_open_plugin_page(v.uri().as_deref(), &uri)
            {
                decision.ignore();
                return true;
            }

            // "Continue over HTTP" on the HTTPS-failure page. Any page can
            // open a wisp-allow-http: link, so it only counts when it carries
            // the token of the failure page this tab is showing, and was
            // clicked. The token works once, for that page's site only.
            // (Not a wisp: link: web pages can't open those at all.)
            if let Some(token) = uri.strip_prefix("wisp-allow-http:") {
                decision.ignore();
                let offer = tab.http_offer.borrow_mut().take();
                let showing = v.uri();
                if let Some(offer) = offer
                    && continue_over_http(&offer, token, action.is_user_gesture(), showing.as_deref())
                    && let Some(site) = privacy::http_site(&offer.http_uri)
                {
                    win.shared.http_allowed.borrow_mut().insert(site);
                    // Loaded once the filter lets the site through.
                    let v = v.clone();
                    win.shared.update_https_filter(move || v.load_uri(&offer.http_uri));
                }
                return true;
            }

            // An http:// address the content filter is about to upgrade (see
            // `privacy::https_filter`): remembered, so that if HTTPS fails
            // the page that says so can offer plain HTTP. Navigations a page
            // starts itself don't show their address when the load starts.
            if uri.starts_with("http://") && win.shared.rewrite(&uri).is_some_and(|clean| clean.starts_with("https://")) {
                *tab.upgraded_from.borrow_mut() = Some(uri.to_string());
            }

            // claude://, mailto:, magnet: and the like belong to other apps
            // (a sign-in page handing back to its app, for one).
            if is_app_link(&uri) {
                decision.ignore();
                let page = v.uri().map(|u| u.to_string()).unwrap_or_default();
                win.open_app_link(&uri, &page);
                return true;
            }

            // Middle-click or Ctrl+click opens links in a background tab.
            let ctrl = gdk::ModifierType::CONTROL_MASK.bits();
            if action.is_user_gesture() && (action.mouse_button() == 2 || action.modifiers() & ctrl != 0) {
                decision.ignore();
                win.new_tab(Some(&uri), None, false);
                return true;
            }

            // A clicked link loses its tracking parameters before it's
            // followed, so the tracked address is never sent. Clicks only:
            // WebKit doesn't say which frame other navigations are for, and
            // a frame's own load mustn't take over the tab. What gets past
            // this (a redirect, a page's script) is cleaned once it starts.
            if action.is_user_gesture()
                && action.navigation_type() == NavigationType::LinkClicked
                && action.frame_name().is_none_or(|name| name.is_empty())
                && win.shared.config.borrow().strip_tracking_params
                && let Some(clean) = privacy::strip_params(&uri)
            {
                decision.ignore();
                win.navigate(&tab, &clean);
                return true;
            }

            // A .onion address is opened only if, right now, it would go to
            // Tor (see `onion_proxied`), never on what was true earlier: if
            // that proxy has gone, the content filter closes them again too.
            if privacy::scheme_and_host(&uri).is_some_and(|(_, h)| is_onion(h)) {
                let decision = decision.clone();
                let shared = Rc::downgrade(&win.shared);
                glib::spawn_future_local(async move {
                    let ok = onion_proxied().await;
                    if ok { decision.use_() } else { decision.ignore() }
                    if let Some(shared) = shared.upgrade()
                        && shared.onion_open.get() != ok {
                            shared.update_https_filter(|| {});
                        }
                });
                return true;
            }
            false
        });

        // target=_blank links open as tabs sharing the opener's process.
        // Script pop-ups (window.open) to another site are the usual
        // click-hijack/popunder trick, so they're held back behind a bar.
        let w = Rc::downgrade(self);
        view.connect_create(move |v, action| {
            let win = w.upgrade()?;
            let target = action.request().and_then(|r| r.uri()).map(|u| u.to_string()).unwrap_or_default();
            let opener = v.uri().map(|u| u.to_string()).unwrap_or_default();
            let opener_site = site_of(&opener);
            if is_app_link(&target) {
                win.open_app_link(&target, &opener);
                return None;
            }
            if target.starts_with(plugins::PAGE_SCHEME) && !may_open_plugin_page(Some(&opener), &target) {
                return None;
            }
            // A link a script clicks (no click of yours) is a pop-up too.
            let clicked = action.is_user_gesture();
            let is_link = clicked && action.navigation_type() == NavigationType::LinkClicked;
            let same_site = !target.is_empty() && site_of(&target) == opener_site;
            let allowed = win.shared.popup_allowed.borrow().contains(&opener_site);
            if is_link || same_site || allowed {
                let new_view = win.new_popup_tab(v);
                return Some(new_view.upcast());
            }
            // One a page opened by itself, with no click: dropped, as if it
            // had never happened. One that followed a click (a sign-in
            // window, say) can still be opened from the bar.
            if clicked {
                win.show_blocked_popup(&target, &opener_site);
            }
            None
        });

        let w = Rc::downgrade(self);
        let t = Rc::downgrade(tab);
        view.connect_close(move |_| {
            if let (Some(win), Some(tab)) = (w.upgrade(), t.upgrade()) {
                win.close_tab(&tab);
            }
        });

        // Deny geolocation, camera, microphone, notifications, ... by default.
        view.connect_permission_request(|_, req| {
            req.deny();
            true
        });

        view.connect_web_process_terminated(|v, reason| {
            let uri = v.uri().map(|s| s.to_string()).unwrap_or_default();
            eprintln!("wisp: a tab's web process terminated: {reason:?}");
            let html = format!(
                "<title>Tab crashed</title><body style='font-family:sans-serif;padding:3em'>\
                 <h2>This page stopped ({reason:?})</h2><p>Press Ctrl+R to reload.</p>"
            );
            v.load_alternate_html(&html, &uri, None);
        });
    }

    /// Hand a link for another app to the app the system has for it, after
    /// asking (a page could otherwise launch apps at will). "Always" skips
    /// the question for that kind of link from then on.
    fn open_app_link(self: &Rc<Self>, uri: &str, page: &str) {
        let scheme = uri.split(':').next().unwrap_or_default().to_ascii_lowercase();
        let Some(app) = gio::AppInfo::default_for_uri_scheme(&scheme) else {
            let dialog = gtk::AlertDialog::builder()
                .message(format!("No app is set up to open {scheme}: links"))
                .detail(uri.chars().take(200).collect::<String>())
                .buttons(["Close"])
                .build();
            dialog.show(Some(&self.window));
            return;
        };
        let launch = {
            let (uri, scheme) = (uri.to_string(), scheme.clone());
            move || {
                if let Err(e) = app.launch_uris(&[&uri], None::<&gio::AppLaunchContext>) {
                    eprintln!("wisp: opening a {scheme}: link: {e}");
                }
            }
        };
        if self.shared.config.borrow().allowed_app_links.contains(&scheme) {
            launch();
            return;
        }
        let from = site_of(page);
        let name = gio::AppInfo::default_for_uri_scheme(&scheme).map(|a| a.display_name().to_string()).unwrap_or_default();
        let dialog = gtk::AlertDialog::builder()
            .message(format!("Open {name}?"))
            .detail(if from.is_empty() {
                format!("A page wants to open a {scheme}: link in {name}.")
            } else {
                format!("{from} wants to open a {scheme}: link in {name}.")
            })
            .buttons(["Cancel", "Open", "Always open"])
            .cancel_button(0)
            .default_button(1)
            .build();
        let shared = self.shared.clone();
        dialog.choose(Some(&self.window), None::<&gio::Cancellable>, move |choice| match choice {
            Ok(1) => launch(),
            Ok(2) => {
                {
                    let mut cfg = shared.config.borrow_mut();
                    cfg.allowed_app_links.push(scheme);
                    cfg.save();
                }
                launch();
            }
            _ => {}
        });
    }

    fn navigate(self: &Rc<Self>, tab: &Rc<Tab>, uri: &str) {
        let view = self.view_of(tab);
        let asked = uri;
        let uri = self.shared.rewrite(uri).unwrap_or_else(|| uri.to_string());
        // An http:// address made https:// here: if that fails, the page
        // that says so can offer plain HTTP.
        *tab.upgraded_from.borrow_mut() = (asked.starts_with("http://") && uri.starts_with("https://")).then(|| asked.to_string());
        *tab.uri.borrow_mut() = uri.clone();
        *tab.state.borrow_mut() = None;
        view.load_uri(&uri);
    }

    /// The tab's view, re-creating it if the tab was suspended.
    fn view_of(self: &Rc<Self>, tab: &Rc<Tab>) -> WebView {
        if let Some(v) = tab.view.borrow().clone() {
            return v;
        }
        while let Some(child) = tab.page.first_child() {
            tab.page.remove(&child);
        }
        let view = self.create_view(tab, None);
        let state = tab.state.borrow_mut().take();
        match state {
            Some(state) => {
                view.restore_session_state(&state);
                match view.back_forward_list().and_then(|l| l.current_item()) {
                    Some(item) => view.go_to_back_forward_list_item(&item),
                    None => view.load_uri(&tab.uri.borrow()),
                }
            }
            None => {
                let uri = tab.uri.borrow().clone();
                if !uri.is_empty() {
                    view.load_uri(&uri);
                }
            }
        }
        view
    }

    /// Keep a tab that's playing going while another is shown. WebKit pauses
    /// a page's video and music as soon as its view is hidden, which is
    /// what a tab you leave is; so its view moves onto the window's stage,
    /// still there as far as WebKit can tell but fully see-through and out
    /// of the mouse's way. It goes back into its tab when you return, or a
    /// little after it stops playing.
    fn park(self: &Rc<Self>, tab: &Rc<Tab>) {
        let Some(view) = tab.view.borrow().clone() else { return };
        if tab.parked.replace(true) {
            return;
        }
        tab.page.remove(&view);
        view.set_opacity(0.0);
        view.set_can_target(false);
        view.set_can_focus(false);
        self.stage.add_overlay(&view);
    }

    /// Back into its own page (hidden again unless it's the current tab).
    fn unpark(&self, tab: &Tab) {
        if !tab.parked.replace(false) {
            return;
        }
        let Some(view) = tab.view.borrow().clone() else { return };
        self.stage.remove_overlay(&view);
        view.set_opacity(1.0);
        view.set_can_target(true);
        view.set_can_focus(true);
        tab.page.append(&view);
    }

    /// A parked tab that has stopped playing goes back into its page, after
    /// a while: between songs or videos there's a moment of silence.
    fn watch_parked(self: &Rc<Self>, tab: &Rc<Tab>, view: &WebView) {
        let (w, t) = (Rc::downgrade(self), Rc::downgrade(tab));
        view.connect_is_playing_audio_notify(move |view| {
            if view.is_playing_audio() || !t.upgrade().is_some_and(|t| t.parked.get()) {
                return;
            }
            let (w, t, view) = (w.clone(), t.clone(), view.downgrade());
            glib::timeout_add_seconds_local_once(30, move || {
                let (Some(win), Some(tab), Some(view)) = (w.upgrade(), t.upgrade(), view.upgrade()) else { return };
                if !view.is_playing_audio() {
                    win.unpark(&tab);
                }
            });
        });
    }

    /// Free a background tab's web content, keeping its URL and history.
    fn suspend(&self, tab: &Tab) {
        self.unpark(tab);
        let Some(view) = tab.view.borrow_mut().take() else { return };
        *tab.state.borrow_mut() = view.session_state();
        tab.page.remove(&view);
        let note = gtk::Label::new(Some("Tab suspended to save memory"));
        note.add_css_class("dim-label");
        note.set_vexpand(true);
        tab.page.append(&note);
    }

    fn start_suspend_timer(self: &Rc<Self>) {
        let w = Rc::downgrade(self);
        glib::timeout_add_seconds_local(60, move || {
            let Some(win) = w.upgrade() else { return glib::ControlFlow::Break };
            let minutes = win.shared.config.borrow().suspend_tabs_after_minutes;
            if minutes == 0 {
                return glib::ControlFlow::Continue;
            }
            let current = win.current_tab();
            for tab in win.tabs.borrow().iter() {
                let is_current = current.as_ref().is_some_and(|c| Rc::ptr_eq(c, tab));
                let busy = tab.view.borrow().as_ref().is_some_and(|v| v.is_playing_audio() || v.is_loading());
                if busy {
                    // Its time counts from when it stops.
                    tab.last_active.set(Instant::now());
                }
                if wisp_core::tabs::should_unload(minutes, tab.last_active.get().elapsed(), is_current, busy) {
                    win.suspend(tab);
                }
            }
            glib::ControlFlow::Continue
        });
    }

    fn close_tab(self: &Rc<Self>, tab: &Rc<Tab>) {
        // Where the strip was scrolled to: closing a tab leaves the others
        // where they were, not back at the start.
        let at = self.strip_scroll.hadjustment().value();
        if tab.parked.replace(false)
            && let Some(view) = tab.view.borrow().as_ref()
        {
            self.stage.remove_overlay(view);
        }
        if let Some(n) = self.notebook.page_num(&tab.page) {
            self.notebook.remove_page(Some(n));
        }
        self.strip.remove(&tab.header);
        self.shared.save_session_soon();
        self.shared.plugins.tab_event("tab-closed", &serde_json::json!({ "tabId": tab.id }));
        self.tabs.borrow_mut().retain(|t| !Rc::ptr_eq(t, tab));
        let view = tab.view.borrow_mut().take();
        if let Some(view) = view {
            retire_view(&view);
        }
        if self.tabs.borrow().is_empty() {
            self.window.close();
            return;
        }
        // Once the strip is laid out without it: as it was (as far as it
        // still goes), with the tab now shown in view.
        let w = Rc::downgrade(self);
        glib::idle_add_local_once(move || {
            let Some(win) = w.upgrade() else { return };
            let adj = win.strip_scroll.hadjustment();
            adj.set_value(at.min(adj.upper() - adj.page_size()).max(0.0));
            if let Some(current) = win.current_tab() {
                win.highlight_tab(&current);
            }
        });
    }

    /// A plugin page in a popover under its toolbar button, sized to fit
    /// its content (re-measured while open, as lists in it grow). It opens
    /// once its page is there: opened before, it was an empty box that
    /// closed again while the page's engine started.
    fn show_plugin_popup(self: &Rc<Self>, p: &plugins::Plugin, page: &str, target: &str) {
        if self.plugin_popup_loading.borrow().as_deref() == Some(target) {
            return; // clicked again while it loads
        }
        *self.plugin_popup_loading.borrow_mut() = Some(target.to_string());
        // The button for this action, or the plugin bar when it isn't in the toolbar.
        let mut anchor: gtk::Widget = self.plugin_bar.clone().upcast();
        let mut child = self.plugin_bar.first_child();
        while let Some(c) = child {
            if c.downcast_ref::<gtk::Button>().and_then(|b| b.action_target_value()).and_then(|v| v.get::<String>()).as_deref() == Some(target) {
                anchor = c.clone();
            }
            child = c.next_sibling();
        }
        let view = self.shared.new_web_view(None, true);
        self.shared.views.borrow_mut().push(view.downgrade());
        view.set_size_request(380, 300);
        // Toolbar buttons sit at the window's right edge: the pop-up opens
        // leftward from its button so none of it ends up off the screen.
        let popover = gtk::Popover::builder().child(&view).halign(gtk::Align::End).build();
        popover.set_parent(&anchor);
        let tab = self.current_tab().map_or(0, |t| t.id);
        view.load_uri(&format!("{}?tab={tab}", p.page_url(page)));

        let fit = |v: &WebView| {
            let v = v.clone();
            // The height of what's in it: scrollHeight is never less than
            // the pop-up already is, so it could only grow.
            let js = "JSON.stringify([document.documentElement.scrollWidth, Math.ceil(document.documentElement.getBoundingClientRect().height)])";
            v.clone().evaluate_javascript(js, None, None, None::<&gio::Cancellable>, move |res| {
                let size: Option<(i32, i32)> = res.ok().and_then(|r| serde_json::from_str(r.to_str().as_str()).ok());
                if let Some((w, h)) = size {
                    v.set_size_request(w.clamp(260, 800), h.clamp(80, 600));
                }
            });
        };
        // Shown once: when its page is loaded, or after a moment if that
        // takes long.
        let shown = Rc::new(Cell::new(false));
        let (w, v, po, t) = (Rc::downgrade(self), view.downgrade(), popover.downgrade(), target.to_string());
        let show = Rc::new(move || {
            if shown.replace(true) {
                return;
            }
            let (Some(win), Some(po)) = (w.upgrade(), po.upgrade()) else { return };
            if win.plugin_popup_loading.borrow().as_deref() != Some(t.as_str()) {
                // Another plugin's was asked for meanwhile.
                po.unparent();
                return;
            }
            win.plugin_popup_loading.borrow_mut().take();
            po.popup();
            let (v, po) = (v.clone(), po.downgrade());
            glib::timeout_add_local(Duration::from_millis(300), move || {
                let (Some(v), Some(po)) = (v.upgrade(), po.upgrade()) else { return glib::ControlFlow::Break };
                if !po.is_visible() {
                    return glib::ControlFlow::Break;
                }
                fit(&v);
                glib::ControlFlow::Continue
            });
        });
        let s = show.clone();
        view.connect_load_changed(move |v, e| {
            if e == LoadEvent::Finished {
                fit(v);
                // After it's measured, so it opens at its size.
                let s = s.clone();
                glib::timeout_add_local_once(Duration::from_millis(60), move || s());
            }
        });
        glib::timeout_add_local_once(Duration::from_millis(2500), move || show());
        // Right-click "Open in New Tab", and links that ask for a new
        // window, open web pages as background tabs, as they do in a tab.
        let w = Rc::downgrade(self);
        view.connect_context_menu(move |view, menu, hit| {
            if let Some(win) = w.upgrade() {
                clear_menu_of_pointer(view);
                adjust_media_menu(menu, win.shared.media_loop.take());
                win.adjust_link_menu(menu, hit);
            }
            false
        });
        let w = Rc::downgrade(self);
        view.connect_create(move |_, action| {
            let uri = action.request().and_then(|r| r.uri()).filter(|u| u.starts_with("https://") || u.starts_with("http://"))?;
            w.upgrade()?.new_tab(Some(&uri), None, false);
            None
        });
        // window.close() in the page closes the popup.
        // (Held weakly: the pop-up holds the page, and each holding the
        // other kept both, and the page's process, after it closed.)
        let po = popover.downgrade();
        view.connect_close(move |_| {
            if let Some(po) = po.upgrade() {
                po.popdown();
            }
        });
        // Escape closes it before its page sees the key, which at times got
        // lost there.
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let po = popover.downgrade();
        keys.connect_key_pressed(move |_, key, _, _| {
            if key != gdk::Key::Escape {
                return glib::Propagation::Proceed;
            }
            if let Some(po) = po.upgrade() {
                po.popdown();
            }
            glib::Propagation::Stop
        });
        popover.add_controller(keys);
        popover.connect_closed(|p| {
            let p = p.clone();
            glib::idle_add_local_once(move || p.unparent());
        });
    }

    /// "Open Link" goes (a click does that); "Open Link in New Window"
    /// becomes "Open in New Tab", which opens it in the background so
    /// you stay where you are while it loads. Likewise for images.
    fn adjust_link_menu(self: &Rc<Self>, menu: &webkit6::ContextMenu, hit: &webkit6::HitTestResult) {
        use webkit6::ContextMenuAction as A;
        for (pos, item) in menu.items().iter().enumerate().rev() {
            let (name, label, uri) = match item.stock_action() {
                A::OpenLink => {
                    menu.remove(item);
                    continue;
                }
                A::OpenLinkInNewWindow => ("open-link-in-tab", "Open in New Tab", hit.link_uri()),
                A::OpenImageInNewWindow => ("open-image-in-tab", "Open Image in New Tab", hit.image_uri()),
                _ => continue,
            };
            let Some(uri) = uri else { continue };
            // A name of its own for each: the menu keeps one action per name,
            // so on a linked picture both entries would open the picture.
            let action = gio::SimpleAction::new(name, None);
            let (w, uri) = (Rc::downgrade(self), uri.to_string());
            action.connect_activate(move |_, _| {
                if let Some(win) = w.upgrade() {
                    win.new_tab(Some(&uri), None, false);
                }
            });
            menu.remove(item);
            menu.insert(&webkit6::ContextMenuItem::from_gaction(&action, label, None), pos as i32);
        }
        self.add_share_menu_items(menu, hit);
    }

    /// On FerroOS: Share Picture… and Share Link…, through its Share box.
    fn add_share_menu_items(self: &Rc<Self>, menu: &webkit6::ContextMenu, hit: &webkit6::HitTestResult) {
        if !share::available() {
            return;
        }
        let page = self.current_view().and_then(|v| v.uri()).map(|u| u.to_string()).unwrap_or_default();
        let mut items = Vec::new();
        if hit.context_is_image()
            && let Some(uri) = hit.image_uri()
        {
            let action = gio::SimpleAction::new("share-picture", None);
            let (w, uri, page) = (Rc::downgrade(self), uri.to_string(), page.clone());
            action.connect_activate(move |_, _| {
                let (w, uri, page) = (w.clone(), uri.clone(), page.clone());
                let Some(how) = w.upgrade().map(|win| win.picture_fetch()) else { return };
                glib::spawn_future_local(async move {
                    if let Err(e) = share::picture(&uri, &page, &how).await
                        && let Some(win) = w.upgrade()
                    {
                        win.share_failed(e);
                    }
                });
            });
            items.push(webkit6::ContextMenuItem::from_gaction(&action, "Share Picture…", None));
        }
        if hit.context_is_link()
            && let Some(uri) = hit.link_uri().map(|u| u.to_string()).filter(|u| u.starts_with("https://") || u.starts_with("http://"))
        {
            let action = gio::SimpleAction::new("share-link", None);
            let w = Rc::downgrade(self);
            action.connect_activate(move |_, _| {
                let Some(win) = w.upgrade() else { return };
                if let Err(e) = share::link(&win.shared.link_to_share(&uri)) {
                    win.share_failed(e);
                }
            });
            items.push(webkit6::ContextMenuItem::from_gaction(&action, "Share Link…", None));
        }
        if !items.is_empty() {
            menu.append(&webkit6::ContextMenuItem::new_separator());
            for item in items {
                menu.append(&item);
            }
        }
    }

    /// How Share Picture fetches a picture: with the browser's user agent,
    /// and HTTPS-only and tracking parameters as for pages.
    fn picture_fetch(self: &Rc<Self>) -> share::Fetch {
        let user_agent = self
            .current_view()
            .and_then(|v| WebViewExt::settings(&v))
            .and_then(|s| s.user_agent())
            .map(|u| u.to_string())
            .unwrap_or_else(|| "Mozilla/5.0".into());
        let shared = Rc::downgrade(&self.shared);
        let rewrite = Box::new(move |uri: &str| {
            shared.upgrade().and_then(|s| s.rewrite(uri)).unwrap_or_else(|| uri.to_string())
        });
        share::Fetch { user_agent, rewrite }
    }

    fn share_failed(&self, why: String) {
        gtk::AlertDialog::builder().message("Couldn't share").detail(why).build().show(Some(&self.window));
    }

    fn add_plugin_menu_items(&self, view: &WebView, menu: &webkit6::ContextMenu, hit: &webkit6::HitTestResult) {
        let mut separated = false;
        for p in self.shared.plugins.enabled() {
            for item in &p.manifest.context_menu {
                let fits = item.contexts.iter().any(|c| match c.as_str() {
                    "editable" => hit.context_is_editable(),
                    "link" => hit.context_is_link(),
                    "media" => hit.context_is_media(),
                    "selection" => hit.context_is_selection(),
                    "page" => true,
                    _ => false,
                });
                if !fits {
                    continue;
                }
                if !separated {
                    menu.append(&webkit6::ContextMenuItem::new_separator());
                    separated = true;
                }
                let action = gio::SimpleAction::new(&format!("{}-{}", p.manifest.id, item.id), None);
                let tab = self.tabs.borrow().iter().find(|t| t.view.borrow().as_ref() == Some(view)).map_or(0, |t| t.id);
                let text = |s: Option<glib::GString>| s.map(|s| s.to_string());
                let data = serde_json::json!({
                    "id": item.id,
                    "tabId": tab,
                    "pageUrl": text(view.uri()),
                    "pageTitle": text(view.title()),
                    "linkUrl": text(hit.link_uri()),
                    "mediaUrl": text(hit.media_uri()),
                });
                let (view, world) = (view.downgrade(), p.world());
                let (plugins, plugin) = (self.shared.plugins.clone(), p.clone());
                action.connect_activate(move |_, _| {
                    // A plugin with a background script handles it there.
                    if plugins.emit_to_background(&plugin, "context-menu", &data) {
                        return;
                    }
                    let Some(view) = view.upgrade() else { return };
                    let js = format!("globalThis.wisp && wisp._emit('context-menu', {data});");
                    view.evaluate_javascript(&js, Some(&world), None, None::<&gio::Cancellable>, |_| {});
                });
                menu.append(&webkit6::ContextMenuItem::from_gaction(&action, &item.label, None));
            }
        }
    }

    /// Tabs can be dragged to a new position in the strip, or onto the
    /// bookmarks bar to bookmark them there.
    fn make_draggable(self: &Rc<Self>, tab: &Rc<Tab>) {
        let w = Rc::downgrade(self);
        let zones = move |_: &gtk::graphene::Point| {
            let Some(win) = w.upgrade() else { return Vec::new() };
            let mut zones = Vec::new();
            if win.bookmarks_row.is_visible() {
                zones.push(DropZone {
                    container: win.bookmarks_bar.clone().upcast(),
                    vertical: false,
                    area: Some(win.bookmarks_scroll.clone().upcast()),
                });
            }
            zones.push(DropZone { container: win.strip.clone().upcast(), vertical: false, area: None });
            zones
        };
        let (w, t) = (Rc::downgrade(self), Rc::downgrade(tab));
        self.shared.reorderable_zones(&tab.header, &tab.header, zones, move |target, after| {
            let (Some(win), Some(moved)) = (w.upgrade(), t.upgrade()) else { return };
            if target.parent().as_ref() == Some(win.bookmarks_bar.upcast_ref()) {
                let at = target.widget_name().strip_prefix("bookmark:").and_then(|t| t.parse::<i64>().ok()).map(|id| (id, after));
                win.bookmark_tab(&moved, at);
                return;
            }
            let onto = win.tabs.borrow().iter().find(|x| x.header.upcast_ref::<gtk::Widget>() == &target).cloned();
            let Some(onto) = onto else { return };
            let Some(mut to) = win.notebook.page_num(&onto.page) else { return };
            if after {
                to += 1;
            }
            let from = win.notebook.page_num(&moved.page).unwrap_or(to);
            if from < to {
                to -= 1;
            }
            win.notebook.reorder_child(&moved.page, Some(to));
            win.order_strip();
            win.shared.save_session_soon();
        });
    }

    /// Bookmark a tab's page next to bookmark `at` (id, after it), or first.
    fn bookmark_tab(&self, tab: &Tab, at: Option<(i64, bool)>) {
        let url = tab.uri.borrow().clone();
        if !(url.starts_with("https://") || url.starts_with("http://")) {
            return;
        }
        let title = Some(tab.title.borrow().trim().to_string()).filter(|t| !t.is_empty()).unwrap_or_else(|| site_of(&url));
        let first = self.bookmark_items.borrow().first().map(|(_, id, _, _)| *id);
        let Some((target, after)) = at.or(first.map(|f| (f, false))) else {
            return self.add_bookmark(title, url, None);
        };
        self.add_bookmark(title, url, Some((target, after)));
    }

    fn add_bookmark(&self, title: String, url: String, at: Option<(i64, bool)>) {
        let sync = self.shared.sync.clone();
        glib::spawn_future_local(async move {
            let prefix = ["b_".to_string()];
            let result = match sync.add(serde_json::json!({ "title": format!("b_{title}"), "url": url })).await {
                Ok(id) => match at {
                    Some((target, after)) => sync.move_entry(id, target, after, &prefix).await,
                    None => Ok(()),
                },
                Err(e) => Err(e),
            };
            if let Err(e) = result {
                eprintln!("wisp: adding bookmark: {e}");
            }
        });
    }

    /// Put the strip's tab buttons in the notebook's page order.
    fn order_strip(&self) {
        let mut prev: Option<gtk::Widget> = None;
        for n in 0..self.notebook.n_pages() {
            let Some(tab) = self.notebook.nth_page(Some(n)).and_then(|p| self.tab_for_page(&p)) else { continue };
            self.strip.reorder_child_after(&tab.header, prev.as_ref());
            prev = Some(tab.header.clone().upcast());
        }
    }

    fn highlight_tab(&self, tab: &Rc<Tab>) {
        for t in self.tabs.borrow().iter() {
            t.header.remove_css_class("active");
        }
        tab.header.add_css_class("active");
        // Scroll it into view once it has a position.
        let (header, strip, scroll) = (tab.header.clone(), self.strip.clone(), self.strip_scroll.clone());
        glib::idle_add_local_once(move || {
            let Some(b) = header.compute_bounds(&strip) else { return };
            let adj = scroll.hadjustment();
            let (x, w) = (b.x() as f64, b.width() as f64);
            if x < adj.value() {
                adj.set_value(x);
            } else if x + w > adj.value() + adj.page_size() {
                adj.set_value(x + w - adj.page_size());
            }
        });
    }

    fn cycle_tab(&self, delta: i32) {
        let n = self.notebook.n_pages() as i32;
        if n == 0 {
            return;
        }
        let cur = self.notebook.current_page().unwrap_or(0) as i32;
        self.notebook.set_current_page(Some(((cur + delta).rem_euclid(n)) as u32));
    }

    fn zoom(&self, factor: Option<f64>) {
        if let Some(v) = self.current_view() {
            v.set_zoom_level(factor.map_or(1.0, |f| (v.zoom_level() * f).clamp(0.3, 5.0)));
        }
    }

    /// For testing: save the window as a PNG after `delay`, then quit.
    /// Bookmarks under the address bar, in their saved order: click opens in
    /// this tab, middle-click in a new one, drag to reorder (also to and from
    /// the » menu), right-click for more.
    fn rebuild_bookmarks_bar(self: &Rc<Self>) {
        let marks = self.shared.sync.cached("b_");
        // Most changes aren't to the bar's bookmarks (a saved password, a
        // bookmark in another folder): the bar stays as it is.
        let shown: Vec<(i64, String, String)> = marks
            .iter()
            .map(|b| (b["id"].as_i64().unwrap_or(0), b["name"].as_str().unwrap_or("").to_string(), b["url"].as_str().unwrap_or("").to_string()))
            .collect();
        if self.bar_shows.borrow().as_ref() == Some(&shown) {
            return;
        }
        *self.bar_shows.borrow_mut() = Some(shown);
        while let Some(child) = self.bookmarks_bar.first_child() {
            self.bookmarks_bar.remove(&child);
        }
        // Its list would be out of date.
        if let Some(p) = self.bookmarks_overflow.popover() {
            p.popdown();
        }
        self.bookmark_items.borrow_mut().clear();
        if marks.is_empty() {
            let hint = gtk::Label::builder().label("Bookmarks you add (Ctrl+D) show up here").css_classes(["dim-label"]).margin_start(8).build();
            self.bookmarks_bar.append(&hint);
        }
        for b in marks {
            let Some(id) = b["id"].as_i64() else { continue };
            let url = b["url"].as_str().unwrap_or("").to_string();
            let name = b["name"].as_str().filter(|n| !n.trim().is_empty()).unwrap_or(&url).trim().to_string();
            let item = self.bookmark_widget(id, &name, &url, false, None);
            self.bookmarks_bar.append(&item);
            self.bookmark_reorderable(&item, id);
            self.bookmark_items.borrow_mut().push((item.upcast(), id, name, url));
        }
    }

    /// One bookmark, on the bar (`vertical` false) or in the » menu. A plain
    /// box with its own gestures rather than a GtkButton, whose click
    /// handling can keep hold of a press that started a page load and then
    /// refuse drags.
    fn bookmark_widget(self: &Rc<Self>, id: i64, name: &str, url: &str, vertical: bool, popover: Option<&gtk::Popover>) -> gtk::Box {
        let chars = name.chars().count().min(if vertical { 50 } else { 22 }) as i32;
        // Never narrower than the name (up to a limit), so it can't be
        // squeezed down to "…".
        let label = gtk::Label::builder()
            .label(name)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .width_chars(chars)
            .max_width_chars(chars)
            .xalign(0.0)
            .build();
        let item = gtk::Box::builder().css_classes(["wisp-bookmark"]).tooltip_text(format!("{name}\n{url}")).build();
        item.append(&label);

        let click = gtk::GestureClick::builder().button(0).build();
        // Weak: the item (in the popover) holds this handler.
        let (w, u, p) = (Rc::downgrade(self), url.to_string(), popover.map(|p| p.downgrade()));
        click.connect_released(move |g, _, _, _| {
            let Some(win) = w.upgrade() else { return };
            match g.current_button() {
                1 => {
                    if let Some(p) = p.as_ref().and_then(|p| p.upgrade()) {
                        p.popdown();
                    }
                    if let Some(tab) = win.current_tab() {
                        win.navigate(&tab, &u);
                        win.view_of(&tab).grab_focus();
                    }
                }
                2 => {
                    win.new_tab(Some(&u), None, false);
                }
                _ => {}
            }
        });
        item.add_controller(click);

        item.set_widget_name(&format!("bookmark:{id}"));

        let menu = gtk::GestureClick::builder().button(3).build();
        let (w, it, url) = (Rc::downgrade(self), item.downgrade(), url.to_string());
        menu.connect_pressed(move |_, _, _, _| {
            if let (Some(win), Some(it)) = (w.upgrade(), it.upgrade()) {
                win.bookmark_menu(&it, id, &url);
            }
        });
        item.add_controller(menu);
        item
    }

    /// Bookmarks can be dragged along the bar, within the » menu and between
    /// the two; holding one over » opens the menu.
    fn bookmark_reorderable(self: &Rc<Self>, item: &gtk::Box, id: i64) {
        let w = Rc::downgrade(self);
        let zones = move |p: &gtk::graphene::Point| {
            let Some(win) = w.upgrade() else { return Vec::new() };
            let mut zones = vec![DropZone {
                container: win.bookmarks_bar.clone().upcast(),
                vertical: false,
                area: Some(win.bookmarks_scroll.clone().upcast()),
            }];
            let overflow = &win.bookmarks_overflow;
            let Some(popover) = overflow.popover() else { return zones };
            let over_button = overflow.can_target()
                && from_window(overflow.upcast_ref(), p).is_some_and(|q| overflow.contains(q.x() as f64, q.y() as f64));
            if over_button && !popover.is_visible() {
                // Opened without autohide: that would grab the pointer
                // away from the drag.
                popover.set_autohide(false);
                popover.popup();
                let p = popover.clone();
                win.shared.after_drag(move || {
                    p.popdown();
                    p.set_autohide(true);
                });
            }
            let list = popover.child().and_downcast::<gtk::ScrolledWindow>();
            let inner = list.as_ref().and_then(|l| l.child()).and_downcast::<gtk::Viewport>().and_then(|v| v.child());
            if let (Some(list), Some(inner)) = (list, inner) {
                zones.push(DropZone { container: inner, vertical: true, area: Some(list.upcast()) });
            }
            zones
        };
        let w = Rc::downgrade(self);
        self.shared.reorderable_zones(item, item, zones, move |target, after| {
            let target = target.widget_name().strip_prefix("bookmark:").and_then(|t| t.parse::<i64>().ok());
            if let (Some(win), Some(target)) = (w.upgrade(), target) {
                win.move_bookmark(id, target, after);
            }
        });
    }

    fn move_bookmark(self: &Rc<Self>, id: i64, target: i64, after: bool) {
        let (sync, w) = (self.shared.sync.clone(), Rc::downgrade(self));
        self.shared.after_drag(move || {
            if let Some(p) = w.upgrade().and_then(|win| win.bookmarks_overflow.popover()) {
                p.popdown();
            }
            glib::spawn_future_local(async move {
                if let Err(e) = sync.move_entry(id, target, after, &["b_".to_string()]).await {
                    eprintln!("wisp: moving bookmark: {e}");
                }
            });
        });
    }

    fn bookmark_menu(self: &Rc<Self>, anchor: &gtk::Box, id: i64, url: &str) {
        let popover = gtk::Popover::new();
        popover.set_parent(anchor);
        let items = gtk::Box::new(gtk::Orientation::Vertical, 2);
        let open = gtk::Button::builder().label("Open in new tab").css_classes(["flat"]).build();
        let first = gtk::Button::builder().label("Move to the start").css_classes(["flat"]).build();
        let manage = gtk::Button::builder().label("Manage bookmarks…").css_classes(["flat"]).build();
        let delete = gtk::Button::builder().label("Delete").css_classes(["flat"]).build();
        for item in [&open, &first, &manage, &delete] {
            item.child().and_then(|c| c.downcast::<gtk::Label>().ok()).inspect(|l| l.set_xalign(0.0));
            items.append(item);
        }
        popover.set_child(Some(&items));
        let (w, u, p) = (Rc::downgrade(self), url.to_string(), popover.clone());
        open.connect_clicked(move |_| {
            p.popdown();
            if let Some(win) = w.upgrade() {
                win.new_tab(Some(&u), None, false);
            }
        });
        let (w, p) = (Rc::downgrade(self), popover.clone());
        first.connect_clicked(move |_| {
            p.popdown();
            let Some(win) = w.upgrade() else { return };
            let front = win.bookmark_items.borrow().first().map(|(_, first, _, _)| *first);
            if let Some(front) = front.filter(|f| *f != id) {
                win.move_bookmark(id, front, false);
            }
        });
        let (w, p) = (Rc::downgrade(self), popover.clone());
        manage.connect_clicked(move |_| {
            p.popdown();
            if let Some(win) = w.upgrade() {
                win.run_plugin_action("bookmarks", "list");
            }
        });
        let (sync, p) = (self.shared.sync.clone(), popover.clone());
        delete.connect_clicked(move |_| {
            p.popdown();
            let sync = sync.clone();
            glib::spawn_future_local(async move {
                if let Err(e) = sync.remove(id, &["b_".to_string()]).await {
                    eprintln!("wisp: deleting bookmark: {e}");
                }
            });
        });
        // Unparent once closed, so rebuilding the bar can't leak it.
        popover.connect_closed(|p| {
            let p = p.clone();
            glib::idle_add_local_once(move || p.unparent());
        });
        popover.popup();
    }

    /// The » menu: bookmarks that are scrolled out of view on the bar.
    fn hidden_bookmarks_list(self: &Rc<Self>, popover: &gtk::Popover) -> gtk::Widget {
        let list = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let adj = self.bookmarks_scroll.hadjustment();
        let (left, right) = (adj.value(), adj.value() + adj.page_size());
        let items = self.bookmark_items.borrow().clone();
        for (widget, id, name, url) in items {
            let Some(b) = widget.compute_bounds(&self.bookmarks_bar) else { continue };
            if (b.x() as f64) >= left - 1.0 && (b.x() + b.width()) as f64 <= right + 1.0 {
                continue;
            }
            let item = self.bookmark_widget(id, &name, &url, true, Some(popover));
            list.append(&item);
            self.bookmark_reorderable(&item, id);
        }
        gtk::ScrolledWindow::builder()
            .child(&list)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .propagate_natural_width(true)
            .max_content_height(500)
            .build()
            .upcast()
    }

    fn refresh_downloads(self: &Rc<Self>) {
        let list = &self.shared.downloads;
        self.downloads_button.set_visible(!list.is_empty());
        self.downloads_icon.queue_draw();
        let active = list.active();
        self.downloads_button.set_tooltip_text(Some(&match active {
            0 => "Downloads".to_string(),
            n => format!("Downloads ({n} in progress)"),
        }));
        if self.downloads_popover.is_visible() || self.downloads_popover.child().is_none() {
            let w = Rc::downgrade(self);
            let open: Rc<dyn Fn(&std::path::Path)> = Rc::new(move |p| {
                if let Some(win) = w.upgrade() {
                    win.downloads_popover.popdown();
                    win.open_path(p);
                }
            });
            self.downloads_popover.set_child(Some(&list.build_list(open)));
        }
    }

    /// Open a file or folder outside Wisp (see launch.rs). Failing that,
    /// files WebKit can show open in a tab; anything else shows its path.
    fn open_path(self: &Rc<Self>, path: &std::path::Path) {
        // A Windows program or a Java one runs as a program here (through
        // Wine or Java, if they're installed): asked about first.
        if path.is_file() && crate::launch::runs_as_program(path) {
            let dialog = gtk::AlertDialog::builder()
                .message("Run this program?")
                .detail(format!(
                    "{} is a program. Opening it runs it, through Wine or Java if they're installed, with access to your files. Only run it if you trust where it came from.",
                    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
                ))
                .buttons(["Cancel", "Run"])
                .cancel_button(0)
                .default_button(0)
                .build();
            let (w, path) = (Rc::downgrade(self), path.to_path_buf());
            dialog.choose(Some(&self.window), None::<&gio::Cancellable>, move |res| {
                if res == Ok(1)
                    && let Some(win) = w.upgrade()
                    && !crate::launch::open(&path)
                {
                    win.open_path_failed(&path);
                }
            });
            return;
        }
        if crate::launch::open(path) {
            return;
        }
        self.open_path_failed(path);
    }

    /// Nothing outside Wisp could open `path`.
    fn open_path_failed(self: &Rc<Self>, path: &std::path::Path) {
        let file = gio::File::for_path(path);
        let (mime, _) = gio::content_type_guess(Some(path), None);
        let viewable = path.is_file()
            && (crate::launch::is_text(&mime) || mime.starts_with("image/") || mime.starts_with("video/") || mime.starts_with("audio/") || mime == "application/pdf");
        if viewable {
            self.new_tab(Some(&file.uri()), None, true);
            return;
        }
        let (message, detail) = if path.is_dir() {
            (
                "No file manager found".to_string(),
                format!("{}\n\nWisp looked for a folder handler, the FileManager1 service and common file managers.", path.display()),
            )
        } else {
            ("No app is set up to open this file".to_string(), path.display().to_string())
        };
        let dialog = gtk::AlertDialog::builder()
            .message(message)
            .detail(detail)
            .buttons(["Copy path", "Close"])
            .default_button(0)
            .cancel_button(1)
            .build();
        let (shown, window) = (path.to_string_lossy().into_owned(), self.window.clone());
        dialog.choose(Some(&self.window), None::<&gio::Cancellable>, move |res| {
            if res == Ok(0) {
                window.clipboard().set_text(&shown);
            }
        });
    }

    /// ☰ > Settings…: see settings.rs. What can change while Wisp runs does
    /// at once, as from the ☰ menu; the rest says it needs a restart.
    fn show_settings(self: &Rc<Self>) {
        let shared = Rc::downgrade(&self.shared);
        let cfg = self.shared.config.borrow().clone();
        crate::settings::show(&self.window, cfg, move |put| {
            let Some(shared) = shared.upgrade() else { return Ok(()) };
            let old = shared.config.borrow().clone();
            let mut new = old.clone();
            put(&mut new)?;
            new.save();
            *shared.config.borrow_mut() = new.clone();
            shared.settings_changed(&old, &new);
            Ok(())
        });
    }

    /// Copy a plugin folder (one with a plugin.json) into the plugin folder,
    /// once you've seen what it declares and said yes; it's allowed as it
    /// declares that.
    fn install_plugin(self: &Rc<Self>) {
        let dialog = gtk::FileDialog::builder().title("Choose a plugin folder").modal(true).build();
        let w = Rc::downgrade(self);
        dialog.select_folder(Some(&self.window), None::<&gio::Cancellable>, move |res| {
            let (Some(win), Some(src)) = (w.upgrade(), res.ok().and_then(|f| f.path())) else { return };
            let read = (|| -> Result<plugins::Manifest, String> {
                let manifest = std::fs::read_to_string(src.join("plugin.json"))
                    .map_err(|_| "That folder has no plugin.json, so it isn't a Wisp plugin.".to_string())?;
                let manifest: plugins::Manifest =
                    serde_json::from_str(&manifest).map_err(|e| format!("Its plugin.json is not valid: {e}"))?;
                if manifest.id.is_empty() || manifest.id.contains(['/', '\\', '.']) {
                    return Err("Its plugin.json has no usable \"id\".".into());
                }
                Ok(manifest)
            })();
            let manifest = match read {
                Ok(m) => m,
                Err(e) => {
                    gtk::AlertDialog::builder().message("Couldn't install the plugin").detail(e).build().show(Some(&win.window));
                    return;
                }
            };
            let declared: Vec<String> = manifest.declaration().iter().map(|l| format!("• {l}")).collect();
            let ask = gtk::AlertDialog::builder()
                .message(format!("Install {}?", manifest.name))
                .detail(format!(
                    "It says it will:\n{}\n\nNobody has checked this plugin. Install it only if you trust where it came from.",
                    declared.join("\n")
                ))
                .buttons(["Cancel", "Install"])
                .cancel_button(0)
                .default_button(0)
                .build();
            let w = Rc::downgrade(&win);
            ask.choose(Some(&win.window), None::<&gio::Cancellable>, move |choice| {
                let Some(win) = w.upgrade() else { return };
                if choice != Ok(1) {
                    return;
                }
                let id = manifest.id.clone();
                let result = (|| -> Result<Option<String>, String> {
                    let dest = plugins::user_plugin_dir().join(&id);
                    if dest.exists() {
                        std::fs::remove_dir_all(&dest).map_err(|e| e.to_string())?;
                    }
                    copy_dir(&src, &dest).map_err(|e| e.to_string())?;
                    {
                        let mut cfg = win.shared.config.borrow_mut();
                        cfg.approved_plugins.insert(id.clone(), manifest.declaration_key());
                        cfg.save();
                    }
                    // A built-in plugin keeps its id: this one won't be used.
                    let builtin = win.shared.plugins.plugins.iter().find(|p| p.built_in && plugins::same_id(&p.manifest.id, &id)).cloned();
                    Ok(builtin.map(|p| p.manifest.name.clone()))
                })();
                let name = &manifest.name;
                let restart = "Restart Wisp (Ctrl+Q, then start it again) to load it.";
                let (message, detail) = match result {
                    Ok(None) => (format!("Installed {name}"), restart.to_string()),
                    Ok(Some(builtin)) => (
                        format!("Installed {name}"),
                        format!("It has the same id as the built-in {builtin} plugin, so it won't be used. Give it an id of its own in its plugin.json."),
                    ),
                    Err(e) => ("Couldn't install the plugin".to_string(), e),
                };
                gtk::AlertDialog::builder().message(message).detail(detail).build().show(Some(&win.window));
            });
        });
    }

    /// Opening Wisp while it runs only adds a window to the running process,
    /// so after a rebuild the old version keeps going. Say so.
    /// At the start, if asked to: a newer Wisp is shown, nothing else is.
    pub fn check_updates_quietly(self: &Rc<Self>) {
        let w = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            if let Ok(update::Found::Newer { commit }) = update::check().await
                && let Some(win) = w.upgrade()
            {
                win.show_update_dialog(Some(commit));
            }
        });
    }

    /// ☰ > Check for updates…: is there a newer Wisp, what's new in it, and
    /// (FerroOS) installing it. `newer`: one already found.
    fn show_update_dialog(self: &Rc<Self>, newer: Option<String>) {
        let dialog = gtk::Window::builder()
            .transient_for(&self.window)
            .modal(true)
            .title("Wisp updates")
            .default_width(480)
            .resizable(false)
            .build();
        let this = update::own_commit().map(|c| update::short(&c).to_string()).unwrap_or_else(|| "unknown".into());
        let status = gtk::Label::builder().xalign(0.0).wrap(true).label("Looking for a newer Wisp…").build();
        let version = gtk::Label::builder().xalign(0.0).css_classes(["dim-label"]).label(format!("This Wisp: build {this}")).build();
        let notes = gtk::Label::builder().xalign(0.0).yalign(0.0).wrap(true).selectable(true).build();
        let notes_box = gtk::ScrolledWindow::builder().child(&notes).min_content_height(180).visible(false).build();
        let auto = gtk::CheckButton::with_label("Look for updates when Wisp starts");
        auto.set_active(self.shared.config.borrow().check_updates_at_start);
        let s = Rc::downgrade(&self.shared);
        auto.connect_toggled(move |b| {
            if let Some(shared) = s.upgrade() {
                shared.config.borrow_mut().check_updates_at_start = b.is_active();
                shared.config.borrow().save();
            }
        });
        let action = gtk::Button::builder().css_classes(["suggested-action"]).visible(false).build();
        let close = gtk::Button::with_label("Close");
        let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        buttons.set_halign(gtk::Align::End);
        buttons.append(&close);
        buttons.append(&action);
        let vbox = gtk::Box::new(gtk::Orientation::Vertical, 8);
        vbox.set_margin_top(8);
        vbox.set_margin_bottom(8);
        vbox.set_margin_start(12);
        vbox.set_margin_end(12);
        for w in [status.upcast_ref::<gtk::Widget>(), version.upcast_ref(), notes_box.upcast_ref(), auto.upcast_ref(), buttons.upcast_ref()] {
            vbox.append(w);
        }
        dialog.set_child(Some(&vbox));
        let d = dialog.downgrade();
        close.connect_clicked(move |_| {
            if let Some(d) = d.upgrade() {
                d.close();
            }
        });

        // What the button does: install, restart, or open the releases page.
        #[derive(Clone, Copy, PartialEq)]
        enum Next {
            Install,
            Restart,
            Releases,
        }
        let next = Rc::new(Cell::new(Next::Install));
        let found = {
            let (status, action, next, notes, notes_box) = (status.clone(), action.clone(), next.clone(), notes.clone(), notes_box.clone());
            move |commit: String| {
                let short = update::short(&commit).to_string();
                if update::can_install() {
                    status.set_text(&format!("A newer Wisp is out (build {short})."));
                    action.set_label("Update");
                    next.set(Next::Install);
                } else {
                    status.set_text(&format!("A newer Wisp is out (build {short}). It can't be installed from here: get it from Wisp's releases page."));
                    action.set_label("Open releases page");
                    next.set(Next::Releases);
                }
                action.set_visible(true);
                let (notes, notes_box) = (notes.clone(), notes_box.clone());
                glib::spawn_future_local(async move {
                    if let Some(text) = update::notes().await {
                        notes.set_text(&format!("What's new:\n\n{text}"));
                        notes_box.set_visible(true);
                    }
                });
            }
        };
        match newer {
            Some(commit) => found(commit),
            None => {
                let status = status.clone();
                glib::spawn_future_local(async move {
                    match update::check().await {
                        Ok(update::Found::Newer { commit }) => found(commit),
                        Ok(update::Found::Newest(c)) => status.set_text(&format!("This is the newest Wisp (build {}).", update::short(&c))),
                        Err(e) => status.set_text(&format!("Couldn't look for updates: {e}.")),
                    }
                });
            }
        }

        let w = Rc::downgrade(self);
        let d = dialog.downgrade();
        action.connect_clicked(move |b| {
            let Some(win) = w.upgrade() else { return };
            match next.get() {
                Next::Releases => {
                    win.new_tab(Some(update::RELEASES_PAGE), None, true);
                    if let Some(d) = d.upgrade() {
                        d.close();
                    }
                }
                Next::Restart => {
                    win.shared.save_session_now();
                    update::restart_after_quit();
                    win.shared.app.quit();
                }
                Next::Install => {
                    b.set_sensitive(false);
                    status.set_text("Installing… (it asks for the administrator password)");
                    let (b, status, next) = (b.clone(), status.clone(), next.clone());
                    glib::spawn_future_local(async move {
                        match update::install().await {
                            Ok(_) => {
                                status.set_text("The newer Wisp is installed. Restart Wisp to use it: your tabs come back if Reopen tabs on start is on.");
                                b.set_label("Restart Wisp");
                                next.set(Next::Restart);
                            }
                            Err(e) => status.set_text(&format!("Not installed: {e}.")),
                        }
                        b.set_sensitive(true);
                    });
                }
            }
        });
        dialog.present();
    }

    pub fn warn_if_outdated(&self) {
        let replaced = std::env::current_exe().is_ok_and(|p| p.to_string_lossy().ends_with(" (deleted)"));
        if replaced {
            gtk::AlertDialog::builder()
                .message("A newer Wisp is installed")
                .detail("This window belongs to the Wisp that was already running, which is the older version. Close every Wisp window, then start Wisp again to use the new one.")
                .build()
                .show(Some(&self.window));
        }
    }

    /// A timing run (perf.rs). Its commands go to the newest window.
    pub fn run_perf(self: &Rc<Self>, file: String) {
        let s = Rc::downgrade(&self.shared);
        let (a, b, c, d) = (s.clone(), s.clone(), s.clone(), s);
        crate::perf::run(
            file,
            // An open plugin pop-up, else the newest window's tab.
            move || {
                let s = a.upgrade()?;
                let popup = s.views.borrow().iter().filter_map(|v| v.upgrade()).find(|v| v.is_mapped() && v.uri().is_some_and(|u| u.contains("?tab=")));
                popup.or_else(|| s.windows.borrow().iter().rev().find_map(|w| w.current_view()))
            },
            move |url, new| {
                let Some(w) = b.upgrade().and_then(|s| s.last_window()) else { return };
                if new {
                    w.new_tab(Some(url), None, true);
                } else if let Some(tab) = w.current_tab() {
                    w.navigate(&tab, url);
                }
            },
            move || {
                if let Some(s) = c.upgrade() {
                    s.app.quit();
                }
            },
            move |cmd, arg| {
                let s = d.upgrade()?;
                match cmd {
                    "window" => {
                        BrowserWindow::new(&s, &[arg.to_string()]);
                        Some(arg.to_string())
                    }
                    "closewin" => {
                        let w = if arg == "first" { s.windows.borrow().first().cloned() } else { s.last_window() };
                        w?.window.close();
                        Some(format!("windows={}", s.windows.borrow().len()))
                    }
                    "closetab" => {
                        let w = s.last_window()?;
                        let tab = w.current_tab()?;
                        w.close_tab(&tab);
                        Some(format!("tabs={}", w.tabs.borrow().len()))
                    }
                    "popup" => {
                        let (plugin, action) = arg.split_once('/')?;
                        s.last_window()?.run_plugin_action(plugin, action);
                        Some(arg.to_string())
                    }
                    // vault PASSWORD: set up a test vault with it, or unlock it.
                    "vault" => {
                        let (pw, v) = (arg.to_string(), crate::vault::get());
                        glib::spawn_future_local(async move {
                            let r = if v.exists() { v.unlock(&pw).await } else { v.create(Some(pw)).await };
                            println!("perf: vault {r:?}");
                        });
                        Some("started".into())
                    }
                    // sync URL: set up a sync account on that (test) service.
                    "sync" => {
                        let (url, sync) = (arg.to_string(), s.sync.clone());
                        glib::spawn_future_local(async move {
                            let r = sync.create_account(&url).await.map(|_| ());
                            println!("perf: sync {r:?}");
                        });
                        Some("started".into())
                    }
                    // replace: move the test sync to a new ID and password.
                    "replace" => {
                        let sync = s.sync.clone();
                        glib::spawn_future_local(async move {
                            let r = sync.replace_account().await.map(|(a, w)| (a.id, w));
                            println!("perf: replace {r:?}");
                        });
                        Some("started".into())
                    }
                    // bookmarks N: add N test bookmarks.
                    "bookmarks" => {
                        let (n, sync) = (arg.parse::<u32>().unwrap_or(10), s.sync.clone());
                        glib::spawn_future_local(async move {
                            for i in 0..n {
                                let entry = serde_json::json!({ "title": format!("b_Test bookmark {i}"), "url": format!("https://example.com/{i}") });
                                if let Err(e) = sync.add(entry).await {
                                    println!("perf: bookmarks {e}");
                                    return;
                                }
                            }
                            println!("perf: bookmarks added {n}");
                        });
                        Some("started".into())
                    }
                    "bar" => {
                        let w = s.last_window()?;
                        let (mut n, mut c) = (0, w.bookmarks_bar.first_child());
                        while let Some(ch) = c {
                            n += 1;
                            c = ch.next_sibling();
                        }
                        Some(format!("items={n}"))
                    }
                    // tabs: the tabs, the current one marked; closebutton N: where
                    // tab N's close button is in the window (x y).
                    "tabs" => {
                        let w = s.last_window()?;
                        let current = w.current_tab();
                        let list: Vec<String> = w.tabs.borrow().iter().map(|t| {
                            let mark = if current.as_ref().is_some_and(|c| Rc::ptr_eq(c, t)) { "*" } else { "" };
                            format!("{mark}{}", t.uri.borrow())
                        }).collect();
                        Some(list.join(" "))
                    }
                    "closebutton" => {
                        let w = s.last_window()?;
                        let tab = w.tabs.borrow().get(arg.parse::<usize>().ok()?)?.clone();
                        let button = tab.header.last_child()?;
                        let b = button.compute_bounds(&w.window)?;
                        Some(format!("{} {}", (b.x() + b.width() / 2.0) as i32, (b.y() + b.height() / 2.0) as i32))
                    }
                    "rss" => std::fs::read_to_string("/proc/self/status").ok()?.lines().find(|l| l.starts_with("VmRSS")).map(str::to_string),
                    "views" => {
                        let views: Vec<WebView> = s.views.borrow().iter().filter_map(|v| v.upgrade()).collect();
                        let playing = views.iter().filter(|v| v.is_playing_audio()).count();
                        let uris: Vec<String> = views.iter().map(|v| v.uri().map(|u| u.to_string()).unwrap_or_default()).collect();
                        Some(format!("alive={} playing={playing} windows={} uris={uris:?}", views.len(), s.windows.borrow().len()))
                    }
                    _ => None,
                }
            },
        );
    }

    pub fn screenshot_and_quit(self: &Rc<Self>, path: String, delay: Duration) {
        let w = Rc::downgrade(self);
        glib::timeout_add_local_once(delay, move || {
            let Some(win) = w.upgrade() else { return };
            if let Some(title) = win.current_view().and_then(|v| v.title()) {
                println!("wisp: screenshot of page \"{title}\"");
            }
            let paintable = gtk::WidgetPaintable::new(Some(&win.window));
            let snapshot = gtk::Snapshot::new();
            paintable.snapshot(&snapshot, win.window.width() as f64, win.window.height() as f64);
            match (snapshot.to_node(), win.window.renderer()) {
                (Some(node), Some(renderer)) => {
                    if let Err(e) = renderer.render_texture(&node, None).save_to_png(&path) {
                        eprintln!("wisp: screenshot: {e}");
                    }
                }
                _ => eprintln!("wisp: screenshot: nothing to render"),
            }
            win.shared.app.quit();
        });
    }

    // ---- helpers ----

    fn current_index(&self) -> Option<u32> {
        self.notebook.current_page()
    }

    fn tab_for_page(&self, page: &gtk::Widget) -> Option<Rc<Tab>> {
        self.tabs.borrow().iter().find(|t| t.page.upcast_ref::<gtk::Widget>() == page).cloned()
    }

    fn current_tab(&self) -> Option<Rc<Tab>> {
        let page = self.notebook.nth_page(self.current_index())?;
        self.tab_for_page(&page)
    }

    fn current_view(&self) -> Option<WebView> {
        self.current_tab().and_then(|t| t.view.borrow().clone())
    }

    fn is_current(&self, tab: &Rc<Tab>) -> bool {
        self.current_tab().is_some_and(|c| Rc::ptr_eq(&c, tab))
    }

    /// Whether the address bar shows the page's address as it is (nothing
    /// typed in it since).
    fn bar_unedited(&self) -> bool {
        let shown = self.current_tab().map(|t| t.uri.borrow().clone()).unwrap_or_default();
        let shown = if shown == "wisp:start" { String::new() } else { shown };
        self.entry.text() == shown
    }

    /// Text dropped on the address bar or the tab bar: a new tab with it opened (a link)
    /// or searched for. Text that could be a password or a key isn't sent
    /// anywhere until Enter is pressed: it's put in the bar instead.
    fn open_dropped(self: &Rc<Self>, text: &str) -> bool {
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        if text.is_empty() {
            return false;
        }
        if wisp_core::address::paste_can_go(&text) {
            let uri = self.shared.resolve_input(&text);
            self.new_tab(Some(&uri), None, true);
        } else {
            self.entry.set_text(&text);
            self.entry.grab_focus();
            self.entry.set_position(-1);
        }
        true
    }

    /// The address bar's right-click menu, Wisp's own so Paste and Go can
    /// be right under Paste (GTK's puts anything extra at the bottom).
    fn install_bar_menu(self: &Rc<Self>) {
        let Some(text) = self.entry.delegate().and_downcast::<gtk::Text>() else { return };
        let group = gio::SimpleActionGroup::new();
        for (name, signal) in [("cut", "cut-clipboard"), ("copy", "copy-clipboard"), ("paste", "paste-clipboard")] {
            let action = gio::SimpleAction::new(name, None);
            let t = text.clone();
            action.connect_activate(move |_, _| t.emit_by_name::<()>(signal, &[]));
            group.add_action(&action);
        }
        let delete = gio::SimpleAction::new("delete", None);
        let e = self.entry.clone();
        delete.connect_activate(move |_, _| e.delete_selection());
        group.add_action(&delete);
        let all = gio::SimpleAction::new("select-all", None);
        let e = self.entry.clone();
        all.connect_activate(move |_, _| e.select_region(0, -1));
        group.add_action(&all);
        self.entry.insert_action_group("bar", Some(&group));

        let menu = gio::Menu::new();
        let edit = gio::Menu::new();
        edit.append(Some("Cut"), Some("bar.cut"));
        edit.append(Some("Copy"), Some("bar.copy"));
        edit.append(Some("Paste"), Some("bar.paste"));
        // As in Firefox and Chrome: what's copied is opened (or searched
        // for) at once, unless it could be a password.
        edit.append(Some("Paste and Go"), Some("win.paste-and-go"));
        edit.append(Some("Delete"), Some("bar.delete"));
        menu.append_section(None, &edit);
        let select = gio::Menu::new();
        select.append(Some("Select All"), Some("bar.select-all"));
        menu.append_section(None, &select);

        let click = gtk::GestureClick::new();
        click.set_button(gtk::gdk::BUTTON_SECONDARY);
        click.set_propagation_phase(gtk::PropagationPhase::Capture);
        let e = self.entry.clone();
        click.connect_pressed(move |g, _, x, y| {
            g.set_state(gtk::EventSequenceState::Claimed);
            let selected = e.selection_bounds().is_some();
            for name in ["cut", "copy", "delete"] {
                if let Some(a) = group.lookup_action(name).and_downcast::<gio::SimpleAction>() {
                    a.set_enabled(selected);
                }
            }
            let popover = gtk::PopoverMenu::from_model(Some(&menu));
            popover.set_parent(&e);
            popover.set_has_arrow(false);
            popover.set_halign(gtk::Align::Start);
            popover.set_pointing_to(Some(&gtk::gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
            popover.connect_closed(|p| {
                let p = p.clone();
                glib::idle_add_local_once(move || p.unparent());
            });
            popover.popup();
        });
        self.entry.add_controller(click);
    }

    /// Update toolbar, URL bar and window title for the current tab.
    fn sync_chrome(&self, tab: &Rc<Tab>) {
        let uri = tab.uri.borrow().clone();
        let shown = if uri == "wisp:start" { String::new() } else { uri };
        if !self.entry.has_focus() || self.entry.text().is_empty() {
            self.entry.set_text(&shown);
        }
        let title = tab.title.borrow().clone();
        self.window.set_title(Some(if title.is_empty() { "Wisp" } else { &title }));
        let view = tab.view.borrow().clone();
        self.back.set_sensitive(view.as_ref().is_some_and(|v| v.can_go_back()));
        self.forward.set_sensitive(view.as_ref().is_some_and(|v| v.can_go_forward()));
        let progress = view.as_ref().map_or(0.0, |v| v.estimated_load_progress());
        self.entry.set_progress_fraction(if progress >= 1.0 { 0.0 } else { progress });
    }
}

/// A container whose children a drag can be dropped among. With `area`,
/// only while the pointer is over it (the visible part of a scrolled list).
#[derive(Clone)]
struct DropZone {
    container: gtk::Widget,
    vertical: bool,
    area: Option<gtk::Widget>,
}

/// Where a popover's own origin is, in the coordinates of the widget that
/// owns the surface it pops up from. Popovers are separate surfaces, which
/// `compute_point` doesn't see the offset of.
fn popover_offset(popover: &gtk::Popover) -> Option<(f32, f32)> {
    if !popover.is_mapped() {
        return None;
    }
    let popup = popover.surface()?.downcast::<gdk::Popup>().ok()?;
    let (tx, ty) = popover.surface_transform();
    let (px, py) = popover.parent()?.native()?.surface_transform();
    Some(((tx + popup.position_x() as f64 - px) as f32, (ty + popup.position_y() as f64 - py) as f32))
}

/// `p`, in `w`'s coordinates, in the coordinates of its window.
fn to_window(w: &gtk::Widget, p: &gtk::graphene::Point) -> Option<gtk::graphene::Point> {
    let native: gtk::Widget = w.native()?.upcast();
    let p = w.compute_point(&native, p)?;
    let Some(popover) = native.downcast_ref::<gtk::Popover>() else { return Some(p) };
    let (ox, oy) = popover_offset(popover)?;
    to_window(&popover.parent()?.native()?.upcast(), &gtk::graphene::Point::new(p.x() + ox, p.y() + oy))
}

/// The reverse of `to_window`.
fn from_window(w: &gtk::Widget, p: &gtk::graphene::Point) -> Option<gtk::graphene::Point> {
    let native: gtk::Widget = w.native()?.upcast();
    let p = match native.downcast_ref::<gtk::Popover>() {
        Some(popover) => {
            let (ox, oy) = popover_offset(popover)?;
            let q = from_window(&popover.parent()?.native()?.upcast(), p)?;
            gtk::graphene::Point::new(q.x() - ox, q.y() - oy)
        }
        None => *p,
    };
    native.compute_point(w, &p)
}

thread_local! {
    /// GTK's own dark style, for Wisp's window only (`dark_ui`).
    static DARK_UI: gtk::CssProvider = {
        let css = gtk::CssProvider::new();
        css.load_from_resource("/org/gtk/libgtk/theme/Default/Default-dark.css");
        css
    };
}

/// Wisp's window in GTK's dark style, or not. Only its own widgets: the
/// dark-theme setting isn't touched, so web pages aren't told to go dark
/// (sites' own dark themes and inverted pages clashed).
/// Put `child` where `menu`'s model has the custom item `id`: in the menu
/// itself or in one of its submenus, which with NESTED are popovers of
/// their own among its widgets.
fn add_menu_child(menu: &gtk::PopoverMenu, child: &impl IsA<gtk::Widget>, id: &str) -> bool {
    if menu.add_child(child, id) {
        return true;
    }
    let mut todo: Vec<gtk::Widget> = vec![menu.clone().upcast()];
    while let Some(w) = todo.pop() {
        let mut c = w.first_child();
        while let Some(child_w) = c {
            if let Some(sub) = child_w.downcast_ref::<gtk::PopoverMenu>()
                && sub != menu
                && sub.add_child(child, id)
            {
                return true;
            }
            c = child_w.next_sibling();
            todo.push(child_w);
        }
    }
    false
}

/// What's kept of browsing, as the ☰ menu says at its top.
fn mode_text(cfg: &Config) -> String {
    let kept: Vec<&str> = [(cfg.save_history, "history"), (cfg.restore_tabs, "tabs")]
        .into_iter()
        .filter_map(|(on, what)| on.then_some(what))
        .collect();
    match (cfg.persistent_profile, kept.is_empty()) {
        (true, _) => "Persistent profile: cookies and site data are kept".to_string(),
        (false, true) => "Private session: nothing from browsing is written to disk".to_string(),
        (false, false) => format!("Private session; {} kept, encrypted", kept.join(" and ")),
    }
}

fn apply_dark_ui(on: bool) {
    let Some(display) = gdk::Display::default() else { return };
    DARK_UI.with(|css| {
        gtk::style_context_remove_provider_for_display(&display, css);
        if on {
            gtk::style_context_add_provider_for_display(&display, css, gtk::STYLE_PROVIDER_PRIORITY_SETTINGS + 1);
        }
    });
}

fn install_css() {
    let Some(display) = gdk::Display::default() else { return };
    let css = gtk::CssProvider::new();
    css.load_from_string(
        "/* Tabs on a darker strip of their own, unlike the bookmarks under the
            address bar; the current one highlighted and underlined. */
         .wisp-tabs { padding: 4px 4px 0 4px; background: alpha(black, 0.14); box-shadow: inset 0 1px alpha(black, 0.15); }
         .wisp-tab { padding: 1px 2px 1px 10px; margin: 0 1px; border-radius: 7px 7px 0 0; }
         .wisp-tab:hover { background: alpha(currentColor, 0.08); }
         .wisp-tab.active { background: alpha(currentColor, 0.16); box-shadow: inset 0 -2px #3584e4; font-weight: 600; }
         .wisp-tab button { min-height: 22px; min-width: 22px; padding: 0; }
         .wisp-new-tab { min-height: 26px; min-width: 26px; padding: 0; }
         .wisp-downloads { padding: 4px; }
         .wisp-bookmarks { padding: 0 4px 3px 4px; }
         .wisp-bookmarks button { padding: 2px 8px; min-height: 24px; }
         .wisp-plugin-row { padding: 2px 0; }
         .wisp-badge { background: #3584e4; color: white; border-radius: 7px; font-size: 0.65em; font-weight: bold;
                       padding: 0 3px; min-width: 8px; margin: -5px -7px 0 0; }
         .wisp-plugin-row > label:first-child { padding: 0 2px; }
         .wisp-dragging { opacity: 0.45; }
         .wisp-drop-before { box-shadow: inset 2px 0 #3584e4; }
         .wisp-drop-after { box-shadow: inset -2px 0 #3584e4; }
         .wisp-drop-above { box-shadow: inset 0 2px #3584e4; }
         .wisp-drop-below { box-shadow: inset 0 -2px #3584e4; }
         .wisp-bookmark { padding: 4px 8px; border-radius: 5px; font-size: 0.95em; }
         .wisp-bookmark:hover { background: alpha(currentColor, 0.1); }
         .wisp-dl-row > button { padding: 6px 8px; border-radius: 6px; }
         .wisp-dl-name { font-weight: 500; }
         .wisp-dl-status { font-size: 0.85em; }
         .wisp-settings { padding: 6px 18px 18px 18px; }
         .wisp-settings > .heading { margin-top: 12px; }
         .wisp-settings-card { background: alpha(currentColor, 0.045); border: 1px solid alpha(currentColor, 0.12); border-radius: 10px; }
         .wisp-settings-card > * { padding: 9px 12px; }
         .wisp-settings-card > entry { margin: 0 12px 10px 12px; padding: 6px 8px; }
         .wisp-settings-card > checkbutton > check { margin-right: 10px; }
         .wisp-settings-card > * + *:not(entry) { border-top: 1px solid alpha(currentColor, 0.09); }
         .wisp-settings-about { font-size: 0.88em; }
         .wisp-downloads progressbar trough, .wisp-downloads progressbar progress { min-height: 3px; }",
    );
    gtk::style_context_add_provider_for_display(&display, &css, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
}

/// A toolbar-style button for a plugin action.
fn plugin_action_button(p: &plugins::Plugin, a: &plugins::Action, tooltip: &str) -> gtk::Button {
    let button = gtk::Button::builder().tooltip_text(tooltip).build();
    match &a.icon {
        // An SVG shipped with the plugin, drawn in the theme's text color.
        Some(icon) if icon.ends_with(".svg") => {
            match p.file(icon).and_then(|f| std::fs::read_to_string(f).ok()).and_then(|svg| icons::from_svg(&svg)) {
                Some(image) => button.set_child(Some(&image)),
                None => button.set_label(&a.label),
            }
        }
        Some(icon) => button.set_icon_name(icon),
        None => button.set_label(&a.label),
    }
    button.set_action_name(Some("win.plugin-action"));
    button.set_action_target_value(Some(&format!("{}/{}", p.manifest.id, a.id).to_variant()));
    button
}

/// A small count or dot over a toolbar button's corner.
fn add_badge(button: &gtk::Button, text: &str) {
    let Some(icon) = button.child() else { return };
    button.set_child(None::<&gtk::Widget>);
    let overlay = gtk::Overlay::builder().child(&icon).build();
    let badge = gtk::Label::builder().label(text).css_classes(["wisp-badge"]).halign(gtk::Align::End).valign(gtk::Align::Start).build();
    badge.set_can_target(false);
    overlay.add_overlay(&badge);
    button.set_child(Some(&overlay));
}

fn icon_button(icon: &str, tooltip: &str, action: &str) -> gtk::Button {
    gtk::Button::builder()
        .icon_name(icon)
        .tooltip_text(tooltip)
        .action_name(action)
        .build()
}

fn plugin_action_name(plugin: &str, action: &str) -> String {
    format!("win.plugin-action('{plugin}/{action}')")
}

/// "<Ctrl><Shift>o" -> "Ctrl+Shift+O"
fn shortcut_label(accel: &str) -> String {
    match gtk::accelerator_parse(accel) {
        Some((key, mods)) => gtk::accelerator_get_label(key, mods).to_string(),
        None => accel.to_string(),
    }
}

/// Approximate registrable domain ("news.bbc.co.uk" -> "bbc.co.uk").
/// A link for another app rather than something a tab can show.
use wisp_core::address::{is_app_link, site_of};

/// Whether a page at `from` may open or load the plugin page `target`:
/// only Wisp's own pages (none yet, blank, wisp:) and the same plugin's.
/// A closed tab's page, stopped now: its sound, video and scripts end, and
/// its memory goes, even while something (GTK, an input method) still holds
/// the view and keeps it from being freed with its window.
fn retire_view(view: &WebView) {
    view.set_is_muted(true);
    view.stop_loading();
    view.load_uri("about:blank");
}

fn may_open_plugin_page(from: Option<&str>, target: &str) -> bool {
    let plugin = |u: &str| {
        u.strip_prefix(plugins::PAGE_SCHEME)
            .and_then(|r| r.strip_prefix("://"))
            .map(|r| r.split(['/', '?', '#']).next().unwrap_or("").to_ascii_lowercase())
    };
    match from {
        None | Some("") | Some("about:blank") => true,
        Some(f) if f.starts_with("wisp:") => true,
        Some(f) => plugin(f).is_some() && plugin(f) == plugin(target),
    }
}

fn copy_dir(from: &std::path::Path, to: &std::path::Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

/// Video, audio or a streaming playlist, by type or file extension.
fn is_media(url: &str, mime: &str) -> bool {
    let mime = mime.to_ascii_lowercase();
    if mime.starts_with("video/") || mime.starts_with("audio/") || mime.contains("mpegurl") || mime.contains("dash+xml")
        || mime.starts_with("text/vtt") || mime.contains("subrip") {
        return true;
    }
    let path = url.split(['?', '#']).next().unwrap_or("").to_ascii_lowercase();
    [".m3u8", ".mpd", ".mp4", ".webm", ".mkv", ".mov", ".m4v", ".mp3", ".m4a", ".ogg", ".opus", ".flac", ".vtt", ".srt"]
        .iter()
        .any(|ext| path.ends_with(ext))
}

fn next_tab_id() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// The content filter stopped the load (WebKit's "The URL was blocked by
/// a content blocker"), which WebKit reports with no error code of its own.
/// How long a tab a page opened has to show a page before it's dropped.
const POPUP_WAIT_SECS: u64 = 15;

fn is_content_blocked(error: &glib::Error) -> bool {
    error.message().contains("content blocker")
}

fn is_cancellation(error: &glib::Error) -> bool {
    error.matches(webkit6::NetworkError::Cancelled)
        || error.matches(webkit6::PolicyError::FrameLoadInterruptedByPolicyChange)
}

/// Open a page's right-click menu beside the pointer, not under it.
///
/// On X11, GTK learns that the pointer is over a menu when it moves onto it.
/// A menu that opens right under the pointer is never told, and takes the
/// click on an item for one outside the menu: it closes and nothing happens.
/// WebKit's menu is a popover inside the view, there before its items are.
fn clear_menu_of_pointer(view: &WebView) {
    let mut child = view.first_child();
    while let Some(widget) = child {
        child = widget.next_sibling();
        if let Ok(menu) = widget.downcast::<gtk::PopoverMenu>() {
            menu.set_offset(MENU_CLEARANCE, MENU_CLEARANCE);
        }
    }
}

/// Enough to clear the shadow around the menu, which counts as part of it.
const MENU_CLEARANCE: i32 = 6;

/// A video's menu in plain words: "Loop" and "Fullscreen" for WebKit's
/// "Toggle Media Loop Playback" and "Switch Video to Fullscreen" (the same
/// actions under a shorter name), and nothing for showing the page's own
/// controls or the media statistics. Loop says when it's on (`looping`).
fn adjust_media_menu(menu: &webkit6::ContextMenu, looping: Option<bool>) {
    use webkit6::ContextMenuAction as A;
    for (pos, item) in menu.items().iter().enumerate().rev() {
        let label = match item.stock_action() {
            A::ToggleMediaLoop => loop_label(looping),
            A::EnterVideoFullscreen => "Fullscreen",
            A::ToggleMediaControls => {
                menu.remove(item);
                continue;
            }
            _ if item.title().is_some_and(|t| t.contains("Media Statistics")) => {
                menu.remove(item);
                continue;
            }
            _ => continue,
        };
        menu.remove(item);
        menu.insert(&webkit6::ContextMenuItem::from_stock_action_with_label(item.stock_action(), label), pos as i32);
    }
}

/// The Loop item's name: a red mark when the video is looping.
fn loop_label(looping: Option<bool>) -> &'static str {
    if looping == Some(true) {
        "\u{1F534} Loop (on)"
    } else {
        "Loop"
    }
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// Whether a `wisp-allow-http:<token>` link may use `offer`: it has the
/// failure page's token, came from a click, and the tab still shows that
/// page.
fn continue_over_http(offer: &HttpOffer, token: &str, clicked: bool, showing: Option<&str>) -> bool {
    clicked && !offer.token.is_empty() && token == offer.token && showing == Some(offer.shown_uri.as_str())
}

/// 128 random bits as hex: a token pages can't guess.
fn random_token() -> String {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).expect("no OS randomness");
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// What's wrong with a certificate, in words.
fn certificate_problems(errors: gio::TlsCertificateFlags) -> Vec<&'static str> {
    use gio::TlsCertificateFlags as F;
    let mut out: Vec<&str> = [
        (F::UNKNOWN_CA, "it isn't signed by anyone this computer trusts"),
        (F::BAD_IDENTITY, "it's for a different site"),
        (F::NOT_ACTIVATED, "it isn't valid yet (or this computer's clock is wrong)"),
        (F::EXPIRED, "it has expired (or this computer's clock is wrong)"),
        (F::REVOKED, "it has been revoked"),
        (F::INSECURE, "it uses insecure cryptography"),
    ]
    .into_iter()
    .filter(|(flag, _)| errors.contains(*flag))
    .map(|(_, text)| text)
    .collect();
    if out.is_empty() {
        out.push("it couldn't be checked");
    }
    out
}

fn certificate_failed_page(uri: &str, errors: gio::TlsCertificateFlags) -> String {
    let host = privacy::scheme_and_host(uri).map(|(_, h)| h.to_string()).unwrap_or_else(|| uri.to_string());
    let problems: String = certificate_problems(errors).iter().map(|p| format!("<li>{}</li>", html_escape(p))).collect();
    format!(
        r#"<!doctype html><title>Connection not secure</title>
<style>body{{font-family:sans-serif;max-width:40em;margin:4em auto;padding:0 1em;line-height:1.5}}</style>
<h2>Wisp stopped this connection</h2>
<p>The certificate offered for <code>{host}</code> doesn't check out:</p>
<ul>{problems}</ul>
<p>Someone may be intercepting the connection: on this network, at your internet provider, or a proxy
in between. It can also be a mistake on the site's side, but Wisp can't tell which, so the page wasn't
loaded and nothing was sent to it.</p>
<p>Try again later or on another network. Don't enter passwords or other details on this site until it
loads without this warning.</p>"#,
        host = html_escape(&host),
    )
}

fn https_failed_page(http_uri: &str, reason: &str, token: &str) -> String {
    let allow = format!("wisp-allow-http:{token}");
    format!(
        r#"<!doctype html><title>Secure connection failed</title>
<style>body{{font-family:sans-serif;max-width:40em;margin:4em auto;padding:0 1em;line-height:1.5}}
a.btn{{display:inline-block;margin-top:1em;padding:.5em 1em;border:1px solid #c33;border-radius:6px;color:#c33;text-decoration:none}}</style>
<h2>A secure connection couldn't be made</h2>
<p>Wisp tried <b>https://</b> for <code>{site}</code> but it failed: {reason}</p>
<p>The site may not offer secure connections, or something between you and it (this network, your
internet provider, a proxy) may be blocking or interfering with them. Wisp can't tell which.</p>
<p>Over plain HTTP, anyone on that path can see and change the page, including what you type.</p>
<a class="btn" href="{allow}">Continue over HTTP (insecure)</a>"#,
        site = html_escape(http_uri),
        reason = html_escape(reason),
        allow = html_escape(&allow),
    )
}

/// wisp:history: newest first, grouped by day, filtered as you type.
fn history_page(shared: &Shared) -> String {
    let token = &shared.history_token;
    let enabled = shared.config.borrow().save_history;
    let visits = shared.state.history();
    let date = |d: &glib::DateTime| d.format("%F").map(|s| s.to_string()).unwrap_or_default();
    let now = glib::DateTime::now_local().ok();
    let today = now.as_ref().map(date);
    let yesterday = now.as_ref().and_then(|n| n.add_days(-1).ok()).as_ref().map(date);
    let rows = wisp_core::list::days(visits.iter().take(5000).map(|v| {
        let when = glib::DateTime::from_unix_local(v.last).ok();
        let written = |f: &str| when.as_ref().and_then(|d| d.format(f).ok()).map(|s| s.to_string()).unwrap_or_default();
        let on = when.as_ref().map(date);
        let day = if on.is_some() && on == today {
            "Today".to_string()
        } else if on.is_some() && on == yesterday {
            "Yesterday".to_string()
        } else {
            written("%A, %e %B %Y")
        };
        wisp_core::list::Row { url: &v.url, title: &v.title, day, time: written("%H:%M") }
    }));
    let note = match (enabled, visits.is_empty()) {
        (false, true) => "History is off. Turn on <b>Remember history</b> in the ☰ menu to keep it (encrypted on disk).",
        (false, false) => "History is off; these are from before.",
        (true, true) => "Nothing yet. Pages you visit will show up here.",
        (true, false) => "",
    };
    let note = if note.is_empty() { String::new() } else { format!("<p class=note>{note}</p>") };
    // Nothing kept: nothing to search or clear.
    let (search, clear) = if visits.is_empty() {
        (String::new(), String::new())
    } else {
        (
            "<input id=q type=search placeholder=\"Search history\" aria-label=\"Search history\" autofocus>".to_string(),
            format!("<a class=button href=\"wisp:history?clear={token}\" onclick=\"return confirm('Delete all history?')\">Clear history</a>"),
        )
    };
    let style = wisp_core::list::STYLE;
    format!(
        r#"<!doctype html><meta charset=utf-8><title>History</title><style>{style}</style>
<header><h1>History</h1>{clear}{search}</header>
{note}<p id=none class=note hidden>Nothing matches.</p>{rows}
<script>
const q = document.getElementById('q');
if (q) q.oninput = () => {{
  const s = q.value.trim().toLowerCase();
  let any = false;
  for (const day of document.querySelectorAll('section')) {{
    let shown = false;
    for (const row of day.querySelectorAll('li')) {{
      row.hidden = !!s && !row.querySelector('.what').textContent.toLowerCase().includes(s);
      if (!row.hidden) shown = true;
    }}
    day.hidden = !shown;
    any = any || shown;
  }}
  document.getElementById('none').hidden = any;
}};
</script>"#
    )
}

fn start_page(cfg: &Config) -> String {
    let search = serde_json::to_string(&cfg.search_url).unwrap_or_default();
    let mode = if cfg.persistent_profile { "Persistent profile" } else { "Private session &middot; nothing is saved" };
    format!(
        r#"<!doctype html><meta charset="utf-8"><title>New Tab</title>
<style>
:root{{color-scheme:light dark}}
body{{font-family:system-ui,sans-serif;display:grid;place-items:center;height:90vh;margin:0}}
main{{text-align:center;width:min(36em,90vw)}}
h1{{font-weight:300;font-size:3em;margin:0 0 .4em;letter-spacing:.1em}}
input{{width:100%;box-sizing:border-box;font-size:1.1em;padding:.7em 1em;border-radius:999px;border:1px solid #8888}}
p{{opacity:.6;font-size:.9em}}
</style>
<main><h1>wisp</h1>
<form id="f"><input id="q" autofocus placeholder="Search privately" autocomplete="off"></form>
<p>{mode}</p></main>
<script>
document.getElementById('f').onsubmit = e => {{
  e.preventDefault();
  const q = document.getElementById('q').value.trim();
  if (q) location.href = {search}.replace('%s', encodeURIComponent(q));
}};
</script>"#
    )
}

/// An address as a tab shows it before its page has a title: without
/// "https://" and "www.", so tabs opened from one site tell apart.
fn short_address(uri: &str) -> &str {
    let rest = uri.split_once("://").map_or(uri, |(_, r)| r);
    rest.strip_prefix("www.").unwrap_or(rest)
}

#[cfg(test)]
mod tests {

    #[test]
    fn short_addresses() {
        assert_eq!(short_address("https://www.youtube.com/watch?v=x"), "youtube.com/watch?v=x");
        assert_eq!(short_address("http://127.0.0.1:8765/a.html"), "127.0.0.1:8765/a.html");
        assert_eq!(short_address("wisp:start"), "wisp:start");
    }
    use super::*;

    #[test]
    fn loop_says_when_its_on() {
        assert!(loop_label(Some(true)).contains("(on)"));
        assert_eq!(loop_label(Some(false)), "Loop");
        assert_eq!(loop_label(None), "Loop");
    }

    #[test]
    fn continue_over_http_needs_the_failure_pages_token() {
        let offer = HttpOffer { token: random_token(), http_uri: "http://a.com/".into(), shown_uri: "https://a.com/".into() };
        let shown = Some("https://a.com/");
        assert!(continue_over_http(&offer, &offer.token, true, shown));
        // A page that opens the link itself: no token, or the address in its place.
        assert!(!continue_over_http(&offer, "", true, shown));
        assert!(!continue_over_http(&offer, "http%3A%2F%2Fa.com%2F", true, shown));
        // Not a click, or the tab has moved on from the failure page.
        assert!(!continue_over_http(&offer, &offer.token, false, shown));
        assert!(!continue_over_http(&offer, &offer.token, true, Some("https://evil.example/")));
        assert!(!continue_over_http(&offer, &offer.token, true, None));
        let empty = HttpOffer { token: String::new(), ..offer };
        assert!(!continue_over_http(&empty, "", true, shown));
    }

    #[test]
    fn tokens_are_long_and_differ() {
        let (a, b) = (random_token(), random_token());
        assert_eq!(a.len(), 32);
        assert_ne!(a, b);
    }

    #[test]
    fn onion_names_go_only_to_tor() {
        for p in ["socks://127.0.0.1:9050", "socks5://127.0.0.1:9050", "SOCKS5H://h:1", "socks4a://h:1"] {
            assert!(onion_capable(p), "{p}");
        }
        for p in ["direct://", "http://127.0.0.1:7890", "https://proxy:443", "socks4://h:1", ""] {
            assert!(!onion_capable(p), "{p}");
        }
        for h in ["abc.onion", "x.ABC.onion", "abc.onion.", "onion"] {
            assert!(is_onion(h), "{h}");
        }
        for h in ["onion.com", "abconion", "a.onion.com"] {
            assert!(!is_onion(h), "{h}");
        }
    }

    #[test]
    fn certificate_failures_offer_no_way_around() {
        let page = certificate_failed_page("https://bank.example/login", gio::TlsCertificateFlags::UNKNOWN_CA);
        assert!(page.contains("bank.example") && page.contains("intercepting"));
        assert!(!page.contains("wisp-allow-http") && !page.contains("HTTP"));
        assert_eq!(certificate_problems(gio::TlsCertificateFlags::empty()), ["it couldn't be checked"]);
    }

    #[test]
    fn web_pages_cant_open_plugin_pages() {
        let page = "wisp-plugin://vidgrab/popup/popup.css";
        assert!(may_open_plugin_page(None, page));
        assert!(may_open_plugin_page(Some("wisp:start"), page));
        assert!(may_open_plugin_page(Some("wisp-plugin://vidgrab/popup/popup.html"), page));
        assert!(!may_open_plugin_page(Some("wisp-plugin://passwords/list.html"), page));
        assert!(!may_open_plugin_page(Some("https://example.com/"), page));
        assert!(!may_open_plugin_page(Some("wisp-plugin://vidgrab.evil/"), page));
    }
}
