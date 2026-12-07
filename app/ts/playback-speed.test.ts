import assert from "node:assert/strict";
import test from "node:test";
import { PLAYBACK_SPEEDS, normalizePlaybackSpeed, scaledDurationMs } from "./playback-speed.ts";

test("PLAYBACK_SPEEDS exposes 1x, 1.5x, and 2x in order", () => {
  assert.deepEqual(PLAYBACK_SPEEDS, [1, 1.5, 2]);
});

test("normalizePlaybackSpeed accepts supported speeds and falls back to 1", () => {
  assert.equal(normalizePlaybackSpeed(1), 1);
  assert.equal(normalizePlaybackSpeed(1.5), 1.5);
  assert.equal(normalizePlaybackSpeed(2), 2);
  assert.equal(normalizePlaybackSpeed("1.5"), 1.5);
  assert.equal(normalizePlaybackSpeed("2"), 2);
  assert.equal(normalizePlaybackSpeed(0), 1);
  assert.equal(normalizePlaybackSpeed(-1.5), 1);
  assert.equal(normalizePlaybackSpeed(1.25), 1);
  assert.equal(normalizePlaybackSpeed(3), 1);
  assert.equal(normalizePlaybackSpeed(NaN), 1);
  assert.equal(normalizePlaybackSpeed(""), 1);
  assert.equal(normalizePlaybackSpeed(null), 1);
  assert.equal(normalizePlaybackSpeed(undefined), 1);
});

test("scaledDurationMs scales wall-clock clip timeouts by playback rate", () => {
  assert.equal(scaledDurationMs(3000, 1), 3000);
  assert.equal(scaledDurationMs(3000, 1.5), 2000);
  assert.equal(scaledDurationMs(3000, 2), 1500);
  assert.equal(scaledDurationMs(3000, 0), 3000);
  assert.equal(scaledDurationMs(3000, NaN), 3000);
});
