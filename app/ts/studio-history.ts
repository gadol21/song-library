// Undo/redo history for the Song Studio screen: snapshots editable song state (metadata, lyrics, verses & word
// timings, theme/colors/background, audio mode, manual cut edges), updates the Undo/Redo toolbar buttons, and
// handles Ctrl/Cmd+Z and Ctrl/Cmd+Y / Ctrl/Cmd+Shift+Z shortcuts.

import { BackgroundHistoryCache, bytesToBase64, normalizeImageMime } from "./background-history.ts";
import { $ } from "./dom.ts";
import { refreshForcedAlignmentReview } from "./forced-alignment-review-dialog.ts";
import { UndoHistory, matchHistoryShortcut } from "./history.ts";
import { pitchProfileEquals, pitchSegmentsExactEqual } from "./pitch.ts";
import { app, studio } from "./state.ts";
import type { StudioBackground } from "./state.ts";
import { updateAiLyricsButton, updateTimingSourceUi } from "./studio-ai.ts";
import { syncStudioAudioForMode, updateAudioUi } from "./studio-audio.ts";
import { updateLivePreview } from "./studio-preview.ts";
import { renderStudioHidot } from "./studio-hidot.ts";
import { schedulePitchApply, updatePitchUi } from "./studio-pitch.ts";
import { scheduleSongSave } from "./studio-song.ts";
import { cancelAutoBackground, updateSongThemeUi } from "./studio-theme.ts";
import { renderVersesList } from "./studio-verses.ts";
import type { TimingSource } from "./timing-results.ts";
import { refreshTranscriptReview } from "./transcript-review-dialog.ts";
import type { AudioMode, ColorKey, Hida, LyricsDisplay, PitchSegment, SongTheme, Verse } from "./types.ts";
import { cancelPendingVerseSync, flushPendingVerseSync, forgetRemovedVerses } from "./verse-sync.ts";
import { verseHasWords, verseWords } from "./words.ts";

const STUDIO_TRACKED_INPUT_IDS = new Set(["song-title", "song-artist", "song-raw-lyrics", "theme-prompt"]);
const COLOR_KEYS: ColorKey[] = ["bg_color", "text_color", "title_color", "glow_color", "light_color"];

export interface StudioSnapshot {
  title: string;
  artist: string;
  rawLyrics: string;
  themePrompt: string;
  verses: Verse[];
  hidot: Hida[];
  nextUntimedIndex: number;
  tapProgress: { verseId: number; next: number } | null;
  timingNeeded: boolean;
  activeTimingSource: TimingSource | null;
  audioMode: AudioMode;
  cut: { from: number; to: number | null };
  pitchSegments: PitchSegment[];
  theme: SongTheme;
  lyricsDisplay: LyricsDisplay;
  colors: Record<ColorKey, string | null>;
  textBg: string | null;
  brightness: number | null;
  background: StudioBackground | null;
}

/** Maps saved server background URLs back to their bytes so undoing across generated backgrounds restores the file on disk */
const bgCache = new BackgroundHistoryCache();
const pendingBgFetches = new Map<string, Promise<boolean>>();
let bgCacheSession = 0;

function cloneSnapshot(s: StudioSnapshot): StudioSnapshot {
  return {
    title: s.title,
    artist: s.artist,
    rawLyrics: s.rawLyrics,
    themePrompt: s.themePrompt,
    verses: structuredClone(s.verses),
    hidot: structuredClone(s.hidot),
    nextUntimedIndex: s.nextUntimedIndex,
    tapProgress: s.tapProgress ? { ...s.tapProgress } : null,
    timingNeeded: s.timingNeeded,
    activeTimingSource: s.activeTimingSource,
    audioMode: s.audioMode,
    cut: { from: s.cut.from, to: s.cut.to },
    pitchSegments: structuredClone(s.pitchSegments),
    theme: s.theme,
    lyricsDisplay: s.lyricsDisplay,
    colors: { ...s.colors },
    textBg: s.textBg,
    brightness: s.brightness,
    background: s.background
      ? { url: s.background.url, base64: s.background.base64, mimeType: s.background.mimeType, textColor: s.background.textColor }
      : null,
  };
}

function snapshotsEqual(a: StudioSnapshot, b: StudioSnapshot): boolean {
  if (
    a.title !== b.title ||
    a.artist !== b.artist ||
    a.rawLyrics !== b.rawLyrics ||
    a.themePrompt !== b.themePrompt ||
    a.nextUntimedIndex !== b.nextUntimedIndex ||
    a.timingNeeded !== b.timingNeeded ||
    a.activeTimingSource !== b.activeTimingSource ||
    a.audioMode !== b.audioMode ||
    a.theme !== b.theme ||
    a.lyricsDisplay !== b.lyricsDisplay ||
    a.textBg !== b.textBg ||
    a.brightness !== b.brightness ||
    a.cut.from !== b.cut.from ||
    a.cut.to !== b.cut.to ||
    !pitchSegmentsExactEqual(a.pitchSegments, b.pitchSegments)
  ) {
    return false;
  }
  if ((a.tapProgress?.verseId ?? null) !== (b.tapProgress?.verseId ?? null) || (a.tapProgress?.next ?? null) !== (b.tapProgress?.next ?? null)) {
    return false;
  }
  for (const key of COLOR_KEYS) {
    if (a.colors[key] !== b.colors[key]) return false;
  }
  if (!bgCache.equal(a.background, b.background)) {
    return false;
  }
  return JSON.stringify(a.verses) === JSON.stringify(b.verses) && JSON.stringify(a.hidot) === JSON.stringify(b.hidot);
}

