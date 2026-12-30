//! The window: desktop Wisp's toolbar (back, forward, reload, the address
//! bar, downloads, ☰), its tab strip, and the pages under them.
//!
//! Everything here runs on Chromium's UI thread; what's shared with other
//! threads is behind a Mutex.

use crate::host::{self, core, flag};
use crate::pages::{encode, esc};
use cef::*;
use serde_json::{Value as Json, json};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::os::raw::c_int;
use std::rc::Rc;
use std::sync::{LazyLock, Mutex};
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

// Commands: the ☰ menu's, the buttons', the keyboard's.
pub const NEW_TAB: i32 = 1;
const CLOSE_TAB: i32 = 2;
const SELECT_TAB: i32 = 3;
const BACK: i32 = 4;
const FORWARD: i32 = 5;
const RELOAD: i32 = 6;
const FOCUS_ADDRESS: i32 = 7;
const NEXT_TAB: i32 = 8;
const PREVIOUS_TAB: i32 = 9;
const HISTORY: i32 = 10;
const DOWNLOADS: i32 = 11;
const PASSWORD: i32 = 12;
const CLEAR: i32 = 13;
const SETTINGS: i32 = 14;
const QUIT: i32 = 15;
const MODE: i32 = 16;
const SUB_PRIVACY: i32 = 17;
const OPT_FIRST: i32 = 20;
const SYNC: i32 = 18;
const SUB_PLUGINS: i32 = 19;
/// The bar offering to save a login.
const OFFER_SAVE: i32 = 60;
const OFFER_LATER: i32 = 61;
const OFFER_NEVER: i32 = 62;
/// Its text, which does nothing.
const NOTHING: i32 = 0;
/// The ☰ menu's and toolbar's plugin entries (see `PLUGIN_COMMANDS`).
const PLUGIN_FIRST: i32 = 1000;
/// Chromium's first id for an embedder's own context menu items.
const CONTEXT_FIRST: i32 = 26500;

/// The ☰ menu's switches: setting, label, what it is when unset.
const OPTIONS: &[(&str, &str, bool)] = &[
    ("save_history", "Remember history", false),
    ("restore_tabs", "Reopen tabs on start", false),
    ("https_only", "Only secure connections (HTTPS)", true),
    ("strip_tracking_params", "Remove tracking parameters", true),
    ("javascript", "JavaScript", true),
    ("no_jit", "Safer JavaScript (slower; after a restart)", false),
];
const OPT_TOR: i32 = OPT_FIRST + 50;

struct Tab {
    id: i32,
    view: BrowserView,
    button: LabelButton,
    close: LabelButton,
    browser: Option<Browser>,
    title: String,
    url: String,
    loading: bool,
    can_back: bool,
    can_forward: bool,
}

struct Ui {
    window: Window,
    address: Textfield,
    back: LabelButton,
    forward: LabelButton,
    reload: LabelButton,
    downloads: LabelButton,
    strip: Panel,
    plus: LabelButton,
    plugin_bar: Panel,
    offer: Panel,
    offer_text: LabelButton,
    offer_save: LabelButton,
    content: Panel,
    tabs: Vec<Tab>,
    current: i32,
    next_id: i32,
}

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
    static CONFIG: RefCell<Json> = const { RefCell::new(Json::Null) };
    static LIVE: Cell<usize> = const { Cell::new(0) };
    static CLOSING: Cell<bool> = const { Cell::new(false) };
    static SAVED: Cell<bool> = const { Cell::new(false) };
    /// What the plugin entries of the ☰ menu and toolbar do.
    static PLUGIN_COMMANDS: RefCell<Vec<PluginCommand>> = const { RefCell::new(Vec::new()) };
    /// The login the bar offers to save, and since when it's shown.
    static OFFER: RefCell<Option<(crate::logins::Offer, Instant)>> = const { RefCell::new(None) };
    /// The menu of logins that's open.
    static LOGIN_MENU: RefCell<Option<LoginMenuOpen>> = const { RefCell::new(None) };
    static LOGIN_MENUS: Cell<i32> = const { Cell::new(0) };
    /// The plugins' items in the context menu last shown.
    static CONTEXT_ITEMS: RefCell<Vec<(String, String)>> = const { RefCell::new(Vec::new()) };
}

#[derive(Clone)]
enum PluginCommand {
    Toggle(String),
    Action(String, String),
}

fn plugin_command(c: PluginCommand) -> i32 {
    PLUGIN_COMMANDS.with(|l| {
        let mut l = l.borrow_mut();
        l.push(c);
        PLUGIN_FIRST + l.len() as i32 - 1
    })
}

/// Addresses the user chose to open without HTTPS (wisp://insecure).
static INSECURE_OK: Mutex<Option<HashSet<String>>> = Mutex::new(None);
/// http:// addresses Wisp opened as https:// instead.
static UPGRADED: Mutex<Option<HashSet<String>>> = Mutex::new(None);
/// Forms on their way to an http:// address, and the https:// one each goes
/// to instead: decided on the UI thread (the settings are there), taken up
/// where requests are handled.
static FORMS: LazyLock<Mutex<HashMap<String, String>>> = LazyLock::new(Default::default);

struct Download {
    id: u32,
    name: String,
    path: String,
    percent: i32,
    done: bool,
    failed: bool,
}

static DOWNLOAD_LIST: Mutex<Vec<Download>> = Mutex::new(Vec::new());

fn with<R>(f: impl FnOnce(&mut Ui) -> R) -> Option<R> {
    UI.with(|u| u.try_borrow_mut().ok().and_then(|mut u| u.as_mut().map(f)))
}

fn config_flag(key: &str, default: bool) -> bool {
    CONFIG.with(|c| flag(&c.borrow(), key, default))
}

fn config_str(key: &str) -> String {
    CONFIG.with(|c| c.borrow().get(key).and_then(|v| v.as_str()).unwrap_or("").to_string())
}

fn s(u: &CefStringUserfree) -> String {
    CefString::from(u).to_string()
}

fn cs(s: &str) -> CefString {
    CefString::from(s)
}

/// A job for later on the UI thread (after the menu or callback that asked
/// for it has finished).
pub fn later(f: impl FnOnce() + 'static) {
    let mut task = LocalTask::new(Rc::new(RefCell::new(Some(Box::new(f)))));
    post_task(ThreadId::UI, Some(&mut task));
}

type LocalJob = Rc<RefCell<Option<Box<dyn FnOnce()>>>>;

wrap_task! {
    struct LocalTask {
        job: LocalJob,
    }

    impl Task {
        fn execute(&self) {
            let job = self.job.borrow_mut().take();
            if let Some(job) = job {
                job();
            }
        }
    }
}

// ---- the window ----

pub fn open_window() {
    CONFIG.with(|c| *c.borrow_mut() = host::config_at_start().clone());
    let mut delegate = MainWindow::new();
    window_create_top_level(Some(&mut delegate));
}

wrap_window_delegate! {
    struct MainWindow {}

    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 1200, height: 800 }
        }
    }

    impl PanelDelegate {}

    impl WindowDelegate {
        fn on_window_created(&self, window: Option<&mut Window>) {
            if let Some(w) = window {
                build(w.clone());
            }
        }

        fn on_window_destroyed(&self, _window: Option<&mut Window>) {
            CLOSING.with(|c| c.set(true));
            UI.with(|u| u.borrow_mut().take());
            if LIVE.with(|l| l.get()) == 0 {
                quit_message_loop();
            }
        }

        fn can_close(&self, _window: Option<&mut Window>) -> c_int {
            save_tabs();
            CLOSING.with(|c| c.set(true));
            let hosts: Vec<BrowserHost> =
                with(|ui| ui.tabs.iter().filter_map(|t| t.browser.as_ref().and_then(|b| b.host())).collect()).unwrap_or_default();
            let mut all = 1;
            for h in hosts {
                if h.try_close_browser() == 0 {
                    all = 0;
                }
            }
            all
        }

        fn on_key_event(&self, _window: Option<&mut Window>, event: Option<&KeyEvent>) -> c_int {
            event.map(|e| shortcut(e) as c_int).unwrap_or(0)
        }

        fn window_runtime_style(&self) -> RuntimeStyle {
            RuntimeStyle::ALLOY
        }
    }
}

fn box_settings(horizontal: bool, spacing: i32, inset: i32) -> BoxLayoutSettings {
    BoxLayoutSettings {
        horizontal: horizontal as _,
        between_child_spacing: spacing,
        inside_border_insets: Insets { top: inset, left: inset + 2, bottom: inset, right: inset + 2 },
        cross_axis_alignment: if horizontal { AxisAlignment::CENTER } else { AxisAlignment::STRETCH },
        ..Default::default()
    }
}

