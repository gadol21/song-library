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

export function verseTextLines(verse: Verse): string[] {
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
  if (!(typeof verse.end_time === "number" && verse.end_time >= last.start_time + 0.1)) {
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
