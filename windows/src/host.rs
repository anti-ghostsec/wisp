//! The core (wisp-core, on a thread of its own, as on Android), Wisp's
//! folders, and the settings only Windows has (the route).
//!
//! The core's own requests (sync) go through Chromium, so they take the same
//! route as the pages: through Tor when that's chosen.

use cef::*;
use serde_json::{Value as Json, json};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use wisp_ffi::{Core, Host};

pub struct Dirs {
    pub config: PathBuf,
    pub data: PathBuf,
    pub cache: PathBuf,
}

/// Wisp's folders: all in the computer's own (Local) AppData, never the
/// Roaming one, which a company network copies to its servers. WISP_HOME,
/// if set, holds them all instead (to try Wisp out without touching them).
pub fn dirs() -> &'static Dirs {
    static DIRS: OnceLock<Dirs> = OnceLock::new();
    DIRS.get_or_init(|| {
        let base = if let Some(home) = std::env::var_os("WISP_HOME") {
            PathBuf::from(home)
        } else if cfg!(windows) {
            PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap_or_default()).join("Wisp")
        } else {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/share/wisp-cef")
        };
        let d = Dirs { config: base.join("config"), data: base.join("data"), cache: base.join("cache") };
        for p in [&d.config, &d.data, &d.cache] {
            let _ = std::fs::create_dir_all(p);
        }
        d
    })
}

/// The built-in plugins' manifests, beside Wisp.
pub fn plugin_dir() -> PathBuf {
    std::env::current_exe().ok().and_then(|p| p.parent().map(|p| p.join("plugins"))).unwrap_or_default()
}

static CORE: OnceLock<Arc<Core>> = OnceLock::new();
static CONFIG_AT_START: OnceLock<Json> = OnceLock::new();

pub fn core() -> &'static Arc<Core> {
    CORE.get().expect("the core starts before Chromium")
}

/// Start the core and read the settings.
pub fn start_core() {
    let d = dirs();
    let core = Core::new(
        d.config.to_string_lossy().into_owned(),
        d.data.to_string_lossy().into_owned(),
        d.cache.to_string_lossy().into_owned(),
        plugin_dir().to_string_lossy().into_owned(),
        Arc::new(ChromiumHost),
    );
    let config = core.config_json().ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Json::Null);
    let _ = CORE.set(core);
    let _ = CONFIG_AT_START.set(config);
}

/// The settings as they were when Wisp started (what Chromium was started
/// with).
pub fn config_at_start() -> &'static Json {
    static NULL: Json = Json::Null;
    CONFIG_AT_START.get().unwrap_or(&NULL)
}

/// The settings now. Waits for the core: not for every page load.
pub fn config() -> Json {
    core().config_json().ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Json::Null)
}

pub fn flag(config: &Json, key: &str, default: bool) -> bool {
    config.get(key).and_then(|v| v.as_bool()).unwrap_or(default)
}

// ---- the route ----

#[derive(Clone, PartialEq)]
pub enum Route {
    /// The computer's own proxy settings, as desktop Wisp.
    System,
    /// Through Tor's SOCKS port (Tor Browser's is 127.0.0.1:9150).
    Tor(String),
}

pub const DEFAULT_TOR: &str = "127.0.0.1:9150";

struct WindowsSettings {
    route: Route,
    tor_address: String,
    /// Pages drawn by the graphics card. Its own setting, and on: the core's
    /// `hardware_acceleration` is about desktop Wisp's renderer, off there,
    /// and here it left every page to be drawn by the processor.
    graphics_card: bool,
}

static WINDOWS: Mutex<Option<WindowsSettings>> = Mutex::new(None);
static ROUTE_AT_START: OnceLock<Route> = OnceLock::new();

fn windows_file() -> PathBuf {
    dirs().config.join("windows.json")
}

pub fn load_windows_settings() {
    let j: Json = std::fs::read(windows_file()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(Json::Null);
    let tor_address = j.get("tor").and_then(|v| v.as_str()).filter(|a| valid_address(a)).unwrap_or(DEFAULT_TOR).to_string();
    let route = if j.get("route").and_then(|v| v.as_str()) == Some("tor") { Route::Tor(tor_address.clone()) } else { Route::System };
    let _ = ROUTE_AT_START.set(route.clone());
    let graphics_card = j.get("graphics_card").and_then(|v| v.as_bool()).unwrap_or(true);
    *WINDOWS.lock().unwrap_or_else(|e| e.into_inner()) = Some(WindowsSettings { route, tor_address, graphics_card });
}

/// Whether the graphics card draws pages (taken at the next start).
pub fn graphics_card() -> bool {
    WINDOWS.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|w| w.graphics_card).unwrap_or(true)
}

/// The route Chromium was started with.
pub fn route() -> Route {
    ROUTE_AT_START.get().cloned().unwrap_or(Route::System)
}

