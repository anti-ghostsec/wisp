//! In Chromium's page processes: each enabled plugin's scripts and styles
//! go into a frame the moment its script context is made, before any of the
//! page's own scripts. A plugin's scripts get its `wisp` API as an argument;
//! the native function behind it (which sends the call to Wisp) is never
//! anywhere a page can reach.
//!
//! What the plugins are comes from Wisp itself (with each tab, and again
//! when plugins are turned on or off): a page process reads no files.

use cef::*;
use serde_json::Value as Json;
use std::cell::{Cell, RefCell};
use std::os::raw::c_int;

struct Script {
    matches: Vec<regex::Regex>,
    excludes: Vec<regex::Regex>,
    js: String,
    css: String,
    start: bool,
    all_frames: bool,
    page: bool,
}

struct PluginCode {
    id: String,
    prelude: String,
    scripts: Vec<Script>,
}

/// A plugin's API in one frame's script context.
struct Bridge {
    frame: String,
    plugin: String,
    context: V8Context,
    resolve: V8Value,
    emit: V8Value,
}

thread_local! {
    static CODE: RefCell<Vec<std::rc::Rc<PluginCode>>> = const { RefCell::new(Vec::new()) };
    static BRIDGES: RefCell<Vec<Bridge>> = const { RefCell::new(Vec::new()) };
    static HAVE_CODE: Cell<bool> = const { Cell::new(false) };
}

fn cs(s: &str) -> CefString {
    CefString::from(s)
}

fn regexes(v: &Json) -> Vec<regex::Regex> {
    v.as_array().map(|a| a.iter().filter_map(|s| s.as_str()).filter_map(|s| regex::Regex::new(s).ok()).collect()).unwrap_or_default()
}

fn set_code(json: &str) {
    let Ok(Json::Array(list)) = serde_json::from_str::<Json>(json) else { return };
    let code: Vec<std::rc::Rc<PluginCode>> = list
        .iter()
        .filter_map(|p| {
            Some(std::rc::Rc::new(PluginCode {
                id: p["id"].as_str()?.to_string(),
                prelude: p["prelude"].as_str()?.to_string(),
                scripts: p["scripts"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .map(|s| Script {
                                matches: regexes(&s["matches"]),
                                excludes: regexes(&s["excludes"]),
                                js: s["js"].as_str().unwrap_or("").to_string(),
                                css: s["css"].as_str().unwrap_or("").to_string(),
                                start: s["start"].as_bool().unwrap_or(false),
                                all_frames: s["all_frames"].as_bool().unwrap_or(false),
                                page: s["page"].as_bool().unwrap_or(false),
                            })
                            .collect()
                    })
                    .unwrap_or_default(),
            }))
        })
        .collect();
    CODE.with(|c| *c.borrow_mut() = code);
    HAVE_CODE.with(|h| h.set(true));
}

/// Runs code in a frame's script context. Only ever Wisp's own: the
/// plugins' files and the code above, as Wisp's browser process sent them;
/// never anything from a page or the network.
fn eval(ctx: &V8Context, code: &str, name: &str) -> Option<V8Value> {
    let mut ret: Option<V8Value> = None;
    let mut exc: Option<V8Exception> = None;
    ctx.eval(Some(&cs(code)), Some(&cs(name)), 1, Some(&mut ret), Some(&mut exc));
    ret
}

fn call(ctx: &V8Context, f: &V8Value, args: Vec<Option<V8Value>>) -> Option<V8Value> {
    let mut c = ctx.clone();
    f.execute_function_with_context(Some(&mut c), None, Some(&args))
}

/// Runs `f(api)` now (document_start) or once the document is parsed.
const RUNNER: &str = r#"(function (f, api, start) {
  if (start || document.readyState !== "loading") { try { f(api); } catch (e) {} }
  else document.addEventListener("DOMContentLoaded", () => { try { f(api); } catch (e) {} }, { once: true });
})"#;

