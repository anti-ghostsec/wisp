// Renders list.html (runs in the plugin's isolated world, so it has the wisp API).
(() => {
  const $ = (s) => document.querySelector(s);
  let all = [];
  // Opened from the toolbar button it's a pop-up (Wisp adds ?tab=).
  const popup = new URLSearchParams(location.search).has("tab");
  document.documentElement.classList.toggle("popup", popup);
  // Plugin pages have no origin ("null"), so the address is the href without ?tab=.
  const fullPage = () => wisp.tabs.open(location.href.split(/[?#]/)[0]).finally(() => window.close());
  $("#full").onclick = fullPage;
  // Not on a touch screen, where it would bring the keyboard up.
  if (matchMedia("(pointer: fine)").matches) $("#q").focus();

  // Line icons, drawn in the text's colour.
  const ICONS = {
    edit: "M4 20h4L19 9l-4-4L4 16zM13 7l4 4",
    delete: "M5 7h14M10 7V4h4v3M7 7l1 13h8l1-13M10 11v5M14 11v5",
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

  // Shown in their saved order, which is also the bookmarks bar's order.
  // Drag a row by its handle to move it; the first row is the bar's first.
  let dragging = null;
  const clearMarks = () => document.querySelectorAll(".over-top, .over-bottom").forEach((el) => el.classList.remove("over-top", "over-bottom"));

  const move = async (id, target, after) => {
    // Show it at once; the order is saved and synced in the background.
    const item = all.find((b) => b.id === id);
    all = all.filter((b) => b.id !== id);
    all.splice(all.findIndex((b) => b.id === target) + (after ? 1 : 0), 0, item);
    render();
    try {
      await wisp.sync.move(id, target, after);
    } catch (e) {
      $("#status").textContent = "Moving failed: " + e.message;
      load();
    }
  };

  const editRow = (b) => {
    const li = document.createElement("li");
    li.className = "editing";
    const name = Object.assign(document.createElement("input"), { value: b.name, placeholder: "Name" });
    const url = Object.assign(document.createElement("input"), { value: b.url, placeholder: "https://…" });
    const save = Object.assign(document.createElement("button"), { textContent: "Save", className: "main" });
    const cancel = Object.assign(document.createElement("button"), { textContent: "Cancel" });
    save.onclick = async () => {
      const u = url.value.trim();
      if (!/^https?:\/\/./.test(u)) return ($("#status").textContent = "The address must start with https:// or http://");
      try {
        await wisp.sync.update(b.id, { title: "b_" + (name.value.trim() || new URL(u).hostname), url: u });
        Object.assign(b, { name: name.value.trim() || new URL(u).hostname, url: u });
        editing = null;
        render();
      } catch (e) {
        $("#status").textContent = "Saving failed: " + e.message;
      }
    };
    cancel.onclick = () => { editing = null; render(); };
    for (const el of [name, url]) el.onkeydown = (ev) => { if (ev.key === "Enter") save.click(); if (ev.key === "Escape") cancel.click(); };
    li.append(name, url, buttons(cancel, save));
    setTimeout(() => name.focus());
    return li;
  };

  const hostOf = (url) => { try { return new URL(url).hostname; } catch { return ""; } };
  let editing = null;
  // What the line above the list says when nothing is searched for.
  let counted = "", searched = false;
  const render = () => {
    const q = $("#q").value.trim().toLowerCase();
    const shown = all.filter((b) => !q || (b.name + " " + b.url).toLowerCase().includes(q));
    const list = $("#list");
    list.replaceChildren();
    for (const b of shown) {
      if (editing === b.id) {
        list.append(editRow(b));
        continue;
      }
      const li = document.createElement("li");
      // Reordering a filtered list would be confusing, so only unfiltered.
      const handle = Object.assign(document.createElement("span"), { className: "handle", textContent: "⠿", title: "Drag to move" });
      handle.hidden = !!q;
      // Plain pointer tracking rather than HTML drag-and-drop, which WebKit
      // routes through the system drag protocol (unreliable with some
      // window managers).
      handle.onpointerdown = (ev) => {
        if (q || ev.button !== 0) return;
        ev.preventDefault();
        try { handle.setPointerCapture(ev.pointerId); } catch {}
        dragging = b.id;
        li.classList.add("dragging");
      };
      handle.onpointermove = (ev) => {
        if (dragging !== b.id) return;
        clearMarks();
        const over = document.elementFromPoint(ev.clientX, ev.clientY)?.closest("#list li");
        if (!over || over === li) return;
        const r = over.getBoundingClientRect();
        over.classList.add(ev.clientY > r.top + r.height / 2 ? "over-bottom" : "over-top");
      };
      handle.onpointerup = handle.onpointercancel = () => {
        if (dragging !== b.id) return;
        dragging = null;
        li.classList.remove("dragging");
        const over = document.querySelector("#list li.over-top, #list li.over-bottom");
        const after = over?.classList.contains("over-bottom");
        clearMarks();
        const target = over && Number(over.dataset.id);
        if (target && target !== b.id) move(b.id, target, after);
      };
      li.dataset.id = b.id;
      const a = Object.assign(document.createElement("a"), { className: "what", href: b.url });
      // From the pop-up a bookmark opens in the tab you're on (Ctrl or
      // middle click: in a new one), and the pop-up goes away.
      if (popup) {
        a.onclick = (ev) => {
          ev.preventDefault();
          (ev.ctrlKey || ev.metaKey ? wisp.tabs.open(b.url) : wisp.tabs.go(b.url)).then(() => window.close());
        };
        a.onauxclick = (ev) => { if (ev.button === 1) { ev.preventDefault(); wisp.tabs.open(b.url); } };
      }
      const name = Object.assign(document.createElement("span"), { className: "name", textContent: b.name || b.url });
      const url = Object.assign(document.createElement("small"), { textContent: b.url.replace(/^https:\/\/(www\.)?|\/$/g, "") });
      a.title = b.url;
      a.append(name, url);
      const edit = iconButton("edit", "Edit", () => { editing = b.id; render(); });
      const del = iconButton("delete", "Delete", async () => {
        del.disabled = true;
        try {
          await wisp.sync.remove(b.id);
          all = all.filter((x) => x.id !== b.id);
          render();
        } catch (e) {
          $("#status").textContent = "Delete failed: " + e.message;
          del.disabled = false;
        }
      });
      li.append(handle, tile(hostOf(b.url)), a, buttons(edit, del));
      list.append(li);
    }
    if (!all.length) $("#status").textContent = "No bookmarks yet. Bookmark a page and it shows up here.";
    else if (q && !shown.length) $("#status").textContent = `Nothing matches “${$("#q").value.trim()}”.`;
    else if (searched) $("#status").textContent = counted;
    searched = !!q;
  };

  const load = async () => {
    try {
      all = await wisp.sync.list("b_");
      const s = await wisp.sync.status();
      counted = popup ? "" : `${all.length} bookmark${all.length === 1 ? "" : "s"}${s.configured ? ` · synced with ${new URL(s.service).host}` : ""} · drag ⠿ to reorder`;
      $("#status").textContent = counted;
      render();
    } catch (e) {
      $("#status").textContent = "Could not load bookmarks: " + e.message;
    }
  };

  // Import: the bookmarks.html every browser exports, or Chrome's Bookmarks JSON file.
  const readBookmarks = (text) => {
    if (/^\s*{/.test(text)) {
      const out = [];
      const walk = (node) => {
        if (!node || typeof node !== "object") return;
        if (node.type === "url" && node.url) out.push({ title: node.name || "", url: node.url });
        if (node.uri && /^https?:/.test(node.uri)) out.push({ title: node.title || "", url: node.uri });
        for (const v of Object.values(node)) if (typeof v === "object") walk(v);
      };
      walk(JSON.parse(text));
      return out;
    }
    const doc = new DOMParser().parseFromString(text, "text/html");
    return [...doc.querySelectorAll("a[href]")].map((a) => ({ title: a.textContent.trim(), url: a.getAttribute("href") }));
  };
  // In a tab only: a file chooser would close the pop-up, and the page with it.
  $("#import").onclick = () => $("#file").click();
  $("#file").onchange = async () => {
    const file = $("#file").files[0];
    $("#file").value = "";
    if (!file) return;
    try {
      const have = new Set(all.map((b) => b.url));
      const fresh = readBookmarks(await file.text()).filter((b) => {
        if (!/^https?:\/\//.test(b.url) || have.has(b.url)) return false;
        have.add(b.url);
        return true;
      });
      if (!fresh.length) return ($("#status").textContent = "Nothing new to import from " + file.name);
      if (!confirm(`Import ${fresh.length} bookmark${fresh.length === 1 ? "" : "s"} from ${file.name}?`)) return;
      let done = 0;
      for (const b of fresh) {
        await wisp.sync.add({ title: "b_" + (b.title || new URL(b.url).hostname), url: b.url });
        if (++done % 50 === 0) $("#status").textContent = `Importing… ${done} of ${fresh.length}`;
      }
      await load();
      $("#status").textContent = `Imported ${done} bookmarks. ${all.length} in total.`;
    } catch (e) {
      $("#status").textContent = "Import failed: " + e.message;
    }
  };

  // Export: the same bookmarks.html every browser reads (and Import above).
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

  const escape = (s) => s.replace(/[&<>"]/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;" })[c]);
  $("#export").onclick = () => {
    if (!all.length) return ($("#status").textContent = "There are no bookmarks to export.");
    const rows = all.map((b) => `    <DT><A HREF="${escape(b.url)}">${escape((b.name || b.url).replace(/\s+/g, " "))}</A>\n`);
    saveAs(`wisp-bookmarks-${today()}.html`, "text/html", `<!DOCTYPE NETSCAPE-Bookmark-file-1>
<META HTTP-EQUIV="Content-Type" CONTENT="text/html; charset=UTF-8">
<TITLE>Bookmarks</TITLE>
<H1>Bookmarks</H1>
<DL><p>
${rows.join("")}</DL><p>
`);
  };

  $("#q").addEventListener("input", render);
  load();
})();
