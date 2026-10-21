// Sing-Along Studio - Frontend Logic

// Default show colors (keep in sync with DEFAULT_THEME in app/theme.py)
const DEFAULT_PERF_COLORS = {
  bg_color: "#0b1120",
  text_color: "#ffffff",
  title_color: "#38bdf8"
};
// The color settings of a song (studio), with the input of each; which are shown depends on the theme
const SONG_COLOR_INPUTS = {
  bg_color: "song-bg-color",
  text_color: "song-text-color",
  title_color: "song-title-color",
  glow_color: "song-glow-color",   // Aurora Glow only; follows the title color until set
  light_color: "song-light-color"  // Spotlight Stage only; follows the title color until set
};
const THEME_COLOR_HINTS = {
  blank: "צבעי הרקע, המילים והכותרת של השקופיות והסרטון.",
  aurora: "צבע הרקע הוא בסיס הזוהר, וצבע הזוהר קובע את גווניו. צבע הכותרת הוא צבע הטקסט של הכותרת בלבד.",
  spotlight: "צבע הרקע הוא הבמה, ובהירות הבמה מכהה או מבהירה אותו. צבע האור קובע את גוון הזרקור. על במה בהירה מאוד מומלץ צבע מילים כהה.",
  ai: "הרקע הוא התמונה עצמה. צבע המילים נשלח לבינה המלאכותית כדי שהתמונה תנוגד לו, ולכן בחר אותו לפני יצירת הרקע. צבע הכותרת משפיע על כותרת השיר בלבד."
};

// State
let allSongs = [];
let activeTab = "library";
let currentEditingSong = null;
let currentPerformance = {
  id: null,
  title: "ערב שירה בציבור",
  date: new Date().toISOString().split("T")[0],
  song_ids: [],
  ...DEFAULT_PERF_COLORS
};

// Studio State
let studioVerses = [];
let nextUntimedVerseIndex = 0;
let selectedAudioFile = null;     // the karaoke version (or the one made from the singer version)
let selectedSingerFile = null;    // the version with the singer
let audioMode = "singer_only";   // "singer_only" (karaoke made from the singer version, the default) or "two_versions" (karaoke + singer)
let karaokeDerived = false;       // the karaoke audio was made from the singer version, so both share one timeline
let karaokeStale = false;         // ...but the singer version was replaced since
let studioSingerUrl = null;       // link the singer version came from
let deriveBusy = false;           // the karaoke version is being made from the singer version
let studioTheme = "blank";     // the song's background: blank, aurora, spotlight or ai
const noColors = () => ({ bg_color: null, text_color: null, title_color: null, glow_color: null, light_color: null });
let studioBrightness = null;   // Spotlight Stage: how bright the stage is, 0-200 (% of the background color); null = the default
let studioColors = noColors();  // the song's own colors (#rrggbb); null = the default
let studioTranscript = null;  // the raw speech-to-text response of the last automatic timing, sent with the next save
let studioBackground = null;   // the AI picture: { url, base64, textColor }; base64 is set only for a picture not yet saved
let studioYoutubeUrl = null;  // set when the song's audio came from a YouTube link (enables AI timing)
let convertingVideoSong = false;  // the studio is turning an imported karaoke video into a song of this app

// Fullscreen Stage State
let stageSlides = [];
let currentStageSlideIndex = 0;

// Helper: an icon from the SVG sprite in index.html
function icon(name) {
  return `<svg class="icon" aria-hidden="true"><use href="#i-${name}"/></svg>`;
}

// Point an existing sprite icon (<svg><use></svg>) at another symbol
function setIcon(svg, name) {
  svg.querySelector("use").setAttribute("href", `#i-${name}`);
}

// Helper: Toast Notifications
function showToast(message, type = "info") {
  const container = document.getElementById("toast-container");
  const toast = document.createElement("div");
  toast.className = `toast toast-${type}`;
  toast.innerText = message;
  container.appendChild(toast);
  setTimeout(() => {
    toast.style.opacity = "0";
    setTimeout(() => toast.remove(), 300);
  }, 3500);
}

// Helper: Format Seconds to MM:SS.S
function formatTime(seconds) {
  if (isNaN(seconds) || seconds < 0) return "00:00.0";
  const mins = Math.floor(seconds / 60);
  const secs = (seconds % 60).toFixed(1);
  return `${mins.toString().padStart(2, "0")}:${secs.padStart(4, "0")}`;
}

// Helper: Detect Hebrew
function isHebrew(text) {
  return /[\u0590-\u05FF]/.test(text);
}

// Only one player at a time: the studio, library preview and live stage each have their own
// <audio> or <video>, and starting one must silence the rest (otherwise two songs play mixed together).
function setupSingleAudioPlayback() {
  // "play" doesn't bubble, so listen in the capture phase
  document.addEventListener("play", (e) => {
    document.querySelectorAll("audio, video").forEach(other => {
      if (other !== e.target && !other.paused) other.pause();
    });
  }, true);
}

// ==================== INITIALIZATION ====================
document.addEventListener("DOMContentLoaded", () => {
  setupSingleAudioPlayback();
  loadUiSettings();
  setupThemeSelector();
  setupNavigation();
  setupLibrary();
  setupModalFullscreen();
  setupVideoImport();
  setupCsvImport();
  setupStudio();
  setupAutoTiming();
  setupAiLyrics();
  setupSongTheme();
  setupSetlist();
  setupFullscreenStage();
  setupUpdateCheck();
  setupWindowChrome();
  loadSongs();
  loadPerformances();
});

// ==================== WINDOW CHROME (desktop app only) ====================
// The desktop window has no Windows title bar: the header is the title bar. Empty parts of it drag the window (double click
// maximizes), the buttons at the top right minimize / maximize / close, and thin strips along the edges resize it. The
// commands go to the native window (desktop.rs `window_command`).
function setupWindowChrome() {
  const win = window.desktopWindow;
  const header = document.querySelector("header");
  if (!win || !header) return;
  document.documentElement.classList.add("desktop-window");

  const icons = {
    minimize: '<svg viewBox="0 0 10 10"><path d="M0 5h10" /></svg>',
    maximize: '<svg viewBox="0 0 10 10"><rect x="0.5" y="0.5" width="9" height="9" /></svg>',
    restore: '<svg viewBox="0 0 10 10"><path d="M2.5 2.5v-2h7v7h-2M0.5 2.5h7v7h-7z" /></svg>',
    close: '<svg viewBox="0 0 10 10"><path d="M0 0l10 10M10 0L0 10" /></svg>',
  };
  const labels = { minimize: "מזעור", maximize: "הגדלה", close: "סגירה" };
  const controls = document.createElement("div");
  controls.className = "window-controls";
  for (const name of ["minimize", "maximize", "close"]) {
    const button = document.createElement("button");
    button.className = "window-control window-" + name;
    button.title = labels[name];
    button.innerHTML = icons[name];
    button.addEventListener("click", () => win.send(name));
    controls.appendChild(button);
  }
  header.appendChild(controls);

  window.setWindowMaximized = maximized => {
    document.documentElement.classList.toggle("window-maximized", maximized);
    const button = controls.querySelector(".window-maximize");
    button.innerHTML = maximized ? icons.restore : icons.maximize;
    button.title = maximized ? "שחזור" : labels.maximize;
  };

  const onBackground = event => !event.target.closest("a, button, input, select, textarea");
  // The first press hands the mouse to the native window drag, which swallows the release, so the browser never reports a
  // double click: it is recognized here from two presses close in time and place instead.
  let lastPress = { time: 0, x: 0, y: 0 };
  header.addEventListener("mousedown", event => {
    if (event.button !== 0 || !onBackground(event)) return;
    const now = performance.now();
    const again = now - lastPress.time < 500 && Math.hypot(event.screenX - lastPress.x, event.screenY - lastPress.y) < 6;
    lastPress = again ? { time: 0, x: 0, y: 0 } : { time: now, x: event.screenX, y: event.screenY };
    win.send(again ? "maximize" : "drag");
  });

  for (const edge of ["n", "s", "e", "w", "ne", "nw", "se", "sw"]) {
    const strip = document.createElement("div");
    strip.className = "resize-edge resize-" + edge;
    strip.addEventListener("mousedown", event => {
      if (event.button === 0) win.send("resize:" + edge);
    });
    document.body.appendChild(strip);
  }
}

// ==================== SELF-UPDATE (desktop app only) ====================
// The desktop app checks in the background at startup whether a newer exe is published. This asks for the answer and, if
// there is one, offers it; "not now" only closes the dialog (it comes back at the next start).
function setupUpdateCheck() {
  if (!(window.pywebview && window.pywebview.api)) return; // the desktop shim: no updates in a browser
  const modal = document.getElementById("update-modal");
  const text = document.getElementById("update-text");
  const progress = document.getElementById("update-progress");
  const progressText = document.getElementById("update-progress-text");
  const errorBox = document.getElementById("update-error");
  const installBtn = document.getElementById("update-install");
  const dismissBtn = document.getElementById("update-dismiss");
  const baseText = text.textContent;
  let timer = null;

  const status = async (method = "GET", path = "status") => {
    const res = await fetch("/__desktop/update/" + path, { method });
    if (!res.ok) throw new Error("HTTP " + res.status);
    return res.json();
  };
  // Numbers and units keep their order inside Hebrew text (isolated left-to-right runs)
  const ltr = (t) => "\u2066" + t + "\u2069";
  const mb = (bytes) => (bytes / 1048576).toFixed(1);

  function render(st) {
    const busy = st.state === "downloading" || st.state === "installing";
    installBtn.disabled = busy;
    dismissBtn.disabled = busy;
    progress.hidden = !busy;
    if (st.state === "downloading") {
      progressText.textContent = st.size
        ? `מוריד... ${ltr(`${mb(st.done)} / ${mb(st.size)} MB`)}`
        : `מוריד... ${ltr(`${mb(st.done)} MB`)}`;
    } else if (st.state === "installing") {
      progressText.textContent = "מתקין ופותח מחדש...";
    }
    errorBox.hidden = !st.error;
    errorBox.textContent = st.error ? `העדכון נכשל: ${st.error}` : "";
    installBtn.textContent = st.error ? "נסה שוב" : "הורד והתקן";
    const when = st.published ? new Date(st.published) : null;
    const details = [];
    if (when && !isNaN(when)) details.push("פורסמה ב-" + ltr(when.toLocaleString("he-IL", { dateStyle: "short", timeStyle: "short" })));
    if (st.size) details.push(ltr(mb(st.size) + " MB"));
    text.textContent = baseText + (details.length ? ` (${details.join(", ")})` : "");
  }

  async function follow() {
    clearTimeout(timer);
    try {
      const st = await status();
      render(st);
      if (st.state === "downloading" || st.state === "installing") timer = setTimeout(follow, 400);
    } catch (e) {
      // The app is restarting: the page is about to go away
      progress.hidden = false;
      progressText.textContent = "מפעיל מחדש...";
      timer = setTimeout(follow, 1000);
    }
  }

  dismissBtn.addEventListener("click", () => modal.classList.remove("active"));
  installBtn.addEventListener("click", async () => {
    errorBox.hidden = true;
    try {
      render(await status("POST", "install"));
    } catch (e) {
      errorBox.hidden = false;
      errorBox.textContent = "העדכון נכשל: " + e.message;
      return;
    }
    follow();
  });

  // The check runs in the background: ask until it has an answer (about a minute at most)
  (async () => {
    for (let i = 0; i < 40; i++) {
      let st;
      try {
        st = await status();
      } catch (e) {
        return;
      }
      if (st.state === "available") {
        render(st);
        modal.classList.add("active");
        return;
      }
      if (st.state !== "checking" && !(st.state === "idle" && i < 5)) return;
      await new Promise((resolve) => setTimeout(resolve, 1500));
    }
  })();
}

// ==================== UI SETTINGS ====================
// Preferences (theme, video export options) are saved by the server in a file in the settings folder,
// not in localStorage: the desktop app gets a new port, and so a new empty localStorage, at every launch.
let uiSettings = {};

async function loadUiSettings() {
  try {
    const res = await fetch("/api/ui-settings");
    if (res.ok) uiSettings = await res.json();
  } catch (e) { /* the page works with defaults */ }
  migrateLocalVideoOptions();
}

// Before the settings file, the video export choice lived in this browser's localStorage: move it over once
function migrateLocalVideoOptions() {
  const OLD_KEY = "videoExportOptions";
  try {
    const old = JSON.parse(localStorage.getItem(OLD_KEY) || "null");
    localStorage.removeItem(OLD_KEY);
    const valid = old && old.fps >= VIDEO_FPS_MIN && old.fps <= VIDEO_FPS_MAX;
    if (valid && !uiSettings.video_export) saveUiSettings({ video_export: { fps: old.fps } });
  } catch (e) { /* no localStorage or a corrupt value: nothing to move */ }
}

// Apply changes now and save them; a failed save keeps them for this visit and says so
async function saveUiSettings(changes) {
  uiSettings = { ...uiSettings, ...changes };
  try {
    const res = await fetch("/api/ui-settings", {
      method: "PUT",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(changes)
    });
    if (!res.ok) throw new Error((await res.json().catch(() => ({}))).detail || res.statusText);
  } catch (err) {
    showToast("לא ניתן לשמור את ההגדרה: " + err.message, "error");
  }
}

// ==================== THEME ====================
// The theme is the data-theme attribute on <html>. The server writes the saved theme (default: original)
// into the page as it sends it, so the first paint is right; this keeps the menu in sync and saves choices.
const THEMES = ["original", "dark", "light"];
const DEFAULT_THEME = "original";

function currentTheme() {
  return document.documentElement.dataset.theme || DEFAULT_THEME;
}

function applyTheme(theme) {
  if (!THEMES.includes(theme)) theme = DEFAULT_THEME;
  document.documentElement.dataset.theme = theme;
  document.querySelectorAll("[data-theme-option]").forEach(item => {
    item.setAttribute("aria-checked", String(item.dataset.themeOption === theme));
  });
  saveUiSettings({ theme });
}

function setupThemeSelector() {
  const btn = document.getElementById("btn-theme");
  const menu = document.getElementById("theme-menu");
  const closeMenu = () => {
    menu.hidden = true;
    btn.setAttribute("aria-expanded", "false");
  };

  document.querySelectorAll("[data-theme-option]").forEach(item => {
    item.setAttribute("aria-checked", String(item.dataset.themeOption === currentTheme()));
    item.addEventListener("click", () => {
      applyTheme(item.dataset.themeOption);
      closeMenu();
    });
  });
  btn.addEventListener("click", (e) => {
    e.stopPropagation();
    menu.hidden = !menu.hidden;
    btn.setAttribute("aria-expanded", String(!menu.hidden));
  });
  document.addEventListener("click", (e) => {
    if (!menu.hidden && !menu.contains(e.target)) closeMenu();
  });
  document.addEventListener("keydown", (e) => {
    if (e.key === "Escape") closeMenu();
  });
}

// ==================== NAVIGATION ====================
function setupNavigation() {
  const navBtns = document.querySelectorAll(".nav-btn");
  navBtns.forEach(btn => {
    btn.addEventListener("click", () => {
      const tab = btn.dataset.tab;
      switchTab(tab);
    });
  });

  document.getElementById("btn-add-new-song").addEventListener("click", () => {
    resetStudio();
    switchTab("studio");
  });
}

function switchTab(tabId) {
  activeTab = tabId;
  document.querySelectorAll(".nav-btn").forEach(b => {
    b.classList.toggle("active", b.dataset.tab === tabId);
  });
  document.querySelectorAll(".tab-pane").forEach(pane => {
    pane.classList.toggle("active", pane.id === `tab-${tabId}`);
  });

  if (tabId === "library") {
    loadSongs();
  } else if (tabId === "setlist") {
    renderSetlistAvailableSongs();
  }
}

// ==================== SONG LIBRARY ====================
async function loadSongs() {
  try {
    const search = document.getElementById("library-search").value;
    const res = await fetch(`/api/songs?search=${encodeURIComponent(search)}`);
    allSongs = await res.json();
    renderSongCards(allSongs);
    renderSetlistAvailableSongs();
    scheduleBpmPoll();
  } catch (err) {
    showToast("שגיאה בטעינת ספריית השירים", "error");
    console.error(err);
  }
}

// ---- Tempo (BPM). The server keeps it in the song: it is detected in the background after a song is saved, for songs of
// earlier versions at startup, and the user can correct it by clicking the badge. `bpm` is a number, null (no tempo) or
// missing (not detected yet).
function formatBpm(bpm) {
  return Number.isInteger(bpm) ? String(bpm) : bpm.toFixed(1);
}

function songBpmPending(song) {
  return song.bpm === undefined && !!(song.has_audio || song.has_video);
}

function bpmBadgeHtml(song) {
  const known = typeof song.bpm === "number";
  const pending = songBpmPending(song);
  const text = known ? `${formatBpm(song.bpm)} BPM` : pending ? "מחשב…" : "BPM —";
  return `<button type="button" class="bpm-badge${pending ? " pending" : ""}" title="קצב השיר (BPM). לחץ כדי לתקן">${icon("activity")}<span dir="auto">${text}</span></button>`;
}

function setupBpmBadge(root, song) {
  root.querySelector(".bpm-badge").addEventListener("click", () => editSongBpm(song));
}

function renderBpmEverywhere() {
  renderSongCards(allSongs);
  renderSetlistAvailableSongs();
  renderSetlistQueue();
}

async function editSongBpm(song) {
  const current = typeof song.bpm === "number" ? formatBpm(song.bpm) : "";
  const answer = prompt(`קצב (BPM) של "${song.title}":\n(השאר ריק כדי למחוק את הקצב)`, current);
  if (answer === null) return;
  const text = answer.trim().replace(",", ".");
  const bpm = text === "" ? null : Number(text);
  if (bpm !== null && !(bpm >= 30 && bpm <= 300)) {
    showToast("הקצב צריך להיות מספר בין 30 ל-300", "error");
    return;
  }
  try {
    const res = await fetch(`/api/songs/${encodeURIComponent(song.id)}/bpm`, {
      method: "PUT",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ bpm })
    });
    if (!res.ok) throw new Error((await res.json().catch(() => ({}))).detail || "השמירה נכשלה");
    song.bpm = (await res.json()).bpm;
    renderBpmEverywhere();
  } catch (err) {
    showToast(`שגיאה בשמירת הקצב: ${err.message}`, "error");
  }
}

// While songs are waiting for their tempo, look for it every few seconds (without redrawing anything else).
let bpmPollTimer = null;
function scheduleBpmPoll() {
  clearTimeout(bpmPollTimer);
  if (!allSongs.some(songBpmPending)) return;
  bpmPollTimer = setTimeout(pollPendingBpm, 5000);
}

async function pollPendingBpm() {
  try {
    if (!document.hidden) {
      const fresh = await (await fetch("/api/songs")).json();
      let changed = false;
      for (const s of fresh) {
        const song = allSongs.find(o => o.id === s.id);
        if (song && song.bpm === undefined && s.bpm !== undefined) {
          song.bpm = s.bpm;
          changed = true;
        }
      }
      if (changed) renderBpmEverywhere();
    }
  } catch (err) {
    console.error(err);
  }
  scheduleBpmPoll();
}

function setupLibrary() {
  document.getElementById("library-search").addEventListener("input", () => loadSongs());

  // Modal Close
  document.getElementById("modal-close-btn").addEventListener("click", () => {
    const modal = document.getElementById("preview-modal");
    setModalFullscreen(false);
    modalPlayer = null;
    modal.classList.remove("active");
    const audio = document.getElementById("modal-audio");
    audio.pause();
    audio.src = "";
    const video = document.getElementById("modal-video");
    video.pause();
    video.removeAttribute("src");
    video.load();
  });
}

