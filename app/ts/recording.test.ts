import assert from "node:assert/strict";
import { test } from "node:test";
import { assembleOnKaraokeTimeline, decayedPeak, encodeWav, levelState, peakLevel, totalLatencySeconds, trimSecondsFor } from "./recording.ts";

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
