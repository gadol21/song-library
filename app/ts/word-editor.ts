import { $ } from "./dom.ts";
import { textDirection } from "./format.ts";
import { studio } from "./state.ts";
import { recordStudioChange } from "./studio-history.ts";
import { updateLivePreview } from "./studio-preview.ts";
import { scheduleSongSave } from "./studio-song.ts";
import { renderVersesList } from "./studio-verses.ts";
import { noteManualWordEdit, noteVerseCleared } from "./telemetry.ts";
import type { Verse, WordRef } from "./types.ts";
import { showToast } from "./toast.ts";
import { WORD_STEP, clearWordsFrom, setWordStart, verseHasWords, verseWords } from "./words.ts";
import type { VerseWithWords } from "./words.ts";

// The word editor of the studio's verse list: one verse's words open for editing, one of them selected.
// The word timing itself is in words.ts; this is the selection and keyboard shortcuts.

export interface SelectedWordContext {
  verse: VerseWithWords;
  ref: WordRef;
}

export function selectedWordContext(): SelectedWordContext | null {
  const selected = studio.selectedWord;
  if (!selected) return null;
  const verse = studio.verses.find((v) => v.id === selected.verseId);
  if (!verse || !verseHasWords(verse)) return null;
  const ref = verseWords(verse).find((r) => r.li === selected.li && r.wi === selected.wi);
  return ref ? { verse, ref } : null;
}

function afterWordEdit(seekToWord: boolean): void {
  const audio = $("studio-audio");
  renderVersesList();
  // When paused, jump to the word so the preview shows the verse exactly as it is at that moment
  const ctx = selectedWordContext();
  if (seekToWord && ctx && audio.paused) audio.currentTime = ctx.ref.word.start_time;
  updateLivePreview(audio.currentTime);
}

export function selectWord(verse: { id: number }, li: number, wi: number): void {
  studio.selectedWord = { verseId: verse.id, li, wi };
  afterWordEdit(true);
}

export function nudgeSelectedWord(delta: number): void {
  const ctx = selectedWordContext();
  if (!ctx) return;
  setWordStart(studio.verses, ctx.verse, ctx.ref, ctx.ref.word.start_time + delta);
  noteManualWordEdit(Math.abs(delta) * 1000);
  afterWordEdit(true);
  recordStudioChange();
  scheduleSongSave();
}

// Stamp the selected word at the playback position and move on to the next word
export function stampSelectedWord(): void {
  const ctx = selectedWordContext();
  if (!ctx) return;
  const audio = $("studio-audio");
  const prevStart = ctx.ref.word.start_time;
  setWordStart(studio.verses, ctx.verse, ctx.ref, audio.currentTime);
  noteManualWordEdit(Math.abs(audio.currentTime - prevStart) * 1000);
  const all = verseWords(ctx.verse);
  const i = all.findIndex((r) => r.li === ctx.ref.li && r.wi === ctx.ref.wi);
  const next = all[i + 1];
  if (next) studio.selectedWord = { verseId: ctx.verse.id, li: next.li, wi: next.wi };
  afterWordEdit(false);
  recordStudioChange();
  scheduleSongSave();
}

// Forget one verse's timing so manual tapping can time it again (the verses around it keep theirs)
export function clearVerseTiming(verse: Verse): void {
  verse.start_time = null;
  verse.end_time = null;
  delete verse.lines;
  if (studio.expandedVerseId === verse.id) studio.expandedVerseId = null;
  studio.selectedWord = null;
  studio.nextUntimedIndex = studio.verses.indexOf(verse);
  studio.tapProgress = null;
  noteVerseCleared(1);
  afterWordEdit(false);
  recordStudioChange();
  scheduleSongSave();
  showToast(`התזמון של בית ${studio.nextUntimedIndex + 1} נוקה. לחץ על "סמן תחילת מילה" כדי לתזמן אותו שוב`, "info");
}

// Forget the selected word's time and the times of the words after it so manual tapping can time them again
export function retimeFromSelectedWord(): void {
  const ctx = selectedWordContext();
  if (!ctx) return;
  const all = verseWords(ctx.verse);
  const i = all.findIndex((r) => r.li === ctx.ref.li && r.wi === ctx.ref.wi);
  if (i === 0) {
    clearVerseTiming(ctx.verse);
    return;
  }
  clearWordsFrom(ctx.verse, i);
  studio.selectedWord = null;
  studio.nextUntimedIndex = studio.verses.indexOf(ctx.verse);
  studio.tapProgress = { verseId: ctx.verse.id, next: i };
  noteVerseCleared(1);
  afterWordEdit(false);
  recordStudioChange();
  scheduleSongSave();
  showToast('הזמנים של המילה הזו ושל המילים שאחריה נוקו. לחץ על "סמן תחילת מילה" כדי לתזמן אותן שוב', "info");
}

function moveWordSelection(step: number): void {
  const ctx = selectedWordContext();
  if (!ctx) return;
  const all = verseWords(ctx.verse);
  const i = all.findIndex((r) => r.li === ctx.ref.li && r.wi === ctx.ref.wi);
  const next = all[Math.min(Math.max(i + step, 0), all.length - 1)]!;
  studio.selectedWord = { verseId: ctx.verse.id, li: next.li, wi: next.wi };
  afterWordEdit(true);
}

export function playFromSelectedWord(): void {
  const ctx = selectedWordContext();
  if (!ctx) return;
  const audio = $("studio-audio");
  audio.currentTime = Math.max(0, ctx.ref.word.start_time - 1);
  audio.play();
}

// Keys while a word is selected (returns true when the key was used): arrows pick the neighbouring word (in reading
// direction), , and . nudge it, Enter stamps it at the playback position and moves on, Space plays or pauses.
export function handleWordKey(e: KeyboardEvent): boolean {
  const ctx = selectedWordContext();
  if (!ctx) return false;
  // A focused button elsewhere on the page keeps its own Enter/Space behavior
  const target = e.target as Element;
  if (target.closest && target.closest("button") && !target.closest("#verses-list, #timeline-word-strip")) return false;
  const audio = $("studio-audio");
  const rtl = textDirection(ctx.verse.text) === "rtl";
  let handled = true;
  if (e.code === "ArrowRight") moveWordSelection(rtl ? -1 : 1);
  else if (e.code === "ArrowLeft") moveWordSelection(rtl ? 1 : -1);
  else if (e.code === "Comma") nudgeSelectedWord(-WORD_STEP);
  else if (e.code === "Period") nudgeSelectedWord(WORD_STEP);
  else if (e.code === "Enter") stampSelectedWord();
  else if (e.code === "Space") {
    if (audio.paused) audio.play();
    else audio.pause();
  } else if (e.code === "Escape") {
    studio.selectedWord = null;
    afterWordEdit(false);
  } else handled = false;
  if (handled) e.preventDefault();
  return handled;
}