function renderSongCards(songs) {
  const container = document.getElementById("songs-container");
  container.innerHTML = "";

  if (songs.length === 0) {
    container.innerHTML = `
      <div class="empty-state">
        <div class="empty-icon">${icon("music")}</div>
        <h3>לא נמצאו שירים</h3>
        <p>לחץ על <strong>שיר חדש</strong> כדי להוסיף שיר לספרייה.</p>
      </div>
    `;
    return;
  }

  songs.forEach(song => {
    const card = document.createElement("div");
    card.className = "card";
    const verseCount = song.verses ? song.verses.length : 0;
    const durationStr = formatTime(song.duration || 0).split(".")[0];
    const videoSong = isVideoSong(song);

    card.innerHTML = `
      <div class="card-header">
        <button class="card-cover btn-preview" title="נגן ותצוגה מקדימה">
          <span class="icon-rest">${icon(videoSong ? "video" : "music")}</span>
          <span class="icon-hover">${icon("play")}</span>
        </button>
        <div class="card-heading">
          <div class="card-title" title="${escapeHtml(song.title)}">${escapeHtml(song.title)}</div>
          <div class="card-artist">${escapeHtml(song.artist || "אמן לא צוין")}</div>
        </div>
        ${videoSong ? `<span class="card-badge" title="סרטון קריוקי שיובא כמו שהוא">${icon("video")} סרטון קריוקי</span>` : ""}
      </div>

      <div class="card-meta">
        ${videoSong
          ? `<span class="chip">${icon("video")} מוצג כמו שהוא</span><span class="chip">${icon("clock")} <span dir="ltr">${durationStr}</span></span>`
          : `<span class="chip">${icon("text")} ${verseCount} בתים</span><span class="chip">${icon("clock")} <span dir="ltr">${durationStr}</span></span>${song.has_audio ? "" : `<span class="chip chip-muted">${icon("mute")} ללא שמע</span>`}`}
        ${bpmBadgeHtml(song)}
      </div>

      <div class="card-actions">
        ${videoSong
          ? `<button class="btn btn-secondary btn-sm btn-convert" title="הפוך לגרסה של האפליקציה: מילים, תזמון ורקע משלנו">
              ${icon("sync")} המר
            </button>
            <button class="icon-btn icon-btn-sm btn-rename" title="ערוך שם שיר ואמן">
              ${icon("edit")}
            </button>`
          : `<button class="btn btn-secondary btn-sm btn-edit" title="ערוך באולפן">
              ${icon("edit")} ערוך
            </button>`}
        <button class="btn btn-ghost btn-sm btn-pptx" title="הורד מצגת PowerPoint">
          ${icon("slides")} מצגת
        </button>
        <button class="btn btn-ghost btn-sm btn-video" title="צור סרטון קריוקי MP4">
          ${icon("video")} וידאו
        </button>
        <span class="spacer"></span>
        <button class="icon-btn icon-btn-sm icon-btn-ghost icon-btn-danger btn-delete" title="מחק מהספרייה">
          ${icon("trash")}
        </button>
      </div>
    `;

    // Handlers
    setupBpmBadge(card, song);
    card.querySelector(".btn-preview").addEventListener("click", () => openPreviewModal(song));
    card.querySelector(".btn-pptx").addEventListener("click", () => exportSongPptx(song.id));
    card.querySelector(".btn-video").addEventListener("click", () => exportSongVideo(song.id));
    if (videoSong) {
      card.querySelector(".btn-convert").addEventListener("click", () => convertVideoSong(song));
      card.querySelector(".btn-rename").addEventListener("click", () => editVideoSongDetails(song));
    } else {
      card.querySelector(".btn-edit").addEventListener("click", () => loadSongIntoStudio(song));
    }
    card.querySelector(".btn-delete").addEventListener("click", () => deleteSong(song.id, song.title));

    container.appendChild(card);
  });
}

// A finished export is a file on the server. In a browser it downloads; in the desktop app (window.pywebview)
// a native Save As dialog copies it instead, because the embedded browser does not download files.
async function deliverDownload(data, successMessage) {
  const api = window.pywebview && window.pywebview.api;
  if (!api) {
    window.location.href = data.download_url;
    showToast(successMessage, "success");
    return;
  }
  const parts = data.download_url.split("/");
  const saved = await api.save_export(parts[parts.length - 2], decodeURIComponent(parts[parts.length - 1]));
  if (saved) showToast(`${successMessage} נשמר ב: ${saved}`, "success");
}

// Ask how the PowerPoint should behave. Resolves to { wait_for_click, word_animation }, or to null if the user cancels.
// Both options are selected every time the dialog opens.
function askPptxOptions() {
  const modal = document.getElementById("pptx-options-modal");
  const waitBox = document.getElementById("pptx-wait-click");
  const wordBox = document.getElementById("pptx-word-anim");
  waitBox.checked = true;
  wordBox.checked = true;
  const chosen = () => ({ wait_for_click: waitBox.checked, word_animation: wordBox.checked });
  return new Promise(resolve => {
    const finish = (value) => {
      modal.classList.remove("active");
      modal.onclick = null;
      document.removeEventListener("keydown", onKey);
      resolve(value);
    };
    const onKey = (e) => {
      if (e.key === "Escape") finish(null);
      else if (e.key === "Enter") { e.preventDefault(); finish(chosen()); }
    };
    document.addEventListener("keydown", onKey);
    modal.onclick = (e) => { if (e.target === modal) finish(null); };
    document.getElementById("pptx-options-confirm").onclick = () => finish(chosen());
    document.getElementById("pptx-options-cancel").onclick = () => finish(null);
    modal.classList.add("active");
    document.getElementById("pptx-options-confirm").focus();
  });
}

async function exportSongPptx(songId) {
  const options = await askPptxOptions();
  if (!options) return;
  showToast("מייצר מצגת PowerPoint...", "info");
  try {
    const res = await fetch("/api/export/pptx", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ song_id: songId, ...options })
    });
    const data = await res.json();
    if (data.download_url) {
      await deliverDownload(data, "המצגת נוצרה והורדה בהצלחה!");
    }
  } catch (err) {
    showToast("שגיאה ביצירת המצגת", "error");
  }
}

// ==================== VIDEO EXPORT OPTIONS ====================
const VIDEO_FPS_DEFAULT = 20, VIDEO_FPS_MIN = 1, VIDEO_FPS_MAX = 30;

// Ask how the video should be built. Resolves to { frame_rate } (frames per second), or to null if the user
// cancels. The last choice is remembered.
function askVideoOptions() {
  const modal = document.getElementById("video-options-modal");
  const fpsInput = document.getElementById("video-fps");

  const saved = uiSettings.video_export || {};
  fpsInput.value = saved.fps >= VIDEO_FPS_MIN && saved.fps <= VIDEO_FPS_MAX ? saved.fps : VIDEO_FPS_DEFAULT;

  return new Promise(resolve => {
    const finish = (value) => {
      modal.classList.remove("active");
      modal.onclick = null;
      document.removeEventListener("keydown", onKey);
      resolve(value);
    };
    const submit = () => {
      const fps = Number(fpsInput.value);
      if (fpsInput.value === "" || !(fps >= VIDEO_FPS_MIN && fps <= VIDEO_FPS_MAX)) {
        showToast(`קצב הפריימים חייב להיות מספר בין ${VIDEO_FPS_MIN} ל-${VIDEO_FPS_MAX}`, "error");
        fpsInput.focus();
        return;
      }
      saveUiSettings({ video_export: { fps } });
      finish({ frame_rate: fps });
    };
    const onKey = (e) => {
      if (e.key === "Escape") finish(null);
      else if (e.key === "Enter") { e.preventDefault(); submit(); }
    };
    document.addEventListener("keydown", onKey);
    modal.onclick = (e) => { if (e.target === modal) finish(null); };  // a click on the dark backdrop cancels
    document.getElementById("video-options-confirm").onclick = submit;
    document.getElementById("video-options-cancel").onclick = () => finish(null);
    modal.classList.add("active");
    fpsInput.focus();
  });
}

// Posts a video export and shows a toast with a progress bar for as long as the server is rendering.
async function postVideoExport(payload, label) {
  const progressId = (crypto.randomUUID ? crypto.randomUUID() : String(Date.now()) + Math.random()).replace(/[^\w-]/g, "");
  const toast = document.createElement("div");
  toast.className = "toast toast-info";
  toast.innerHTML = '<div class="toast-label"></div><div class="progress-bar"><div class="progress-bar-fill"></div></div>';
  const labelEl = toast.querySelector(".toast-label");
  const fill = toast.querySelector(".progress-bar-fill");
  const startedAt = Date.now();
  const setProgress = (fraction) => {
    const pct = Math.round(fraction * 100);
    // Remaining time at the pace so far; only shown once there is enough to go on
    const elapsed = (Date.now() - startedAt) / 1000;
    let eta = "";
    if (fraction >= 0.03 && fraction < 1 && elapsed >= 3) {
      const left = Math.max(1, Math.round(elapsed * (1 - fraction) / fraction));
      eta = ` \u00B7 \u05E0\u05D5\u05EA\u05E8\u05D5 \u05DB-\u200E${Math.floor(left / 60)}:${String(left % 60).padStart(2, "0")}\u200E`;
    }
    labelEl.innerText = `${label} \u200E${pct}%\u200E${eta}`;
    fill.style.width = pct + "%";
  };
  setProgress(0);
  document.getElementById("toast-container").appendChild(toast);
  let polling = true;
  const poll = async () => {
    while (polling) {
      await new Promise(r => setTimeout(r, 1000));
      if (!polling) break;
      try {
        const p = (await (await fetch(`/api/export/video/progress/${progressId}`)).json()).progress;
        if (typeof p === "number" && polling) setProgress(p);
      } catch (e) { /* the next poll tries again */ }
    }
  };
  poll();
  try {
    const res = await fetch("/api/export/video", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ ...payload, progress_id: progressId })
    });
    return await res.json();
  } finally {
    polling = false;
    toast.remove();
  }
}

// options: what askVideoOptions resolved to; asked for here when the caller has not already done so
async function exportSongVideo(songId, options) {
  if (options === undefined) options = await askVideoOptions();
  if (!options) return;
  try {
    const data = await postVideoExport({ song_id: songId, frame_rate: options.frame_rate }, "מרנדר סרטון קריוקי");
    if (data.download_url) {
      await deliverDownload(data, "סרטון הקריוקי נוצר בהצלחה!");
    } else {
      showToast("שגיאה ביצירת הסרטון: " + (data.detail || "שגיאה"), "error");
    }
  } catch (err) {
    showToast("שגיאה ברינדור הווידאו", "error");
  }
}

async function deleteSong(songId, songTitle) {
  if (!confirm(`האם אתה בטוח שברצונך למחוק את השיר "${songTitle}"?`)) return;
  try {
    await fetch(`/api/songs/${songId}`, { method: "DELETE" });
    showToast("השיר נמחק בהצלחה", "success");
    loadSongs();
  } catch (err) {
    showToast("שגיאה במחיקת השיר", "error");
  }
}

function openPreviewModal(song) {
  const modal = document.getElementById("preview-modal");
  document.getElementById("modal-song-title").innerText = song.title;
  document.getElementById("modal-song-artist").innerText = song.artist || "";
  const audio = document.getElementById("modal-audio");
  const video = document.getElementById("modal-video");
  const lyricsBox = document.getElementById("modal-preview-lyrics");
  lyricsBox.innerText = song.verses && song.verses.length > 0 ? song.verses[0].text : "(אין מילים שמורות)";
  lyricsBox._previewText = null;
  lyricsBox.setAttribute("dir", song.verses && song.verses.length > 0 && isHebrew(song.verses[0].text) ? "rtl" : "ltr");
  setModalFullscreenLabel(false);

  // An imported karaoke video is played as the video it is; our songs show their lyrics with the audio
  const videoSong = isVideoSong(song);
  lyricsBox.parentElement.style.display = videoSong ? "none" : "";
  audio.style.display = videoSong ? "none" : "";
  video.hidden = !videoSong;
  document.getElementById("modal-export-pptx").onclick = () => exportSongPptx(song.id);
  document.getElementById("modal-export-video").onclick = () => exportSongVideo(song.id);
  if (videoSong) {
    audio.pause();
    audio.removeAttribute("src");
    video.src = `/api/songs/${encodeURIComponent(song.id)}/video`;
    modal.classList.add("active");
    video.play().catch(() => {});
    return;
  }

  audio.src = `/api/songs/${song.id}/audio`;
  modalPlayer = { song, cache: { key: null, els: [] }, frame: null };
  applyModalColors(song);
  const render = () => renderModalLyrics(audio.currentTime);
  // timeupdate fires only ~4 times a second, so a word's fill is driven by animation frames while playing
  const tick = () => {
    render();
    modalPlayer.frame = audio.paused ? null : requestAnimationFrame(tick);
  };
  audio.onplay = () => { if (modalPlayer.frame === null) modalPlayer.frame = requestAnimationFrame(tick); };
  audio.ontimeupdate = render;
  audio.onseeked = render;

  document.getElementById("modal-export-pptx").onclick = () => exportSongPptx(song.id);
  document.getElementById("modal-export-video").onclick = () => exportSongVideo(song.id);

  modal.classList.add("active");
  audio.play().catch(() => {});
}

