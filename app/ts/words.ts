import { round2 } from "./format.ts";
import type { Line, Verse, WordRef } from "./types.ts";
import { isVerseTimed } from "./verses.ts";

// Word timing of a verse: `lines: [{text, start_time, end_time, words: [{text, start_time, end_time}]}]`.
// Only the word starts are edited; every end is derived (a word lasts until the next one starts).

/** seconds per nudge */
export const WORD_STEP = 0.05;
/** words keep at least this much between their starts */
export const WORD_GAP = 0.01;

export type VerseWithWords = Verse & { lines: Line[] };

function verseTextLines(verse: Verse): string[] {
  return verse.text
    .split("\n")
    .map((l) => l.trim())
    .filter(Boolean);
}

/** The words can be edited only while they still match the verse's text (editing the lyrics makes them stale) */
export function verseHasWords(verse: Verse): verse is VerseWithWords {
  if (!isVerseTimed(verse) || !Array.isArray(verse.lines) || verse.lines.length === 0) return false;
  const shown = verseTextLines(verse);
  if (shown.length !== verse.lines.length) return false;
  // Compared without spaces: words of a language written without them (Japanese) are single characters
  const letters = (s: string) => s.replace(/\s+/g, "");
  return verse.lines.every(
    (line, i) =>
      Array.isArray(line.words) &&
      line.words.length > 0 &&
      line.words.every((w) => typeof w.start_time === "number") &&
      letters(line.words.map((w) => w.text).join("")) === letters(shown[i]!),
  );
}

/**
 * While a verse's words are being tapped, the index of the first word that still has only a placeholder time (words from
 * there on stay uncolored); Infinity when no tapping is going on in this verse. `tapping` is the verse Space times next:
 * progress left over from another verse (or from before an automatic timing) is ignored.
 */
export function firstUntappedIndex(progress: { verseId: number; next: number } | null, verseId: number, tappingId: number | undefined): number {
  return progress && progress.verseId === verseId && tappingId === verseId ? progress.next : Infinity;
}

/** All words of a verse in singing order */
export function verseWords(verse: VerseWithWords): WordRef[] {
  return verse.lines.flatMap((line, li) => line.words.map((word, wi) => ({ li, wi, word })));
}

/** Recompute every derived time after a word start changed: word ends, line times, and the verse's own start and end */
export function refreshWordTimes(verse: VerseWithWords): void {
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
  verse.lines.forEach((line) => {
    line.start_time = line.words[0]!.start_time;
    line.end_time = line.words[line.words.length - 1]!.end_time;
  });
  const last = all[all.length - 1]!.word;
  verse.start_time = all[0]!.word.start_time;
  if (!(typeof verse.end_time === "number" && verse.end_time >= round2(last.start_time + 0.1))) {
    verse.end_time = round2(last.start_time + 0.8);
  }
}

/** Move a verse to a new start. A verse with word timing moves with all its words; otherwise it just starts there. */
export function moveVerseStart(verse: Verse, newStart: number): void {
  newStart = Math.max(0, newStart);
  if (!verseHasWords(verse)) {
    verse.start_time = newStart;
    delete verse.lines;
    return;
  }
  const delta = round2(newStart - verse.start_time!);
  verseWords(verse).forEach(({ word }) => {
    word.start_time = round2(word.start_time + delta);
    word.end_time = round2(word.end_time + delta);
  });
  if (typeof verse.end_time === "number") verse.end_time = round2(verse.end_time + delta);
  refreshWordTimes(verse);
}

/** Spacing of the not yet tapped words of a verse that is being tapped */
const PROVISIONAL_STEP = 0.3;

/** The words of a line: runs of letters, but every character of a script written without spaces on its own (like the server) */
export function splitWords(line: string): string[] {
  return (
    line.match(
      /[\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}\p{Script=Thai}\p{Script=Lao}\p{Script=Khmer}\p{Script=Myanmar}]|[^\s\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}\p{Script=Thai}\p{Script=Lao}\p{Script=Khmer}\p{Script=Myanmar}]+/gu,
    ) ?? []
  );
}

