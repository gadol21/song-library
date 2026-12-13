import assert from "node:assert/strict";
import test from "node:test";
import {
  analyzeSongTiming,
  collectPptxWarnings,
  collectUnapprovedWarnings,
  formatVerseNumbers,
  pptxSongWarning,
  unapprovedSongWarning,
} from "./song-readiness.ts";
import type { Song, Verse } from "./types.ts";

function timedWordVerse(id: number, start: number, end: number, text = "שלום עולם"): Verse {
  const mid = Number(((start + end) / 2).toFixed(2));
  const [w1, w2] = text.split(" ");
  return {
    id,
    text,
    start_time: start,
    end_time: end,
    lines: [
      {
        text,
        start_time: start,
        end_time: end,
        words: [
          { text: w1!, start_time: start, end_time: mid },
          { text: w2!, start_time: mid, end_time: end },
        ],
      },
    ],
  };
}

function baseSong(verses: Verse[], overrides: Partial<Song> = {}): Song {
  return {
    id: "song-1",
    title: "אבניבי",
    has_audio: true,
    verses,
    ...overrides,
  };
}

test("formatVerseNumbers formats single, few, and many verses", () => {
  assert.equal(formatVerseNumbers([]), "");
  assert.equal(formatVerseNumbers([13]), "בית 13");
  assert.equal(formatVerseNumbers([5, 13]), "בתים 5, 13");
  assert.equal(formatVerseNumbers([1, 2, 3, 4, 5, 6]), "בתים 1, 2, 3, 4 ועוד 2");
});

test("fully timed song with word timings has no errors or PowerPoint warnings", () => {
  const song = baseSong([timedWordVerse(1, 10, 15), timedWordVerse(2, 16, 21)]);
  const status = analyzeSongTiming(song);
  assert.equal(status.hasBlockingError, false);
  assert.equal(status.isPartiallyBrokenInStudio, false);
  assert.equal(status.pptxSlidePlanOk, true);
  assert.equal(status.cardErrorText, null);
  assert.equal(status.studioErrorText, null);
  assert.equal(pptxSongWarning(song, true), null);
  assert.equal(pptxSongWarning(song, false), null);
});

test("single untimed verse in an otherwise timed song flags blocking error and PowerPoint warning", () => {
  const song = baseSong([timedWordVerse(1, 10, 15), { id: 2, text: "בית ללא תזמון", start_time: null, end_time: null }, timedWordVerse(3, 25, 30)]);
  const status = analyzeSongTiming(song);
  assert.equal(status.hasBlockingError, true);
  assert.equal(status.isPartiallyBrokenInStudio, true);
  assert.equal(status.pptxSlidePlanOk, false);
  assert.deepEqual(status.untimedVerses, [2]);
  assert.match(status.cardErrorText!, /בית 2/);
  assert.match(status.studioErrorText!, /בית 2/);

  const warnOn = pptxSongWarning(song, true);
  assert.ok(warnOn);
  assert.equal(warnOn.severity, "error");
  assert.match(warnOn.reason, /בית 2/);
  assert.match(warnOn.reason, /המילים לא ייצבעו/);

  const warnOff = pptxSongWarning(song, false);
  assert.ok(warnOff);
  assert.equal(warnOff.severity, "error");
  assert.doesNotMatch(warnOff.reason, /המילים לא ייצבעו/);
});

test("completely untimed song flags library error but not studio partial-break banner", () => {
  const song = baseSong([
    { id: 1, text: "בית ראשון", start_time: null, end_time: null },
    { id: 2, text: "בית שני", start_time: null, end_time: null },
  ]);
  const status = analyzeSongTiming(song);
  assert.equal(status.hasBlockingError, true);
  assert.equal(status.isPartiallyBrokenInStudio, false);
  assert.match(status.cardErrorText!, /אין תזמון לבתים/);

  const warn = pptxSongWarning(song, true);
  assert.ok(warn);
  assert.equal(warn.severity, "error");
  assert.match(warn.reason, /המילים לא ייצבעו/);
});

