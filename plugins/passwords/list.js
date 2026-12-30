// The password manager page (runs in the plugin's isolated world).
(() => {
  const $ = (s) => document.querySelector(s);
  const DOTS = "••••••••";
  let all = [];
  let editing = null;
  // Opened from the toolbar button it's a pop-up (Wisp adds ?tab=).
  const popup = new URLSearchParams(location.search).has("tab");
  document.documentElement.classList.toggle("popup", popup);
  // Plugin pages have no origin ("null"), so the address is the href without ?tab=.
  const fullPage = () => wisp.tabs.open(location.href.split(/[?#]/)[0]).finally(() => window.close());
  $("#full").onclick = fullPage;
  // Not on a touch screen, where it would bring the keyboard up.
  if (matchMedia("(pointer: fine)").matches) $("#q").focus();

  // With the port, which tells local servers apart (localhost:8450).
  const hostOf = (url) => { try { return new URL(url).host; } catch { return ""; } };
  const toEntry = (e) => {
    let d = {};
    try { d = JSON.parse(e.description || "{}"); } catch {}
    return { id: e.id, url: e.url, site: hostOf(e.url), username: d.username || "", password: d.password || "" };
  };

  const strongPassword = () => {
    const chars = "ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789-_.!@#$%*?";
    const limit = 256 - (256 % chars.length);
    let pw = "";
    while (pw.length < 20) {
      for (const b of crypto.getRandomValues(new Uint8Array(32))) if (b < limit && pw.length < 20) pw += chars[b % chars.length];
    }
    return pw;
  };

  const button = (text, onclick, cls) => Object.assign(document.createElement("button"), { textContent: text, onclick, className: cls || "" });
  const input = (value, placeholder, type = "text") => Object.assign(document.createElement("input"), { value, placeholder, ariaLabel: placeholder, type, spellcheck: false, autocapitalize: "none" });
  // Line icons, drawn in the text's colour.
  const ICONS = {
    edit: "M4 20h4L19 9l-4-4L4 16zM13 7l4 4",
    delete: "M5 7h14M10 7V4h4v3M7 7l1 13h8l1-13M10 11v5M14 11v5",
    show: "M2 12c3-5 6-7 10-7s7 2 10 7c-3 5-6 7-10 7s-7-2-10-7zM12 9a3 3 0 1 0 0 6 3 3 0 0 0 0-6z",
    copy: "M9 9h11v11H9zM5 15H4V4h11v1",
    user: "M12 4a4 4 0 1 0 0 8 4 4 0 0 0 0-8zM4 21c0-4 3-6 8-6s8 2 8 6",
  };
  const iconButton = (icon, label, onclick) => {
    const b = Object.assign(document.createElement("button"), { className: "icon " + icon, title: label, onclick });
    b.setAttribute("aria-label", label);
    const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
    svg.setAttribute("viewBox", "0 0 24 24");
    svg.append(Object.assign(document.createElementNS("http://www.w3.org/2000/svg", "path")));
    svg.firstChild.setAttribute("d", ICONS[icon]);
    b.append(svg);
    return b;
  };
  // A site's first letter on a colour of its own. Its real icon would have
  // to be fetched, which tells the site it's saved here.
  const tile = (host) => {
    const name = host.replace(/^www\./, "");
    const t = Object.assign(document.createElement("span"), { className: "tile", textContent: (name[0] || "?").toUpperCase() });
    t.setAttribute("aria-hidden", "true");
    let hue = 0;
    for (const c of name) hue = (hue * 31 + c.codePointAt(0)) % 360;
    t.style.setProperty("--hue", hue);
    return t;
  };
  const buttons = (...children) => {
    const s = Object.assign(document.createElement("span"), { className: "buttons" });
    s.append(...children);
    return s;
  };

  const status = (text) => ($("#status").textContent = text);
  const summary = () =>
    status(all.length ? `${all.length} saved login${all.length === 1 ? "" : "s"}` : "No saved passwords yet. Log in to a site and choose Save when asked, or import them.");

  const save = async (entry, fields) => {
    // Local servers usually speak plain HTTP.
    const local = /^(localhost|[^/]*\.(localhost|test)|\d+\.\d+\.\d+\.\d+|\[)(?=[:/]|$)/.test(fields.url);
    const url = /^https?:\/\//.test(fields.url) ? fields.url : (local ? "http://" : "https://") + fields.url;
    let origin;
    try { origin = new URL(url).origin; } catch { return status("That site address isn't valid."); }
    if (!fields.password) return status("The password can't be empty.");
    const description = JSON.stringify({ username: fields.username.trim(), password: fields.password });
    const title = "p_" + new URL(origin).hostname;
    try {
      if (entry) {
        await wisp.sync.update(entry.id, { title, url: origin, description });
        Object.assign(entry, { url: origin, site: hostOf(origin), username: fields.username.trim(), password: fields.password });
      } else {
        const id = await wisp.sync.add({ title, url: origin, description });
        all.push({ id, url: origin, site: hostOf(origin), username: fields.username.trim(), password: fields.password });
        all.sort((a, b) => a.site.localeCompare(b.site));
      }
      editing = null;
      render();
    } catch (e) {
      status("Saving failed: " + e.message);
    }
  };

  const editRow = (entry) => {
    const li = document.createElement("li");
    li.className = "editing";
    const site = input(entry ? entry.url : "", "https://example.com");
    const user = input(entry ? entry.username : "", "Username or email");
    const pw = input(entry ? entry.password : "", "Password");
    const gen = button("Generate", () => { pw.value = strongPassword(); });
    const ok = button(entry ? "Save" : "Add", () => save(entry, { url: site.value.trim(), username: user.value, password: pw.value }), "main");
    const cancel = button("Cancel", () => { editing = null; render(); });
    for (const el of [site, user, pw]) {
      el.addEventListener("keydown", (ev) => {
        if (ev.key === "Enter") ok.click();
        if (ev.key === "Escape") cancel.click();
      });
    }
    li.append(site, user, pw, buttons(gen, cancel, ok));
    setTimeout(() => (entry ? pw : site).focus());
    return li;
  };

  const viewRow = (e) => {
    const li = document.createElement("li");
    const site = Object.assign(document.createElement("a"), { className: "name", href: e.url, textContent: e.site, target: "_blank" });
    if (popup) {
      site.onclick = (ev) => {
        ev.preventDefault();
        (ev.ctrlKey || ev.metaKey ? wisp.tabs.open(e.url) : wisp.tabs.go(e.url)).then(() => window.close());
      };
      site.onauxclick = (ev) => { if (ev.button === 1) { ev.preventDefault(); wisp.tabs.open(e.url); } };
    }
    const what = Object.assign(document.createElement("div"), { className: "what" });
    what.append(site, Object.assign(document.createElement("small"), { textContent: e.username || "No username" }));

    const code = Object.assign(document.createElement("code"), { textContent: DOTS, className: "hidden" });
    const show = iconButton("show", "Show password", () => {
      const hidden = code.classList.toggle("hidden");
      code.textContent = hidden ? DOTS : e.password;
      show.title = show.ariaLabel = hidden ? "Show password" : "Hide password";
    });
    const copied = (what) => [() => status(what), (err) => status("Copy failed: " + err.message)];
    const copy = iconButton("copy", "Copy password", () =>
      wisp.clipboard.write(e.password, { secret: true }).then(...copied("Password copied; cleared from the clipboard in 45 seconds")));
    const secret = Object.assign(document.createElement("div"), { className: "secret" });
    secret.append(code, show, copy);
    if (e.username) secret.append(iconButton("user", "Copy username", () => wisp.clipboard.write(e.username).then(...copied("Username copied"))));

    const edit = iconButton("edit", "Edit", () => { editing = e.id; render(); });
    const del = iconButton("delete", "Delete", async () => {
      if (!confirm(`Delete the saved password for ${e.username || e.site}?`)) return;
      try {
        await wisp.sync.remove(e.id);
        all = all.filter((x) => x.id !== e.id);
        render();
      } catch (err) {
        status("Delete failed: " + err.message);
      }
    });
    li.append(tile(e.site), what, secret, buttons(edit, del));
    return li;
  };

  const render = () => {
    const q = $("#q").value.trim().toLowerCase();
    const rows = $("#list");
    rows.replaceChildren();
    if (editing === "new") rows.append(editRow(null));
    const shown = all.filter((e) => !q || (e.site + " " + e.username).toLowerCase().includes(q));
    for (const e of shown) rows.append(editing === e.id ? editRow(e) : viewRow(e));
    if (q && all.length && !shown.length) status(`Nothing matches “${$("#q").value.trim()}”.`);
    else summary();
  };

  // ---- import ----
  let incoming = null;
  const key = (l) => hostOf(l.url).replace(/^www\./, "") + "\n" + l.username;
  $("#import").onclick = () => {
    // In a tab only: a file chooser would close the pop-up, and the page with it.
    $("#import-hint").hidden = false;
    $("#file").click();
  };
  $("#file").onchange = async () => {
    const file = $("#file").files[0];
    $("#file").value = "";
    if (!file) return;
    try {
      const logins = wispImport.parseLogins(await file.text(), file.name);
      const existing = new Map(all.map((e) => [key(e), e]));
      const seen = new Set();
      incoming = { add: [], change: [], same: 0 };
      for (const l of logins) {
        const k = key(l);
        if (seen.has(k)) continue;
        seen.add(k);
        const old = existing.get(k);
        if (!old) incoming.add.push(l);
        else if (old.password !== l.password) incoming.change.push({ old, l });
        else incoming.same++;
      }
      const parts = [`${incoming.add.length} new`];
      if (incoming.change.length) parts.push(`${incoming.change.length} with a different password (will be updated)`);
      if (incoming.same) parts.push(`${incoming.same} already saved`);
      $("#import-summary").textContent = `${file.name}: ${logins.length} login${logins.length === 1 ? "" : "s"} found — ${parts.join(", ")}.`;
      $("#import-go").disabled = !incoming.add.length && !incoming.change.length;
      $("#import-panel").hidden = false;
    } catch (e) {
      status("Couldn't read that file: " + e.message);
    }
  };
  $("#import-cancel").onclick = () => { incoming = null; $("#import-panel").hidden = true; };
  $("#import-go").onclick = async () => {
    if (!incoming) return;
    const { add, change } = incoming;
    incoming = null;
    $("#import-panel").hidden = true;
    let done = 0;
    try {
      for (const l of add) {
        const origin = new URL(l.url).origin;
        await wisp.sync.add({ title: "p_" + hostOf(origin), url: origin, description: JSON.stringify({ username: l.username, password: l.password }) });
        if (++done % 25 === 0) status(`Importing… ${done} of ${add.length + change.length}`);
      }
      for (const { old, l } of change) {
        await wisp.sync.update(old.id, { description: JSON.stringify({ username: old.username, password: l.password }) });
        done++;
      }
      await load();
      status(`Imported ${done} login${done === 1 ? "" : "s"}. ${all.length} saved in total.`);
    } catch (e) {
      await load();
      status(`Import stopped after ${done}: ${e.message}`);
    }
  };

  // ---- export ----
  // Hands `text` to the browser as a download, which asks where it goes or
  // lists it, as any other.
  const saveAs = (name, type, text) => {
    const url = URL.createObjectURL(new Blob([text], { type }));
    const a = Object.assign(document.createElement("a"), { href: url, download: name });
    document.body.append(a);
    a.click();
    a.remove();
    setTimeout(() => URL.revokeObjectURL(url), 60000);
  };
  const today = () => new Date(Date.now() - new Date().getTimezoneOffset() * 60000).toISOString().slice(0, 10);

  $("#export").onclick = () => {
    if (!all.length) return status("There are no logins to export.");
    if (!confirm(`Export ${all.length} login${all.length === 1 ? "" : "s"}?\n\nThe file is not encrypted: anyone who opens it can read every password. Delete it once you've used it.`)) return;
    saveAs(`wisp-passwords-${today()}.csv`, "text/csv", wispImport.toCSV(all));
  };

  // When each login was last used (see fill.js), without the logins that no
  // longer exist. None at all is more likely a list that couldn't be had.
  const forgetUnused = async () => {
    if (!all.length) return;
    const ids = new Set(all.map((e) => String(e.id)));
    const used = (await wisp.storage.get("used")) || {};
    const kept = Object.fromEntries(Object.entries(used).filter(([id]) => ids.has(id)));
    if (Object.keys(kept).length !== Object.keys(used).length) await wisp.storage.set("used", kept);
  };

  const load = async () => {
    try {
      all = (await wisp.sync.list("p_")).map(toEntry).sort((a, b) => a.site.localeCompare(b.site));
      // In the pop-up, start with the logins for the site you're on.
      if (popup && !$("#q").value) {
        const here = hostOf((await wisp.tabs.current())?.url || "").replace(/^www\./, "");
        if (here && all.some((e) => e.site.replace(/^www\./, "") === here)) $("#q").value = here;
      }
      render();
      forgetUnused();
    } catch (err) {
      status("Could not load passwords: " + err.message);
    }
  };

  $("#add").onclick = () => { editing = "new"; render(); };
  $("#q").addEventListener("input", render);
  load();
})();
