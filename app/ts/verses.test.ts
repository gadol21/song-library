import { test } from "node:test";
import assert from "node:assert/strict";
import type { Verse } from "./types.ts";
import {
  activeVerseIndex,
  playingVerseIndex,
  alignVerses,
  characterBigrams,
  firstUntimedVerseIndex,
  isVerseTimed,
  normalizeVerseText,
  reconcileVerses,
  splitLyricsIntoVerses,
  textSimilarity,
} from "./verses.ts";

const verse = (id: number, text: string, start: number | null = null, end: number | null = null): Verse => ({ id, text, start_time: start, end_time: end });

test("verses are the paragraphs, with their lines trimmed", () => {
  assert.deepEqual(splitLyricsIntoVerses("a\n b \n\n\n  \nc\n\n"), ["a\nb", "c"]);
  assert.deepEqual(splitLyricsIntoVerses(""), []);
  assert.deepEqual(splitLyricsIntoVerses("one\ntwo"), ["one\ntwo"]);
  assert.equal(normalizeVerseText("  x  \n\n y "), "x\ny");
});

test("timed verses", () => {
  assert.ok(isVerseTimed(verse(1, "a", 0)));
  assert.ok(isVerseTimed(verse(1, "a", 3.5)));
  assert.ok(!isVerseTimed(verse(1, "a", null)));
  assert.ok(!isVerseTimed({ id: 1, text: "a" } as Verse));
  assert.ok(!isVerseTimed(verse(1, "a", -1)));
  assert.equal(firstUntimedVerseIndex([verse(1, "a", 1), verse(2, "b", 2), verse(3, "c")]), 2);
  assert.equal(firstUntimedVerseIndex([verse(1, "a", 1)]), 1);
  assert.equal(firstUntimedVerseIndex([]), 0);
});

test("similarity of texts", () => {
  const sim = (a: string, b: string) => textSimilarity(characterBigrams(a), characterBigrams(b));
  assert.equal(sim("same", "same"), 1);
  assert.equal(sim("abc", "xyz"), 0);
  assert.equal(sim("", "abc"), 0);
  assert.ok(sim("hello world", "hello there world") > 0.7);
  assert.ok(sim("hello world", "completely different") < 0.3);
});

test("old verses are lined up with new texts in order", () => {
  const old = [verse(1, "first verse here"), verse(2, "second verse here"), verse(3, "third verse here")];
  assert.deepEqual(alignVerses(old, ["first verse here", "second verse here", "third verse here"]), [0, 1, 2]);
  assert.deepEqual(alignVerses(old, ["second verse here", "third verse here"]), [1, 2]);
  assert.deepEqual(alignVerses(old, ["first verse here", "brand new text xyz", "third verse here"]), [0, -1, 2]);
  assert.deepEqual(alignVerses(old, ["first verse here edited", "second verse here"]), [0, 1]);
  assert.deepEqual(alignVerses([], ["a b c d"]), [-1]);
  assert.deepEqual(alignVerses(old, []), []);
});

test("nothing changed: the same verse objects come back", () => {
  const old = [verse(1, "line one", 1, 4), verse(2, "line two", 5, 8)];
  const result = reconcileVerses(old, ["line one", "line two"], []);
  assert.ok(result.unchanged);
  assert.equal(result.verses[0], old[0]);
  assert.equal(result.verses[1], old[1]);
  assert.equal(old[0]!.end_time, 4);
});

test("an edited verse keeps its timing and the verse before it loses its end", () => {
  const old = [verse(1, "the first verse text", 1, 4), verse(2, "the second verse text", 5, 8), verse(3, "the third verse text", 9, 12)];
  old[0]!.lines = [];
  const result = reconcileVerses(old, ["the first verse text", "the second verse TEXT here", "the third verse text"], []);
  assert.ok(!result.unchanged);
  assert.equal(result.verses[1], old[1]);
  assert.equal(result.verses[1]!.text, "the second verse TEXT here");
  assert.equal(result.verses[1]!.start_time, 5);
  // the next verse is the same object, so the first verse still ends where it did
  assert.equal(result.verses[0]!.end_time, 4);
  assert.ok(result.verses[0]!.lines);
});