fn button(label: &str, tooltip: &str, cmd: i32, tab: i32) -> Option<LabelButton> {
    let mut d = Press::new(cmd, tab);
    let b = label_button_create(Some(&mut d), Some(&cs(label)))?;
    if !tooltip.is_empty() {
        b.set_tooltip_text(Some(&cs(tooltip)));
        b.set_accessible_name(Some(&cs(tooltip)));
    }
    Some(b)
}

fn add(parent: &Panel, view: View) {
    let mut v = view;
    parent.add_child_view(Some(&mut v));
}

fn build(window: Window) {
    window.set_title(Some(&cs("Wisp")));
    let Some(layout) = window.set_to_box_layout(Some(&box_settings(false, 0, 0))) else { return };

    let (Some(toolbar), Some(strip), Some(content)) = (panel_create(None), panel_create(None), panel_create(None)) else { return };
    let Some(tl) = toolbar.set_to_box_layout(Some(&box_settings(true, 4, 4))) else { return };
    let (Some(back), Some(forward), Some(reload)) = (
        button("←", "Back (Alt+Left)", BACK, -1),
        button("→", "Forward (Alt+Right)", FORWARD, -1),
        button("↻", "Reload (Ctrl+R)", RELOAD, -1),
    ) else {
        return;
    };
    let mut address_delegate = AddressBar::new();
    let Some(address) = textfield_create(Some(&mut address_delegate)) else { return };
    address.set_placeholder_text(Some(&cs("Search or enter address")));
    address.set_accessible_name(Some(&cs("Address")));
    let Some(downloads) = button("↓", "Downloads", DOWNLOADS, -1) else { return };
    downloads.set_visible(0);
    let Some(plugin_bar) = panel_create(None) else { return };
    plugin_bar.set_to_box_layout(Some(&box_settings(true, 2, 0)));
    let mut menu_delegate = MenuOpener::new();
    let Some(menu) = menu_button_create(Some(&mut menu_delegate), Some(&cs("☰"))) else { return };
    menu.set_tooltip_text(Some(&cs("Plugins and settings")));
    menu.set_accessible_name(Some(&cs("Menu")));

    for v in [View::from(&back), View::from(&forward), View::from(&reload), View::from(&address), View::from(&downloads), View::from(&plugin_bar), View::from(&menu)] {
        add(&toolbar, v);
    }
    tl.set_flex_for_view(Some(&mut View::from(&address)), 1);

    strip.set_to_box_layout(Some(&box_settings(true, 2, 2)));
    let Some(plus) = button("+", "New tab (Ctrl+T)", NEW_TAB, -1) else { return };
    add(&strip, View::from(&plus));
    content.set_to_fill_layout();
    let Some(offer) = panel_create(None) else { return };
    offer.set_to_box_layout(Some(&box_settings(true, 6, 4)));
    let (Some(offer_text), Some(offer_save), Some(offer_later), Some(offer_never)) = (
        button("", "", NOTHING, -1),
        button("Save", "", OFFER_SAVE, -1),
        button("Not now", "", OFFER_LATER, -1),
        button("Never for this site", "", OFFER_NEVER, -1),
    ) else {
        return;
    };
    View::from(&offer_text).set_focusable(0);
    for v in [&offer_text, &offer_save, &offer_later, &offer_never] {
        add(&offer, View::from(v));
    }
    View::from(&offer).set_visible(0);

    add(&window_panel(&window), View::from(&toolbar));
    add(&window_panel(&window), View::from(&strip));
    add(&window_panel(&window), View::from(&offer));
    add(&window_panel(&window), View::from(&content));
    layout.set_flex_for_view(Some(&mut View::from(&content)), 1);

    UI.with(|u| {
        *u.borrow_mut() = Some(Ui {
            window: window.clone(),
            address,
            back,
            forward,
            reload,
            downloads,
            strip,
            plus,
            plugin_bar,
            offer,
            offer_text,
            offer_save,
            content,
            tabs: Vec::new(),
            current: -1,
            next_id: 1,
        })
    });
    fill_plugin_bar();
    window.show();
    start_tabs();
}

/// Buttons for the enabled plugins' actions that sit in the toolbar.
fn fill_plugin_bar() {
    let Some((bar, window)) = with(|ui| (ui.plugin_bar.clone(), ui.window.clone())) else { return };
    bar.remove_all_child_views();
    for p in crate::plugins::enabled().iter().filter(|p| p.toolbar) {
        for a in &p.actions {
            let cmd = plugin_command(PluginCommand::Action(p.id.clone(), a.id.clone()));
            if let Some(b) = button(crate::plugins::glyph(&a.icon), &a.label, cmd, -1) {
                add(&bar, View::from(&b));
            }
        }
    }
    window.layout();
}

/// Plugins were turned on or off: the toolbar, and what open pages get.
fn plugins_changed() {
    fill_plugin_bar();
    let payload = crate::plugins::renderer_payload();
    let frames: Vec<Frame> = with(|ui| ui.tabs.iter().filter_map(|t| t.browser.as_ref().and_then(|b| b.main_frame())).collect()).unwrap_or_default();
    for f in frames {
        if let Some(mut m) = process_message_create(Some(&cs("wisp_plugins"))) {
            if let Some(l) = m.argument_list() {
                l.set_string(0, Some(&cs(&payload)));
            }
            f.send_process_message(ProcessId::RENDERER, Some(&mut m));
        }
    }
    notify("Plugins changed: reload a page for it to have them.");
}

/// A plugin action: its page in a tab, or an "action" event to its
/// scripts in the current page.
fn plugin_action(plugin: &str, action: &str) {
    let Some(p) = crate::plugins::get(plugin).filter(|p| p.enabled) else { return };
    let Some(a) = p.actions.iter().find(|a| a.id == action) else { return };
    if let Some(page) = &a.page {
        open_tab(&p.page_url(page), true);
        return;
    }
    let Some(b) = current_browser() else { return };
    let (url, title) = current_tab();
    let data = json!({ "id": a.id, "url": url, "title": title }).to_string();
    if let Some(f) = b.main_frame() {
        emit(&f, plugin, "action", &data);
    }
}

fn emit(frame: &Frame, plugin: &str, kind: &str, data: &str) {
    if let Some(mut m) = process_message_create(Some(&cs("wisp_emit"))) {
        if let Some(l) = m.argument_list() {
            l.set_string(0, Some(&cs(plugin)));
            l.set_string(1, Some(&cs(kind)));
            l.set_string(2, Some(&cs(data)));
        }
        frame.send_process_message(ProcessId::RENDERER, Some(&mut m));
    }
}

/// For plugins: open a tab (their own pages in front).
pub fn open_url(url: &str, front: bool) {
    open_tab(url, front);
}

pub fn go_url(url: &str) {
    match current_browser().and_then(|b| b.main_frame()) {
        Some(f) => f.load_url(Some(&cs(url))),
        None => open_tab(url, true),
    }
}

/// The current tab's address and title.
pub fn current_tab() -> (String, String) {
    with(|ui| ui.tabs.iter().find(|t| t.id == ui.current).map(|t| (t.url.clone(), t.title.clone())))
        .flatten()
        .unwrap_or_default()
}

pub fn notify_text(text: &str) {
    notify(text);
}

pub fn download(url: &str) {
    if let Some(h) = current_browser().and_then(|b| b.host()) {
        h.start_download(Some(&cs(url)));
    }
}

/// Text to the clipboard. Kept out of Windows' clipboard history and
/// cloud clipboard: a plugin's copies are passwords.
pub fn copy(text: &str) {
    crate::clipboard::set(text);
}

/// The window, as the panel it is.
fn window_panel(window: &Window) -> Panel {
    Panel::from(window)
}

/// The first tabs: the unlock page if Wisp has a password, else the tabs
/// kept from last time, else the home page.
fn start_tabs() {
    let status = core().vault_status().ok();
    match status {
        Some(s) if !s.exists => {
            // First start: what Wisp keeps is set up, without a password.
            let _ = core().vault_create(None);
            open_tab(&home(), true);
        }
        Some(s) if s.damaged || s.downgraded || (s.has_password && !s.unlocked) => open_tab("wisp://unlock", true),
        _ => restore_tabs(),
    }
}

