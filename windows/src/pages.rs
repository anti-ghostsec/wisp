//! Wisp's own pages (wisp://settings, wisp://history...): plain HTML with no
//! scripts, made here and answered by forms sent back here. Only Wisp shows
//! them (the scheme is display-isolated: no web page can open, frame or read
//! them), and every form carries this run's secret besides, so nothing but
//! the page Wisp made can change a setting.

use crate::host::{self, core, flag};
use cef::*;
use serde_json::{Map, Value as Json};
use std::os::raw::c_int;
use std::sync::{Arc, Mutex, OnceLock};

fn secret() -> &'static str {
    static SECRET: OnceLock<String> = OnceLock::new();
    SECRET.get_or_init(|| {
        let mut b = [0u8; 32];
        getrandom::fill(&mut b).expect("no random numbers");
        b.iter().map(|x| format!("{x:02x}")).collect()
    })
}

pub fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&#39;"),
            c => o.push(c),
        }
    }
    o
}

/// For a value in an address (wisp://insecure?url=...).
pub fn encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => (b as char).to_string(),
            b => format!("%{b:02X}"),
        })
        .collect()
}

fn decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = |c: u8| (c as char).to_digit(16);
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < b.len() && hex(b[i + 1]).is_some() && hex(b[i + 2]).is_some() => {
                out.push((hex(b[i + 1]).unwrap_or(0) * 16 + hex(b[i + 2]).unwrap_or(0)) as u8);
                i += 2;
            }
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn form_fields(body: &str) -> Vec<(String, String)> {
    body.split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            (decode(k), decode(v))
        })
        .collect()
}

struct Form(Vec<(String, String)>);

impl Form {
    fn get(&self, k: &str) -> Option<&str> {
        self.0.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str())
    }
    fn has(&self, k: &str) -> bool {
        self.get(k).is_some()
    }
}

/// What a page answers with.
struct Answer {
    status: i32,
    mime: &'static str,
    csp: &'static str,
    redirect: Option<String>,
    html: Vec<u8>,
    pos: usize,
}

fn page(title: &str, body: &str) -> String {
    format!(
        "<!doctype html><html><head><meta charset=utf-8><title>{t}</title><style>{STYLE}</style></head><body><main><h1>{t}</h1>{body}</main></body></html>",
        t = esc(title)
    )
}

const STYLE: &str = "\
:root{color-scheme:light dark;font:15px/1.5 system-ui,'Segoe UI',sans-serif}\
body{margin:0;background:Canvas;color:CanvasText}\
main{max-width:720px;margin:32px auto;padding:0 20px}\
h1{font-size:22px;font-weight:600}h2{font-size:16px;margin-top:28px}\
label{display:block;margin:6px 0}input[type=text],input[type=password]{width:100%;box-sizing:border-box;padding:6px 8px;margin:4px 0 10px;font:inherit}\
button{font:inherit;padding:6px 14px;margin:8px 8px 0 0}\
.note{opacity:.75;font-size:13px}.ok{color:#2a7d2a}.bad{color:#c0392b}\
ol{padding-left:0;list-style:none}li{padding:6px 0;border-bottom:1px solid #8883}\
li a{display:block;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}\
li small{opacity:.6}";

fn secret_field() -> String {
    format!("<input type=hidden name=s value=\"{}\">", secret())
}

fn notice(msg: Option<Result<String, String>>) -> String {
    match msg {
        Some(Ok(m)) => format!("<p class=ok>{}</p>", esc(&m)),
        Some(Err(m)) => format!("<p class=bad>{}</p>", esc(&m)),
        None => String::new(),
    }
}

/// Wisp's own pages: no scripts at all, and forms only to Wisp.
const PAGE_CSP: &str = "default-src 'none'; style-src 'unsafe-inline'; form-action wisp:; base-uri 'none'; frame-ancestors 'none'";
/// Plugins' pages: their scripts are the plugin's own (put in by Wisp), and
/// they reach nothing on the network themselves.
const PLUGIN_CSP: &str = "default-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; connect-src 'none'; form-action 'none'; base-uri 'none'; frame-ancestors 'none'";

