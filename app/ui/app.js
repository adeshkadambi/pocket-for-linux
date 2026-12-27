// Pocket for Linux — UI logic. All rendering uses textContent (no innerHTML
// for API data) so transcripts can't inject markup.
const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

const $ = (id) => document.getElementById(id);
let recordings = [];
let activeId = null;

function fmtDuration(secs) {
  if (!secs || secs <= 0) return "";
  const m = Math.round(secs / 60);
  if (m < 60) return `${m} min`;
  return `${Math.floor(m / 60)}h ${m % 60}m`;
}

function fmtTimestamp(secs) {
  if (typeof secs !== "number" || secs < 0) return "";
  const s = Math.floor(secs);
  return `${String(Math.floor(s / 60)).padStart(2, "0")}:${String(s % 60).padStart(2, "0")}`;
}

function fmtDate(iso) {
  if (!iso) return "";
  const d = new Date(iso);
  if (isNaN(d)) return iso; // maybe epoch seconds
  return d.toLocaleString(undefined, {
    month: "short", day: "numeric", year: "numeric", hour: "2-digit", minute: "2-digit",
  });
}

// ------------------------------------------------------------------ login

async function refreshLogin() {
  const loggedIn = await invoke("check_login");
  $("login-view").classList.toggle("hidden", loggedIn);
  $("main-view").classList.toggle("hidden", !loggedIn);
  if (loggedIn) {
    await loadRecordings();
    const last = await invoke("last_sync");
    $("sync-status").textContent = last ? `Last synced: ${fmtDate(last)}` : "Not synced yet";
  }
}

$("login-btn").addEventListener("click", async () => {
  $("login-error").textContent = "";
  $("login-btn").disabled = true;
  try {
    await invoke("login", { apiKey: $("api-key").value.trim() });
    await refreshLogin();
  } catch (e) {
    $("login-error").textContent = String(e);
  } finally {
    $("login-btn").disabled = false;
  }
});
$("api-key").addEventListener("keydown", (e) => {
  if (e.key === "Enter") $("login-btn").click();
});

$("logout-btn").addEventListener("click", async () => {
  await invoke("logout");
  recordings = [];
  renderList();
  $("detail-view").classList.add("hidden");
  $("detail-empty").classList.remove("hidden");
  await refreshLogin();
});

// ------------------------------------------------------------------ recording

let recActive = false;
let recT0 = 0;
let recTick = null;

function recLabel() {
  const s = Math.floor((Date.now() - recT0) / 1000);
  const mm = String(Math.floor(s / 60)).padStart(2, "0");
  const ss = String(s % 60).padStart(2, "0");
  return `■ Stop — recording ${mm}:${ss}`;
}

$("record-btn").addEventListener("click", async () => {
  const btn = $("record-btn");
  if (!recActive) {
    btn.disabled = true;
    try {
      const info = await invoke("record_start", { title: null });
      recActive = true;
      recT0 = Date.now();
      btn.classList.add("active");
      recTick = setInterval(() => { btn.textContent = recLabel(); }, 500);
      btn.textContent = recLabel();
      $("sync-status").textContent =
        `Recording mic${info.system_source ? " + system audio" : " only"}…`;
    } catch (e) {
      alert(`Could not start recording: ${e}`);
    } finally {
      btn.disabled = false;
    }
  } else {
    btn.disabled = true;
    clearInterval(recTick);
    btn.textContent = "Mixing + uploading…";
    try {
      const report = await invoke("record_stop");
      $("sync-status").textContent =
        `Uploaded "${report.title}" (${Math.round(report.duration_secs / 60)} min) — processing…`;
      const syncReport = await invoke("sync");
      $("sync-status").textContent = `Synced ${syncReport.count} recordings`;
      await loadRecordings();
    } catch (e) {
      $("sync-status").textContent = "";
      alert(`Recording failed: ${e}`);
    } finally {
      recActive = false;
      btn.classList.remove("active");
      btn.textContent = "● Record meeting";
      btn.disabled = false;
    }
  }
});

// ------------------------------------------------------------------ sync

$("sync-btn").addEventListener("click", async () => {
  const btn = $("sync-btn");
  btn.disabled = true;
  $("sync-status").textContent = "Syncing…";
  try {
    const report = await invoke("sync");
    $("sync-status").textContent = `Synced ${report.count} recordings`;
    await loadRecordings();
  } catch (e) {
    $("sync-status").textContent = "";
    alert(`Sync failed: ${e}`);
  } finally {
    btn.disabled = false;
  }
});

listen("sync-progress", (ev) => {
  const { page, total } = ev.payload;
  $("sync-status").textContent = `Syncing… page ${page} (${total} so far)`;
});

async function loadRecordings() {
  recordings = await invoke("recordings");
  renderList();
}

// ------------------------------------------------------------------ list

$("search").addEventListener("input", renderList);

function renderList() {
  const q = $("search").value.trim().toLowerCase();
  const ul = $("rec-list");
  ul.textContent = "";
  const shown = recordings.filter((r) => {
    const t = (r.title || "").toLowerCase();
    return !q || t.includes(q);
  });
  for (const r of shown) {
    const li = document.createElement("li");
    if (r.id === activeId) li.classList.add("active");
    const title = document.createElement("div");
    title.className = "r-title";
    title.textContent = r.title || "(untitled)";
    const meta = document.createElement("div");
    meta.className = "r-meta muted";
    meta.textContent = [fmtDate(r.created_at), fmtDuration(r.duration)].filter(Boolean).join(" · ");
    li.append(title, meta);
    li.addEventListener("click", () => openRecording(r.id));
    ul.appendChild(li);
  }
  if (!shown.length) {
    const li = document.createElement("li");
    li.className = "muted";
    li.style.cursor = "default";
    li.textContent = recordings.length ? "No matches" : "No recordings yet — hit Sync";
    ul.appendChild(li);
  }
}

