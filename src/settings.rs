//! The Settings window: each setting with its own tick box, list, number or
//! text field, on a few pages.

use crate::config::Config;
use crate::useragent;
use gtk::prelude::*;
use std::cell::RefCell;
use std::rc::Rc;

/// Puts what a control shows into the settings, or says what's wrong with it.
type Put = Box<dyn Fn(&mut Config) -> Result<(), String>>;
type Flag = fn(&mut Config) -> &mut bool;
type Number = fn(&mut Config) -> &mut u32;

const START: &str = "wisp:start";

struct Form {
    /// The settings as they were when the window opened.
    was: RefCell<Config>,
    puts: RefCell<Vec<Put>>,
}

/// A page of settings: headings, each with a card of rows.
struct Page<'a> {
    form: &'a Rc<Form>,
    all: gtk::Box,
    card: gtk::Box,
}

impl<'a> Page<'a> {
    fn new(form: &'a Rc<Form>) -> Self {
        let all = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(6).css_classes(["wisp-settings"]).build();
        Page { form, all, card: gtk::Box::default() }
    }

    fn group(&mut self, title: &str) {
        self.all.append(&gtk::Label::builder().label(title).xalign(0.0).css_classes(["heading"]).build());
        self.card = gtk::Box::builder().orientation(gtk::Orientation::Vertical).css_classes(["wisp-settings-card"]).build();
        self.all.append(&self.card);
    }

    fn put(&self, put: impl Fn(&mut Config) -> Result<(), String> + 'static) {
        self.form.puts.borrow_mut().push(Box::new(put));
    }

    /// A tick box; clicking its words ticks it too.
    fn check(&self, title: &str, about: &str, flag: Flag) {
        let check = gtk::CheckButton::builder().child(&words(title, about)).active(*flag(&mut self.form.was.borrow_mut())).build();
        self.card.append(&check);
        self.put(move |cfg| {
            *flag(cfg) = check.is_active();
            Ok(())
        });
    }

    /// `control` beside its words.
    fn row(&self, title: &str, about: &str, control: &(impl IsA<gtk::Widget> + IsA<gtk::Accessible>)) {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        let words = words(title, about);
        words.set_hexpand(true);
        control.set_valign(gtk::Align::Center);
        control.update_property(&[gtk::accessible::Property::Label(title)]);
        row.append(&words);
        row.append(control);
        self.card.append(&row);
    }

    fn number(&self, title: &str, about: &str, max: f64, step: f64, number: Number) {
        let spin = gtk::SpinButton::with_range(0.0, max, step);
        // One set by hand past the usual range stays as it is.
        let now = f64::from(*number(&mut self.form.was.borrow_mut()));
        spin.adjustment().set_upper(now.max(max));
        spin.set_value(now);
        self.row(title, about, &spin);
        self.put(move |cfg| {
            spin.update();
            *number(cfg) = spin.value_as_int().max(0) as u32;
            Ok(())
        });
    }

    fn entry(&self, title: &str, about: &str, text: &str, hint: &str) -> gtk::Entry {
        let entry = gtk::Entry::builder().text(text).placeholder_text(hint).width_chars(26).build();
        self.row(title, about, &entry);
        entry
    }

    /// Things you allowed before, ticked: untick one to be asked again.
    fn allowed(&mut self, title: &str, about: &str, list: fn(&mut Config) -> &mut Vec<String>) {
        let items = list(&mut self.form.was.borrow_mut()).clone();
        if items.is_empty() {
            return;
        }
        self.group(title);
        self.card.append(&words(about, ""));
        for item in items {
            let label = gtk::Label::builder().label(&item).wrap(true).wrap_mode(gtk::pango::WrapMode::WordChar).xalign(0.0).build();
            let check = gtk::CheckButton::builder().child(&label).active(true).build();
            self.card.append(&check);
            self.put(move |cfg| {
                if !check.is_active() {
                    list(cfg).retain(|i| *i != item);
                }
                Ok(())
            });
        }
    }

    fn done(self, stack: &gtk::Stack, name: &str) {
        let scroll = gtk::ScrolledWindow::builder().child(&self.all).hscrollbar_policy(gtk::PolicyType::Never).hexpand(true).vexpand(true).build();
        stack.add_titled(&scroll, Some(name), name);
    }
}