fn answer(url: &str, method: &str, body: &str) -> Answer {
    if url.starts_with("wisp-plugin://") {
        return match crate::plugins::plugin_file(url) {
            Some((data, mime)) if method == "GET" => Answer { status: 200, mime, csp: PLUGIN_CSP, redirect: None, html: data, pos: 0 },
            _ => html(404, page("Not found", "<p>No such page.</p>")),
        };
    }
    let rest = url.strip_prefix("wisp://").unwrap_or("");
    let (name, query) = rest.split_once('?').unwrap_or((rest, ""));
    let name = name.trim_end_matches('/');
    let query = Form(form_fields(query));
    let form = Form(form_fields(body));
    let posted = method == "POST";
    // A form not from this run's own page is ignored.
    if posted && form.get("s") != Some(secret()) {
        return html(403, page("Not allowed", "<p>This form didn't come from Wisp.</p>"));
    }
    match name {
        "history" => history(posted.then_some(&form)),
        "settings" => settings(posted.then_some(&form)),
        "password" => password(posted.then_some(&form)),
        "unlock" => unlock(posted.then_some(&form)),
        "downloads" => html(200, crate::ui::downloads_page()),
        "clear" => clear(posted),
        "sync" => sync(posted.then_some(&form)),
        "insecure" => insecure(query.get("url").unwrap_or(""), posted),
        _ => html(404, page("Not found", "<p>Wisp has no such page.</p>")),
    }
}

fn html(status: i32, s: String) -> Answer {
    Answer { status, mime: "text/html", csp: PAGE_CSP, redirect: None, html: s.into_bytes(), pos: 0 }
}

/// When a visit was, here: its day (as "Tuesday, 29 December 2026", or "Today")
/// and its time. Empty if Windows can't say.
#[cfg(windows)]
fn day_and_time(unix: i64) -> (String, String) {
    use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows_sys::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
    const DAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
    const MONTHS: [&str; 12] =
        ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
    let local = |unix: i64| -> Option<SYSTEMTIME> {
        // Tenths of a microsecond since 1601.
        let t = u64::try_from(unix.checked_add(11_644_473_600)?.checked_mul(10_000_000)?).ok()?;
        let file = FILETIME { dwLowDateTime: t as u32, dwHighDateTime: (t >> 32) as u32 };
        // SAFETY: plain structures of numbers, all ours, for the calls to read and fill in.
        unsafe {
            let (mut utc, mut here) = (std::mem::zeroed::<SYSTEMTIME>(), std::mem::zeroed::<SYSTEMTIME>());
            (FileTimeToSystemTime(&file, &mut utc) != 0 && SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut here) != 0).then_some(here)
        }
    };
    let Some(t) = local(unix) else { return Default::default() };
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    let same = |o: Option<SYSTEMTIME>| o.is_some_and(|o| (o.wYear, o.wMonth, o.wDay) == (t.wYear, t.wMonth, t.wDay));
    let day = if same(local(now)) {
        "Today".to_string()
    } else {
        let (name, month) = (DAYS.get(t.wDayOfWeek as usize), MONTHS.get((t.wMonth as usize).wrapping_sub(1)));
        format!("{}, {} {} {}", name.unwrap_or(&""), t.wDay, month.unwrap_or(&""), t.wYear)
    };
    (day, format!("{:02}:{:02}", t.wHour, t.wMinute))
}

#[cfg(not(windows))]
fn day_and_time(_: i64) -> (String, String) {
    Default::default()
}

