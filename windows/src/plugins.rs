//! Wisp's plugins on Windows, run as the other Wisps run them: each
//! plugin's scripts with the `wisp` API, its style sheets, its blockers, and
//! its pages at wisp-plugin://<id>/<file>. Calls that keep data go to
//! wisp-core, which scopes them by the address of the frame that asked, as
//! Chromium reports it (never what the page says).
//!
//! Chromium (CEF) has no separate script worlds for an embedder, as WebKit
//! has: a plugin's scripts run beside the page's. So the `wisp` API is
//! never a global: each plugin's scripts get it as an argument, from a
//! function made before any of the page's own scripts run, and the way to
//! Wisp (a native function) is only ever held inside that function. A page
//! can't call a plugin's API, and Wisp checks every call against the frame's
//! address (the plugin must run there) all the same.
//!
//! What a plugin's script is handed, though, a page can get at: it can swap
//! the built-ins (`Array.prototype.map`...) the script handles it with. So
//! in a web page a script is only answered what that page may know: no
//! saved logins (they're picked in Wisp's own menu, see `logins`), and no
//! other site's blocked elements.
//!
//! VidGrab, which runs a program on the computer, isn't among them.

use crate::host::{self, core};
use cef::*;
use serde_json::{Value as Json, json};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

pub struct Script {
    pub matches: Vec<String>,
    pub excludes: Vec<String>,
    pub js: Vec<String>,
    pub css: Vec<String>,
    pub at_start: bool,
    pub all_frames: bool,
    pub page_world: bool,
}

pub struct Action {
    pub id: String,
    pub label: String,
    pub icon: String,
    pub page: Option<String>,
    pub shortcut: Option<String>,
}

pub struct MenuItem {
    pub id: String,
    pub label: String,
    pub contexts: Vec<String>,
}

pub struct FilterList {
    pub name: String,
    pub url: String,
    pub refresh_days: u64,
}

pub struct Plugin {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub toolbar: bool,
    pub permissions: Vec<String>,
    pub dir: PathBuf,
    pub scripts: Vec<Script>,
    pub actions: Vec<Action>,
    pub menu: Vec<MenuItem>,
    pub blocklists: Vec<String>,
    pub filter_lists: Vec<FilterList>,
}

impl Plugin {
    /// A file of the plugin, never outside its folder.
    pub fn file(&self, path: &str) -> Option<PathBuf> {
        let clean: Vec<&str> = path.split(['/', '\\']).filter(|p| !p.is_empty() && *p != "." && *p != "..").collect();
        if clean.is_empty() || clean.iter().any(|p| p.contains(':')) {
            return None;
        }
        let mut f = self.dir.clone();
        for p in clean {
            f.push(p);
        }
        Some(f)
    }

    pub fn read(&self, path: &str) -> Option<String> {
        self.file(path).and_then(|f| std::fs::read_to_string(f).ok())
    }

    pub fn page_url(&self, page: &str) -> String {
        format!("wisp-plugin://{}/{}", self.id, page.trim_start_matches('/'))
    }

    /// Whether the plugin's own scripts (with the API) run at `url`.
    pub fn runs_at(&self, url: &str) -> bool {
        url.starts_with(&format!("wisp-plugin://{}/", self.id))
            || self.scripts.iter().any(|s| !s.page_world && !s.js.is_empty() && matches(&s.matches, &s.excludes, url))
    }
}

fn strings(v: &Json) -> Vec<String> {
    v.as_array().map(|a| a.iter().filter_map(|s| s.as_str().map(String::from)).collect()).unwrap_or_default()
}

