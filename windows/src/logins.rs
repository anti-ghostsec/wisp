//! Saved logins on Windows, chosen in Wisp's own menu.
//!
//! Chromium gives plugins no script world of their own (see `plugins`), so
//! whatever the Passwords plugin's script is handed, the page's own scripts
//! can get at. On this system it's handed nothing: which logins are saved
//! for the site is shown in a menu Wisp draws, outside the page, and the one
//! picked there is all the page is ever given, to fill in. What's typed goes
//! the other way only, and the offer to save it is Wisp's own bar.
//!
//! The rules are the plugin's (`fill.js`): a login is for the host it was
//! saved for and no other; the rough site only ties the steps of logging in
//! together.

use crate::host::core;
use serde_json::{Map, Value as Json, json};
use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const PLUGIN: &str = "passwords";
/// How long what was typed waits for the login to have worked.
const PENDING_FOR: Duration = Duration::from_secs(2 * 60);
/// How long a username typed on one page is remembered for the next.
const USER_FOR: Duration = Duration::from_secs(10 * 60);

#[derive(Clone)]
struct Login {
    id: Json,
    username: String,
    password: String,
}

/// A login as it was sent in, until it seems to have worked.
struct Pending {
    /// The address it was typed on (its origin), and that page's host.
    origin: String,
    host: String,
    username: String,
    password: String,
    /// Every password in the form: with a new one, the current one says
    /// which login it's for.
    values: Vec<String>,
    is_new: bool,
    at: Instant,
}

/// What the bar asks about.
pub struct Offer {
    origin: String,
    host: String,
    site: String,
    username: String,
    password: String,
    update: Option<Json>,
}

#[derive(Clone, Copy)]
pub enum Answer {
    Save,
    Later,
    Never,
}

/// What was picked in the menu.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Choice {
    Login(usize),
    Generate,
    Manage,
}

static PENDING: Mutex<Option<HashMap<String, Pending>>> = Mutex::new(None);
static USERS: Mutex<Option<HashMap<String, (String, Instant)>>> = Mutex::new(None);
/// One menu at a time.
static PICKING: AtomicBool = AtomicBool::new(false);
/// One change to what the plugin keeps at a time.
static STORE: Mutex<()> = Mutex::new(());

/// Everything typed and not saved.
pub fn forget() {
    PENDING.lock().unwrap_or_else(|e| e.into_inner()).take();
    USERS.lock().unwrap_or_else(|e| e.into_inner()).take();
}

/// The host logins are kept by, if they're offered at `url` at all: over
/// HTTPS, or on this computer or the local network.
fn host_at(url: &str) -> Option<String> {
    let host = wisp_ffi::login_host(url)?;
    let https = url.get(..8).is_some_and(|s| s.eq_ignore_ascii_case("https://"));
    (https || is_private(&host)).then_some(host)
}

fn is_private(host: &str) -> bool {
    if let Some(v6) = host.strip_prefix('[') {
        let Ok(a) = v6.split(']').next().unwrap_or("").parse::<std::net::Ipv6Addr>() else { return false };
        let first = a.segments()[0];
        return a.is_loopback() || first & 0xfe00 == 0xfc00 || first & 0xffc0 == 0xfe80;
    }
    let bare = host.split(':').next().unwrap_or("");
    if bare == "localhost" || bare.ends_with(".localhost") || bare.ends_with(".test") {
        return true;
    }
    bare.parse::<std::net::Ipv4Addr>().is_ok_and(|a| a.is_loopback() || a.is_private() || a.is_link_local())
}

/// `https://example.com` of an address there.
fn origin(url: &str) -> String {
    let (scheme, rest) = url.split_once("://").unwrap_or(("", url));
    format!("{scheme}://{}", rest.split(['/', '?', '#']).next().unwrap_or(""))
}

/// A call to the core as the page at `page`: it answers only what's that
/// site's.
fn ask(op: &str, args: Json, page: &str) -> Result<Json, String> {
    let answer = core().plugin_call(PLUGIN.into(), op.into(), args.to_string(), Some(page.into()), false).map_err(|e| e.to_string())?;
    Ok(answer.and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Json::Null))
}

fn id_key(id: &Json) -> String {
    id.as_str().map(String::from).unwrap_or_else(|| id.to_string())
}

