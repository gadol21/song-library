import { sendJson } from "./api.ts";
import { bpmBadgeHtml, setupBpmBadge } from "./bpm.ts";
import { $, $one, icon } from "./dom.ts";
import { setupDragReorder } from "./drag-reorder.ts";
import { askPptxOptions, askVideoOptions, deliverDownload, postVideoExport } from "./exports.ts";
import type { ExportResult } from "./exports.ts";
import { dmyToIso, formatTime, isoToDmy } from "./format.ts";
import { UndoHistory, matchHistoryShortcut } from "./history.ts";
import { html, setHtml } from "./html.ts";
import { DEFAULT_PERF_COLORS } from "./colors.ts";
import { orderByBpm, performanceColors, reorderItem, searchPerformances, searchSongs, sortPerformances, totalMinutes } from "./performances.ts";
import { analyzeSongTiming } from "./song-readiness.ts";
import { isVideoSong } from "./songs.ts";
import { launchFullscreenFromSetlist } from "./stage.ts";
import { app, perfState } from "./state.ts";
import { showToast } from "./toast.ts";
import type { Performance, Song } from "./types.ts";

// The setlist tab: saved performances, and the editor where songs are put in order. A performance saves itself.
let isDraggingQueue = false;
let pendingQueueRender = false;
let currentQueueEntries: { song: Song; songIdIndex: number }[] = [];

function songTimingErrorChip(song: Song) {
  const timing = analyzeSongTiming(song);
  if (!timing.hasBlockingError || !timing.cardErrorText) return "";
  return html`<span class="chip chip-danger" title="${timing.cardErrorText}">${icon("alert")} לא מוכן</span>`;
}

interface PerformanceSnapshot {
  title: string;
  date: string;
  song_ids: string[];
}

const PERF_TRACKED_INPUT_IDS = new Set(["perf-title", "perf-date"]);
const perfHistory = new UndoHistory<PerformanceSnapshot>();

function capturePerformanceSnapshot(): PerformanceSnapshot {
  return {
    title: perfState.current.title,
    date: perfState.current.date,
    song_ids: [...(perfState.current.song_ids || [])],
  };
}

function updatePerfHistoryButtons(): void {
  const undoBtn = document.getElementById("btn-perf-undo") as HTMLButtonElement | null;
  const redoBtn = document.getElementById("btn-perf-redo") as HTMLButtonElement | null;
  if (undoBtn) undoBtn.disabled = !perfHistory.canUndo();
  if (redoBtn) redoBtn.disabled = !perfHistory.canRedo();
}

function resetPerformanceHistory(): void {
  perfHistory.reset(capturePerformanceSnapshot());
  updatePerfHistoryButtons();
}

function recordPerformanceChange(coalesceKey?: string): void {
  perfHistory.push(capturePerformanceSnapshot(), coalesceKey ? { coalesceKey } : undefined);
  updatePerfHistoryButtons();
}

function applyPerformanceSnapshot(snap: PerformanceSnapshot): void {
  perfState.current.title = snap.title;
  perfState.current.date = snap.date;
  perfState.current.song_ids = [...snap.song_ids];
  $("perf-title").value = perfState.current.title;
  $("perf-date").value = isoToDmy(perfState.current.date);
  renderSetlistQueue();
  renderSetlistAvailableSongs();
  schedulePerformanceSave();
  updatePerfHistoryButtons();
}

function undoPerformance(): void {
  const target = perfHistory.undo();
  if (target) applyPerformanceSnapshot(target);
}

function redoPerformance(): void {
  const target = perfHistory.redo();
  if (target) applyPerformanceSnapshot(target);
}

function canHandlePerfShortcut(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) return true;
  if (target.isContentEditable) return false;
  if (target.tagName === "INPUT" || target.tagName === "TEXTAREA") {
    return PERF_TRACKED_INPUT_IDS.has(target.id);
  }
  return true;
}

