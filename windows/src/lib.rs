//! Wisp for Windows: desktop Wisp's toolbar, tab strip and ☰ menu, drawn by
//! Chromium (CEF's Views, in its own "Alloy" style: none of Chrome's own
//! toolbar or services), around the same core as every other Wisp.
//!
//! Privacy, as everywhere else in Wisp: no logs, nothing written but what
//! the settings say to keep, and none of Chromium's own calls home (updates,
//! spelling dictionaries, prediction, media routing...): they're switched
//! off before Chromium starts.

use cef::*;
use std::sync::{Arc, Mutex};

mod clipboard;
mod host;
mod logins;
mod pages;
mod plugins;
mod renderer;
mod ui;

/// Start Wisp, or (when Chromium starts it again as one of its helper
/// processes) that helper. What it returns is the exit code.
pub fn run(args: &args::Args, sandbox_info: *mut u8) -> i32 {
    let _ = api_hash(sys::CEF_API_VERSION_LAST, 0);
    let Some(cmd) = args.as_cmd_line() else { return 1 };
    let helper = cmd.has_switch(Some(&CefString::from("type"))) == 1;

    // Read before Chromium starts: the settings decide its switches.
    if !helper {
        host::load_windows_settings();
        host::start_core();
    }
    let mut app = WispApp::new();
    let code = execute_process(Some(args.as_main_args()), Some(&mut app), sandbox_info);
    if helper || code >= 0 {
        return code.max(0);
    }

    let dirs = host::dirs();
    let config = host::config_at_start();
    let persistent = config.get("persistent_profile").and_then(|v| v.as_bool()).unwrap_or(false);
    let root = dirs.cache.join("chromium");
    if !persistent {
        // Nothing of the last run's browsing is kept: the profile is in
        // memory, and what Chromium itself kept here goes.
        let _ = std::fs::remove_dir_all(&root);
    }
    let _ = std::fs::create_dir_all(&root);
    let profile = if persistent { dirs.data.join("profile").to_string_lossy().into_owned() } else { String::new() };
    let user_agent = config.get("user_agent").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let no_jit = config.get("no_jit").and_then(|v| v.as_bool()).unwrap_or(false);

    let settings = Settings {
        no_sandbox: (!cfg!(feature = "sandbox")) as _,
        // Chromium's switches can't be given on Wisp's command line (a
        // changed shortcut can't open a debugging port, change the proxy
        // or switch off what Wisp switches off). A debug build, for working
        // on Wisp, still takes them.
        command_line_args_disabled: (!cfg!(debug_assertions)) as _,
        // No logs. (A debug build, for working on Wisp, writes them to the
        // terminal if WISP_LOG is set.)
        log_severity: if cfg!(debug_assertions) && std::env::var_os("WISP_LOG").is_some() { LogSeverity::INFO } else { LogSeverity::DISABLE },
        root_cache_path: CefString::from(root.to_string_lossy().as_ref()),
        cache_path: CefString::from(profile.as_str()),
        persist_session_cookies: 0,
        user_agent: CefString::from(user_agent.as_str()),
        accept_language_list: CefString::from("en-US,en"),
        javascript_flags: CefString::from(if no_jit { "--jitless" } else { "" }),
        background_color: 0xFFFFFFFF,
        ..Default::default()
    };
    if initialize(Some(args.as_main_args()), Some(&settings), Some(&mut app), sandbox_info) != 1 {
        return 1;
    }
    run_message_loop();
    shutdown();
    if !persistent {
        let _ = std::fs::remove_dir_all(&root);
    }
    0
}

/// On Windows: what bootstrap.exe (as Wisp.exe) calls in wisp.dll.
#[cfg(all(windows, feature = "sandbox"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn RunWinMain(instance: sys::HINSTANCE, _command_line: *const u8, _show: i32, sandbox_info: *mut u8) -> i32 {
    let args = args::Args::from(MainArgs { instance });
    run(&args, sandbox_info)
}