/// The logins saved for `page`'s host, the last used first, then the
/// newest.
fn saved(page: &str) -> Result<Vec<Login>, String> {
    let host = wisp_ffi::login_host(page);
    let entries = ask("sync.list", json!({ "prefix": "p_" }), page)?;
    let mut list: Vec<Login> = entries
        .as_array()
        .into_iter()
        .flatten()
        .filter(|e| e["url"].as_str().and_then(wisp_ffi::login_host) == host)
        .filter_map(|e| {
            let d: Json = serde_json::from_str(e["description"].as_str().unwrap_or("")).ok()?;
            let password = d["password"].as_str().filter(|p| !p.is_empty())?.to_string();
            Some(Login { id: e["id"].clone(), username: d["username"].as_str().unwrap_or("").to_string(), password })
        })
        .collect();
    let used = ask("storage.get", json!({ "key": "used" }), page).unwrap_or_default();
    order(&mut list, &used);
    Ok(list)
}

fn order(list: &mut [Login], used: &Json) {
    let key = |l: &Login| (used[id_key(&l.id)].as_u64().unwrap_or(0), l.id.as_i64().unwrap_or(0));
    list.sort_by_key(|l| std::cmp::Reverse(key(l)));
}

fn mark_used(login: &Login, page: &str) {
    let _one = STORE.lock().unwrap_or_else(|e| e.into_inner());
    let Ok(now) = ask("storage.get", json!({ "key": "used" }), page) else { return };
    let mut used: Map<String, Json> = now.as_object().cloned().unwrap_or_default();
    let ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
    used.insert(id_key(&login.id), json!(ms));
    let _ = ask("storage.set", json!({ "key": "used", "value": used }), page);
}

fn recent_user(site: &str) -> String {
    let users = USERS.lock().unwrap_or_else(|e| e.into_inner());
    users.as_ref().and_then(|u| u.get(site)).filter(|(_, at)| at.elapsed() < USER_FOR).map(|(u, _)| u.clone()).unwrap_or_default()
}

fn remember_user(site: &str, user: &str) {
    if user.is_empty() {
        return;
    }
    let mut users = USERS.lock().unwrap_or_else(|e| e.into_inner());
    let users = users.get_or_insert_with(HashMap::new);
    users.retain(|_, (_, at)| at.elapsed() < USER_FOR);
    users.insert(site.to_string(), (user.to_string(), Instant::now()));
}

/// Text from a page or a login as a line of Wisp's own: nothing that hides
/// or reorders it, and not too long.
pub fn plain(text: &str) -> String {
    let hidden = |c: &char| {
        c.is_control() || matches!(c, '\u{ad}' | '\u{61c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
    };
    let clean: String = text.chars().filter(|c| !hidden(c)).collect();
    if clean.chars().count() <= 60 {
        return clean;
    }
    // The end is what tells hosts apart.
    let n = clean.chars().count();
    clean.chars().take(20).chain(std::iter::once('…')).chain(clean.chars().skip(n - 39)).collect()
}

/// `logins.*` from the Passwords plugin's script in a page: `page` is the
/// frame's address as Chromium has it, `browser` the tab's.
pub fn call(op: &str, args: &str, page: &str, main_frame: bool, browser: i32) -> Result<String, String> {
    if !main_frame {
        return Err("logins are for the page itself, not a frame in it".into());
    }
    let Some(host) = host_at(page) else { return Err("logins aren't kept for this address".into()) };
    let site = wisp_ffi::login_site(&host);
    let args: Json = serde_json::from_str(args).unwrap_or(Json::Null);
    let text = |key: &str| args[key].as_str().unwrap_or("").to_string();
    match op {
        "logins.pick" => pick(&args, page, &host, &site, browser),
        "logins.user" => {
            remember_user(&site, text("user").trim());
            Ok(String::new())
        }
        "logins.typed" => {
            let password = text("password");
            if password.is_empty() {
                return Ok(String::new());
            }
            let username = text("username");
            // Logging in with a saved one: it's the last used now.
            let same = |l: &Login| l.password == password && (username.is_empty() || l.username.is_empty() || l.username == username);
            let known = saved(page).ok().and_then(|list| list.into_iter().find(same));
            let values = args["values"].as_array().map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).take(8).collect()).unwrap_or_default();
            let p = Pending { origin: origin(page), host, username, password, values, is_new: args["isNew"].as_bool().unwrap_or(false), at: Instant::now() };
            {
                let mut all = PENDING.lock().unwrap_or_else(|e| e.into_inner());
                let all = all.get_or_insert_with(HashMap::new);
                all.retain(|_, p| p.at.elapsed() < PENDING_FOR);
                all.insert(site, p);
            }
            if let Some(l) = known {
                mark_used(&l, page);
            }
            Ok(String::new())
        }
        "logins.check" => {
            check(&site, args["empty"].as_bool().unwrap_or(false), page);
            Ok(String::new())
        }
        _ => Err(format!("unknown wisp API call \"{op}\"")),
    }
}

