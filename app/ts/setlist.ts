import { aiReviewBadgeMeta, countReviewStatuses, isSongUnapproved, matchesReviewFilter } from "./ai-prepare.ts";
import type { ReviewFilter } from "./ai-prepare.ts";
import { sendJson } from "./api.ts";
import { bpmBadgeHtml, setupBpmBadge } from "./bpm.ts";
import { DEFAULT_PERF_COLORS } from "./colors.ts";
import {
  attachSlideHoverPreview,
  bindSlidePreviewTrigger,
  createSlideAutoReorderSession,
  hideSlideHoverPreview,
  openCustomSlideModal,
  renderAvailableSlides,
  setupCustomSlides,
  slideThumbInnerHtml,
} from "./custom-slides.ts";
import { $, $one, icon } from "./dom.ts";
import { setupDragInsert, setupDragReorder } from "./drag-reorder.ts";
import { askPptxOptions, askVideoOptions, deliverDownload, postVideoExport } from "./exports.ts";
import type { ExportResult } from "./exports.ts";
import { dmyToIso, formatClock, formatTime, isoToDmy } from "./format.ts";
import { openNewHidaModal } from "./hida-modal.ts";
import { defaultHidaDifficultyForPerf, hidaSummaryText, resolveHida } from "./hidot.ts";
import { UndoHistory, matchHistoryShortcut } from "./history.ts";
import { html, setHtml } from "./html.ts";
import {
  canLinkNext,
  defaultAutoIncludeItems,
  formatSlideTotalDuration,
  insertItemAtGroup,
  normalizePerformanceItems,
  orderItemsByBpm,
  performanceColors,
  performanceGroups,
  performanceSongIds,
  removePerformanceItem,
  reorderGroup,
  searchPerformances,
  searchSongs,
  slideDurationSeconds,
  sortPerformances,
  toggleLinkNext,
  totalMinutes,
  totalSlideSeconds,
} from "./performances.ts";
import { analyzeSongTiming } from "./song-readiness.ts";
import { isVideoSong } from "./songs.ts";
import { launchFullscreenFromSetlist } from "./stage.ts";
import { app, perfState } from "./state.ts";
import { flushPendingPitch } from "./studio-pitch.ts";
import { flushSongSave, loadSongIntoStudio } from "./studio-song.ts";
import { showToast } from "./toast.ts";
import type { CustomSlide, HidaLevel, Performance, PerformanceItem, Song } from "./types.ts";

// The setlist tab: saved performances, reusable custom slides, interleaved queue with linked groups and per-song hida overrides.
let isDraggingQueue = false;
let pendingQueueRender = false;
let pendingAvailableSongsRender = false;
let pendingAvailableSlidesRender = false;
let activePickerTab: "songs" | "slides" = "songs";
let setlistReviewFilter: ReviewFilter = "all";

type PickerDragPayload = { type: "song"; id: string; title: string } | { type: "slide"; id: string; title: string };

function setDraggingSetlist(dragging: boolean): void {
  if (dragging) hideSlideHoverPreview();
  isDraggingQueue = dragging;
  if (!dragging) {
    if (pendingQueueRender) {
      pendingQueueRender = false;
      renderSetlistQueue();
    }
    if (pendingAvailableSongsRender) {
      pendingAvailableSongsRender = false;
      renderSetlistAvailableSongs();
    }
    if (pendingAvailableSlidesRender) {
      pendingAvailableSlidesRender = false;
      if (activePickerTab === "slides") renderPickerPanel();
    }
  }
}

function songTimingErrorChip(song: Song) {
  const timing = analyzeSongTiming(song);
  if (!timing.hasBlockingError || !timing.cardErrorText) return "";
  return html`<span class="chip chip-danger" title="${timing.cardErrorText}">${icon("alert")} לא מוכן</span>`;
}

function songReviewBadgeChip(song: Song) {
  const badge = aiReviewBadgeMeta(song);
  if (!badge) return "";
  return html`<span class="review-badge review-badge-sm ${badge.cssClass}" title="${badge.tooltip}">${icon(badge.iconName)}<span>${badge.shortLabel}</span></span>`;
}

function renderSetlistReviewFilters(): void {
  const bar = document.getElementById("setlist-review-filters");
  if (!bar) return;
  const counts = countReviewStatuses(app.songs);
  if (activePickerTab !== "songs" || counts.totalUnapproved === 0) {
    if (counts.totalUnapproved === 0) setlistReviewFilter = "all";
    bar.hidden = true;
    setHtml(bar, html``);
    return;
  }
  if (setlistReviewFilter === "needs_review" && counts.needsReview === 0) setlistReviewFilter = "all";
  if (setlistReviewFilter === "needs_attention" && counts.needsAttention === 0) setlistReviewFilter = "all";

  bar.hidden = false;
  setHtml(
    bar,
    html`
      <button type="button" class="review-filter-chip${setlistReviewFilter === "all" ? " active" : ""}" data-review-filter="all">הכל (${app.songs.length})</button>
      ${
        counts.needsReview > 0
          ? html`<button type="button" class="review-filter-chip is-pending${setlistReviewFilter === "needs_review" ? " active" : ""}" data-review-filter="needs_review">${icon("sparkles")}<span>לבדיקה (${counts.needsReview})</span></button>`
          : ""
      }
      ${
        counts.needsAttention > 0
          ? html`<button type="button" class="review-filter-chip is-attention${setlistReviewFilter === "needs_attention" ? " active" : ""}" data-review-filter="needs_attention">${icon("alert")}<span>דורש טיפול (${counts.needsAttention})</span></button>`
          : ""
      }
    `,
  );
  bar.querySelectorAll<HTMLButtonElement>("[data-review-filter]").forEach((btn) => {
    btn.addEventListener("click", () => {
      setlistReviewFilter = (btn.dataset.reviewFilter as ReviewFilter) || "all";
      renderSetlistAvailableSongs();
    });
  });
}

