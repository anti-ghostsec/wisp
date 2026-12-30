# Wisp in detail

## Privacy defaults

- **Private session**: an ephemeral network session, so cookies, cache and
  site storage never touch the disk. Set `persistent_profile: true` to keep them.
- **HTTPS-only**: http:// pages, frames and everything they load (pictures,
  scripts, requests, ws:// WebSockets) are upgraded before anything is sent, sites given as a public IP address included; only this computer,
  the local network (private and link-local addresses) and `.local`,
  `.onion`, `.test` and `localhost` names stay on HTTP. If HTTPS fails, a
  warning page lets you continue over HTTP for that host and port, for this
  session only (it's kept in memory, never written to disk). Only that
  page's own button can do so: a web page can't allow HTTP for another site.
- **.onion addresses** are refused unless the system's proxy (Tor) takes
  them: never asked of the system's DNS servers.
- **Tracking parameters** (`utm_*`, `fbclid`, `gclid`, …, in any case) are
  removed from URLs: from links you click and addresses you open before
  they're sent, and from links you share.
- **Cookies and tracking**: third-party cookies are blocked, and WebKit's
  Intelligent Tracking Prevention is on.
- **Ad & tracker blocking** (the `adblock` plugin): EasyList, EasyPrivacy and
  uBlock's badware list, about 110k rules, compiled into WebKit's native
  content blocker. Navigating or redirecting to a listed ad or scam domain is
  blocked too. YouTube's video ads (before and during videos) and its page ads are
  removed too: the ad entries are taken out of the video's data before the
  player sees them, as uBlock Origin does, and an ad that still gets
  through is skipped.
- **Pop-up guard**: a script pop-up to another site (the usual click-hijack or
  pop-under trick) is held behind a bar with **Open** / **Allow on this
  site** (until Wisp closes). Normal `target=_blank` links open as tabs.
  A tab a page opens stays out of the tab strip until its page loads: if
  the ad blocker stops it, it fails to load, or it's still blank after 15
  seconds, it's dropped and nothing is shown. A link a script clicks
  without a click of yours is dropped the same way.
- **Disabled features**: WebGL, WebRTC, WebKit's own credential storage and
  script popups are off, and so is `<a ping>` (no request goes out when you
  click a link that has one). So are WebKit's fixes for particular sites,
  DNS prefetching, prefetch and preconnect hints, and the Web Inspector
  until Ctrl+Shift+I or F12 turns it on for the run.
- **Wisp's own pages** (`wisp:` and plugins' `wisp-plugin://` pages) can't
  be opened, framed or loaded by web pages, only by Wisp itself.
- **Paste and Go** (right-click the address bar) goes at once only for an
  address or words to search for. A copied password (marked secret) is
  never pasted, and text that could be one is put in the bar for you to
  check and press Enter.
- **Downloads** aren't added to the desktop's list of recent files, and a
  Windows or Java program (`.exe`, `.msi`, `.jar`, ...) asks before it's
  opened.
- **Safer JavaScript** (☰ → *Safer JavaScript (slower)*, `no_jit`, off by
  default): scripts run in JavaScriptCore's interpreter only, without the
  JIT compiler that most browser exploits go through. Ordinary pages load
  10–20% slower, but web apps far more: YouTube keeps the page busy about
  a third of the time, so it stutters and is slow to answer clicks. It takes effect when Wisp next starts, and a `JSC_useJIT`
  you set yourself takes precedence.
- **Site databases** (IndexedDB), which many sites and web apps need, are
  allowed: in the private session they stay in memory and are gone when Wisp
  quits. Untick **Allow site databases** in the ☰ menu to turn them off.
- **App links** (`zoommtg://`, `mailto:`, `magnet:`, …), such as a sign-in
  page handing you back to its app, open in the app your system has for
  them, after asking. **Always open** skips the question for that kind of
  link (stored in `allowed_app_links`).
- **Files and links from other apps** open as new tabs in the Wisp window
  you're using, not as another browser window.
- **Share** (on FerroOS): the toolbar's Share button and ☰ → *Share page…*
  send the page's address to another program, and a picture's or link's
  right-click menu has *Share Picture…* and *Share Link…*. FerroOS's Share
  box asks which program gets it, and that program gets a copy in memory
  (pictures without their location data, unless you untick it). Wisp
  isn't told which program, or whether anything was shared. A picture is
  fetched again for this, with no cookies, and only its page's site as
  Referer. Elsewhere there's no Share box, so no Share in Wisp either.