test("out-of-order verse start_time flags blocking error in card, studio, and export", () => {
  const song = baseSong([timedWordVerse(1, 20, 25), timedWordVerse(2, 10, 15)]);
  const status = analyzeSongTiming(song);
  assert.equal(status.hasBlockingError, true);
  assert.equal(status.isPartiallyBrokenInStudio, true);
  assert.deepEqual(status.outOfOrderVerses, [2]);
  assert.match(status.cardErrorText!, /בית 2/);
  assert.match(status.studioErrorText!, /בית 2/);

  const warn = pptxSongWarning(song, true);
  assert.ok(warn);
  assert.equal(warn.severity, "error");
  assert.match(warn.reason, /המילים לא ייצבעו/);
});

test("all verses timed but missing word timing warns only when word animation is enabled", () => {
  const song = baseSong([timedWordVerse(1, 10, 15), { id: 2, text: "בלי מילים מתוזמנות", start_time: 16, end_time: 21 }]);
  const status = analyzeSongTiming(song);
  assert.equal(status.hasBlockingError, false);
  assert.equal(status.pptxSlidePlanOk, true);
  assert.deepEqual(status.noWordTimingVerses, [2]);

  const warnOn = pptxSongWarning(song, true);
  assert.ok(warnOn);
  assert.equal(warnOn.severity, "warning");
  assert.match(warnOn.reason, /בית 2/);

  assert.equal(pptxSongWarning(song, false), null);
});

test("non-monotonic word times inside a verse are treated as invalid word timing", () => {
  const badWordVerse: Verse = {
    id: 1,
    text: "שלום עולם",
    start_time: 10,
    end_time: 15,
    lines: [
      {
        text: "שלום עולם",
        start_time: 10,
        end_time: 15,
        words: [
          { text: "שלום", start_time: 12, end_time: 13 },
          { text: "עולם", start_time: 11, end_time: 15 },
        ],
      },
    ],
  };
  const song = baseSong([badWordVerse]);
  const status = analyzeSongTiming(song);
  assert.deepEqual(status.noWordTimingVerses, [1]);
  assert.ok(pptxSongWarning(song, true));
});

test("imported karaoke video songs produce no timing errors or warnings", () => {
  const song = baseSong([], { source: "video", has_video: true, has_audio: false });
  const status = analyzeSongTiming(song);
  assert.equal(status.hasBlockingError, false);
  assert.equal(pptxSongWarning(song, true), null);
});

test("collectPptxWarnings gathers warnings across a setlist", () => {
  const ok = baseSong([timedWordVerse(1, 5, 10)], { id: "ok", title: "תקין" });
  const broken = baseSong([timedWordVerse(1, 5, 10), { id: 2, text: "חסר", start_time: null, end_time: null }], { id: "bad", title: "אבניבי" });
  const warnings = collectPptxWarnings([ok, broken], true);
  assert.equal(warnings.length, 1);
  assert.equal(warnings[0]!.title, "אבניבי");
});

test("unapproved AI songs produce non-blocking warnings for PowerPoint and video exports", () => {
  const pending = baseSong([timedWordVerse(1, 5, 10)], { id: "p", title: "ממתין", ai_review_status: "needs_review" });
  const attention = baseSong([timedWordVerse(1, 5, 10)], { id: "a", title: "תקוע", ai_review_status: "needs_attention" });
  const approved = baseSong([timedWordVerse(1, 5, 10)], { id: "ok", title: "מאושר" });

  assert.equal(unapprovedSongWarning(approved), null);
  const wPending = unapprovedSongWarning(pending);
  assert.ok(wPending);
  assert.equal(wPending.severity, "warning");
  assert.match(wPending.reason, /לבדיקה ואישור/);

  const wAttention = unapprovedSongWarning(attention);
  assert.ok(wAttention);
  assert.equal(wAttention.severity, "warning");
  assert.match(wAttention.reason, /טיפול ידני/);

  assert.equal(collectUnapprovedWarnings([approved, pending, attention]).length, 2);
  assert.equal(pptxSongWarning(pending, true)?.severity, "warning");
  assert.equal(pptxSongWarning(attention, false)?.severity, "warning");
});