/// A setting's name, and under it what it does.
fn words(title: &str, about: &str) -> gtk::Box {
    let words = gtk::Box::new(gtk::Orientation::Vertical, 1);
    words.set_valign(gtk::Align::Center);
    let label = |text: &str| gtk::Label::builder().label(text).wrap(true).xalign(0.0).build();
    words.append(&label(title));
    if !about.is_empty() {
        let about = label(about);
        about.add_css_class("dim-label");
        about.add_css_class("wisp-settings-about");
        words.append(&about);
    }
    words
}

/// The home page as typed: a site without https:// gets it, nothing is the
/// start page.
fn home_page(text: &str) -> String {
    match text.trim() {
        "" => START.into(),
        t if t.contains("://") || t.starts_with("wisp:") || t.starts_with("about:") => t.into(),
        t => format!("https://{t}"),
    }
}

fn search_url(text: &str) -> Result<String, String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(Config::default().search_url);
    }
    if !(text.starts_with("https://") || text.starts_with("http://")) || !text.contains("%s") {
        return Err("The search address has to start with https:// and have %s where the words you search for go.".into());
    }
    Ok(text.into())
}

fn general(form: &Rc<Form>, stack: &gtk::Stack, window: &gtk::Window) {
    let was = form.was.borrow().clone();
    let mut p = Page::new(form);
    p.group("Pages");
    let home = p.entry("Home page", "Opened in new tabs. Empty: Wisp's start page.", if was.homepage == START { "" } else { &was.homepage }, "Start page");
    p.put(move |cfg| {
        cfg.homepage = home_page(&home.text());
        Ok(())
    });
    let search = p.entry("Search address", "%s stands for what you search for. Empty: DuckDuckGo.", &was.search_url, "https://…%s");
    p.put(move |cfg| {
        cfg.search_url = search_url(&search.text())?;
        Ok(())
    });
    p.check("Reopen tabs on start", "Kept encrypted on disk. Unticking this deletes the ones kept.", |c| &mut c.restore_tabs);

    p.group("Look");
    p.check("Show bookmarks bar", "", |c| &mut c.show_bookmarks_bar);
    p.check("Dark browser", "Wisp's own window. Pages are left as their sites made them.", |c| &mut c.dark_ui);

    p.group("Downloads");
    p.check("Ask where to save each download", "", |c| &mut c.ask_download_location);
    let folder = Rc::new(RefCell::new(was.download_dir.clone()));
    let choose = gtk::Button::new();
    let reset = gtk::Button::builder().icon_name("edit-clear-symbolic").tooltip_text("Back to your Downloads folder").build();
    let show: Rc<dyn Fn()> = Rc::new({
        let (folder, choose, reset) = (folder.clone(), choose.clone(), reset.clone());
        move || {
            let folder = folder.borrow();
            let name = folder.as_ref().map(|f| std::path::Path::new(f).file_name().map_or(f.clone(), |n| n.to_string_lossy().into_owned()));
            choose.set_label(name.as_deref().unwrap_or("Downloads"));
            choose.set_tooltip_text(folder.as_deref());
            reset.set_visible(folder.is_some());
        }
    });
    show();
    let (f, s, w) = (folder.clone(), show.clone(), window.downgrade());
    choose.connect_clicked(move |_| {
        let (f, s) = (f.clone(), s.clone());
        gtk::FileDialog::builder().title("Folder for downloads").modal(true).build().select_folder(
            w.upgrade().as_ref(),
            None::<&gtk::gio::Cancellable>,
            move |res| {
                if let Some(path) = res.ok().and_then(|d| d.path()) {
                    *f.borrow_mut() = Some(path.to_string_lossy().into_owned());
                    s();
                }
            },
        );
    });
    let f = folder.clone();
    reset.connect_clicked(move |_| {
        *f.borrow_mut() = None;
        show();
    });
    let both = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    both.append(&reset);
    both.append(&choose);
    p.row("Folder", "Where downloads go when Wisp doesn't ask.", &both);
    p.put(move |cfg| {
        cfg.download_dir = folder.borrow().clone();
        Ok(())
    });

    p.group("Updates");
    p.check("Look for updates when Wisp starts", "Asks GitHub. Otherwise Wisp asks only when you do (☰ → Check for updates…).", |c| &mut c.check_updates_at_start);
    p.done(stack, "General");
}