- **Permissions**: geolocation, camera, microphone and notification requests
  are denied.
- **Fingerprinting**: the `fingerprint-shield` plugin reports common values
  for a few device properties (CPU cores, memory, touch points, color depth)
  and adds faint per-page-load noise to canvas and WebGL readbacks. It is
  partial: fonts, audio, the time zone, screen size and the user agent are
  not covered, and a careful site can tell it is running.
- **Identify as** (☰, `user_agent`): which browser sites are told Wisp is.
  *Safari on a Mac* is the default: Wisp's engine is Safari's, so sites send
  code made for it, and it's a common browser. *Chrome on Windows* is the
  most common one, but some sites then send Chrome-only code that WebKit
  runs badly, and a site that looks past the user agent can tell. *WebKit's
  own* says Linux and "Safari 60.5": rare, so easy to pick out, and YouTube
  sends it the slower code it keeps for old browsers. *Custom…* takes any
  text. With a preset, `navigator.platform` and `navigator.vendor` match it.
- **Search**: the default engine is DuckDuckGo with its ads turned off
  (`k1=-1`); its upgrade pop-over and feedback button are hidden. Type
  `ai` and a question in the address bar to ask Duck.ai instead.

## Low memory use

- **One process**: windows share a single UI process, and tabs share one web
  process where WebKit allows it (`shared_web_process`). Plugins share a
  second one, so a page that's busy loading doesn't hold up their buttons.
- **Tab suspension**: background tabs unload after `suspend_tabs_after_minutes`
  of inactivity, counted from when you leave them (or they stop playing).
  They keep their history and reload when you switch back.
- **Background tabs wait**: a link opened in the background (middle-click,
  Ctrl+click, Open in New Tab) loads only when you first switch to it, so
  opening several videos at once doesn't load and buffer them all together.
- **HLS streams play without a script player**: a page that hands its video
  tag an `.m3u8` address (WebKitGTK leaves that off) works, as in Safari.
- **Playing tabs keep playing**: WebKit pauses a page's video and music
  when its tab is hidden; a tab that's playing sound when you leave it is
  kept going, unseen, and goes back to normal when you return or a little
  after it stops.
- **Memory limit**: each web process has a soft limit (`memory_limit_mb`).
  From 60% of it, WebKit drops caches and runs garbage collection.
- **Caches in memory**: decoded pictures are kept (WebKit's web browser
  cache), so big pictures don't pop in again or stutter when scrolled back
  to; in memory only, unless the profile is persistent. There is no
  back/forward cache of whole pages (`low_memory_cache`).
