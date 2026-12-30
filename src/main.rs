//! Wisp: a small, privacy-focused WebKitGTK browser.

mod browser;
mod config;
mod downloads;
mod icons;
mod launch;
mod native;
mod plugins;
mod privacy;
mod state;
mod sync;
mod tooltip;
mod vault;
mod bigcopy;
mod runtime;
mod settings;
mod share;
mod signing;
mod perf;
mod useragent;
mod update;

use browser::{BrowserWindow, Shared};
use gtk::prelude::*;
use gtk::{gio, glib};
use std::cell::RefCell;
use std::rc::Rc;

const APP_ID: &str = "io.github.wisp.Browser";

const HELP: &str = "Usage: wisp [URL...]

Options:
  --version     Show version
  --help        Show this help

Settings: ~/.config/wisp/config.json
Plugins:  ~/.local/share/wisp/plugins/<id>/plugin.json
";

fn main() -> glib::ExitCode {
    // Handled here so the output goes to this terminal, not a running instance.
    let argv: Vec<String> = std::env::args().skip(1).collect();
    if argv.iter().any(|a| a == "--version") {
        println!("wisp {}", env!("CARGO_PKG_VERSION"));
        return glib::ExitCode::SUCCESS;
    }
    if argv.iter().any(|a| a == "--help" || a == "-h") {
        print!("{HELP}");
        return glib::ExitCode::SUCCESS;
    }

    // First, before GLib, libsoup or WebKit could pick a TLS backend or
    // start a thread.
    configure_tls();

    // wisp-core: its folders, and GLib's main loop and libsoup to run on.
    config::set_dirs(config::Dirs {
        config: glib::user_config_dir().join(config::APP_NAME),
        data: glib::user_data_dir().join(config::APP_NAME),
        cache: glib::user_cache_dir().join(config::APP_NAME),
    });
    wisp_core::rt::install(Box::new(runtime::Glib::new()));
    let cfg = config::Config::load();
    configure_rendering(&cfg);

    // One process serves every window: launching wisp again opens a window
    // (or, given links, tabs) in the running instance instead of starting a
    // second browser.
    let app = gtk::Application::builder()
        .application_id(APP_ID)
        .flags(gio::ApplicationFlags::HANDLES_COMMAND_LINE)
        .build();

    let cfg = RefCell::new(Some(cfg));
    let shared: Rc<RefCell<Option<Rc<Shared>>>> = Rc::new(RefCell::new(None));
    let on_exit = shared.clone();
    // Links given while the vault's window is up.
    let waiting: Rc<RefCell<Option<Vec<String>>>> = Rc::new(RefCell::new(None));
    let get_shared = {
        let shared = shared.clone();
        Rc::new(move |app: &gtk::Application| shared.borrow_mut().get_or_insert_with(|| Shared::new(app, cfg.take().unwrap_or_default())).clone())
    };
    let open = {
        let get_shared = get_shared.clone();
        Rc::new(move |app: &gtk::Application, uris: Vec<String>, starting: bool| {
            let shared = get_shared(app);
            // No page loads before the content filters (ad and tracker
            // blocking, the HTTPS upgrade) are in force.
            let hold = app.hold();
            let s = shared.clone();
            shared.plugins.when_filters_ready(move || {
                open_window(&s, uris, starting);
                drop(hold);
            });
        })
    };
    app.connect_command_line(move |app, cmd| {
        let args: Vec<String> = cmd
            .arguments()
            .iter()
            .skip(1)
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let uris: Vec<String> = args
            .iter()
            .filter(|a| !a.starts_with("--"))
            .map(|a| {
                // Local files given as paths become file:// URIs.
                let file = cmd.create_file_for_arg(a);
                if !a.contains(':') && file.query_exists(None::<&gio::Cancellable>) {
                    file.uri().to_string()
                } else {
                    a.clone()
                }
            })
            .collect();
        let starting = shared.borrow().is_none();
        // Before the first window: the vault (saved passwords, bookmarks,
        // history, tabs) is set up, or unlocked. Links that come in while
        // it asks open once it's done.
        if starting && vault::get().wants_password() && std::env::var_os("WISP_SCREENSHOT").is_none() {
            let first = waiting.borrow().is_none();
            waiting.borrow_mut().get_or_insert_with(Vec::new).extend(uris);
            if first {
                // The box goes on the browser's window (blank until it's
                // answered), as it does when asked for from the menu, not
                // in a window of its own.
                let kind = if vault::get().exists() { vault::Ask::Unlock } else { vault::Ask::Setup };
                let hold = app.hold();
                let shared = get_shared(app);
                let (app2, waiting) = (app.clone(), waiting.clone());
                shared.clone().plugins.when_filters_ready(move || {
                    let win = shared.waiting_window();
                    vault::ask(&app2, Some(&win.gtk_window()), kind, move |_| {
                        let uris = waiting.borrow_mut().take().unwrap_or_default();
                        // Closed with its X: Wisp quits, links and all ("Not
                        // now" is how it opens locked).
                        if vault::closed() {
                            win.gtk_window().close();
                        } else {
                            win.fill_after_unlock(&uris);
                            after_first_window(&shared, &win);
                            test_hooks(&win);
                        }
                        drop(hold);
                    });
                });
            }
            return glib::ExitCode::SUCCESS;
        }
        open(app, uris, starting);
        glib::ExitCode::SUCCESS
    });
    // Write history that hasn't been saved yet.
    app.connect_shutdown(move |_| {
        if let Some(shared) = on_exit.borrow().as_ref() {
            shared.state.save_now();
        }
    });
    app.run()
}

