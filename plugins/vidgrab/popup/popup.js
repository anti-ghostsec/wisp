// The toolbar popup. shared.js runs first (plugin.json).
/* global PRESETS, getOptions */

const $ = (id) => document.getElementById(id);
let tab = null;

function el(tag, attrs = {}, ...children) {
  const node = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs)) {
    if (k === "class") node.className = v;
    else if (k.startsWith("on")) node.addEventListener(k.slice(2), v);
    else node.setAttribute(k, v);
  }
  for (const c of children) if (c != null) node.append(c);
  return node;
}

function formatSize(bytes) {
  if (!bytes) return "";
  const units = ["B", "KB", "MB", "GB"];
  let i = 0;
  while (bytes >= 1024 && i < units.length - 1) { bytes /= 1024; i++; }
  return `${bytes.toFixed(i ? 1 : 0)} ${units[i]}`;
}

function presetLabel(id) {
  return (PRESETS.find((p) => p[0] === id) || [id, id])[1];
}

// The qualities for video, or for audio ("Audio only (MP3)" as "MP3").
function fillPresets(audio, chosen) {
  const list = PRESETS.filter(([id]) => id.startsWith("audio_") === audio);
  $("preset").replaceChildren(...list.map(([id, label]) => el("option", { value: id }, label.replace(/^Audio only \((.*)\)$/, "$1"))));
  $("preset").value = list.some(([id]) => id === chosen) ? chosen : list[0][0];
}

function setText(node, text) {
  if (node.textContent !== text) node.textContent = text;
}

// What's shown stays where it is while the helper answers: only the button
// waits, and the notice comes only when there's something to say.
let ready = false;
function renderHost(status) {
  ready = !!status && !status.error && !!status.ytdlp;
  const downloadable = /^https?:/.test(tab?.url || "");
  $("download").disabled = !ready || !downloadable;
  setText($("download"), !downloadable ? "Nothing to download here" : !status || status.installing ? "Getting ready…" : "Download");
  $("ffmpeg").hidden = !ready || !!status.ffmpeg;
  $("settings").title = ready ? `Settings (yt-dlp ${status.ytdlp})` : "Settings";
  $("setup").hidden = !status || ready;
  if (!status || ready) return;
  $("setup-buttons").hidden = !!status.installing;
  setText($("install-output"), status.updateOutput || "");
  if (status.installing) {
    setText($("setup-title"), "Getting yt-dlp");
    setText($("setup-text"), "VidGrab downloads with yt-dlp. It's fetched once (a few MB) and keeps itself up to date.");
  } else {
    setText($("setup-title"), status.hostVersion ? "yt-dlp isn't installed" : "VidGrab's helper didn't start");
    setText($("setup-text"), status.error || (status.hostVersion ? "VidGrab downloads with yt-dlp." : "It needs python3."));
    $("install").hidden = !status.hostVersion;
  }
}

// Lists are changed in place, a row for each item: one rebuilt while the
// mouse button is down on it would lose the click.
function syncRows(list, items, key, make) {
  const have = new Map([...list.children].map((li) => [li.dataset.key, li]));
  items.forEach((item, i) => {
    const k = key(item);
    let li = have.get(k);
    if (!li) {
      li = make(item);
      li.dataset.key = k;
    }
    have.delete(k);
    if (list.children[i] !== li) list.insertBefore(li, list.children[i] || null);
    li.update?.(item);
  });
  for (const li of have.values()) li.remove();
}

function fileName(url) {
  const last = new URL(url).pathname.split("/").pop() || url;
  try { return decodeURIComponent(last); } catch { return last; }
}

function mediaRow(m) {
  const stream = /HLS|DASH/.test(m.kind);
  return el("li", {},
    el("div", { class: "media-item" },
      el("span", { class: "kind" }, stream ? "Stream" : m.kind.split("/").pop().toUpperCase()),
      el("span", { class: "url", title: m.url }, fileName(m.url)),
      m.size ? el("span", { class: "muted" }, formatSize(m.size)) : null,
      stream ? null : el("button", {
        class: "small", title: "Save the file as it is, with the browser",
        onclick: () => send({ type: "browser-download", url: m.url }),
      }, "Save"),
      el("button", {
        class: "small", title: "Download in the quality chosen above",
        onclick: () => send({ type: "download", url: m.url, referer: m.referer || tab.url, preset: $("preset").value, title: tab.title, nameFromPage: true }),
      }, "Download"),
    ));
}