export function setupSetlist(): void {
  $("setlist-search").addEventListener("input", () => renderSetlistAvailableSongs());
  $("perf-search").addEventListener("input", () => renderPerformanceList());
  $("perf-title").addEventListener("input", (e) => {
    perfState.current.title = (e.target as HTMLInputElement).value;
    recordPerformanceChange("perf-title");
    schedulePerformanceSave();
  });
  $("perf-date").addEventListener("input", (e) => {
    const iso = dmyToIso((e.target as HTMLInputElement).value);
    if (!iso) return; // still typing, or not a date: keep the last good one
    perfState.current.date = iso;
    recordPerformanceChange("perf-date");
    schedulePerformanceSave();
  });
  $("perf-date").addEventListener("blur", () => {
    $("perf-date").value = isoToDmy(perfState.current.date);
  });
  $("btn-perf-undo").addEventListener("click", (e) => {
    (e.currentTarget as HTMLButtonElement).blur();
    undoPerformance();
  });
  $("btn-perf-redo").addEventListener("click", (e) => {
    (e.currentTarget as HTMLButtonElement).blur();
    redoPerformance();
  });
  window.addEventListener("keydown", (e) => {
    if (app.activeTab !== "setlist" || $("perf-editor-view").hidden) return;
    if (document.querySelector(".modal-overlay.active, #fullscreen-stage.active")) return;
    const action = matchHistoryShortcut(e);
    if (!action || !canHandlePerfShortcut(e.target)) return;
    if (action === "undo" && perfHistory.canUndo()) {
      e.preventDefault();
      undoPerformance();
    } else if (action === "redo" && perfHistory.canRedo()) {
      e.preventDefault();
      redoPerformance();
    }
  });
  $("btn-new-performance").addEventListener("click", async () => {
    await flushPerformanceSave();
    resetPerformance();
    showPerformanceEditor();
    showToast("נפתחה הופעה חדשה ונקייה. כעת הוסף שירים מהמאגר.", "info");
  });
  $("btn-back-performances").addEventListener("click", async () => {
    await flushPerformanceSave();
    showPerformanceList();
  });
  // Leaving the page must not lose a change made in the last moment
  document.addEventListener("visibilitychange", () => {
    if (document.visibilityState === "hidden") flushPerformanceSave();
  });
  $("btn-order-by-bpm").addEventListener("click", async (e) => {
    const btn = e.currentTarget as HTMLButtonElement;
    const ids = perfState.current.song_ids || [];
    if (ids.length < 2) return;
    btn.disabled = true;
    try {
      // The tempos are kept in the songs (detected in the background, or corrected by the user): read the current ones
      const bpms: Record<string, number | null | undefined> = {};
      try {
        for (const s of (await (await fetch("/api/songs")).json()) as Song[]) bpms[s.id] = s.bpm;
      } catch (err) {
        for (const s of app.songs) bpms[s.id] = s.bpm;
      }
      perfState.current.song_ids = orderByBpm(ids, bpms);
      renderSetlistQueue();
      renderSetlistAvailableSongs();
      recordPerformanceChange();
      schedulePerformanceSave();
      const missing = ids.filter((id) => typeof bpms[id] !== "number").length;
      showToast(missing ? `הרשימה סודרה לפי BPM (${missing} שירים ללא קצב הועברו לסוף)` : "הרשימה סודרה לפי BPM, מהאיטי למהיר", "success");
    } finally {
      btn.disabled = false;
    }
  });
  $("btn-clear-setlist-queue").addEventListener("click", () => {
    if (!perfState.current.song_ids || perfState.current.song_ids.length === 0) return;
    perfState.current.song_ids = [];
    renderSetlistQueue();
    renderSetlistAvailableSongs();
    recordPerformanceChange();
    schedulePerformanceSave();
    showToast("רשימת השירים בהופעה רוקנה", "info");
  });
  $("btn-delete-performance").addEventListener("click", async () => {
    await flushPerformanceSave();
    if (!perfState.current.id) {
      resetPerformance();
      showPerformanceList();
      return;
    }
    if (!confirm(`האם אתה בטוח שברצונך למחוק את ההופעה "${perfState.current.title}"?`)) return;
    try {
      const res = await fetch(`/api/performances/${perfState.current.id}`, { method: "DELETE" });
      if (!res.ok) throw new Error(`HTTP ${res.status}`);
      showToast("ההופעה נמחקה בהצלחה", "success");
      await loadPerformances();
      showPerformanceList();
    } catch (err) {
      showToast("שגיאה במחיקת ההופעה", "error");
    }
  });

  $("btn-export-perf-pptx").addEventListener("click", () => exportPerformancePptx());
  $("btn-export-perf-video").addEventListener("click", () => exportPerformanceVideo());
  $("btn-launch-fullscreen").addEventListener("click", () => launchFullscreenFromSetlist());

  setupDragReorder($("perf-songs-list"), {
    itemSelector: ".row-item",
    handleSelector: ".drag-handle",
    onLiveOrderChange: (rows, ghost, targetIndex) => {
      rows.forEach((r, i) => {
        const num = r.querySelector(".row-num");
        if (num) num.textContent = String(i + 1);
      });
      const ghostNum = ghost.querySelector(".row-num");
      if (ghostNum) ghostNum.textContent = String(targetIndex + 1);
    },
    onReorder: (fromIdx, toIdx) => {
      const fromEntry = currentQueueEntries[fromIdx];
      const toEntry = currentQueueEntries[toIdx];
      if (!fromEntry || !toEntry) return;
      if (reorderItem(perfState.current.song_ids, fromEntry.songIdIndex, toEntry.songIdIndex)) {
        renderSetlistQueue();
        renderSetlistAvailableSongs();
        schedulePerformanceSave();
      }
    },
    onCancel: () => renderSetlistQueue(),
    onDraggingChange: (dragging) => {
      isDraggingQueue = dragging;
      if (!dragging && pendingQueueRender) {
        pendingQueueRender = false;
        renderSetlistQueue();
      }
    },
  });
}