interface PerformanceSnapshot {
  title: string;
  date: string;
  hida_level: HidaLevel;
  items: PerformanceItem[];
}

const PERF_TRACKED_INPUT_IDS = new Set(["perf-title", "perf-date"]);
const perfHistory = new UndoHistory<PerformanceSnapshot>({
  clone: (s) => structuredClone(s),
});

function currentItems(): PerformanceItem[] {
  if (!Array.isArray(perfState.current.items)) {
    perfState.current.items = normalizePerformanceItems(perfState.current);
  }
  return perfState.current.items;
}

function syncSongIdsFromItems(): void {
  perfState.current.song_ids = performanceSongIds(currentItems());
}

function currentHidaLevel(): HidaLevel {
  const lvl = perfState.current.hida_level;
  return lvl === "none" || lvl === "easy" || lvl === "hard" ? lvl : "easy";
}

function capturePerformanceSnapshot(): PerformanceSnapshot {
  return {
    title: perfState.current.title,
    date: perfState.current.date,
    hida_level: currentHidaLevel(),
    items: structuredClone(currentItems()),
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
  perfState.current.hida_level = snap.hida_level;
  perfState.current.items = structuredClone(snap.items);
  syncSongIdsFromItems();
  $("perf-title").value = perfState.current.title;
  $("perf-date").value = isoToDmy(perfState.current.date);
  renderHidaLevelBar();
  renderSetlistQueue();
  renderPickerPanel();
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
  if (target.tagName === "INPUT" || target.tagName === "TEXTAREA" || target.tagName === "SELECT") {
    return PERF_TRACKED_INPUT_IDS.has(target.id);
  }
  return true;
}

function setPickerTab(tab: "songs" | "slides"): void {
  hideSlideHoverPreview();
  activePickerTab = tab;
  const isSongs = tab === "songs";
  $("picker-tab-songs").classList.toggle("active", isSongs);
  $("picker-tab-songs").setAttribute("aria-selected", String(isSongs));
  $("picker-tab-slides").classList.toggle("active", !isSongs);
  $("picker-tab-slides").setAttribute("aria-selected", String(!isSongs));
  $("setlist-available-songs").hidden = !isSongs;
  $("setlist-available-slides").hidden = isSongs;
  $("btn-new-slide").hidden = isSongs;
  $("setlist-search").placeholder = isSongs ? "סינון שירים" : "סינון שקופיות";
  renderSetlistReviewFilters();
  renderPickerPanel();
}

export function renderPickerPanel(): void {
  if (activePickerTab === "songs") {
    renderSetlistAvailableSongs();
  } else {
    if (isDraggingQueue) {
      pendingAvailableSlidesRender = true;
      return;
    }
    const addedSlideIds = new Set(
      currentItems()
        .filter((it): it is Extract<PerformanceItem, { type: "slide" }> => it.type === "slide")
        .map((it) => it.slide_id),
    );
    renderAvailableSlides($("setlist-search").value || "", addedSlideIds, (slide) => {
      currentItems().push({ type: "slide", slide_id: slide.id });
      syncSongIdsFromItems();
      renderSetlistQueue();
      renderPickerPanel();
      recordPerformanceChange();
      schedulePerformanceSave();
      showToast(`נוספה שקופית להופעה: ${slide.title}`, "info");
    });
  }
}

function renderHidaLevelBar(): void {
  const level = currentHidaLevel();
  $("perf-hida-level")
    .querySelectorAll<HTMLButtonElement>(".seg-btn")
    .forEach((btn) => {
      const active = btn.dataset.hidaLevel === level;
      btn.classList.toggle("active", active);
      btn.setAttribute("aria-pressed", String(active));
    });
  const hasOverrides = currentItems().some((it) => it.type === "song" && (it.hida_mode === "none" || it.hida_mode === "specific"));
  $("btn-reset-hida-overrides").hidden = !hasOverrides;
}

export function setupSetlist(): void {
  $("setlist-search").addEventListener("input", () => renderPickerPanel());
  $("perf-search").addEventListener("input", () => renderPerformanceList());
  $("picker-tab-songs").addEventListener("click", () => setPickerTab("songs"));
  $("picker-tab-slides").addEventListener("click", () => setPickerTab("slides"));

  setupCustomSlides(() => {
    renderPickerPanel();
    renderSetlistQueue();
  });

  $("perf-hida-level")
    .querySelectorAll<HTMLButtonElement>(".seg-btn")
    .forEach((btn) => {
      btn.addEventListener("click", () => {
        const next = btn.dataset.hidaLevel as HidaLevel | undefined;
        if (!next || next === perfState.current.hida_level) return;
        perfState.current.hida_level = next;
        renderHidaLevelBar();
        renderSetlistQueue();
        recordPerformanceChange();
        schedulePerformanceSave();
      });
    });

  $("btn-reset-hida-overrides").addEventListener("click", () => {
    for (const it of currentItems()) {
      if (it.type === "song") {
        delete it.hida_mode;
        delete it.hida_id;
      }
    }
    renderHidaLevelBar();
    renderSetlistQueue();
    recordPerformanceChange();
    schedulePerformanceSave();
    showToast("כל הבחירות האישיות אופסו לרמת ההופעה", "info");
  });

  $("perf-title").addEventListener("input", (e) => {
    perfState.current.title = (e.target as HTMLInputElement).value;
    recordPerformanceChange("perf-title");
    schedulePerformanceSave();
  });
  $("perf-date").addEventListener("input", (e) => {
    const iso = dmyToIso((e.target as HTMLInputElement).value);
    if (!iso) return;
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
    const autoCount = currentItems().length;
    showToast(
      autoCount > 0 ? `נפתחה הופעה חדשה עם ${autoCount} שקופיות פתיחה אוטומטיות. כעת הוסף שירים מהמאגר.` : "נפתחה הופעה חדשה ונקייה. כעת הוסף שירים מהמאגר.",
      "info",
    );
  });
  $("btn-back-performances").addEventListener("click", async () => {
    await flushPerformanceSave();
    showPerformanceList();
  });
  document.addEventListener("visibilitychange", () => {
    if (document.visibilityState === "hidden") void flushPerformanceSave();
  });

  $("btn-order-by-bpm").addEventListener("click", async (e) => {
    const btn = e.currentTarget as HTMLButtonElement;
    const items = currentItems();
    const songIds = performanceSongIds(items);
    if (songIds.length < 2) return;
    btn.disabled = true;
    try {
      const bpms: Record<string, number | null | undefined> = {};
      try {
        for (const s of (await (await fetch("/api/songs")).json()) as Song[]) bpms[s.id] = s.bpm;
      } catch {
        for (const s of app.songs) bpms[s.id] = s.bpm;
      }
      perfState.current.items = orderItemsByBpm(items, bpms);
      syncSongIdsFromItems();
      renderSetlistQueue();
      renderPickerPanel();
      recordPerformanceChange();
      schedulePerformanceSave();
      const missing = songIds.filter((id) => typeof bpms[id] !== "number").length;
      showToast(missing ? `הרשימה סודרה לפי BPM (${missing} שירים ללא קצב הועברו לסוף)` : "הרשימה סודרה לפי BPM, מהאיטי למהיר", "success");
    } finally {
      btn.disabled = false;
    }
  });

  $("btn-clear-setlist-queue").addEventListener("click", () => {
    if (currentItems().length === 0) return;
    perfState.current.items = [];
    syncSongIdsFromItems();
    renderHidaLevelBar();
    renderSetlistQueue();
    renderPickerPanel();
    recordPerformanceChange();
    schedulePerformanceSave();
    showToast("רשימת ההופעה רוקנה", "info");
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
    } catch {
      showToast("שגיאה במחיקת ההופעה", "error");
    }
  });

  $("btn-export-perf-pptx").addEventListener("click", () => void exportPerformancePptx());
  $("btn-export-perf-video").addEventListener("click", () => void exportPerformanceVideo());
  $("btn-launch-fullscreen").addEventListener("click", () => launchFullscreenFromSetlist());

  // Drag-and-drop reorders whole linked groups (.queue-group) as single units
  setupDragReorder($("perf-songs-list"), {
    itemSelector: ".queue-group",
    handleSelector: ".group-drag-handle",
    onLiveOrderChange: (groups, ghost, targetIndex) => {
      let n = 0;
      groups.forEach((groupEl, idx) => {
        const nums = groupEl.querySelectorAll<HTMLElement>(".row-num");
        const ghostNums = idx === targetIndex ? ghost.querySelectorAll<HTMLElement>(".row-num") : null;
        nums.forEach((numEl, i) => {
          n++;
          const label = String(n);
          numEl.textContent = label;
          if (ghostNums?.[i]) ghostNums[i]!.textContent = label;
        });
      });
    },
    onReorder: (fromGroupIdx, toGroupIdx) => {
      if (reorderGroup(currentItems(), fromGroupIdx, toGroupIdx)) {
        syncSongIdsFromItems();
        renderSetlistQueue();
        renderPickerPanel();
        recordPerformanceChange();
        schedulePerformanceSave();
      }
    },
    onCancel: () => renderSetlistQueue(),
    onDraggingChange: setDraggingSetlist,
  });

  // Drag-and-drop inserts a song or custom slide from the picker into a specific slot in the performance queue
  setupDragInsert<PickerDragPayload>($("perf-songs-list"), {
    sourceContainers: [$("setlist-available-songs"), $("setlist-available-slides")],
    sourceItemSelector: ".row-item.is-draggable",
    sourceHandleSelector: ".picker-drag-handle",
    targetItemSelector: ".queue-group",
    getPayload: (row) => {
      if (row.dataset.dragType === "song" && row.dataset.songId) {
        const song = app.songs.find((s) => s.id === row.dataset.songId);
        return song ? { type: "song", id: song.id, title: song.title } : null;
      }
      if (row.dataset.dragType === "slide" && row.dataset.slideId) {
        const slide = app.slides.find((s) => s.id === row.dataset.slideId);
        return slide ? { type: "slide", id: slide.id, title: slide.title } : null;
      }
      return null;
    },
    createPlaceholder: (payload) => {
      const placeholder = document.createElement("div");
      placeholder.className = "queue-group is-insert-placeholder";
      placeholder.setAttribute("aria-hidden", "true");
      setHtml(
        placeholder,
        html`
        <div class="queue-group-rows">
          <div class="row-item insert-placeholder-row">
            <span class="row-num"></span>
            <div class="row-main">
              <span class="row-title">${payload.title}</span>
              ${payload.type === "slide" ? html`<span class="mini-badge mini-badge-slide">שקופית</span>` : ""}
            </div>
            <span class="insert-placeholder-hint">שחרר כאן</span>
          </div>
        </div>
      `,
      );
      return placeholder;
    },
    createLocalSession: (payload, sourceRow, sourceContainer) => {
      if (payload.type !== "slide" || sourceContainer.id !== "setlist-available-slides") return null;
      return createSlideAutoReorderSession(payload.id, payload.title, sourceRow, sourceContainer);
    },
    onLiveTargetChange: (groups) => {
      let n = 0;
      groups.forEach((groupEl) => {
        groupEl.querySelectorAll<HTMLElement>(".row-num").forEach((numEl) => {
          n++;
          numEl.textContent = String(n);
        });
      });
    },
    onDrop: (payload, targetGroupIdx) => {
      const newItem: PerformanceItem = payload.type === "song" ? { type: "song", song_id: payload.id } : { type: "slide", slide_id: payload.id };
      insertItemAtGroup(currentItems(), newItem, targetGroupIdx);
      syncSongIdsFromItems();
      renderHidaLevelBar();
      renderSetlistQueue();
      renderPickerPanel();
      recordPerformanceChange();
      schedulePerformanceSave();
      showToast(payload.type === "song" ? `נוסף להופעה: ${payload.title}` : `נוספה שקופית להופעה: ${payload.title}`, "info");
    },
    onDraggingChange: setDraggingSetlist,
  });
}