fn restore_tabs() {
    let saved = core().load_tabs().unwrap_or_default();
    if saved.is_empty() {
        open_tab(&home(), true);
        return;
    }
    let n = saved.len();
    for (i, t) in saved.into_iter().enumerate() {
        open_tab(&t.url, i + 1 == n);
    }
}

/// Wisp was unlocked (wisp://unlock): the unlock tab gives way to the kept
/// tabs.
pub fn unlocked() {
    let unlock_tabs: Vec<i32> = with(|ui| ui.tabs.iter().filter(|t| t.url.starts_with("wisp://unlock")).map(|t| t.id).collect()).unwrap_or_default();
    restore_tabs();
    for id in unlock_tabs {
        close_tab(id);
    }
}

pub fn settings_changed() {
    let c = host::config();
    CONFIG.with(|x| *x.borrow_mut() = c);
}

fn home() -> String {
    let h = config_str("homepage");
    // (Desktop Wisp's start page, the default, isn't here yet.)
    if h.is_empty() || h == "wisp:start" { "about:blank".into() } else { h }
}

fn save_tabs() {
    if SAVED.with(|s| s.replace(true)) {
        return;
    }
    let tabs: Vec<wisp_ffi::SavedTab> = with(|ui| {
        ui.tabs
            .iter()
            .filter(|t| t.url.starts_with("http://") || t.url.starts_with("https://"))
            .map(|t| wisp_ffi::SavedTab { url: t.url.clone(), title: t.title.clone() })
            .collect()
    })
    .unwrap_or_default();
    let _ = core().save_tabs(tabs);
    let _ = core().save_now();
}

// ---- tabs ----

fn browser_settings() -> BrowserSettings {
    BrowserSettings {
        javascript: if config_flag("javascript", true) { State::DEFAULT } else { State::DISABLED },
        javascript_close_windows: State::DISABLED,
        javascript_access_clipboard: State::DISABLED,
        background_color: 0xFFFFFFFF,
        ..Default::default()
    }
}

fn open_tab(url: &str, select: bool) {
    let Some(id) = with(|ui| {
        let id = ui.next_id;
        ui.next_id += 1;
        id
    }) else {
        return;
    };
    let mut client = TabClient::new();
    let mut delegate = TabView::new(id);
    let settings = browser_settings();
    // What the tab's pages get of the plugins.
    let mut extra = dictionary_value_create();
    if let Some(d) = extra.as_ref() {
        d.set_string(Some(&cs("wisp_plugins")), Some(&cs(&crate::plugins::renderer_payload())));
    }
    let Some(view) = browser_view_create(Some(&mut client), Some(&cs(url)), Some(&settings), extra.as_mut(), None, Some(&mut delegate)) else { return };
    let (Some(b), Some(close)) = (button("New tab", "", SELECT_TAB, id), button("×", "Close tab (Ctrl+W)", CLOSE_TAB, id)) else { return };
    b.set_minimum_size(Some(&Size { width: 120, height: 0 }));
    b.set_maximum_size(Some(&Size { width: 200, height: 0 }));
    let Some((strip, content, plus)) = with(|ui| (ui.strip.clone(), ui.content.clone(), ui.plus.clone())) else { return };
    add(&strip, View::from(&b));
    add(&strip, View::from(&close));
    strip.reorder_child_view(Some(&mut View::from(&plus)), -1);
    View::from(&view).set_visible(0);
    // Listed before it's in the window: that's when Chromium makes its
    // browser, which is noted on the tab (`on_browser_created`).
    with(|ui| {
        ui.tabs.push(Tab {
            id,
            view: view.clone(),
            button: b,
            close,
            browser: None,
            title: String::new(),
            url: url.to_string(),
            loading: true,
            can_back: false,
            can_forward: false,
        })
    });
    add(&content, View::from(&view));
    strip.layout();
    if select {
        select_tab(id);
    }
}

fn select_tab(id: i32) {
    let Some((tabs, content, window, address, url, title, focus_address)) = with(|ui| {
        ui.current = id;
        let tabs: Vec<(i32, BrowserView, LabelButton)> = ui.tabs.iter().map(|t| (t.id, t.view.clone(), t.button.clone())).collect();
        let t = ui.tabs.iter().find(|t| t.id == id);
        let url = t.map(|t| t.url.clone()).unwrap_or_default();
        let title = t.map(|t| t.title.clone()).unwrap_or_default();
        (tabs, ui.content.clone(), ui.window.clone(), ui.address.clone(), url, title, t.map(|t| t.url == "about:blank").unwrap_or(true))
    }) else {
        return;
    };
    for (tid, view, button) in &tabs {
        let on = *tid == id;
        View::from(view).set_visible(on as c_int);
        button.set_background_color(if on { 0x40808080 } else { 0x00000000 });
    }
    content.layout();
    address.set_text(Some(&cs(&shown_address(&url))));
    window.set_title(Some(&cs(&window_title(&title))));
    refresh_buttons();
    if focus_address {
        address.request_focus();
        address.select_all(0);
    } else if let Some((_, view, _)) = tabs.iter().find(|(t, _, _)| *t == id) {
        if let Some(h) = view.browser().and_then(|b| b.host()) {
            h.set_focus(1);
        }
    }
}

fn shown_address(url: &str) -> String {
    if url == "about:blank" { String::new() } else { url.to_string() }
}

fn window_title(title: &str) -> String {
    if title.is_empty() { "Wisp".into() } else { format!("{title} — Wisp") }
}

fn close_tab(id: i32) {
    let Some(found) = with(|ui| {
        let i = ui.tabs.iter().position(|t| t.id == id)?;
        let t = ui.tabs.remove(i);
        let next = if ui.tabs.is_empty() { None } else { Some(ui.tabs[i.min(ui.tabs.len() - 1)].id) };
        let was_current = ui.current == id;
        Some((t, next, was_current, ui.strip.clone(), ui.content.clone(), ui.window.clone()))
    }) else {
        return;
    };
    let Some((t, next, was_current, strip, content, window)) = found else { return };
    if let Some(h) = t.browser.as_ref().and_then(|b| b.host()) {
        h.close_browser(1);
    }
    strip.remove_child_view(Some(&mut View::from(&t.button)));
    strip.remove_child_view(Some(&mut View::from(&t.close)));
    content.remove_child_view(Some(&mut View::from(&t.view)));
    strip.layout();
    match next {
        None => window.close(),
        Some(n) if was_current => select_tab(n),
        _ => {}
    }
}

fn current_browser() -> Option<Browser> {
    with(|ui| ui.tabs.iter().find(|t| t.id == ui.current).and_then(|t| t.browser.clone())).flatten()
}

/// Back, forward and reload, as the current tab is.
fn refresh_buttons() {
    with(|ui| {
        let t = ui.tabs.iter().find(|t| t.id == ui.current);
        let (back, forward, loading) = t.map(|t| (t.can_back, t.can_forward, t.loading)).unwrap_or_default();
        ui.back.set_enabled(back as c_int);
        ui.forward.set_enabled(forward as c_int);
        ui.reload.set_text(Some(&cs(if loading { "✕" } else { "↻" })));
        ui.reload.set_tooltip_text(Some(&cs(if loading { "Stop (Esc)" } else { "Reload (Ctrl+R)" })));
    });
}

fn tab_of(browser: &Browser) -> Option<i32> {
    let id = browser.identifier();
    with(|ui| ui.tabs.iter().find(|t| t.browser.as_ref().map(|b| b.identifier()) == Some(id)).map(|t| t.id)).flatten()
}

fn go(text: &str) {
    let text = text.trim();
    if text.is_empty() {
        return;
    }
    let url = wisp_ffi::resolve_address(text.to_string(), config_str("search_url"));
    match current_browser().and_then(|b| b.main_frame()) {
        Some(frame) => {
            frame.load_url(Some(&cs(&url)));
            if let Some(h) = current_browser().and_then(|b| b.host()) {
                h.set_focus(1);
            }
        }
        None => open_tab(&url, true),
    }
}