/// A window for `uris` (or the last session's tabs, at the start of a run),
/// or tabs in the window already open.
fn open_window(shared: &Rc<Shared>, uris: Vec<String>, starting: bool) {
    // The first window of a run brings back the last session's tabs, if asked to.
    let restored = if starting && uris.is_empty() { shared.restore_session() } else { None };
    // Links from a later launch open as tabs in the window already open.
    let reused = if !starting && !uris.is_empty() { shared.open_in_tabs(&uris) } else { None };
    let window = restored.or(reused).unwrap_or_else(|| BrowserWindow::new(shared, &uris));
    if starting {
        after_first_window(shared, &window);
    } else {
        window.warn_if_outdated();
    }
    test_hooks(&window);
}

/// What follows the first window of a run.
fn after_first_window(shared: &Rc<Shared>, window: &Rc<BrowserWindow>) {
    window.warn_if_outdated();
    if shared.config.borrow().check_updates_at_start {
        window.check_updates_quietly();
    }
    shared.ask_about_shadowed_plugins();
    shared.ask_about_new_plugins();
}

fn test_hooks(window: &Rc<BrowserWindow>) {
    if let Ok(path) = std::env::var("WISP_SCREENSHOT") {
        let secs = std::env::var("WISP_SCREENSHOT_DELAY").ok().and_then(|s| s.parse().ok()).unwrap_or(8);
        window.screenshot_and_quit(path, std::time::Duration::from_secs(secs));
    }
    if let Ok(file) = std::env::var("WISP_PERF_SCRIPT") {
        window.run_perf(file);
    }
    // For testing pop-ups: WISP_OPEN_ACTION=plugin/action presses that button.
    if let Some((plugin, action)) = std::env::var("WISP_OPEN_ACTION").ok().and_then(|a| a.split_once('/').map(|(p, a)| (p.to_string(), a.to_string()))) {
        let w = window.clone();
        glib::timeout_add_local_once(std::time::Duration::from_secs(3), move || w.run_plugin_action(&plugin, &action));
    }
}

/// GStreamer's GPU video decoders: VA-API (Intel, AMD) through the `va` and
/// older `vaapi` plugins, and NVIDIA's NVDEC.
const HARDWARE_DECODERS: &[&str] = &[
    "vah264dec", "vah265dec", "vavp8dec", "vavp9dec", "vaav1dec", "vampeg2dec",
    "vaapih264dec", "vaapih265dec", "vaapivp8dec", "vaapivp9dec", "vaapiav1dec", "vaapimpeg2dec",
    "vaapidecodebin", "nvh264dec", "nvh265dec", "nvvp8dec", "nvvp9dec", "nvav1dec",
    "nvmpeg2videodec", "nvh264sldec", "nvh265sldec",
];