/** Refresh the saved performances list in the background without disturbing an open editor. */
export async function refreshPerformancesList(): Promise<void> {
  try {
    const res = await fetch("/api/performances");
    if (!res.ok) return;
    perfState.all = sortPerformances(await res.json());
    renderPerformanceList();
  } catch {
    // Non-fatal background sync
  }
}

export async function loadPerformances(selectedId: string | null = null): Promise<void> {
  try {
    const res = await fetch("/api/performances");
    perfState.all = sortPerformances(await res.json());

    const perf = selectedId && perfState.all.find((p) => p.id === selectedId);
    if (perf) {
      loadPerformanceIntoState(perf);
    } else {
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
    const items = normalizePerformanceItems(p);
    const songCount = performanceSongIds(items).length;
    const slideCount = items.length - songCount;
    const item = document.createElement("button");
    item.type = "button";
    item.className = "perf-item" + (p.id === perfState.current.id ? " selected" : "");
    setHtml(
      item,
      html`
      <span class="perf-item-title">${p.title || "הופעה"}</span>
      <span class="perf-item-meta">${isoToDmy(p.date || "")} · ${songCount} שירים${slideCount > 0 ? ` · ${slideCount} שקופיות` : ""}</span>
    `,
    );
    item.onclick = () => void selectPerformance(p.id);
    container.appendChild(item);
  });
  container.querySelector(".selected")?.scrollIntoView({ block: "nearest" });
}

