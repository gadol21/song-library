import { test } from "node:test";
import assert from "node:assert/strict";
import type { Line, Verse } from "./types.ts";
import { applyRetiming, applyTimings, insertSuggestedRepeats, positionAfterInsertions } from "./timing-results.ts";

const verse = (id: number, text: string, start: number | null = null, end: number | null = null): Verse => ({ id, text, start_time: start, end_time: end });
const lineOf = (text: string, start: number): Line => ({
  text,
  start_time: start,
  end_time: start + 1,
  words: text.split(" ").map((w, i) => ({ text: w, start_time: start + i * 0.3, end_time: start + i * 0.3 + 0.3 })),
});

test("every verse gets the times and words the server found", () => {
  const verses = [verse(1, "a b", 9, 9), verse(2, "c d"), verse(3, "e f")];
  verses[0]!.lines = [lineOf("old", 9)];
  const timed = applyTimings(
    verses,
    [
      { start_time: 1, end_time: 3 },
      { start_time: null, end_time: null },
      { start_time: 5, end_time: 7 },
    ],
    [[lineOf("a b", 1)], null, undefined],
  );
  assert.equal(timed, 2);
  assert.deepEqual(
    verses.map((v) => v.start_time),
    [1, null, 5],
  );
  assert.deepEqual(
    verses.map((v) => v.end_time),
    [3, null, 7],
  );
  assert.equal(verses[0]!.lines![0]!.text, "a b");
  assert.equal(verses[1]!.lines, undefined);
  assert.equal(verses[2]!.lines, undefined);
});

test("chosen repeat suggestions are inserted at their positions in order", () => {
  const base = ["v1", "chorus", "v2"];
  assert.deepEqual(insertSuggestedRepeats(base, []), base);
  assert.deepEqual(insertSuggestedRepeats(base, [{ after_verse: 2, text: "chorus" }]), ["v1", "chorus", "v2", "chorus"]);
  assert.deepEqual(
    insertSuggestedRepeats(base, [
      { after_verse: null, text: "intro" },
      { after_verse: 0, text: "end1" },
      { after_verse: 0, text: "end2" },
      { after_verse: 2, text: "chorus" },
    ]),
    ["intro", "v1", "end1", "end2", "chorus", "v2", "chorus"],
  );
});

test("a verse is further down by the verses inserted before it", () => {
  assert.equal(positionAfterInsertions(2, []), 2);
  assert.equal(positionAfterInsertions(2, [{ index: 5 }]), 2);
  assert.equal(positionAfterInsertions(2, [{ index: 1 }]), 3);
  assert.equal(positionAfterInsertions(2, [{ index: 1 }, { index: 3 }]), 4);
  assert.equal(positionAfterInsertions(0, [{ index: 0 }]), 1);
});

test("a verse timed again stays between its neighbours", () => {
  const before = verse(1, "first", 2, 9.9);
  const middle = verse(2, "x y", null, null);
  const after = verse(3, "third", 12, 15);
  const verses = [before, middle, after];
  applyRetiming(verses, middle, { start_time: 1, end_time: 20 }, null);
  // not before the verse before it has started, not after the one after it
  assert.equal(middle.start_time, 2.1);
  assert.equal(middle.end_time, 11.9);
  assert.equal(before.end_time, 2.1); // it ends a moment after it starts, not later than the next verse starts
});

test("the verse before makes room, and words keep to the new start", () => {
  const before = verse(1, "first", 2, 9.5);
  const middle = verse(2, "aa bb", 10, 12);
  const verses = [before, middle];
  applyRetiming(verses, middle, { start_time: 9.2, end_time: 12 }, [lineOf("aa bb", 8.9)]);
  assert.equal(middle.start_time, 9.2);
  const words = middle.lines![0]!.words;
  assert.ok(
    words.every((w) => w.start_time >= 9.2),
    JSON.stringify(words),
  );
  assert.equal(middle.lines![0]!.start_time, words[0]!.start_time);
  assert.equal(before.end_time, 9.1);
});

test("applyTimings clones word lines so editing one version does not mutate cached alternatives", () => {
  const verses = [verse(1, "a b")];
  const cachedLines = [[lineOf("a b", 1)]];
  applyTimings(verses, [{ start_time: 1, end_time: 2 }], cachedLines);
  verses[0]!.lines![0]!.words[0]!.start_time = 9.9;
  assert.equal(cachedLines[0]![0]!.words[0]!.start_time, 1);
});