pub fn command(cmd: i32, tab: i32) {
    match cmd {
        NEW_TAB => open_tab(&home(), true),
        CLOSE_TAB => {
            let id = if tab >= 0 { tab } else { with(|ui| ui.current).unwrap_or(-1) };
            close_tab(id);
        }
        SELECT_TAB => select_tab(tab),
        BACK => {
            if let Some(b) = current_browser() {
                b.go_back();
            }
        }
        FORWARD => {
            if let Some(b) = current_browser() {
                b.go_forward();
            }
        }
        RELOAD => {
            if let Some(b) = current_browser() {
                if b.is_loading() == 1 { b.stop_load() } else { b.reload() }
            }
        }
        FOCUS_ADDRESS => {
            with(|ui| {
                ui.address.request_focus();
                ui.address.select_all(0);
            });
        }
        NEXT_TAB | PREVIOUS_TAB => {
            let next = with(|ui| {
                let n = ui.tabs.len();
                let i = ui.tabs.iter().position(|t| t.id == ui.current)?;
                let j = if cmd == NEXT_TAB { (i + 1) % n } else { (i + n - 1) % n };
                Some(ui.tabs[j].id)
            })
            .flatten();
            if let Some(id) = next {
                select_tab(id);
            }
        }
        HISTORY => open_tab("wisp://history", true),
        DOWNLOADS => open_tab("wisp://downloads", true),
        PASSWORD => open_tab("wisp://password", true),
        SETTINGS => open_tab("wisp://settings", true),
        CLEAR => open_tab("wisp://clear", true),
        QUIT => {
            if let Some(w) = with(|ui| ui.window.clone()) {
                w.close();
            }
        }
        SYNC => open_tab("wisp://sync", true),
        OFFER_SAVE | OFFER_LATER | OFFER_NEVER => offer_answered(cmd),
        c if c >= PLUGIN_FIRST => {
            let what = PLUGIN_COMMANDS.with(|l| l.borrow().get((c - PLUGIN_FIRST) as usize).cloned());
            match what {
                Some(PluginCommand::Toggle(id)) => {
                    let on = !crate::plugins::get(&id).map(|p| p.enabled).unwrap_or(false);
                    match crate::plugins::set_enabled(&id, on) {
                        Ok(()) => plugins_changed(),
                        Err(e) => notify(&e),
                    }
                }
                Some(PluginCommand::Action(p, a)) => plugin_action(&p, &a),
                None => {}
            }
        }
        OPT_TOR => {
            let (tor, address) = host::chosen_route();
            let _ = host::set_windows_settings(!tor, &address, host::graphics_card());
        }
        c if (OPT_FIRST..OPT_FIRST + OPTIONS.len() as i32).contains(&c) => {
            let (key, _, default) = OPTIONS[(c - OPT_FIRST) as usize];
            let on = !config_flag(key, default);
            if core().set_config(json!({ key: on }).to_string()).is_ok() {
                CONFIG.with(|x| x.borrow_mut()[key] = Json::Bool(on));
            }
        }
        _ => {}
    }
}

/// Cookies, the cache, history, and what the open pages keep.
pub fn clear_data() {
    if let Some(ctx) = request_context_get_global_context() {
        if let Some(cookies) = ctx.cookie_manager(None) {
            cookies.delete_cookies(None, None, None);
        }
        ctx.clear_http_cache(None);
    }
    let _ = core().clear_history();
    crate::logins::forget();
    hide_offer();
    let browsers: Vec<(Browser, String)> =
        with(|ui| ui.tabs.iter().filter_map(|t| t.browser.clone().map(|b| (b, t.url.clone()))).collect()).unwrap_or_default();
    for (b, url) in browsers {
        let Some(origin) = origin_of(&url) else { continue };
        let (Some(host), Some(params)) = (b.host(), dictionary_value_create()) else { continue };
        params.set_string(Some(&cs("origin")), Some(&cs(&origin)));
        params.set_string(Some(&cs("storageTypes")), Some(&cs("all")));
        let mut params = params;
        host.execute_dev_tools_method(0, Some(&cs("Storage.clearDataForOrigin")), Some(&mut params));
    }
    notify("Cookies, cache and history cleared.");
}

fn origin_of(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    if scheme != "http" && scheme != "https" {
        return None;
    }
    let host = rest.split(['/', '?', '#']).next()?;
    Some(format!("{scheme}://{host}"))
}

fn host_of(url: &str) -> String {
    let rest = url.split_once("://").map(|(_, r)| r).unwrap_or("");
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let authority = authority.rsplit_once('@').map(|(_, h)| h).unwrap_or(authority);
    if let Some(v6) = authority.strip_prefix('[') {
        return v6.split(']').next().unwrap_or("").to_ascii_lowercase();
    }
    authority.split(':').next().unwrap_or("").to_ascii_lowercase()
}

fn is_local(host: &str) -> bool {
    host == "localhost" || host.ends_with(".localhost") || host == "127.0.0.1" || host == "::1" || host.starts_with("127.")
}

/// A line in the window's title for a few seconds.
fn notify(text: &str) {
    let Some(window) = with(|ui| ui.window.clone()) else { return };
    let before = s(&window.title());
    window.set_title(Some(&cs(&format!("{text} — Wisp"))));
    let mut task = LocalTask::new(Rc::new(RefCell::new(Some(Box::new(move || {
        let now = with(|ui| {
            let t = ui.tabs.iter().find(|t| t.id == ui.current).map(|t| t.title.clone()).unwrap_or_default();
            window_title(&t)
        })
        .unwrap_or(before);
        if let Some(w) = with(|ui| ui.window.clone()) {
            w.set_title(Some(&cs(&now)));
        }
    }) as Box<dyn FnOnce()>))));
    post_delayed_task(ThreadId::UI, Some(&mut task), 3000);
}

pub fn allow_insecure(url: &str) {
    let host = host_of(url);
    let mut set = INSECURE_OK.lock().unwrap_or_else(|e| e.into_inner());
    set.get_or_insert_with(HashSet::new).insert(host);
}

/// The https:// address to open instead of an http:// one, if only secure
/// connections are allowed; remembered, to offer the http:// one if it fails.
fn secure_address(url: &str) -> Option<String> {
    let rest = url.strip_prefix("http://")?;
    let host = host_of(url);
    if !config_flag("https_only", true) || is_local(&host) || host.ends_with(".onion") || insecure_allowed(&host) {
        return None;
    }
    let secure = format!("https://{rest}");
    UPGRADED.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashSet::new).insert(secure.clone());
    Some(secure)
}

fn insecure_allowed(host: &str) -> bool {
    INSECURE_OK.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|s| s.contains(host)).unwrap_or(false)
}

// ---- saved logins (see `logins`) ----

/// How long the menu or the bar must have been there before a click in it
/// counts: a page can't have it appear under a click meant for something
/// else.
const SEEN_AFTER: Duration = Duration::from_millis(500);
const LOGIN_FIRST: i32 = 100;
const LOGIN_GENERATE: i32 = 2;
const LOGIN_MANAGE: i32 = 3;

struct LoginMenuOpen {
    number: i32,
    tx: Sender<crate::logins::Choice>,
    shown: Instant,
    browser: Browser,
    /// Kept while it's shown.
    _model: MenuModel,
}

/// The logins saved for the page in the tab with `browser`, next to its
/// field at `at` (in the page's own pixels). What's picked goes to `tx`,
/// which is dropped if nothing is.
pub fn login_menu(browser: i32, at: (f64, f64), title: &str, names: &[String], password: bool, tx: Sender<crate::logins::Choice>) {
    // Only for the page you're looking at.
    let found = with(|ui| {
        let t = ui.tabs.iter().find(|t| t.id == ui.current)?;
        let b = t.browser.clone().filter(|b| b.identifier() == browser)?;
        Some((ui.window.clone(), View::from(&t.view).bounds_in_screen(), b))
    })
    .flatten();
    let Some((window, area, browser)) = found else { return };
    if window.is_active() != 1 {
        return;
    }
    let number = LOGIN_MENUS.with(|n| {
        n.set(n.get() + 1);
        n.get()
    });
    let mut delegate = LoginChoice::new(number);
    let Some(mut model) = menu_model_create(Some(&mut delegate)) else { return };
    model.add_item(1, Some(&cs(&title.replace('&', "&&"))));
    model.set_enabled(1, 0);
    for (i, name) in names.iter().enumerate() {
        model.add_item(LOGIN_FIRST + i as i32, Some(&cs(&name.replace('&', "&&"))));
    }
    model.add_separator();
    if password {
        model.add_item(LOGIN_GENERATE, Some(&cs("Generate strong password")));
    }
    model.add_item(LOGIN_MANAGE, Some(&cs("Manage passwords")));
    // Within the page, whatever it says.
    let zoom = browser.host().map(|h| 1.2f64.powf(h.zoom_level())).unwrap_or(1.0);
    let within = |v: f64, size: i32| ((v * zoom) as i32).clamp(0, (size - 20).max(0));
    let point = Point { x: area.x + within(at.0, area.width), y: area.y + within(at.1, area.height) };
    LOGIN_MENU.with(|m| *m.borrow_mut() = Some(LoginMenuOpen { number, tx, shown: Instant::now(), browser, _model: model.clone() }));
    window.show_menu(Some(&mut model), Some(&point), MenuAnchorPosition::TOPLEFT);
}