fn load_plugin(dir: &Path, info: &wisp_ffi::PluginInfo) -> Option<Plugin> {
    let m: Json = serde_json::from_slice(&std::fs::read(dir.join("plugin.json")).ok()?).ok()?;
    let scripts = m["content_scripts"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|s| Script {
                    matches: strings(&s["matches"]),
                    excludes: strings(&s["exclude_matches"]),
                    js: strings(&s["js"]),
                    css: strings(&s["css"]),
                    at_start: s["run_at"].as_str() == Some("document_start"),
                    all_frames: s["all_frames"].as_bool().unwrap_or(false),
                    page_world: s["world"].as_str() == Some("page"),
                })
                .collect()
        })
        .unwrap_or_default();
    let actions = m["actions"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| {
                    Some(Action {
                        id: x["id"].as_str()?.to_string(),
                        label: x["label"].as_str().unwrap_or("").to_string(),
                        icon: x["icon"].as_str().unwrap_or("").to_string(),
                        page: x["page"].as_str().or(x["popup"].as_str()).map(String::from),
                        shortcut: x["shortcut"].as_str().map(String::from),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let menu = m["context_menu"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| {
                    Some(MenuItem {
                        id: x["id"].as_str()?.to_string(),
                        label: x["label"].as_str().unwrap_or("").to_string(),
                        contexts: strings(&x["contexts"]),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let filter_lists = m["filter_lists"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| {
                    Some(FilterList {
                        name: x["name"].as_str()?.to_string(),
                        url: x["url"].as_str()?.to_string(),
                        refresh_days: x["refresh_days"].as_u64().unwrap_or(4),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    Some(Plugin {
        id: info.id.clone(),
        name: info.name.clone(),
        enabled: info.enabled,
        toolbar: info.toolbar,
        permissions: info.permissions.clone(),
        dir: dir.to_path_buf(),
        scripts,
        actions,
        menu,
        blocklists: strings(&m["blocklists"]),
        filter_lists,
    })
}

static PLUGINS: RwLock<Vec<Arc<Plugin>>> = RwLock::new(Vec::new());

/// The plugins, as the core has them. Those that start programs
/// (`native`) or run in the background aren't hosted on Windows.
pub fn load() {
    let base = host::plugin_dir();
    let infos = core().plugins().unwrap_or_default();
    let list: Vec<Arc<Plugin>> = infos
        .iter()
        .filter(|i| !i.permissions.iter().any(|p| p == "native"))
        .filter_map(|i| load_plugin(&base.join(&i.id), i).map(Arc::new))
        .collect();
    *PLUGINS.write().unwrap_or_else(|e| e.into_inner()) = list;
    rebuild_blocker();
    fetch_filter_lists();
}

pub fn all() -> Vec<Arc<Plugin>> {
    PLUGINS.read().unwrap_or_else(|e| e.into_inner()).clone()
}

pub fn get(id: &str) -> Option<Arc<Plugin>> {
    all().into_iter().find(|p| p.id == id)
}

pub fn enabled() -> Vec<Arc<Plugin>> {
    all().into_iter().filter(|p| p.enabled).collect()
}

pub fn set_enabled(id: &str, on: bool) -> Result<(), String> {
    core().set_plugin_enabled(id.to_string(), on).map_err(|e| e.to_string())?;
    load();
    Ok(())
}

// ---- match patterns ----

/// A regular expression for a match pattern (`*://*/*`, `<all_urls>`,
/// `https://www.youtube.com/*`, `wisp-plugin://passwords/*`).
fn pattern_regex(p: &str) -> String {
    if p == "<all_urls>" {
        return "^(https?|wisp-plugin)://".into();
    }
    let mut out = String::from("^");
    let (scheme, rest) = p.split_once("://").unwrap_or(("", p));
    out.push_str(&if scheme == "*" { "https?".to_string() } else { regex::escape(scheme) });
    out.push_str("://");
    for c in rest.chars() {
        if c == '*' {
            out.push_str(".*");
        } else {
            out.push_str(&regex::escape(&c.to_string()));
        }
    }
    out.push('$');
    out
}

pub fn matches(include: &[String], exclude: &[String], url: &str) -> bool {
    let test = |p: &String| regex::Regex::new(&pattern_regex(p)).map(|r| r.is_match(url)).unwrap_or(false);
    include.iter().any(test) && !exclude.iter().any(test)
}

// ---- what the renderer is given ----

/// The prelude: a function given the native call, answering with the
/// plugin's `wisp` API. Made when the page's script context is, before any
/// of the page's scripts: what it keeps of the page's built-ins is the
/// real thing.
fn prelude(p: &Plugin) -> String {
    let meta = json!({ "id": p.id, "name": p.name }).to_string();
    // Saved logins stay with Wisp: see `logins`.
    let logins = if p.id == "passwords" {
        r#"logins: freeze({
      pick: (field) => call("logins.pick", field),
      typed: (login) => call("logins.typed", login),
      user: (user) => call("logins.user", { user }),
      check: (empty) => call("logins.check", { empty }),
    }),
    "#
    } else {
        ""
    };
    format!(
        r#"(function (native) {{
  "use strict";
  const apply = Reflect.apply, freeze = Object.freeze, stringify = JSON.stringify, parse = JSON.parse;
  const P = Promise, E = Error, M = Map, mget = M.prototype.get, mset = M.prototype.set, mdel = M.prototype.delete;
  const push = Array.prototype.push;
  const pending = new M();
  // (Not from 1: an answer meant for the page before is no call of this one's.)
  let next = 1 + Math.floor(Math.random() * 1e9);
  const call = (op, args = {{}}) => new P((resolve, reject) => {{
    const id = next++;
    apply(mset, pending, [id, {{ resolve, reject }}]);
    native(op, stringify(args), id);
  }});
  const listeners = {{ __proto__: null }};
  const handlers = [];
  native("__register", "", 0,
    (id, ok, payload) => {{
      const p = apply(mget, pending, [id]);
      if (!p) return;
      apply(mdel, pending, [id]);
      if (ok) p.resolve(payload === "" ? null : parse(payload)); else p.reject(new E(payload));
    }},
    (type, data) => {{
      const list = listeners[type] || [];
      for (let i = 0; i < list.length; i++) {{ try {{ list[i](parse(data)); }} catch (e) {{}} }}
    }});
  const store = (prefix) => freeze({{
    get: (key) => call(prefix + ".get", {{ key }}),
    set: (key, value) => call(prefix + ".set", {{ key, value }}),
    remove: (key) => call(prefix + ".remove", {{ key }}),
    keys: () => call(prefix + ".keys"),
  }});
  const no = (what) => () => P.reject(new E(what + " isn't available on this system"));
  return freeze({{
    plugin: freeze({meta}),
    browser: freeze({{ gpuCompositing: true }}),
    storage: store("storage"),
    session: store("session"),
    sync: freeze({{
      list: (prefix) => call("sync.list", {{ prefix }}),
      add: (entry) => call("sync.add", {{ entry }}),
      update: (id, fields) => call("sync.update", {{ id, fields }}),
      remove: (id) => call("sync.remove", {{ id }}),
      move: (id, target, after = false) => call("sync.move", {{ id, target, after }}),
      status: () => call("sync.status"),
    }}),
    runtime: freeze({{ sendMessage: no("runtime.sendMessage"), broadcast: (message) => call("runtime.broadcast", {{ message }}) }}),
    onMessage: (fn) => {{ apply(push, handlers, [fn]); }},
    native: freeze({{ post: no("native"), close: no("native") }}),
    action: freeze({{ setBadge: () => P.resolve(null) }}),
    downloads: freeze({{ start: (url) => call("downloads.start", {{ url }}) }}),
    cookies: freeze({{ netscape: no("cookies.netscape") }}),
    openPath: no("openPath"),
    clipboard: freeze({{ write: (text, {{ secret = false }} = {{}}) => call("clipboard.write", {{ text: String(text), secret: !!secret }}) }}),
    tabs: freeze({{
      open: (url) => call("tabs.open", {{ url }}),
      current: () => call("tabs.current"),
      go: (url) => call("tabs.go", {{ url }}),
    }}),
    notify: (title, body = "") => call("notify", {{ title, body }}),
    {logins}log: (...parts) => call("log", {{ message: parts.map(String).join(" ") }}),
    on: (type, fn) => {{ apply(push, listeners[type] = listeners[type] || [], [fn]); }},
  }});
}})"#
    )
}

/// What every renderer is given (as JSON): each enabled plugin's prelude,
/// and its scripts and styles with where they run.
pub fn renderer_payload() -> String {
    let list: Vec<Json> = enabled()
        .iter()
        .map(|p| {
            let scripts: Vec<Json> = p
                .scripts
                .iter()
                .map(|s| {
                    let js: Vec<String> = s.js.iter().filter_map(|f| p.read(f)).collect();
                    let css: Vec<String> = s.css.iter().filter_map(|f| p.read(f)).collect();
                    json!({
                        "matches": s.matches.iter().map(|m| pattern_regex(m)).collect::<Vec<_>>(),
                        "excludes": s.excludes.iter().map(|m| pattern_regex(m)).collect::<Vec<_>>(),
                        "js": js.join("\n;\n"),
                        "css": css.join("\n"),
                        "start": s.at_start,
                        "all_frames": s.all_frames,
                        "page": s.page_world,
                    })
                })
                .collect();
            json!({ "id": p.id, "prelude": prelude(p), "scripts": scripts, "own": format!("wisp-plugin://{}/", p.id) })
        })
        .collect();
    Json::Array(list).to_string()
}

// ---- calls from plugins ----

/// A page's host as the Element Blocker keys its rules (its `site`).
fn blocker_site(page: &str) -> Option<String> {
    let host = wisp_ffi::login_host(page)?;
    let (bare, port) = host.rsplit_once(':').unwrap_or((&host, ""));
    let has_port = !port.is_empty() && port.chars().all(|c| c.is_ascii_digit()) && (!bare.contains(':') || bare.ends_with(']'));
    Some(if has_port { bare.to_string() } else { host })
}

/// The Element Blocker's rules in a web page: only its own site's are
/// answered, and only those can be changed. The others would tell the page
/// where else you've been.
fn own_rules(p: &Plugin, op: &str, args: &str, page: &str) -> Result<String, String> {
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let args: Json = serde_json::from_str(args).unwrap_or(Json::Null);
    let site = blocker_site(page).ok_or("not a web page")?;
    if args["key"] != "rules" {
        return Err("not in a web page".into());
    }
    let ask = |op: &str, args: Json| {
        core().plugin_call(p.id.clone(), op.into(), args.to_string(), Some(page.to_string()), false).map_err(|e| e.to_string())
    };
    let all = ask("storage.get", json!({ "key": "rules" }))?.and_then(|t| serde_json::from_str::<Json>(&t).ok()).unwrap_or_default();
    let mut all = all.as_object().cloned().unwrap_or_default();
    match op {
        "storage.get" => Ok(json!({ site.clone(): all.get(&site).cloned().unwrap_or_else(|| json!([])) }).to_string()),
        "storage.set" => {
            match args["value"].get(&site) {
                Some(rules) => all.insert(site, rules.clone()),
                None => all.remove(&site),
            };
            ask("storage.set", json!({ "key": "rules", "value": all })).map(|_| String::new())
        }
        _ => Err("not in a web page".into()),
    }
}

/// A call from plugin `id`'s scripts in a frame at `page` (`main_frame`: the
/// page itself) of the tab with `browser`. The answer is JSON (empty for
/// none), or what went wrong.
pub fn call(id: &str, op: &str, args: &str, page: &str, main_frame: bool, browser: i32) -> Result<String, String> {
    let p = get(id).filter(|p| p.enabled).ok_or_else(|| format!("no plugin '{id}' is enabled"))?;
    if !p.runs_at(page) {
        return Err("this plugin doesn't run on this page".into());
    }
    let own = page.starts_with(&format!("wisp-plugin://{}/", p.id));
    if !own && p.id == "passwords" {
        return match op {
            "log" => Ok(String::new()),
            _ => crate::logins::call(op, args, page, main_frame, browser),
        };
    }
    if !own && p.id == "element-blocker" && op.starts_with("storage.") {
        return own_rules(&p, op, args, page);
    }
    match core().plugin_call(p.id.clone(), op.to_string(), args.to_string(), Some(page.to_string()), own) {
        Ok(Some(v)) => Ok(if v == "null" { String::new() } else { v }),
        Ok(None) => host_call(&p, op, args),
        Err(e) => Err(e.to_string()),
    }
}

fn host_call(p: &Plugin, op: &str, args: &str) -> Result<String, String> {
    let args: Json = serde_json::from_str(args).unwrap_or(Json::Null);
    let need = |perm: &str| {
        if p.permissions.iter().any(|x| x == perm) {
            Ok(())
        } else {
            Err(format!("plugin '{}' lacks the \"{perm}\" permission", p.id))
        }
    };
    let web = |key: &str| -> Result<String, String> {
        let u = args[key].as_str().unwrap_or("");
        if u.starts_with("https://") || u.starts_with("http://") { Ok(u.to_string()) } else { Err(format!("{op} only accepts http(s) URLs")) }
    };
    match op {
        "tabs.open" => {
            need("tabs")?;
            let u = args["url"].as_str().unwrap_or("").to_string();
            let own = u.starts_with(&format!("wisp-plugin://{}/", p.id));
            if !own && !u.starts_with("https://") && !u.starts_with("http://") {
                return Err("tabs.open only accepts http(s) URLs and the plugin's own pages".into());
            }
            crate::to_ui(move || crate::ui::open_url(&u, own));
            Ok(String::new())
        }
        "tabs.go" => {
            need("tabs")?;
            let u = web("url")?;
            crate::to_ui(move || crate::ui::go_url(&u));
            Ok(String::new())
        }
        "tabs.current" => {
            need("tabs")?;
            let (tx, rx) = std::sync::mpsc::channel();
            crate::to_ui(move || {
                let _ = tx.send(crate::ui::current_tab());
            });
            let (url, title) = rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap_or_default();
            Ok(json!({ "url": url, "title": title }).to_string())
        }
        "clipboard.write" => {
            need("clipboard")?;
            let text = args["text"].as_str().unwrap_or("").to_string();
            crate::to_ui(move || crate::ui::copy(&text));
            Ok(String::new())
        }
        "notify" => {
            need("notifications")?;
            let title = args["title"].as_str().unwrap_or(&p.name).to_string();
            crate::to_ui(move || crate::ui::notify_text(&title));
            Ok(String::new())
        }
        "downloads.start" => {
            need("downloads")?;
            let u = web("url")?;
            crate::to_ui(move || crate::ui::download(&u));
            Ok(String::new())
        }
        "runtime.broadcast" | "log" => Ok(String::new()),
        _ => Err(format!("unknown wisp API call \"{op}\"")),
    }
}

// ---- blockers ----

/// A plugin's own WebKit content-blocker rules (its `blocklists`).
struct WebKitRule {
    filter: regex::Regex,
    third_party_only: bool,
    first_party_only: bool,
    types: Vec<String>,
    allow: bool,
}

struct PluginBlocker {
    rules: Vec<WebKitRule>,
    lists: Vec<adblock::Engine>,
}

static BLOCKERS: RwLock<Vec<PluginBlocker>> = RwLock::new(Vec::new());
/// Filter lists downloaded (or read from the cache), by plugin and list.
static LIST_TEXT: Mutex<Vec<(String, String, String)>> = Mutex::new(Vec::new());

fn webkit_rules(json_text: &str) -> Vec<WebKitRule> {
    let Ok(Json::Array(rules)) = serde_json::from_str::<Json>(json_text) else { return Vec::new() };
    rules
        .iter()
        .filter_map(|r| {
            let t = &r["trigger"];
            let action = r["action"]["type"].as_str()?;
            let allow = match action {
                "block" => false,
                "ignore-previous-rules" => true,
                _ => return None,
            };
            let case = t["url-filter-is-case-sensitive"].as_bool().unwrap_or(false);
            let filter = regex::RegexBuilder::new(t["url-filter"].as_str()?).case_insensitive(!case).build().ok()?;
            let load = strings(&t["load-type"]);
            Some(WebKitRule {
                filter,
                third_party_only: load.iter().any(|l| l == "third-party"),
                first_party_only: load.iter().any(|l| l == "first-party"),
                types: strings(&t["resource-type"]),
                allow,
            })
        })
        .collect()
}

fn rebuild_blocker() {
    let texts = LIST_TEXT.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let built: Vec<PluginBlocker> = enabled()
        .iter()
        .filter(|p| !p.blocklists.is_empty() || !p.filter_lists.is_empty())
        .map(|p| {
            let rules = p.blocklists.iter().filter_map(|f| p.read(f)).flat_map(|t| webkit_rules(&t)).collect();
            let lists = texts
                .iter()
                .filter(|(id, _, _)| id == &p.id)
                .map(|(_, _, text)| {
                    let mut set = adblock::lists::FilterSet::new(false);
                    set.add_filter_list(text.clone(), Default::default());
                    adblock::Engine::new_with_filter_set(set)
                })
                .collect();
            PluginBlocker { rules, lists }
        })
        .collect();
    *BLOCKERS.write().unwrap_or_else(|e| e.into_inner()) = built;
}

/// The WebKit name of a request's kind.
fn webkit_type(t: ResourceType) -> &'static str {
    match t {
        ResourceType::IMAGE | ResourceType::FAVICON => "image",
        ResourceType::STYLESHEET => "style-sheet",
        ResourceType::SCRIPT | ResourceType::WORKER | ResourceType::SHARED_WORKER | ResourceType::SERVICE_WORKER => "script",
        ResourceType::FONT_RESOURCE => "font",
        ResourceType::MEDIA => "media",
        ResourceType::PING | ResourceType::CSP_REPORT => "ping",
        ResourceType::XHR => "raw",
        ResourceType::SUB_FRAME => "document",
        _ => "other",
    }
}

/// Its name for adblock lists.
fn list_type(t: ResourceType) -> &'static str {
    match t {
        ResourceType::IMAGE | ResourceType::FAVICON => "image",
        ResourceType::STYLESHEET => "stylesheet",
        ResourceType::SCRIPT | ResourceType::WORKER | ResourceType::SHARED_WORKER | ResourceType::SERVICE_WORKER => "script",
        ResourceType::FONT_RESOURCE => "font",
        ResourceType::MEDIA => "media",
        ResourceType::PING | ResourceType::CSP_REPORT => "ping",
        ResourceType::XHR => "xmlhttprequest",
        ResourceType::SUB_FRAME => "subdocument",
        _ => "other",
    }
}

/// Whether a request (never a page itself) is blocked by an enabled
/// plugin. `page` is the address of the page it's for.
pub fn blocked(url: &str, page: &str, kind: ResourceType) -> bool {
    if kind == ResourceType::MAIN_FRAME || !(url.starts_with("http://") || url.starts_with("https://") || url.starts_with("ws")) {
        return false;
    }
    let source = if page.starts_with("http") { page } else { url };
    let Ok(request) = adblock::request::Request::new(url, source, list_type(kind), "GET") else { return false };
    let third = request.is_third_party;
    let wk = webkit_type(kind);
    let blockers = BLOCKERS.read().unwrap_or_else(|e| e.into_inner());
    for b in blockers.iter() {
        let mut block = false;
        for r in &b.rules {
            if (r.third_party_only && !third) || (r.first_party_only && third) {
                continue;
            }
            if !r.types.is_empty() && !r.types.iter().any(|t| t == wk) {
                continue;
            }
            if r.filter.is_match(url) {
                block = !r.allow;
            }
        }
        if block || b.lists.iter().any(|e| e.check_network_request(&request).should_block()) {
            return true;
        }
    }
    false
}

// ---- filter lists ----

fn lists_dir() -> PathBuf {
    host::dirs().cache.join("filter-lists")
}

fn list_base(p: &str, name: &str) -> String {
    let clean: String = name.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' }).collect();
    format!("{p}-{clean}")
}

/// The enabled plugins' filter lists: from the cache, then (if they're
/// older than the plugin asks for) from where the plugin says, through the
/// same route as pages. Desktop Wisp's rules: after a failed download not
/// again on every start, but after an hour, then two, four...
fn fetch_filter_lists() {
    static STARTED: OnceLock<()> = OnceLock::new();
    let first = STARTED.set(()).is_ok();
    let dir = lists_dir();
    let _ = std::fs::create_dir_all(&dir);
    let mut changed = false;
    for p in enabled() {
        for list in &p.filter_lists {
            let base = list_base(&p.id, &list.name);
            let have = LIST_TEXT.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|(id, n, _)| *id == p.id && *n == list.name);
            let path = dir.join(format!("{base}.txt"));
            if !have {
                if let Ok(text) = std::fs::read_to_string(&path) {
                    LIST_TEXT.lock().unwrap_or_else(|e| e.into_inner()).push((p.id.clone(), list.name.clone(), text));
                    changed = true;
                }
            }
            let age = std::fs::metadata(&path).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
            if age.is_some_and(|a| a.as_secs() < list.refresh_days * 86_400) {
                continue;
            }
            let failed = dir.join(format!("{base}.failed"));
            let failures: u32 = std::fs::read_to_string(&failed).ok().and_then(|t| t.trim().parse().ok()).unwrap_or(0);
            let since = std::fs::metadata(&failed).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
            if let Some(since) = since {
                let wait = (3600u64 << failures.min(10)).min(list.refresh_days.max(1) * 86_400);
                if since.as_secs() < wait {
                    continue;
                }
            }
            if !list.url.starts_with("https://") {
                continue;
            }
            let (id, name, url) = (p.id.clone(), list.name.clone(), list.url.clone());
            // With a copy at hand, not while the first pages load.
            let delay = if age.is_some() && first { 30_000 } else { 0 };
            crate::to_ui_after(delay, move || {
                host::fetch(&url, move |result| {
                    let dir = lists_dir();
                    let base = list_base(&id, &name);
                    match result {
                        Ok((200, body)) if !body.is_empty() => {
                            let text = String::from_utf8_lossy(&body).into_owned();
                            let tmp = dir.join(format!("{base}.txt.new"));
                            if std::fs::write(&tmp, &text).is_ok() {
                                let _ = std::fs::rename(&tmp, dir.join(format!("{base}.txt")));
                            }
                            let _ = std::fs::remove_file(dir.join(format!("{base}.failed")));
                            {
                                let mut lists = LIST_TEXT.lock().unwrap_or_else(|e| e.into_inner());
                                lists.retain(|(i, n, _)| !(*i == id && *n == name));
                                lists.push((id, name, text));
                            }
                            std::thread::spawn(rebuild_blocker);
                        }
                        _ => {
                            let f = dir.join(format!("{base}.failed"));
                            let n: u32 = std::fs::read_to_string(&f).ok().and_then(|t| t.trim().parse().ok()).unwrap_or(0);
                            let _ = std::fs::write(&f, (n + 1).to_string());
                        }
                    }
                });
            });
        }
    }
    if changed {
        rebuild_blocker();
    }
}

// ---- wisp-plugin://<id>/<file> ----

pub fn plugin_file(url: &str) -> Option<(Vec<u8>, &'static str)> {
    let rest = url.strip_prefix("wisp-plugin://")?;
    let rest = rest.split(['?', '#']).next()?;
    let (id, path) = rest.split_once('/')?;
    let p = get(id).filter(|p| p.enabled)?;
    let file = p.file(path)?;
    let data = std::fs::read(&file).ok()?;
    let mime = match file.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase().as_str() {
        "html" | "htm" => "text/html",
        "js" | "mjs" => "text/javascript",
        "css" => "text/css",
        "svg" => "image/svg+xml",
        "json" => "application/json",
        "png" => "image/png",
        _ => "application/octet-stream",
    };
    Some((data, mime))
}

/// What a plugin's toolbar button shows (its icons are SVGs, which CEF's
/// toolbar can't draw).
pub fn glyph(icon: &str) -> &'static str {
    let name = icon.rsplit('/').next().unwrap_or("");
    match name.split('-').next().unwrap_or("") {
        "star" => "☆",
        "bookmarks" => "🔖",
        "key" => "🔑",
        "block" => "⊘",
        "list" => "≣",
        _ => "◆",
    }
}

/// An action's shortcut ("<Ctrl><Shift>o") as modifiers and a key code.
pub fn shortcut(s: &str) -> Option<(u32, i32)> {
    let mut mods = 0;
    let mut rest = s;
    while let Some(r) = rest.strip_prefix('<') {
        let (m, after) = r.split_once('>')?;
        mods |= match m.to_ascii_lowercase().as_str() {
            "ctrl" | "control" | "primary" => 1 << 2,
            "shift" => 1 << 1,
            "alt" => 1 << 3,
            _ => return None,
        };
        rest = after;
    }
    let c = rest.chars().next()?.to_ascii_uppercase();
    c.is_ascii_alphanumeric().then_some((mods, c as i32))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whose_rules() {
        for (url, site) in [
            ("https://www.example.com/a", Some("example.com")),
            ("http://localhost:8450/", Some("localhost")),
            ("http://[::1]:80/", Some("[::1]")),
            ("http://[::1]:3000/", Some("[::1]")),
            ("wisp://settings", None),
        ] {
            assert_eq!(blocker_site(url).as_deref(), site, "{url}");
        }
    }
}