/// The menu, and the login picked in it (or that a new password is wanted);
/// nothing if it was closed.
fn pick(args: &Json, page: &str, host: &str, site: &str, browser: i32) -> Result<String, String> {
    if PICKING.swap(true, Ordering::SeqCst) {
        return Ok(String::new());
    }
    struct Done;
    impl Drop for Done {
        fn drop(&mut self) {
            PICKING.store(false, Ordering::SeqCst);
        }
    }
    let _done = Done;

    let password = args["password"].as_bool().unwrap_or(false);
    let mut list = saved(page)?;
    let mut known = args["known"].as_str().unwrap_or("").trim().to_string();
    if known.is_empty() && password {
        known = recent_user(site);
    }
    if !known.is_empty() {
        // (Keeps the order otherwise.)
        list.sort_by_key(|l| l.username != known);
    }
    let names: Vec<String> = list.iter().map(|l| if l.username.is_empty() { "(no username)".to_string() } else { plain(&l.username) }).collect();
    let at = (args["x"].as_f64().unwrap_or(0.0), args["y"].as_f64().unwrap_or(0.0));
    let title = if names.is_empty() { format!("No login saved for {}", plain(host)) } else { format!("Fill a login saved for {}", plain(host)) };

    let (tx, rx) = std::sync::mpsc::channel();
    crate::to_ui(move || crate::ui::login_menu(browser, at, &title, &names, password, tx));
    match rx.recv() {
        Ok(Choice::Login(i)) => {
            let Some(l) = list.get(i) else { return Ok(String::new()) };
            mark_used(l, page);
            Ok(json!({ "username": l.username, "password": l.password }).to_string())
        }
        Ok(Choice::Generate) => Ok(json!({ "generate": true }).to_string()),
        Ok(Choice::Manage) => {
            crate::to_ui(|| crate::ui::open_url("wisp-plugin://passwords/list.html", true));
            Ok(String::new())
        }
        // Closed, or it couldn't be shown.
        Err(_) => Ok(String::new()),
    }
}

/// Whether to offer saving what was typed: under which username, and which
/// saved login it'd change. None if there's nothing to offer.
fn decide(p: &Pending, list: &[Login], recent: &str) -> Option<(String, Option<Json>)> {
    // Already saved, under any username.
    if list.iter().any(|l| l.password == p.password) {
        return None;
    }
    let mut username = p.username.clone();
    let mut update = None;
    if p.is_new {
        // A form to change it: the current password picks the login.
        update = list.iter().find(|l| p.values.contains(&l.password));
        if let Some(l) = update {
            username = l.username.clone();
        }
    }
    if username.is_empty() {
        username = recent.to_string();
    }
    // A lone password field while logins are saved was a "confirm your
    // password" prompt, not a new login.
    if username.is_empty() && update.is_none() && !list.is_empty() && !p.is_new {
        return None;
    }
    let update = update.or_else(|| list.iter().find(|l| l.username == username)).map(|l| l.id.clone());
    Some((username, update))
}

/// The page after a login: `empty` says it has an empty password field, so
/// the login failed, or was logged out of since.
fn check(site: &str, empty: bool, page: &str) {
    let pending = PENDING.lock().unwrap_or_else(|e| e.into_inner()).as_mut().and_then(|all| all.remove(site));
    let Some(p) = pending.filter(|p| !empty && p.at.elapsed() < PENDING_FOR) else { return };
    let never = ask("storage.get", json!({ "key": "never" }), page).unwrap_or_default();
    if never.as_array().is_some_and(|a| a.iter().any(|n| n == site || *n == p.host)) {
        return;
    }
    // The logins of the host it was typed on, which a redirect may have
    // left since. (Locked, there's nowhere to save it.)
    let Ok(list) = saved(&p.origin) else { return };
    let Some((username, update)) = decide(&p, &list, &recent_user(site)) else { return };
    let who = if username.is_empty() { String::new() } else { format!(" for {}", plain(&username)) };
    let text = if update.is_some() { format!("Update the password saved{who} on {}?", plain(&p.host)) } else { format!("Save the password{who} on {}?", plain(&p.host)) };
    let offer = Offer { origin: p.origin, host: p.host, site: site.to_string(), username, password: p.password, update };
    crate::to_ui(move || crate::ui::offer_login(&text, offer));
}

