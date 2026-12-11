// Undo/redo history for the Song Studio screen: snapshots editable song state (metadata, lyrics, verses & word
// timings, theme/colors/background, audio mode, manual cut edges), updates the Undo/Redo toolbar buttons, and
// handles Ctrl/Cmd+Z and Ctrl/Cmd+Y / Ctrl/Cmd+Shift+Z shortcuts.

import { $ } from "./dom.ts";
import { refreshForcedAlignmentReview } from "./forced-alignment-review-dialog.ts";
import { UndoHistory, matchHistoryShortcut } from "./history.ts";
import { app, studio } from "./state.ts";
import type { StudioBackground } from "./state.ts";
import { updateAiLyricsButton, updateTimingSourceUi } from "./studio-ai.ts";
import { syncStudioAudioForMode, updateAudioUi } from "./studio-audio.ts";
import { updateLivePreview } from "./studio-preview.ts";
import { renderStudioHidot } from "./studio-hidot.ts";
import { schedulePitchApply } from "./studio-pitch.ts";
import { scheduleSongSave } from "./studio-song.ts";
import { cancelAutoBackground, updateSongThemeUi } from "./studio-theme.ts";
import { renderVersesList } from "./studio-verses.ts";
import type { TimingSource } from "./timing-results.ts";
import { refreshTranscriptReview } from "./transcript-review-dialog.ts";
import type { AudioMode, ColorKey, Hida, SongTheme, Verse } from "./types.ts";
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
  pitchSemitones: number;
  theme: SongTheme;
  colors: Record<ColorKey, string | null>;
  textBg: string | null;
  brightness: number | null;
  background: StudioBackground | null;
}

/** Maps a saved server background URL back to its in-session base64 PNG so undoing across generated backgrounds restores the file on disk */
const savedBgBase64ByUrl = new Map<string, string>();

function backgroundKey(bg: StudioBackground | null): string | null {
  if (!bg) return null;
  return bg.base64 ? `b64:${bg.base64}` : `url:${bg.url}`;
}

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
    pitchSemitones: s.pitchSemitones,
    theme: s.theme,
    colors: { ...s.colors },
    textBg: s.textBg,
    brightness: s.brightness,
    background: s.background ? { url: s.background.url, base64: s.background.base64, textColor: s.background.textColor } : null,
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
    a.textBg !== b.textBg ||
    a.brightness !== b.brightness ||
    a.cut.from !== b.cut.from ||
    a.cut.to !== b.cut.to ||
    a.pitchSemitones !== b.pitchSemitones
  ) {
    return false;
  }
  if ((a.tapProgress?.verseId ?? null) !== (b.tapProgress?.verseId ?? null) || (a.tapProgress?.next ?? null) !== (b.tapProgress?.next ?? null)) {
    return false;
  }
  for (const key of COLOR_KEYS) {
    if (a.colors[key] !== b.colors[key]) return false;
  }
  if (backgroundKey(a.background) !== backgroundKey(b.background) || (a.background?.textColor ?? null) !== (b.background?.textColor ?? null)) {
    return false;
  }
  return JSON.stringify(a.verses) === JSON.stringify(b.verses) && JSON.stringify(a.hidot) === JSON.stringify(b.hidot);
}

const studioHistory = new UndoHistory<StudioSnapshot>({
  clone: cloneSnapshot,
  equals: snapshotsEqual,
});

function captureStudioSnapshot(): StudioSnapshot {
  const bg = studio.background;
  const bgWithBase64 = bg ? { url: bg.url, base64: bg.base64 ?? savedBgBase64ByUrl.get(bg.url), textColor: bg.textColor } : null;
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
    pitchSemitones: studio.pitchSemitones,
    theme: studio.theme,
    colors: studio.colors,
    textBg: studio.textBg,
    brightness: studio.brightness,
    background: bgWithBase64,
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
  savedBgBase64ByUrl.clear();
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

/** Remembers the base64 of a newly saved AI background URL so undo/redo can restore it without spurious steps */
export function rememberSavedStudioBackground(savedUrl: string, base64: string): void {
  savedBgBase64ByUrl.set(savedUrl, base64);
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
  const pitchChanged = studio.pitchSemitones !== snap.pitchSemitones;
  studio.pitchSemitones = snap.pitchSemitones;
  studio.theme = snap.theme;
  for (const key of COLOR_KEYS) {
    studio.colors[key] = snap.colors[key];
  }
  studio.textBg = snap.textBg;
  studio.brightness = snap.brightness;

  // Only replace studio.background when the background image actually changed so we do not re-upload an unchanged PNG
  const bgChanged =
    backgroundKey(snap.background) !== backgroundKey(prev?.background ?? null) ||
    (snap.background?.textColor ?? null) !== (prev?.background?.textColor ?? null);
  if (bgChanged) {
    if (!snap.background) {
      studio.background = null;
    } else if (snap.background.base64) {
      studio.background = {
        url: `data:image/png;base64,${snap.background.base64}`,
        base64: snap.background.base64,
        textColor: snap.background.textColor,
      };
    } else {
      studio.background = { url: snap.background.url, textColor: snap.background.textColor };
    }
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
  if (pitchChanged) {
    schedulePitchApply();
  } else {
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