/// Menu `number` was answered, or (no command) closed.
fn login_chosen(number: i32, command: Option<i32>) {
    let Some(open) = LOGIN_MENU.with(|m| m.borrow_mut().take_if(|m| m.number == number)) else { return };
    if let Some(h) = open.browser.host() {
        h.set_focus(1);
    }
    let choice = match command {
        Some(LOGIN_GENERATE) => crate::logins::Choice::Generate,
        Some(LOGIN_MANAGE) => crate::logins::Choice::Manage,
        Some(c) if c >= LOGIN_FIRST => crate::logins::Choice::Login((c - LOGIN_FIRST) as usize),
        _ => return,
    };
    if open.shown.elapsed() >= SEEN_AFTER {
        let _ = open.tx.send(choice);
    }
}

wrap_menu_model_delegate! {
    struct LoginChoice {
        number: i32,
    }

    impl MenuModelDelegate {
        fn execute_command(&self, _menu_model: Option<&mut MenuModel>, command_id: c_int, _event_flags: EventFlags) {
            let number = self.number;
            later(move || login_chosen(number, Some(command_id)));
        }

        fn menu_closed(&self, _menu_model: Option<&mut MenuModel>) {
            // (What was picked may be told only after this.)
            let number = self.number;
            crate::to_ui_after(200, move || login_chosen(number, None));
        }
    }
}

/// The bar under the tabs: save this login?
pub fn offer_login(text: &str, offer: crate::logins::Offer) {
    let Some((bar, label, save, window)) = with(|ui| (ui.offer.clone(), ui.offer_text.clone(), ui.offer_save.clone(), ui.window.clone())) else { return };
    label.set_text(Some(&cs(text)));
    save.set_text(Some(&cs(if text.starts_with("Update") { "Update" } else { "Save" })));
    OFFER.with(|o| *o.borrow_mut() = Some((offer, Instant::now())));
    View::from(&bar).set_visible(1);
    window.layout();
}

fn offer_answered(cmd: i32) {
    let Some((offer, _)) = OFFER.with(|o| o.borrow_mut().take_if(|(_, shown)| shown.elapsed() >= SEEN_AFTER)) else { return };
    hide_offer();
    let answer = match cmd {
        OFFER_SAVE => crate::logins::Answer::Save,
        OFFER_NEVER => crate::logins::Answer::Never,
        _ => crate::logins::Answer::Later,
    };
    std::thread::spawn(move || {
        if let Err(e) = crate::logins::answer(offer, answer) {
            crate::to_ui(move || notify(&format!("Couldn't save the login: {e}")));
        }
    });
}

fn hide_offer() {
    OFFER.with(|o| o.borrow_mut().take());
    if let Some((bar, window)) = with(|ui| (ui.offer.clone(), ui.window.clone())) {
        View::from(&bar).set_visible(0);
        window.layout();
    }
}

// ---- the keyboard ----

const SHIFT: u32 = 1 << 1;
const CONTROL: u32 = 1 << 2;
const ALT: u32 = 1 << 3;

/// Desktop Wisp's shortcuts. True if `e` was one.
fn shortcut(e: &KeyEvent) -> bool {
    if e.type_ != KeyEventType::RAWKEYDOWN {
        return false;
    }
    let m = e.modifiers & (SHIFT | CONTROL | ALT);
    let cmd = match (m, e.windows_key_code) {
        (CONTROL, 0x54) => NEW_TAB,       // Ctrl+T
        (CONTROL, 0x57) => CLOSE_TAB,     // Ctrl+W
        (CONTROL, 0x73) => CLOSE_TAB,     // Ctrl+F4
        (CONTROL, 0x4C) | (ALT, 0x44) => FOCUS_ADDRESS, // Ctrl+L, Alt+D
        (0, 0x74) | (CONTROL, 0x52) => RELOAD, // F5, Ctrl+R
        (CONTROL, 0x09) => NEXT_TAB,      // Ctrl+Tab
        (x, 0x09) if x == CONTROL | SHIFT => PREVIOUS_TAB,
        (CONTROL, 0x48) => HISTORY,       // Ctrl+H
        (CONTROL, 0x4A) => DOWNLOADS,     // Ctrl+J
        (ALT, 0x25) => BACK,              // Alt+Left
        (ALT, 0x27) => FORWARD,           // Alt+Right
        (m, key) => {
            let hit = crate::plugins::enabled().iter().find_map(|p| {
                p.actions.iter().find(|a| a.shortcut.as_deref().and_then(crate::plugins::shortcut) == Some((m, key))).map(|a| (p.id.clone(), a.id.clone()))
            });
            let Some((p, a)) = hit else { return false };
            later(move || plugin_action(&p, &a));
            return true;
        }
    };
    later(move || command(cmd, -1));
    true
}

// ---- the toolbar's delegates ----

wrap_button_delegate! {
    struct Press {
        cmd: i32,
        tab: i32,
    }

    impl ViewDelegate {}

    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            let (cmd, tab) = (self.cmd, self.tab);
            later(move || command(cmd, tab));
        }
    }
}

wrap_textfield_delegate! {
    struct AddressBar {}

    impl ViewDelegate {}

    impl TextfieldDelegate {
        fn on_key_event(&self, textfield: Option<&mut Textfield>, event: Option<&KeyEvent>) -> c_int {
            let (Some(field), Some(e)) = (textfield, event) else { return 0 };
            if e.type_ != KeyEventType::RAWKEYDOWN {
                return 0;
            }
            match e.windows_key_code {
                0x0D => {
                    let text = s(&field.text());
                    later(move || go(&text));
                    1
                }
                0x1B => {
                    let url = with(|ui| ui.tabs.iter().find(|t| t.id == ui.current).map(|t| t.url.clone())).flatten().unwrap_or_default();
                    field.set_text(Some(&cs(&shown_address(&url))));
                    1
                }
                _ => shortcut(e) as c_int,
            }
        }
    }
}

wrap_menu_button_delegate! {
    struct MenuOpener {}

    impl ViewDelegate {}

    impl ButtonDelegate {}

    impl MenuButtonDelegate {
        fn on_menu_button_pressed(&self, menu_button: Option<&mut MenuButton>, screen_point: Option<&Point>, _lock: Option<&mut MenuButtonPressedLock>) {
            let Some(button) = menu_button else { return };
            PLUGIN_COMMANDS.with(|l| l.borrow_mut().clear());
            fill_plugin_bar();
            let mut commands = MenuCommands::new();
            let Some(mut model) = menu_model_create(Some(&mut commands)) else { return };
            fill_menu(&model);
            button.show_menu(Some(&mut model), screen_point, MenuAnchorPosition::TOPRIGHT);
        }
    }
}

/// Desktop Wisp's ☰ menu, as far as Windows has it so far.
fn fill_menu(m: &MenuModel) {
    m.add_item(MODE, Some(&cs(&mode_line())));
    m.set_enabled(MODE, 0);
    m.add_separator();
    m.add_item(HISTORY, Some(&cs("History")));
    m.add_item(DOWNLOADS, Some(&cs("Downloads")));
    m.add_separator();
    if let Some(p) = m.add_sub_menu(SUB_PRIVACY, Some(&cs("Privacy & security"))) {
        for (i, (key, label, default)) in OPTIONS.iter().enumerate() {
            let id = OPT_FIRST + i as i32;
            p.add_check_item(id, Some(&cs(label)));
            p.set_checked(id, config_flag(key, *default) as c_int);
        }
        p.add_separator();
        p.add_check_item(OPT_TOR, Some(&cs("Through Tor (after a restart)")));
        p.set_checked(OPT_TOR, host::chosen_route().0 as c_int);
    }
    if let Some(sub) = m.add_sub_menu(SUB_PLUGINS, Some(&cs("Plugins"))) {
        let all = crate::plugins::all();
        for p in &all {
            let id = plugin_command(PluginCommand::Toggle(p.id.clone()));
            sub.add_check_item(id, Some(&cs(&p.name)));
            sub.set_checked(id, p.enabled as c_int);
        }
        let actions: Vec<_> = all.iter().filter(|p| p.enabled).flat_map(|p| p.actions.iter().map(move |a| (p.id.clone(), a))).collect();
        if !actions.is_empty() {
            sub.add_separator();
            for (pid, a) in actions {
                let id = plugin_command(PluginCommand::Action(pid, a.id.clone()));
                sub.add_item(id, Some(&cs(&a.label)));
            }
        }
    }
    m.add_separator();
    m.add_item(PASSWORD, Some(&cs("Wisp password…")));
    m.add_item(CLEAR, Some(&cs("Clear cookies, cache and history")));
    m.add_separator();
    m.add_item(SYNC, Some(&cs("Sync account…")));
    m.add_item(SETTINGS, Some(&cs("Settings…")));
    m.add_separator();
    m.add_item(QUIT, Some(&cs("Quit Wisp")));
}