// The library player's lyrics box shows the song's own colors (as the live stage does); without them, the default panel
let modalPlayer = null;
function applyModalColors(song) {
  const box = document.getElementById("modal-preview-lyrics");
  const stage = box.parentElement;
  const hex = (key) => (/^#[0-9a-f]{6}$/i.test(song[key] || "") ? song[key] : null);
  const bg = hex("bg_color") || DEFAULT_PERF_COLORS.bg_color;
  const text = hex("text_color") || DEFAULT_PERF_COLORS.text_color;
  const title = hex("title_color") || DEFAULT_PERF_COLORS.title_color;
  const lightText = colorLuminance(text) >= 0.5;
  box.style.color = text;
  box.style.textShadow = lightText ? "" : "0 2px 10px rgba(255, 255, 255, 0.7)";
  stage.style.setProperty("--prev-highlight", songHighlightColor(song, text));

  // The song's theme, drawn as the studio's live preview and the exports do (dark text needs its light background)
  const theme = ["aurora", "spotlight", "ai"].includes(song.theme) ? song.theme : "blank";
  const brightness = Number.isFinite(song.stage_brightness) && song.stage_brightness >= 0 && song.stage_brightness <= 200
    ? song.stage_brightness : (lightText ? 45 : 150);
  stage.classList.remove("theme-aurora", "theme-spotlight", "theme-ai");
  stage.style.backgroundImage = "";
  stage.style.background = theme === "blank" ? bg : "";
  stage.style.setProperty("--prev-bg", bg);
  stage.style.setProperty("--prev-glow", hex("glow_color") || title);
  stage.style.setProperty("--prev-light", hex("light_color") || title);
  stage.style.setProperty("--prev-stage", spotlightStageColor(bg, brightness));
  if (theme === "aurora" || theme === "spotlight") {
    stage.classList.add(`theme-${theme}`);
  } else if (theme === "ai" && song.has_background) {
    stage.classList.add("theme-ai");
    stage.style.backgroundImage = `url("/api/songs/${encodeURIComponent(song.id)}/background?v=${Math.floor(song.updated_at || 0)}")`;
  } else if (theme === "ai") {
    stage.style.background = bg; // no picture yet: the exports fall back to the flat color
  }
}

function renderModalLyrics(curTime) {
  if (!modalPlayer || !modalPlayer.song.verses) return;
  const { song, cache } = modalPlayer;
  const box = document.getElementById("modal-preview-lyrics");
  const verse = song.verses.find((v, idx) => {
    const nextV = song.verses[idx + 1];
    const end = nextV ? nextV.start_time : (v.end_time || curTime + 5);
    return curTime >= v.start_time && curTime <= end;
  });
  fitModalLyrics();
  if (!verse) return;
  box.setAttribute("dir", isHebrew(verse.text) ? "rtl" : "ltr");
  if (verseHasWords(verse)) {
    renderWordFill(box, verse, curTime, cache);
  } else {
    setPreviewText(box, verse.text);
  }
}

// Fullscreen: the lyrics grow to the largest size at which every verse of the song fits the screen.
// The size is measured once per screen size (`fitSize` is cleared when that changes).
function fitModalLyrics() {
  const box = document.getElementById("modal-preview-lyrics");
  if (!isModalFullscreen() || !modalPlayer) {
    box.style.fontSize = "";
    return;
  }
  if (modalPlayer.fitSize === undefined) {
    const stage = box.parentElement;
    box.style.fontSize = "";
    modalPlayer.fitSize = Math.max(20, fitFontPx(box, modalPlayer.song.verses.map(stageVerseLines),
      (stage.clientWidth - 48) * 0.9, stage.clientHeight - 48, FS_LINE_HEIGHT, stage.clientHeight * 0.25));
  }
  box.style.fontSize = `${modalPlayer.fitSize}px`;
}

function isModalFullscreen() {
  return document.querySelector("#preview-modal .modal-content").classList.contains("pm-full");
}

function setModalFullscreenLabel(on) {
  document.getElementById("modal-fullscreen-btn").innerHTML = `${icon("screen")}<span>${on ? "יציאה ממסך מלא" : "מסך מלא"}</span>`;
}

// The player fills the screen: the browser's real fullscreen where allowed, plus a full-window layout that works anyway
function setModalFullscreen(on) {
  const content = document.querySelector("#preview-modal .modal-content");
  if (on === isModalFullscreen()) return;
  content.classList.toggle("pm-full", on);
  setModalFullscreenLabel(on);
  if (on) {
    if (content.requestFullscreen) content.requestFullscreen().catch(() => {});
  } else if (document.fullscreenElement) {
    document.exitFullscreen().catch(() => {});
  }
  if (modalPlayer) {
    modalPlayer.fitSize = undefined;
    renderModalLyrics(document.getElementById("modal-audio").currentTime);
  }
}

function setupModalFullscreen() {
  document.getElementById("modal-fullscreen-btn").addEventListener("click", () => {
    const video = document.getElementById("modal-video");
    if (!video.hidden) {
      // An imported karaoke video is the picture itself: the video element goes fullscreen with its own controls
      if (video.requestFullscreen) video.requestFullscreen().catch(() => {});
      return;
    }
    setModalFullscreen(!isModalFullscreen());
  });
  // Esc leaves the browser's fullscreen on its own: the layout follows. Without real fullscreen Esc is ours.
  document.addEventListener("fullscreenchange", () => {
    if (!document.fullscreenElement && isModalFullscreen()) setModalFullscreen(false);
  });
  document.addEventListener("keydown", (e) => {
    if (e.key === "Escape" && isModalFullscreen() && !document.fullscreenElement) setModalFullscreen(false);
  });
  window.addEventListener("resize", () => {
    if (!isModalFullscreen() || !modalPlayer) return;
    modalPlayer.fitSize = undefined;
    renderModalLyrics(document.getElementById("modal-audio").currentTime);
  });
}

// ==================== TAP-TO-SYNC STUDIO ====================
function setupStudio() {
  const audio = document.getElementById("studio-audio");
  const scrubber = document.getElementById("audio-scrubber");
  const playBtn = document.getElementById("btn-play-pause");
  const tapBtn = document.getElementById("btn-tap-sync");
  const rawLyrics = document.getElementById("song-raw-lyrics");

  // Verses are split automatically from the lyrics box as it is edited
  rawLyrics.addEventListener("input", () => {
    scheduleVerseSync();
  });

  setupAudioSources();
  document.querySelectorAll(".file-picker input[type=file]").forEach(input => {
    input.addEventListener("change", () => syncFilePicker(input));
  });

  // Play/Pause
  playBtn.addEventListener("click", () => {
    if (audio.paused) {
      audio.play();
    } else {
      audio.pause();
    }
  });

  document.getElementById("btn-stop").addEventListener("click", () => {
    audio.pause();
    audio.currentTime = 0;
  });

  // Tap-to-Sync: Big Button Click
  tapBtn.addEventListener("click", () => recordTapTimestamp());

  // Tap-to-Sync: Spacebar listener
  window.addEventListener("keydown", (e) => {
    if (activeTab !== "studio") return;
    // Don't trigger if user is typing in an input or textarea
    if (e.target.tagName === "INPUT" || e.target.tagName === "TEXTAREA") return;

    // With a word selected the keys edit that word (Space plays/pauses instead of tapping a verse start)
    if (handleWordKey(e)) return;

    if (e.code === "Space") {
      e.preventDefault();
      recordTapTimestamp();
    }
  });

  // Audio Events
  audio.addEventListener("play", () => {
    startPreviewLoop();
    setIcon(document.getElementById("play-icon"), "pause");
    document.getElementById("play-text").innerText = "השהה";
    tapBtn.classList.add("pulsing");
  });

  audio.addEventListener("pause", () => {
    setIcon(document.getElementById("play-icon"), "play");
    document.getElementById("play-text").innerText = "נגן";
    tapBtn.classList.remove("pulsing");
  });

  audio.addEventListener("timeupdate", () => {
    const cur = audio.currentTime;
    const dur = audio.duration || 0;
    document.getElementById("audio-time-display").innerText = `${formatTime(cur)} / ${formatTime(dur)}`;
    if (dur > 0) {
      scrubber.value = (cur / dur) * 100;
    }
    updateLivePreview(cur);
  });

  audio.addEventListener("loadedmetadata", () => {
    document.getElementById("audio-time-display").innerText = `00:00.0 / ${formatTime(audio.duration)}`;
  });

  scrubber.addEventListener("input", () => {
    if (audio.duration) {
      audio.currentTime = (scrubber.value / 100) * audio.duration;
    }
  });

  document.getElementById("btn-clear-timings").addEventListener("click", () => {
    studioVerses.forEach(v => {
      v.start_time = null;
      v.end_time = null;
      delete v.lines;
    });
    nextUntimedVerseIndex = 0;
    renderVersesList();
    updateLivePreview(audio.currentTime);
    showToast("התזמונים אופסו", "info");
  });

  document.getElementById("btn-save-song").addEventListener("click", () => saveCurrentSong(true));
  document.getElementById("btn-studio-reset").addEventListener("click", () => resetStudio());
  const studioVidBtn = document.getElementById("btn-studio-export-video");
  if (studioVidBtn) {
    studioVidBtn.addEventListener("click", async () => {
      const options = await askVideoOptions();
      if (!options) return;
      const saved = await saveCurrentSong(false);
      if (saved && saved.id) {
        exportSongVideo(saved.id, options);
      }
    });
  }
}

// The custom file pickers show the chosen file's name (or their prompt when there is none)
function syncFilePicker(input) {
  const picker = input.closest(".file-picker");
  if (!picker) return;
  const label = picker.querySelector(".file-picker-name");
  const file = input.files && input.files[0];
  label.innerText = file ? file.name : label.dataset.placeholder;
  picker.classList.toggle("has-file", !!file);
}

// ---------- Automatic verse splitting ----------
// The lyrics box is the source of truth: verses are its blank-line-separated paragraphs. On every
// edit the new verses are lined up with the previous ones, so a verse that was only slightly
// edited, moved, or sits next to an edit keeps its timing. Only genuinely new verses are untimed.
const VERSE_MATCH_THRESHOLD = 0.4;  // min. text similarity (0-1) to count as "the same verse, edited"
const VERSE_SYNC_DELAY_MS = 150;
let verseSyncTimer = null;
// Recently removed timed verses; restored if their text comes back (undo, or cut and paste elsewhere)
let removedTimedVerses = [];

function isVerseTimed(verse) {
  return verse.start_time !== null && verse.start_time !== undefined && verse.start_time >= 0;
}

function firstUntimedVerseIndex() {
  const idx = studioVerses.findIndex(v => !isVerseTimed(v));
  return idx === -1 ? studioVerses.length : idx;
}

function normalizeVerseText(text) {
  return text.split("\n").map(l => l.trim()).filter(Boolean).join("\n");
}

function splitLyricsIntoVerses(raw) {
  return raw.split(/\n\s*\n+/).map(normalizeVerseText).filter(Boolean);
}

function characterBigrams(text) {
  const counts = new Map();
  const flat = text.replace(/\s+/g, " ");
  for (let i = 0; i < flat.length - 1; i++) {
    const gram = flat.slice(i, i + 2);
    counts.set(gram, (counts.get(gram) || 0) + 1);
  }
  return { text, counts, total: Math.max(0, flat.length - 1) };
}

// Dice coefficient over character pairs: 1 = identical, 0 = nothing in common
function textSimilarity(a, b) {
  if (a.text === b.text) return 1;
  if (a.total === 0 || b.total === 0) return 0;
  let overlap = 0;
  a.counts.forEach((n, gram) => { overlap += Math.min(n, b.counts.get(gram) || 0); });
  return (2 * overlap) / (a.total + b.total);
}

// Order-preserving alignment of the old verses to the new verse texts that maximizes total
// similarity. Returns, for each new verse, the index of its old verse (or -1 if it is new).
function alignVerses(oldVerses, newTexts) {
  const a = oldVerses.map(v => characterBigrams(normalizeVerseText(v.text)));
  const b = newTexts.map(characterBigrams);
  const n = a.length, m = b.length;
  const sim = (i, j) => {
    const s = textSimilarity(a[i], b[j]);
    return s >= VERSE_MATCH_THRESHOLD ? s : 0;
  };

  const score = Array.from({ length: n + 1 }, () => new Array(m + 1).fill(0));
  for (let i = 1; i <= n; i++) {
    for (let j = 1; j <= m; j++) {
      const s = sim(i - 1, j - 1);
      score[i][j] = Math.max(score[i - 1][j], score[i][j - 1], s > 0 ? score[i - 1][j - 1] + s : 0);
    }
  }

  const match = new Array(m).fill(-1);
  let i = n, j = m;
  while (i > 0 && j > 0) {
    const s = sim(i - 1, j - 1);
    if (s > 0 && Math.abs(score[i][j] - (score[i - 1][j - 1] + s)) < 1e-9) {
      match[j - 1] = i - 1;
      i--;
      j--;
    } else if (score[i][j] === score[i - 1][j]) {
      i--;
    } else {
      j--;
    }
  }
  return match;
}

function syncVersesFromLyrics() {
  clearTimeout(verseSyncTimer);
  const newTexts = splitLyricsIntoVerses(document.getElementById("song-raw-lyrics").value);
  const oldVerses = studioVerses;
  const oldTexts = oldVerses.map(v => v.text);
  const match = alignVerses(oldVerses, newTexts);
  const oldNext = new Map(oldVerses.map((v, i) => [v, oldVerses[i + 1]]));

  // Timed verses that no longer appear go to the "recently removed" list
  const keptOld = new Set(match.filter(i => i >= 0));
  oldVerses.forEach((v, i) => {
    if (!keptOld.has(i) && isVerseTimed(v)) removedTimedVerses.push(v);
  });
  removedTimedVerses = removedTimedVerses.slice(-100);

  let lastId = oldVerses.reduce((max, v) => Math.max(max, Number(v.id) || 0), 0);
  const verses = newTexts.map((text, j) => {
    if (match[j] >= 0) {
      const verse = oldVerses[match[j]];
      verse.text = text;
      return verse;
    }
    const removedIdx = removedTimedVerses.findIndex(r => normalizeVerseText(r.text) === text);
    if (removedIdx >= 0) {
      const [restored] = removedTimedVerses.splice(removedIdx, 1);
      return { ...restored, id: ++lastId, text };
    }
    return { id: ++lastId, text, start_time: null, end_time: null };
  });

  const unchanged = verses.length === oldVerses.length &&
    verses.every((v, k) => v === oldVerses[k] && v.text === oldTexts[k]);
  if (unchanged) return;

  // A verse whose next verse changed no longer ends where it used to: let it end when the next starts
  verses.forEach((v, k) => {
    if (oldNext.has(v) && oldNext.get(v) !== verses[k + 1]) { v.end_time = null; delete v.lines; }
  });

  studioVerses = verses;
  nextUntimedVerseIndex = firstUntimedVerseIndex();
  document.getElementById("verse-count-badge").innerText = `זוהו ${verses.length} בתים`;
  renderVersesList();
  updateLivePreview(document.getElementById("studio-audio").currentTime);
}

function scheduleVerseSync() {
  clearTimeout(verseSyncTimer);
  verseSyncTimer = setTimeout(syncVersesFromLyrics, VERSE_SYNC_DELAY_MS);
}

// ---------- AI automatic timing (Gemini) ----------
const AI_MODALITY_LABELS = { video: "וידאו", audio: "שמע", text: "טקסט", image: "תמונה" };
let aiTimerInterval = null;

function escapeHtml(text) {
  return String(text).replace(/[&<>"']/g, c => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c]));
}

// AI costs are computed in dollars by the server and shown in shekels. The rate comes from a free
// no-key API at startup; if it is unreachable the fixed fallback rate is used.
const FALLBACK_USD_ILS = 3.1;
let usdToIls = FALLBACK_USD_ILS;
let usdToIlsLive = false;

async function loadUsdRate() {
  try {
    const res = await fetch("https://open.er-api.com/v6/latest/USD");
    const rate = (await res.json()).rates?.ILS;
    if (typeof rate === "number" && rate > 0.5 && rate < 20) {
      usdToIls = rate;
      usdToIlsLive = true;
    }
  } catch (_) { /* keep the fallback rate */ }
}
loadUsdRate();

function formatUsd(amount) {
  const ils = amount * usdToIls;
  return `₪${ils.toFixed(ils < 0.1 ? 4 : 3)}`;
}

function formatIsoDateHe(iso) {
  const [y, m, d] = iso.split("-");
  return `${Number(d)}.${Number(m)}.${y}`;
}

// The shared AI dialog's heading and the "usually takes" line, which differ per operation
const AI_DIALOG_TIMING = { title: "תזמון מילים אוטומטי", usual: "זה לוקח בדרך כלל חצי דקה עד דקה." };
const AI_DIALOG_LYRICS = { title: "חיפוש מילים", usual: "זה לוקח בדרך כלל כמה שניות." };
const AI_DIALOG_BACKGROUND = { title: "יצירת רקע", usual: "זה לוקח בדרך כלל חצי דקה." };
const AI_DIALOG_KARAOKE = { title: "חיפוש גרסת קריוקי", usual: "זה לוקח בדרך כלל כמה שניות." };
const AI_DIALOG_SINGER = { title: "חיפוש הקליפ המקורי", usual: "זה לוקח בדרך כלל כמה שניות." };

function setAiDialogText({ title, usual }) {
  document.getElementById("ai-modal-title").innerText = title;
  document.getElementById("ai-modal-usual").innerText = usual;
}

function showAiProgress(message) {
  document.getElementById("ai-modal-progress-text").innerText = message;
  document.getElementById("ai-modal-progress").hidden = false;
  document.getElementById("ai-modal-result").hidden = true;
  document.getElementById("ai-modal-close").hidden = true;
  const elapsed = document.getElementById("ai-modal-elapsed");
  const started = Date.now();
  elapsed.innerText = "0";
  clearInterval(aiTimerInterval);
  aiTimerInterval = setInterval(() => {
    elapsed.innerText = Math.floor((Date.now() - started) / 1000);
  }, 1000);
  document.getElementById("ai-timing-modal").classList.add("active");
}

function showAiResult(html) {
  clearInterval(aiTimerInterval);
  document.getElementById("ai-modal-progress").hidden = true;
  const result = document.getElementById("ai-modal-result");
  result.innerHTML = html;
  result.hidden = false;
  document.getElementById("ai-modal-close").hidden = false;
}

function renderAiCost(cost) {
  const modalities = Object.entries(cost.input_tokens_by_modality || {})
    .map(([name, n]) => `${AI_MODALITY_LABELS[name] || name} ${n.toLocaleString("en-US")}`)
    .join(" · ");
  const thinking = cost.thinking_tokens ? ` + ${cost.thinking_tokens.toLocaleString("en-US")} חשיבה` : "";
  const promo = cost.price_valid_through
    ? ` מחיר המבצע בתוקף עד ${formatIsoDateHe(cost.price_valid_through)}, ואז התעריף מוכפל.`
    : "";
  // Only requests with Google Search grounding carry a search part
  const search = cost.search_query_count === undefined ? "" : `
      <tr>
        <td>חיפושי Google: ${cost.search_query_count}<br>
            <small>$${cost.search_price_per_1000} לאלף חיפושים. ${cost.search_free_per_month.toLocaleString("en-US")} הראשונים בכל חודש חינם, ולכן לא נכלל בסכום</small></td>
        <td><s class="cost-struck">${formatUsd(cost.search_cost_usd)}</s></td>
      </tr>`;
  return `
    <div class="ai-result-cost">${formatUsd(cost.total_cost_usd)}</div>
    <table class="ai-cost-table">
      <tr>
        <td>קלט: ${cost.input_tokens.toLocaleString("en-US")} טוקנים${modalities ? ` (${modalities})` : ""}<br>
            <small>$${cost.input_price_per_million} למיליון טוקנים</small></td>
        <td>${formatUsd(cost.input_cost_usd)}</td>
      </tr>
      <tr>
        <td>פלט: ${cost.output_tokens.toLocaleString("en-US")} טוקנים${thinking}<br>
            <small>$${cost.output_price_per_million} למיליון טוקנים</small></td>
        <td>${formatUsd(cost.output_cost_usd)}</td>
      </tr>${search}
    </table>
    <p class="ai-note">
      זה המחיר לפי התעריף בתשלום של ${escapeHtml(cost.model)}.${promo}
      הסכומים בשקלים לפי $1 = ₪${usdToIls.toFixed(2)}${usdToIlsLive ? "" : " (שער קבוע, השער העדכני לא זמין)"}; התעריפים ליחידה מוצגים בדולרים.
      אם המפתח שלך בתוכנית החינמית של Google AI Studio, לא תחויב בפועל.
    </p>`;
}

// Shared by every AI timing option: checks, progress dialog, applying the result, showing the cost.
// sendRequest(verseTexts) must return the fetch Response of the option's API call.
async function runAiTiming(progressMessage, sendRequest) {
  syncVersesFromLyrics();  // apply any edit still waiting for the delay
  if (studioVerses.length === 0) {
    showToast("נא להוסיף מילים לפני התזמון האוטומטי", "error");
    return;
  }
  if (studioVerses.some(isVerseTimed) && !confirm("התזמונים הקיימים יוחלפו בתזמון האוטומטי. להמשיך?")) {
    return;
  }

  const sentTexts = studioVerses.map(v => v.text);
  setAiDialogText(AI_DIALOG_TIMING);
  showAiProgress(progressMessage);
  try {
    const res = await sendRequest(sentTexts);
    const data = await res.json().catch(() => ({}));
    if (!res.ok) throw new Error(data.detail || "התזמון האוטומטי נכשל");

    if (data.transcript) studioTranscript = data.transcript;
    // Passages sung again that the lyrics leave out come back as extra verses (copies of the verse that repeats): the
    // lyrics get them, then every verse gets its times by position
    const notes = [...data.warnings];
    const verseTexts = data.verses || sentTexts;
    const unchanged = studioVerses.length === sentTexts.length && studioVerses.every((v, i) => v.text === sentTexts[i]);
    if (verseTexts.length !== sentTexts.length && unchanged) {
      document.getElementById("song-raw-lyrics").value = verseTexts.join("\n\n");
      syncVersesFromLyrics();
    }
    const edited = studioVerses.length !== verseTexts.length || studioVerses.some((v, i) => v.text !== verseTexts[i]);
    let timed = 0;
    if (!edited) {
      data.timings.forEach((timing, i) => {
        const verse = studioVerses[i];
        verse.start_time = timing.start_time;
        verse.end_time = timing.end_time;
        delete verse.lines;
        if (data.lines && data.lines[i]) verse.lines = data.lines[i];
        if (timing.start_time !== null) timed++;
      });
    } else {
      notes.push("המילים שונו בזמן התזמון, ולכן התוצאה לא הוחלה");
    }
    nextUntimedVerseIndex = firstUntimedVerseIndex();
    renderVersesList();
    updateLivePreview(document.getElementById("studio-audio").currentTime);
    const added = verseTexts.length - sentTexts.length;

    showAiResult(`
      <p class="result-status success">${icon("check-circle")} תוזמנו ${timed} מתוך ${verseTexts.length} בתים${added > 0 && !edited ? ` (נוספו ${added} בתים חוזרים)` : ""}</p>
      ${notes.length ? `<div class="ai-warnings">${notes.map(n => `<div>${icon("alert")}<span>${escapeHtml(n)}</span></div>`).join("")}</div>` : ""}
      <p class="ai-note">התזמון מבוסס על תמלול של גרסת הזמר. כל מילה מודגשת ${WORD_LEAD_SECONDS} שניות לפני שהזמר שר אותה. מומלץ להאזין ולכוון בתים עם ‎-0.5s / +0.5s‎ לפי הצורך. כדי לכוון מילה אחת, פתח את הבית בכפתור "מילים".</p>
      ${data.cost ? renderAiCost(data.cost) : renderTranscriptionUsage(data.usage)}
    `);
  } catch (err) {
    showAiResult(`<p class="result-status error">${icon("x-circle")} ${escapeHtml(err.message)}</p>`);
  }
}

// ---------- The song's audio: karaoke + singer versions, or a singer version alone ----------
// Words are timed from the version with the singer (a transcript says when every word is sung). The karaoke version is
// either its own recording, which the server lines up with the singer version by their music, or is made from the
// singer version by removing the voice, so both share one timeline and nothing needs lining up.
const WORD_LEAD_SECONDS = 0.2;  // words light up this long before the singer starts them (LEAD_SECONDS in word_timing.rs)

function studioHasKaraoke() {
  return !!selectedAudioFile || !!(currentEditingSong && currentEditingSong.has_audio);
}

function studioHasSinger() {
  return !!selectedSingerFile || !!(currentEditingSong && currentEditingSong.has_singer);
}

// A saved song whose karaoke audio was made from its singer version (older songs did not keep the singer version itself)
function savedKaraokeFromSinger() {
  return !!(currentEditingSong && currentEditingSong.has_audio && currentEditingSong.karaoke_from_singer && !selectedAudioFile);
}

function setSourceStatus(el, text, kind) {
  el.textContent = text;
  el.className = `source-status ${kind || ""}`.trim();
}

// Brings everything the audio choices control in line with the current state
function updateAudioUi() {
  const singerOnly = audioMode === "singer_only";
  for (const r of document.querySelectorAll('input[name="audio-mode"]')) r.checked = r.value === audioMode;
  document.getElementById("source-karaoke").hidden = singerOnly;
  document.getElementById("derive-box").hidden = !singerOnly;
  document.getElementById("singer-subtitle").textContent = singerOnly
    ? "(ממנה ייווצר הקריוקי, והיא משמשת גם לתזמון המילים)"
    : "(משמשת לתזמון המילים)";

  const saved = currentEditingSong || {};
  const convertedBefore = savedKaraokeFromSinger();
  setSourceStatus(document.getElementById("karaoke-status"),
    selectedAudioFile ? (karaokeDerived ? "נוצר מגרסת הזמר" : selectedAudioFile.name) : convertedBefore ? "נוצר מגרסת הזמר ונשמר בספרייה" : saved.has_audio ? "שמור בספרייה" : "טרם נבחרה",
    studioHasKaraoke() ? "ok" : "missing");
  setSourceStatus(document.getElementById("singer-status"),
    selectedSingerFile ? selectedSingerFile.name : saved.has_singer ? "שמור בספרייה" : convertedBefore ? "לא נשמרה (שיר ישן), הקריוקי כבר נוצר ממנה" : "טרם נבחרה",
    studioHasSinger() || convertedBefore ? "ok" : "missing");

  // Singer-only: the button that makes the karaoke version, and what it says about the current one
  const button = document.getElementById("btn-derive-karaoke");
  const status = document.getElementById("derive-status");
  if (!deriveBusy) {
    button.disabled = !studioHasSinger();
    button.innerHTML = `${icon("scissors")}<span>${studioHasKaraoke() ? "הסר שירה מחדש" : "הסר שירה"}</span>`;
    status.className = "derive-status";
    if (karaokeStale) { status.textContent = "גרסת הקריוקי נוצרה מהקלטה קודמת. הסר שירה מחדש כדי שתתאים להקלטה החדשה."; status.className = "derive-status warn"; }
    else if (!studioHasSinger() && convertedBefore) status.textContent = "גרסת הקריוקי כבר נוצרה מגרסת הזמר ושמורה בספרייה (גרסת הזמר עצמה לא נשמרה, כי השיר נשמר בגרסה ישנה). כדי לתזמן את המילים מחדש או ליצור קריוקי חדש, בחר שוב את גרסת הזמר.";
    else if (!studioHasSinger()) status.textContent = "בחר קודם גרסה עם זמר.";
    else if (studioHasKaraoke() && karaokeDerived) { status.textContent = "גרסת הקריוקי מוכנה. אפשר להשמיע אותה בנגן שבצד."; status.className = "derive-status ok"; }
    else if (studioHasKaraoke()) status.textContent = "יש כבר גרסת קריוקי שנבחרה בנפרד. יצירה מחדש תחליף אותה.";
    else status.textContent = "";
  }
  updateTimingHint();
}

// The line under the automatic-timing button: what it still needs, or that it is ready
function updateTimingHint() {
  const hint = document.getElementById("ai-timing-hint");
  let text, kind;
  if (!document.getElementById("song-raw-lyrics").value.trim()) { text = "הוסף מילים כדי לתזמן"; kind = "missing"; }
  else if (!studioHasSinger() && savedKaraokeFromSinger()) { text = "לתזמון בחר שוב את גרסת הזמר (היא לא נשמרה עם השיר הישן)"; kind = "missing"; }
  else if (!studioHasSinger()) { text = "חסרה גרסה עם זמר"; kind = "missing"; }
  else if (audioMode === "two_versions" && !studioHasKaraoke()) { text = "חסרה גרסת קריוקי"; kind = "missing"; }
  else {
    text = audioMode === "singer_only" ? "מוכן: תמלול גרסת הזמר ותזמון כל מילה" : "מוכן: תמלול גרסת הזמר, התאמה לגרסת הקריוקי ותזמון כל מילה";
    kind = "ready";
  }
  hint.textContent = text;
  hint.className = `ai-timing-hint ${kind}`;
}

function setKaraoke(file, url, derived = false) {
  selectedAudioFile = file;
  studioYoutubeUrl = url;
  karaokeDerived = derived;
  karaokeStale = false;
  const audio = document.getElementById("studio-audio");
  audio.src = URL.createObjectURL(file);
  audio.load();
  updateAudioUi();
}

function setSinger(file, url) {
  selectedSingerFile = file;
  studioSingerUrl = url;
  // A karaoke version made in this session came from the recording this replaces. One loaded from the library was made
  // from a recording that is not kept, so choosing the singer version again is taken to be that same recording.
  if (karaokeDerived && selectedAudioFile) karaokeStale = true;
  updateAudioUi();
}

// Downloads the audio of a YouTube (or other video) link as MP3: { file, title, artist }
async function downloadAudioFromUrl(url, button) {
  const label = button.innerHTML;
  button.disabled = true;
  button.innerHTML = `<span class="ai-spinner-inline"></span><span>מוריד…</span>`;
  try {
    const res = await fetch("/api/audio/from-url", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ url })
    });
    if (!res.ok) {
      const err = await res.json().catch(() => ({}));
      throw new Error(err.detail || "ההורדה נכשלה");
    }
    const title = decodeURIComponent(res.headers.get("X-Audio-Title") || "");
    const artist = decodeURIComponent(res.headers.get("X-Audio-Artist") || "");
    const blob = await res.blob();
    return { file: new File([blob], `${title || "audio"}.mp3`, { type: "audio/mpeg" }), title, artist };
  } finally {
    button.disabled = false;
    button.innerHTML = label;
  }
}