/// The bar was answered. (Not on the UI thread.)
pub fn answer(offer: Offer, answer: Answer) -> Result<(), String> {
    match answer {
        Answer::Later => Ok(()),
        Answer::Never => {
            let _one = STORE.lock().unwrap_or_else(|e| e.into_inner());
            let mut never = ask("storage.get", json!({ "key": "never" }), &offer.origin)?.as_array().cloned().unwrap_or_default();
            if !never.iter().any(|n| *n == offer.site) {
                never.push(json!(offer.site));
            }
            ask("storage.set", json!({ "key": "never", "value": never }), &offer.origin).map(|_| ())
        }
        Answer::Save => {
            let list = saved(&offer.origin)?;
            let existing = list.iter().find(|l| Some(&l.id) == offer.update.as_ref()).or_else(|| list.iter().find(|l| l.username == offer.username));
            let description = json!({ "username": offer.username, "password": offer.password }).to_string();
            match existing {
                Some(l) => ask("sync.update", json!({ "id": l.id, "fields": { "description": description } }), &offer.origin),
                None => {
                    ask("sync.add", json!({ "entry": { "title": format!("p_{}", offer.host), "url": offer.origin, "description": description } }), &offer.origin)
                }
            }
            .map(|_| ())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn login(id: i64, username: &str, password: &str) -> Login {
        Login { id: json!(id), username: username.into(), password: password.into() }
    }

    fn typed(username: &str, password: &str, values: &[&str], is_new: bool) -> Pending {
        Pending {
            origin: "https://example.com".into(),
            host: "example.com".into(),
            username: username.into(),
            password: password.into(),
            values: values.iter().map(|v| v.to_string()).collect(),
            is_new,
            at: Instant::now(),
        }
    }

    #[test]
    fn where_logins_are_offered() {
        for (url, host) in [
            ("https://www.example.com/login", Some("example.com")),
            ("https://user.example.com:8443/", Some("user.example.com")),
            ("http://localhost:8450/", Some("localhost:8450")),
            ("http://192.168.1.1/", Some("192.168.1.1")),
            ("http://[::1]:3000/", Some("[::1]:3000")),
            ("http://[fd00::1]/", Some("[fd00::1]")),
            ("http://example.com/", None),
            ("http://8.8.8.8/", None),
            ("http://[2001:db8::1]/", None),
            ("http://172.32.0.1/", None),
            ("wisp-plugin://passwords/list.html", None),
            ("about:blank", None),
        ] {
            assert_eq!(host_at(url).as_deref(), host, "{url}");
        }
    }

    #[test]
    fn last_used_then_newest() {
        let mut list = vec![login(1, "a", "1"), login(3, "c", "3"), login(2, "b", "2")];
        order(&mut list, &json!({ "1": 500, "2": 900, "77": 1000 }));
        assert_eq!(list.iter().map(|l| l.username.as_str()).collect::<Vec<_>>(), ["b", "a", "c"]);
        order(&mut list, &Json::Null);
        assert_eq!(list.iter().map(|l| l.username.as_str()).collect::<Vec<_>>(), ["c", "b", "a"]);
    }

    #[test]
    fn what_is_offered_to_be_saved() {
        let list = [login(1, "ann", "old"), login(2, "bob", "other")];
        // New to Wisp, already saved, a changed password.
        assert_eq!(decide(&typed("cat", "x", &["x"], false), &list, ""), Some(("cat".into(), None)));
        assert_eq!(decide(&typed("cat", "old", &["old"], false), &list, ""), None);
        assert_eq!(decide(&typed("ann", "new", &["new"], false), &list, ""), Some(("ann".into(), Some(json!(1)))));
        // A change-password form: the current one says whose it is.
        assert_eq!(decide(&typed("", "new", &["other", "new", "new"], true), &list, ""), Some(("bob".into(), Some(json!(2)))));
        // The username was typed on the page before.
        assert_eq!(decide(&typed("", "x", &["x"], false), &list, "dee"), Some(("dee".into(), None)));
        // "Confirm your password", with logins saved; with none, a login.
        assert_eq!(decide(&typed("", "x", &["x"], false), &list, ""), None);
        assert_eq!(decide(&typed("", "x", &["x"], false), &[], ""), Some((String::new(), None)));
    }

    #[test]
    fn lines_say_what_they_seem_to() {
        assert_eq!(plain("a\u{202e}b\nc"), "abc");
        let long = plain(&format!("{}.example.com", "x".repeat(200)));
        assert!(long.ends_with(".example.com") && long.chars().count() == 60);
    }
}