fn history(form: Option<&Form>) -> Answer {
    let mut msg = None;
    if let Some(f) = form {
        if f.has("clear") {
            msg = Some(core().clear_history().map(|_| "History cleared.".to_string()).map_err(|e| e.to_string()));
        }
    }
    let keeping = flag(&host::config(), "save_history", false);
    let mut notes = notice(msg);
    if !keeping {
        notes.push_str("<p class=note>Wisp isn't remembering history (☰ → Privacy &amp; security → Remember history).</p>");
    }
    let visits = core().history().unwrap_or_default();
    // The page has no scripts: the search is sent to Wisp, which answers with
    // what matches (in a form's body, so never in an address).
    let wanted = form.and_then(|f| f.get("q")).unwrap_or("").trim().to_lowercase();
    let found = visits.iter().filter(|v| wanted.is_empty() || v.title.to_lowercase().contains(&wanted) || v.url.to_lowercase().contains(&wanted));
    let rows = wisp_ffi::list::days(found.take(1000).map(|v| {
        let (day, time) = day_and_time(v.last);
        wisp_ffi::list::Row { url: &v.url, title: &v.title, day, time }
    }));
    let mut tools = String::new();
    if visits.is_empty() {
        if keeping {
            notes.push_str("<p class=note>Nothing yet. Pages you visit will show up here.</p>");
        }
    } else {
        // Two forms: Enter in the search can't press Clear.
        tools = format!(
            "<form method=post>{s}<button class=button name=clear value=1>Clear history</button></form>\
             <form method=post>{s}<input id=q type=search name=q value=\"{}\" placeholder=\"Search history (Enter)\" aria-label=\"Search history\"></form>",
            esc(form.and_then(|f| f.get("q")).unwrap_or("")),
            s = secret_field(),
        );
        if rows.is_empty() {
            notes.push_str("<p class=note>Nothing matches.</p>");
        }
    }
    html(
        200,
        format!(
            "<!doctype html><html><head><meta charset=utf-8><title>History</title><style>{}</style></head><body><header><h1>History</h1>{tools}</header>{notes}{rows}</body></html>",
            wisp_ffi::list::STYLE
        ),
    )
}

/// Settings Wisp for Windows can honour, with their labels.
const SWITCHES: &[(&str, &str, bool)] = &[
    ("https_only", "Only secure (HTTPS) connections", true),
    ("strip_tracking_params", "Remove tracking parameters from addresses", true),
    ("block_third_party_cookies", "Block third-party cookies (after a restart)", true),
    ("javascript", "JavaScript", true),
    ("webgl", "WebGL (after a restart)", true),
    ("save_history", "Remember history", false),
    ("restore_tabs", "Reopen tabs on start", false),
    ("persistent_profile", "Keep cookies and logins between starts (after a restart)", false),
    ("no_jit", "Safer JavaScript (slower; after a restart)", false),
];

fn settings(form: Option<&Form>) -> Answer {
    let mut msg = None;
    if let Some(f) = form {
        let mut changes = Map::new();
        for (key, _, _) in SWITCHES {
            changes.insert(key.to_string(), Json::Bool(f.has(key)));
        }
        for key in ["homepage", "search_url"] {
            if let Some(v) = f.get(key) {
                changes.insert(key.to_string(), Json::String(v.trim().to_string()));
            }
        }
        let saved = core().set_config(Json::Object(changes).to_string()).map_err(|e| e.to_string()).and_then(|_| {
            host::set_windows_settings(f.get("route") == Some("tor"), f.get("tor").unwrap_or(host::DEFAULT_TOR).trim(), f.has("graphics_card"))
        });
        msg = Some(saved.map(|_| "Saved.".to_string()));
        crate::to_ui(crate::ui::settings_changed);
    }
    let c = host::config();
    let (tor, tor_address) = host::chosen_route();
    let text = |k: &str| esc(c.get(k).and_then(|v| v.as_str()).unwrap_or(""));
    let mut body = notice(msg);
    body.push_str(&format!("<form method=post>{}", secret_field()));
    body.push_str("<h2>Browsing</h2>");
    body.push_str(&format!("<label>Home page<input type=text name=homepage value=\"{}\"></label>", text("homepage")));
    body.push_str(&format!(
        "<label>Search (%s is what's searched for)<input type=text name=search_url value=\"{}\"></label>",
        text("search_url")
    ));
    body.push_str("<h2>Privacy &amp; security</h2>");
    for (key, label, default) in SWITCHES {
        let on = flag(&c, key, *default);
        body.push_str(&format!(
            "<label><input type=checkbox name={key} value=1{}> {}</label>",
            if on { " checked" } else { "" },
            esc(label)
        ));
    }
    body.push_str(&format!(
        "<label><input type=checkbox name=graphics_card value=1{}> Use the graphics card (after a restart)</label>",
        if host::graphics_card() { " checked" } else { "" }
    ));
    body.push_str("<h2>Route (after a restart)</h2>");
    body.push_str(&format!(
        "<label><input type=radio name=route value=system{}> The computer's own (its proxy settings, if any)</label>",
        if tor { "" } else { " checked" }
    ));
    body.push_str(&format!(
        "<label><input type=radio name=route value=tor{}> Through Tor: everything, and nothing looked up by this computer</label>",
        if tor { " checked" } else { "" }
    ));
    body.push_str(&format!(
        "<label>Tor's address (Tor Browser's is 127.0.0.1:9150; Tor's own, 127.0.0.1:9050)<input type=text name=tor value=\"{}\"></label>",
        esc(&tor_address)
    ));
    body.push_str("<button>Save</button></form>");
    html(200, page("Settings", &body))
}