// Fill in the details only if the user hasn't typed their own
function fillDetailsIfEmpty(title, artist) {
  const titleInput = document.getElementById("song-title");
  const artistInput = document.getElementById("song-artist");
  if (title && !titleInput.value.trim()) titleInput.value = title;
  if (artist && !artistInput.value.trim()) artistInput.value = artist;
  updateAiLyricsButton();  // setting a value from code fires no input event
}

function showSourceTab(boxId, pane) {
  const box = document.getElementById(boxId);
  box.querySelectorAll(".source-tab").forEach(t => t.classList.toggle("active", t.dataset.pane === pane));
  box.querySelectorAll(".source-pane").forEach(p => { p.hidden = p.dataset.pane !== pane; });
}

function wireLinkDownload(inputId, buttonId, onDownloaded) {
  const input = document.getElementById(inputId);
  const button = document.getElementById(buttonId);
  const run = async () => {
    const url = input.value.trim();
    if (!url) {
      showToast("נא להדביק קישור", "error");
      return;
    }
    try {
      const { file, title, artist } = await downloadAudioFromUrl(url, button);
      onDownloaded(file, url);
      fillDetailsIfEmpty(title, artist);
      showToast(`השמע הורד והומר בהצלחה${title ? `: ${title}` : ""}`, "success");
    } catch (err) {
      showToast(err.message, "error");
    }
  };
  button.addEventListener("click", run);
  input.addEventListener("keydown", (e) => {
    if (e.key === "Enter") {
      e.preventDefault();
      run();
    }
  });
}

function setupAudioSources() {
  for (const radio of document.querySelectorAll('input[name="audio-mode"]')) {
    radio.addEventListener("change", () => {
      audioMode = radio.value;
      updateAudioUi();
    });
  }
  for (const box of document.querySelectorAll(".source-box")) {
    box.querySelectorAll(".source-tab").forEach(tab => tab.addEventListener("click", () => showSourceTab(box.id, tab.dataset.pane)));
  }
  document.getElementById("karaoke-file").addEventListener("change", (e) => {
    const file = e.target.files[0];
    if (file) {
      setKaraoke(file, null);
      showToast(`גרסת הקריוקי נטענה: ${file.name}`, "info");
    }
  });
  document.getElementById("singer-file").addEventListener("change", (e) => {
    const file = e.target.files[0];
    if (file) {
      setSinger(file, null);
      showToast(`גרסת הזמר נטענה: ${file.name}`, "info");
    }
  });
  wireLinkDownload("karaoke-url", "btn-karaoke-url", (file, url) => setKaraoke(file, url));
  wireLinkDownload("singer-url", "btn-singer-url", (file, url) => setSinger(file, url));
  document.getElementById("btn-derive-karaoke").addEventListener("click", deriveKaraoke);
}

// The recording with the singer: the one in memory, else the one saved with the song
async function singerBlob() {
  if (selectedSingerFile) return selectedSingerFile;
  if (currentEditingSong && currentEditingSong.has_singer) {
    const res = await fetch(`/api/songs/${encodeURIComponent(currentEditingSong.id)}/singer`);
    if (res.ok) return await res.blob();
  }
  return null;
}


// Removes the singer's voice from the singer version, in a background job the page follows
async function deriveKaraoke() {
  if (deriveBusy) return;
  if (!studioHasSinger()) {
    showToast("חסרה גרסה עם זמר", "error");
    return;
  }
  if (studioHasKaraoke() && !karaokeDerived && !confirm("גרסת הקריוקי הקיימת תוחלף בגרסה שתיווצר מגרסת הזמר. להמשיך?")) return;

  const button = document.getElementById("btn-derive-karaoke");
  const bar = document.getElementById("derive-progress-bar");
  const status = document.getElementById("derive-status");
  deriveBusy = true;
  button.disabled = true;
  document.getElementById("derive-progress").hidden = false;
  status.className = "derive-status";
  status.textContent = "מתחיל...";
  bar.className = "progress-bar indeterminate";
  try {
    const singer = await singerBlob();
    if (!singer) throw new Error("לא ניתן לקרוא את גרסת הזמר");
    const form = new FormData();
    form.append("audio", singer, singer.name || "singer.mp3");
    const start = await fetch("/api/audio/remove-vocals", { method: "POST", body: form });
    const started = await start.json().catch(() => ({}));
    if (!start.ok) throw new Error(started.detail || "הסרת השירה נכשלה");

    for (;;) {
      await new Promise(resolve => setTimeout(resolve, 1000));
      const res = await fetch(`/api/jobs/${started.job_id}`);
      if (!res.ok) throw new Error("המשימה אבדה (ייתכן שהשרת הופעל מחדש). נסה שוב.");
      const job = await res.json();
      if (job.state === "failed") throw new Error(job.error || "הסרת השירה נכשלה");
      const percent = job.progress === null ? "" : ` ${Math.round(job.progress * 100)}%`;
      status.textContent = `${job.stage}${percent} · ${job.elapsed_seconds} שניות`;
      if (job.progress === null) {
        bar.className = "progress-bar indeterminate";
      } else {
        bar.className = "progress-bar";
        bar.style.width = `${Math.round(job.progress * 100)}%`;
      }
      if (job.state === "done") break;
    }
    const result = await fetch(`/api/jobs/${started.job_id}/result`);
    if (!result.ok) throw new Error("לא ניתן להוריד את גרסת הקריוקי שנוצרה");
    const title = document.getElementById("song-title").value.trim();
    setKaraoke(new File([await result.blob()], `${title || "karaoke"}.mp3`, { type: "audio/mpeg" }), null, true);
    showToast("גרסת הקריוקי נוצרה. אפשר להשמיע אותה בנגן", "success");
  } catch (err) {
    status.textContent = err.message;
    status.className = "derive-status error";
    showToast(err.message, "error");
  } finally {
    deriveBusy = false;
    document.getElementById("derive-progress").hidden = true;
    const failed = status.classList.contains("error");
    const message = status.textContent;
    updateAudioUi();
    if (failed) {
      status.textContent = message;
      status.className = "derive-status error";
    }
  }
}

// ---------- Automatic timing of the words ----------
function renderTranscriptionUsage(usage) {
  if (!usage) return "";
  const minutes = (usage.audio_seconds / 60).toFixed(1);
  return `
    <div class="ai-result-cost">${formatUsd(usage.cost_usd)}</div>
    <table class="ai-cost-table">
      <tr>
        <td>תמלול: ${minutes} דקות שמע (ElevenLabs Scribe v2)<br>
            <small>$${usage.price_per_hour} לשעת שמע</small></td>
        <td>${formatUsd(usage.cost_usd)}</td>
      </tr>
    </table>
    <p class="ai-note">
      זה המחיר לפי התעריף בתשלום.
      הסכום בשקלים לפי $1 = ₪${usdToIls.toFixed(2)}${usdToIlsLive ? "" : " (שער קבוע, השער העדכני לא זמין)"}; התעריף ליחידה מוצג בדולרים.
      בתוכנית החינמית של ElevenLabs הדקות נספרות מול המכסה בלבד.
    </p>`;
}

function setupAutoTiming() {
  document.getElementById("btn-ai-timing").addEventListener("click", autoTimeWords);
  document.getElementById("song-raw-lyrics").addEventListener("input", updateTimingHint);
  // The dialog shared by every AI feature
  document.getElementById("ai-modal-close").addEventListener("click", () => document.getElementById("ai-timing-modal").classList.remove("active"));
  updateAudioUi();
}

function autoTimeWords() {
  syncVersesFromLyrics();  // apply any edit still waiting for the delay
  if (studioVerses.length === 0) {
    showToast("נא להוסיף מילים לפני התזמון האוטומטי", "error");
    return;
  }
  if (!studioHasSinger()) {
    showToast("חסרה גרסה עם זמר. הוסף אותה בחלק של השמע.", "error");
    return;
  }
  if (audioMode === "two_versions" && !studioHasKaraoke()) {
    showToast("חסרה גרסת קריוקי. הוסף אותה, או עבור ל\"גרסת זמר בלבד\".", "error");
    return;
  }
  return runAiTiming("מתמלל את גרסת הזמר ומתזמן כל מילה...", (verseTexts) => {
    const form = new FormData();
    form.append("verses", JSON.stringify(verseTexts));
    appendTimingAudio(form);
    return fetch("/api/ai/time-words", { method: "POST", body: form });
  });
}

// The recordings the server times from: the singer version, and the karaoke version it is lined up with
function appendTimingAudio(form) {
  if (selectedSingerFile) form.append("singer_audio", selectedSingerFile, selectedSingerFile.name || "singer.mp3");
  // Made from the singer version (or about to be): one timeline. Otherwise the server lines the two up.
  if (audioMode === "singer_only" && (karaokeDerived || !studioHasKaraoke())) {
    form.append("karaoke_from_singer", "1");
  } else if (selectedAudioFile) {
    form.append("karaoke_audio", selectedAudioFile, selectedAudioFile.name || "karaoke.mp3");
  }
  if (currentEditingSong && currentEditingSong.id) form.append("song_id", currentEditingSong.id);  // the saved recordings
}

// Time one verse's words again. Only the piece of the recording around the verse is transcribed (the verse's own
// time, or the gap between its timed neighbours when it has none), so it is quick and costs a few seconds of audio.
const RETIME_PADDING_SECONDS = 1.5;
let retimeBusy = false;
async function retimeVerseWithAi(verse) {
  if (retimeBusy) return;
  syncVersesFromLyrics();  // apply any edit still waiting for the delay
  if (!studioVerses.includes(verse)) return;
  if (!studioHasSinger()) {
    showToast("חסרה גרסה עם זמר. הוסף אותה בחלק של השמע.", "error");
    return;
  }
  if (audioMode === "two_versions" && !studioHasKaraoke()) {
    showToast("חסרה גרסת קריוקי. הוסף אותה, או עבור ל\"גרסת זמר בלבד\".", "error");
    return;
  }
  const idx = studioVerses.indexOf(verse);
  const audio = document.getElementById("studio-audio");
  const prev = studioVerses.slice(0, idx).reverse().find(isVerseTimed);
  const next = studioVerses.slice(idx + 1).find(isVerseTimed);
  let from, to;
  if (isVerseTimed(verse)) {
    from = verse.start_time - RETIME_PADDING_SECONDS;
    to = (typeof verse.end_time === "number" ? verse.end_time : verse.start_time + 10) + RETIME_PADDING_SECONDS;
  } else {
    from = prev ? (typeof prev.end_time === "number" ? prev.end_time : prev.start_time) : 0;
    to = next ? next.start_time + RETIME_PADDING_SECONDS : (Number.isFinite(audio.duration) ? audio.duration : NaN);
  }
  const windowed = Number.isFinite(from) && Number.isFinite(to) && to > from;
  const sentText = verse.text;

  retimeBusy = true;
  setAiDialogText(AI_DIALOG_TIMING);
  showAiProgress(`מתמלל ומתזמן מחדש את בית ${idx + 1}...`);
  try {
    const form = new FormData();
    // Without a usable window the whole song is timed and this verse's share is taken
    form.append("verses", JSON.stringify(windowed ? [sentText] : studioVerses.map(v => v.text)));
    if (windowed) {
      form.append("window_start", String(Math.max(0, from)));
      form.append("window_end", String(to));
    }
    appendTimingAudio(form);
    const res = await fetch("/api/ai/time-words", { method: "POST", body: form });
    const data = await res.json().catch(() => ({}));
    if (!res.ok) throw new Error(data.detail || "התזמון האוטומטי נכשל");

    // Repeats the lyrics leave out come back as extra verses; this verse is further down by the ones inserted before it
    let at = windowed ? 0 : idx;
    if (!windowed) for (const ins of data.inserted || []) if (ins.index <= at) at++;
    const timing = data.timings[at];
    const notes = [...data.warnings];
    const current = studioVerses.indexOf(verse);
    if (current < 0 || verse.text !== sentText) {
      notes.push("הבית שונה בזמן התזמון, ולכן התוצאה לא הוחלה");
    } else if (!timing || timing.start_time === null) {
      notes.push(`לא נמצאו מילים של בית ${idx + 1} בהקלטת הזמר, ולכן התזמון שלו לא שונה`);
    } else {
      // The verse stays between its neighbours
      const before = studioVerses.slice(0, current).reverse().find(isVerseTimed);
      const after = studioVerses.slice(current + 1).find(isVerseTimed);
      verse.start_time = before ? Math.max(timing.start_time, round2(before.start_time + 0.1)) : timing.start_time;
      verse.end_time = timing.end_time;
      if (after) verse.end_time = round2(Math.max(verse.start_time + 0.1, Math.min(verse.end_time, after.start_time - 0.1)));
      delete verse.lines;
      if (data.lines && data.lines[at]) verse.lines = data.lines[at];
      if (verseHasWords(verse)) {
        // Words keep to the verse's new bounds, and the verse before it ends earlier than this one starts
        const all = verseWords(verse);
        all.forEach(({ word }) => { word.start_time = round2(Math.max(word.start_time, verse.start_time)); });
        refreshWordTimes(verse);
      }
      if (before && typeof before.end_time === "number" && before.end_time > verse.start_time - 0.05) {
        before.end_time = round2(Math.max(before.start_time + 0.1, verse.start_time - 0.1));
        if (verseHasWords(before)) refreshWordTimes(before);
      }
      if (selectedWord && selectedWord.verseId === verse.id) selectedWord = null;
      nextUntimedVerseIndex = firstUntimedVerseIndex();
      renderVersesList();
      updateLivePreview(audio.currentTime);
      notes.push(`בית ${idx + 1} תוזמן מחדש (${formatTime(verse.start_time)}). אפשר להאזין ולכוון מילים בכפתור "מילים".`);
    }
    showAiResult(`
      ${notes.length ? `<div class="ai-warnings">${notes.map(n => `<div>${icon("alert")}<span>${escapeHtml(n)}</span></div>`).join("")}</div>` : ""}
      ${renderTranscriptionUsage(data.usage)}
    `);
  } catch (err) {
    showAiResult(`<p class="result-status error">${icon("x-circle")} ${escapeHtml(err.message)}</p>`);
  } finally {
    retimeBusy = false;
  }
}

// ---------- AI lyrics search (Gemini + Google Search) ----------
function updateAiLyricsButton() {
  const ready = !!(document.getElementById("song-title").value.trim() && document.getElementById("song-artist").value.trim());
  document.getElementById("btn-ai-lyrics").disabled = !ready;
  document.getElementById("ai-lyrics-hint").hidden = ready;
  document.getElementById("btn-ai-karaoke").disabled = !ready;
  document.getElementById("ai-karaoke-hint").hidden = ready;
  document.getElementById("btn-ai-singer").disabled = !ready;
  document.getElementById("ai-singer-hint").hidden = ready;
}

function setupAiLyrics() {
  for (const id of ["song-title", "song-artist"]) {
    document.getElementById(id).addEventListener("input", updateAiLyricsButton);
  }
  document.getElementById("btn-ai-lyrics").addEventListener("click", findLyricsWithAi);
  for (const target of ["karaoke", "singer"]) {
    document.getElementById(`btn-ai-${target}`).addEventListener("click", () => findVersion(target));
    document.getElementById(`${target}-request`).addEventListener("keydown", (e) => {
      if (e.key === "Enter") {
        e.preventDefault();
        if (!document.getElementById(`btn-ai-${target}`).disabled) findVersion(target);
      }
    });
  }
  // Choosing a found video puts its link in the link box of the version it was searched for, and downloads it
  document.getElementById("ai-modal-result").addEventListener("click", (e) => {
    const btn = e.target.closest("[data-source-url]");
    if (!btn) return;
    const target = btn.dataset.sourceTarget;
    if (target === "import") {
      document.getElementById("ai-timing-modal").classList.remove("active");
      document.getElementById("import-url").value = btn.dataset.sourceUrl;
      showSourceTab("source-import", "link");
      importVideo({ url: btn.dataset.sourceUrl });
      return;
    }
    document.getElementById(`${target}-url`).value = btn.dataset.sourceUrl;
    document.getElementById("ai-timing-modal").classList.remove("active");
    showSourceTab(`source-${target}`, "link");
    document.getElementById(`btn-${target}-url`).click();
  });
  updateAiLyricsButton();
}

// ---------- Song theme: the background of the song's slides and video ----------
// A color of the song as it will be exported (the default shows while the song has none of its own)
function effectiveColor(key) {
  if (key === "glow_color" || key === "light_color") return studioColors[key] || effectiveColor("title_color");
  return studioColors[key] || DEFAULT_PERF_COLORS[key];
}
function colorLuminance(hex) {
  const c = (i) => parseInt(hex.slice(i, i + 2), 16) / 255;
  return 0.2126 * c(1) + 0.7152 * c(3) + 0.0722 * c(5);
}
// Spotlight's stage: 45% for light text, 150% for dark text (as the exports do), unless the song says otherwise
function effectiveBrightness() {
  if (studioBrightness !== null) return studioBrightness;
  return colorLuminance(effectiveColor("text_color")) >= 0.5 ? 45 : 150;
}
// The stage color the exports will draw: the background color toward black below 100%, toward white above
function stageColor() {
  return spotlightStageColor(effectiveColor("bg_color"), effectiveBrightness());
}
function spotlightStageColor(hex, b) {
  const [target, t] = b <= 100 ? [0, 1 - b / 100] : [255, (b - 100) / 100];
  const ch = (i) => Math.round(parseInt(hex.slice(i, i + 2), 16) * (1 - t) + target * t);
  return `rgb(${ch(1)}, ${ch(3)}, ${ch(5)})`;
}
function effectiveTextColor() {
  return effectiveColor("text_color");
}

function updateSongThemeUi() {
  for (const [key, inputId] of Object.entries(SONG_COLOR_INPUTS)) {
    document.getElementById(inputId).value = effectiveColor(key);
  }
  // Only the colors that matter for the chosen theme are shown
  for (const field of document.querySelectorAll("#color-settings .color-field")) {
    field.hidden = !field.dataset.themes.split(" ").includes(studioTheme);
  }
  document.getElementById("song-stage-brightness").value = effectiveBrightness();
  document.getElementById("song-stage-brightness-value").value = `${effectiveBrightness()}%`;
  document.getElementById("btn-reset-colors").hidden = !(Object.values(studioColors).some(Boolean) || studioBrightness !== null);
  document.getElementById("color-settings-hint").innerText = THEME_COLOR_HINTS[studioTheme];
  document.getElementById("song-bg-color-label").innerText = studioTheme === "spotlight" ? "צבע הבמה" : "צבע רקע";
  const warning = document.getElementById("ai-background-warning");
  const stale = !!(studioBackground && studioBackground.textColor && studioBackground.textColor.toLowerCase() !== effectiveTextColor().toLowerCase());
  warning.hidden = !stale;
  if (stale) warning.innerHTML = `${icon("alert")}<span>הרקע נוצר עבור טקסט בצבע <bdi dir="ltr">${escapeHtml(studioBackground.textColor)}</bdi>. מומלץ ליצור רקע חדש לצבע שנבחר.</span>`;
  for (const radio of document.querySelectorAll('input[name="song-theme"]')) {
    radio.checked = radio.value === studioTheme;
  }
  document.getElementById("ai-background-box").hidden = studioTheme !== "ai";

  const preview = document.getElementById("ai-background-preview");
  preview.hidden = !studioBackground;
  if (studioBackground) preview.src = studioBackground.url;
  document.getElementById("btn-ai-background-text").innerText = studioBackground ? "צור רקע חדש" : "צור רקע";

  const ready = !!(document.getElementById("song-title").value.trim() && document.getElementById("song-raw-lyrics").value.trim());
  document.getElementById("btn-ai-background").disabled = !ready;
  document.getElementById("ai-background-hint").hidden = ready;

  // The live preview shows the chosen look
  const box = document.getElementById("stage-preview-box");
  box.classList.remove("theme-aurora", "theme-spotlight", "theme-ai");
  box.style.backgroundImage = "";
  box.style.background = studioTheme === "blank" ? effectiveColor("bg_color") : "";
  box.style.setProperty("--prev-bg", effectiveColor("bg_color"));
  box.style.setProperty("--prev-glow", effectiveColor("glow_color"));
  box.style.setProperty("--prev-light", effectiveColor("light_color"));
  box.style.setProperty("--prev-stage", stageColor());
  document.getElementById("stage-preview-title").style.color = effectiveColor("title_color");
  document.getElementById("stage-preview-text").style.color = effectiveColor("text_color");
  if (studioTheme === "aurora" || studioTheme === "spotlight") {
    box.classList.add(`theme-${studioTheme}`);
  } else if (studioTheme === "ai" && studioBackground) {
    box.classList.add("theme-ai");
    box.style.backgroundImage = `url("${studioBackground.url}")`;
  }
}