fn privacy(form: &Rc<Form>, stack: &gtk::Stack) {
    let was = form.was.borrow().clone();
    let mut p = Page::new(form);
    p.group("What Wisp keeps");
    p.check("Remember history", "Kept encrypted on disk. Unticking this deletes it.", |c| &mut c.save_history);
    p.check("Keep cookies and site data", "Otherwise they're gone when Wisp quits. After a restart.", |c| &mut c.persistent_profile);

    p.group("Tracking");
    p.check("HTTPS only", "Asks before opening a site that isn't encrypted.", |c| &mut c.https_only);
    p.check("Remove tracking from links", "Takes utm_source, fbclid and the like off addresses.", |c| &mut c.strip_tracking_params);
    p.check("Block cross-site cookies", "After a restart.", |c| &mut c.block_third_party_cookies);
    p.check("Tracking protection", "WebKit's own, which learns who follows you between sites. After a restart.", |c| &mut c.tracking_prevention);

    // The presets, then one of your own.
    let labels: Vec<&str> = useragent::PRESETS.iter().map(|u| u.label).chain(["Custom…"]).collect();
    let custom_at = useragent::PRESETS.len() as u32;
    let list = gtk::DropDown::from_strings(&labels);
    let chosen = useragent::preset_of(was.user_agent.as_deref()).and_then(|id| useragent::PRESETS.iter().position(|u| u.id == id));
    list.set_selected(chosen.map_or(custom_at, |i| i as u32));
    p.row("Identify as", "Which browser Wisp tells sites it is.", &list);
    let own = gtk::Entry::builder()
        .text(if chosen.is_none() { was.user_agent.as_deref().unwrap_or("") } else { "" })
        .placeholder_text("Mozilla/5.0 …")
        .visible(chosen.is_none())
        .build();
    own.update_property(&[gtk::accessible::Property::Label("Custom user agent")]);
    p.card.append(&own);
    let o = own.clone();
    list.connect_selected_notify(move |l| o.set_visible(l.selected() == custom_at));
    let first = list.selected();
    p.put(move |cfg| {
        let now = list.selected();
        if now == custom_at {
            let text = own.text().trim().to_string();
            if text.is_empty() {
                return Err("Type the custom user agent, or choose a browser from the list.".into());
            }
            cfg.user_agent = Some(text);
        } else if now != first {
            cfg.user_agent = useragent::PRESETS.get(now as usize).map(|u| format!("preset:{}", u.id));
        }
        Ok(())
    });

    p.group("What sites can use");
    p.check("JavaScript", "Most sites need it.", |c| &mut c.javascript);
    p.check("Safer JavaScript", "No JIT compiler, which most browser exploits go through. Heavy sites are slower. After a restart.", |c| &mut c.no_jit);
    p.check("Site databases", "IndexedDB, which some web apps need.", |c| &mut c.site_databases);
    p.check("WebGL", "3D graphics. Sites can recognise your graphics card by it.", |c| &mut c.webgl);
    p.check("WebRTC, camera and microphone", "For calls. It can show sites your real address behind a VPN.", |c| &mut c.webrtc);
    p.allowed("App links", "Links of these kinds open their app without asking. Untick one to be asked again.", |c| &mut c.allowed_app_links);
    p.done(stack, "Privacy & security");
}

fn performance(form: &Rc<Form>, stack: &gtk::Stack) {
    let mut p = Page::new(form);
    p.group("Memory");
    p.number("Unload idle tabs after (minutes)", "They load again when you go back to them. 0: never.", 1440.0, 5.0, |c| &mut c.suspend_tabs_after_minutes);
    p.number("Memory limit for pages (MB)", "For each page process; above it WebKit frees what it can. 0: WebKit's own limit. After a restart.", 16384.0, 128.0, |c| &mut c.memory_limit_mb);
    p.check("Save memory on Back and Forward", "Pages load again instead of being kept whole in memory.", |c| &mut c.low_memory_cache);
    p.check("Tabs share a process", "Less memory; if a page crashes, others can go with it. After a restart.", |c| &mut c.shared_web_process);

    p.group("Graphics card (after a restart)");
    p.check("Smooth scrolling and video", "Puts pages together on the graphics card. About 100 MB more for each page process.", |c| &mut c.gpu_compositing);
    p.check("Draw everything on it", "Page content and Wisp's own window too.", |c| &mut c.hardware_acceleration);
    p.check("Draw video on it", "Untick if videos are black while their sound plays.", |c| &mut c.gpu_video);
    p.check("Decode video on it", "Untick if videos stop or flash.", |c| &mut c.gpu_decode);
    p.done(stack, "Speed & memory");
}

