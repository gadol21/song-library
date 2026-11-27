import { test } from "node:test";
import assert from "node:assert/strict";
import type { Verse } from "./types.ts";
import { firstUntappedIndex, moveVerseStart, refreshWordTimes, setWordStart, verseHasWords, verseWords, wordFill, WORD_GAP } from "./words.ts";

function timedVerse(id = 1, start = 10): Verse {
  return {
    id,
    text: "hello big world\nsecond line",
    start_time: start,
    end_time: start + 6,
    lines: [
      {
        text: "hello big world",
        start_time: start,
        end_time: start + 3,
        words: [
          { text: "hello", start_time: start, end_time: start + 1 },
          { text: "big", start_time: start + 1, end_time: start + 2 },
          { text: "world", start_time: start + 2, end_time: start + 3 },
        ],
      },
      {
        text: "second line",
        start_time: start + 3,
        end_time: start + 6,
        words: [
          { text: "second", start_time: start + 3, end_time: start + 4.5 },
          { text: "line", start_time: start + 4.5, end_time: start + 6 },
        ],
      },
    ],
  };
}
const starts = (v: Verse) => verseWords(v as never).map((r) => r.word.start_time);

test("words can be edited while they match the text", () => {
  assert.ok(verseHasWords(timedVerse()));
  const edited = timedVerse();
  edited.text = "hello big world\nsecond line changed";
  assert.ok(!verseHasWords(edited));
  const oneLine = timedVerse();
  oneLine.text = "hello big world";
  assert.ok(!verseHasWords(oneLine));
  const untimed = timedVerse();
  untimed.start_time = null;
  assert.ok(!verseHasWords(untimed));
  const noLines = timedVerse();
  delete noLines.lines;
  assert.ok(!verseHasWords(noLines));
});

test("words of a language written without spaces are single characters", () => {
  const verse: Verse = {
    id: 1,
    text: "ありがとう 世界",
    start_time: 1,
    end_time: 5,
    lines: [
      {
        text: "ありがとう 世界",
        start_time: 1,
        end_time: 5,
        words: ["あ", "り", "が", "と", "う", "世", "界"].map((t, i) => ({ text: t, start_time: 1 + i / 2, end_time: 1.5 + i / 2 })),
      },
    ],
  };
  assert.ok(verseHasWords(verse));
});

test("moving a verse moves its words with it", () => {
  const verse = timedVerse(1, 10);
  moveVerseStart(verse, 12);
  assert.deepEqual(starts(verse), [12, 13, 14, 15, 16.5]);
  assert.equal(verse.start_time, 12);
  assert.equal(verse.end_time, 18);
  assert.equal(verse.lines![0]!.start_time, 12);
});

test("a verse without words just starts there, and loses stale lines", () => {
  const verse = timedVerse();
  verse.text = "changed";
  moveVerseStart(verse, 3);
  assert.equal(verse.start_time, 3);
  assert.equal(verse.lines, undefined);
  moveVerseStart(verse, -4);
  assert.equal(verse.start_time, 0);
});

test("a word stays between its neighbours", () => {
  const verse = timedVerse(1, 10);
  const verses = [verse];
  setWordStart(verses, verse as never, { li: 0, wi: 1 }, 10.5);
  assert.deepEqual(starts(verse).slice(0, 3), [10, 10.5, 12]);
  // too early: clamped to just after the previous word
  setWordStart(verses, verse as never, { li: 0, wi: 1 }, 5);
  assert.equal(starts(verse)[1], 10 + WORD_GAP);
  // too late: clamped to just before the next word
  setWordStart(verses, verse as never, { li: 0, wi: 1 }, 99);
  assert.equal(starts(verse)[1], 12 - WORD_GAP);
  // ends follow the next word's start
  assert.equal(verse.lines![0]!.words[1]!.end_time, 12);
});

test("the first word is where the verse starts, and the verse before makes room", () => {
  const before = timedVerse(1, 2);
  before.end_time = 9.9;
  const verse = timedVerse(2, 10);
  const verses = [before, verse];
  setWordStart(verses, verse as never, { li: 0, wi: 0 }, 9.5);
  assert.equal(verse.start_time, 9.5);
  assert.equal(before.end_time, 9.4);
  // the first word cannot go before the previous verse has started
  setWordStart(verses, verse as never, { li: 0, wi: 0 }, 0);
  assert.equal(verse.start_time, 2.1);
});

test("a verse's end is kept unless it leaves no room for the last word", () => {
  const verse = timedVerse(1, 10);
  verse.end_time = 12;
  refreshWordTimes(verse as never);
  assert.equal(verse.end_time, 15.3); // the last word starts at 14.5, and gets 0.8 s
});

