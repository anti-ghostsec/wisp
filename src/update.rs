//! Updating Wisp from its own releases: ☰ > Check for updates…, or when Wisp
//! starts if you turned that on there (off unless you do: Wisp asks nothing
//! of anyone by itself).
//!
//! Every push to main publishes a build as the newest release, and the
//! build carries the commit it was made from (`commit`, beside the program).
//! Looking for a newer one asks GitHub for that release's `wisp-commit`
//! (and its notes, to show what's new). Nothing else is sent: no version,
//! no ID, no settings.
//!
//! Installing is FerroOS's `ferro-wisp-update`, run as administrator: it
//! takes a build only if both of Wisp's release signatures (minisign and
//! SLH-DSA) check out, for the commit announced, and no older than the one
//! installed. Where that isn't there, Wisp says where to get the new build.

use gtk::gio;
use std::path::{Path, PathBuf};

/// The newest build's files.
const LATEST: &str = "https://github.com/anti-ghostsec/wisp/releases/latest/download/wisp-commit";
/// The newest release, for its notes.
const LATEST_API: &str = "https://api.github.com/repos/anti-ghostsec/wisp/releases/latest";
/// Where to get a build by hand.
pub const RELEASES_PAGE: &str = "https://github.com/anti-ghostsec/wisp/releases/latest";
/// FerroOS's updater for Wisp.
const FERRO_UPDATER: &str = "/usr/local/bin/ferro-wisp-update";
/// Where FerroOS keeps Wisp.
const FERRO_WISP: &str = "/usr/local/lib/ferro-heavy/wisp";

fn is_commit(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// The first seven characters, as commits are shown.
pub fn short(commit: &str) -> &str {
    commit.get(..7).unwrap_or(commit)
}

fn exe_dir() -> Option<PathBuf> {
    std::env::current_exe().ok()?.parent().map(Path::to_path_buf)
}

/// The commit this Wisp was built from, if its build says.
pub fn own_commit() -> Option<String> {
    let text = std::fs::read_to_string(exe_dir()?.join("commit")).ok()?;
    let c = text.trim();
    is_commit(c).then(|| c.to_string())
}

/// Whether a new build can be installed from inside Wisp (FerroOS's Wisp).
pub fn can_install() -> bool {
    Path::new(FERRO_UPDATER).is_file() && exe_dir().is_some_and(|d| d == Path::new(FERRO_WISP))
}

/// Runs a program and gives back what it printed, or what went wrong.
async fn run(argv: &[&str], merge_errors: bool) -> Result<(bool, String), String> {
    let flags = gio::SubprocessFlags::STDOUT_PIPE
        | if merge_errors { gio::SubprocessFlags::STDERR_MERGE } else { gio::SubprocessFlags::STDERR_SILENCE };
    let args: Vec<&std::ffi::OsStr> = argv.iter().map(std::ffi::OsStr::new).collect();
    let p = gio::Subprocess::newv(&args, flags).map_err(|e| e.message().to_string())?;
    let (out, _) = p.communicate_utf8_future(None).await.map_err(|e| e.message().to_string())?;
    Ok((p.is_successful(), out.map(|s| s.to_string()).unwrap_or_default()))
}

/// curl's words for `route` (see `plugins::native_route`): the proxy Wisp's
/// pages go through, named outright, as curl knows only the environment's
/// and not one set in the desktop's settings. An error if the way out can't
/// be told: then nothing is asked, rather than from this computer's own
/// address.
fn curl_route(route: &str) -> Result<[&str; 2], String> {
    match route {
        "direct" => Ok(["--noproxy", "*"]),
        "blocked" => Err("Wisp's proxy can't be told right now, so GitHub wasn't asked".into()),
        proxy => Ok(["--proxy", proxy]),
    }
}

/// Fetches a small text file over HTTPS only, the way Wisp's pages go.
/// (GitHub answers from another of its addresses: each is asked about.)
async fn fetch(url: &str) -> Result<String, String> {
    let mut url = url.to_string();
    for _ in 0..5 {
        let route = crate::plugins::native_route(&url).await;
        let [option, value] = curl_route(&route)?;
        // -q: no ~/.curlrc, whose proxy or no-proxy list would count too.
        // What's fetched, then where it leads (empty unless elsewhere).
        let argv = [
            "curl", "-q", "--proto", "=https", "--tlsv1.2", "-fsS", "--max-filesize", "1000000", "--connect-timeout", "20", "--max-time", "60",
            "-w", "\n%{redirect_url}", option, value, &url,
        ];
        let (ok, out) = run(&argv, false).await.map_err(|_| "curl isn't installed".to_string())?;
        if !ok {
            return Err("couldn't reach GitHub (no internet?)".into());
        }
        let (text, next) = out.rsplit_once('\n').unwrap_or((&out, ""));
        if next.is_empty() {
            return Ok(text.to_string());
        }
        if !next.starts_with("https://") {
            break;
        }
        url = next.to_string();
    }
    Err("GitHub's answer led nowhere".into())
}

/// The newest build's commit.
pub async fn latest() -> Result<String, String> {
    let text = fetch(LATEST).await?;
    let c = text.trim();
    if is_commit(c) { Ok(c.to_string()) } else { Err("the newest build's details don't make sense".into()) }
}

/// The newest release's notes, if it has any.
pub async fn notes() -> Option<String> {
    let json: serde_json::Value = serde_json::from_str(&fetch(LATEST_API).await.ok()?).ok()?;
    let body = json.get("body")?.as_str()?.trim();
    (!body.is_empty()).then(|| body.chars().take(6000).collect())
}

/// Installs the newest build (FerroOS: as administrator, which asks for
/// the password). Ok with what the updater said when it's installed.
pub async fn install() -> Result<String, String> {
    let before = own_commit();
    let (_, out) = run(&["pkexec", FERRO_UPDATER], true).await?;
    let said = out.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim().trim_start_matches("Wisp: ").to_string();
    if own_commit() != before && own_commit().is_some() {
        Ok(said)
    } else if said.is_empty() {
        Err("it wasn't installed (the password wasn't given?)".into())
    } else {
        Err(said)
    }
}

/// Starts Wisp again once this one has quit (a second Wisp started while
/// this one runs would only open a window in it).
pub fn restart_after_quit() {
    let Ok(exe) = std::env::current_exe() else { return };
    let exe = exe.to_string_lossy().trim_end_matches(" (deleted)").to_string();
    let _ = std::process::Command::new("sh")
        .args(["-c", "sleep 2; exec \"$0\"", &exe])
        .stdin(std::process::Stdio::null())
        .spawn();
}

/// What a check found, in words.
pub enum Found {
    Newest(String),
    Newer { commit: String },
}

pub async fn check() -> Result<Found, String> {
    let newest = latest().await?;
    if own_commit().as_deref() == Some(newest.as_str()) {
        Ok(Found::Newest(newest))
    } else {
        Ok(Found::Newer { commit: newest })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn goes_the_way_the_pages_go() {
        assert_eq!(curl_route("direct"), Ok(["--noproxy", "*"]));
        assert_eq!(curl_route("socks5h://127.0.0.1:9050"), Ok(["--proxy", "socks5h://127.0.0.1:9050"]));
        assert!(curl_route("blocked").is_err());
    }

    #[test]
    fn commits() {
        assert!(is_commit("0123456789abcdef0123456789abcdef01234567"));
        assert!(!is_commit("0123456789ABCDEF0123456789abcdef01234567"));
        assert!(!is_commit("0123456"));
        assert!(!is_commit("<html>"));
        assert_eq!(short("0123456789abcdef0123456789abcdef01234567"), "0123456");
    }

}