function loadPerformanceIntoState(perf: Performance): void {
  const items = normalizePerformanceItems(perf);
  // Existing legacy performances without `hida_level` default to "none" so they keep their original behavior
  const level: HidaLevel = perf.hida_level === "none" || perf.hida_level === "easy" || perf.hida_level === "hard" ? perf.hida_level : "none";
  perfState.current = {
    id: perf.id,
    title: perf.title || "הופעה",
    date: perf.date || new Date().toISOString().split("T")[0]!,
    hida_level: level,
    items,
    song_ids: performanceSongIds(items),
    ...performanceColors(perf),
  };
  $("perf-title").value = perfState.current.title;
  $("perf-date").value = isoToDmy(perfState.current.date);
  $("perf-songs-list").scrollTop = 0;
  renderHidaLevelBar();
  renderSetlistQueue();
  renderPickerPanel();
  renderPerformanceList();
  setPerformanceSaveStatus("saved");
  resetPerformanceHistory();
}

function resetPerformance(): void {
  const autoItems = defaultAutoIncludeItems(app.slides);
  perfState.current = {
    id: null,
    title: "הופעה חדשה",
    date: new Date().toISOString().split("T")[0]!,
    hida_level: "easy",
    items: autoItems,
    song_ids: [],
    ...DEFAULT_PERF_COLORS,
  };
  $("perf-title").value = perfState.current.title;
  $("perf-date").value = isoToDmy(perfState.current.date);
  $("perf-songs-list").scrollTop = 0;
  renderHidaLevelBar();
  renderSetlistQueue();
  renderPickerPanel();
  renderPerformanceList();
  setPerformanceSaveStatus("new");
  resetPerformanceHistory();
}

const videoBadge = html`<span class="card-badge small" title="סרטון קריוקי שיובא כמו שהוא">${icon("video")} סרטון</span>`;

async function editSongFromSetlist(song: Song): Promise<void> {
  await flushPerformanceSave();
  await flushPendingPitch();
  await flushSongSave();
  const latest = app.songs.find((s) => s.id === song.id) || song;
  loadSongIntoStudio(latest, { returnTab: "setlist" });
}