/// What's kept of browsing, in a line at the top of the menu.
fn mode_line() -> String {
    let mut kept = Vec::new();
    if config_flag("save_history", false) {
        kept.push("history");
    }
    if config_flag("restore_tabs", false) {
        kept.push("tabs");
    }
    if host::flag(host::config_at_start(), "persistent_profile", false) {
        kept.push("cookies and logins");
    }
    let route = if matches!(host::route(), host::Route::Tor(_)) { " · through Tor" } else { "" };
    if kept.is_empty() {
        format!("Private: nothing is kept after Wisp closes{route}")
    } else {
        format!("Keeping {}{route}", kept.join(", "))
    }
}

wrap_menu_model_delegate! {
    struct MenuCommands {}

    impl MenuModelDelegate {
        fn execute_command(&self, _menu_model: Option<&mut MenuModel>, command_id: c_int, _event_flags: EventFlags) {
            later(move || command(command_id, -1));
        }
    }
}

// ---- the pages ----

wrap_browser_view_delegate! {
    struct TabView {
        id: i32,
    }

    impl ViewDelegate {}

    impl BrowserViewDelegate {
        fn on_browser_created(&self, _browser_view: Option<&mut BrowserView>, browser: Option<&mut Browser>) {
            let Some(b) = browser.cloned() else { return };
            let id = self.id;
            with(|ui| {
                if let Some(t) = ui.tabs.iter_mut().find(|t| t.id == id) {
                    t.browser = Some(b);
                }
            });
        }

        fn browser_runtime_style(&self) -> RuntimeStyle {
            RuntimeStyle::ALLOY
        }
    }
}

wrap_client! {
    struct TabClient {}

    impl Client {
        fn display_handler(&self) -> Option<DisplayHandler> {
            Some(Display::new())
        }

        fn life_span_handler(&self) -> Option<LifeSpanHandler> {
            Some(Life::new())
        }

        fn load_handler(&self) -> Option<LoadHandler> {
            Some(Load::new())
        }

        fn request_handler(&self) -> Option<RequestHandler> {
            Some(Navigation::new())
        }

        fn context_menu_handler(&self) -> Option<ContextMenuHandler> {
            Some(PageMenu::new())
        }

        fn on_process_message_received(&self, browser: Option<&mut Browser>, frame: Option<&mut Frame>, source_process: ProcessId, message: Option<&mut ProcessMessage>) -> c_int {
            if source_process != ProcessId::RENDERER {
                return 0;
            }
            let (Some(frame), Some(message)) = (frame, message) else { return 0 };
            if s(&message.name()) != "wisp_call" {
                return 0;
            }
            let Some(list) = message.argument_list() else { return 1 };
            let text = |i: usize| s(&list.string(i));
            let (plugin, op, args, id) = (text(0), text(1), text(2), list.int(3));
            // Where the call came from, as Chromium knows it.
            let page = s(&frame.url());
            let main_frame = frame.is_main() == 1;
            let tab = browser.map(|b| b.identifier()).unwrap_or(-1);
            let frame = SendFrame(frame.clone());
            std::thread::spawn(move || {
                let result = crate::plugins::call(&plugin, &op, &args, &page, main_frame, tab);
                crate::to_ui(move || {
                    let frame = frame;
                    // Another site's page by now (a menu may have been open
                    // a while): not for it.
                    if frame.0.is_valid() != 1 || origin_of(&s(&frame.0.url())) != origin_of(&page) {
                        return;
                    }
                    let Some(mut m) = process_message_create(Some(&cs("wisp_reply"))) else { return };
                    if let Some(l) = m.argument_list() {
                        l.set_string(0, Some(&cs(&plugin)));
                        l.set_int(1, id);
                        l.set_bool(2, result.is_ok() as c_int);
                        l.set_string(3, Some(&cs(&match result {
                            Ok(v) => v,
                            Err(e) => e,
                        })));
                    }
                    frame.0.send_process_message(ProcessId::RENDERER, Some(&mut m));
                });
            });
            1
        }

        fn keyboard_handler(&self) -> Option<KeyboardHandler> {
            Some(Keys::new())
        }

        fn download_handler(&self) -> Option<DownloadHandler> {
            Some(Downloads::new())
        }
    }
}

wrap_display_handler! {
    struct Display {}

    impl DisplayHandler {
        fn on_address_change(&self, browser: Option<&mut Browser>, frame: Option<&mut Frame>, url: Option<&CefString>) {
            let (Some(b), Some(f), Some(url)) = (browser, frame, url) else { return };
            if f.is_main() != 1 {
                return;
            }
            let Some(id) = tab_of(b) else { return };
            let url = url.to_string();
            let current = with(|ui| {
                if let Some(t) = ui.tabs.iter_mut().find(|t| t.id == id) {
                    t.url = url.clone();
                }
                (ui.current == id).then(|| ui.address.clone())
            })
            .flatten();
            if let Some(address) = current {
                if address.has_focus() == 0 {
                    address.set_text(Some(&cs(&shown_address(&url))));
                }
            }
        }

        fn on_title_change(&self, browser: Option<&mut Browser>, title: Option<&CefString>) {
            let (Some(b), Some(title)) = (browser, title) else { return };
            let Some(id) = tab_of(b) else { return };
            let title = title.to_string();
            let found = with(|ui| {
                let t = ui.tabs.iter_mut().find(|t| t.id == id)?;
                t.title = title.clone();
                Some((t.button.clone(), t.url.clone(), ui.current == id, ui.window.clone(), ui.strip.clone()))
            })
            .flatten();
            let Some((button, url, current, window, strip)) = found else { return };
            let short: String = if title.chars().count() > 28 { title.chars().take(27).chain(['…']).collect() } else { title.clone() };
            button.set_text(Some(&cs(if short.is_empty() { "New tab" } else { &short })));
            button.set_tooltip_text(Some(&cs(&title)));
            strip.layout();
            if current {
                window.set_title(Some(&cs(&window_title(&title))));
            }
            if is_web(&url) && config_flag("save_history", false) {
                std::thread::spawn(move || {
                    let _ = core().set_title(url, title);
                });
            }
        }
    }
}

fn is_web(url: &str) -> bool {
    url.starts_with("https://") || url.starts_with("http://")
}

wrap_life_span_handler! {
    struct Life {}

    impl LifeSpanHandler {
        fn on_before_popup(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _popup_id: c_int,
            target_url: Option<&CefString>,
            _target_frame_name: Option<&CefString>,
            _target_disposition: WindowOpenDisposition,
            user_gesture: c_int,
            _popup_features: Option<&PopupFeatures>,
            _window_info: Option<&mut WindowInfo>,
            _client: Option<&mut Option<Client>>,
            _settings: Option<&mut BrowserSettings>,
            _extra_info: Option<&mut Option<DictionaryValue>>,
            _no_javascript_access: Option<&mut c_int>,
        ) -> c_int {
            // No windows of their own: a new tab, and only if the user
            // clicked for it (no pop-ups, no pop-unders).
            if user_gesture == 1 {
                if let Some(url) = target_url.map(|u| u.to_string()) {
                    if is_web(&url) {
                        later(move || open_tab(&url, true));
                    }
                }
            }
            1
        }

        fn on_after_created(&self, _browser: Option<&mut Browser>) {
            LIVE.with(|l| l.set(l.get() + 1));
        }

        fn on_before_close(&self, _browser: Option<&mut Browser>) {
            let left = LIVE.with(|l| {
                l.set(l.get().saturating_sub(1));
                l.get()
            });
            if left == 0 && CLOSING.with(|c| c.get()) {
                quit_message_loop();
            }
        }
    }
}