fn password(form: Option<&Form>) -> Answer {
    let mut msg = None;
    if let Some(f) = form {
        let result = if f.has("remove") {
            core().vault_set_password(None).map(|_| "Wisp no longer asks for a password.".to_string())
        } else {
            let one = f.get("new").unwrap_or("");
            let two = f.get("again").unwrap_or("");
            if one.is_empty() {
                Err(wisp_ffi::WispError::Failed("Type a password.".into()))
            } else if one != two {
                Err(wisp_ffi::WispError::Failed("The two passwords aren't the same.".into()))
            } else {
                core().vault_set_password(Some(one.to_string())).map(|_| "Password set.".to_string())
            }
        };
        msg = Some(result.map_err(|e| e.to_string()));
    }
    let status = core().vault_status().ok();
    let has = status.as_ref().map(|s| s.has_password).unwrap_or(false);
    let mut body = notice(msg);
    body.push_str(
        "<p>The password locks what Wisp keeps (history, open tabs, plugins' data): \
         without it, nobody using this computer can read them.</p>",
    );
    body.push_str(&format!("<form method=post>{}", secret_field()));
    body.push_str(&format!(
        "<label>{}<input type=password name=new autocomplete=new-password></label>\
         <label>Again<input type=password name=again autocomplete=new-password></label>",
        if has { "New password" } else { "Password" }
    ));
    body.push_str(&format!("<button>{}</button>", if has { "Change password" } else { "Set password" }));
    if has {
        body.push_str("<button name=remove value=1>Don't ask for a password</button>");
    }
    body.push_str("</form>");
    html(200, page("Wisp password", &body))
}

fn unlock(form: Option<&Form>) -> Answer {
    let status = core().vault_status().ok();
    if let Some(f) = form {
        if f.has("downgrade") {
            let _ = core().vault_accept_downgrade();
            crate::to_ui(crate::ui::unlocked);
            return html(200, page("Wisp", "<p>Opening…</p>"));
        }
        if f.has("startover") {
            return match core().vault_start_over(None) {
                Ok(()) => {
                    crate::to_ui(crate::ui::unlocked);
                    html(200, page("Wisp", "<p>Opening…</p>"))
                }
                Err(e) => html(200, page("Wisp", &format!("<p class=bad>{}</p>", esc(&e.to_string())))),
            };
        }
        match core().vault_unlock(f.get("password").unwrap_or("").to_string()) {
            Ok(()) => {
                crate::to_ui(crate::ui::unlocked);
                return html(200, page("Wisp", "<p>Unlocked.</p>"));
            }
            Err(_) => return html(200, unlock_page(Some("That isn't the password."))),
        }
    }
    if status.as_ref().map(|s| s.damaged).unwrap_or(false) {
        let body = format!(
            "<p class=bad>The file that holds the key to what Wisp keeps (vault.json) is damaged.</p>\
             <p>Your saved passwords, bookmarks and history are still here, but can't be read without it. Nothing has been \
             changed. If you have a backup, quit Wisp, put vault.json back in <code>{}</code>, and start Wisp again.</p>\
             <p>Until then Wisp works as if nothing were kept. Starting over sets up a new, empty vault; what's there now is \
             kept under other names (.old-1), for if the file turns up later.</p>\
             <form method=post>{}<button name=startover value=1>Start over</button></form>",
            esc(&crate::host::dirs().config.to_string_lossy()),
            secret_field()
        );
        return html(200, page("Wisp's vault is damaged", &body));
    }
    if status.as_ref().map(|s| s.downgraded).unwrap_or(false) {
        let body = format!(
            "<p class=bad>What Wisp keeps had a password, and no longer has one, though Wisp didn't remove it. \
             Something other than Wisp may have changed it.</p><form method=post>{}\
             <button name=downgrade value=1>Use it anyway</button></form>",
            secret_field()
        );
        return html(200, page("Wisp", &body));
    }
    html(200, unlock_page(None))
}

