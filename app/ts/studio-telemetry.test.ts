import assert from "node:assert/strict";
import test from "node:test";
import { StudioSessionTracker, medianOf } from "./studio-telemetry.ts";

test("medianOf computes odd, even, and empty medians", () => {
  assert.equal(medianOf([]), undefined);
  assert.equal(medianOf([100]), 100);
  assert.equal(medianOf([300, 100, 200]), 200);
  assert.equal(medianOf([100, 200, 400, 500]), 300);
  assert.equal(medianOf([Number.NaN, -5, 150]), 150);
});

test("StudioSessionTracker emits nothing when untouched and deduplicates consecutive flushes", () => {
  const tracker = new StudioSessionTracker(1000);
  assert.equal(tracker.consumeSummary({ title: "Song" }, 5000), null);

  // Typing / autosaving marks dirty in memory without producing intermediate events
  tracker.markDirty();
  tracker.markDirty();
  tracker.recordWordEdit(50);
  tracker.recordWordEdit(150);
  tracker.recordWordEdit(250);
  tracker.recordVerseEdit(500);
  tracker.recordVerseClear(2);
  tracker.recordAutosaveError();

  const first = tracker.consumeSummary(
    {
      song_id: "my-song",
      attempt_id: "att-1",
      title: "My Song",
      artist: "Singer",
      audio_mode: "singer_only",
      theme: "aurora",
      has_word_timing: true,
      singer_recorded: false,
    },
    11_500,
  );
  assert.deepEqual(first, {
    event_type: "studio_session",
    song_id: "my-song",
    attempt_id: "att-1",
    title: "My Song",
    artist: "Singer",
    audio_mode: "singer_only",
    theme: "aurora",
    has_word_timing: true,
    singer_recorded: false,
    duration_sec: 10.5,
    manual_word_edits: 3,
    manual_verse_edits: 1,
    cleared_verses: 2,
    median_edit_delta_ms: 200,
    autosave_errors: 1,
  });

  // Immediately calling consumeSummary again (e.g. visibilitychange followed by pagehide) emits nothing
  assert.equal(tracker.consumeSummary({ title: "My Song" }, 12_000), null);
});