fn inject(frame: &Frame, ctx: &V8Context) {
    let url = CefString::from(&frame.url()).to_string();
    let main = frame.is_main() == 1;
    let frame_id = CefString::from(&frame.identifier()).to_string();
    let code: Vec<std::rc::Rc<PluginCode>> = CODE.with(|c| c.borrow().clone());
    let Some(runner) = eval(ctx, RUNNER, "wisp:runner") else { return };
    for p in code {
        let mut api: Option<V8Value> = None;
        for s in &p.scripts {
            if !(main || s.all_frames) || !s.matches.iter().any(|r| r.is_match(&url)) || s.excludes.iter().any(|r| r.is_match(&url)) {
                continue;
            }
            let source = format!("wisp-plugin://{}/", p.id);
            if !s.css.is_empty() {
                let quoted = serde_json::to_string(&s.css).unwrap_or_default();
                let js = format!(
                    "(function (api) {{ const s = document.createElement('style'); s.textContent = {quoted}; \
                     const add = () => (document.head || document.documentElement).appendChild(s); \
                     if (document.documentElement) add(); else document.addEventListener('DOMContentLoaded', add, {{ once: true }}); }})"
                );
                if let Some(f) = eval(ctx, &js, &source) {
                    call(ctx, &runner, vec![Some(f), v8_value_create_null(), v8_value_create_bool(1)]);
                }
            }
            if s.js.is_empty() {
                continue;
            }
            if s.page {
                // Scripts that are meant to run as the page's own (the
                // fingerprint shield): no API.
                if let Some(f) = eval(ctx, &format!("(function () {{\n{}\n}})", s.js), &source) {
                    call(ctx, &runner, vec![Some(f), v8_value_create_null(), v8_value_create_bool(s.start as c_int)]);
                }
                continue;
            }
            if api.is_none() {
                api = make_api(&p, &frame_id, ctx);
            }
            let Some(api) = api.clone() else { continue };
            if let Some(f) = eval(ctx, &format!("(function (wisp) {{\n{}\n}})", s.js), &source) {
                call(ctx, &runner, vec![Some(f), Some(api), v8_value_create_bool(s.start as c_int)]);
            }
        }
    }
}

fn make_api(p: &PluginCode, frame_id: &str, ctx: &V8Context) -> Option<V8Value> {
    let mut handler = Native::new(p.id.clone(), frame_id.to_string());
    let native = v8_value_create_function(Some(&cs("wisp")), Some(&mut handler))?;
    let prelude = eval(ctx, &p.prelude, &format!("wisp-plugin://{}/wisp-api.js", p.id))?;
    call(ctx, &prelude, vec![Some(native)])
}

fn arg(args: Option<&[Option<V8Value>]>, i: usize) -> Option<V8Value> {
    args.and_then(|a| a.get(i)).and_then(|v| v.clone())
}

wrap_v8_handler! {
    struct Native {
        plugin: String,
        frame: String,
    }

    impl V8Handler {
        fn execute(&self, _name: Option<&CefString>, _object: Option<&mut V8Value>, arguments: Option<&[Option<V8Value>]>, _retval: Option<&mut Option<V8Value>>, _exception: Option<&mut CefString>) -> c_int {
            let Some(op) = arg(arguments, 0).filter(|v| v.is_string() == 1) else { return 1 };
            let op = CefString::from(&op.string_value()).to_string();
            let Some(ctx) = v8_context_get_current_context() else { return 1 };
            if op == "__register" {
                let (Some(resolve), Some(emit)) = (arg(arguments, 3), arg(arguments, 4)) else { return 1 };
                if resolve.is_function() != 1 || emit.is_function() != 1 {
                    return 1;
                }
                let (plugin, frame) = (self.plugin.clone(), self.frame.clone());
                BRIDGES.with(|b| {
                    let mut b = b.borrow_mut();
                    // Once per plugin and context.
                    let mut c = ctx.clone();
                    if b.iter().any(|x| x.plugin == plugin && x.context.is_same(Some(&mut c)) == 1) {
                        return;
                    }
                    b.push(Bridge { frame, plugin, context: ctx.clone(), resolve, emit });
                });
                return 1;
            }
            let args = arg(arguments, 1).filter(|v| v.is_string() == 1).map(|v| CefString::from(&v.string_value()).to_string()).unwrap_or_default();
            let id = arg(arguments, 2).map(|v| v.int_value()).unwrap_or(0);
            if args.len() > 8 << 20 {
                return 1;
            }
            let (Some(frame), Some(message)) = (ctx.frame(), process_message_create(Some(&cs("wisp_call")))) else { return 1 };
            if let Some(list) = message.argument_list() {
                list.set_string(0, Some(&cs(&self.plugin)));
                list.set_string(1, Some(&cs(&op)));
                list.set_string(2, Some(&cs(&args)));
                list.set_int(3, id);
            }
            let mut message = message;
            frame.send_process_message(ProcessId::BROWSER, Some(&mut message));
            1
        }
    }
}