const studioHistory = new UndoHistory<StudioSnapshot>({
  clone: cloneSnapshot,
  equals: snapshotsEqual,
});

function captureStudioSnapshot(): StudioSnapshot {
  return {
    title: $("song-title").value,
    artist: $("song-artist").value,
    rawLyrics: $("song-raw-lyrics").value,
    themePrompt: $("theme-prompt").value,
    verses: studio.verses,
    hidot: studio.hidot,
    nextUntimedIndex: studio.nextUntimedIndex,
    tapProgress: studio.tapProgress,
    timingNeeded: studio.timingNeeded,
    activeTimingSource: studio.activeTimingSource,
    audioMode: studio.audioMode,
    cut: studio.cut,
    pitchSegments: studio.pitchSegments,
    theme: studio.theme,
    lyricsDisplay: studio.lyricsDisplay,
    colors: studio.colors,
    textBg: studio.textBg,
    brightness: studio.brightness,
    background: bgCache.resolve(studio.background),
  };
}

export function updateStudioHistoryButtons(): void {
  const undoBtn = document.getElementById("btn-studio-undo") as HTMLButtonElement | null;
  const redoBtn = document.getElementById("btn-studio-redo") as HTMLButtonElement | null;
  if (undoBtn) undoBtn.disabled = !studioHistory.canUndo();
  if (redoBtn) redoBtn.disabled = !studioHistory.canRedo();
}

/** Resets studio undo/redo history to the current state (when opening, resetting, or after a server-side audio cut) */
export function resetStudioHistory(): void {
  bgCacheSession++;
  bgCache.clear();
  pendingBgFetches.clear();
  studioHistory.reset(captureStudioSnapshot());
  updateStudioHistoryButtons();
}

/** Records a studio edit in the undo stack; pass `coalesceKey` for continuous typing/slider/color drags */
export function recordStudioChange(coalesceKey?: string): void {
  studioHistory.push(captureStudioSnapshot(), coalesceKey ? { coalesceKey } : undefined);
  updateStudioHistoryButtons();
}

/** Updates the current snapshot in place once debounced verse splitting finishes after typing in the lyrics box */
export function syncStudioHistoryPresent(): void {
  studioHistory.updatePresent(captureStudioSnapshot());
}

/** Remembers the base64 + MIME type of a saved AI background URL so undo/redo can restore it without spurious steps */
export function rememberSavedStudioBackground(savedUrl: string, base64: string, mimeType = "image/png"): void {
  bgCache.remember(savedUrl, base64, mimeType);
}

/**
 * Fetches and caches a server-stored background image before a newly generated image overwrites it on disk,
 * so pressing Undo can restore the previous image both in the preview and on disk.
 */
export function ensureStudioBackgroundCached(bg: StudioBackground | null = studio.background, options?: { lowPriority?: boolean }): Promise<boolean> {
  if (!bg) return Promise.resolve(false);
  if (bg.base64) return Promise.resolve(true);
  if (bgCache.has(bg.url)) return Promise.resolve(true);
  if (!bg.url || bg.url.startsWith("data:")) return Promise.resolve(false);
  const existing = pendingBgFetches.get(bg.url);
  if (existing) return existing;

  const url = bg.url;
  const session = bgCacheSession;
  const fetchInit = options?.lowPriority ? ({ priority: "low" } as RequestInit) : undefined;
  const run = (async () => {
    try {
      const res = await fetch(url, fetchInit);
      if (!res.ok) return false;
      const mimeType = normalizeImageMime(res.headers.get("content-type"));
      const bytes = new Uint8Array(await res.arrayBuffer());
      if (bytes.length === 0 || session !== bgCacheSession) return false;
      bgCache.remember(url, bytesToBase64(bytes), mimeType);
      return true;
    } catch {
      return false;
    }
  })();
  pendingBgFetches.set(url, run);
  void run.finally(() => {
    if (pendingBgFetches.get(url) === run) pendingBgFetches.delete(url);
  });
  return run;
}