/// Chromium's switches. Only the browser process's own: the helpers it
/// starts are given theirs by Chromium.
fn privacy_switches(cl: &CommandLine) {
    let on = |name: &str| cl.append_switch(Some(&CefString::from(name)));
    let set = |name: &str, value: &str| cl.append_switch_with_value(Some(&CefString::from(name)), Some(&CefString::from(value)));
    // Nothing Chromium does by itself in the background: updates of its
    // components, reporting, pings for <a ping>, prediction.
    for name in [
        "disable-background-networking",
        "disable-component-update",
        "disable-domain-reliability",
        "disable-breakpad",
        "disable-sync",
        "disable-client-side-phishing-detection",
        "disable-default-apps",
        // Not even the spellcheck dictionaries' download.
        "disable-spell-checking",
        "disable-gpu-shader-disk-cache",
        "no-pings",
        "no-first-run",
        "no-default-browser-check",
    ] {
        on(name);
    }
    set(
        "disable-features",
        "Translate,OptimizationHints,OptimizationGuideModelDownloading,MediaRouter,DialMediaRouteProvider,\
         AutofillServerCommunication,CertificateTransparencyComponentUpdater,NetworkTimeServiceQuerying,\
         BrowsingTopics,InterestGroupStorage,PrivacySandboxAdsAPIs,AttributionReportingCrossAppWeb,FedCm,\
         SpeculationRulesPrefetchFuture,Prerender2,\
         kAimEnabled,kAimServerEligibilityEnabled,kAimServerRequestOnStartupEnabled,kAimServerRequestOnIdentityChangeEnabled",
    );
    // Chromium's own Google services (asking whether "AI Mode" is
    // available, connecting ahead to the search engine, Google's APIs) are
    // sent to an address that can't exist, which Chromium answers itself:
    // they reach nothing, whatever they are and however they're switched
    // on. Pages still reach Google like any other site.
    for name in ["google-base-url", "google-apis-url", "gaia-url", "lso-url"] {
        set(name, "https://google.invalid/");
    }
    // Pages on the internet can't reach this computer or the local network:
    // requests are refused by Wisp (`ui::local_refused`), but WebSockets
    // never come by there. Chromium's own check covers them, and names that
    // turn out to be local; what it would ask about is refused
    // (`quiet_preferences`).
    set("enable-features", "LocalNetworkAccessChecks,LocalNetworkAccessChecksWebSockets,LocalNetworkAccessChecksWebTransport");
    // WebRTC never reveals the computer's own addresses, nor goes around a
    // proxy.
    set("force-webrtc-ip-handling-policy", "disable_non_proxied_udp");
    let route = host::route();
    match &route {
        host::Route::Tor(address) => {
            // Everything through Tor; nothing looked up by this computer.
            set("proxy-server", &format!("socks5://{address}"));
            set("host-resolver-rules", "MAP * ~NOTFOUND , EXCLUDE 127.0.0.1");
            // Not even to Tor.
            set("proxy-bypass-list", "*.invalid");
        }
        host::Route::System => {
            // Without Tor, .onion names (and the address above) are never
            // sent to the computer's own name servers.
            set("host-resolver-rules", "MAP *.onion ~NOTFOUND , MAP *.invalid ~NOTFOUND");
        }
    }
    let config = host::config_at_start();
    let flag = |k: &str, default: bool| config.get(k).and_then(|v| v.as_bool()).unwrap_or(default);
    if !host::graphics_card() {
        on("disable-gpu");
    }
    if !flag("webgl", true) {
        on("disable-webgl");
    }
}

wrap_app! {
    pub struct WispApp {}

    impl App {
        fn on_before_command_line_processing(&self, process_type: Option<&CefString>, command_line: Option<&mut CommandLine>) {
            let browser = process_type.map(|p| p.to_string().is_empty()).unwrap_or(true);
            if let (true, Some(cl)) = (browser, command_line) {
                privacy_switches(cl);
            }
        }

        fn on_register_custom_schemes(&self, registrar: Option<&mut SchemeRegistrar>) {
            // Wisp's own pages (wisp://settings...): shown only by Wisp, never
            // opened, framed or read by a web page.
            // Plugins' pages (wisp-plugin://passwords/list.html) the same.
            if let Some(r) = registrar {
                let options = SchemeOptions::STANDARD.get_raw() | SchemeOptions::SECURE.get_raw() | SchemeOptions::DISPLAY_ISOLATED.get_raw();
                r.add_custom_scheme(Some(&CefString::from("wisp")), options as _);
                r.add_custom_scheme(Some(&CefString::from("wisp-plugin")), options as _);
            }
        }

        fn browser_process_handler(&self) -> Option<BrowserProcessHandler> {
            Some(WispProcess::new())
        }

        fn render_process_handler(&self) -> Option<RenderProcessHandler> {
            Some(renderer::Renderer::new())
        }
    }
}