function setupSongTheme() {
  for (const radio of document.querySelectorAll('input[name="song-theme"]')) {
    radio.addEventListener("change", () => {
      studioTheme = radio.value;
      updateSongThemeUi();
    });
  }
  for (const id of ["song-title", "song-raw-lyrics"]) {
    document.getElementById(id).addEventListener("input", updateSongThemeUi);
  }
  for (const [key, inputId] of Object.entries(SONG_COLOR_INPUTS)) {
    document.getElementById(inputId).addEventListener("input", (e) => {
      studioColors[key] = e.target.value;
      updateSongThemeUi();
    });
  }
  document.getElementById("song-stage-brightness").addEventListener("input", (e) => {
    studioBrightness = Number(e.target.value);
    updateSongThemeUi();
  });
  document.getElementById("btn-reset-colors").addEventListener("click", () => {
    studioColors = noColors();
    studioBrightness = null;
    updateSongThemeUi();
  });
  document.getElementById("btn-ai-background").addEventListener("click", generateBackgroundWithAi);
  document.getElementById("theme-prompt").addEventListener("keydown", (e) => {
    if (e.key === "Enter") {
      e.preventDefault();
      if (!document.getElementById("btn-ai-background").disabled) generateBackgroundWithAi();
    }
  });
  updateSongThemeUi();
}

async function generateBackgroundWithAi() {
  const title = document.getElementById("song-title").value.trim();
  const artist = document.getElementById("song-artist").value.trim();
  const lyrics = document.getElementById("song-raw-lyrics").value.trim();
  if (!title || !lyrics) return;

  setAiDialogText(AI_DIALOG_BACKGROUND);
  showAiProgress(`יוצר רקע לשיר "${title}"...`);
  try {
    const res = await fetch("/api/ai/generate-background", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({
        title, artist, lyrics,
        prompt: document.getElementById("theme-prompt").value.trim(),
        text_color: effectiveTextColor()
      })
    });
    const data = await res.json().catch(() => ({}));
    if (!res.ok) throw new Error(data.detail || "יצירת הרקע נכשלה");

    studioBackground = { url: `data:image/png;base64,${data.png_base64}`, base64: data.png_base64, textColor: effectiveTextColor() };
    updateSongThemeUi();
    showAiResult(`
      <p class="result-status success">${icon("check-circle")} הרקע נוצר</p>
      <img src="${studioBackground.url}" alt="" class="ai-result-image">
      <p class="ai-note">הרקע יישמר עם השיר כשתלחץ "שמור בספרייה". לא אהבת? אפשר ליצור שוב.</p>
      ${renderAiCost(data.cost)}
    `);
  } catch (err) {
    showAiResult(`<p class="result-status error">${icon("x-circle")} ${escapeHtml(err.message)}</p>`);
  }
}

function formatVideoLength(seconds) {
  return `${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, "0")}`;
}

// `target` is what the download button feeds: the audio box "karaoke" or "singer", or "import" (a whole video, in the import dialog)
function renderKaraokeChoice(video, primary, target) {
  const label = target === "import" ? "ייבא" : "הורד";
  const details = [video.channel, video.duration ? formatVideoLength(video.duration) : "", video.views ? `${video.views.toLocaleString("en-US")} צפיות` : ""]
    .filter(Boolean).map(escapeHtml).join(" · ");
  return `
    <div class="karaoke-choice">
      <div>
        <a href="${escapeHtml(video.url)}" target="_blank" rel="noopener" dir="auto">${escapeHtml(video.title)}</a>
        <small dir="auto">${details}</small>
      </div>
      <button type="button" class="btn btn-sm ${primary ? "btn-primary" : "btn-secondary"}" data-source-url="${escapeHtml(video.url)}" data-source-target="${target}">${icon("download")}<span>${label}</span></button>
    </div>`;
}

// Searches YouTube (no AI, by name and views) for the karaoke version ("karaoke") or the original recording with the singer ("singer")
async function findVersion(target) {
  const importing = target === "import";
  const title = document.getElementById(importing ? "import-title" : "song-title").value.trim();
  const artist = document.getElementById(importing ? "import-artist" : "song-artist").value.trim();
  if (!title || !artist) return;
  const singer = target === "singer";
  const request = document.getElementById(importing ? "import-request" : singer ? "singer-request" : "karaoke-request").value.trim();

  setAiDialogText(singer ? AI_DIALOG_SINGER : AI_DIALOG_KARAOKE);
  showAiProgress(`מחפש ביוטיוב ${singer ? "את הקליפ של הזמר המקורי" : "גרסת קריוקי"} של "${title}" של ${artist}...`);
  try {
    const res = await fetch(singer ? "/api/ai/find-singer" : "/api/ai/find-karaoke", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ title, artist, request })
    });
    const data = await res.json().catch(() => ({}));
    if (!res.ok) throw new Error(data.detail || "החיפוש נכשל");

    const others = data.alternatives.length
      ? `<p class="ai-note">גרסאות נוספות שמתאימות:</p>${data.alternatives.map(v => renderKaraokeChoice(v, false, target)).join("")}`
      : "";
    showAiResult(`
      <p class="result-status success">${icon("check-circle")} ${singer ? "נמצא הקליפ של הזמר המקורי" : "נמצאה גרסת קריוקי"}</p>
      ${renderKaraokeChoice(data.video, true, target)}
      ${data.reason ? `<p class="ai-note">${escapeHtml(data.reason)}</p>` : ""}
      ${others}
      <p class="ai-note">נבדקו ${data.candidate_count} תוצאות חיפוש ביוטיוב. החיפוש חינם.</p>
    `);
  } catch (err) {
    showAiResult(`<p class="result-status error">${icon("x-circle")} ${escapeHtml(err.message)}</p>`);
  }
}

async function findLyricsWithAi() {
  const title = document.getElementById("song-title").value.trim();
  const artist = document.getElementById("song-artist").value.trim();
  if (!title || !artist) return;
  const box = document.getElementById("song-raw-lyrics");
  if (box.value.trim() && !confirm("המילים הקיימות יוחלפו במילים שנמצאו. להמשיך?")) return;

  setAiDialogText(AI_DIALOG_LYRICS);
  showAiProgress(`מחפש ב-Google את המילים של "${title}" של ${artist}...`);
  try {
    const res = await fetch("/api/ai/find-lyrics", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ title, artist })
    });
    const data = await res.json().catch(() => ({}));
    if (!res.ok) throw new Error(data.detail || "חיפוש המילים נכשל");

    box.value = data.lyrics;
    syncVersesFromLyrics();
    updateSongThemeUi();
    showAiResult(`
      <p class="result-status success">${icon("check-circle")} נמצאו מילים (${studioVerses.length} בתים)</p>
      ${data.source_url ? `<p class="ai-note">מקור: <span dir="ltr">${escapeHtml(new URL(data.source_url).hostname.replace(/^www\./, ""))}</span></p>` : ""}
      <p class="ai-note">Gemini מצא את הדף בחיפוש בגוגל והעתיק ממנו את המילים. מומלץ לעבור עליהן לפני השימוש.</p>
      ${renderAiCost(data.cost)}
    `);
  } catch (err) {
    showAiResult(`<p class="result-status error">${icon("x-circle")} ${escapeHtml(err.message)}</p>`);
  }
}

function recordTapTimestamp() {
  const audio = document.getElementById("studio-audio");
  if (audio.paused) {
    // If paused, start playback on first tap!
    audio.play();
  }

  if (nextUntimedVerseIndex >= studioVerses.length) {
    showToast("כל הבתים כבר תוזמנו! השיר מוכן.", "info");
    return;
  }

  const curTime = Number(audio.currentTime.toFixed(1));
  const verse = studioVerses[nextUntimedVerseIndex];
  moveVerseStart(verse, curTime);

  // Set previous verse end time
  if (nextUntimedVerseIndex > 0) {
    const prev = studioVerses[nextUntimedVerseIndex - 1];
    if (!prev.end_time || prev.end_time < prev.start_time) {
      prev.end_time = Math.max(prev.start_time + 1.0, curTime - 0.2);
      delete prev.lines;
    }
  }

  nextUntimedVerseIndex++;
  renderVersesList();
  updateLivePreview(curTime);

  // Scroll to active verse in list
  const activeEl = document.getElementById(`verse-row-${verse.id}`);
  if (activeEl) {
    activeEl.scrollIntoView({ behavior: "smooth", block: "nearest" });
  }
}

// ---------- Word timing editor ----------
// A verse with word timing keeps `lines: [{text, start_time, end_time, words: [{text, start_time, end_time}]}]`.
// Only the word starts are edited; every end is derived (a word lasts until the next one starts).
const WORD_STEP = 0.05;  // seconds per nudge
const WORD_GAP = 0.01;   // words keep at least this much between their starts
let expandedVerseId = null;  // the verse whose words are open for editing (one at a time)
let selectedWord = null;     // { verseId, li, wi }

const round2 = (x) => Math.round(x * 100) / 100;

function verseTextLines(verse) {
  return verse.text.split("\n").map(l => l.trim()).filter(Boolean);
}

// The words can be edited only while they still match the verse's text (editing the lyrics makes them stale)
function verseHasWords(verse) {
  if (!isVerseTimed(verse) || !Array.isArray(verse.lines) || verse.lines.length === 0) return false;
  const shown = verseTextLines(verse);
  if (shown.length !== verse.lines.length) return false;
  // Compared without spaces: words of a language written without them (Japanese) are single characters
  const letters = (s) => s.replace(/\s+/g, "");
  return verse.lines.every((line, i) =>
    Array.isArray(line.words) && line.words.length > 0 &&
    line.words.every(w => typeof w.start_time === "number") &&
    letters(line.words.map(w => w.text).join("")) === letters(shown[i]));
}

// All words of a verse in singing order
function verseWords(verse) {
  return verse.lines.flatMap((line, li) => line.words.map((word, wi) => ({ li, wi, word })));
}

// Recompute every derived time after a word start changed: word ends, line times, and the verse's own start and end
function refreshWordTimes(verse) {
  const all = verseWords(verse);
  all.forEach(({ word }, i) => {
    const next = all[i + 1];
    if (next) {
      word.end_time = round2(next.word.start_time);
    } else {
      const cap = typeof verse.end_time === "number" ? verse.end_time : Infinity;
      word.end_time = round2(Math.max(word.start_time + 0.1, Math.min(word.end_time ?? Infinity, cap)));
    }
  });
  verse.lines.forEach(line => {
    line.start_time = line.words[0].start_time;
    line.end_time = line.words[line.words.length - 1].end_time;
  });
  const last = all[all.length - 1].word;
  verse.start_time = all[0].word.start_time;
  if (!(typeof verse.end_time === "number" && verse.end_time >= last.start_time + 0.1)) {
    verse.end_time = round2(last.start_time + 0.8);
  }
}

// Move a verse to a new start. A verse with word timing moves with all its words; otherwise it just starts there.
function moveVerseStart(verse, newStart) {
  newStart = Math.max(0, newStart);
  if (!verseHasWords(verse)) {
    verse.start_time = newStart;
    delete verse.lines;
    return;
  }
  const delta = round2(newStart - verse.start_time);
  verseWords(verse).forEach(({ word }) => {
    word.start_time = round2(word.start_time + delta);
    word.end_time = round2(word.end_time + delta);
  });
  if (typeof verse.end_time === "number") verse.end_time = round2(verse.end_time + delta);
  refreshWordTimes(verse);
}

// Set one word's start, kept between its neighbours (and clear of the neighbouring verses)
function setWordStart(verse, ref, time) {
  const all = verseWords(verse);
  const i = all.findIndex(r => r.li === ref.li && r.wi === ref.wi);
  const idx = studioVerses.indexOf(verse);
  const prevVerse = studioVerses.slice(0, idx).reverse().find(isVerseTimed);
  const nextVerse = studioVerses.slice(idx + 1).find(isVerseTimed);
  let lo = i > 0 ? all[i - 1].word.start_time + WORD_GAP : (prevVerse ? prevVerse.start_time + 0.1 : 0);
  let hi = i + 1 < all.length ? all[i + 1].word.start_time - WORD_GAP : (nextVerse ? nextVerse.start_time - 0.05 : Infinity);
  hi = Math.max(lo, hi);
  all[i].word.start_time = round2(Math.min(Math.max(time, lo), hi));
  refreshWordTimes(verse);
  // The first word is where the verse starts: the verse before it must end earlier than that
  if (i === 0 && prevVerse && typeof prevVerse.end_time === "number" && prevVerse.end_time > verse.start_time - 0.05) {
    prevVerse.end_time = round2(Math.max(prevVerse.start_time + 0.1, verse.start_time - 0.1));
    if (verseHasWords(prevVerse)) refreshWordTimes(prevVerse);
  }
}

function selectedWordContext() {
  if (!selectedWord) return null;
  const verse = studioVerses.find(v => v.id === selectedWord.verseId);
  if (!verse || !verseHasWords(verse)) return null;
  const ref = verseWords(verse).find(r => r.li === selectedWord.li && r.wi === selectedWord.wi);
  return ref ? { verse, ref } : null;
}

function afterWordEdit(seekToWord) {
  const audio = document.getElementById("studio-audio");
  renderVersesList();
  // When paused, jump to the word so the preview shows the verse exactly as it is at that moment
  const ctx = selectedWordContext();
  if (seekToWord && ctx && audio.paused) audio.currentTime = ctx.ref.word.start_time;
  updateLivePreview(audio.currentTime);
}

function selectWord(verse, li, wi) {
  selectedWord = { verseId: verse.id, li, wi };
  afterWordEdit(true);
}

function nudgeSelectedWord(delta) {
  const ctx = selectedWordContext();
  if (!ctx) return;
  setWordStart(ctx.verse, ctx.ref, ctx.ref.word.start_time + delta);
  afterWordEdit(true);
}

// Stamp the selected word at the playback position and move on to the next word
function stampSelectedWord() {
  const ctx = selectedWordContext();
  if (!ctx) return;
  const audio = document.getElementById("studio-audio");
  setWordStart(ctx.verse, ctx.ref, audio.currentTime);
  const all = verseWords(ctx.verse);
  const i = all.findIndex(r => r.li === ctx.ref.li && r.wi === ctx.ref.wi);
  if (all[i + 1]) selectedWord = { verseId: ctx.verse.id, li: all[i + 1].li, wi: all[i + 1].wi };
  afterWordEdit(false);
}

function moveWordSelection(step) {
  const ctx = selectedWordContext();
  if (!ctx) return;
  const all = verseWords(ctx.verse);
  const i = all.findIndex(r => r.li === ctx.ref.li && r.wi === ctx.ref.wi);
  const next = all[Math.min(Math.max(i + step, 0), all.length - 1)];
  selectedWord = { verseId: ctx.verse.id, li: next.li, wi: next.wi };
  afterWordEdit(true);
}

function playFromSelectedWord() {
  const ctx = selectedWordContext();
  if (!ctx) return;
  const audio = document.getElementById("studio-audio");
  audio.currentTime = Math.max(0, ctx.ref.word.start_time - 1);
  audio.play();
}

// Keys while a word is selected (returns true when the key was used): arrows pick the neighbouring word (in reading
// direction), , and . nudge it, Enter stamps it at the playback position and moves on, Space plays or pauses.
function handleWordKey(e) {
  const ctx = selectedWordContext();
  if (!ctx) return false;
  // A focused button elsewhere on the page keeps its own Enter/Space behavior
  if (e.target.closest && e.target.closest("button") && !e.target.closest("#verses-list")) return false;
  const audio = document.getElementById("studio-audio");
  const rtl = isHebrew(ctx.verse.text);
  let handled = true;
  if (e.code === "ArrowRight") moveWordSelection(rtl ? -1 : 1);
  else if (e.code === "ArrowLeft") moveWordSelection(rtl ? 1 : -1);
  else if (e.code === "Comma") nudgeSelectedWord(-WORD_STEP);
  else if (e.code === "Period") nudgeSelectedWord(WORD_STEP);
  else if (e.code === "Enter") stampSelectedWord();
  else if (e.code === "Space") { if (audio.paused) audio.play(); else audio.pause(); }
  else if (e.code === "Escape") { selectedWord = null; afterWordEdit(false); }
  else handled = false;
  if (handled) e.preventDefault();
  return handled;
}

function wordEditorHtml(verse) {
  const ctx = selectedWordContext();
  const sel = ctx && ctx.verse === verse ? ctx : null;
  const dir = isHebrew(verse.text) ? "rtl" : "ltr";
  const lines = verse.lines.map((line, li) => `
    <div class="word-line" dir="${dir}">${line.words.map((w, wi) => `
      <button type="button" class="word-chip${sel && sel.ref.li === li && sel.ref.wi === wi ? " selected" : ""}" data-li="${li}" data-wi="${wi}" data-start="${w.start_time}">
        <span>${escapeHtml(w.text)}</span><small>${w.start_time.toFixed(2)}</small>
      </button>`).join("")}
    </div>`).join("");
  const toolbar = sel ? `
    <div class="word-toolbar">
      <strong dir="auto">${escapeHtml(sel.ref.word.text)}</strong>
      <span class="verse-time-badge">${sel.ref.word.start_time.toFixed(2)}</span>
      <button type="button" class="mini-btn" data-word-act="nudge" data-delta="${-WORD_STEP}" title="הקדם ב-0.05 שניות">−0.05</button>
      <button type="button" class="mini-btn" data-word-act="nudge" data-delta="${WORD_STEP}" title="אחר ב-0.05 שניות">+0.05</button>
      <button type="button" class="mini-btn" data-word-act="stamp" title="קבע את המילה לזמן הנוכחי ועבור למילה הבאה">${icon("timer")}<span>כעת</span></button>
      <button type="button" class="mini-btn" data-word-act="play" title="נגן מהמילה הזו">${icon("play")}<span>מכאן</span></button>
    </div>
    <small class="word-hint">מקשים: <kbd>→</kbd> <kbd>←</kbd> בוחרים מילה · <kbd>,</kbd> <kbd>.</kbd> מזיזים ב-0.05 שנ' · <kbd>Enter</kbd> קובע לזמן הנוכחי · <kbd>רווח</kbd> מנגן ועוצר</small>`
    : `<small class="word-hint">בחר מילה כדי לכוון את התזמון שלה. כל מילה נצבעת כשהיא מתחילה להישמע.</small>`;
  return `<div class="word-editor">${lines}${toolbar}</div>`;
}

function renderVersesList() {
  const container = document.getElementById("verses-list");
  const scrollTop = container.scrollTop;  // rebuilding the list must not throw the reader back to the top
  container.innerHTML = "";

  if (studioVerses.length === 0) {
    container.innerHTML = `
      <div class="list-empty">
        הדבק מילים בתיבת המילים והן יתפצלו לבתים אוטומטית (שורה ריקה מפרידה בין בתים), ואז התחל בתזמון.
      </div>
    `;
    return;
  }

  const audio = document.getElementById("studio-audio");

  studioVerses.forEach((verse, idx) => {
    const row = document.createElement("div");
    row.id = `verse-row-${verse.id}`;
    row.className = `verse-item ${idx < nextUntimedVerseIndex ? 'passed' : ''} ${idx === nextUntimedVerseIndex ? 'active' : ''}`;

    const isTimed = verse.start_time !== null && verse.start_time !== undefined && verse.start_time >= 0;
    const timeStr = isTimed ? formatTime(verse.start_time) : "--:--.-";
    const hasWords = verseHasWords(verse);
    const open = hasWords && expandedVerseId === verse.id;

    row.innerHTML = `
      <span class="verse-index">${idx + 1}</span>
      <div class="verse-body">
        <div class="verse-meta">
          <span class="verse-time-badge ${isTimed ? "" : "untimed"}">${timeStr}</span>
          <div class="verse-controls">
            <button class="mini-btn btn-nudge-minus" title="הקדם ב-0.5 שניות">−0.5</button>
            <button class="mini-btn btn-nudge-plus" title="אחר ב-0.5 שניות">+0.5</button>
            <button class="icon-btn icon-btn-sm btn-set-now" title="קבע לזמן הנוכחי">${icon("timer")}</button>
            <button class="icon-btn icon-btn-sm btn-seek" title="נגן מבית זה" ${isTimed ? "" : "disabled"}>${icon("play")}</button>
            <button class="mini-btn btn-retime" title="תמלל ותזמן מחדש את המילים של בית זה עם AI">${icon("sparkles")}<span>תזמן מילים</span></button>
            ${hasWords ? `<button class="mini-btn btn-words" title="כוון את התזמון של כל מילה" aria-expanded="${open}">${icon(open ? "up" : "down")}<span>מילים</span></button>` : ""}
          </div>
        </div>
        ${open
          ? wordEditorHtml(verse)
          : `<div class="verse-text-content" dir="${isHebrew(verse.text) ? 'rtl' : 'ltr'}">${escapeHtml(verse.text)}</div>`}
      </div>
    `;

    // Nudge and Time Set Handlers (a verse with word timing moves with all its words)
    const moveVerse = (newStart) => {
      moveVerseStart(verse, newStart);
      renderVersesList();
      updateLivePreview(audio.currentTime);
    };
    row.querySelector(".btn-nudge-minus").onclick = () => {
      if (verse.start_time !== null) moveVerse(Number((verse.start_time - 0.5).toFixed(2)));
    };
    row.querySelector(".btn-nudge-plus").onclick = () => {
      if (verse.start_time !== null) moveVerse(Number((verse.start_time + 0.5).toFixed(2)));
    };
    row.querySelector(".btn-set-now").onclick = () => moveVerse(Number(audio.currentTime.toFixed(2)));
    row.querySelector(".btn-seek").onclick = () => {
      if (verse.start_time !== null) {
        audio.currentTime = verse.start_time;
        audio.play();
      }
    };
    row.querySelector(".btn-retime").onclick = () => retimeVerseWithAi(verse);
    if (hasWords) {
      row.querySelector(".btn-words").onclick = () => {
        expandedVerseId = open ? null : verse.id;
        if (selectedWord && selectedWord.verseId !== expandedVerseId) selectedWord = null;
        renderVersesList();
        updateLivePreview(audio.currentTime);
      };
    }
    if (open) {
      row.querySelectorAll(".word-chip").forEach(chip => {
        chip.onclick = () => selectWord(verse, Number(chip.dataset.li), Number(chip.dataset.wi));
      });
      row.querySelectorAll("[data-word-act]").forEach(btn => {
        btn.onclick = () => {
          const act = btn.dataset.wordAct;
          if (act === "nudge") nudgeSelectedWord(Number(btn.dataset.delta));
          else if (act === "stamp") stampSelectedWord();
          else if (act === "play") playFromSelectedWord();
        };
      });
    }

    container.appendChild(row);
  });
  container.scrollTop = scrollTop;
}