wrap_load_handler! {
    struct Load {}

    impl LoadHandler {
        fn on_loading_state_change(&self, browser: Option<&mut Browser>, is_loading: c_int, can_go_back: c_int, can_go_forward: c_int) {
            let Some(b) = browser else { return };
            let Some(id) = tab_of(b) else { return };
            let current = with(|ui| {
                if let Some(t) = ui.tabs.iter_mut().find(|t| t.id == id) {
                    t.loading = is_loading == 1;
                    t.can_back = can_go_back == 1;
                    t.can_forward = can_go_forward == 1;
                }
                ui.current == id
            })
            .unwrap_or(false);
            if current {
                refresh_buttons();
            }
        }

        fn on_load_end(&self, browser: Option<&mut Browser>, frame: Option<&mut Frame>, _http_status_code: c_int) {
            let (Some(b), Some(f)) = (browser, frame) else { return };
            if f.is_main() != 1 || !config_flag("save_history", false) {
                return;
            }
            let url = s(&f.url());
            if !is_web(&url) {
                return;
            }
            let title = tab_of(b).and_then(|id| with(|ui| ui.tabs.iter().find(|t| t.id == id).map(|t| t.title.clone())).flatten()).unwrap_or_default();
            std::thread::spawn(move || {
                let _ = core().record_visit(url, title);
            });
        }

        fn on_load_error(&self, _browser: Option<&mut Browser>, frame: Option<&mut Frame>, error_code: Errorcode, error_text: Option<&CefString>, failed_url: Option<&CefString>) {
            let Some(f) = frame else { return };
            if f.is_main() != 1 {
                return;
            }
            let code = sys::cef_errorcode_t::from(error_code);
            if code == sys::cef_errorcode_t::ERR_ABORTED {
                return;
            }
            let failed = failed_url.map(|u| u.to_string()).unwrap_or_default();
            // An address Wisp made secure (https://) that can't be reached so:
            // the user decides.
            let upgraded = UPGRADED.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|s| s.contains(&failed)).unwrap_or(false);
            if upgraded {
                let plain = format!("http://{}", failed.trim_start_matches("https://"));
                f.load_url(Some(&cs(&format!("wisp://insecure?url={}", encode(&plain)))));
                return;
            }
            let why = error_text.map(|t| t.to_string()).unwrap_or_default();
            let html = format!(
                "<!doctype html><meta charset=utf-8><title>Can't open the page</title>\
                 <style>:root{{color-scheme:light dark;font:15px/1.5 system-ui,'Segoe UI',sans-serif}}main{{max-width:640px;margin:48px auto;padding:0 20px}}</style>\
                 <main><h1 style='font-size:22px;font-weight:600'>Can't open the page</h1><p>{}</p><p style='opacity:.7'>{}</p></main>",
                esc(&failed),
                esc(&why)
            );
            f.load_url(Some(&cs(&format!("data:text/html;charset=utf-8,{}", encode(&html)))));
        }
    }
}

/// A frame, moved to the thread that answers a plugin's call and back (CEF's
/// objects are reference-counted across threads; this one is only used
/// again on the UI thread).
struct SendFrame(Frame);
unsafe impl Send for SendFrame {}

wrap_context_menu_handler! {
    struct PageMenu {}

    impl ContextMenuHandler {
        fn on_before_context_menu(&self, _browser: Option<&mut Browser>, _frame: Option<&mut Frame>, params: Option<&mut ContextMenuParams>, model: Option<&mut MenuModel>) {
            let (Some(params), Some(model)) = (params, model) else { return };
            let editable = params.is_editable() == 1;
            let link = !s(&params.link_url()).is_empty();
            let mut items = Vec::new();
            for p in crate::plugins::enabled() {
                for item in &p.menu {
                    let fits = item.contexts.iter().any(|c| match c.as_str() {
                        "editable" => editable,
                        "link" => link,
                        "page" => true,
                        _ => false,
                    });
                    if fits {
                        items.push((p.id.clone(), item.id.clone(), item.label.clone()));
                    }
                }
            }
            if items.is_empty() {
                return;
            }
            model.add_separator();
            let mut kept = Vec::new();
            for (i, (pid, iid, label)) in items.into_iter().enumerate() {
                model.add_item(CONTEXT_FIRST + i as i32, Some(&cs(&label)));
                kept.push((pid, iid));
            }
            CONTEXT_ITEMS.with(|c| *c.borrow_mut() = kept);
        }

        fn on_context_menu_command(&self, browser: Option<&mut Browser>, frame: Option<&mut Frame>, params: Option<&mut ContextMenuParams>, command_id: c_int, _event_flags: EventFlags) -> c_int {
            let Some(i) = command_id.checked_sub(CONTEXT_FIRST).filter(|i| *i >= 0) else { return 0 };
            let Some((plugin, item)) = CONTEXT_ITEMS.with(|c| c.borrow().get(i as usize).cloned()) else { return 0 };
            let (Some(frame), Some(params)) = (frame, params) else { return 1 };
            let tab = browser.and_then(|b| tab_of(b)).unwrap_or(0);
            let (page_url, page_title) = current_tab();
            let link = s(&params.link_url());
            let data = json!({
                "id": item,
                "tabId": tab,
                "pageUrl": page_url,
                "pageTitle": page_title,
                "linkUrl": if link.is_empty() { Json::Null } else { Json::String(link) },
                "mediaUrl": Json::Null,
            })
            .to_string();
            emit(frame, &plugin, "context-menu", &data);
            1
        }
    }
}

wrap_resource_request_handler! {
    struct Blocking {
        // The origin that asks, as Chromium knows it ("null" if it's hidden).
        initiator: String,
    }

    impl ResourceRequestHandler {
        fn on_before_resource_load(&self, browser: Option<&mut Browser>, frame: Option<&mut Frame>, request: Option<&mut Request>, _callback: Option<&mut Callback>) -> ReturnValue {
            let Some(r) = request else { return ReturnValue::CONTINUE };
            let url = s(&r.url());
            if local_refused(&url, &self.initiator, browser, r.resource_type()) {
                return ReturnValue::CANCEL;
            }
            let page = frame.map(|f| s(&f.url())).filter(|u| !u.is_empty()).unwrap_or_else(|| s(&r.first_party_for_cookies()));
            // A form sent to an http:// address goes to the https:// one, with
            // what's in it.
            if r.resource_type() == ResourceType::MAIN_FRAME
                && s(&r.method()) != "GET"
                && let Some(secure) = FORMS.lock().unwrap_or_else(|e| e.into_inner()).remove(&url)
            {
                r.set_url(Some(&cs(&secure)));
                return ReturnValue::CONTINUE;
            }
            if crate::plugins::blocked(&url, &page, r.resource_type()) {
                ReturnValue::CANCEL
            } else {
                ReturnValue::CONTINUE
            }
        }

        fn on_resource_redirect(&self, browser: Option<&mut Browser>, _frame: Option<&mut Frame>, request: Option<&mut Request>, _response: Option<&mut Response>, new_url: Option<&mut CefString>) {
            // A site can't send a request on to the local network either.
            let (Some(r), Some(to)) = (request, new_url) else { return };
            if local_refused(&to.to_string(), &self.initiator, browser, r.resource_type()) {
                *to = cs(NOWHERE);
            }
        }
    }
}

/// An address that can't exist, for a redirect that's refused.
const NOWHERE: &str = "https://refused.invalid/";

/// Whether a request is refused because it's for this computer or the local
/// network and comes from a page that isn't on them (a site finding out
/// which apps you run, or reaching your router). A page itself may be opened
/// there: the address bar goes anywhere, as on desktop.
fn local_refused(url: &str, initiator: &str, browser: Option<&mut Browser>, kind: ResourceType) -> bool {
    if kind == ResourceType::MAIN_FRAME || kind == ResourceType::NAVIGATION_PRELOAD_MAIN_FRAME {
        return false;
    }
    let page = browser.and_then(|b| b.main_frame()).map(|f| s(&f.url())).unwrap_or_default();
    wisp_ffi::blocks_local_request(url, initiator, &page)
}

wrap_request_context_handler! {
    // Requests no tab makes: service workers' (which have an initiator),
    // and Wisp's own (which have none, and are left alone).
    pub struct TablessRequests {}

    impl RequestContextHandler {
        fn resource_request_handler(&self, _browser: Option<&mut Browser>, _frame: Option<&mut Frame>, _request: Option<&mut Request>, _is_navigation: c_int, _is_download: c_int, request_initiator: Option<&CefString>, _disable_default_handling: Option<&mut c_int>) -> Option<ResourceRequestHandler> {
            let initiator = request_initiator.map(|i| i.to_string()).filter(|i| !i.is_empty())?;
            Some(Tabless::new(initiator))
        }
    }
}