fn plugins(form: &Rc<Form>, stack: &gtk::Stack) {
    let key = form.was.borrow().plugin_signing_key.clone().unwrap_or_default();
    let mut p = Page::new(form);
    p.group("Your own plugins");
    p.card.append(&words("Turn plugins on and off in ☰ → Plugins.", ""));
    let entry = p.entry("Signing key", "A minisign public key: your own plugins then run only if signed with it. Empty: none needed. After a restart.", &key, "None");
    p.put(move |cfg| {
        let text = entry.text().trim().to_string();
        cfg.plugin_signing_key = (!text.is_empty()).then_some(text);
        Ok(())
    });
    p.allowed("Helper programs", "Plugins may run these on your computer. Untick one to be asked again.", |c| &mut c.allowed_native_helpers);
    p.done(stack, "Plugins");
}

/// Show the window. `save` gets a way to put what it shows into the
/// settings as they are by then.
pub fn show(parent: &impl IsA<gtk::Window>, cfg: Config, save: impl Fn(&dyn Fn(&mut Config) -> Result<(), String>) -> Result<(), String> + 'static) {
    let window = gtk::Window::builder().title("Settings").transient_for(parent).modal(true).default_width(760).default_height(620).build();
    let form = Rc::new(Form { was: RefCell::new(cfg), puts: RefCell::default() });
    let stack = gtk::Stack::new();
    general(&form, &stack, &window);
    privacy(&form, &stack);
    performance(&form, &stack);
    plugins(&form, &stack);

    let error = gtk::Label::builder().xalign(0.0).wrap(true).hexpand(true).css_classes(["error"]).build();
    let cancel = gtk::Button::with_label("Cancel");
    let ok = gtk::Button::builder().label("Save").css_classes(["suggested-action"]).build();
    let buttons = gtk::Box::builder().spacing(6).margin_top(8).margin_bottom(8).margin_start(12).margin_end(12).build();
    for b in [error.upcast_ref::<gtk::Widget>(), cancel.upcast_ref(), ok.upcast_ref()] {
        buttons.append(b);
    }
    let pages = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    pages.append(&gtk::StackSidebar::builder().stack(&stack).width_request(170).build());
    pages.append(&stack);
    let all = gtk::Box::new(gtk::Orientation::Vertical, 0);
    all.append(&pages);
    all.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
    all.append(&buttons);
    window.set_child(Some(&all));

    let w = window.downgrade();
    cancel.connect_clicked(move |_| if let Some(w) = w.upgrade() { w.close() });
    let w = window.downgrade();
    ok.connect_clicked(move |_| {
        let put = |cfg: &mut Config| form.puts.borrow().iter().try_for_each(|put| put(cfg));
        match save(&put) {
            Ok(()) => if let Some(w) = w.upgrade() { w.close() },
            Err(e) => error.set_label(&e),
        }
    });
    let keys = gtk::EventControllerKey::new();
    let w = window.downgrade();
    keys.connect_key_pressed(move |_, key, _, _| {
        if key == gtk::gdk::Key::Escape && let Some(w) = w.upgrade() {
            w.close();
            return gtk::glib::Propagation::Stop;
        }
        gtk::glib::Propagation::Proceed
    });
    window.add_controller(keys);
    window.present();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_addresses_are_checked() {
        assert_eq!(home_page("  "), START);
        assert_eq!(home_page("example.com"), "https://example.com");
        assert_eq!(home_page("http://localhost:80/"), "http://localhost:80/");
        assert!(search_url("https://example.com/?q=%s").is_ok());
        assert!(search_url("https://example.com/").is_err());
        assert!(search_url("javascript:%s").is_err());
        assert_eq!(search_url("").unwrap(), Config::default().search_url);
    }
}
