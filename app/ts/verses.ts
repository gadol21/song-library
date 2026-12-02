import type { Verse } from "./types.ts";

// Splitting the lyrics into verses, and keeping the timing of the verses that survive an edit.
//
// The lyrics box is the source of truth: verses are its blank-line-separated paragraphs. On every edit the new verses are
// lined up with the previous ones, so a verse that was only slightly edited, moved, or sits next to an edit keeps its timing.
// Only genuinely new verses are untimed.

/** min. text similarity (0-1) to count as "the same verse, edited" */
const VERSE_MATCH_THRESHOLD = 0.4;
/** How many verses that were removed while timed are remembered, to be restored if their text comes back */
const REMOVED_MEMORY = 100;

export function isVerseTimed(verse: Verse): boolean {
  return verse.start_time !== null && verse.start_time !== undefined && verse.start_time >= 0;
}

export function firstUntimedVerseIndex(verses: Verse[]): number {
  const idx = verses.findIndex((v) => !isVerseTimed(v));
  return idx === -1 ? verses.length : idx;
}

export function normalizeVerseText(text: string): string {
  return text
    .split("\n")
    .map((l) => l.trim())
    .filter(Boolean)
    .join("\n");
}

export function splitLyricsIntoVerses(raw: string): string[] {
  return raw
    .split(/\n\s*\n+/)
    .map(normalizeVerseText)
    .filter(Boolean);
}

export interface Bigrams {
  text: string;
  counts: Map<string, number>;
  total: number;
}

export function characterBigrams(text: string): Bigrams {
  const counts = new Map<string, number>();
  const flat = text.replace(/\s+/g, " ");
  for (let i = 0; i < flat.length - 1; i++) {
    const gram = flat.slice(i, i + 2);
    counts.set(gram, (counts.get(gram) || 0) + 1);
  }
  return { text, counts, total: Math.max(0, flat.length - 1) };
}

/** Dice coefficient over character pairs: 1 = identical, 0 = nothing in common */
export function textSimilarity(a: Bigrams, b: Bigrams): number {
  if (a.text === b.text) return 1;
  if (a.total === 0 || b.total === 0) return 0;
  let overlap = 0;
  a.counts.forEach((n, gram) => {
    overlap += Math.min(n, b.counts.get(gram) || 0);
  });
  return (2 * overlap) / (a.total + b.total);
}

/**
 * Order-preserving alignment of the old verses to the new verse texts that maximizes total similarity. Returns, for each
 * new verse, the index of its old verse (or -1 if it is new).
 */
export function alignVerses(oldVerses: Verse[], newTexts: string[]): number[] {
  const a = oldVerses.map((v) => characterBigrams(normalizeVerseText(v.text)));
  const b = newTexts.map(characterBigrams);
  const n = a.length,
    m = b.length;
  const sim = (i: number, j: number) => {
    const s = textSimilarity(a[i]!, b[j]!);
    return s >= VERSE_MATCH_THRESHOLD ? s : 0;
  };

  const score: number[][] = Array.from({ length: n + 1 }, () => new Array<number>(m + 1).fill(0));
  for (let i = 1; i <= n; i++) {
    for (let j = 1; j <= m; j++) {
      const s = sim(i - 1, j - 1);
      score[i]![j] = Math.max(score[i - 1]![j]!, score[i]![j - 1]!, s > 0 ? score[i - 1]![j - 1]! + s : 0);
    }
  }

  const match = new Array<number>(m).fill(-1);
  let i = n,
    j = m;
  while (i > 0 && j > 0) {
    const s = sim(i - 1, j - 1);
    if (s > 0 && Math.abs(score[i]![j]! - (score[i - 1]![j - 1]! + s)) < 1e-9) {
      match[j - 1] = i - 1;
      i--;
      j--;
    } else if (score[i]![j] === score[i - 1]![j]) {
      i--;
    } else {
      j--;
    }
  }
  return match;
}