export function renderSetlistAvailableSongs(): void {
  if (isDraggingQueue) {
    pendingAvailableSongsRender = true;
    return;
  }
  renderSetlistReviewFilters();
  const container = document.getElementById("setlist-available-songs");
  if (!container) return;
  const prevScrollTop = container.scrollTop;
  const filtered = searchSongs(app.songs, (document.getElementById("setlist-search") as HTMLInputElement | null)?.value || "").filter((s) =>
    matchesReviewFilter(s, setlistReviewFilter),
  );
  const idsInSet = performanceSongIds(currentItems());

  container.innerHTML = "";
  filtered.forEach((song) => {
    const addedCount = idsInSet.filter((id) => id === song.id).length;
    const isAdded = addedCount > 0;
    const hidaCount = song.hidot?.length || 0;

    const item = document.createElement("div");
    item.className = isAdded ? "row-item is-draggable is-added" : "row-item is-draggable";
    item.dataset.dragType = "song";
    item.dataset.songId = song.id;

    setHtml(
      item,
      html`
      <span class="drag-handle picker-drag-handle" aria-hidden="true" title="גרור להופעה">${icon("grip")}</span>
      <div class="row-main">
        <div class="row-title" title="${song.title}">${song.title}${isVideoSong(song) ? videoBadge : ""}${hidaCount > 0 ? html`<span class="mini-badge mini-badge-hida" title="${hidaCount} חידות">${icon("help")} ${hidaCount}</span>` : ""}</div>
        ${song.artist ? html`<div class="row-sub" title="${song.artist}">${song.artist}</div>` : ""}
      </div>
      <div class="row-actions">
        ${songReviewBadgeChip(song)}
        ${songTimingErrorChip(song)}
        ${bpmBadgeHtml(song)}
        ${isAdded ? html`<span class="row-status">${icon("check")} ${addedCount > 1 ? `${addedCount} פעמים` : "ברשימה"}</span>` : ""}
        <button type="button" class="icon-btn icon-btn-sm icon-btn-ghost btn-edit-song" title="${isVideoSong(song) ? "ערוך פרטים וחידות באולפן" : "ערוך שיר באולפן"}" aria-label="ערוך את השיר ${song.title}">${icon("edit")}</button>
        <button class="btn btn-secondary btn-sm btn-add-to-set" title="${isAdded ? "הוסף שוב להופעה" : "הוסף להופעה"}">
          ${icon("plus")}<span>${isAdded ? "שוב" : "הוסף"}</span>
        </button>
      </div>
    `,
    );

    setupBpmBadge(item, song);
    $one(".btn-edit-song", item).addEventListener("click", () => void editSongFromSetlist(song));
    $one(".btn-add-to-set", item).onclick = () => {
      currentItems().push({ type: "song", song_id: song.id });
      syncSongIdsFromItems();
      renderSetlistQueue();
      renderPickerPanel();
      recordPerformanceChange();
      schedulePerformanceSave();
      showToast(`נוסף להופעה: ${song.title}`, "info");
    };

    container.appendChild(item);
  });
  container.scrollTop = prevScrollTop;
}

/** The songs of the performance being edited, in order */
export function currentSetlistSongs(): Song[] {
  return performanceSongIds(currentItems())
    .map((id) => app.songs.find((s) => s.id === id))
    .filter((s): s is Song => !!s);
}

/** Full interleaved items and global hida level for Live Stage */
export function currentSetlistPlan(): { items: PerformanceItem[]; hidaLevel: HidaLevel } {
  return { items: structuredClone(currentItems()), hidaLevel: currentHidaLevel() };
}

const ADD_HIDA_OPTION_VALUE = "__add__";

function buildHidaSelectHtml(song: Song, item: Extract<PerformanceItem, { type: "song" }>, perfLevel: HidaLevel) {
  const hidot = song.hidot || [];
  if (hidot.length === 0) {
    return html`<button type="button" class="btn btn-ghost btn-sm row-hida-add-btn" title="הוסף חידה ראשונה לשיר זה" aria-label="הוסף חידה לשיר ${song.title}">${icon("plus")}<span>הוסף חידה</span></button>`;
  }
  const mode = item.hida_mode || "inherit";
  const hasSpecific = mode === "specific" && !!item.hida_id && hidot.some((h) => h.id === item.hida_id);
  const currentVal = mode === "none" ? "none" : hasSpecific ? `id:${item.hida_id}` : "inherit";
  const resolvedDefault = resolveHida(song, perfLevel, "inherit");
  let inheritLabel = "ללא חידה (ברירת מחדל)";
  if (resolvedDefault) {
    const resolvedDiff = resolvedDefault.difficulty === "hard" ? "קשה" : "קלה";
    inheritLabel = `חידה ${resolvedDiff} (ברירת מחדל)`;
  }
  const isOverride = mode === "none" || hasSpecific;
  const resolvedNow = resolveHida(song, perfLevel, item.hida_mode, item.hida_id);
  const titleAttr = resolvedNow ? `חידה מוצגת: ${hidaSummaryText(resolvedNow, 80)}` : "לא תוצג חידה לפני שיר זה";

  return html`<select class="row-hida-select${isOverride ? " is-override" : ""}${resolvedNow ? " has-active-hida" : ""}" title="${titleAttr}" aria-label="בחירת חידה לשיר ${song.title}">
    <option value="inherit"${currentVal === "inherit" ? " selected" : ""}>${inheritLabel}</option>
    <option value="none"${currentVal === "none" ? " selected" : ""}>ללא חידה</option>
    ${hidot.map((h) => html`<option value="id:${h.id}"${currentVal === `id:${h.id}` ? " selected" : ""}>${hidaSummaryText(h, 34)}</option>`)}
    <option value="${ADD_HIDA_OPTION_VALUE}">+ הוסף חידה חדשה…</option>
  </select>`;
}