test("a word fills in from its start to its end", () => {
  assert.equal(wordFill(2, 4, 1), 0);
  assert.equal(wordFill(2, 4, 2), 0);
  assert.equal(wordFill(2, 4, 3), 0.5);
  assert.equal(wordFill(2, 4, 9), 1);
  assert.equal(wordFill(2, 2, 2.1), 1); // an instant word
  assert.equal(wordFill(2, 2, 2), 0);
});

test("tapping a verse's words one by one", async () => {
  const { startVerseWords, tapWord, verseHasWords, splitWords } = await import("./words.ts");
  assert.deepEqual(splitWords("שלום עולם"), ["שלום", "עולם"]);
  assert.deepEqual(splitWords("ありがとう"), ["あ", "り", "が", "と", "う"]);
  const verse: Verse = { id: 1, text: "one two\nthree", start_time: null, end_time: null };
  assert.ok(startVerseWords(verse, 5));
  assert.ok(verseHasWords(verse));
  assert.equal(tapWord(verse as never, 0, 5), false);
  assert.equal(tapWord(verse as never, 1, 5.5), false);
  assert.equal(tapWord(verse as never, 2, 7), true);
  const starts = verse.lines!.flatMap((l) => l.words.map((w) => w.start_time));
  assert.deepEqual(starts, [5, 5.5, 7]);
  assert.equal(verse.start_time, 5);
  assert.equal(verse.end_time, 7.8);
});

test("clearing words from an index leaves the earlier words and makes the rest provisional", async () => {
  const { clearWordsFrom } = await import("./words.ts");
  const verse = timedVerse();
  const before = verseWords(verse as never).map((r) => r.word.start_time);
  clearWordsFrom(verse as never, 2);
  const after = verseWords(verse as never).map((r) => r.word.start_time);
  assert.deepEqual(after.slice(0, 2), before.slice(0, 2));
  assert.ok(after[2]! > after[1]! && after[3]! > after[2]!);
  assert.equal(verse.start_time, before[0]);
});

test("only the verse being tapped keeps its later words uncolored", () => {
  const progress = { verseId: 5, next: 6 };
  assert.equal(firstUntappedIndex(progress, 5, 5), 6);
  // Leftover progress after an automatic timing moved on to another verse (or finished them all)
  assert.equal(firstUntappedIndex(progress, 5, 7), Infinity);
  assert.equal(firstUntappedIndex(progress, 5, undefined), Infinity);
  assert.equal(firstUntappedIndex(progress, 7, 7), Infinity);
  assert.equal(firstUntappedIndex(null, 5, 5), Infinity);
});

import { alignWords, remapVerseWords, replaceWordInText } from "./words.ts";

test("editing a verse's words keeps the times of the words that stay", () => {
  const v = timedVerse(1, 10);
  v.text = "hello small world\nsecond line";
  remapVerseWords(v);
  const all = verseWords(v as never).map((r) => [r.word.text, r.word.start_time]);
  assert.equal(all[0]![1], 10);
  assert.equal(all[1]![0], "small");
  assert.equal(all[1]![1], 11);
  assert.equal(all[2]![1], 12);
  assert.ok(verseHasWords(v));
});

test("an added word goes between its neighbours and a removed one is gone", () => {
  const v = timedVerse(1, 10);
  v.text = "hello big brave world\nsecond line";
  remapVerseWords(v);
  const w = verseWords(v as never).map((r) => r.word);
  assert.deepEqual(
    w.map((x) => x.text),
    ["hello", "big", "brave", "world", "second", "line"],
  );
  assert.ok(w[2]!.start_time > w[1]!.start_time && w[2]!.start_time < w[3]!.start_time);
  assert.equal(w[3]!.start_time, 12);
  v.text = "hello world\nsecond line";
  remapVerseWords(v);
  assert.deepEqual(
    verseWords(v as never).map((r) => r.word.text),
    ["hello", "world", "second", "line"],
  );
  assert.ok(verseHasWords(v));
});

test("alignment and text replacement", () => {
  assert.deepEqual(alignWords(["a", "b", "c"], ["a", "x", "c"]), [0, 1, 2]);
  assert.deepEqual(alignWords(["a", "c"], ["a", "b", "c"]), [0, -1, 1]);
  assert.equal(replaceWordInText("one two\nthree", 0, 1, "2 2b"), "one 2 2b\nthree");
  assert.equal(replaceWordInText("one two\nthree", 1, 0, ""), "one two");
});

test("the same words in another order take the times by position", () => {
  const v = timedVerse(1, 10);
  v.text = "world hello big\nline second";
  remapVerseWords(v);
  const w = verseWords(v as never).map((r) => [r.word.text, r.word.start_time]);
  assert.deepEqual(w, [
    ["world", 10],
    ["hello", 11],
    ["big", 12],
    ["line", 13],
    ["second", 14.5],
  ]);
});
