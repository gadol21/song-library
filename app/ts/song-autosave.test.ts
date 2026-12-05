import assert from "node:assert/strict";
import test from "node:test";
import { FALLBACK_SONG_TITLE, canAutosaveSong, fallbackTitle, recordingTrimAction, songDurationForSave } from "./song-autosave.ts";

test("fallbackTitle prefers typed title, then saved title, then audio filename, then placeholder", () => {
  assert.equal(fallbackTitle("  עוד לא תמו  ", "ישן", ["file.mp3"]), "עוד לא תמו");
  assert.equal(fallbackTitle("", "שיר קיים", ["file.mp3"]), "שיר קיים");
  assert.equal(fallbackTitle("   ", null, ["My Song.mp3"]), "My Song");
  assert.equal(fallbackTitle("", null, [null, "My Song-recording.wav"]), "My Song");
  assert.equal(fallbackTitle("", null, ["singer-recording.wav", "karaoke.mp3"]), FALLBACK_SONG_TITLE);
  assert.equal(fallbackTitle("", null, []), FALLBACK_SONG_TITLE);
});

test("canAutosaveSong waits for real content on a new song and never autosaves a video conversion", () => {
  const empty = {
    convertingVideoSong: false,
    hasExistingSong: false,
    hasLyrics: false,
    hasKaraoke: false,
    hasSinger: false,
    hasBackground: false,
  };
  assert.equal(canAutosaveSong(empty), false);
  assert.equal(canAutosaveSong({ ...empty, hasLyrics: true }), true);
  assert.equal(canAutosaveSong({ ...empty, hasKaraoke: true }), true);
  assert.equal(canAutosaveSong({ ...empty, hasSinger: true }), true);
  assert.equal(canAutosaveSong({ ...empty, hasBackground: true }), true);
  assert.equal(canAutosaveSong({ ...empty, hasExistingSong: true }), true);
  assert.equal(canAutosaveSong({ ...empty, hasExistingSong: true, hasSinger: true, convertingVideoSong: true }), false);
});

test("recordingTrimAction trims once, does not re-trim on later edits, and restores when unchecked or re-recorded full", () => {
  const base = {
    recordingTrimSeconds: 60 as number | null,
    recordingTrimApplied: null as number | null,
    trimChecked: true,
    singerRecorded: true,
    recordingStale: false,
    hasNewSingerFile: true,
    hasNewKaraokeFile: false,
    hasFullAudio: false,
    audioTrimStart: 0,
    applyingManualCut: false,
  };

  // First autosave after short recording trims to 60s
  assert.deepEqual(recordingTrimAction(base), { trimTo: 60, restoreFull: false });

  // Later text edit while already trimmed to 60s does not trim again or restore
  assert.deepEqual(recordingTrimAction({ ...base, recordingTrimApplied: 60, hasNewSingerFile: false, hasFullAudio: true }), {
    trimTo: null,
    restoreFull: false,
  });

  // Unchecking the trim box restores the kept full-length audio
  assert.deepEqual(recordingTrimAction({ ...base, trimChecked: false, recordingTrimApplied: 60, hasNewSingerFile: false, hasFullAudio: true }), {
    trimTo: null,
    restoreFull: true,
  });

  // Re-checking the trim box trims again
  assert.deepEqual(recordingTrimAction({ ...base, trimChecked: true, recordingTrimApplied: null, hasNewSingerFile: false, hasFullAudio: false }), {
    trimTo: 60,
    restoreFull: false,
  });

  // Re-recording the full song restores full audio
  assert.deepEqual(recordingTrimAction({ ...base, recordingTrimSeconds: null, recordingTrimApplied: null, hasNewSingerFile: true, hasFullAudio: true }), {
    trimTo: null,
    restoreFull: true,
  });

  // Re-recording a different short length trims to the new length
  assert.deepEqual(recordingTrimAction({ ...base, recordingTrimSeconds: 95, recordingTrimApplied: 60, hasNewSingerFile: true, hasFullAudio: true }), {
    trimTo: 95,
    restoreFull: false,
  });

  // Manual start cut disables restoring full audio
  assert.deepEqual(
    recordingTrimAction({ ...base, trimChecked: false, recordingTrimApplied: 60, hasNewSingerFile: false, hasFullAudio: true, audioTrimStart: 5 }),
    { trimTo: null, restoreFull: false },
  );

  // Applying a manual cut overrides recording trim
  assert.deepEqual(recordingTrimAction({ ...base, applyingManualCut: true }), { trimTo: null, restoreFull: false });
});

test("songDurationForSave handles empty verses and unloaded audio safely", () => {
  assert.equal(songDurationForSave(90, 180, [], 200), 90);
  assert.equal(songDurationForSave(null, 180, [], 200), 180);
  assert.equal(
    songDurationForSave(
      null,
      NaN,
      [
        { start_time: 10, end_time: 20 },
        { start_time: 30, end_time: null },
      ],
      0,
    ),
    36,
  );
  assert.equal(songDurationForSave(null, NaN, [], 125), 125);
  assert.equal(songDurationForSave(null, NaN, [], undefined), 0);
});
