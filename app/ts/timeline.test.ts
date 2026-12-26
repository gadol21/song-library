import { test } from "node:test";
import assert from "node:assert/strict";
import type { Verse } from "./types.ts";
import {
  DEFAULT_TIMELINE_DURATION,
  clampDraggedVerseEnd,
  clampDraggedVerseStart,
  computeRailStatus,
  computeRulerTicks,
  computeVerseBlocks,
  downsamplePeaks,
  effectiveTimelineDuration,
  formatShortTime,
  pixelToTime,
  placeholderPeaks,
  recommendedInitialDrawer,
  samplePeakRange,
  timeToPercent,
  waitForMediaReady,
  waveformFetchUrl,
  type MediaReadyTarget,
} from "./timeline.ts";
import { refreshWordTimes, verseHasWords } from "./words.ts";

function makeVerse(id: number, text: string, start: number | null, end: number | null = null): Verse {
  return { id, text, start_time: start, end_time: end };
}

function makeWordVerse(id: number, start: number): Verse {
  return {
    id,
    text: "קבליני אל שירייך",
    start_time: start,
    end_time: start + 4,
    lines: [
      {
        text: "קבליני אל שירייך",
        start_time: start,
        end_time: start + 4,
        words: [
          { text: "קבליני", start_time: start, end_time: start + 1 },
          { text: "אל", start_time: start + 1, end_time: start + 2 },
          { text: "שירייך", start_time: start + 2, end_time: start + 4 },
        ],
      },
    ],
  };
}

test("effectiveTimelineDuration uses audio length, expands for overflowing verses, and falls back sensibly", () => {
  assert.equal(effectiveTimelineDuration(NaN, []), DEFAULT_TIMELINE_DURATION);
  assert.equal(effectiveTimelineDuration(0, [], 125), 125);
  assert.equal(effectiveTimelineDuration(200, [makeVerse(1, "א", 10, 20)]), 200);
  // Verse running past audio duration expands with a small buffer
  assert.equal(effectiveTimelineDuration(100, [makeVerse(1, "א", 95, 110)]), 112);
  // No audio duration, only timed verses -> rounds up nicely
  assert.equal(effectiveTimelineDuration(NaN, [makeVerse(1, "א", 20, 42)]), 50);
});

test("timeToPercent and pixelToTime clamp cleanly inside bounds", () => {
  assert.equal(timeToPercent(50, 200), 25);
  assert.equal(timeToPercent(-5, 200), 0);
  assert.equal(timeToPercent(250, 200), 100);
  assert.equal(timeToPercent(10, 0), 0);

  assert.equal(pixelToTime(150, 100, 200, 100), 25);
  assert.equal(pixelToTime(50, 100, 200, 100), 0);
  assert.equal(pixelToTime(500, 100, 200, 100), 100);
});

test("computeRulerTicks adapts spacing to track width and stays monotonic", () => {
  const wide = computeRulerTicks(180, 1200);
  const narrow = computeRulerTicks(180, 320);
  assert.ok(wide.length > narrow.length);
  assert.equal(wide[0]!.time, 0);
  assert.equal(wide[0]!.label, "0:00");
  for (let i = 1; i < wide.length; i++) {
    assert.ok(wide[i]!.time > wide[i - 1]!.time);
    assert.ok(wide[i]!.leftPct > wide[i - 1]!.leftPct);
  }
  // Zoomed-in track gets finer tick intervals
  const zoomed = computeRulerTicks(180, 4800);
  assert.ok(zoomed[1]!.time <= 5);
  // Narrow track (48s across 780px -> 3s tail = 48.75px < 56px) omits trailing 0:48 so it never overlaps 0:45
  const narrowTail = computeRulerTicks(48, 780);
  assert.equal(narrowTail[narrowTail.length - 1]!.time, 45);
  // Wide track (48s across 1400px -> 3s tail = 87.5px >= 56px) includes trailing 0:48 cleanly
  const wideTail = computeRulerTicks(48, 1400);
  assert.equal(wideTail[wideTail.length - 1]!.time, 48);
});

test("computeVerseBlocks positions timed verses without overlapping neighbors and skips untimed ones", () => {
  const verses = [
    makeVerse(1, "שורה ראשונה\nשורה שנייה", 10, 25),
    makeVerse(2, "בית לא מתוזמן", null, null),
    makeVerse(3, "בית שלישי", 24, 50), // intentionally close to verse 1's end
    makeWordVerse(4, 60),
  ];
  const blocks = computeVerseBlocks(verses, 100);
  assert.equal(blocks.length, 3);
  assert.equal(blocks[0]!.verseIndex, 0);
  assert.equal(blocks[0]!.leftPct, 10);
  // Clamped before next timed verse (24 - 0.05 = 23.95)
  assert.equal(blocks[0]!.end, 23.95);
  assert.equal(blocks[0]!.previewText, "שורה ראשונה");
  assert.equal(blocks[0]!.hasWords, false);

  assert.equal(blocks[1]!.verseIndex, 2);
  assert.equal(blocks[1]!.start, 24);
  assert.equal(blocks[1]!.end, 50);

  assert.equal(blocks[2]!.verseIndex, 3);
  assert.equal(blocks[2]!.hasWords, true);
  assert.equal(blocks[2]!.colorSlot, 3);
});