wrap_browser_process_handler! {
    struct WispProcess {}

    impl BrowserProcessHandler {
        fn default_request_context_handler(&self) -> Option<RequestContextHandler> {
            Some(ui::TablessRequests::new())
        }

        fn on_context_initialized(&self) {
            if let Some(ctx) = request_context_get_global_context() {
                quiet_preferences(&ctx);
                let mut factory = pages::Pages::new();
                ctx.register_scheme_handler_factory(Some(&CefString::from("wisp")), None, Some(&mut factory));
                let mut factory = pages::Pages::new();
                ctx.register_scheme_handler_factory(Some(&CefString::from("wisp-plugin")), None, Some(&mut factory));
            }
            plugins::load();
            ui::open_window();
        }

        fn on_already_running_app_relaunch(&self, _command_line: Option<&mut CommandLine>, _current_directory: Option<&CefString>) -> std::os::raw::c_int {
            // Wisp started again: a new tab in the window already open.
            ui::later(|| ui::command(ui::NEW_TAB, -1));
            1
        }
    }
}

fn value_bool(b: bool) -> Option<Value> {
    let v = value_create()?;
    v.set_bool(b as _);
    Some(v)
}

fn value_int(i: i32) -> Option<Value> {
    let v = value_create()?;
    v.set_int(i);
    Some(v)
}

fn value_str(s: &str) -> Option<Value> {
    let v = value_create()?;
    v.set_string(Some(&CefString::from(s)));
    Some(v)
}

/// Chromium's preferences that would otherwise reach out: spelling
/// dictionaries are fetched from Google, addresses are "predicted", forms
/// and passwords are offered to be kept.
fn quiet_preferences(ctx: &RequestContext) {
    let config = host::config_at_start();
    let third_party = config.get("block_third_party_cookies").and_then(|v| v.as_bool()).unwrap_or(true);
    let prefs: Vec<(&str, Option<Value>)> = vec![
        ("browser.enable_spellchecking", value_bool(false)),
        ("spellcheck.use_spelling_service", value_bool(false)),
        ("net.network_prediction_options", value_int(2)),
        ("alternate_error_pages.enabled", value_bool(false)),
        ("search.suggest_enabled", value_bool(false)),
        // Chromium's own search engine (Wisp's address bar has its own):
        // with none, nothing of Chromium's asks Google about itself.
        ("default_search_provider.enabled", value_bool(false)),
        ("translate.enabled", value_bool(false)),
        ("credentials_enable_service", value_bool(false)),
        ("autofill.profile_enabled", value_bool(false)),
        ("autofill.credit_card_enabled", value_bool(false)),
        ("webrtc.ip_handling_policy", value_str("disable_non_proxied_udp")),
        ("profile.block_third_party_cookies", value_bool(third_party)),
        // 2: blocked. Pages don't ask to send notifications.
        ("profile.default_content_setting_values.notifications", value_int(2)),
        // Nor to reach the local network or this computer.
        ("profile.default_content_setting_values.local_network_access", value_int(2)),
        ("profile.default_content_setting_values.local_network", value_int(2)),
        ("profile.default_content_setting_values.loopback_network", value_int(2)),
    ];
    for (name, value) in prefs {
        if let Some(mut v) = value {
            let mut error = CefString::default();
            ctx.set_preference(Some(&CefString::from(name)), Some(&mut v), Some(&mut error));
        }
    }
    // The same by Chromium's names for them (which it takes only with a
    // profile on disk).
    if config.get("persistent_profile").and_then(|v| v.as_bool()).unwrap_or(false) {
        for kind in [ContentSettingTypes::LOCAL_NETWORK, ContentSettingTypes::LOOPBACK_NETWORK] {
            ctx.set_content_setting(None, None, kind, ContentSettingValues::BLOCK);
        }
    }
}

/// A job for Chromium's UI thread, from any thread.
pub(crate) fn to_ui(f: impl FnOnce() + Send + 'static) {
    let mut task = SendTask::new(Arc::new(Mutex::new(Some(Box::new(f)))));
    post_task(ThreadId::UI, Some(&mut task));
}

/// The same, `ms` milliseconds from now.
pub(crate) fn to_ui_after(ms: i64, f: impl FnOnce() + Send + 'static) {
    let mut task = SendTask::new(Arc::new(Mutex::new(Some(Box::new(f)))));
    post_delayed_task(ThreadId::UI, Some(&mut task), ms);
}

type SendJob = Arc<Mutex<Option<Box<dyn FnOnce() + Send>>>>;

wrap_task! {
    struct SendTask {
        job: SendJob,
    }

    impl Task {
        fn execute(&self) {
            let job = self.job.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(job) = job {
                job();
            }
        }
    }
}