wrap_resource_request_handler! {
    struct Tabless {
        initiator: String,
    }

    impl ResourceRequestHandler {
        fn on_before_resource_load(&self, _browser: Option<&mut Browser>, _frame: Option<&mut Frame>, request: Option<&mut Request>, _callback: Option<&mut Callback>) -> ReturnValue {
            let Some(r) = request else { return ReturnValue::CONTINUE };
            if local_refused(&s(&r.url()), &self.initiator, None, r.resource_type()) { ReturnValue::CANCEL } else { ReturnValue::CONTINUE }
        }

        fn on_resource_redirect(&self, _browser: Option<&mut Browser>, _frame: Option<&mut Frame>, request: Option<&mut Request>, _response: Option<&mut Response>, new_url: Option<&mut CefString>) {
            let (Some(r), Some(to)) = (request, new_url) else { return };
            if local_refused(&to.to_string(), &self.initiator, None, r.resource_type()) {
                *to = cs(NOWHERE);
            }
        }
    }
}

wrap_request_handler! {
    struct Navigation {}

    impl RequestHandler {
        fn on_before_browse(&self, _browser: Option<&mut Browser>, frame: Option<&mut Frame>, request: Option<&mut Request>, _user_gesture: c_int, _is_redirect: c_int) -> c_int {
            let (Some(f), Some(r)) = (frame, request) else { return 0 };
            if f.is_main() != 1 {
                return 0;
            }
            let url = s(&r.url());
            let host = host_of(&url);
            if (host == "onion" || host.ends_with(".onion")) && !matches!(host::route(), host::Route::Tor(_)) {
                let frame = f.clone();
                let html = "<!doctype html><meta charset=utf-8><title>Needs Tor</title><style>:root{color-scheme:light dark;font:15px/1.5 system-ui,'Segoe UI',sans-serif}main{max-width:640px;margin:48px auto;padding:0 20px}</style><main><h1 style='font-size:22px;font-weight:600'>This address needs Tor</h1><p>.onion addresses only open through Tor: ☰ → Privacy &amp; security → Through Tor, then start Wisp again.</p></main>";
                later(move || frame.load_url(Some(&cs(&format!("data:text/html;charset=utf-8,{}", encode(html))))));
                return 1;
            }
            // A form being sent isn't started over: that would send it without
            // what's in it (uploads arrived empty). One to an http:// address is
            // moved to the https:// one where requests are handled.
            if s(&r.method()) != "GET" {
                if let Some(secure) = secure_address(&url) {
                    FORMS.lock().unwrap_or_else(|e| e.into_inner()).insert(url, secure);
                }
                return 0;
            }
            let mut target = secure_address(&url);
            if config_flag("strip_tracking_params", true) {
                let from = target.clone().unwrap_or_else(|| url.clone());
                if let Some(clean) = wisp_ffi::strip_tracking(from) {
                    target = Some(clean);
                }
            }
            match target {
                Some(to) if to != url => {
                    let frame = f.clone();
                    later(move || frame.load_url(Some(&cs(&to))));
                    1
                }
                _ => 0,
            }
        }

        fn resource_request_handler(&self, _browser: Option<&mut Browser>, _frame: Option<&mut Frame>, _request: Option<&mut Request>, _is_navigation: c_int, _is_download: c_int, request_initiator: Option<&CefString>, _disable_default_handling: Option<&mut c_int>) -> Option<ResourceRequestHandler> {
            Some(Blocking::new(request_initiator.map(|i| i.to_string()).unwrap_or_default()))
        }

        fn on_open_urlfrom_tab(&self, _browser: Option<&mut Browser>, _frame: Option<&mut Frame>, target_url: Option<&CefString>, _target_disposition: WindowOpenDisposition, _user_gesture: c_int) -> c_int {
            // Ctrl+click, middle click: a new tab, behind the current one.
            if let Some(url) = target_url.map(|u| u.to_string()) {
                later(move || open_tab(&url, false));
            }
            1
        }
    }
}

#[cfg(windows)]
type OsEvent = sys::MSG;
#[cfg(not(windows))]
type OsEvent = sys::XEvent;

wrap_keyboard_handler! {
    struct Keys {}

    impl KeyboardHandler {
        fn on_pre_key_event(&self, _browser: Option<&mut Browser>, event: Option<&KeyEvent>, _os_event: Option<&mut OsEvent>, _is_keyboard_shortcut: Option<&mut c_int>) -> c_int {
            event.map(|e| shortcut(e) as c_int).unwrap_or(0)
        }
    }
}

// ---- downloads ----

fn downloads_folder() -> String {
    let set = config_str("download_dir");
    if !set.is_empty() {
        return set;
    }
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).unwrap_or_default();
    std::path::PathBuf::from(home).join("Downloads").to_string_lossy().into_owned()
}

/// A file name that stays in the folder it's saved to.
fn safe_name(name: &str) -> String {
    let n: String = name
        .chars()
        .map(|c| if c.is_control() || "<>:\"/\\|?*".contains(c) { '_' } else { c })
        .collect();
    let n = n.trim().trim_matches('.').to_string();
    if n.is_empty() { "download".into() } else { n }
}

wrap_download_handler! {
    struct Downloads {}

    impl DownloadHandler {
        fn can_download(&self, _browser: Option<&mut Browser>, _url: Option<&CefString>, _request_method: Option<&CefString>) -> c_int {
            1
        }

        fn on_before_download(&self, _browser: Option<&mut Browser>, item: Option<&mut DownloadItem>, suggested_name: Option<&CefString>, callback: Option<&mut BeforeDownloadCallback>) -> c_int {
            let (Some(item), Some(cb)) = (item, callback) else { return 0 };
            let name = safe_name(&suggested_name.map(|n| n.to_string()).unwrap_or_default());
            let path = std::path::Path::new(&downloads_folder()).join(&name).to_string_lossy().into_owned();
            DOWNLOAD_LIST.lock().unwrap_or_else(|e| e.into_inner()).push(Download {
                id: item.id(),
                name,
                path: path.clone(),
                percent: 0,
                done: false,
                failed: false,
            });
            // Where it goes is always asked: nothing is saved unasked.
            cb.cont(Some(&cs(&path)), 1);
            later(show_downloads_button);
            1
        }

        fn on_download_updated(&self, _browser: Option<&mut Browser>, item: Option<&mut DownloadItem>, _callback: Option<&mut DownloadItemCallback>) {
            let Some(item) = item else { return };
            let id = item.id();
            {
                let mut list = DOWNLOAD_LIST.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(d) = list.iter_mut().find(|d| d.id == id) {
                    d.percent = item.percent_complete();
                    d.done = item.is_complete() == 1;
                    d.failed = item.is_canceled() == 1 || item.is_interrupted() == 1;
                    let full = s(&item.full_path());
                    if !full.is_empty() {
                        d.path = full;
                    }
                }
            }
            later(show_downloads_button);
        }
    }
}

fn show_downloads_button() {
    let (running, total) = {
        let list = DOWNLOAD_LIST.lock().unwrap_or_else(|e| e.into_inner());
        (list.iter().filter(|d| !d.done && !d.failed).count(), list.len())
    };
    with(|ui| {
        ui.downloads.set_visible((total > 0) as c_int);
        ui.downloads.set_text(Some(&cs(&if running > 0 { format!("↓ {running}") } else { "↓".to_string() })));
        ui.window.layout();
    });
}

/// wisp://downloads
pub fn downloads_page() -> String {
    let list = DOWNLOAD_LIST.lock().unwrap_or_else(|e| e.into_inner());
    let mut body = String::new();
    if list.is_empty() {
        body.push_str("<p>Nothing downloaded since Wisp started.</p>");
    } else {
        body.push_str("<ol>");
        for d in list.iter().rev() {
            let state = if d.failed {
                "stopped".to_string()
            } else if d.done {
                "done".to_string()
            } else {
                format!("{}%", d.percent.max(0))
            };
            body.push_str(&format!("<li>{} <small>{} · {}</small></li>", esc(&d.name), esc(&state), esc(&d.path)));
        }
        body.push_str("</ol>");
    }
    format!(
        "<!doctype html><html><head><meta charset=utf-8><title>Downloads</title><style>:root{{color-scheme:light dark;font:15px/1.5 system-ui,'Segoe UI',sans-serif}}main{{max-width:720px;margin:32px auto;padding:0 20px}}ol{{padding:0;list-style:none}}li{{padding:6px 0;border-bottom:1px solid #8883}}small{{display:block;opacity:.6}}</style></head><body><main><h1 style='font-size:22px;font-weight:600'>Downloads</h1>{body}</main></body></html>"
    )
}
