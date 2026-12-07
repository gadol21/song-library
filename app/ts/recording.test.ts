import assert from "node:assert/strict";
import { test } from "node:test";
import {
  assembleOnKaraokeTimeline,
  buildTeleprompterVerses,
  decayedPeak,
  encodeWav,
  initialTeleprompterLine,
  levelState,
  peakLevel,
  sliceProblem,
  sliceSchedule,
  sliceShares,
  spliceRecording,
  totalLatencySeconds,
  trimSecondsFor,
} from "./recording.ts";

const chunk = (frame: number, ...values: number[]) => ({ frame, samples: Float32Array.from(values) });

test("the recording starts when the karaoke version starts", () => {
  // karaoke starts at frame 10; the microphone was already listening from frame 4
  const out = assembleOnKaraokeTimeline([chunk(4, 9, 9, 9, 9, 9, 9), chunk(10, 1, 2, 3)], 10, 0);
  assert.deepEqual([...out], [1, 2, 3]);
});

test("the voice that arrives late is moved back onto the karaoke timeline", () => {
  // the singer sings with what they hear and the device delivers it 2 frames late
  const out = assembleOnKaraokeTimeline([chunk(10, 7, 7, 1, 2, 3)], 10, 2);
  assert.deepEqual([...out], [1, 2, 3]);
});

test("a block that begins before the start is cut, not dropped", () => {
  const out = assembleOnKaraokeTimeline([chunk(8, 5, 5, 1, 2)], 10, 0);
  assert.deepEqual([...out], [1, 2]);
});

test("frames nobody captured stay silent", () => {
  const out = assembleOnKaraokeTimeline([chunk(10, 1), chunk(13, 4)], 10, 0);
  assert.deepEqual([...out], [1, 0, 0, 4]);
});

test("the recording is cut at the karaoke version's length", () => {
  const out = assembleOnKaraokeTimeline([chunk(10, 1, 2, 3, 4, 5)], 10, 0, 3);
  assert.deepEqual([...out], [1, 2, 3]);
  assert.deepEqual([...assembleOnKaraokeTimeline([chunk(10, 1, 2), chunk(12, 3, 4)], 10, 0, 3)], [1, 2, 3]);
});

test("nothing captured after the start gives an empty recording", () => {
  assert.equal(assembleOnKaraokeTimeline([chunk(0, 1, 1)], 10, 0).length, 0);
  assert.equal(assembleOnKaraokeTimeline([], 10, 0).length, 0);
});

test("latency adds up, ignores unknown values and is capped", () => {
  assert.equal(totalLatencySeconds(0.05, 0.02), 0.07);
  assert.equal(totalLatencySeconds(undefined, 0.02), 0.02);
  assert.equal(totalLatencySeconds(NaN, -1), 0);
  assert.equal(totalLatencySeconds(5, 5), 0.6);
});

test("the WAV file has a correct header and 16 bit samples", () => {
  const wav = encodeWav(Float32Array.from([0, 1, -1, 0.5, 2]), 16000);
  const view = new DataView(wav);
  const text = (at: number) => String.fromCharCode(view.getUint8(at), view.getUint8(at + 1), view.getUint8(at + 2), view.getUint8(at + 3));
  assert.equal(text(0), "RIFF");
  assert.equal(text(8), "WAVE");
  assert.equal(text(36), "data");
  assert.equal(wav.byteLength, 44 + 10);
  assert.equal(view.getUint32(4, true), wav.byteLength - 8);
  assert.equal(view.getUint32(24, true), 16000);
  assert.equal(view.getUint16(22, true), 1);
  assert.equal(view.getUint32(40, true), 10);
  assert.deepEqual(
    [0, 1, 2, 3, 4].map((i) => view.getInt16(44 + i * 2, true)),
    [0, 32767, -32768, 16384, 32767],
  );
});

test("the level is the loudest sample", () => {
  assert.equal(peakLevel(Float32Array.from([0.1, -0.6, 0.3])), 0.6000000238418579);
  assert.equal(peakLevel(new Float32Array(0)), 0);
  assert.equal(peakLevel(Float32Array.from([3])), 1);
});

test("the level is judged as silent, low, good or loud", () => {
  assert.equal(levelState(0), "silent");
  assert.equal(levelState(0.05), "low");
  assert.equal(levelState(0.4), "good");
  assert.equal(levelState(0.95), "loud");
});

test("a held peak jumps up at once and falls by half every half life", () => {
  assert.equal(decayedPeak(0.2, 0.8, 1, 2), 0.8);
  assert.ok(Math.abs(decayedPeak(0.8, 0, 2, 2) - 0.4) < 1e-12);
  assert.equal(decayedPeak(0.8, 0, 0, 2), 0.8);
  assert.equal(decayedPeak(0.8, 0, -1, 2), 0.8);
});

test("the song is cut only when the recording is more than 10 seconds shorter", () => {
  assert.equal(trimSecondsFor(180, 300), 180);
  assert.equal(trimSecondsFor(289, 300), 289);
  assert.equal(trimSecondsFor(290, 300), null);
  assert.equal(trimSecondsFor(300, 300), null);
});