function renderMedia(media) {
  $("media-section").hidden = media.length === 0;
  syncRows($("media"), media, (m) => m.url, mediaRow);
}

function jobRow(first) {
  let job = first;
  const title = el("span", { class: "title", title: first.url });
  const cancel = el("button", { class: "small", onclick: () => send({ type: "cancel", id: first.id }) }, "Cancel");
  const remove = el("button", { class: "icon", title: "Remove from this list", "aria-label": "Remove from this list", onclick: () => send({ type: "remove-job", id: first.id }) });
  remove.innerHTML = '<svg viewBox="0 0 16 16"><path d="m4 4 8 8m0-8-8 8"/></svg>';
  const fill = el("div");
  const bar = el("div", {}, fill);
  const state = el("span");
  const format = el("span", {}, presetLabel(first.preset));
  const show = el("button", { class: "link", onclick: () => send({ type: "open", path: job.files?.[0] || job.dir, reveal: true }) }, "Show in folder");
  const error = el("div", { class: "error-text" });
  const li = el("li", {}, el("div", { class: "job-head" }, title, cancel, remove), bar, el("div", { class: "meta" }, state, format, show), error);
  li.update = (j) => {
    job = j;
    const active = j.state === "running" || j.state === "queued";
    const pct = j.percent || 0;
    setText(title, j.title || j.url);
    cancel.hidden = !active;
    remove.hidden = active;
    bar.className = `bar ${j.state}`;
    fill.style.width = `${pct}%`;
    state.className = j.state;
    setText(state, { done: "Finished", cancelled: "Cancelled", error: "Failed" }[j.state] || j.stage
      || [`${pct.toFixed(0)}%`, j.speed, j.eta && `${j.eta} left`].filter((s) => s && !/Unknown|N\/A/.test(s)).join(" · "));
    show.hidden = j.state !== "done";
    format.hidden = j.state === "done";
    error.hidden = j.state !== "error" || !j.error;
    setText(error, j.error || "");
  };
  return li;
}

function renderJobs(jobs) {
  $("jobs-section").hidden = jobs.length === 0;
  $("clear").hidden = !jobs.some((j) => !["running", "queued"].includes(j.state));
  syncRows($("jobs"), jobs, (j) => j.id, jobRow);
}

function send(msg) {
  return wisp.runtime.sendMessage(msg);
}

// One at a time: changes that come while one is asked for are one more.
let asking = false;
let again = false;
async function refresh() {
  if (asking) {
    again = true;
    return;
  }
  asking = true;
  try {
    do {
      again = false;
      const state = await send({ type: "get-state", tabId: tab?.id });
      renderHost(state.hostStatus);
      renderMedia(state.media);
      renderJobs(state.jobs);
    } while (again);
  } finally {
    asking = false;
  }
}

async function init() {
  tab = await wisp.tabs.current();
  const opts = await getOptions();

  const audio = opts.defaultPreset.startsWith("audio_");
  document.querySelector(`input[name=what][value=${audio ? "audio" : "video"}]`).checked = true;
  fillPresets(audio, opts.defaultPreset);
  for (const radio of document.querySelectorAll("input[name=what]")) {
    radio.addEventListener("change", () => fillPresets(radio.value === "audio", opts.defaultPreset));
  }

  let site = tab?.url || "";
  try { site = new URL(site).hostname.replace(/^www\./, "") || site; } catch {}
  $("page-title").textContent = tab?.title || site;
  $("page-url").textContent = site;
  $("page-url").title = tab?.url || "";
  renderHost(null);

  $("download").addEventListener("click", () => {
    send({ type: "download", url: tab.url, title: tab.title, preset: $("preset").value });
  });
  // Wait for the tab to open: closing the popup first would cancel the request.
  $("settings").addEventListener("click", async () => { await wisp.tabs.open("wisp-plugin://vidgrab/options/options.html"); window.close(); });
  $("install").addEventListener("click", () => send({ type: "install-ytdlp" }));
  $("retry").addEventListener("click", async () => { await send({ type: "refresh-status" }); setTimeout(refresh, 800); });
  $("clear").addEventListener("click", () => send({ type: "clear-finished" }));
  $("open-folder").addEventListener("click", () => send({ type: "open", path: opts.outputDir || "" }));

  wisp.on("broadcast", (msg) => {
    if (msg.type === "state-changed") refresh();
  });
  refresh();
}

init();