fn unlock_page(error: Option<&str>) -> String {
    let body = format!(
        "{}<form method=post>{}<label>Wisp's password<input type=password name=password autofocus autocomplete=current-password></label>\
         <button>Unlock</button></form>",
        error.map(|e| format!("<p class=bad>{}</p>", esc(e))).unwrap_or_default(),
        secret_field()
    );
    page("Unlock Wisp", &body)
}

fn clear(posted: bool) -> Answer {
    if posted {
        crate::to_ui(crate::ui::clear_data);
        return html(200, page("Cleared", "<p class=ok>Cookies, the cache and history are cleared.</p>"));
    }
    let body = format!(
        "<p>Cookies (every site signs you out), the cache, history, and what the open pages keep.</p>\
         <form method=post>{}<button>Clear</button></form>",
        secret_field()
    );
    html(200, page("Clear cookies, cache and history", &body))
}

/// The xBrowserSync account bookmarks and passwords sync with, as on the
/// other Wisps: the same ID and password on each device share them.
fn sync(form: Option<&Form>) -> Answer {
    let unlocked = core().vault_status().map(|s| s.unlocked).unwrap_or(false);
    if !unlocked {
        return html(200, page("Sync account", "<p>Unlock Wisp first: the sync login is kept with what Wisp keeps (☰ → Wisp password).</p>"));
    }
    let mut msg = None;
    if let Some(f) = form {
        let service = f.get("service").unwrap_or("").trim().to_string();
        msg = Some(if f.has("create") {
            core()
                .sync_create_account(service)
                .map(|_| "Created and connected. Use this sync ID and password on your other devices.".to_string())
                .map_err(|e| format!("Couldn't create an account: {e}"))
        } else {
            let id = f.get("id").unwrap_or("").trim().to_string();
            let password = f.get("password").unwrap_or("").to_string();
            if id.is_empty() || password.is_empty() {
                Err("Enter a sync ID and password.".to_string())
            } else {
                core()
                    .sync_use_account(service, id, password)
                    .map(|_| "Connected. Bookmarks and passwords now sync with this account.".to_string())
                    .map_err(|e| format!("Couldn't use this account: {e}"))
            }
        });
    }
    let account = core().sync_account().ok().flatten();
    let pending = core().sync_pending().unwrap_or(0);
    let mut body = notice(msg);
    body.push_str(&match &account {
        Some(_) if pending > 0 => format!("<p>Connected. {pending} change(s) waiting to be sent.</p>"),
        Some(_) => "<p>Connected.</p>".to_string(),
        None => "<p>Not set up: bookmarks and passwords stay on this computer, and no sync service is contacted. \
                 <b>Create new</b> makes an account on the service below; <b>Use this account</b> connects to yours. \
                 Either sends what's kept here, encrypted on this computer first (AES-256-GCM, with a key made from the \
                 password): the service never sees it.</p>"
            .to_string(),
    });
    let service = account.as_ref().map(|a| a.service.clone()).unwrap_or_else(wisp_ffi::default_sync_service);
    body.push_str(&format!(
        "<form method=post>{}<label>Service<input type=text name=service value=\"{}\"></label>\
         <label>Sync ID<input type=text name=id value=\"{}\" autocomplete=off></label>\
         <label>Password<input type=password name=password value=\"{}\" autocomplete=off></label>\
         <button name=use value=1>Use this account</button><button name=create value=1>Create new</button></form>",
        secret_field(),
        esc(&service),
        esc(account.as_ref().map(|a| a.id.as_str()).unwrap_or("")),
        esc(account.as_ref().map(|a| a.password.as_str()).unwrap_or("")),
    ));
    html(200, page("Sync account", &body))
}

/// An address only reachable without encryption.
fn insecure(url: &str, posted: bool) -> Answer {
    if !url.starts_with("http://") {
        return html(404, page("Not found", ""));
    }
    if posted {
        crate::ui::allow_insecure(url);
        return Answer { status: 303, mime: "text/html", csp: PAGE_CSP, redirect: Some(url.to_string()), html: Vec::new(), pos: 0 };
    }
    let body = format!(
        "<p>{} can't be reached securely (HTTPS). Without it, anyone on the way (the network, the \
         internet provider) can read and change what's sent.</p><form method=post action=\"wisp://insecure?url={}\">{}\
         <button>Open it anyway</button></form>",
        esc(url),
        esc(&encode(url)),
        secret_field()
    );
    html(200, page("Not secure", &body))
}