/// Pick the renderer (and whether JavaScript is compiled) through environment
/// variables, before GTK or WebKit read them. Variables the user set
/// themselves always win.
fn configure_rendering(cfg: &config::Config) {
    let mut vars: Vec<(&str, String)> = Vec::new();
    if !cfg.hardware_acceleration {
        // Page content drawn by the CPU and a cairo-drawn UI keep text crisp,
        // and keep ~100 MB of GPU driver out of the UI process.
        vars.push(("GSK_RENDERER", "cairo".into()));
        vars.push(("WEBKIT_SKIA_ENABLE_CPU_RENDERING", "1".into()));
    }
    if !cfg.gpu_decode {
        // Video decoded by the CPU: GStreamer otherwise picks the GPU's
        // decoder wherever a VA-API or NVDEC driver is installed, and some
        // drivers hand back damaged frames (green flashes every few seconds)
        // or stall (streaming sites' videos stopped after a minute).
        let ranks: Vec<String> = HARDWARE_DECODERS.iter().map(|d| format!("{d}:NONE")).collect();
        vars.push(("GST_PLUGIN_FEATURE_RANK", ranks.join(",")));
    }
    if !cfg.gpu_video {
        // Video frames reach the page as plain pictures, not GPU textures.
        vars.push(("WEBKIT_GST_DISABLE_GL_SINK", "1".into()));
    }
    if cfg.gpu_compositing || cfg.hardware_acceleration {
        // Handing frames to the UI as DMA-BUFs hangs the UI thread on some
        // drivers; shared memory works everywhere.
        vars.push(("WEBKIT_DMABUF_RENDERER_FORCE_SHM", "1".into()));
        // WebKit otherwise takes the first render node, which on hybrid
        // systems can be an idle GPU that isn't driving the display.
        if let Some(node) = display_render_node() {
            vars.push(("WEBKIT_WEB_RENDER_DEVICE_FILE", node));
        }
    } else {
        // GPU compositing off: the same drawing path, done on the CPU (Mesa's
        // software GL and Skia's CPU renderer), frames shared in memory. Not
        // WebKit's own "no compositing" mode, which aborts on YouTube.
        vars.push(("WEBKIT_DMABUF_RENDERER_FORCE_SHM", "1".into()));
        vars.push(("LIBGL_ALWAYS_SOFTWARE", "1".into()));
        vars.push(("WEBKIT_SKIA_ENABLE_CPU_RENDERING", "1".into()));
    }
    // Streams given to the page's own video player as an HLS playlist
    // (.m3u8), which WebKitGTK leaves out unless asked. Many sites hand them
    // straight to any browser that says it's Safari, as Wisp does.
    vars.push(("WEBKIT_GST_ENABLE_HLS_SUPPORT", "1".into()));
    if cfg.no_jit {
        // JavaScriptCore reads its options from JSC_* variables, and the web
        // processes inherit ours: scripts then run in the interpreter only.
        vars.push(("JSC_useJIT", "0".into()));
    }
    for (key, value) in vars {
        if std::env::var_os(key).is_none() {
            // SAFETY: no other threads exist yet.
            unsafe { std::env::set_var(key, value) };
        }
    }
}

/// HTTPS through OpenSSL when Wisp's build brought glib-networking's OpenSSL
/// module (lib/gio, next to the program; .github/build-tls-module.sh): its
/// keys are agreed with X25519 and ML-KEM together, where Debian's GnuTLS
/// uses X25519 alone. The web pages' network process, started by WebKit,
/// inherits this. Without the module, or with GIO_USE_TLS set by the user,
/// it's GLib's own choice, as before.
fn configure_tls() {
    if std::env::var_os("GIO_USE_TLS").is_some() {
        return;
    }
    let Some(dir) = std::env::current_exe().ok().and_then(|exe| exe.parent().map(|d| d.join("lib").join("gio"))) else {
        return;
    };
    if !dir.join("libgioopenssl.so").is_file() {
        return;
    }
    let mut modules = std::ffi::OsString::from(dir.as_os_str());
    if let Some(more) = std::env::var_os("GIO_EXTRA_MODULES").filter(|m| !m.is_empty()) {
        modules.push(":");
        modules.push(more);
    }
    // SAFETY: no other threads exist yet.
    unsafe {
        std::env::set_var("GIO_EXTRA_MODULES", modules);
        std::env::set_var("GIO_USE_TLS", "openssl");
    }
}

/// The render node (/dev/dri/renderD*) of the GPU with a connected display.
fn display_render_node() -> Option<String> {
    let drm = std::path::Path::new("/sys/class/drm");
    for entry in std::fs::read_dir(drm).ok()?.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        // Connectors look like "card1-HDMI-A-2".
        let Some((card, _)) = name.split_once('-') else { continue };
        let connected = std::fs::read_to_string(entry.path().join("status")).is_ok_and(|s| s.trim() == "connected");
        if !connected || !card.starts_with("card") {
            continue;
        }
        let nodes = std::fs::read_dir(drm.join(card).join("device/drm")).ok()?;
        for node in nodes.flatten() {
            let node = node.file_name().to_string_lossy().into_owned();
            if node.starts_with("renderD") {
                return Some(format!("/dev/dri/{node}"));
            }
        }
    }
    None
}
