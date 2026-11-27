import { round2 } from "./format.ts";
import type { Line, Verse, WordRef } from "./types.ts";
import { characterBigrams, isVerseTimed, textSimilarity } from "./verses.ts";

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

/** Spacing of the not yet tapped words of a verse that is being tapped */
const PROVISIONAL_STEP = 0.3;

/** The words of a line: runs of letters, but every character of a script written without spaces on its own (like the server) */
const UNSPACED = "\\p{Script=Han}\\p{Script=Hiragana}\\p{Script=Katakana}\\p{Script=Thai}\\p{Script=Lao}\\p{Script=Khmer}\\p{Script=Myanmar}";
const WORD_PATTERN = `[${UNSPACED}]|[^\\s${UNSPACED}]+`;

export function splitWords(line: string): string[] {
  return line.match(new RegExp(WORD_PATTERN, "gu")) ?? [];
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

const wordLetters = (s: string) => s.toLowerCase().replace(/[^\p{L}\p{N}]/gu, "");

/** Cost of showing old word `a` as new word `b` (0 = same); always cheaper than deleting one and inserting the other */
function substitutionCost(a: string, b: string): number {
  const na = wordLetters(a);
  const nb = wordLetters(b);
  if (na === nb) return 0;
  return 0.9 - 0.4 * textSimilarity(characterBigrams(na), characterBigrams(nb));
}

/** For each new word, the index of the old word it stands for (a corrected word counts), or -1 when it is new */
export function alignWords(oldWords: string[], newWords: string[]): number[] {
  const n = oldWords.length;
  const m = newWords.length;
  const cost: number[][] = Array.from({ length: n + 1 }, () => new Array<number>(m + 1).fill(0));
  for (let i = 1; i <= n; i++) cost[i]![0] = i;
  for (let j = 1; j <= m; j++) cost[0]![j] = j;
  for (let i = 1; i <= n; i++) {
    for (let j = 1; j <= m; j++) {
      cost[i]![j] = Math.min(cost[i - 1]![j - 1]! + substitutionCost(oldWords[i - 1]!, newWords[j - 1]!), cost[i - 1]![j]! + 1, cost[i]![j - 1]! + 1);
    }
  }
  const match = new Array<number>(m).fill(-1);
  let i = n;
  let j = m;
  while (i > 0 && j > 0) {
    if (Math.abs(cost[i]![j]! - (cost[i - 1]![j - 1]! + substitutionCost(oldWords[i - 1]!, newWords[j - 1]!))) < 1e-9) {
      match[j - 1] = i - 1;
      i--;
      j--;
    } else if (Math.abs(cost[i]![j]! - (cost[i - 1]![j]! + 1)) < 1e-9) i--;
    else j--;
  }
  return match;
}

/**
 * The verse's text was edited (verse.text is already the new text): give the new words times. A word that was kept or
 * corrected keeps its time, a word that was added is placed between its neighbours by letter count, a removed word is
 * gone. Lines follow the new text. A verse that had no (usable) word timing just loses `lines`.
 */
export function remapVerseWords(verse: Verse): void {
  const oldLines = verse.lines;
  const oldRefs = Array.isArray(oldLines) ? oldLines.flatMap((line) => (Array.isArray(line.words) ? line.words : [])) : [];
  if (oldRefs.length === 0 || !oldRefs.every((w) => typeof w.start_time === "number")) {
    delete verse.lines;
    return;
  }
  const newLineWords = verseTextLines(verse).map((text) => ({ text, words: splitWords(text) }));
  const newWords = newLineWords.flatMap((l) => l.words);
  if (newWords.length === 0) {
    delete verse.lines;
    return;
  }
  // The same number of words: the times belong to what was sung, in that order, so the new words (corrected, or the
  // same words in the order you sang them) take the times by position. Otherwise words are matched by similarity.
  const match =
    oldRefs.length === newWords.length
      ? newWords.map((_, k) => k)
      : alignWords(
          oldRefs.map((w) => w.text),
          newWords,
        );
  const starts: number[] = match.map((k) => (k >= 0 ? oldRefs[k]!.start_time : NaN));
  const weight = (k: number) => Math.max(1, wordLetters(newWords[k]!).length);
  for (let j = 0; j < newWords.length;) {
    if (!Number.isNaN(starts[j]!)) {
      j++;
      continue;
    }
    let end = j;
    while (end < newWords.length && Number.isNaN(starts[end]!)) end++;
    const count = end - j;
    const prev = j > 0 ? starts[j - 1]! : null;
    const next = end < newWords.length ? starts[end]! : null;
    if (prev !== null && next !== null) {
      let total = weight(j - 1);
      for (let k = j; k < end; k++) total += weight(k);
      let before = weight(j - 1);
      for (let k = j; k < end; k++) {
        starts[k] = prev + (before / total) * (next - prev);
        before += weight(k);
      }
    } else if (prev !== null) {
      for (let k = j; k < end; k++) starts[k] = prev + PROVISIONAL_STEP * (k - j + 1);
    } else if (next !== null) {
      for (let k = j; k < end; k++) starts[k] = Math.max(0, next - PROVISIONAL_STEP * (count - (k - j)));
    } else {
      return void delete verse.lines;
    }
    j = end;
  }
  for (let k = 1; k < starts.length; k++) starts[k] = Math.max(starts[k]!, starts[k - 1]! + WORD_GAP);
  let k = 0;
  verse.lines = newLineWords.map(({ text, words }) => {
    const ws = words.map((w) => {
      const t = round2(starts[k++]!);
      return { text: w, start_time: t, end_time: t };
    });
    return { text, start_time: ws[0]!.start_time, end_time: ws[ws.length - 1]!.end_time, words: ws };
  });
  refreshWordTimes(verse as VerseWithWords);
}

/** The verse's text with word `wi` of line `li` replaced by `replacement` (empty removes it; spaces make several words) */
export function replaceWordInText(text: string, li: number, wi: number, replacement: string): string {
  const lines = verseTextLines({ text } as Verse);
  const line = lines[li];
  if (line === undefined) return text;
  const hit = [...line.matchAll(new RegExp(WORD_PATTERN, "gu"))][wi];
  if (!hit) return text;
  const at = hit.index!;
  const edited = (line.slice(0, at) + replacement + line.slice(at + hit[0].length)).replace(/[ \t]+/g, " ").trim();
  lines[li] = edited;
  return lines.filter(Boolean).join("\n");
}
