// Putting the server's automatic word timing into the studio's verses.
import { round2 } from "./format.ts";
import type { Line, Verse } from "./types.ts";
import { refreshWordTimes, timedNeighbours, verseHasWords, verseWords } from "./words.ts";

/** When a verse starts and ends, as the server found it (null: no word of the verse was found) */
export interface VerseTiming {
  start_time: number | null;
  end_time: number | null;
}

export type TimingSource = "forced_alignment" | "scribe";

/** One complete timing result returned by the server so the user can switch between Forced Alignment and Scribe */
export interface TimingVersion {
  verses: string[];
  timings: VerseTiming[];
  lines?: (Line[] | null | undefined)[];
}

export type TimingVersions = Partial<Record<TimingSource, TimingVersion>>;

/** Gives every verse its times and word timing; returns how many verses got a start. */
export function applyTimings(verses: Verse[], timings: VerseTiming[], lines: (Line[] | null | undefined)[] | undefined): number {
  let timed = 0;
  timings.forEach((timing, i) => {
    const verse = verses[i]!;
    verse.start_time = timing.start_time;
    verse.end_time = timing.end_time;
    delete verse.lines;
    const verseLines = lines && lines[i];
    if (verseLines) verse.lines = structuredClone(verseLines);
    if (timing.start_time !== null) timed++;
  });
  return timed;
}

/** A repeated verse (or verse ending) heard in the recording that is not written in the lyrics */
export interface SuggestedRepeat {
  after_verse: number | null;
  source_verse: number;
  from_line: number;
  text: string;
  start_time: number;
  end_time: number;
  heard: string;
  message: string;
}

/**
 * Returns a new list of verse texts with the chosen repeat suggestions inserted at their positions.
 * Each repeat's `after_verse` is a 0-based index in `verseTexts`, or `null` to insert before the first verse.
 */
export function insertSuggestedRepeats(verseTexts: readonly string[], repeats: readonly Pick<SuggestedRepeat, "after_verse" | "text">[]): string[] {
  const out: string[] = [];
  for (const r of repeats) if (r.after_verse === null) out.push(r.text);
  verseTexts.forEach((text, i) => {
    out.push(text);
    for (const r of repeats) if (r.after_verse === i) out.push(r.text);
  });
  return out;
}

/**
 * Where a verse is in the server's answer when it timed the whole song: repeats that the lyrics leave out come back as
 * extra verses, so the verse is further down by the ones inserted before it.
 */
export function positionAfterInsertions(index: number, inserted: readonly { index: number }[]): number {
  let at = index;
  for (const ins of inserted) if (ins.index <= at) at++;
  return at;
}

/**
 * Gives one verse the times found for it when it was timed again. It stays between its neighbours, its words keep to its
 * new bounds, and the timed verse before it ends earlier than it starts.
 */
export function applyRetiming(verses: Verse[], verse: Verse, timing: { start_time: number; end_time: number | null }, lines: Line[] | null | undefined): void {
  const { before, after } = timedNeighbours(verses, verses.indexOf(verse));
  verse.start_time = before ? Math.max(timing.start_time, round2(before.start_time! + 0.1)) : timing.start_time;
  verse.end_time = timing.end_time;
  if (after) verse.end_time = round2(Math.max(verse.start_time + 0.1, Math.min(verse.end_time!, after.start_time! - 0.1)));
  delete verse.lines;
  if (lines) verse.lines = lines;
  if (verseHasWords(verse)) {
    // Words keep to the verse's new bounds, and the verse before it ends earlier than this one starts
    verseWords(verse).forEach(({ word }) => {
      word.start_time = round2(Math.max(word.start_time, verse.start_time!));
    });
    refreshWordTimes(verse);
  }
  if (before && typeof before.end_time === "number" && before.end_time > verse.start_time - 0.05) {
    before.end_time = round2(Math.max(before.start_time! + 0.1, verse.start_time - 0.1));
    if (verseHasWords(before)) refreshWordTimes(before);
  }
}