function preserveValidWordSelection(): void {
  if (studio.expandedVerseId !== null) {
    const verse = studio.verses.find((v) => v.id === studio.expandedVerseId);
    if (!verse) {
      studio.expandedVerseId = null;
      studio.selectedWord = null;
      return;
    }
    if (!verseHasWords(verse)) {
      studio.selectedWord = null;
      return;
    }
    if (studio.selectedWord) {
      const valid =
        studio.selectedWord.verseId === verse.id && verseWords(verse).some((r) => r.li === studio.selectedWord!.li && r.wi === studio.selectedWord!.wi);
      if (!valid) studio.selectedWord = null;
    }
  } else {
    studio.selectedWord = null;
  }
}

function applyStudioSnapshot(snap: StudioSnapshot, prev: StudioSnapshot | null): void {
  cancelPendingVerseSync();
  cancelAutoBackground();
  forgetRemovedVerses();

  $("song-title").value = snap.title;
  $("song-artist").value = snap.artist;
  $("song-raw-lyrics").value = snap.rawLyrics;
  $("theme-prompt").value = snap.themePrompt;

  studio.verses = structuredClone(snap.verses);
  studio.hidot = structuredClone(snap.hidot);
  renderStudioHidot();
  studio.nextUntimedIndex = snap.nextUntimedIndex;
  studio.tapProgress = snap.tapProgress ? { ...snap.tapProgress } : null;
  studio.timingNeeded = snap.timingNeeded;
  studio.activeTimingSource = studio.timingVersions ? snap.activeTimingSource : null;
  studio.audioMode = snap.audioMode;
  if (prev?.audioMode !== snap.audioMode) syncStudioAudioForMode();
  studio.cut = { from: snap.cut.from, to: snap.cut.to };
  const pitchExactChanged = !pitchSegmentsExactEqual(studio.pitchSegments, snap.pitchSegments);
  const pitchProfileChanged = !pitchProfileEquals(studio.pitchSegments, snap.pitchSegments);
  studio.pitchSegments = structuredClone(snap.pitchSegments);
  studio.selectedPitchIndex = Math.max(0, Math.min(studio.pitchSegments.length - 1, studio.selectedPitchIndex));
  studio.theme = snap.theme;
  studio.lyricsDisplay = snap.lyricsDisplay;
  for (const key of COLOR_KEYS) {
    studio.colors[key] = snap.colors[key];
  }
  studio.textBg = snap.textBg;
  studio.brightness = snap.brightness;

  // Only replace studio.background when the background image actually changed so we do not re-upload an unchanged image
  const bgChanged = !bgCache.equal(snap.background, prev?.background ?? null);
  if (bgChanged) {
    studio.background = bgCache.toRestored(snap.background);
  }

  preserveValidWordSelection();

  $("verse-count-badge").innerText = `זוהו ${studio.verses.length} בתים`;
  renderVersesList();
  updateSongThemeUi();
  updateAudioUi();
  updateAiLyricsButton();
  updateTimingSourceUi();
  updateLivePreview($("studio-audio").currentTime);
  void refreshTranscriptReview();
  void refreshForcedAlignmentReview();
  if (pitchProfileChanged) {
    schedulePitchApply();
  } else if (pitchExactChanged) {
    updatePitchUi();
  }
  if (!pitchProfileChanged || bgChanged) {
    scheduleSongSave();
  }
  updateStudioHistoryButtons();
}

export function undoStudio(): boolean {
  flushPendingVerseSync();
  const prev = studioHistory.current();
  const target = studioHistory.undo();
  if (!target) return false;
  applyStudioSnapshot(target, prev);
  return true;
}

export function redoStudio(): boolean {
  flushPendingVerseSync();
  const prev = studioHistory.current();
  const target = studioHistory.redo();
  if (!target) return false;
  applyStudioSnapshot(target, prev);
  return true;
}

function isBlockingOverlayOpen(): boolean {
  return !!document.querySelector(".modal-overlay.active, #fullscreen-stage.active");
}

function canHandleStudioShortcut(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) return true;
  if (target.isContentEditable) return false;
  if (target.tagName === "INPUT" || target.tagName === "TEXTAREA") {
    return STUDIO_TRACKED_INPUT_IDS.has(target.id);
  }
  return true;
}

export function setupStudioHistory(): void {
  $("btn-studio-undo").addEventListener("click", (e) => {
    (e.currentTarget as HTMLButtonElement).blur();
    undoStudio();
  });
  $("btn-studio-redo").addEventListener("click", (e) => {
    (e.currentTarget as HTMLButtonElement).blur();
    redoStudio();
  });
  window.addEventListener("keydown", (e) => {
    if (app.activeTab !== "studio" || isBlockingOverlayOpen()) return;
    const action = matchHistoryShortcut(e);
    if (!action || !canHandleStudioShortcut(e.target)) return;
    if (action === "undo" && studioHistory.canUndo()) {
      e.preventDefault();
      undoStudio();
    } else if (action === "redo" && studioHistory.canRedo()) {
      e.preventDefault();
      redoStudio();
    }
  });
  resetStudioHistory();
}