// ---- the scheme handler ----

wrap_scheme_handler_factory! {
    pub struct Pages {}

    impl SchemeHandlerFactory {
        fn create(&self, _browser: Option<&mut Browser>, _frame: Option<&mut Frame>, _scheme_name: Option<&CefString>, _request: Option<&mut Request>) -> Option<ResourceHandler> {
            Some(PageHandler::new(Arc::new(Mutex::new(None))))
        }
    }
}

/// A Callback, moved to the thread that makes the page (CEF's callbacks may
/// be called from any thread).
struct SendCallback(Callback);
unsafe impl Send for SendCallback {}

fn post_body(request: &Request) -> String {
    let Some(post) = request.post_data() else { return String::new() };
    let count = post.element_count();
    let mut elements: Vec<Option<PostDataElement>> = vec![None; count];
    post.elements(Some(&mut elements));
    let mut out = Vec::new();
    for e in elements.into_iter().flatten() {
        let n = e.bytes_count();
        if n == 0 || out.len() + n > 1 << 20 {
            continue;
        }
        let mut buf = vec![0u8; n];
        let got = e.bytes(n, buf.as_mut_ptr());
        out.extend_from_slice(&buf[..got.min(n)]);
    }
    String::from_utf8_lossy(&out).into_owned()
}

wrap_resource_handler! {
    struct PageHandler {
        answer: Arc<Mutex<Option<Answer>>>,
    }

    impl ResourceHandler {
        fn open(&self, request: Option<&mut Request>, handle_request: Option<&mut c_int>, callback: Option<&mut Callback>) -> c_int {
            let (Some(request), Some(callback)) = (request, callback) else { return 0 };
            let url = CefString::from(&request.url()).to_string();
            let method = CefString::from(&request.method()).to_string();
            let body = if method == "POST" { post_body(request) } else { String::new() };
            if let Some(h) = handle_request {
                *h = 0;
            }
            // Made on a thread of its own: the core may take a moment
            // (unlocking), and the thread this is called on is Chromium's
            // network thread.
            let slot = self.answer.clone();
            let callback = SendCallback(callback.clone());
            std::thread::spawn(move || {
                let a = answer(&url, &method, &body);
                *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(a);
                let callback = callback;
                callback.0.cont();
            });
            1
        }

        fn response_headers(&self, response: Option<&mut Response>, response_length: Option<&mut i64>, redirect_url: Option<&mut CefString>) {
            let guard = self.answer.lock().unwrap_or_else(|e| e.into_inner());
            let Some(a) = guard.as_ref() else { return };
            if let Some(r) = response {
                r.set_status(a.status);
                r.set_mime_type(Some(&CefString::from(a.mime)));
                if a.mime.starts_with("text/") {
                    r.set_charset(Some(&CefString::from("utf-8")));
                }
                r.set_header_by_name(Some(&CefString::from("Content-Security-Policy")), Some(&CefString::from(a.csp)), 1);
                r.set_header_by_name(Some(&CefString::from("Cache-Control")), Some(&CefString::from("no-store")), 1);
                r.set_header_by_name(Some(&CefString::from("Referrer-Policy")), Some(&CefString::from("no-referrer")), 1);
            }
            if let (Some(to), Some(r)) = (a.redirect.as_ref(), redirect_url) {
                *r = CefString::from(to.as_str());
            }
            if let Some(len) = response_length {
                *len = a.html.len() as i64;
            }
        }

        fn read(&self, data_out: *mut u8, bytes_to_read: c_int, bytes_read: Option<&mut c_int>, _callback: Option<&mut ResourceReadCallback>) -> c_int {
            let mut guard = self.answer.lock().unwrap_or_else(|e| e.into_inner());
            let Some(a) = guard.as_mut() else { return 0 };
            let left = a.html.len().saturating_sub(a.pos);
            let n = left.min(bytes_to_read.max(0) as usize);
            if let Some(b) = bytes_read {
                *b = n as c_int;
            }
            if n == 0 || data_out.is_null() {
                return 0;
            }
            unsafe { std::ptr::copy_nonoverlapping(a.html.as_ptr().add(a.pos), data_out, n) };
            a.pos += n;
            1
        }

        fn cancel(&self) {}
    }
}
