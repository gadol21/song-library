// Right-edge icon rail, dismissible slide-over drawer, and topbar overflow menu for the DAW Studio.

import { $ } from "./dom.ts";
import { hasPitchShift } from "./pitch.ts";
import { app, studio } from "./state.ts";
import { studioHasKaraoke, studioHasPlayableAudio, studioHasSinger } from "./studio-audio.ts";
import { cutToSave } from "./studio-cut.ts";
import { computeRailStatus, recommendedInitialDrawer } from "./timeline.ts";
import type { RailDotKind, StudioDrawerId } from "./timeline.ts";

const DRAWER_TITLES: Record<StudioDrawerId, string> = {
  audio: "שמע והקלטה",
  lyrics: "מילות השיר",
  theme: "עיצוב השיר",
  hidot: "חידות לקהל",
  tools: "טון וחיתוך שמע",
};

const DRAWER_IDS: readonly StudioDrawerId[] = ["audio", "lyrics", "theme", "hidot", "tools"];
const REGULAR_ONLY_DRAWERS: readonly StudioDrawerId[] = ["audio", "lyrics", "theme", "tools"];

let currentDrawer: StudioDrawerId | null = null;
let onLayoutChanged: (() => void) | null = null;

/** Registers a callback fired whenever the drawer opens or closes (e.g. to refit stage lyrics & waveform) */
export function setDrawerLayoutListener(fn: () => void): void {
  onLayoutChanged = fn;
}

export function activeStudioDrawer(): StudioDrawerId | null {
  return currentDrawer;
}

function renderDrawerState(): void {
  const drawer = $("studio-drawer");
  const isOpen = currentDrawer !== null;
  drawer.hidden = !isOpen;
  $("studio-daw-shell").classList.toggle("drawer-open", isOpen);

  if (currentDrawer) {
    $("studio-drawer-title").textContent = DRAWER_TITLES[currentDrawer];
  }

  for (const id of DRAWER_IDS) {
    const btn = $(`rail-btn-${id}` as `rail-btn-${StudioDrawerId}`);
    const pane = $(`drawer-pane-${id}` as `drawer-pane-${StudioDrawerId}`);
    const active = currentDrawer === id;
    btn.classList.toggle("active", active);
    btn.setAttribute("aria-pressed", String(active));
    pane.hidden = !active;
  }

  if (onLayoutChanged) {
    requestAnimationFrame(() => onLayoutChanged?.());
  }
}

export function openStudioDrawer(id: StudioDrawerId): void {
  if (studio.videoSongMode && id !== "hidot") return;
  if (currentDrawer === id) return;
  currentDrawer = id;
  renderDrawerState();
}

export function closeStudioDrawer(): void {
  if (currentDrawer === null) return;
  currentDrawer = null;
  renderDrawerState();
}

export function toggleStudioDrawer(id: StudioDrawerId): void {
  if (currentDrawer === id) closeStudioDrawer();
  else openStudioDrawer(id);
}

/** Opens the most helpful drawer for the current song state (audio for new songs, closed for ready/timed songs) */
export function syncInitialStudioDrawer(): void {
  const target = recommendedInitialDrawer({
    videoSongMode: studio.videoSongMode,
    convertingVideoSong: studio.convertingVideoSong,
    hasPlayableAudio: studioHasPlayableAudio(),
    hasSinger: studioHasSinger(),
    hasLyrics: studio.verses.length > 0 || !!$("song-raw-lyrics").value.trim(),
  });
  currentDrawer = target;
  renderDrawerState();
}

/** Shows only the trivia rail button when editing an imported karaoke video */
export function updateStudioRailForVideoMode(): void {
  const vm = studio.videoSongMode;
  for (const id of REGULAR_ONLY_DRAWERS) {
    $(`rail-btn-${id}` as `rail-btn-${StudioDrawerId}`).hidden = vm;
  }
  if (vm && currentDrawer && currentDrawer !== "hidot") {
    currentDrawer = null;
    renderDrawerState();
  }
}

