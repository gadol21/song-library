import { test } from "node:test";
import assert from "node:assert/strict";
import { deriveStatus, karaokeSourceStatus, singerSourceStatus, timingHint, type AudioFacts } from "./audio-status.ts";

const facts = (extra: Partial<AudioFacts> = {}): AudioFacts => ({
  mode: "singer_only",
  hasKaraoke: false,
  hasSinger: false,
  karaokeFromUnkeptSinger: false,
  derived: false,
  stale: false,
  recorded: false,
  recordingStale: false,
  hasLyrics: true,
  ...extra,
});

test("the timing hint says what is missing, in order", () => {
  assert.deepEqual(timingHint(facts({ hasLyrics: false })), { text: "הוסף מילים כדי לתזמן", kind: "missing" });
  assert.equal(timingHint(facts()).text, "חסרה גרסה עם זמר");
  assert.match(timingHint(facts({ karaokeFromUnkeptSinger: true })).text, /בחר שוב את גרסת הזמר/);
  assert.equal(timingHint(facts({ mode: "two_versions", hasSinger: true })).text, "חסרה גרסת קריוקי");
});

test("the timing hint says when the words can be timed", () => {
  assert.deepEqual(timingHint(facts({ hasSinger: true })), { text: "מוכן: תמלול גרסת הזמר ותזמון כל מילה", kind: "ready" });
  assert.equal(timingHint(facts({ mode: "two_versions", hasSinger: true, hasKaraoke: true })).kind, "ready");
  assert.match(timingHint(facts({ mode: "two_versions", hasSinger: true, hasKaraoke: true })).text, /התאמה לגרסת הקריוקי/);
  assert.deepEqual(timingHint(facts({ hasSinger: true, hasTranscript: true })), {
    text: "מוכן: יש כבר תמלול לגרסת הזמר — תבוצע התאמת מילים בלבד",
    kind: "ready",
  });
});

test("the derive status", () => {
  assert.equal(deriveStatus(facts({ stale: true, hasSinger: true })).kind, "warn");
  assert.equal(deriveStatus(facts()).text, "בחר קודם גרסה עם זמר.");
  assert.match(deriveStatus(facts({ karaokeFromUnkeptSinger: true })).text, /נשמר בגרסה ישנה/);
  assert.deepEqual(deriveStatus(facts({ hasSinger: true, hasKaraoke: true, derived: true })).kind, "ok");
  assert.match(deriveStatus(facts({ hasSinger: true, hasKaraoke: true })).text, /נבחרה בנפרד/);
  assert.deepEqual(deriveStatus(facts({ hasSinger: true })), { text: "", kind: "" });
  // a stale karaoke version is reported before anything else
  assert.equal(deriveStatus(facts({ stale: true })).kind, "warn");
});

test("the karaoke source line", () => {
  assert.deepEqual(karaokeSourceStatus(facts({ hasKaraoke: true, derived: true }), { fileName: "k.mp3", saved: false }), {
    text: "נוצר מגרסת הזמר",
    kind: "ok",
  });
  assert.deepEqual(karaokeSourceStatus(facts({ hasKaraoke: true }), { fileName: "k.mp3", saved: false }), { text: "k.mp3", kind: "ok" });
  assert.equal(karaokeSourceStatus(facts({ hasKaraoke: true }), { fileName: null, saved: true }).text, "שמור בספרייה");
  assert.deepEqual(karaokeSourceStatus(facts(), { fileName: null, saved: false }), { text: "טרם נבחרה", kind: "missing" });
  assert.equal(
    karaokeSourceStatus(facts({ hasKaraoke: true, karaokeFromUnkeptSinger: true }), { fileName: null, saved: true }).text,
    "נוצר מגרסת הזמר ונשמר בספרייה",
  );
});

test("the singer source line", () => {
  assert.deepEqual(singerSourceStatus(facts({ hasSinger: true }), { fileName: "s.mp3", saved: false }), { text: "s.mp3", kind: "ok" });
  assert.equal(singerSourceStatus(facts({ hasSinger: true }), { fileName: null, saved: true }).text, "שמור בספרייה");
  assert.deepEqual(singerSourceStatus(facts({ karaokeFromUnkeptSinger: true }), { fileName: null, saved: false }), {
    text: "לא נשמרה (שיר ישן), הקריוקי כבר נוצר ממנה",
    kind: "ok",
  });
  assert.deepEqual(singerSourceStatus(facts(), { fileName: null, saved: false }), { text: "טרם נבחרה", kind: "missing" });
});

test("a recording made in the studio is described as such, and goes stale when the karaoke version changes", () => {
  const recorded = facts({ mode: "two_versions", hasKaraoke: true, hasSinger: true, recorded: true });
  assert.deepEqual(singerSourceStatus(recorded, { fileName: "x.wav", saved: false }), { text: "הוקלטה בסטודיו", kind: "ok" });
  assert.deepEqual(singerSourceStatus(recorded, { fileName: null, saved: true }), { text: "הוקלטה בסטודיו ושמורה בספרייה", kind: "ok" });
  assert.equal(timingHint(recorded).kind, "ready");
  const stale = { ...recorded, recordingStale: true };
  assert.equal(singerSourceStatus(stale, { fileName: "x.wav", saved: false }).kind, "missing");
  assert.deepEqual(timingHint(stale), { text: "ההקלטה נעשתה על גרסת קריוקי אחרת. הקלט מחדש", kind: "missing" });
});