/**
 * Prepare a verse for tapping its words one by one: its lines get words (not yet tapped ones are placed provisionally
 * after `start`). Returns false when the text has no words.
 */
export function startVerseWords(verse: Verse, start: number): boolean {
  let k = 0;
  const lines: Line[] = verseTextLines(verse)
    .map((text) => {
      const words = splitWords(text).map((w) => {
        const t = round2(start + PROVISIONAL_STEP * k++);
        return { text: w, start_time: t, end_time: round2(t + PROVISIONAL_STEP) };
      });
      return { text, start_time: start, end_time: start, words };
    })
    .filter((l) => l.words.length > 0);
  if (lines.length === 0) return false;
  verse.lines = lines;
  verse.start_time = start;
  verse.end_time = null;
  refreshWordTimes(verse as VerseWithWords);
  return true;
}

/** Forget the times of the words from `index` on: they get placeholder times after the word before and are tapped again */
export function clearWordsFrom(verse: VerseWithWords, index: number): void {
  const all = verseWords(verse);
  for (let j = Math.max(1, index); j < all.length; j++) {
    all[j]!.word.start_time = round2(all[j - 1]!.word.start_time + PROVISIONAL_STEP);
  }
  verse.end_time = null;
  refreshWordTimes(verse);
}

/** The number of words of a verse prepared with startVerseWords */
export function wordCount(verse: VerseWithWords): number {
  return verseWords(verse).length;
}

/** Tap word `index` of a verse at `time`: later words that would now come before it are pushed after it. Returns true for the last word. */
export function tapWord(verse: VerseWithWords, index: number, time: number): boolean {
  const all = verseWords(verse);
  const prev = all[index - 1];
  const t = Math.max(0, prev ? Math.max(time, prev.word.start_time + WORD_GAP) : time);
  all[index]!.word.start_time = round2(t);
  for (let j = index + 1; j < all.length; j++) {
    const before = all[j - 1]!.word.start_time;
    if (all[j]!.word.start_time <= before + WORD_GAP) all[j]!.word.start_time = round2(before + PROVISIONAL_STEP);
  }
  verse.end_time = null;
  refreshWordTimes(verse);
  return index === all.length - 1;
}

/** The nearest timed verse before the one at `index`, and the one after it */
export function timedNeighbours(verses: Verse[], index: number): { before: Verse | undefined; after: Verse | undefined } {
  return {
    before: verses.slice(0, index).reverse().find(isVerseTimed),
    after: verses.slice(index + 1).find(isVerseTimed),
  };
}

/** Set one word's start, kept between its neighbours (and clear of the neighbouring verses) */
export function setWordStart(verses: Verse[], verse: VerseWithWords, ref: { li: number; wi: number }, time: number): void {
  const all = verseWords(verse);
  const i = all.findIndex((r) => r.li === ref.li && r.wi === ref.wi);
  const { before: prevVerse, after: nextVerse } = timedNeighbours(verses, verses.indexOf(verse));
  const lo = i > 0 ? all[i - 1]!.word.start_time + WORD_GAP : prevVerse ? prevVerse.start_time! + 0.1 : 0;
  let hi = i + 1 < all.length ? all[i + 1]!.word.start_time - WORD_GAP : nextVerse ? nextVerse.start_time! - 0.05 : Infinity;
  hi = Math.max(lo, hi);
  all[i]!.word.start_time = round2(Math.min(Math.max(time, lo), hi));
  refreshWordTimes(verse);
  // The first word is where the verse starts: the verse before it must end earlier than that
  if (i === 0 && prevVerse && typeof prevVerse.end_time === "number" && prevVerse.end_time > verse.start_time! - 0.05) {
    prevVerse.end_time = round2(Math.max(prevVerse.start_time! + 0.1, verse.start_time! - 0.1));
    if (verseHasWords(prevVerse)) refreshWordTimes(prevVerse);
  }
}

/** The share (0-1) of a word that is colored at `time`: it fills in gradually from its start to its end */
export function wordFill(start: number, end: number, time: number): number {
  return time <= start ? 0 : end > start ? Math.min(1, (time - start) / (end - start)) : 1;
}