export async function loadPerformances(selectedId: string | null = null): Promise<void> {
  try {
    const res = await fetch("/api/performances");
    perfState.all = sortPerformances(await res.json());

    const perf = selectedId && perfState.all.find((p) => p.id === selectedId);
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

async function selectPerformance(id: string | null): Promise<void> {
  await flushPerformanceSave();
  const perf = perfState.all.find((p) => p.id === id);
  if (!perf) return;
  loadPerformanceIntoState(perf);
  showPerformanceEditor();
}

// The setlist page has two views: the list of performances, and the chosen one's editor
function showPerformanceEditor(): void {
  $("perf-list-view").hidden = true;
  $("perf-editor-view").hidden = false;
}

function showPerformanceList(): void {
  $("perf-editor-view").hidden = true;
  $("perf-list-view").hidden = false;
  renderPerformanceList();
}

function renderPerformanceList(): void {
  const container = document.getElementById("perf-list");
  if (!container) return;
  const found = searchPerformances(perfState.all, (document.getElementById("perf-search") as HTMLInputElement | null)?.value || "");

  container.innerHTML = "";
  if (found.length === 0) {
    const empty = document.createElement("div");
    empty.className = "perf-list-empty";
    empty.textContent = perfState.all.length === 0 ? "עדיין אין הופעות שמורות." : "לא נמצאו הופעות שמתאימות לחיפוש.";
    container.appendChild(empty);
    return;
  }
  found.forEach((p) => {
    const count = Array.isArray(p.song_ids) ? p.song_ids.length : 0;
    const item = document.createElement("button");
    item.type = "button";
    item.className = "perf-item" + (p.id === perfState.current.id ? " selected" : "");
    setHtml(
      item,
      html`
      <span class="perf-item-title">${p.title || "הופעה"}</span>
      <span class="perf-item-meta">${isoToDmy(p.date || "")} · ${count} שירים</span>
    `,
    );
    item.onclick = () => selectPerformance(p.id);
    container.appendChild(item);
  });
  container.querySelector(".selected")?.scrollIntoView({ block: "nearest" });
}

function loadPerformanceIntoState(perf: Performance): void {
  perfState.current = {
    id: perf.id,
    title: perf.title || "הופעה",
    date: perf.date || new Date().toISOString().split("T")[0]!,
    song_ids: Array.isArray(perf.song_ids) ? [...perf.song_ids] : [],
    ...performanceColors(perf),
  };
  $("perf-title").value = perfState.current.title;
  $("perf-date").value = isoToDmy(perfState.current.date);
  $("perf-songs-list").scrollTop = 0;
  renderSetlistQueue();
  renderSetlistAvailableSongs();
  renderPerformanceList();
  setPerformanceSaveStatus("saved");
  resetPerformanceHistory();
}

function resetPerformance(): void {
  perfState.current = {
    id: null,
    title: "הופעה חדשה",
    date: new Date().toISOString().split("T")[0]!,
    song_ids: [],
    ...DEFAULT_PERF_COLORS,
  };
  $("perf-title").value = perfState.current.title;
  $("perf-date").value = isoToDmy(perfState.current.date);
  $("perf-songs-list").scrollTop = 0;
  renderSetlistQueue();
  renderSetlistAvailableSongs();
  renderPerformanceList();
  setPerformanceSaveStatus("new");
  resetPerformanceHistory();
}

/** A video song's mark next to its title in the lists */
const videoBadge = html`<span class="card-badge small" title="סרטון קריוקי שיובא כמו שהוא">${icon("video")} סרטון</span>`;

export function renderSetlistAvailableSongs(): void {
  const container = document.getElementById("setlist-available-songs");
  if (!container) return;
  const prevScrollTop = container.scrollTop;
  const filtered = searchSongs(app.songs, (document.getElementById("setlist-search") as HTMLInputElement | null)?.value || "");

  container.innerHTML = "";
  filtered.forEach((song) => {
    const isAdded = perfState.current.song_ids && perfState.current.song_ids.includes(song.id);
    const addedCount = perfState.current.song_ids ? perfState.current.song_ids.filter((id) => id === song.id).length : 0;

    const item = document.createElement("div");
    item.className = isAdded ? "row-item is-added" : "row-item";

    setHtml(
      item,
      html`
      <div class="row-main">
        <div class="row-title" title="${song.title}">${song.title}${isVideoSong(song) ? videoBadge : ""}</div>
        ${song.artist ? html`<div class="row-sub" title="${song.artist}">${song.artist}</div>` : ""}
      </div>
      <div class="row-actions">
        ${songTimingErrorChip(song)}
        ${bpmBadgeHtml(song)}
        ${isAdded ? html`<span class="row-status">${icon("check")} ${addedCount > 1 ? `${addedCount} פעמים` : "ברשימה"}</span>` : ""}
        <button class="btn btn-secondary btn-sm btn-add-to-set" title="${isAdded ? "הוסף שוב להופעה" : "הוסף להופעה"}">
          ${icon("plus")}<span>${isAdded ? "שוב" : "הוסף"}</span>
        </button>
      </div>
    `,
    );

    setupBpmBadge(item, song);
    $one(".btn-add-to-set", item).onclick = () => {
      perfState.current.song_ids.push(song.id);
      renderSetlistQueue();
      renderSetlistAvailableSongs();
      recordPerformanceChange();
      schedulePerformanceSave();
      showToast(`נוסף להופעה: ${song.title}`, "info");
    };

    container.appendChild(item);
  });
  container.scrollTop = prevScrollTop;
}

/** The songs of the performance being edited, in order (a song missing from the library is left out) */
export function currentSetlistSongs(): Song[] {
  return perfState.current.song_ids.map((id) => app.songs.find((s) => s.id === id)).filter((s): s is Song => !!s);
}

export function renderSetlistQueue(): void {
  if (isDraggingQueue) {
    pendingQueueRender = true;
    return;
  }

  const container = $("perf-songs-list");
  const prevScrollTop = container.scrollTop;
  container.innerHTML = "";

  if (!perfState.current.song_ids) {
    perfState.current.song_ids = [];
  }

  const entries: { song: Song; songIdIndex: number }[] = [];
  perfState.current.song_ids.forEach((id, songIdIndex) => {
    const song = app.songs.find((s) => s.id === id);
    if (song) entries.push({ song, songIdIndex });
  });
  currentQueueEntries = entries;

  const selectedSongs = entries.map((e) => e.song);

  $("perf-count").innerText = String(selectedSongs.length);
  $("perf-duration").innerText = `${totalMinutes(selectedSongs)} דק'`;

  if (entries.length === 0) {
    setHtml(
      container,
      html`
      <div class="list-empty">
        הרשימה ריקה. הוסף שירים מהספרייה.
      </div>
    `,
    );
    return;
  }

  const changed = () => {
    renderSetlistQueue();
    renderSetlistAvailableSongs();
    recordPerformanceChange();
    schedulePerformanceSave();
  };
  const canDrag = entries.length > 1;
  entries.forEach(({ song, songIdIndex }, idx) => {
    const row = document.createElement("div");
    row.className = canDrag ? "row-item is-draggable" : "row-item";

    setHtml(
      row,
      html`
      <button type="button" class="drag-handle" ${canDrag ? "" : "disabled"} aria-label="גרור לשינוי סדר השיר או השתמש בחצים למעלה ולמטה" title="גרור לשינוי סדר (או חצים למעלה/למטה)">${icon("grip")}</button>
      <span class="row-num">${idx + 1}</span>
      <div class="row-main">
        <span class="row-title" title="${song.title}">${song.title}</span>
        ${song.artist ? html`<span class="row-artist-sep" aria-hidden="true">·</span><span class="row-sub" title="${song.artist}">${song.artist}</span>` : ""}
        ${isVideoSong(song) ? videoBadge : ""}
      </div>
      <span class="time-display">${formatTime(song.duration || 0).split(".")[0]}</span>
      <div class="row-actions">
        ${songTimingErrorChip(song)}
        ${bpmBadgeHtml(song)}
        <button type="button" class="icon-btn icon-btn-sm icon-btn-ghost icon-btn-danger btn-remove" title="הסר מההופעה">${icon("x")}</button>
      </div>
    `,
    );

    setupBpmBadge(row, song);
    const handle = $one<HTMLButtonElement>(".drag-handle", row);
    handle.addEventListener("keydown", (e) => {
      if (e.key !== "ArrowUp" && e.key !== "ArrowDown") return;
      const targetIdx = idx + (e.key === "ArrowUp" ? -1 : 1);
      const targetEntry = entries[targetIdx];
      if (!targetEntry) return;
      e.preventDefault();
      if (reorderItem(perfState.current.song_ids, songIdIndex, targetEntry.songIdIndex)) {
        changed();
        const nextHandle = container.querySelectorAll<HTMLButtonElement>(".drag-handle")[targetIdx];
        nextHandle?.focus();
        nextHandle?.closest(".row-item")?.scrollIntoView({ block: "nearest" });
      }
    });
    $one(".btn-remove", row).onclick = () => {
      perfState.current.song_ids.splice(songIdIndex, 1);
      changed();
    };

    container.appendChild(row);
  });
  container.scrollTop = prevScrollTop;
}

// A performance saves itself: every change schedules a save a moment later, saves run one after another (so a new
// performance gets one id, not two), and a performance that is new and empty is not stored at all
let perfSaveTimer: ReturnType<typeof setTimeout> | undefined;
let perfDirty = false;
let perfSaveChain: Promise<unknown> = Promise.resolve();

type SaveStatus = "new" | "pending" | "saved" | "error";

function setPerformanceSaveStatus(state: SaveStatus): void {
  const el = document.getElementById("perf-save-status");
  if (!el) return;
  const texts: Record<SaveStatus, string> = {
    new: "הופעה חדשה · תישמר אוטומטית",
    pending: "שומר...",
    saved: "נשמר אוטומטית",
    error: "השמירה נכשלה, ננסה שוב בשינוי הבא",
  };
  el.textContent = texts[state] || "";
  el.classList.toggle("error", state === "error");
}

function schedulePerformanceSave(): void {
  perfDirty = true;
  setPerformanceSaveStatus("pending");
  clearTimeout(perfSaveTimer);
  perfSaveTimer = setTimeout(() => flushPerformanceSave(), 600);
}

// Saves any pending change now; resolves when everything asked for so far is stored
function flushPerformanceSave(): Promise<unknown> {
  clearTimeout(perfSaveTimer);
  if (perfDirty) {
    perfDirty = false;
    const perf = perfState.current;
    perfSaveChain = perfSaveChain.then(() => persistPerformance(perf));
  }
  return perfSaveChain;
}

async function persistPerformance(perf: Performance): Promise<Performance | null> {
  const songIds = perf.song_ids || [];
  if (!perf.id && songIds.length === 0) {
    if (perf === perfState.current) setPerformanceSaveStatus("new");
    return null;
  }
  const perfData = {
    id: perf.id || undefined,
    title: (perf.title || "").trim() || "ערב שירה",
    date: perf.date,
    song_ids: songIds,
  };
  try {
    const res = await sendJson("/api/performances", "POST", perfData);
    if (!res.ok) throw new Error(`HTTP ${res.status}`);
    const saved: Performance = await res.json();
    perf.id = saved.id;
    // The stored copy replaces the one in the list (a new performance is added to it)
    const entry = { id: saved.id, title: saved.title, date: saved.date, song_ids: saved.song_ids };
    const at = perfState.all.findIndex((p) => p.id === saved.id);
    if (at >= 0) perfState.all[at] = { ...perfState.all[at]!, ...entry };
    else perfState.all.push(entry);
    perfState.all = sortPerformances(perfState.all);
    renderPerformanceList();
    if (perf === perfState.current && !perfDirty) setPerformanceSaveStatus("saved");
    return saved;
  } catch (err) {
    console.error("Error saving performance", err);
    if (perf === perfState.current) setPerformanceSaveStatus("error");
    showToast("שגיאה בשמירת ההופעה", "error");
    return null;
  }
}

// The exports read the performance from disk, so the last change has to be stored first
async function performanceSavedForExport(): Promise<boolean> {
  await flushPerformanceSave();
  if (!perfState.current.id) {
    showToast("הוסף שירים להופעה לפני הייצוא", "error");
    return false;
  }
  return true;
}

async function exportPerformancePptx(): Promise<void> {
  const options = await askPptxOptions(currentSetlistSongs());
  if (!options) return;
  if (!(await performanceSavedForExport())) return;
  showToast("מייצר מצגת PowerPoint לכל השירים בהופעה...", "info");
  try {
    const res = await sendJson("/api/export/pptx", "POST", { performance_id: perfState.current.id, ...options });
    const data: ExportResult = await res.json();
    if (data.download_url) {
      await deliverDownload(data, `המצגת נוצרה בהצלחה (${data.song_count} שירים)!`);
    }
  } catch (err) {
    showToast("שגיאה ביצירת המצגת להופעה", "error");
  }
}

async function exportPerformanceVideo(): Promise<void> {
  const options = await askVideoOptions();
  if (!options) return;
  if (!(await performanceSavedForExport())) return;
  try {
    const data = await postVideoExport({ performance_id: perfState.current.id, frame_rate: options.frame_rate }, "מרנדר סרטון לכל שירי ההופעה");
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