// Set a preview element's text only when it changed (the preview is redrawn every animation frame during playback)
function setPreviewText(el, text, dir) {
  if (dir) el.setAttribute("dir", dir);
  if (el._previewText === text) return;
  el.innerText = text;
  el._previewText = text;
}

// The karaoke highlight color the video will use: the song's own, else gold on light text and crimson on dark text
function songHighlightColor(song, textColor) {
  const own = song && song.highlight_color;
  if (typeof own === "string" && /^#[0-9a-fA-F]{6}$/.test(own)) return own;
  return colorLuminance(textColor) * 255 >= 128 ? "#FFD84D" : "#D81B60";
}

function previewHighlightColor() {
  return songHighlightColor(currentEditingSong, effectiveTextColor());
}

// A line's words as spans, with the spaces the line's own text has (a language written without spaces, like
// Japanese, has one word per character and no space between them)
function lineWordsHtml(line) {
  const text = line.text || "";
  let pos = 0;
  return line.words.map(w => {
    let gap = "";
    while (pos < text.length && /\s/.test(text[pos])) { gap = " "; pos++; }
    pos += w.text.length;
    return `${gap}<span class="pw">${escapeHtml(w.text)}</span>`;
  }).join("");
}

// A verse with word timing: every word that has started is colored, like the exported video.
// `cache` ({key, els}) belongs to the caller's box; `isEditing(wordRef)` marks the word open in the word editor.
function renderWordFill(box, verse, curTime, cache, isEditing) {
  const key = `${verse.id}|${verse.lines.map(l => l.words.map(w => w.text).join(" ")).join("\n")}`;
  if (cache.key !== key || !cache.els.length || !box.contains(cache.els[0])) {
    box.innerHTML = verse.lines
      .map(lineWordsHtml)
      .join("\n");
    box._previewText = null;
    cache.key = key;
    cache.els = Array.from(box.querySelectorAll(".pw"));
  }
  const words = verseWords(verse);
  cache.els.forEach((el, i) => {
    // The word fills in gradually from its start to its end (--fill is the colored share of the word)
    const { start_time: start, end_time: end } = words[i].word;
    const fill = curTime <= start ? 0 : (end > start ? Math.min(1, (curTime - start) / (end - start)) : 1);
    el.style.setProperty("--fill", `${(fill * 100).toFixed(1)}%`);
    el.classList.toggle("sung", fill >= 1);
    el.classList.toggle("singing", fill > 0 && fill < 1);
    el.classList.toggle("editing", !!isEditing && isEditing(words[i]));
  });
}

const previewWords = { key: null, els: [] };
function renderPreviewWords(box, verse, curTime) {
  const sel = selectedWordContext();
  renderWordFill(box, verse, curTime, previewWords,
    ref => !!sel && sel.verse === verse && sel.ref.li === ref.li && sel.ref.wi === ref.wi);
}

// Mark the words of the open verse editor that have started (and the one being sung now)
function updateWordChips(curTime) {
  if (expandedVerseId === null) return;
  const verse = studioVerses.find(v => v.id === expandedVerseId);
  if (!verse || !verseHasWords(verse)) return;
  const chips = document.querySelectorAll(`#verse-row-${verse.id} .word-chip`);
  let current = -1;
  chips.forEach((chip, i) => { if (curTime >= Number(chip.dataset.start)) current = i; });
  chips.forEach((chip, i) => {
    chip.classList.toggle("sung", i <= current);
    chip.classList.toggle("now", i === current);
  });
}

let previewFrame = null;
function startPreviewLoop() {
  const audio = document.getElementById("studio-audio");
  if (previewFrame !== null) return;
  const tick = () => {
    updateLivePreview(audio.currentTime);
    previewFrame = audio.paused ? null : requestAnimationFrame(tick);
  };
  previewFrame = requestAnimationFrame(tick);
}

function updateLivePreview(curTime) {
  const title = document.getElementById("song-title").value || "שם השיר";
  const artist = document.getElementById("song-artist").value;
  setPreviewText(document.getElementById("stage-preview-title"), artist ? `${title} • ${artist}` : title);

  const previewLyrics = document.getElementById("stage-preview-text");
  const previewNext = document.getElementById("stage-preview-next");
  document.getElementById("stage-preview-box").style.setProperty("--prev-highlight", previewHighlightColor());
  updateWordChips(curTime);

  if (!studioVerses || studioVerses.length === 0) {
    setPreviewText(previewLyrics, "המילים יופיעו כאן בזמן אמת...");
    setPreviewText(previewNext, "");
    return;
  }

  // Get all verses that currently have a valid timestamp
  const timedVerses = studioVerses
    .map((v, idx) => ({ ...v, originalIndex: idx }))
    .filter(v => v.start_time !== null && v.start_time !== undefined && v.start_time >= 0);

  // If no verses are timed yet, show the first verse as waiting to start!
  if (timedVerses.length === 0) {
    const firstV = studioVerses[0];
    setPreviewText(previewLyrics, firstV.text, isHebrew(firstV.text) ? "rtl" : "ltr");
    setPreviewText(previewNext, "הקש [רווח] כדי לסמן את תחילת הבית הראשון");
    return;
  }

  // If the audio is currently playing before the first timed verse starts
  if (curTime < timedVerses[0].start_time) {
    setPreviewText(previewLyrics, "מוזיקת פתיחה...", "rtl");
    const firstLine = timedVerses[0].text.split("\n")[0];
    setPreviewText(previewNext, `בית ראשון מתחיל ב: ${formatTime(timedVerses[0].start_time)} ("${firstLine}")`);
    return;
  }

  // Find active verse among timed verses:
  let activeVerse = null;
  let activeOriginalIndex = -1;

  for (let i = 0; i < timedVerses.length; i++) {
    const tv = timedVerses[i];
    if (curTime >= tv.start_time) {
      let endTime = null;
      if (i + 1 < timedVerses.length) {
        endTime = timedVerses[i + 1].start_time;
      } else if (tv.end_time && tv.end_time > tv.start_time) {
        endTime = tv.end_time;
      }

      if (endTime === null || curTime < endTime) {
        activeVerse = tv;
        activeOriginalIndex = tv.originalIndex;
      }
    }
  }

  if (activeVerse) {
    const verse = studioVerses[activeOriginalIndex];
    const dir = isHebrew(verse.text) ? "rtl" : "ltr";
    if (verseHasWords(verse)) {
      previewLyrics.setAttribute("dir", dir);
      renderPreviewWords(previewLyrics, verse, curTime);
    } else {
      setPreviewText(previewLyrics, verse.text, dir);
    }

    // Preview subsequent verse
    if (activeOriginalIndex + 1 < studioVerses.length) {
      const nextV = studioVerses[activeOriginalIndex + 1];
      const firstLine = nextV.text.split("\n")[0];
      const isNextTimed = nextV.start_time !== null && nextV.start_time !== undefined;
      const timeTag = isNextTimed ? `[${formatTime(nextV.start_time)}]` : "(הבא לתזמון - הקש רווח)";
      setPreviewText(previewNext, `הבא ${timeTag}: ${firstLine}`);
    } else {
      setPreviewText(previewNext, "סוף השיר");
    }
  } else {
    setPreviewText(previewLyrics, "סוף השיר");
    setPreviewText(previewNext, "");
  }
}

async function saveCurrentSong(redirect = true) {
  syncVersesFromLyrics();  // apply any edit still waiting for the delay
  const title = document.getElementById("song-title").value.trim();
  const artist = document.getElementById("song-artist").value.trim();
  const audio = document.getElementById("studio-audio");

  if (!title) {
    showToast("נא להזין שם שיר", "error");
    return null;
  }
  if (studioVerses.length === 0) {
    showToast("נא לפצל את המילים לבתים", "error");
    return null;
  }

  if (studioTheme === "ai" && !studioBackground) {
    showToast("בחרת רקע AI. צור רקע, או בחר עיצוב אחר.", "error");
    return null;
  }
  if (audioMode === "singer_only" && studioHasSinger() && !studioHasKaraoke()) {
    showToast("יש לך גרסת זמר אבל עוד לא נוצרה גרסת קריוקי. לחץ \"הסר שירה\" בחלק של השמע.", "error");
    return null;
  }
  if (audioMode === "singer_only" && karaokeStale) {
    showToast("גרסת הקריוקי נוצרה מהקלטה קודמת. לחץ \"הסר שירה מחדש\" לפני השמירה.", "error");
    return null;
  }

  const songData = {
    id: currentEditingSong ? currentEditingSong.id : undefined,
    title,
    artist,
    theme: studioTheme,
    bg_color: studioColors.bg_color || undefined,
    text_color: studioColors.text_color || undefined,
    title_color: studioColors.title_color || undefined,
    glow_color: studioTheme === "aurora" ? studioColors.glow_color || undefined : undefined,
    light_color: studioTheme === "spotlight" ? studioColors.light_color || undefined : undefined,
    stage_brightness: studioTheme === "spotlight" && studioBrightness !== null ? studioBrightness : undefined,
    background_text_color: studioTheme === "ai" && studioBackground && studioBackground.textColor ? studioBackground.textColor : undefined,
    theme_prompt: document.getElementById("theme-prompt").value.trim() || undefined,
    youtube_url: studioYoutubeUrl || undefined,
    singer_youtube_url: studioSingerUrl || undefined,
    audio_mode: audioMode,
    karaoke_from_singer: karaokeDerived || undefined,
    convert_from_video: convertingVideoSong || undefined,
    duration: audio.duration || (studioVerses[studioVerses.length - 1].start_time + 6.0),
    verses: studioVerses
  };

  const formData = new FormData();
  formData.append("song_json", JSON.stringify(songData));
  if (selectedAudioFile) {
    formData.append("audio_file", selectedAudioFile);
  }
  // The singer version is always kept with the song, so it need not be found again when editing
  if (selectedSingerFile) {
    formData.append("singer_file", selectedSingerFile);
  }
  if (studioTheme === "ai" && studioBackground && studioBackground.base64) {
    formData.append("background_png", studioBackground.base64);
  }
  if (studioTranscript) {
    formData.append("transcript_json", JSON.stringify(studioTranscript));
  }

  showToast("שומר שיר במאגר הקבצים...", "info");
  try {
    const res = await fetch("/api/songs", {
      method: "POST",
      body: formData
    });
    const saved = await res.json();
    currentEditingSong = saved;
    if (convertingVideoSong) {
      convertingVideoSong = false;  // the video was replaced by this song
      updateConvertBanner();
    }
    studioTranscript = null;  // stored on the server now
    updateAudioUi();
    // The picture is on the server now
    studioBackground = saved.has_background ? { url: `/api/songs/${encodeURIComponent(saved.id)}/background?v=${Date.now()}`, textColor: saved.background_text_color || null } : null;
    updateSongThemeUi();
    showToast(`השיר "${saved.title}" נשמר בהצלחה בספרייה!`, "success");
    if (redirect) {
      resetStudio();
      switchTab("library");
    }
    return saved;
  } catch (err) {
    showToast("שגיאה בשמירת השיר", "error");
    console.error(err);
    return null;
  }
}

function loadSongIntoStudio(song) {
  resetStudio();
  currentEditingSong = song;
  studioYoutubeUrl = song.youtube_url || null;
  studioSingerUrl = song.singer_youtube_url || null;
  audioMode = song.audio_mode === "singer_only" ? "singer_only" : "two_versions";
  karaokeDerived = !!song.karaoke_from_singer;
  document.getElementById("karaoke-url").value = studioYoutubeUrl || "";
  document.getElementById("singer-url").value = studioSingerUrl || "";
  document.getElementById("song-title").value = song.title || "";
  document.getElementById("song-artist").value = song.artist || "";
  studioTheme = ["aurora", "spotlight", "ai"].includes(song.theme) ? song.theme : "blank";
  studioBrightness = Number.isFinite(song.stage_brightness) && song.stage_brightness >= 0 && song.stage_brightness <= 200 ? song.stage_brightness : null;
  for (const key of Object.keys(studioColors)) {
    studioColors[key] = /^#[0-9a-fA-F]{6}$/.test(song[key] || "") ? song[key] : null;
  }
  studioBackground = song.has_background ? { url: `/api/songs/${encodeURIComponent(song.id)}/background?v=${Math.floor(song.updated_at || 0)}`, textColor: song.background_text_color || null } : null;
  document.getElementById("theme-prompt").value = song.theme_prompt || "";
  updateAiLyricsButton();

  // Join verses into raw text
  const rawText = song.verses.map(v => v.text).join("\n\n");
  document.getElementById("song-raw-lyrics").value = rawText;
  updateSongThemeUi();

  studioVerses = JSON.parse(JSON.stringify(song.verses || []));
  nextUntimedVerseIndex = studioVerses.length;
  document.getElementById("verse-count-badge").innerText = `זוהו ${studioVerses.length} בתים`;
  renderVersesList();

  const audio = document.getElementById("studio-audio");
  audio.src = `/api/songs/${song.id}/audio`;
  audio.load();
  updateAudioUi();

  switchTab("studio");
  showToast(`נטען השיר: ${song.title}`, "info");
}

function resetStudio() {
  currentEditingSong = null;
  convertingVideoSong = false;
  updateConvertBanner();
  selectedAudioFile = null;
  selectedSingerFile = null;
  studioYoutubeUrl = null;
  studioSingerUrl = null;
  audioMode = "singer_only";
  karaokeDerived = false;
  karaokeStale = false;
  studioVerses = [];
  removedTimedVerses = [];
  nextUntimedVerseIndex = 0;
  document.getElementById("song-title").value = "";
  document.getElementById("song-artist").value = "";
  updateAiLyricsButton();
  document.getElementById("song-raw-lyrics").value = "";
  for (const id of ["karaoke-file", "singer-file", "karaoke-url", "singer-url", "karaoke-request", "singer-request"]) document.getElementById(id).value = "";
  document.querySelectorAll(".file-picker input[type=file]").forEach(syncFilePicker);
  showSourceTab("source-karaoke", "file");
  showSourceTab("source-singer", "file");
  studioTheme = "blank";
  studioColors = noColors();
  studioBrightness = null;
  studioBackground = null;
  studioTranscript = null;
  document.getElementById("theme-prompt").value = "";
  updateSongThemeUi();
  document.getElementById("verse-count-badge").innerText = "זוהו 0 בתים";
  const audio = document.getElementById("studio-audio");
  audio.pause();
  audio.src = "";
  renderVersesList();
  updateAudioUi();
}

// ==================== KARAOKE VIDEOS IMPORTED AS THEY ARE ====================
// A song that is just a ready-made karaoke video: no lyrics, timing or background of ours. It is played, put in decks and
// exported as the video it is, and can be turned into a song of this app later (convertVideoSong).
function isVideoSong(song) {
  return !!song && song.source === "video" && !!song.has_video;
}

let importBusy = false;
let importTimer = null;

function updateImportSearchButton() {
  const ready = !!(document.getElementById("import-title").value.trim() && document.getElementById("import-artist").value.trim());
  document.getElementById("btn-import-search").disabled = !ready;
  document.getElementById("import-search-hint").hidden = ready;
}

function openVideoImport() {
  if (!importBusy) {
    for (const id of ["import-title", "import-artist", "import-url", "import-request", "import-file"]) document.getElementById(id).value = "";
    showSourceTab("source-import", "file");
    showImportError("");
    updateImportSearchButton();
  }
  document.getElementById("video-import-modal").classList.add("active");
}

function closeVideoImport() {
  if (importBusy) {
    showToast("הייבוא עדיין רץ. אפשר לסגור כשהוא יסתיים.", "info");
    return;
  }
  document.getElementById("video-import-modal").classList.remove("active");
}

function showImportError(message) {
  const el = document.getElementById("import-error");
  el.textContent = message;
  el.hidden = !message;
}

function setImportBusy(busy, text = "") {
  importBusy = busy;
  clearInterval(importTimer);
  document.getElementById("import-progress").hidden = !busy;
  document.getElementById("import-progress-text").textContent = text;
  for (const id of ["btn-import-file", "btn-import-url", "import-close"]) document.getElementById(id).disabled = busy;
  if (busy) {
    showImportError("");
    const started = Date.now();
    const elapsed = document.getElementById("import-elapsed");
    elapsed.textContent = "0";
    importTimer = setInterval(() => { elapsed.textContent = Math.floor((Date.now() - started) / 1000); }, 1000);
  } else {
    updateImportSearchButton();
  }
}

// Follows a background job until it is done; resolves to the job's JSON result
async function followImportJob(jobId) {
  for (;;) {
    await new Promise(r => setTimeout(r, 1000));
    const res = await fetch(`/api/jobs/${jobId}`);
    if (!res.ok) throw new Error("הייבוא נכשל");
    const status = await res.json();
    if (status.state === "failed") throw new Error(status.error || "הייבוא נכשל");
    document.getElementById("import-progress-text").textContent = status.stage || "";
    if (status.state === "done") {
      const result = await fetch(`/api/jobs/${jobId}/result`);
      if (!result.ok) throw new Error("הייבוא נכשל");
      return await result.json();
    }
  }
}

// Imports a video from a file (`file`) or a YouTube link (`url`) and adds it to the library as it is
async function importVideo({ file = null, url = "" }) {
  if (importBusy) return;
  const form = new FormData();
  form.append("title", document.getElementById("import-title").value.trim());
  form.append("artist", document.getElementById("import-artist").value.trim());
  if (file) form.append("video_file", file);
  else form.append("url", url);
  document.getElementById("video-import-modal").classList.add("active");
  setImportBusy(true, file ? "מעלה את הסרטון" : "מתחיל");
  try {
    const res = await fetch("/api/songs/import-video", { method: "POST", body: form });
    const data = await res.json().catch(() => ({}));
    if (!res.ok) throw new Error(data.detail || "הייבוא נכשל");
    const song = await followImportJob(data.job_id);
    setImportBusy(false);
    document.getElementById("video-import-modal").classList.remove("active");
    showToast(`הסרטון "${song.title}" נוסף לספרייה`, "success");
    loadSongs();
  } catch (err) {
    setImportBusy(false);
    showImportError(err.message);
  }
}

function setupVideoImport() {
  document.getElementById("btn-import-video").addEventListener("click", openVideoImport);
  document.getElementById("import-close").addEventListener("click", closeVideoImport);
  const modal = document.getElementById("video-import-modal");
  modal.addEventListener("click", (e) => { if (e.target === modal) closeVideoImport(); });
  document.getElementById("source-import").querySelectorAll(".source-tab").forEach(tab => {
    tab.addEventListener("click", () => showSourceTab("source-import", tab.dataset.pane));
  });
  for (const id of ["import-title", "import-artist"]) document.getElementById(id).addEventListener("input", updateImportSearchButton);

  document.getElementById("btn-import-file").addEventListener("click", () => {
    const file = document.getElementById("import-file").files[0];
    if (!file) {
      showToast("נא לבחור קובץ וידאו", "error");
      return;
    }
    importVideo({ file });
  });
  const runLink = () => {
    const url = document.getElementById("import-url").value.trim();
    if (!url) {
      showToast("נא להדביק קישור", "error");
      return;
    }
    importVideo({ url });
  };
  document.getElementById("btn-import-url").addEventListener("click", runLink);
  document.getElementById("import-url").addEventListener("keydown", (e) => {
    if (e.key === "Enter") { e.preventDefault(); runLink(); }
  });
  document.getElementById("btn-import-search").addEventListener("click", () => findVersion("import"));
  document.getElementById("import-request").addEventListener("keydown", (e) => {
    if (e.key === "Enter") {
      e.preventDefault();
      if (!document.getElementById("btn-import-search").disabled) findVersion("import");
    }
  });
  document.getElementById("btn-cancel-convert").addEventListener("click", () => {
    resetStudio();
    switchTab("library");
  });
}

// ==================== IMPORTING A LIST OF SONGS FROM A CSV FILE ====================
// The server imports the whole list in a background job (a karaoke video per song, found by search when the row has no link);
// this dialog starts it and shows how far it is. The job keeps running when the dialog is closed or the page is reloaded.
let csvFollowing = false;
let csvStartedAt = 0;
let csvJobId = null;
let csvLastImported = 0;

function formatClock(seconds) {
  seconds = Math.max(0, Math.round(seconds));
  const h = Math.floor(seconds / 3600), m = Math.floor((seconds % 3600) / 60), s = seconds % 60;
  return h ? `${h}:${String(m).padStart(2, "0")}:${String(s).padStart(2, "0")}` : `${m}:${String(s).padStart(2, "0")}`;
}

function showCsvPane(pane) {
  document.getElementById("csv-start").hidden = pane !== "start";
  document.getElementById("csv-progress").hidden = pane !== "progress";
  document.getElementById("csv-result").hidden = pane !== "result";
}

function showCsvError(message) {
  const el = document.getElementById("csv-error");
  el.textContent = message;
  el.hidden = !message;
}

async function openCsvImport() {
  document.getElementById("csv-import-modal").classList.add("active");
  if (csvFollowing) return;
  showCsvError("");
  // The last import's summary stays until another one is started
  if (!document.getElementById("csv-result").innerHTML) showCsvPane("start");
  // An import that is already running (the page was reloaded) is followed again
  try {
    const active = await (await fetch("/api/songs/import-csv/active")).json();
    if (active.job_id) followCsvJob(active.job_id, active.count);
  } catch (err) { /* the start pane is shown */ }
}

// The job's stage reads "3 מתוך 10: <song> · <what it is doing>"
function csvStepText(stage) {
  const at = (stage || "").lastIndexOf(" · ");
  return at >= 0 ? stage.slice(at + 3) : "";
}

function renderCsvStatus(status) {
  const d = status.detail || {};
  const total = d.total || 0, index = d.index || 0;
  document.getElementById("csv-position").textContent = total ? `שיר ${index} מתוך ${total}` : "מתחיל...";
  // The bar counts the songs finished before the current one
  const done = Math.max(0, index - 1);
  document.getElementById("csv-bar").style.width = total ? `${Math.round((done / total) * 100)}%` : "0";
  document.getElementById("csv-current").textContent = d.current || "";
  document.getElementById("csv-step").textContent = status.cancelling ? "עוצר אחרי השיר הנוכחי..." : csvStepText(status.stage);
  document.getElementById("csv-imported").textContent = d.imported || 0;
  document.getElementById("csv-skipped").textContent = d.skipped || 0;
  document.getElementById("csv-failed").textContent = d.failed || 0;
  const elapsed = (Date.now() - csvStartedAt) / 1000;
  document.getElementById("csv-elapsed").textContent = formatClock(elapsed);
  // An estimate once a few songs are done (skipped ones are quick, so it is rough)
  document.getElementById("csv-eta").textContent = done >= 3 ? `נשארו בערך ${formatClock((elapsed / done) * (total - done))}` : "";
  document.getElementById("csv-recent").innerHTML = (d.recent_failures || [])
    .map(f => `<li dir="auto"><b>${icon("x-circle")}</b> ${escapeHtml(f.title)}${f.artist ? ` – ${escapeHtml(f.artist)}` : ""}: ${escapeHtml(f.reason)}</li>`).join("");
  document.getElementById("btn-csv-cancel").disabled = !!status.cancelling;
  // The library fills up as songs arrive
  if ((d.imported || 0) !== csvLastImported) {
    csvLastImported = d.imported || 0;
    loadSongs();
  }
}

function renderCsvResult(r) {
  const list = (title, items, withUrl) => items.length ? `
    <details class="csv-result-list"${items === r.failed ? " open" : ""}>
      <summary>${title} (${items.length})</summary>
      <ul>${items.map(i => `<li dir="auto">${escapeHtml(i.title)}${i.artist ? ` – ${escapeHtml(i.artist)}` : ""}${i.reason ? ` <span>(שורה ${i.line}: ${escapeHtml(i.reason)})</span>` : ""}</li>`).join("")}</ul>
    </details>` : "";
  const headline = r.cancelled ? `${icon("square")} הייבוא נעצר` : r.stopped ? `${icon("alert")} הייבוא נעצר באמצע` : `${icon("check-circle")} הייבוא הסתיים`;
  document.getElementById("csv-result").innerHTML = `
    <p class="csv-summary">${headline}</p>
    <p>${r.imported.length} שירים יובאו, ${r.skipped.length} דולגו (כבר בספרייה), ${r.failed.length} נכשלו${r.not_processed ? `, ${r.not_processed} לא נבדקו` : ""}.</p>
    ${r.stopped ? `<p class="import-error">${escapeHtml(r.stopped)}</p>` : ""}
    ${r.cancelled && r.not_processed ? `<p class="ai-note">אפשר להעלות את אותו הקובץ שוב כדי להמשיך: שירים שכבר יובאו ידולגו.</p>` : ""}
    ${list("נכשלו", r.failed)}
    ${list("דולגו", r.skipped)}
    ${list("יובאו", r.imported)}
    <div class="modal-footer"><button type="button" class="btn btn-secondary btn-sm" id="csv-again">ייבוא קובץ נוסף</button></div>`;
  document.getElementById("csv-again").addEventListener("click", () => showCsvPane("start"));
  showCsvPane("result");
}

// Follows the import job until it ends, whether or not the dialog is open
async function followCsvJob(jobId, count) {
  csvFollowing = true;
  csvJobId = jobId;
  csvStartedAt = Date.now();
  csvLastImported = 0;
  showCsvError("");
  showCsvPane("progress");
  renderCsvStatus({ detail: { total: count, index: 0 } });
  document.getElementById("btn-csv-cancel").disabled = false;
  try {
    for (;;) {
      const res = await fetch(`/api/jobs/${jobId}`);
      if (!res.ok) throw new Error("הייבוא נכשל");
      const status = await res.json();
      if (status.state === "failed") throw new Error(status.error || "הייבוא נכשל");
      // The elapsed time is the job's own, so a reopened dialog shows the right one
      csvStartedAt = Date.now() - status.elapsed_seconds * 1000;
      renderCsvStatus(status);
      if (status.state === "done") {
        const result = await (await fetch(`/api/jobs/${jobId}/result`)).json();
        renderCsvResult(result);
        loadSongs();
        showToast(`ייבוא הרשימה הסתיים: ${result.imported.length} שירים יובאו`, "success");
        return;
      }
      await new Promise(r => setTimeout(r, 1000));
    }
  } catch (err) {
    showCsvPane("start");
    showCsvError(err.message);
  } finally {
    csvFollowing = false;
    csvJobId = null;
  }
}

async function startCsvImport() {
  const file = document.getElementById("csv-file").files[0];
  if (!file) {
    showToast("נא לבחור קובץ CSV", "error");
    return;
  }
  showCsvError("");
  const form = new FormData();
  form.append("csv_file", file);
  const button = document.getElementById("btn-csv-start");
  button.disabled = true;
  try {
    const res = await fetch("/api/songs/import-csv", { method: "POST", body: form });
    const data = await res.json().catch(() => ({}));
    if (!res.ok) throw new Error(data.detail || "הייבוא נכשל");
    followCsvJob(data.job_id, data.count);
  } catch (err) {
    showCsvError(err.message);
  } finally {
    button.disabled = false;
  }
}

function setupCsvImport() {
  document.getElementById("btn-import-csv").addEventListener("click", openCsvImport);
  const modal = document.getElementById("csv-import-modal");
  const close = () => modal.classList.remove("active");
  document.getElementById("csv-close").addEventListener("click", close);
  modal.addEventListener("click", (e) => { if (e.target === modal) close(); });
  document.getElementById("btn-csv-start").addEventListener("click", startCsvImport);
  document.getElementById("btn-csv-cancel").addEventListener("click", async () => {
    if (!csvJobId) return;
    document.getElementById("btn-csv-cancel").disabled = true;
    await fetch(`/api/jobs/${csvJobId}/cancel`, { method: "POST" }).catch(() => {});
  });
}

// Title and artist of an imported video, changed in place (the video itself stays as it is)
async function editVideoSongDetails(song) {
  const title = prompt("שם השיר:", song.title);
  if (title === null) return;
  const artist = prompt("שם האמן:", song.artist || "");
  if (artist === null) return;
  if (!title.trim()) {
    showToast("נא להזין שם שיר", "error");
    return;
  }
  const form = new FormData();
  form.append("song_json", JSON.stringify({
    id: song.id,
    title: title.trim(),
    artist: artist.trim(),
    source: "video",
    duration: song.duration,
    youtube_url: song.youtube_url || undefined,
    verses: []
  }));
  try {
    const res = await fetch("/api/songs", { method: "POST", body: form });
    if (!res.ok) throw new Error();
    showToast("הפרטים עודכנו", "success");
    loadSongs();
  } catch (err) {
    showToast("שגיאה בשמירת הפרטים", "error");
  }
}

function updateConvertBanner() {
  document.getElementById("convert-banner").hidden = !convertingVideoSong;
}

// Opens an imported video in the studio to become a song of this app: the video's sound is the karaoke version, and the
// song is saved under the same name once it has lyrics (the studio asks for the singer version and the lyrics as usual).
// The video is deleted only when that song is saved; until then it stays in the library as it is.
async function convertVideoSong(song) {
  if (!confirm(`להמיר את "${song.title}" לגרסה של האפליקציה?\n\nהשמע של הסרטון ישמש כגרסת הקריוקי. בסטודיו תוסיף גרסה עם זמר ומילים ותתזמן אותם. אחרי השמירה הסרטון המקורי יימחק, ובמקומו תהיה הגרסה שלנו (בלי הסרטון). עד השמירה הסרטון נשאר כמו שהוא.`)) return;
  showToast("מכין את השמע של הסרטון...", "info");
  let file;
  try {
    const res = await fetch(`/api/songs/${encodeURIComponent(song.id)}/video-audio`);
    if (!res.ok) throw new Error((await res.json().catch(() => ({}))).detail || "קריאת השמע של הסרטון נכשלה");
    file = new File([await res.blob()], `${song.title}.mp3`, { type: "audio/mpeg" });
  } catch (err) {
    showToast(err.message, "error");
    return;
  }
  resetStudio();
  currentEditingSong = song;  // the same name: the song saved from the studio takes the video's place
  convertingVideoSong = true;
  audioMode = "two_versions";
  document.getElementById("song-title").value = song.title || "";
  document.getElementById("song-artist").value = song.artist || "";
  document.getElementById("karaoke-url").value = song.youtube_url || "";
  setKaraoke(file, song.youtube_url || null);
  updateAiLyricsButton();
  updateConvertBanner();
  switchTab("studio");
  showToast("השמע של הסרטון נטען כגרסת הקריוקי. הוסף גרסה עם זמר ומילים.", "info");
}

// ==================== SETLIST BUILDER ====================
let allPerformances = [];

function setupSetlist() {
  document.getElementById("setlist-search").addEventListener("input", () => renderSetlistAvailableSongs());
  document.getElementById("perf-search").addEventListener("input", () => renderPerformanceList());
  document.getElementById("perf-title").addEventListener("input", (e) => {
    currentPerformance.title = e.target.value;
    schedulePerformanceSave();
  });
  document.getElementById("perf-date").addEventListener("input", (e) => {
    currentPerformance.date = e.target.value;
    schedulePerformanceSave();
  });
  document.getElementById("btn-new-performance").addEventListener("click", async () => {
    await flushPerformanceSave();
    resetPerformance();
    showPerformanceEditor();
    showToast("נפתחה הופעה חדשה ונקייה. כעת הוסף שירים מהמאגר.", "info");
  });
  document.getElementById("btn-back-performances").addEventListener("click", async () => {
    await flushPerformanceSave();
    showPerformanceList();
  });
  // Leaving the page must not lose a change made in the last moment
  document.addEventListener("visibilitychange", () => {
    if (document.visibilityState === "hidden") flushPerformanceSave();
  });
  document.getElementById("btn-order-by-bpm").addEventListener("click", async (e) => {
    const btn = e.currentTarget;
    const ids = currentPerformance.song_ids || [];
    if (ids.length < 2) return;
    btn.disabled = true;
    try {
      // The tempos are kept in the songs (detected in the background, or corrected by the user): read the current ones
      const bpms = {};
      try {
        for (const s of await (await fetch("/api/songs")).json()) bpms[s.id] = s.bpm;
      } catch (err) {
        for (const s of allSongs) bpms[s.id] = s.bpm;
      }
      // lowest to highest; songs without a tempo go last (sort is stable)
      const key = (id) => (typeof bpms[id] === "number" ? bpms[id] : Infinity);
      currentPerformance.song_ids = [...ids].sort((a, b) => key(a) - key(b));
      renderSetlistQueue();
      renderSetlistAvailableSongs();
      schedulePerformanceSave();
      const missing = ids.filter(id => typeof bpms[id] !== "number").length;
      showToast(missing ? `הרשימה סודרה לפי BPM (${missing} שירים ללא קצב הועברו לסוף)` : "הרשימה סודרה לפי BPM, מהאיטי למהיר", "success");
    } finally {
      btn.disabled = false;
    }
  });
  document.getElementById("btn-clear-setlist-queue").addEventListener("click", () => {
    currentPerformance.song_ids = [];
    renderSetlistQueue();
    renderSetlistAvailableSongs();
    schedulePerformanceSave();
    showToast("רשימת השירים בהופעה רוקנה", "info");
  });
  document.getElementById("btn-delete-performance").addEventListener("click", async () => {
    await flushPerformanceSave();
    if (!currentPerformance.id) {
      resetPerformance();
      showPerformanceList();
      return;
    }
    if (!confirm(`האם אתה בטוח שברצונך למחוק את ההופעה "${currentPerformance.title}"?`)) return;
    try {
      const res = await fetch(`/api/performances/${currentPerformance.id}`, { method: "DELETE" });
      if (!res.ok) throw new Error(`HTTP ${res.status}`);
      showToast("ההופעה נמחקה בהצלחה", "success");
      await loadPerformances();
      showPerformanceList();
    } catch (err) {
      showToast("שגיאה במחיקת ההופעה", "error");
    }
  });

  document.getElementById("btn-export-perf-pptx").addEventListener("click", () => exportPerformancePptx());
  document.getElementById("btn-export-perf-video").addEventListener("click", () => exportPerformanceVideo());
  document.getElementById("btn-launch-fullscreen").addEventListener("click", () => launchFullscreenFromSetlist());
}

async function loadPerformances(selectedId = null) {
  try {
    const res = await fetch("/api/performances");
    allPerformances = sortPerformances(await res.json());

    const perf = selectedId && allPerformances.find(p => p.id === selectedId);
    if (perf) {
      loadPerformanceIntoState(perf);
    } else {
      // Default to a clean new empty performance!
      resetPerformance();
    }
  } catch (err) {
    console.error("Error loading performances", err);
  }
}

// Most recent event first (the server's order, newest saved first, breaks ties)
function sortPerformances(list) {
  return [...list].sort((a, b) => (b.date || "").localeCompare(a.date || ""));
}

async function selectPerformance(id) {
  await flushPerformanceSave();
  const perf = allPerformances.find(p => p.id === id);
  if (!perf) return;
  loadPerformanceIntoState(perf);
  showPerformanceEditor();
}

// The setlist page has two views: the list of performances, and the chosen one's editor
function showPerformanceEditor() {
  document.getElementById("perf-list-view").hidden = true;
  document.getElementById("perf-editor-view").hidden = false;
}

function showPerformanceList() {
  document.getElementById("perf-editor-view").hidden = true;
  document.getElementById("perf-list-view").hidden = false;
  renderPerformanceList();
}

function renderPerformanceList() {
  const container = document.getElementById("perf-list");
  if (!container) return;
  const search = (document.getElementById("perf-search")?.value || "").trim().toLowerCase();
  const found = allPerformances.filter(p => !search || (p.title || "").toLowerCase().includes(search) || (p.date || "").includes(search));

  container.innerHTML = "";
  if (found.length === 0) {
    const empty = document.createElement("div");
    empty.className = "perf-list-empty";
    empty.textContent = allPerformances.length === 0 ? "עדיין אין הופעות שמורות." : "לא נמצאו הופעות שמתאימות לחיפוש.";
    container.appendChild(empty);
    return;
  }
  found.forEach(p => {
    const count = Array.isArray(p.song_ids) ? p.song_ids.length : 0;
    const item = document.createElement("button");
    item.type = "button";
    item.className = "perf-item" + (p.id === currentPerformance.id ? " selected" : "");
    item.innerHTML = `
      <span class="perf-item-title">${escapeHtml(p.title || "הופעה")}</span>
      <span class="perf-item-meta">${escapeHtml(p.date || "")} · ${count} שירים</span>
    `;
    item.onclick = () => selectPerformance(p.id);
    container.appendChild(item);
  });
  container.querySelector(".selected")?.scrollIntoView({ block: "nearest" });
}

function performanceColors(perf) {
  const colors = {};
  Object.keys(DEFAULT_PERF_COLORS).forEach(key => {
    const value = perf && perf[key];
    colors[key] = /^#[0-9a-f]{6}$/i.test(value || "") ? value.toLowerCase() : DEFAULT_PERF_COLORS[key];
  });
  return colors;
}

function loadPerformanceIntoState(perf) {
  currentPerformance = {
    id: perf.id,
    title: perf.title || "הופעה",
    date: perf.date || new Date().toISOString().split("T")[0],
    song_ids: Array.isArray(perf.song_ids) ? [...perf.song_ids] : [],
    ...performanceColors(perf)
  };
  document.getElementById("perf-title").value = currentPerformance.title;
  document.getElementById("perf-date").value = currentPerformance.date;
  renderSetlistQueue();
  renderSetlistAvailableSongs();
  renderPerformanceList();
  setPerformanceSaveStatus("saved");
}

function resetPerformance() {
  currentPerformance = {
    id: null,
    title: "הופעה חדשה",
    date: new Date().toISOString().split("T")[0],
    song_ids: [],
    ...DEFAULT_PERF_COLORS
  };
  document.getElementById("perf-title").value = currentPerformance.title;
  document.getElementById("perf-date").value = currentPerformance.date;
  renderSetlistQueue();
  renderSetlistAvailableSongs();
  renderPerformanceList();
  setPerformanceSaveStatus("new");
}

function renderSetlistAvailableSongs() {
  const container = document.getElementById("setlist-available-songs");
  if (!container) return;
  const search = (document.getElementById("setlist-search")?.value || "").toLowerCase();

  const filtered = allSongs.filter(s => {
    return s.title.toLowerCase().includes(search) || (s.artist && s.artist.toLowerCase().includes(search));
  });

  container.innerHTML = "";
  filtered.forEach(song => {
    const isAdded = currentPerformance.song_ids && currentPerformance.song_ids.includes(song.id);
    const addedCount = currentPerformance.song_ids ? currentPerformance.song_ids.filter(id => id === song.id).length : 0;

    const item = document.createElement("div");
    item.className = `row-item ${isAdded ? "is-added" : ""}`;

    item.innerHTML = `
      <div class="row-main">
        <div class="row-title">${escapeHtml(song.title)}${isVideoSong(song) ? `<span class="card-badge small" title="סרטון קריוקי שיובא כמו שהוא">${icon("video")} סרטון</span>` : ""}</div>
        <div class="row-sub">${escapeHtml(song.artist || "")}</div>
      </div>
      <div class="row-actions">
        ${bpmBadgeHtml(song)}
        ${isAdded ? `<span class="row-status">${icon("check")} ${addedCount > 1 ? `${addedCount} פעמים` : "ברשימה"}</span>` : ""}
        <button class="btn btn-secondary btn-sm btn-add-to-set" title="${isAdded ? "הוסף שוב להופעה" : "הוסף להופעה"}">
          ${icon("plus")}<span>${isAdded ? "שוב" : "הוסף"}</span>
        </button>
      </div>
    `;

    setupBpmBadge(item, song);
    item.querySelector(".btn-add-to-set").onclick = () => {
      currentPerformance.song_ids.push(song.id);
      renderSetlistQueue();
      renderSetlistAvailableSongs();
      schedulePerformanceSave();
      showToast(`נוסף להופעה: ${song.title}`, "info");
    };

    container.appendChild(item);
  });
}

function renderSetlistQueue() {
  const container = document.getElementById("perf-songs-list");
  container.innerHTML = "";

  if (!currentPerformance.song_ids) {
    currentPerformance.song_ids = [];
  }

  const selectedSongs = currentPerformance.song_ids.map(id => allSongs.find(s => s.id === id)).filter(Boolean);

  document.getElementById("perf-count").innerText = selectedSongs.length;
  const totalMins = Math.round(selectedSongs.reduce((sum, s) => sum + (s.duration || 0), 0) / 60);
  document.getElementById("perf-duration").innerText = `${totalMins} דק'`;

  if (selectedSongs.length === 0) {
    container.innerHTML = `
      <div class="list-empty">
        הרשימה ריקה. הוסף שירים מהספרייה.
      </div>
    `;
    return;
  }

  selectedSongs.forEach((song, idx) => {
    const row = document.createElement("div");
    row.className = "row-item";

    row.innerHTML = `
      <span class="row-num">${idx + 1}</span>
      <div class="row-main">
        <div class="row-title">${escapeHtml(song.title)}${isVideoSong(song) ? `<span class="card-badge small" title="סרטון קריוקי שיובא כמו שהוא">${icon("video")} סרטון</span>` : ""}</div>
        <div class="row-sub">${escapeHtml(song.artist || "")}</div>
      </div>
      <span class="time-display">${formatTime(song.duration || 0).split(".")[0]}</span>
      <div class="row-actions">
        ${bpmBadgeHtml(song)}
        <button class="icon-btn icon-btn-sm btn-up" ${idx === 0 ? 'disabled' : ''} title="העבר למעלה">${icon("up")}</button>
        <button class="icon-btn icon-btn-sm btn-down" ${idx === selectedSongs.length - 1 ? 'disabled' : ''} title="העבר למטה">${icon("down")}</button>
        <button class="icon-btn icon-btn-sm icon-btn-ghost icon-btn-danger btn-remove" title="הסר מההופעה">${icon("x")}</button>
      </div>
    `;

    setupBpmBadge(row, song);
    row.querySelector(".btn-up").onclick = () => {
      if (idx > 0) {
        const temp = currentPerformance.song_ids[idx];
        currentPerformance.song_ids[idx] = currentPerformance.song_ids[idx - 1];
        currentPerformance.song_ids[idx - 1] = temp;
        renderSetlistQueue();
        renderSetlistAvailableSongs();
        schedulePerformanceSave();
      }
    };

    row.querySelector(".btn-down").onclick = () => {
      if (idx < selectedSongs.length - 1) {
        const temp = currentPerformance.song_ids[idx];
        currentPerformance.song_ids[idx] = currentPerformance.song_ids[idx + 1];
        currentPerformance.song_ids[idx + 1] = temp;
        renderSetlistQueue();
        renderSetlistAvailableSongs();
        schedulePerformanceSave();
      }
    };

    row.querySelector(".btn-remove").onclick = () => {
      currentPerformance.song_ids.splice(idx, 1);
      renderSetlistQueue();
      renderSetlistAvailableSongs();
      schedulePerformanceSave();
    };

    container.appendChild(row);
  });
}

// A performance saves itself: every change schedules a save a moment later, saves run one after another (so a new
// performance gets one id, not two), and a performance that is new and empty is not stored at all
let perfSaveTimer = null;
let perfDirty = false;
let perfSaveChain = Promise.resolve();

function setPerformanceSaveStatus(state) {
  const el = document.getElementById("perf-save-status");
  if (!el) return;
  const texts = {
    new: "הופעה חדשה · תישמר אוטומטית",
    pending: "שומר...",
    saved: "נשמר אוטומטית",
    error: "השמירה נכשלה, ננסה שוב בשינוי הבא"
  };
  el.textContent = texts[state] || "";
  el.classList.toggle("error", state === "error");
}

function schedulePerformanceSave() {
  perfDirty = true;
  setPerformanceSaveStatus("pending");
  clearTimeout(perfSaveTimer);
  perfSaveTimer = setTimeout(() => flushPerformanceSave(), 600);
}

// Saves any pending change now; resolves when everything asked for so far is stored
function flushPerformanceSave() {
  clearTimeout(perfSaveTimer);
  if (perfDirty) {
    perfDirty = false;
    const perf = currentPerformance;
    perfSaveChain = perfSaveChain.then(() => persistPerformance(perf));
  }
  return perfSaveChain;
}

async function persistPerformance(perf) {
  const songIds = perf.song_ids || [];
  if (!perf.id && songIds.length === 0) {
    if (perf === currentPerformance) setPerformanceSaveStatus("new");
    return null;
  }
  const perfData = {
    id: perf.id || undefined,
    title: (perf.title || "").trim() || "ערב שירה",
    date: perf.date,
    song_ids: songIds
  };
  try {
    const res = await fetch("/api/performances", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(perfData)
    });
    if (!res.ok) throw new Error(`HTTP ${res.status}`);
    const saved = await res.json();
    perf.id = saved.id;
    // The stored copy replaces the one in the list (a new performance is added to it)
    const entry = { id: saved.id, title: saved.title, date: saved.date, song_ids: saved.song_ids };
    const at = allPerformances.findIndex(p => p.id === saved.id);
    if (at >= 0) allPerformances[at] = { ...allPerformances[at], ...entry };
    else allPerformances.push(entry);
    allPerformances = sortPerformances(allPerformances);
    renderPerformanceList();
    if (perf === currentPerformance && !perfDirty) setPerformanceSaveStatus("saved");
    return saved;
  } catch (err) {
    console.error("Error saving performance", err);
    if (perf === currentPerformance) setPerformanceSaveStatus("error");
    showToast("שגיאה בשמירת ההופעה", "error");
    return null;
  }
}