/// The route chosen (taken at the next start) and the Tor address.
pub fn chosen_route() -> (bool, String) {
    let w = WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
    match w.as_ref() {
        Some(w) => (matches!(w.route, Route::Tor(_)), w.tor_address.clone()),
        None => (false, DEFAULT_TOR.to_string()),
    }
}

/// host:port, with the host a name or IPv4 address.
pub fn valid_address(a: &str) -> bool {
    let Some((host, port)) = a.rsplit_once(':') else { return false };
    !host.is_empty()
        && host.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
        && port.parse::<u16>().map(|p| p > 0).unwrap_or(false)
}

pub fn set_windows_settings(tor: bool, address: &str, graphics_card: bool) -> Result<(), String> {
    if !valid_address(address) {
        return Err("The Tor address is host:port, such as 127.0.0.1:9150.".into());
    }
    let j = json!({ "route": if tor { "tor" } else { "system" }, "tor": address, "graphics_card": graphics_card });
    let tmp = windows_file().with_extension("json.new");
    std::fs::write(&tmp, serde_json::to_vec_pretty(&j).unwrap_or_default()).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, windows_file()).map_err(|e| e.to_string())?;
    let route = if tor { Route::Tor(address.to_string()) } else { Route::System };
    *WINDOWS.lock().unwrap_or_else(|e| e.into_inner()) = Some(WindowsSettings { route, tor_address: address.to_string(), graphics_card });
    Ok(())
}

// ---- the core's requests ----

struct ChromiumHost;

impl Host for ChromiumHost {
    fn http(&self, id: u64, method: String, url: String, body: Option<String>) {
        crate::to_ui(move || {
            let done = move |r: Result<(u16, Vec<u8>), String>| match r {
                Ok((status, body)) => core().http_done(id, status, body, None),
                Err(e) => core().http_done(id, 0, Vec::new(), Some(e)),
            };
            send(&method, &url, body, Box::new(done));
        });
    }
}

type Done = Box<dyn FnOnce(Result<(u16, Vec<u8>), String>) + Send>;

/// GET `url` through Chromium (the pages' route), on the UI thread.
pub fn fetch(url: &str, done: impl FnOnce(Result<(u16, Vec<u8>), String>) + Send + 'static) {
    send("GET", url, None, Box::new(done));
}

/// At most this much is read of an answer.
const MAX_BODY: usize = 64 << 20;

fn send(method: &str, url: &str, body: Option<String>, done: Done) {
    if !url.starts_with("https://") && !(url.starts_with("http://") && url.contains(".onion")) {
        return done(Err("only https:// addresses".into()));
    }
    let Some(mut request) = request_create() else { return done(Err("the request couldn't be made".into())) };
    request.set_url(Some(&CefString::from(url)));
    request.set_method(Some(&CefString::from(method)));
    if let Some(body) = body {
        let (Some(mut post), Some(mut element)) = (post_data_create(), post_data_element_create()) else {
            return done(Err("the request couldn't be made".into()));
        };
        element.set_to_bytes(body.len(), body.as_ptr());
        post.add_element(Some(&mut element));
        request.set_post_data(Some(&mut post));
        request.set_header_by_name(Some(&CefString::from("Content-Type")), Some(&CefString::from("application/json")), 1);
    }
    let slot: Arc<Mutex<Option<Done>>> = Arc::new(Mutex::new(Some(done)));
    let mut client = Answer::new(Arc::new(Mutex::new(Vec::new())), slot.clone());
    if urlrequest_create(Some(&mut request), Some(&mut client), None).is_none() {
        if let Some(done) = slot.lock().unwrap_or_else(|e| e.into_inner()).take() {
            done(Err("the request couldn't be made".into()));
        }
    }
}

wrap_urlrequest_client! {
    struct Answer {
        body: Arc<Mutex<Vec<u8>>>,
        done: Arc<Mutex<Option<Done>>>,
    }

    impl UrlrequestClient {
        fn on_download_data(&self, _request: Option<&mut Urlrequest>, data: *const u8, data_length: usize) {
            if data.is_null() {
                return;
            }
            let bytes = unsafe { std::slice::from_raw_parts(data, data_length) };
            let mut body = self.body.lock().unwrap_or_else(|e| e.into_inner());
            if body.len() + bytes.len() <= MAX_BODY {
                body.extend_from_slice(bytes);
            }
        }

        fn on_request_complete(&self, request: Option<&mut Urlrequest>) {
            let body = std::mem::take(&mut *self.body.lock().unwrap_or_else(|e| e.into_inner()));
            let Some(done) = self.done.lock().unwrap_or_else(|e| e.into_inner()).take() else { return };
            match request {
                Some(r) if r.request_status() == UrlrequestStatus::SUCCESS => {
                    let status = r.response().map(|r| r.status()).unwrap_or(0);
                    done(Ok((status.clamp(0, 999) as u16, body)));
                }
                _ => done(Err("the network request failed".into())),
            }
        }
    }
}