function createLinkConnector(linked: boolean, onToggle: () => void): HTMLElement {
  const wrap = document.createElement("div");
  wrap.className = linked ? "queue-link-seam is-linked" : "queue-link-seam";
  setHtml(
    wrap,
    html`<button type="button" class="queue-link-btn${linked ? " active" : ""}" aria-label="${linked ? "נתק חיבור" : "חבר לשורה הבאה"}" title="${
      linked ? "נתק חיבור (השקופית לא תזוז יותר יחד בסידור וגרירה)" : "חבר לשורה הבאה (יזוזו יחד בגרירה ובסידור לפי BPM)"
    }">${icon("link")}</button>`,
  );
  $one(".queue-link-btn", wrap).addEventListener("click", (e) => {
    e.stopPropagation();
    onToggle();
  });
  return wrap;
}

export function renderSetlistQueue(): void {
  if (isDraggingQueue) {
    pendingQueueRender = true;
    return;
  }

  hideSlideHoverPreview();
  const container = $("perf-songs-list");
  const prevScrollTop = container.scrollTop;
  container.innerHTML = "";

  const items = currentItems();
  const perfLevel = currentHidaLevel();
  const songsMap = new Map(app.songs.map((s) => [s.id, s]));
  const slidesMap = new Map(app.slides.map((s) => [s.id, s]));

  // Only show items that exist in songs/slides libraries
  const selectedSongs: Song[] = [];
  const selectedSlides: CustomSlide[] = [];
  for (const it of items) {
    if (it.type === "song") {
      const s = songsMap.get(it.song_id);
      if (s) selectedSongs.push(s);
    } else {
      const sl = slidesMap.get(it.slide_id);
      if (sl) selectedSlides.push(sl);
    }
  }
  const slideCount = selectedSlides.length;
  const songsTotalSec = selectedSongs.reduce((sum, s) => sum + (s.duration || 0), 0);
  const slideTotalSec = totalSlideSeconds(selectedSlides);
  const hasSlideTime = slideTotalSec > 0;

  $("perf-count").innerText = slideCount > 0 ? `${selectedSongs.length} (+${slideCount} שקופיות)` : String(selectedSongs.length);
  $("perf-duration").innerText = `${totalMinutes(selectedSongs)} דק'`;
  $("perf-duration-stat").title = songsTotalSec > 0 ? `זמן שירים: ${formatClock(songsTotalSec)}` : "זמן שירים";
  $("perf-duration-songs-label").hidden = !hasSlideTime;
  $("perf-slide-duration-sep").hidden = !hasSlideTime;
  $("perf-slide-duration-stat").hidden = !hasSlideTime;
  if (hasSlideTime) {
    $("perf-slide-duration").innerText = formatSlideTotalDuration(slideTotalSec);
    $("perf-slide-duration-stat").title = `זמן שקופיות: ${formatClock(slideTotalSec)}`;
  }

  const unapprovedInQueue = selectedSongs.filter(isSongUnapproved);
  const uniqueUnapproved = new Map(unapprovedInQueue.map((s) => [s.id, s]));
  const warnBanner = $("perf-unapproved-warning");
  if (uniqueUnapproved.size > 0) {
    const attentionCount = [...uniqueUnapproved.values()].filter((s) => s.ai_review_status === "needs_attention").length;
    const msg =
      uniqueUnapproved.size === 1
        ? `שיר אחד ברשימה הוכן ע"י AI ועדיין לא אושר באולפן`
        : `${uniqueUnapproved.size} שירים ברשימה הוכנו ע"י AI ועדיין לא אושרו באולפן`;
    const sub = attentionCount > 0 ? ` (${attentionCount} דורש טיפול ידני)` : "";
    warnBanner.hidden = false;
    setHtml(
      warnBanner,
      html`${icon("alert")}<span><strong>שימו לב:</strong> ${msg}${sub}. אפשר להמשיך לערוך ולייצא, ומומלץ לאשר אותם באולפן לפני ההופעה.</span>`,
    );
  } else {
    warnBanner.hidden = true;
    setHtml(warnBanner, html``);
  }

  if (items.length === 0) {
    setHtml(container, html`<div class="list-empty">הרשימה ריקה. גרור או הוסף שירים ושקופיות מותאמות מהפאנל משמאל.</div>`);
    return;
  }

  const changed = () => {
    syncSongIdsFromItems();
    renderHidaLevelBar();
    renderSetlistQueue();
    renderPickerPanel();
    recordPerformanceChange();
    schedulePerformanceSave();
  };

  const groups = performanceGroups(items);
  const canDrag = groups.length > 1;
  let displayNum = 0;

  groups.forEach((group, groupIdx) => {
    const groupEl = document.createElement("div");
    const isLinkedGroup = group.items.length > 1;
    groupEl.className = `queue-group${isLinkedGroup ? " is-linked-group" : ""}${canDrag ? " is-draggable" : ""}`;

    const handleCol = document.createElement("button");
    handleCol.type = "button";
    handleCol.className = "drag-handle group-drag-handle";
    if (!canDrag) handleCol.disabled = true;
    handleCol.setAttribute("aria-label", isLinkedGroup ? "גרור לשינוי סדר הקבוצה המחוברת או השתמש בחצים" : "גרור לשינוי סדר או השתמש בחצים");
    handleCol.title = isLinkedGroup ? "גרור את כל הקבוצה המחוברת יחד (או חצים למעלה/למטה)" : "גרור לשינוי סדר (או חצים למעלה/למטה)";
    setHtml(handleCol, icon("grip"));
    handleCol.addEventListener("keydown", (e) => {
      if (e.key !== "ArrowUp" && e.key !== "ArrowDown") return;
      const targetIdx = groupIdx + (e.key === "ArrowUp" ? -1 : 1);
      if (targetIdx < 0 || targetIdx >= groups.length) return;
      e.preventDefault();
      if (reorderGroup(items, groupIdx, targetIdx)) {
        changed();
        const nextHandle = container.querySelectorAll<HTMLButtonElement>(".group-drag-handle")[targetIdx];
        nextHandle?.focus();
        nextHandle?.closest(".queue-group")?.scrollIntoView({ block: "nearest" });
      }
    });

    const rowsCol = document.createElement("div");
    rowsCol.className = "queue-group-rows";

    group.items.forEach((it, offset) => {
      const itemIdx = group.start + offset;
      displayNum++;

      if (it.type === "song") {
        const song = songsMap.get(it.song_id);
        if (!song) return;
        const row = document.createElement("div");
        row.className = "row-item queue-song-row";
        setHtml(
          row,
          html`
          <span class="row-num">${displayNum}</span>
          <div class="row-main">
            <span class="row-title" title="${song.title}">${song.title}</span>
            ${song.artist ? html`<span class="row-artist-sep" aria-hidden="true">·</span><span class="row-sub" title="${song.artist}">${song.artist}</span>` : ""}
            ${isVideoSong(song) ? videoBadge : ""}
          </div>
          <div class="row-hida-cell">${buildHidaSelectHtml(song, it, perfLevel)}</div>
          <span class="time-display" dir="ltr">${formatTime(song.duration || 0).split(".")[0]}</span>
          <div class="row-actions">
            ${songReviewBadgeChip(song)}
            ${songTimingErrorChip(song)}
            ${bpmBadgeHtml(song)}
            <button type="button" class="icon-btn icon-btn-sm icon-btn-ghost btn-edit-song" title="${isVideoSong(song) ? "ערוך פרטים וחידות באולפן" : "ערוך שיר באולפן"}" aria-label="ערוך את השיר ${song.title}">${icon("edit")}</button>
            <button type="button" class="icon-btn icon-btn-sm icon-btn-ghost icon-btn-danger btn-remove" title="הסר מההופעה">${icon("x")}</button>
          </div>
        `,
        );
        setupBpmBadge(row, song);
        $one(".btn-edit-song", row).addEventListener("click", () => void editSongFromSetlist(song));
        const openCreateHida = () => {
          openNewHidaModal(song, defaultHidaDifficultyForPerf(perfLevel), (_saved, newHida) => {
            it.hida_mode = "specific";
            it.hida_id = newHida.id;
            changed();
          });
        };
        const hidaAddBtn = row.querySelector<HTMLButtonElement>(".row-hida-add-btn");
        if (hidaAddBtn) {
          hidaAddBtn.addEventListener("click", openCreateHida);
        }
        const hidaSelect = row.querySelector<HTMLSelectElement>(".row-hida-select");
        if (hidaSelect) {
          let prevVal = hidaSelect.value;
          hidaSelect.addEventListener("change", () => {
            const val = hidaSelect.value;
            if (val === ADD_HIDA_OPTION_VALUE) {
              hidaSelect.value = prevVal;
              openCreateHida();
              return;
            }
            prevVal = val;
            if (val === "inherit") {
              delete it.hida_mode;
              delete it.hida_id;
            } else if (val === "none") {
              it.hida_mode = "none";
              delete it.hida_id;
            } else if (val.startsWith("id:")) {
              it.hida_mode = "specific";
              it.hida_id = val.slice(3);
            }
            changed();
          });
        }
        $one(".btn-remove", row).onclick = () => {
          if (removePerformanceItem(items, itemIdx)) changed();
        };
        rowsCol.appendChild(row);
      } else {
        const slide: CustomSlide | undefined = slidesMap.get(it.slide_id);
        const slideDur = slideDurationSeconds(slide);
        const hasMediaDuration = !!(slide && typeof slide.duration === "number" && Number.isFinite(slide.duration) && slide.duration > 0);
        const slideDurText = slideDur !== null ? formatTime(slideDur).split(".")[0]! : "—";
        const slideDurTitle = hasMediaDuration
          ? slide!.kind === "video"
            ? "אורך הסרטון"
            : "אורך השמע"
          : slideDur !== null
            ? "משך הצגה בייצוא MP4"
            : "שקופית סטטית (ללא משך מוגדר)";
        const row = document.createElement("div");
        row.className = "row-item queue-slide-row";
        setHtml(
          row,
          html`
          <span class="row-num">${displayNum}</span>
          <div class="slide-thumb slide-thumb-sm">
            ${slideThumbInnerHtml(slide)}
          </div>
          <div class="row-main">
            <span class="row-title" title="${slide ? slide.title : "שקופית חסרה"}">${slide ? slide.title : "שקופית שנמחקה"}</span>
            <span class="mini-badge mini-badge-slide">שקופית</span>
            ${slide?.has_audio ? html`<span class="mini-badge">${icon("music")} שמע</span>` : ""}
            ${slide?.kind === "video" ? html`<span class="mini-badge">${icon("video")} סרטון</span>` : ""}
            ${
              slide && (slide.has_audio || slide.kind === "video")
                ? html`<span class="mini-badge">${icon(slide.media_end === "loop" ? "repeat" : "next")} ${slide.media_end === "loop" ? "לולאה" : "אוטומטי"}</span>`
                : ""
            }
          </div>
          <span class="time-display${slideDur === null ? " time-display-empty" : ""}" dir="ltr" title="${slideDurTitle}">${slideDurText}</span>
          <div class="row-actions">
            ${slide ? html`<button type="button" class="icon-btn icon-btn-sm icon-btn-ghost btn-edit-slide" title="ערוך שקופית">${icon("edit")}</button>` : ""}
            <button type="button" class="icon-btn icon-btn-sm icon-btn-ghost icon-btn-danger btn-remove" title="הסר מההופעה">${icon("x")}</button>
          </div>
        `,
        );
        if (slide) {
          const thumbEl = $one(".slide-thumb", row);
          const mainEl = $one(".row-main", row);
          bindSlidePreviewTrigger(thumbEl, slide);
          bindSlidePreviewTrigger(mainEl, slide);
          attachSlideHoverPreview(thumbEl, slide);
          row.querySelector(".btn-edit-slide")?.addEventListener("click", () => openCustomSlideModal(slide));
        }
        $one(".btn-remove", row).onclick = () => {
          if (removePerformanceItem(items, itemIdx)) changed();
        };
        rowsCol.appendChild(row);
      }

      // Internal linked seam inside a group
      if (offset < group.items.length - 1) {
        rowsCol.appendChild(
          createLinkConnector(true, () => {
            if (toggleLinkNext(items, itemIdx)) changed();
          }),
        );
      }
    });

    groupEl.appendChild(handleCol);
    groupEl.appendChild(rowsCol);
    container.appendChild(groupEl);

    // Optional unlinked seam between this group and the next group (only when linking is valid!)
    if (groupIdx < groups.length - 1 && canLinkNext(items, group.end)) {
      const boundaryIdx = group.end;
      container.appendChild(
        createLinkConnector(false, () => {
          if (toggleLinkNext(items, boundaryIdx)) changed();
        }),
      );
    }
  });

  container.scrollTop = prevScrollTop;
}