test("a new verse is untimed and takes the next free id", () => {
  const old = [verse(1, "alpha beta gamma", 1, 4), verse(7, "delta epsilon zeta", 5, 8)];
  const result = reconcileVerses(old, ["alpha beta gamma", "something entirely new", "delta epsilon zeta"], []);
  assert.deepEqual(
    result.verses.map((v) => v.id),
    [1, 8, 7],
  );
  assert.equal(result.verses[1]!.start_time, null);
  // the verse before the new one now ends when the next starts
  assert.equal(result.verses[0]!.end_time, null);
  assert.equal(old[1]!.end_time, 8);
});

test("a timed verse that was cut comes back with its timing when its text does", () => {
  const old = [verse(1, "alpha beta gamma", 1, 4), verse(2, "delta epsilon zeta", 5, 8)];
  const cut = reconcileVerses(old, ["alpha beta gamma"], []);
  assert.equal(cut.verses.length, 1);
  assert.equal(cut.removed.length, 1);
  const back = reconcileVerses(cut.verses, ["alpha beta gamma", "delta epsilon zeta"], cut.removed);
  assert.equal(back.removed.length, 0);
  assert.equal(back.verses[1]!.start_time, 5);
  assert.equal(back.verses[1]!.end_time, 8);
  assert.equal(back.verses[1]!.id, 2); // ids are handed out after the highest one still in use
});

test("untimed verses are not remembered, and only the latest 100 timed ones are", () => {
  const untimed = reconcileVerses([verse(1, "alpha beta gamma")], [], []);
  assert.equal(untimed.removed.length, 0);
  const many = Array.from({ length: 120 }, (_, i) => verse(i + 1, `unique verse number ${i} xq${i}`, i, i + 1));
  const result = reconcileVerses(many, [], []);
  assert.equal(result.removed.length, 100);
  assert.equal(result.removed[0]!.id, 21);
});

test("lyrics emptied", () => {
  const result = reconcileVerses([verse(1, "a b", 1, 2)], [], []);
  assert.deepEqual(result.verses, []);
  assert.ok(!result.unchanged);
});

test("the active verse lasts until the next timed verse starts", () => {
  const verses = [verse(1, "a", 2, 5), verse(2, "b"), verse(3, "c", 8, 10)];
  assert.equal(activeVerseIndex(verses, 1), -1);
  assert.equal(activeVerseIndex(verses, 2), 0);
  assert.equal(activeVerseIndex(verses, 7.9), 0); // the untimed verse is skipped, so verse 1 lasts until 8
  assert.equal(activeVerseIndex(verses, 8), 2);
  assert.equal(activeVerseIndex(verses, 9.99), 2);
  assert.equal(activeVerseIndex(verses, 10), -1); // the last one ends at its end time
});

test("a last verse without an end lasts for ever", () => {
  assert.equal(activeVerseIndex([verse(1, "a", 2)], 999), 0);
  assert.equal(activeVerseIndex([verse(1, "a", 2, 2)], 999), 0);
  assert.equal(activeVerseIndex([], 3), -1);
});

test("the playing verse runs from its start to the next verse's start", () => {
  const verses = [verse(1, "a", 2, 4), verse(2, "b", 6, 9), verse(3, "c", 12)];
  const at = (time: number) => playingVerseIndex(verses, time, (v) => v.start_time! + 6);
  assert.equal(at(1), -1);
  assert.equal(at(2), 0);
  assert.equal(at(5), 0); // up to the next verse, not just to its own end
  assert.equal(at(6), 0); // the end counts: the first match wins
  assert.equal(at(6.1), 1);
  assert.equal(at(12), 1);
  assert.equal(at(12.1), 2);
  assert.equal(at(18), 2); // the last verse has no end: the fallback
  assert.equal(at(18.1), -1);
});

test("the last verse's own end wins over the fallback", () => {
  const verses = [verse(1, "a", 2, 4)];
  assert.equal(
    playingVerseIndex(verses, 4, () => 99),
    0,
  );
  assert.equal(
    playingVerseIndex(verses, 4.5, () => 99),
    -1,
  );
});

test("playingVerseIndex skips untimed verses instead of coercing null to 0", () => {
  const verses = [verse(1, "a", 2, 4), verse(2, "untimed"), verse(3, "c", 10, 14)];
  const at = (time: number) => playingVerseIndex(verses, time, (v) => v.start_time! + 6);
  assert.equal(at(0), -1);
  assert.equal(at(5), 0); // runs until the next timed verse (verse 3 at 10)
  assert.equal(at(10.5), 2);
});