// The exports read the performance from disk, so the last change has to be stored first
async function performanceSavedForExport() {
  await flushPerformanceSave();
  if (!currentPerformance.id) {
    showToast("הוסף שירים להופעה לפני הייצוא", "error");
    return false;
  }
  return true;
}

async function exportPerformancePptx() {
  const options = await askPptxOptions();
  if (!options) return;
  if (!(await performanceSavedForExport())) return;
  showToast("מייצר מצגת PowerPoint לכל השירים בהופעה...", "info");
  try {
    const res = await fetch("/api/export/pptx", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ performance_id: currentPerformance.id, ...options })
    });
    const data = await res.json();
    if (data.download_url) {
      await deliverDownload(data, `המצגת נוצרה בהצלחה (${data.song_count} שירים)!`);
    }
  } catch (err) {
    showToast("שגיאה ביצירת המצגת להופעה", "error");
  }
}

async function exportPerformanceVideo() {
  const options = await askVideoOptions();
  if (!options) return;
  if (!(await performanceSavedForExport())) return;
  try {
    const data = await postVideoExport({ performance_id: currentPerformance.id, frame_rate: options.frame_rate }, "מרנדר סרטון לכל שירי ההופעה");
    if (data.download_url) {
      await deliverDownload(data, `סרטון הווידאו של ההופעה נוצר בהצלחה! (${data.song_count} שירים)`);
    } else {
      showToast("שגיאה ביצירת הווידאו: " + (data.detail || "שגיאה"), "error");
    }
  } catch (err) {
    showToast("שגיאה ברינדור סרטון הווידאו של ההופעה", "error");
    console.error(err);
  }
}

