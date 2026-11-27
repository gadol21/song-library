import { $, icon } from "./dom.ts";
import { textDirection } from "./format.ts";
import { SafeHtml, html } from "./html.ts";
import { studio } from "./state.ts";
import { updateLivePreview } from "./studio-preview.ts";
import { renderVersesList } from "./studio-verses.ts";
import type { Verse, WordRef } from "./types.ts";
import { showToast } from "./toast.ts";
import { WORD_STEP, clearWordsFrom, remapVerseWords, replaceWordInText, setWordStart, verseHasWords, verseWords } from "./words.ts";
import type { VerseWithWords } from "./words.ts";

// The word editor of the studio's verse list: one verse's words open for editing, one of them selected.
// The word timing itself is in words.ts; this is the selection, the keys and the markup.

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
  afterWordEdit(true);
}

// Stamp the selected word at the playback position and move on to the next word
export function stampSelectedWord(): void {
  const ctx = selectedWordContext();
  if (!ctx) return;
  const audio = $("studio-audio");
  setWordStart(studio.verses, ctx.verse, ctx.ref, audio.currentTime);
  const all = verseWords(ctx.verse);
  const i = all.findIndex((r) => r.li === ctx.ref.li && r.wi === ctx.ref.wi);
  const next = all[i + 1];
  if (next) studio.selectedWord = { verseId: ctx.verse.id, li: next.li, wi: next.wi };
  afterWordEdit(false);
}

// Forget one verse's timing so that Space times it again (the verses around it keep theirs)
export function clearVerseTiming(verse: Verse): void {
  verse.start_time = null;
  verse.end_time = null;
  delete verse.lines;
  if (studio.expandedVerseId === verse.id) studio.expandedVerseId = null;
  studio.selectedWord = null;
  studio.nextUntimedIndex = studio.verses.indexOf(verse);
  studio.tapProgress = null;
  afterWordEdit(false);
  showToast(`התזמון של בית ${studio.nextUntimedIndex + 1} נוקה. הקש רווח כדי לתזמן אותו שוב`, "info");
}

// Forget the selected word's time and the times of the words after it: Space times them again, starting with this word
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
  afterWordEdit(false);
  showToast("הזמנים של המילה הזו ושל המילים שאחריה נוקו. הקש רווח כדי לתזמן אותן שוב", "info");
}

// Change the selected word's text (the lyrics are the source of truth, so the lyrics box is rewritten too): "" deletes the
// word, "a b" turns it into two words. Words that stay keep their times; new ones are spread between their neighbours.
export function editSelectedWord(mode: "replace" | "after" | "delete", value = ""): void {
  const ctx = selectedWordContext();
  if (!ctx) return;
  const { verse, ref } = ctx;
  const typed = value.trim();
  if (mode !== "delete" && !typed) return;
  if (mode === "replace" && typed === ref.word.text) return;
  const replacement = mode === "delete" ? "" : mode === "after" ? `${ref.word.text} ${typed}` : typed;
  const text = replaceWordInText(verse.text, ref.li, ref.wi, replacement);
  if (!text) {
    showToast("אי אפשר למחוק את המילה האחרונה של הבית", "error");
    return;
  }
  const wordsBefore = verseWords(verse);
  const index = wordsBefore.findIndex((r) => r.li === ref.li && r.wi === ref.wi);
  verse.text = text;
  remapVerseWords(verse);
  $("song-raw-lyrics").value = studio.verses.map((v) => v.text).join("\n\n");
  if (verseHasWords(verse)) {
    const all = verseWords(verse);
    const keep = mode === "delete" ? Math.min(index, all.length - 1) : mode === "after" ? Math.min(index + 1, all.length - 1) : index;
    const next = all[keep];
    studio.selectedWord = next ? { verseId: verse.id, li: next.li, wi: next.wi } : null;
  } else {
    studio.selectedWord = null;
  }
  afterWordEdit(true);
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
  if (target.closest && target.closest("button") && !target.closest("#verses-list")) return false;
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

export function wordEditorHtml(verse: VerseWithWords): SafeHtml {
  const ctx = selectedWordContext();
  const sel = ctx && ctx.verse === verse ? ctx : null;
  const dir = textDirection(verse.text);
  const lines = verse.lines.map(
    (line, li) => html`
    <div class="word-line" dir="${dir}">${line.words.map(
      (w, wi) => html`
      <button type="button" class="word-chip${sel && sel.ref.li === li && sel.ref.wi === wi ? " selected" : ""}" data-li="${li}" data-wi="${wi}" data-start="${w.start_time}">
        <span>${w.text}</span><small>${w.start_time.toFixed(2)}</small>
      </button>`,
    )}
    </div>`,
  );
  const toolbar = sel
    ? html`
    <div class="word-toolbar">
      <input type="text" class="word-edit-input" dir="auto" value="${sel.ref.word.text}" aria-label="תיקון המילה" title="תקן את המילה (Enter לאישור). רווח בתוך המילה מפצל אותה לשתי מילים">
      <span class="verse-time-badge">${sel.ref.word.start_time.toFixed(2)}</span>
      <button type="button" class="mini-btn" data-word-act="nudge" data-delta="${-WORD_STEP}" title="הקדם ב-0.05 שניות">−0.05</button>
      <button type="button" class="mini-btn" data-word-act="nudge" data-delta="${WORD_STEP}" title="אחר ב-0.05 שניות">+0.05</button>
      <button type="button" class="mini-btn" data-word-act="stamp" title="קבע את המילה לזמן הנוכחי ועבור למילה הבאה">${icon("timer")}<span>כעת</span></button>
      <button type="button" class="mini-btn" data-word-act="clear" title="נקה את הזמן של המילה ושל המילים שאחריה, כדי לתזמן אותן שוב ברווח">${icon("eraser")}<span>נקה מכאן</span></button>
      <button type="button" class="mini-btn" data-word-act="add" title="הוסף מילה חדשה אחרי המילה הזו">${icon("plus")}<span>הוסף מילה</span></button>
      <button type="button" class="mini-btn" data-word-act="delete" title="הסר את המילה מהמילים">${icon("trash")}<span>מחק</span></button>
      <button type="button" class="mini-btn" data-word-act="play" title="נגן מהמילה הזו">${icon("play")}<span>מכאן</span></button>
    </div>
    <small class="word-hint">מקשים: <kbd>→</kbd> <kbd>←</kbd> בוחרים מילה · <kbd>,</kbd> <kbd>.</kbd> מזיזים ב-0.05 שנ' · <kbd>Enter</kbd> קובע לזמן הנוכחי · <kbd>רווח</kbd> מנגן ועוצר · אפשר לתקן את המילה בתיבה, וגם בתיבת המילים למעלה: הזמנים של המילים שנשארו נשמרים</small>`
    : html`<small class="word-hint">בחר מילה כדי לכוון את התזמון שלה. כל מילה נצבעת כשהיא מתחילה להישמע.</small>`;
  return html`<div class="word-editor">${lines}${toolbar}</div>`;
}