test("clampDraggedVerseStart keeps verse order and respects word span", () => {
  const verses = [makeVerse(1, "א", 10, 20), makeWordVerse(2, 30), makeVerse(3, "ג", 50, 60)];
  // Cannot drag before previous verse start + gap
  assert.equal(clampDraggedVerseStart(verses, 1, 5, 100), 10.1);
  // Cannot drag past next verse minus verse's word span (lastWordStart 32 -> span 2.1, maxLimit 49.9 -> 47.8)
  assert.equal(clampDraggedVerseStart(verses, 1, 49, 100), 47.8);
  // Free move in the middle
  assert.equal(clampDraggedVerseStart(verses, 1, 35.45, 100), 35.45);
  // First verse clamps to 0
  assert.equal(clampDraggedVerseStart(verses, 0, -4, 100), 0);
});

test("clampDraggedVerseEnd keeps end after last word and before next verse", () => {
  const verses = [makeWordVerse(1, 10), makeVerse(2, "ב", 25, 35)];
  // Verse 1 last word starts at 12.0 -> min end = 12.1
  assert.equal(clampDraggedVerseEnd(verses, 0, 11, 100), 12.1);
  // Next verse starts at 25.0 -> max end = 24.9
  assert.equal(clampDraggedVerseEnd(verses, 0, 30, 100), 24.9);
  // Valid middle resize
  assert.equal(clampDraggedVerseEnd(verses, 0, 18.5, 100), 18.5);
  // Last verse clamps to total duration
  assert.equal(clampDraggedVerseEnd(verses, 1, 120, 100), 100);

  // Floating-point regression: 24.06 + 0.1 === 24.160000000000004 in IEEE-754; refreshWordTimes must keep rounded 24.16
  const fpVerse = makeWordVerse(3, 22.06); // last word starts at 24.06
  const fpVerses = [fpVerse, makeVerse(4, "ג", 30, 35)];
  const clamped = clampDraggedVerseEnd(fpVerses, 0, 23.5, 48);
  assert.equal(clamped, 24.16);
  fpVerse.end_time = clamped;
  assert.ok(verseHasWords(fpVerse));
  refreshWordTimes(fpVerse);
  assert.equal(fpVerse.end_time, 24.16);
});

test("formatShortTime rounds tenths consistently with whole seconds", () => {
  assert.equal(formatShortTime(0), "0:00.0");
  assert.equal(formatShortTime(-2), "0:00.0");
  assert.equal(formatShortTime(15.62), "0:15.6");
  assert.equal(formatShortTime(15.96), "0:16.0");
  assert.equal(formatShortTime(65.44), "1:05.4");
});

test("downsamplePeaks normalizes audio peaks into [0.06, 1] and handles silence", () => {
  const samples = new Float32Array(1000);
  for (let i = 0; i < 500; i++) samples[i] = 0.25;
  for (let i = 500; i < 1000; i++) samples[i] = 1.0;
  const peaks = downsamplePeaks(samples, 10);
  assert.equal(peaks.length, 10);
  assert.ok(peaks[0]! < peaks[9]!);
  assert.equal(peaks[9], 1);
  for (const p of peaks) assert.ok(p >= 0.06 && p <= 1);

  const silent = downsamplePeaks(new Float32Array(200), 8);
  assert.equal(silent.length, 8);
  assert.ok(silent.every((p) => p === 0.08));

  const ph = placeholderPeaks(40);
  assert.equal(ph.length, 40);
  assert.ok(ph.every((p) => p >= 0.08 && p <= 0.75));

  // Transient in the middle of a downsampled bucket must not be dropped when zoomed out
  const sparse = [0.1, 0.1, 0.95, 0.1, 0.1, 0.1, 0.1, 0.1];
  assert.equal(samplePeakRange(sparse, 0, 2), 0.95);
  assert.equal(samplePeakRange(sparse, 1, 2), 0.1);
  assert.equal(samplePeakRange([], 0, 4), 0.1);
});

test("recommendedInitialDrawer opens setup drawers only when setup is missing", () => {
  // Brand new song -> open audio drawer
  assert.equal(
    recommendedInitialDrawer({ videoSongMode: false, convertingVideoSong: false, hasPlayableAudio: false, hasSinger: false, hasLyrics: false }),
    "audio",
  );
  // Has audio, missing lyrics -> open lyrics drawer
  assert.equal(
    recommendedInitialDrawer({ videoSongMode: false, convertingVideoSong: false, hasPlayableAudio: true, hasSinger: true, hasLyrics: false }),
    "lyrics",
  );
  // Existing ready song -> closed (Stage + DAW Timeline hero!)
  assert.equal(recommendedInitialDrawer({ videoSongMode: false, convertingVideoSong: false, hasPlayableAudio: true, hasSinger: true, hasLyrics: true }), null);
  // Converting video -> open audio drawer for singer track
  assert.equal(
    recommendedInitialDrawer({ videoSongMode: false, convertingVideoSong: true, hasPlayableAudio: true, hasSinger: false, hasLyrics: false }),
    "audio",
  );
  // Imported video editing mode -> closed (video hero shown)
  assert.equal(
    recommendedInitialDrawer({ videoSongMode: true, convertingVideoSong: false, hasPlayableAudio: false, hasSinger: false, hasLyrics: false }),
    null,
  );
});