- **Rendering**: page content is drawn by the CPU and the browser UI with
  cairo, which keeps text crisp and keeps GPU drivers out of the UI process.
  Finished frames are composited on the GPU (`gpu_compositing`, on by
  default) for smooth scrolling and video. That costs ~100 MB in the web
  process; turn it off for pure software rendering. Wisp composites on the
  GPU that drives your display (handy on laptops and hybrid desktops) and
  passes frames through shared memory, because DMA-BUF hand-off hangs on
  some drivers. `hardware_acceleration` also moves page drawing and the UI
  to the GPU. Video frames reach the page on the GPU too (`gpu_video`, on
  by default; ☰ → *Draw video on the graphics card*). Some drivers (seen
  with Intel's iris) show some sites' videos black that way though the
  frames are fine: untick it and they arrive as plain pictures, for a
  little more CPU. Video is decoded by the CPU, as Chrome does on Linux:
  many drivers' decoders (nouveau on NVIDIA cards among them) stall or show
  damaged frames. `gpu_decode` (☰ → *Decode video on the graphics card*)
  hands it to the GPU where the driver does it well. Environment variables
  you set yourself (`GSK_RENDERER`, `WEBKIT_*`, `GST_PLUGIN_FEATURE_RANK`)
  take precedence.
- **Dark browser** (☰ → *Dark browser (pages unchanged)*, `dark_ui`): Wisp's
  own toolbar, tabs and menus in GTK's dark style. Web pages aren't told and
  nothing is inverted, so sites look as they always do.
- **Big copies**: GTK 4 hangs handing over a copy bigger than 256 KB on
  X11 (Ctrl+A, Ctrl+C on most pages, with its formatting), and freezes
  Wisp and whatever pastes from it. Past 50 000 characters Wisp copies the
  plain text itself, in pieces as X11 expects; smaller copies keep their
  formatting.
- **Native blocklists**: content blocking is compiled bytecode, not JavaScript.

## Bookmarks & passwords

The `bookmarks` (Ctrl+D, Ctrl+Shift+O) and `passwords` plugins sync through
xBrowserSync, end-to-end encrypted, once you set it up in ☰ → **Sync
account…** (create an account, or enter your own sync ID and password). Until
then nothing is sent anywhere: bookmarks and passwords are kept on this
computer, encrypted, and go up with the first sync. A sync service must be reached
over `https://` (one on this computer, or a `.onion` address, may be
`http://`).

The sync password is all that protects your data on the service: the key
comes from it by PBKDF2-SHA256 (250,000 rounds, salted with the sync ID), as
xBrowserSync's apps do, so someone holding a copy can try passwords at
leisure. The one Wisp makes is random and strong; if you use your own, make
it long (a passphrase of five or more random words).

Wisp keeps an encrypted copy of your synced data in
`~/.local/share/wisp/sync-cache.json`, so logins and bookmarks are available
instantly. Changes are saved locally first and uploaded in the background;
if you're offline, they're retried until they go through.

**Passwords**: a key button appears in password fields (and in username
fields on sites with saved logins). It lists the saved logins for the site
(the exact host they were saved on, `www.` aside: a login for
`one.example.io` is never offered on `two.example.io`),
offers **Generate strong password** (the most recently used login first,
then the newest saved), and links to the password manager
(the key in the toolbar), where you can view, edit, add and delete logins.
Right-clicking a text field also offers **Fill saved login…** and **Generate
strong password**. A lone password field while you're logged in (a "confirm
your password" prompt) is never filled automatically or offered for saving.

Logins are only filled when you pick one: the key button's list opens when
you click into a login field, and nothing is put into a page before that.
On Windows, where a page's scripts could get at what a plugin puts in it, the
list is a menu of Wisp's own that opens from the key, and a page is given
nothing but the login you pick; the offer to save one is a bar under the tabs.

Local servers work too, over plain HTTP: `localhost`, `*.localhost`,
`*.test` and loopback or private-network addresses (a dev server, your
router), each address and port with its own logins. Other plain-HTTP sites,
public IP addresses among them, are left alone, since a password sent there
isn't encrypted.

**Importing**: the password manager imports CSV or JSON exports from Firefox,
Chrome, Edge, Brave, Safari, Proton Pass, Bitwarden and KeePassXC (export
them unencrypted). The bookmarks page imports the `bookmarks.html` file
every browser can export, or Chrome's `Bookmarks` file.

**Exporting**: **Export…** on the password manager's page saves your logins as
a CSV file, which other browsers and password managers import. That file isn't
encrypted, so delete it once it's used. On the bookmarks page it saves a
`bookmarks.html` any browser reads. On Android both land in Wisp's own
downloads (☰ → Downloads), from where you can save a copy elsewhere.

## Downloads

Wisp asks where to save each download, starting in your Downloads folder.
To skip the question, set `"ask_download_location": false`; files then go to
`download_dir` (your Downloads folder when null), and a name that's taken
gets a number, e.g. `photo (2).png`. The download button next to the address
bar shows progress, turns blue when a download finishes, and lists this
session's downloads: click one to open it; the folder button shows where it is.

Files and folders open with whatever your system has, tried in this order:
the desktop's default app for the type, the `org.freedesktop.FileManager1`
service (folders), `extension = command %f` lines in
`~/.config/ferro/associations.conf` or `/etc/ferro/associations.conf`, any
installed app that declares the type, and finally common file managers and
text editors found on `PATH`. If all of that fails, images, PDFs and text
open in a Wisp tab, and anything else shows its path with **Copy path**.

## History, tabs and the bookmarks bar

All optional, from the ☰ menu:

- **Show bookmarks bar** (Ctrl+Shift+B): your bookmarks under the address
  bar. Bookmarks that don't fit are under » at the end (or scroll the bar
  with the mouse wheel). Click to open, middle-click for a new tab, drag one
  to move it: along the bar, within the » menu, or between the two (hold it
  over » to open the menu). New bookmarks (Ctrl+D, or a tab dropped on the
  bar's empty part) go first. Right-click to open it in a new tab, move it to
  the start or delete it. The bookmarks page
  (Ctrl+Shift+O) lists them in the same order: drag the ⠿ handle to
  reorder, or edit names and addresses. The order syncs with the bookmarks.
- **Remember history** (off by default): Ctrl+H shows it, a card of pages for
  each day, with a search. Turning it off deletes it.
- **Reopen tabs on start** (off by default): your windows and tabs come back
  next time; tabs other than the first in each window load when you open
  them. Turning it off deletes the saved tabs.

History and tabs are stored encrypted (AES-256-GCM), like everything else
Wisp keeps; see [Wisp password](#wisp-password).
**Clear cookies, site data and history** in the menu wipes them along with
cookies and site storage.

## Wisp password

The first time it starts, Wisp asks for a password. It seals
`~/.config/wisp/vault.json`, which holds the key everything Wisp keeps is
encrypted with (saved passwords, bookmarks, history, tabs, plugin data) and
your sync login; the sealing key is made from the password with Argon2id
(64 MiB, 3 passes). Wisp asks for it once each time it starts. Without it
none of those files can be read, even by someone with a copy of your home
folder; it can't be recovered if you forget it.

"Not now" starts Wisp locked: nothing is recorded or saved, and bookmarks
and passwords can't be used until you unlock it (☰ → Wisp password…), which
is also where you change or remove the password. Without a password the
vault is sealed with a key kept beside it, which only stops it being read
by accident.

Wisp notes (in `~/.local/share/wisp/vault-protection`) whether the vault has
a password. If `vault.json` turns up without one though you never removed it
in Wisp, the file was replaced: Wisp says so when it starts and stays locked
unless you choose to go on without a password. Keys and passwords are wiped
from Wisp's memory when they're no longer needed.

If `vault.json` is damaged, or gone while what it locks is still there, Wisp
says so and stays locked; it doesn't set up a new vault by itself. Put the
file back from a backup and start Wisp again, or choose **Start over** for a
new, empty vault. Then the damaged file and everything its key locked are
kept beside the new ones as `.old-1` (`.old-2`...), so they can still be read
if a good copy of `vault.json` turns up.

Older Wisps kept the sync login (`sync.json`) and the history key
(`state.key`) unsealed; they're moved into the vault and wiped on the first
start.

## What touches the disk

With the default private session, pages leave nothing behind: cookies,
cache, history and site storage live in memory and vanish when Wisp quits.
What Wisp does write (all readable only by you):

| Path | What |
|---|---|
| `~/.config/wisp/config.json` | Settings |
| `~/.config/wisp/vault.json` | The key for everything below and the sync ID and password, sealed with your Wisp password |
| `~/.local/share/wisp/vault-protection` | Whether the vault has a password (`password` or `none`), to notice a replaced `vault.json` |
| `~/.local/share/wisp/sync-cache.json` | Synced bookmarks and passwords, encrypted |
| `~/.local/share/wisp/history.enc`, `session.enc` | History and open tabs, encrypted, only when turned on |
| `~/.local/share/wisp/plugin-data/` | What plugins store with `wisp.storage` (e.g. sites you chose "Never" for), encrypted |
| `~/.cache/wisp/` | Ad-block filter lists and their compiled form |
| Your download folder | Files you download |

Libraries Wisp uses keep their own caches: GStreamer's plugin list
(`~/.cache/gstreamer-1.0`) and the GPU driver's shader cache
(`~/.cache/mesa_shader_cache*`). Neither holds browsing data. Setting
`persistent_profile: true` stores cookies and site data under
`~/.local/share/wisp/profile` and `~/.cache/wisp/profile`.

## Video

Video playback uses GStreamer. On Debian/Ubuntu:

```sh
sudo apt install gstreamer1.0-libav gstreamer1.0-plugins-bad gstreamer1.0-gl
```

Wisp draws its own toolbar icons, so they show even without an SVG loader.
Other GTK icons (dialogs, file chooser) need `librsvg2-common`.

## Settings

☰ → **Settings…** has them all, with a tick box, list, number or text field
each: home page, search, downloads, what Wisp keeps, tracking, what sites can
use, memory and the graphics card. Most apply once you save; those that wait
for a restart (Ctrl+Q) say so. They're kept in `~/.config/wisp/config.json`,
which is created on first run.

## Updates

☰ > **Check for updates…** asks GitHub for the newest build's commit and
its release notes, and says whether it's newer than this Wisp. Nothing else
is sent. On FerroOS, **Update** installs it through `ferro-wisp-update`
(which asks for the administrator password, and takes a build only if both
release signatures check out), then **Restart Wisp** starts the new one.
Elsewhere it opens the releases page. **Look for updates when Wisp starts**
in the same window is off unless you turn it on (`check_updates_at_start`).

## Shortcuts

| Keys | Action |
|---|---|
| Ctrl+T / Ctrl+W / Ctrl+N | New tab / close tab / new window |
| Ctrl+Q | Quit Wisp (all windows) |
| F11 | Fullscreen (hides the toolbar and tabs) |
| Ctrl+H | History |
| Ctrl+Shift+B | Show or hide the bookmarks bar |
| Ctrl+L, F6 | Focus address bar |
| Ctrl+R, F5 | Reload |
| Alt+← / Alt+→ | Back / forward |
| Ctrl+Tab / Ctrl+Shift+Tab | Next / previous tab |
| Ctrl+F | Find in page |
| Ctrl+= / Ctrl+- / Ctrl+0 | Zoom |
| Ctrl+Shift+I, F12 | Web Inspector |
| Ctrl+D / Ctrl+Shift+O | Bookmark page / show bookmarks |
| + after the last tab, or double-click the empty tab bar | New tab |
| Drag a tab | Move it; drop it on the bookmarks bar to bookmark it there |
| Middle-click / Ctrl+click on a link, or right-click → Open in New Tab | Open in a background tab (you stay where you are) |

## Plugins

Turn plugins on and off in the ☰ menu. Drag a plugin by its ⠿ handle to
change where its buttons sit in the toolbar, and untick **Toolbar** to keep
its buttons out of the toolbar (they then appear next to it in the menu).

**VidGrab** downloads videos from YouTube and the 1000+ other sites
[yt-dlp](https://github.com/yt-dlp/yt-dlp) supports: use its toolbar
button, or right-click a page, video or link. On other sites it spots the
video streams a page plays (start the video first). yt-dlp sets itself up
the first time you use VidGrab (a few MB, into `~/.local/share/vidgrab`) and
checks for updates weekly, since sites change and yt-dlp follows within
days; a yt-dlp already on `PATH` is used as is. What VidGrab fetches is kept
and run only if its SHA-256 is in the release's list of hashes
(`SHA2-256SUMS`) and that list carries a good signature from yt-dlp's
release key, which is built into the helper; a release older than the last
one seen is refused. It needs `python3`. With
`ffmpeg` (`sudo apt install ffmpeg`) you also get HD (sites send video and
audio separately above 720p), MP3/M4A conversion and embedded metadata;
without it, VidGrab downloads the best single-file version. When a site asks for a login,
yt-dlp gets your cookies for that site in a private temporary file that's
deleted when the download ends. Its helper (a Python program that runs
yt-dlp) starts only once you've allowed it, which Wisp asks the first time.
**Extra yt-dlp arguments** in its settings take download, format, subtitle
and file-name options only: ones that run programs or reach other files
(`--exec`, `-o`, `--config-locations`, …) are refused, and the yt-dlp path
must name a `yt-dlp` program.

VidGrab goes through the same proxy as Wisp's pages. Live streams are the
exception: only `ffmpeg` can fetch those, and it knows `http://` proxies but
not SOCKS ones, so not Tor. With one of those a live stream isn't downloaded,
and VidGrab says why; `ffmpeg` is kept from connecting by itself, as that
would be from your own address.

**Element Blocker** hides things the ad blocker misses, such as a
newsletter pop-up or a "disable your ad blocker" wall. Nothing is blocked
until you choose it: right-click the thing and pick **Block element…** (or
press Ctrl+Shift+E), point at it, and click. Scroll or use ↑ ↓ to select
the box around it instead, or edit the selector by hand. It stays hidden on
that site from then on, and if it was an overlay that stopped the page from
scrolling, scrolling works again. **Blocked elements** (in the ☰ menu)
lists them by site to edit or remove.

A plugin you install with the same id as a built-in one (case, `-` and `_`
not counting) never replaces it: it's left out, and Wisp says so. See
[PLUGINS.md](PLUGINS.md) to write your own.

## HTTPS keys and ML-KEM

The Linux build brings glib-networking's OpenSSL module (`lib/gio`, built
from Debian's source by `.github/build-tls-module.sh`), and Wisp uses it for
its pages' HTTPS in place of Debian's GnuTLS, which is built without ML-KEM.
Keys are then agreed with X25519 and ML-KEM-768 together, as in Chrome and
Firefox, so traffic recorded today stays secret even if elliptic curves are
broken one day; servers that don't know ML-KEM get X25519 as before. The
cryptography is Debian's OpenSSL, with Debian's security updates. To go
back to GnuTLS, start Wisp with `GIO_USE_TLS=gnutls`.

