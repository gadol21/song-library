import { test } from "node:test";
import assert from "node:assert/strict";
import type { Line, Verse } from "./types.ts";
import {
  applyRetiming,
  applyTimings,
  countWordStatuses,
  expandMinifiedVerses,
  findMinifiedVerses,
  formatConfidenceLabel,
  formatQualitySummary,
  insertSuggestedRepeats,
  positionAfterInsertions,
  verseQualityBadge,
} from "./timing-results.ts";
import type { ForcedAlignmentQuality } from "./timing-results.ts";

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
  // replace_verse expands a minified verse in place, and can be combined with insertions
  assert.deepEqual(
    insertSuggestedRepeats(
      ["v1", "full chorus\nline 2", "v2", "full chorus..."],
      [
        { after_verse: 3, replace_verse: 3, text: "full chorus\nline 2" },
        { after_verse: 3, text: "outro" },
      ],
    ),
    ["v1", "full chorus\nline 2", "v2", "full chorus\nline 2", "outro"],
  );
});

test("findMinifiedVerses detects ellipsis-abbreviated choruses and expands them", () => {
  const fullChorus = "הכל פתוח עוד לא מאוחר\nמצב הרוח ישתפר מחר\nזה יתכן, זה אפשרי -\nכל עוד אנחנו כאן שרים.";
  const verses = [
    "ראיתי ת'כנרת זוהרת בטורקיז\nוגל סגול כהה הריע והתיז",
    fullChorus,
    "בתל אביב טיילתי חופשי מדאגה\nלאן שהסתכלתי הייתה לי חגיגה",
    "הכל פתוח עוד לא מאוחר...",
    "סיום קצר...",
  ];
  const matches = findMinifiedVerses(verses);
  assert.equal(matches.length, 1);
  assert.equal(matches[0]!.target_verse, 3);
  assert.equal(matches[0]!.source_verse, 1);
  assert.equal(matches[0]!.expanded_text, fullChorus);

  const expanded = expandMinifiedVerses(verses, matches);
  assert.equal(expanded[3], fullChorus);
  assert.equal(expanded[4], "סיום קצר...");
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

test("formatQualitySummary, verseQualityBadge, and countWordStatuses highlight unfitted verses and lines", () => {
  const quality: ForcedAlignmentQuality = {
    accepted: true,
    level: "partial",
    reason: "ok",
    properly_timed: 18,
    total_words: 20,
    shared_anchors: 16,
    agreeing_anchors: 15,
    loss: 0.14,
    unfitted_verses: [2],
    unfitted_lines: [{ verse: 0, line: 1, text: "bad line", reason: "mismatched_with_scribe" }],
    verses: [
      {
        verse: 0,
        status: "partial",
        properly_timed: 8,
        total_words: 8,
        shared_anchors: 6,
        agreeing_anchors: 5,
        reason: "unfitted_lines",
        unfitted_lines: [{ line: 1, text: "bad line", reason: "mismatched_with_scribe" }],
        lines: [
          [{ text: "good", status: "ok", fa_start: 1, fa_end: 1.4, scribe_start: 1, scribe_end: 1.4 }],
          [{ text: "bad", status: "mismatch", fa_start: 2, fa_end: 2.4, scribe_start: 4.5, scribe_end: 4.9 }],
        ],
      },
      {
        verse: 1,
        status: "good",
        properly_timed: 6,
        total_words: 6,
        shared_anchors: 6,
        agreeing_anchors: 6,
        reason: "ok",
        unfitted_lines: [],
        lines: [
          [
            { text: "fine", status: "ok", fa_start: 6, fa_end: 6.4, scribe_start: 6, scribe_end: 6.4, loss: 1.2, confidence: "high" },
            { text: "uncertain", status: "low_confidence", fa_start: 6.5, fa_end: 6.9, scribe_start: null, scribe_end: null, loss: 6.4, confidence: "low" },
          ],
        ],
      },
      {
        verse: 2,
        status: "unfitted",
        properly_timed: 4,
        total_words: 6,
        shared_anchors: 0,
        agreeing_anchors: 0,
        reason: "not_heard_by_scribe",
        unfitted_lines: [],
        lines: [
          [
            { text: "skip1", status: "collapsed", fa_start: null, fa_end: null, scribe_start: null, scribe_end: null },
            { text: "skip2", status: "stretched", fa_start: 8, fa_end: 20, scribe_start: null, scribe_end: null },
            { text: "skip3", status: "unheard", fa_start: 10, fa_end: 10.4, scribe_start: null, scribe_end: null },
          ],
        ],
      },
    ],
  };

  const summary = formatQualitySummary(quality);
  assert.equal(summary.level, "partial");
  assert.ok(summary.label.includes("בית 3 לא הותאם"), summary.label);
  assert.ok(summary.label.includes("פער מול התמלול בשורה 1"), summary.label);

  const counts = countWordStatuses(quality);
  assert.deepEqual(counts, { ok: 2, mismatch: 1, lowConfidence: 1, bad: 3 });

  assert.equal(formatConfidenceLabel("high"), "גבוה");
  assert.equal(formatConfidenceLabel("medium"), "בינוני");
  assert.equal(formatConfidenceLabel("low"), "נמוך");
  assert.equal(formatConfidenceLabel(null), null);

  const partialBadge = verseQualityBadge(quality.verses[0]);
  assert.equal(partialBadge?.kind, "partial");
  assert.equal(partialBadge?.text, "פער מול התמלול בשורה 2");

  const collapsedLineBadge = verseQualityBadge({
    ...quality.verses[0]!,
    unfitted_lines: [{ line: 1, text: "bad line", reason: "collapsed_or_missing" }],
  });
  assert.equal(collapsedLineBadge?.kind, "partial");
  assert.equal(collapsedLineBadge?.text, "שורה 2 לא הותאמה");

  const verseMismatchBadge = verseQualityBadge({
    ...quality.verses[0]!,
    reason: "mismatched_with_scribe",
    unfitted_lines: [],
  });
  assert.equal(verseMismatchBadge?.kind, "partial");
  assert.equal(verseMismatchBadge?.text, "פער מול התמלול");

  assert.equal(verseQualityBadge(quality.verses[1]), null);

  const unfittedBadge = verseQualityBadge(quality.verses[2]);
  assert.equal(unfittedBadge?.kind, "unfitted");
  assert.equal(unfittedBadge?.text, "לא הותאם היטב");
  assert.ok(unfittedBadge?.title.includes("לא זוהה"), unfittedBadge?.title);
});