test("computeRailStatus reflects readiness dots and badges accurately", () => {
  const ready = computeRailStatus({
    hasKaraoke: true,
    hasSinger: true,
    audioMode: "singer_only",
    karaokeStale: false,
    recordingStale: false,
    verseCount: 4,
    theme: "aurora",
    hidotCount: 2,
  });
  assert.deepEqual(ready, {
    audioDot: "ok",
    lyricsDot: "ok",
    themeDot: "accent",
    hidotBadge: "2",
  });

  const needsDerive = computeRailStatus({
    hasKaraoke: false,
    hasSinger: true,
    audioMode: "singer_only",
    karaokeStale: false,
    recordingStale: false,
    verseCount: 0,
    theme: "blank",
    hidotCount: 0,
  });
  assert.deepEqual(needsDerive, {
    audioDot: "warn",
    lyricsDot: "none",
    themeDot: "none",
    hidotBadge: "",
  });
});

test("waveformFetchUrl separates HTTP waveform fetches from <audio> URLs without breaking blob/data URLs", () => {
  assert.equal(waveformFetchUrl(""), "");
  assert.equal(waveformFetchUrl("/api/songs/my-song/audio"), "/api/songs/my-song/audio?waveform=1");
  assert.equal(waveformFetchUrl("/api/songs/my-song/audio?v=12345"), "/api/songs/my-song/audio?v=12345&waveform=1");
  assert.equal(waveformFetchUrl("/api/songs/my-song/audio?v=12345&waveform=1"), "/api/songs/my-song/audio?v=12345&waveform=1");
  assert.equal(waveformFetchUrl("/api/songs/my-song/audio?v=1#t=5"), "/api/songs/my-song/audio?v=1&waveform=1#t=5");
  assert.equal(waveformFetchUrl("blob:http://127.0.0.1:8765/abc-123"), "blob:http://127.0.0.1:8765/abc-123");
  assert.equal(waveformFetchUrl("data:audio/wav;base64,AAAA"), "data:audio/wav;base64,AAAA");
});

function makeFakeMedia(readyState: number): MediaReadyTarget & { emit(type: string): void; listenerCount(type: string): number } {
  const listeners = new Map<string, Set<() => void>>();
  return {
    readyState,
    addEventListener(type: string, listener: () => void) {
      let set = listeners.get(type);
      if (!set) {
        set = new Set();
        listeners.set(type, set);
      }
      set.add(listener);
    },
    removeEventListener(type: string, listener: () => void) {
      listeners.get(type)?.delete(listener);
    },
    emit(type: string) {
      for (const fn of [...(listeners.get(type) ?? [])]) {
        listeners.get(type)?.delete(fn);
        fn();
      }
    },
    listenerCount(type: string) {
      return listeners.get(type)?.size ?? 0;
    },
  };
}

test("waitForMediaReady resolves immediately when media is ready, waits for canplay, and cleans up on abort/timeout", async () => {
  // Already ready or no media element
  const ac1 = new AbortController();
  assert.equal(await waitForMediaReady(null, ac1.signal, 50), true);
  assert.equal(await waitForMediaReady(makeFakeMedia(3), ac1.signal, 50), true);

  // Already aborted
  const aborted = new AbortController();
  aborted.abort();
  assert.equal(await waitForMediaReady(makeFakeMedia(0), aborted.signal, 50), false);

  // Resolves true on canplay and removes both listeners
  const mediaCanPlay = makeFakeMedia(0);
  const ac2 = new AbortController();
  const pCanPlay = waitForMediaReady(mediaCanPlay, ac2.signal, 500);
  assert.equal(mediaCanPlay.listenerCount("canplay"), 1);
  assert.equal(mediaCanPlay.listenerCount("error"), 1);
  mediaCanPlay.emit("canplay");
  assert.equal(await pCanPlay, true);
  assert.equal(mediaCanPlay.listenerCount("canplay"), 0);
  assert.equal(mediaCanPlay.listenerCount("error"), 0);

  // Resolves false on abort while waiting and cleans up listeners
  const mediaAbort = makeFakeMedia(0);
  const ac3 = new AbortController();
  const pAbort = waitForMediaReady(mediaAbort, ac3.signal, 500);
  ac3.abort();
  assert.equal(await pAbort, false);
  assert.equal(mediaAbort.listenerCount("canplay"), 0);
  assert.equal(mediaAbort.listenerCount("error"), 0);

  // Falls back to true after timeout if canplay never fires
  const mediaTimeout = makeFakeMedia(1);
  const ac4 = new AbortController();
  assert.equal(await waitForMediaReady(mediaTimeout, ac4.signal, 15), true);
  assert.equal(mediaTimeout.listenerCount("canplay"), 0);
  assert.equal(mediaTimeout.listenerCount("error"), 0);
});