fn bridge_for(frame: &str, plugin: &str) -> Option<(V8Context, V8Value, V8Value)> {
    BRIDGES.with(|b| {
        b.borrow()
            .iter()
            .rev()
            .find(|x| x.frame == frame && x.plugin == plugin)
            .map(|x| (x.context.clone(), x.resolve.clone(), x.emit.clone()))
    })
}

wrap_render_process_handler! {
    pub struct Renderer {}

    impl RenderProcessHandler {
        fn on_browser_created(&self, _browser: Option<&mut Browser>, extra_info: Option<&mut DictionaryValue>) {
            if let Some(d) = extra_info {
                let json = CefString::from(&d.string(Some(&cs("wisp_plugins")))).to_string();
                if !json.is_empty() {
                    set_code(&json);
                }
            }
        }

        fn on_context_created(&self, _browser: Option<&mut Browser>, frame: Option<&mut Frame>, context: Option<&mut V8Context>) {
            if let (Some(f), Some(c)) = (frame, context) {
                if HAVE_CODE.with(|h| h.get()) {
                    inject(f, c);
                }
            }
        }

        fn on_context_released(&self, _browser: Option<&mut Browser>, _frame: Option<&mut Frame>, context: Option<&mut V8Context>) {
            if let Some(c) = context {
                BRIDGES.with(|b| b.borrow_mut().retain(|x| x.context.is_same(Some(c)) != 1));
            }
        }

        fn on_process_message_received(&self, _browser: Option<&mut Browser>, frame: Option<&mut Frame>, source_process: ProcessId, message: Option<&mut ProcessMessage>) -> c_int {
            if source_process != ProcessId::BROWSER {
                return 0;
            }
            let (Some(frame), Some(message)) = (frame, message) else { return 0 };
            let name = CefString::from(&message.name()).to_string();
            let Some(list) = message.argument_list() else { return 0 };
            let text = |i: usize| CefString::from(&list.string(i)).to_string();
            match name.as_str() {
                "wisp_plugins" => {
                    set_code(&text(0));
                    1
                }
                "wisp_reply" => {
                    let frame_id = CefString::from(&frame.identifier()).to_string();
                    if let Some((ctx, resolve, _)) = bridge_for(&frame_id, &text(0)) {
                        call(&ctx, &resolve, vec![v8_value_create_int(list.int(1)), v8_value_create_bool(list.bool(2)), v8_value_create_string(Some(&cs(&text(3))))]);
                    }
                    1
                }
                "wisp_emit" => {
                    let frame_id = CefString::from(&frame.identifier()).to_string();
                    if let Some((ctx, _, emit)) = bridge_for(&frame_id, &text(0)) {
                        call(&ctx, &emit, vec![v8_value_create_string(Some(&cs(&text(1)))), v8_value_create_string(Some(&cs(&text(2))))]);
                    }
                    1
                }
                _ => 0,
            }
        }
    }
}