test("sliceSchedule computes pre-roll offset and pads with silent count-in near 0:00", () => {
  // Normal mid-song slice gets 4 s karaoke pre-roll and 0 silent count-in
  assert.deepEqual(sliceSchedule(30, 45, 180, 4), {
    karaokeOffset: 26,
    silentCountInSeconds: 0,
    prerollAudioSeconds: 4,
    totalLeadInSeconds: 4,
    punchStart: 30,
    punchEnd: 45,
  });
  // Starting at 2 s gets 2 s karaoke pre-roll and no extra silence
  assert.deepEqual(sliceSchedule(2, null, 180, 4), {
    karaokeOffset: 0,
    silentCountInSeconds: 0,
    prerollAudioSeconds: 2,
    totalLeadInSeconds: 2,
    punchStart: 2,
    punchEnd: null,
  });
  // Starting at 0 s gets the standard 3 s silent count-in
  assert.deepEqual(sliceSchedule(0, null, 180, 4), {
    karaokeOffset: 0,
    silentCountInSeconds: 3,
    prerollAudioSeconds: 0,
    totalLeadInSeconds: 3,
    punchStart: 0,
    punchEnd: null,
  });
  // Starting at 0.5 s pads with 2.5 s silence so total lead-in stays 3 s
  assert.deepEqual(sliceSchedule(0.5, 10, 180, 4), {
    karaokeOffset: 0,
    silentCountInSeconds: 2.5,
    prerollAudioSeconds: 0.5,
    totalLeadInSeconds: 3,
    punchStart: 0.5,
    punchEnd: 10,
  });
});

test("sliceProblem validates start, optional end, and duration", () => {
  assert.equal(sliceProblem({ from: 10, to: 25 }, 100), null);
  assert.equal(sliceProblem({ from: 10, to: null }, 100), null);
  assert.ok(sliceProblem({ from: null, to: null }, 100));
  assert.ok(sliceProblem({ from: 99.8, to: null }, 100));
  assert.ok(sliceProblem({ from: 20, to: 20.2 }, 100));
  assert.ok(sliceProblem({ from: 20, to: 105 }, 100));
});

test("sliceShares maps pre-roll and slice range onto [0..1]", () => {
  const bounded = sliceShares({ from: 20, to: 40 }, 100, 4);
  assert.deepEqual(bounded, { prerollStart: 0.16, start: 0.2, end: 0.4, openEnded: false });
  const open = sliceShares({ from: 2, to: null }, 100, 4);
  assert.deepEqual(open, { prerollStart: 0, start: 0.02, end: 1, openEnded: true });
  assert.equal(sliceShares({ from: null, to: null }, 100), null);
});

test("spliceRecording replaces an interior slice with linear crossfades at both seams", () => {
  const existing = Float32Array.from([1, 1, 1, 1, 1, 1, 1, 1, 1, 1]);
  const patch = Float32Array.from([0, 0, 0, 0, 0, 0]);
  // Replace [2, 8) with crossfade of 1 sample at each seam: alpha = 1/2 -> 0.5 at indices 2 and 7
  const out = spliceRecording(existing, patch, 2, 8, 1);
  assert.deepEqual([...out], [1, 1, 0.5, 0, 0, 0, 0, 0.5, 1, 1]);
});

test("spliceRecording grows the buffer when the patch runs past the previous end", () => {
  const existing = Float32Array.from([1, 1, 1, 1]);
  const patch = Float32Array.from([2, 2, 2, 2]);
  // Replace starting at 2 without an end: no exit fade because there is no audio after the patch
  const out = spliceRecording(existing, patch, 2, null, 1);
  assert.deepEqual([...out], [1, 1, 1.5, 2, 2, 2]);
});

test("spliceRecording keeps existing audio untouched when the patch is empty", () => {
  const existing = Float32Array.from([0.25, 0.5, 0.75]);
  const out = spliceRecording(existing, new Float32Array(0), 1, 2, 1);
  assert.deepEqual([...out], [0.25, 0.5, 0.75]);
});

test("buildTeleprompterVerses and initialTeleprompterLine map timed verses to line indices", () => {
  const raw = "שורה א1\nשורה א2\n\nשורה ב1\nשורה ב2\n\nשורה ג1";
  const verses = buildTeleprompterVerses(raw, [
    { text: "שורה א1\nשורה א2", start_time: 5, end_time: 15 },
    { text: "שורה ב1\nשורה ב2", start_time: 20, end_time: 32 },
    { text: "שורה ג1", start_time: 40, end_time: 50 },
  ]);
  assert.equal(verses.length, 3);
  assert.deepEqual(
    verses.map((v) => v.lines.map((l) => l.globalIndex)),
    [[0, 1], [2, 3], [4]],
  );
  assert.equal(initialTeleprompterLine(verses, null), 0);
  assert.equal(initialTeleprompterLine(verses, 24), 2);
  assert.equal(initialTeleprompterLine(verses, 39.6), 4);

  // Verses without explicit end_time end where the next timed verse begins
  const openEnded = buildTeleprompterVerses(raw, [
    { text: "שורה א1\nשורה א2", start_time: 1.5, end_time: null },
    { text: "שורה ב1\nשורה ב2", start_time: 7.5, end_time: null },
    { text: "שורה ג1", start_time: 13.0, end_time: null },
  ]);
  assert.equal(initialTeleprompterLine(openEnded, 7.5), 2);
  assert.equal(initialTeleprompterLine(openEnded, 13.0), 4);
});