function applyDot(el: HTMLElement, kind: RailDotKind): void {
  el.hidden = kind === "none";
  el.className = kind === "none" ? "rail-status-dot" : `rail-status-dot is-${kind}`;
}

/** Keeps the 5 rail status dots, hidot count badge, and empty-tools notice in sync with song state */
export function updateStudioRailStatus(): void {
  const status = computeRailStatus({
    hasKaraoke: studioHasKaraoke(),
    hasSinger: studioHasSinger(),
    audioMode: studio.audioMode,
    karaokeStale: studio.karaokeStale,
    recordingStale: studio.recordingStale,
    verseCount: studio.verses.length,
    theme: studio.theme,
    hidotCount: studio.hidot.length,
    pitchSemitones: 0,
    hasPitchShift: hasPitchShift(studio.pitchSegments),
    hasPendingCut: !!cutToSave(),
  });
  applyDot($("rail-dot-audio"), status.audioDot);
  applyDot($("rail-dot-lyrics"), status.lyricsDot);
  applyDot($("rail-dot-theme"), status.themeDot);
  applyDot($("rail-dot-tools"), status.toolsDot);

  const badge = $("rail-badge-hidot");
  badge.hidden = !status.hidotBadge;
  badge.textContent = status.hidotBadge;

  $("drawer-tools-empty").hidden = !$("audio-tools-bar").hidden;
}

/** Closes the studio topbar overflow menu */
export function closeStudioMoreMenu(): void {
  const menu = $("studio-more-menu");
  if (menu.hidden) return;
  menu.hidden = true;
  $("btn-studio-more").setAttribute("aria-expanded", "false");
}

function toggleStudioMoreMenu(): void {
  const menu = $("studio-more-menu");
  const open = menu.hidden;
  menu.hidden = !open;
  $("btn-studio-more").setAttribute("aria-expanded", String(open));
}

let drawerSetupDone = false;

export function setupStudioDrawer(): void {
  if (drawerSetupDone) return;
  drawerSetupDone = true;

  for (const id of DRAWER_IDS) {
    $(`rail-btn-${id}` as `rail-btn-${StudioDrawerId}`).addEventListener("click", (e) => {
      (e.currentTarget as HTMLButtonElement).blur();
      toggleStudioDrawer(id);
    });
  }

  $("btn-drawer-close").addEventListener("click", () => {
    $("btn-drawer-close").blur();
    closeStudioDrawer();
  });

  // Topbar overflow menu ("...")
  $("btn-studio-more").addEventListener("click", (e) => {
    e.stopPropagation();
    toggleStudioMoreMenu();
  });

  $("studio-more-menu").addEventListener("click", () => {
    closeStudioMoreMenu();
  });

  document.addEventListener("click", (e) => {
    const target = e.target as Element | null;
    if (!target?.closest(".studio-more-wrap")) {
      closeStudioMoreMenu();
    }
  });

  // Snapshot whether a modal/fullscreen stage/theme menu was open BEFORE bubble-phase handlers close it
  let escapeOwnedByOverlay = false;
  window.addEventListener(
    "keydown",
    (e) => {
      if (e.key !== "Escape") return;
      escapeOwnedByOverlay = !!document.querySelector(".modal-overlay.active, #fullscreen-stage.active, #theme-menu:not([hidden])");
    },
    true,
  );

  // Escape closes overflow menu first, then open drawer (unless a modal, overlay, or word-selection handled it)
  window.addEventListener("keydown", (e) => {
    if (e.defaultPrevented || escapeOwnedByOverlay || e.key !== "Escape" || app.activeTab !== "studio") return;
    if (!$("studio-more-menu").hidden) {
      e.preventDefault();
      closeStudioMoreMenu();
      return;
    }
    if (studio.selectedWord) return; // let word-editor deselect the word first
    if (currentDrawer !== null) {
      e.preventDefault();
      closeStudioDrawer();
    }
  });

  renderDrawerState();
  updateStudioRailStatus();
}