// ------------------------------------------------------------------ detail

function section(title) {
  const sec = document.createElement("section");
  const h = document.createElement("h3");
  h.textContent = title;
  sec.appendChild(h);
  return sec;
}

function textCard(text) {
  const c = document.createElement("div");
  c.className = "card";
  c.textContent = text;
  return c;
}

// Renders whatever shape the API returns: string, array of segments,
// array of strings, or nested object. Never throws on unexpected shapes.
function renderValue(container, v, opts = {}) {
  container.textContent = "";
  if (v == null) return;
  if (typeof v === "string") {
    container.appendChild(textCard(v));
    return;
  }
  if (Array.isArray(v)) {
    if (v.length && typeof v[0] === "object" && v[0] !== null) {
      const card = document.createElement("div");
      card.className = "card";
      for (const seg of v) {
        const line = document.createElement("div");
        line.className = opts.lineClass || "transcript-line";
        if (seg && typeof seg === "object") {
          if (opts.speakers && (seg.speaker || seg.speaker_name)) {
            const sp = document.createElement("span");
            sp.className = "speaker";
            sp.textContent = seg.speaker || seg.speaker_name;
            line.appendChild(sp);
          }
          if (seg.start != null && !opts.noTime) {
            const ts = document.createElement("span");
            ts.className = "ts";
            ts.textContent = fmtTimestamp(seg.start) || String(seg.start);
            line.appendChild(ts);
          }
          const txt = document.createElement("span");
          txt.textContent = seg.text ?? seg.content ?? seg.summary ?? seg.title ?? JSON.stringify(seg);
          line.appendChild(txt);
        } else {
          line.textContent = String(seg);
        }
        card.appendChild(line);
      }
      container.appendChild(card);
    } else {
      const card = document.createElement("div");
      card.className = "card";
      for (const item of v) {
        const line = document.createElement("div");
        line.className = opts.lineClass || "action-item";
        line.textContent = typeof item === "string" ? item : JSON.stringify(item);
        card.appendChild(line);
      }
      container.appendChild(card);
    }
    return;
  }
  if (typeof v === "object") {
    // Nested object: render key sections (e.g. summary {overview, key_points}).
    const card = document.createElement("div");
    card.className = "card";
    for (const [k, val] of Object.entries(v)) {
      const line = document.createElement("div");
      line.style.marginBottom = "8px";
      if (typeof val === "string" || typeof val === "number") {
        const label = document.createElement("b");
        label.textContent = `${humanKey(k)}: `;
        line.appendChild(label);
        line.appendChild(document.createTextNode(String(val)));
      } else if (Array.isArray(val)) {
        const label = document.createElement("b");
        label.textContent = `${humanKey(k)}:`;
        line.appendChild(label);
        const ul = document.createElement("ul");
        ul.style.margin = "6px 0 0 18px";
        for (const item of val) {
          const li = document.createElement("li");
          li.textContent = typeof item === "string" ? item : JSON.stringify(item);
          ul.appendChild(li);
        }
        line.appendChild(ul);
      } else {
        line.innerHTML = "";
        const label = document.createElement("b");
        label.textContent = `${humanKey(k)}: `;
        line.appendChild(label);
        line.appendChild(document.createTextNode(JSON.stringify(val)));
      }
      card.appendChild(line);
    }
    container.appendChild(card);
    return;
  }
  container.appendChild(textCard(String(v)));
}

function humanKey(k) {
  return k.replace(/_/g, " ").replace(/\b\w/g, (c) => c.toUpperCase());
}

function findField(body, names) {
  const lower = new Map(Object.keys(body).map((k) => [k.toLowerCase(), k]));
  for (const n of names) {
    const k = lower.get(n.toLowerCase());
    if (k != null && body[k] != null) return body[k];
  }
  return null;
}

async function openRecording(id) {
  activeId = id;
  renderList();
  $("detail-empty").classList.add("hidden");
  const view = $("detail-view");
  view.classList.remove("hidden");
  $("d-title").textContent = "Loading…";
  $("d-meta").textContent = "";
  $("d-summary").textContent = "";
  $("d-actions").textContent = "";
  $("d-transcript").textContent = "";

  const d = await invoke("recording_detail", { id });
  const r = d.recording || {};
  // Detail fields are flattened at the top level (id/title alongside
  // transcript/summary/...), so the whole object is the body.
  const body = d.body || d;
  $("d-title").textContent = r.title || d.title || "(untitled)";
  $("d-meta").textContent = [fmtDate(r.created_at || d.created_at), fmtDuration(r.duration || d.duration)].filter(Boolean).join(" · ");

  const summary = findField(body, ["summary", "notes", "recap"]);
  if (summary) {
    const sec = section("Summary");
    renderValue(sec, summary);
    $("d-summary").replaceChildren(sec);
  }
  const actions = findField(body, ["action_items", "actionitems", "action_items_list", "todos", "tasks"]);
  if (actions) {
    const sec = section("Action items");
    renderValue(sec, actions, { lineClass: "action-item", noTime: true });
    $("d-actions").replaceChildren(sec);
  }
  const transcript = findField(body, ["transcript", "transcription"]);
  if (transcript) {
    const sec = section("Transcript");
    renderValue(sec, transcript, { speakers: true });
    $("d-transcript").replaceChildren(sec);
  }
  if (d.offline || body.offline) {
    const sec = section("Offline");
    sec.appendChild(textCard("Showing cached information (could not reach Pocket — check your connection)."));
    $("d-summary").replaceChildren(sec);
  }
}

refreshLogin().catch((e) => {
  $("login-error").textContent = `Failed to start: ${e}`;
});