// ==================== FULLSCREEN LIVE STAGE & MUSIC PLAYER ====================
let fsSongs = [];
let fsCurrentSongIndex = 0;
let fsCurrentVerseIndex = -1;
let fsAutoSync = true;
let fsAutohideTimer = null;
// Font sizes (px) for the current song on the live stage, fitted to its longest title/verse
let fsSongSizes = { header: 22, title: 60, verse: 51 };

const FS_LINE_HEIGHT = 1.4;
const FS_FIT_SAFETY = 0.95;

// Width of each line at 100px in the given element's font, via canvas (handles Hebrew shaping)
function measureLinesAt100px(el, lines) {
  const ctx = (measureLinesAt100px.canvas ||= document.createElement("canvas")).getContext("2d");
  const style = getComputedStyle(el);
  ctx.font = `${style.fontWeight} 100px ${style.fontFamily}`;
  return lines.map(line => ctx.measureText(line).width / 100);
}

// Largest px size at which every block of lines fits a boxW x boxH box
function fitFontPx(el, blocks, boxW, boxH, lineHeight, maxPx) {
  let size = maxPx;
  blocks.forEach(lines => {
    if (!lines.length) return;
    const widest = Math.max(...measureLinesAt100px(el, lines));
    if (widest > 0) size = Math.min(size, (boxW * FS_FIT_SAFETY) / widest);
    size = Math.min(size, (boxH * FS_FIT_SAFETY) / (lines.length * lineHeight));
  });
  return Math.floor(size);
}

function stageVerseLines(verse) {
  return (verse.text || "").split("\n").map(l => l.trim()).filter(Boolean);
}

function computeStageSizes(song) {
  const stage = document.getElementById("fullscreen-stage");
  const lyricsEl = document.getElementById("fs-lyrics-text");
  const headerEl = document.querySelector("#fullscreen-stage .fs-header");
  const w = stage.clientWidth || window.innerWidth;
  const h = stage.clientHeight || window.innerHeight;
  const verses = song.verses || [];

  // Header: song title + progress label on one line, up to 7% of the screen height
  const progress = `בית ${verses.length} מתוך ${verses.length}`;
  const header = fitFontPx(headerEl, [[`${song.title}      ${progress}`]], w * 0.8, h * 0.07, 1.2, h * 0.07);

  // Lyrics are centered, so keep them clear of the header on top and the footer + player dock below
  const topReserved = 32 + header * 1.2 + 24;
  const bottomReserved = 170;
  const boxW = (w - 96) * 0.9;
  const boxH = h - 2 * Math.max(topReserved, bottomReserved);

  const verse = fitFontPx(lyricsEl, verses.map(stageVerseLines), boxW, boxH, FS_LINE_HEIGHT, h * 0.25);
  const titleLines = song.artist ? [song.title, "", song.artist] : [song.title];
  const title = fitFontPx(lyricsEl, [titleLines], boxW, boxH, FS_LINE_HEIGHT, h * 0.2);
  fsSongSizes = { header, title, verse: Math.max(20, verse) };
  headerEl.style.fontSize = `${header}px`;
}

// A song's colors on the live stage: its own, else the (older) performance's, else the defaults
function applyStageColors(song) {
  const stage = document.getElementById("fullscreen-stage");
  const fallback = performanceColors(currentPerformance);
  const pick = (key) => (song && /^#[0-9a-f]{6}$/i.test(song[key] || "") ? song[key] : fallback[key]);
  stage.style.background = pick("bg_color");
  stage.style.setProperty("--stage-text-color", pick("text_color"));
  stage.style.setProperty("--stage-title-color", pick("title_color"));
}

function setupFullscreenStage() {
  const stage = document.getElementById("fullscreen-stage");
  const audio = document.getElementById("fs-audio");
  const playBtn = document.getElementById("fs-play-btn");
  const prevBtn = document.getElementById("fs-prev-song");
  const nextBtn = document.getElementById("fs-next-song");
  const restartBtn = document.getElementById("fs-restart-song");
  const scrubber = document.getElementById("fs-timeline-scrubber");
  const autoSyncBtn = document.getElementById("fs-toggle-autosync");
  const dock = document.getElementById("fs-player-dock");

  document.getElementById("fs-close-btn").addEventListener("click", () => closeFullscreenStage());

  // Audio Playback Events
  playBtn.addEventListener("click", () => {
    if (audio.paused) {
      audio.play().catch(e => console.warn(e));
    } else {
      audio.pause();
    }
  });

  audio.addEventListener("play", () => {
    setIcon(playBtn, "pause");
  });

  audio.addEventListener("pause", () => {
    setIcon(playBtn, "play");
  });

  prevBtn.addEventListener("click", () => {
    if (fsCurrentSongIndex > 0) {
      loadLiveStageSong(fsCurrentSongIndex - 1);
    }
  });

  nextBtn.addEventListener("click", () => {
    if (fsCurrentSongIndex + 1 < fsSongs.length) {
      loadLiveStageSong(fsCurrentSongIndex + 1);
    }
  });

  restartBtn.addEventListener("click", () => {
    audio.currentTime = 0;
    audio.play().catch(() => {});
  });

  autoSyncBtn.addEventListener("click", () => {
    fsAutoSync = !fsAutoSync;
    document.getElementById("fs-autosync-dot").classList.toggle("on", fsAutoSync);
    document.getElementById("fs-autosync-label").innerText = fsAutoSync ? "סנכרון מוזיקה: פועל" : "סנכרון מוזיקה: כבוי";
    showToast(fsAutoSync ? "סנכרון שקופיות אוטומטי הופעל" : "סנכרון מוזיקה כבוי (מעבר ידני)", "info");
  });

  scrubber.addEventListener("input", () => {
    if (audio.duration) {
      audio.currentTime = (scrubber.value / 100) * audio.duration;
    }
  });

  audio.addEventListener("timeupdate", () => {
    const cur = audio.currentTime;
    const dur = audio.duration || 0;
    document.getElementById("fs-cur-time").innerText = formatTime(cur).split(".")[0];
    document.getElementById("fs-dur-time").innerText = formatTime(dur).split(".")[0];
    if (dur > 0) {
      scrubber.value = (cur / dur) * 100;
    }

    if (fsAutoSync) {
      syncStageSlideToAudio(cur);
    }
  });

  audio.addEventListener("ended", () => {
    if (fsCurrentSongIndex + 1 < fsSongs.length) {
      showToast("השיר הסתיים. עובר לשיר הבא בהופעה...", "info");
      setTimeout(() => {
        loadLiveStageSong(fsCurrentSongIndex + 1);
      }, 1000);
    } else {
      stage.classList.remove("fs-video");
      document.getElementById("fs-lyrics-text").innerText = "סיום ההופעה!\nתודה רבה לכולם!";
      document.getElementById("fs-lyrics-text").style.color = "var(--stage-title-color)";
      document.getElementById("fs-next-preview").innerText = "";
    }
  });

  // Autohide dock on mouse inactivity
  stage.addEventListener("mousemove", () => {
    dock.classList.remove("autohide");
    clearTimeout(fsAutohideTimer);
    fsAutohideTimer = setTimeout(() => {
      dock.classList.add("autohide");
    }, 3500);
  });

  window.addEventListener("resize", () => {
    const song = fsSongs[fsCurrentSongIndex];
    if (!stage.classList.contains("active") || !song) return;
    computeStageSizes(song);
    const lyricsEl = document.getElementById("fs-lyrics-text");
    lyricsEl.style.fontSize = `${fsCurrentVerseIndex === -1 ? fsSongSizes.title : fsSongSizes.verse}px`;
  });

  // Keyboard navigation
  window.addEventListener("keydown", (e) => {
    if (!stage.classList.contains("active")) return;

    if (e.key === "Escape") {
      closeFullscreenStage();
    } else if (e.code === "Space") {
      e.preventDefault();
      if (audio.paused) {
        audio.play().catch(() => {});
      } else {
        audio.pause();
      }
    } else if (e.key === "ArrowRight" || e.key === "PageDown") {
      e.preventDefault();
      advanceLiveStageVerse(1);
    } else if (e.key === "ArrowLeft" || e.key === "PageUp") {
      e.preventDefault();
      advanceLiveStageVerse(-1);
    } else if (e.key === "ArrowDown") {
      e.preventDefault();
      if (fsCurrentSongIndex + 1 < fsSongs.length) loadLiveStageSong(fsCurrentSongIndex + 1);
    } else if (e.key === "ArrowUp") {
      e.preventDefault();
      if (fsCurrentSongIndex > 0) loadLiveStageSong(fsCurrentSongIndex - 1);
    }
  });
}

function launchFullscreenFromSetlist() {
  fsSongs = currentPerformance.song_ids.map(id => allSongs.find(s => s.id === id)).filter(Boolean);
  if (fsSongs.length === 0) {
    showToast("נא להוסיף לפחות שיר אחד להופעה", "error");
    return;
  }

  const stage = document.getElementById("fullscreen-stage");
  stage.classList.add("active");
  if (document.documentElement.requestFullscreen) {
    document.documentElement.requestFullscreen().catch(() => {});
  }

  loadLiveStageSong(0);
}

function loadLiveStageSong(index) {
  if (index < 0 || index >= fsSongs.length) return;
  fsCurrentSongIndex = index;
  const song = fsSongs[index];
  applyStageColors(song);

  const audio = document.getElementById("fs-audio");
  document.getElementById("fs-dock-title").innerText = `${index + 1}. ${song.title}`;
  document.getElementById("fs-dock-artist").innerText = song.artist || "";

  // An imported karaoke video fills the stage as it is; our songs show their title slide and then the lyrics
  const videoSong = isVideoSong(song);
  document.getElementById("fullscreen-stage").classList.toggle("fs-video", videoSong);
  audio.src = videoSong ? `/api/songs/${encodeURIComponent(song.id)}/video` : `/api/songs/${song.id}/audio`;
  audio.load();
  if (videoSong) {
    fsCurrentVerseIndex = -1;
  } else {
    computeStageSizes(song);
    showStageTitleSlide(song);
  }

  // Auto-play audio
  audio.play().catch(e => {
    console.log("Audio autoplay waiting for user interaction:", e);
  });
}

function showStageTitleSlide(song) {
  fsCurrentVerseIndex = -1;
  const titleEl = document.getElementById("fs-song-title");
  const indexEl = document.getElementById("fs-verse-index");
  const lyricsEl = document.getElementById("fs-lyrics-text");
  const nextEl = document.getElementById("fs-next-preview");

  titleEl.innerText = song.title;
  indexEl.innerText = `שיר ${fsCurrentSongIndex + 1} מתוך ${fsSongs.length}`;
  lyricsEl.innerText = song.title + (song.artist ? `\n\n${song.artist}` : "");
  lyricsEl.style.fontSize = `${fsSongSizes.title}px`;
  lyricsEl.style.color = "var(--stage-title-color)";
  lyricsEl.setAttribute("dir", isHebrew(song.title) ? "rtl" : "ltr");

  const firstVerse = (song.verses && song.verses.length > 0) ? song.verses[0] : null;
  if (firstVerse) {
    const firstLine = firstVerse.text.split("\n")[0];
    nextEl.innerText = `הבית הראשון: ${firstLine}`;
  } else {
    nextEl.innerText = "";
  }
}

function syncStageSlideToAudio(curTime) {
  const song = fsSongs[fsCurrentSongIndex];
  if (!song || !song.verses || song.verses.length === 0) return;

  // Find matching verse
  const verseIdx = song.verses.findIndex((v, idx) => {
    const nextV = song.verses[idx + 1];
    const end = nextV ? nextV.start_time : (v.end_time || v.start_time + 6.0);
    return curTime >= v.start_time && curTime <= end;
  });

  if (verseIdx !== -1 && verseIdx !== fsCurrentVerseIndex) {
    displayStageVerse(verseIdx);
  } else if (verseIdx === -1 && curTime < (song.verses[0]?.start_time || 0)) {
    if (fsCurrentVerseIndex !== -1) {
      showStageTitleSlide(song);
    }
  }
}

function displayStageVerse(verseIdx) {
  const song = fsSongs[fsCurrentSongIndex];
  if (!song || !song.verses || !song.verses[verseIdx]) return;

  fsCurrentVerseIndex = verseIdx;
  const verse = song.verses[verseIdx];

  const titleEl = document.getElementById("fs-song-title");
  const indexEl = document.getElementById("fs-verse-index");
  const lyricsEl = document.getElementById("fs-lyrics-text");
  const nextEl = document.getElementById("fs-next-preview");

  titleEl.innerText = song.title;
  indexEl.innerText = `בית ${verseIdx + 1} מתוך ${song.verses.length}`;

  lyricsEl.innerText = stageVerseLines(verse).join("\n");
  lyricsEl.style.fontSize = `${fsSongSizes.verse}px`;
  lyricsEl.style.color = "var(--stage-text-color)";
  lyricsEl.setAttribute("dir", isHebrew(verse.text) ? "rtl" : "ltr");

  if (verseIdx + 1 < song.verses.length) {
    const nextV = song.verses[verseIdx + 1];
    const firstLine = nextV.text.split("\n")[0];
    nextEl.innerText = `(הבא): ${firstLine}`;
  } else {
    if (fsCurrentSongIndex + 1 < fsSongs.length) {
      nextEl.innerText = `(השיר הבא): ${fsSongs[fsCurrentSongIndex + 1].title}`;
    } else {
      nextEl.innerText = "סוף השיר";
    }
  }
}

function advanceLiveStageVerse(direction) {
  const song = fsSongs[fsCurrentSongIndex];
  if (!song || !song.verses || song.verses.length === 0) return;

  const nextIdx = fsCurrentVerseIndex + direction;
  const audio = document.getElementById("fs-audio");

  if (nextIdx >= 0 && nextIdx < song.verses.length) {
    // Jump audio to verse start time and display verse
    audio.currentTime = song.verses[nextIdx].start_time;
    displayStageVerse(nextIdx);
  } else if (nextIdx < 0) {
    audio.currentTime = 0;
    showStageTitleSlide(song);
  } else if (nextIdx >= song.verses.length && direction > 0) {
    if (fsCurrentSongIndex + 1 < fsSongs.length) {
      loadLiveStageSong(fsCurrentSongIndex + 1);
    }
  }
}

function closeFullscreenStage() {
  const stage = document.getElementById("fullscreen-stage");
  stage.classList.remove("active", "fs-video");
  const audio = document.getElementById("fs-audio");
  audio.pause();
  audio.src = "";
  if (document.exitFullscreen) {
    document.exitFullscreen().catch(() => {});
  }
}