export interface Reconciled {
  verses: Verse[];
  /** The timed verses that were removed lately (the memory the next edit starts from) */
  removed: Verse[];
  /** The verses are the same as before: nothing needs redrawing */
  unchanged: boolean;
}

/**
 * The verses for new lyrics. A verse that matches an old one is that same object with its text updated (so it keeps its
 * timing); a verse whose text is one that was removed while timed comes back with that timing; the rest are untimed. An old
 * verse whose next verse changed no longer ends where it did: it loses its end and its word timing.
 */
export function reconcileVerses(oldVerses: Verse[], newTexts: string[], removedBefore: Verse[]): Reconciled {
  const oldTexts = oldVerses.map((v) => v.text);
  const match = alignVerses(oldVerses, newTexts);
  const oldNext = new Map(oldVerses.map((v, i) => [v, oldVerses[i + 1]]));

  // Timed verses that no longer appear go to the "recently removed" list
  const keptOld = new Set(match.filter((i) => i >= 0));
  let removed = [...removedBefore];
  oldVerses.forEach((v, i) => {
    if (!keptOld.has(i) && isVerseTimed(v)) removed.push(v);
  });
  removed = removed.slice(-REMOVED_MEMORY);

  let lastId = oldVerses.reduce((max, v) => Math.max(max, Number(v.id) || 0), 0);
  const verses = newTexts.map((text, j): Verse => {
    if (match[j]! >= 0) {
      const verse = oldVerses[match[j]!]!;
      verse.text = text;
      return verse;
    }
    const removedIdx = removed.findIndex((r) => normalizeVerseText(r.text) === text);
    if (removedIdx >= 0) {
      const [restored] = removed.splice(removedIdx, 1);
      return { ...restored!, id: ++lastId, text };
    }
    return { id: ++lastId, text, start_time: null, end_time: null };
  });

  const unchanged = verses.length === oldVerses.length && verses.every((v, k) => v === oldVerses[k] && v.text === oldTexts[k]);
  if (unchanged) return { verses, removed, unchanged };

  // A verse whose next verse changed no longer ends where it used to: let it end when the next starts
  verses.forEach((v, k) => {
    if (oldNext.has(v) && oldNext.get(v) !== verses[k + 1]) {
      v.end_time = null;
      delete v.lines;
    }
  });
  return { verses, removed, unchanged };
}

/**
 * The verse being sung at `time`, as an index into `verses`, or -1. Only timed verses count: each lasts until the next timed
 * verse starts, the last one until its end. (Before the first timed verse starts there is none.)
 */
export function activeVerseIndex(verses: Verse[], time: number): number {
  const timed = verses.map((verse, index) => ({ verse, index })).filter(({ verse }) => isVerseTimed(verse));
  let active = -1;
  timed.forEach(({ verse, index }, i) => {
    if (time < verse.start_time!) return;
    let endTime: number | null = null;
    if (i + 1 < timed.length) {
      endTime = timed[i + 1]!.verse.start_time!;
    } else if (verse.end_time && verse.end_time > verse.start_time!) {
      endTime = verse.end_time;
    }
    if (endTime === null || time < endTime) active = index;
  });
  return active;
}

/**
 * The first timed verse that is playing at `time` (as the library player and the live stage show them): from its start to
 * the next timed verse's start, the last one to its end (`fallbackEnd` when it has none). Untimed verses are skipped. -1 if none.
 */
export function playingVerseIndex(verses: Verse[], time: number, fallbackEnd: (verse: Verse) => number): number {
  const timed = verses.map((verse, index) => ({ verse, index })).filter(({ verse }) => isVerseTimed(verse));
  for (let i = 0; i < timed.length; i++) {
    const { verse, index } = timed[i]!;
    const next = timed[i + 1];
    const end = next ? next.verse.start_time! : verse.end_time || fallbackEnd(verse);
    if (time >= verse.start_time! && time <= end) return index;
  }
  return -1;
}