// Autosave machinery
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
  perfSaveTimer = setTimeout(() => void flushPerformanceSave(), 600);
}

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
  const items = normalizePerformanceItems(perf);
  const songIds = performanceSongIds(items);
  if (!perf.id && items.length === 0) {
    if (perf === perfState.current) setPerformanceSaveStatus("new");
    return null;
  }
  const perfData = {
    id: perf.id || undefined,
    title: (perf.title || "").trim() || "ערב שירה",
    date: perf.date,
    hida_level: perf.hida_level || "easy",
    items,
    song_ids: songIds,
  };
  try {
    const res = await sendJson("/api/performances", "POST", perfData);
    if (!res.ok) throw new Error(`HTTP ${res.status}`);
    const saved: Performance = await res.json();
    perf.id = saved.id;
    const entry: Performance = {
      id: saved.id,
      title: saved.title,
      date: saved.date,
      hida_level: saved.hida_level,
      items: saved.items,
      song_ids: saved.song_ids,
    };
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

async function performanceSavedForExport(): Promise<boolean> {
  if (!perfState.current.id && currentItems().length > 0) {
    // Ensure a brand-new performance that has auto-included slides gets saved too
    perfDirty = true;
  }
  await flushPerformanceSave();
  if (!perfState.current.id) {
    showToast("הוסף שירים או שקופיות להופעה לפני הייצוא", "error");
    return false;
  }
  return true;
}

async function exportPerformancePptx(): Promise<void> {
  const options = await askPptxOptions(currentSetlistSongs());
  if (!options) return;
  if (!(await performanceSavedForExport())) return;
  showToast("מייצר מצגת PowerPoint להופעה...", "info");
  try {
    const res = await sendJson("/api/export/pptx", "POST", { performance_id: perfState.current.id, ...options });
    const data: ExportResult = await res.json();
    if (data.download_url) {
      await deliverDownload(data, `המצגת נוצרה בהצלחה (${data.song_count} שירים)!`);
    }
  } catch {
    showToast("שגיאה ביצירת המצגת להופעה", "error");
  }
}

async function exportPerformanceVideo(): Promise<void> {
  const options = await askVideoOptions(true, currentSetlistSongs());
  if (!options) return;
  if (!(await performanceSavedForExport())) return;
  try {
    const data = await postVideoExport(
      {
        performance_id: perfState.current.id,
        frame_rate: options.frame_rate,
        hida_question_sec: options.hida_question_sec,
        hida_answer_sec: options.hida_answer_sec,
        custom_slide_sec: options.custom_slide_sec,
      },
      "מרנדר סרטון לכל ההופעה",
    );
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
