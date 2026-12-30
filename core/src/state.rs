//! Browsing history and open tabs, both optional and off by default.
//!
//! Stored encrypted (AES-256-GCM) in the data folder, with the vault's key:
//! with a Wisp password set, they can't be read without it. While the vault
//! is locked nothing is recorded, read or written.

use crate::config::{self, Config};
use crate::vault;
use serde::{Deserialize, Serialize};
use std::cell::{Cell, RefCell};
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

/// Oldest visits are forgotten past this many pages.
const MAX_HISTORY: usize = 20_000;

#[derive(Clone, Serialize, Deserialize)]
pub struct Visit {
    pub url: String,
    pub title: String,
    pub visits: u32,
    /// Unix time of the last visit, in seconds.
    pub last: i64,
}

/// A saved tab: its address and title.
pub type SavedTab = (String, String);

pub struct Store {
    history: RefCell<Option<Vec<Visit>>>,
    save_queued: Cell<bool>,
}

pub(crate) fn history_path() -> PathBuf {
    config::data_dir().join("history.enc")
}

pub(crate) fn session_path() -> PathBuf {
    config::data_dir().join("session.enc")
}

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

impl Store {
    pub fn new() -> Rc<Store> {
        Rc::new(Store { history: RefCell::new(None), save_queued: Cell::new(false) })
    }

    /// The vault's key; None while it's locked.
    fn key(&self) -> Option<[u8; 32]> {
        vault::get().data_key()
    }

    fn read<T: for<'de> Deserialize<'de>>(&self, path: &Path) -> Option<T> {
        let text = vault::get().read_sealed(path, false)?;
        serde_json::from_str(&text).ok()
    }

    fn write<T: Serialize>(&self, path: &Path, value: &T) {
        let (Some(_), Ok(text)) = (self.key(), serde_json::to_string(value)) else { return };
        if let Err(e) = vault::get().write_sealed(path, &text, false) {
            eprintln!("wisp: cannot save {}: {e}", path.display());
        }
    }

    // ---- history ----

    fn with_history<R>(&self, f: impl FnOnce(&mut Vec<Visit>) -> R) -> R {
        // Locked: what's on disk can't be read, so nothing is kept (and an
        // empty list never gets saved over it).
        if self.key().is_none() {
            return f(&mut Vec::new());
        }
        let mut h = self.history.borrow_mut();
        let list = h.get_or_insert_with(|| self.read(&history_path()).unwrap_or_default());
        f(list)
    }

    pub fn record(self: &Rc<Self>, url: &str, title: &str) {
        self.with_history(|list| {
            match list.iter_mut().find(|v| v.url == url) {
                Some(v) => {
                    v.visits += 1;
                    v.last = now();
                    if !title.is_empty() {
                        v.title = title.to_string();
                    }
                }
                None => list.push(Visit { url: url.into(), title: title.into(), visits: 1, last: now() }),
            }
            if list.len() > MAX_HISTORY {
                list.sort_by_key(|v| std::cmp::Reverse(v.last));
                list.truncate(MAX_HISTORY);
            }
        });
        self.save_soon();
    }

    pub fn set_title(self: &Rc<Self>, url: &str, title: &str) {
        let changed = self.with_history(|list| match list.iter_mut().find(|v| v.url == url) {
            Some(v) if v.title != title && !title.is_empty() => {
                v.title = title.to_string();
                true
            }
            _ => false,
        });
        if changed {
            self.save_soon();
        }
    }

    /// Newest first.
    pub fn history(&self) -> Vec<Visit> {
        let mut list = self.with_history(|l| l.clone());
        list.sort_by_key(|v| std::cmp::Reverse(v.last));
        list
    }

    /// Forget the history held in memory (the vault is locking); what's
    /// saved stays, and is read again once the vault is open.
    pub fn forget(&self) {
        self.save_now();
        *self.history.borrow_mut() = None;
    }

    /// Overwritten, then deleted; and the data key is renewed, so a copy
    /// of the old file left anywhere can't be opened with the key in use.
    pub fn clear_history(&self) {
        *self.history.borrow_mut() = Some(Vec::new());
        vault::wipe(&history_path());
        if let Err(e) = vault::get().renew_data_key() {
            eprintln!("wisp: history cleared, but the key it was sealed with stays: {e}");
        }
    }

    /// The settings changed: turning history or tabs off deletes what was
    /// kept, at that moment.
    pub fn settings_changed(&self, before: &Config, after: &Config) {
        if before.save_history && !after.save_history {
            self.clear_history();
        }
        if before.restore_tabs && !after.restore_tabs {
            self.clear_session();
        }
    }

    fn save_soon(self: &Rc<Self>) {
        if self.save_queued.replace(true) {
            return;
        }
        let me = Rc::downgrade(self);
        crate::rt::spawn_local(async move {
            crate::rt::sleep(Duration::from_secs(2)).await;
            if let Some(me) = me.upgrade() {
                me.save_now();
            }
        });
    }

    /// Write pending history right away (also used when Wisp quits).
    pub fn save_now(&self) {
        self.save_queued.set(false);
        if let Some(list) = self.history.borrow().as_ref() {
            self.write(&history_path(), list);
        }
    }

    // ---- open tabs ----

    pub fn save_session(&self, windows: &[Vec<SavedTab>]) {
        self.write(&session_path(), &windows);
    }

    pub fn load_session(&self) -> Vec<Vec<SavedTab>> {
        self.read(&session_path()).unwrap_or_default()
    }

    pub fn clear_session(&self) {
        let _ = fs::remove_file(session_path());
    }
}
