import assert from "node:assert/strict";
import { test } from "node:test";

import {
  MAX_PITCH_SEMITONES,
  MIN_PITCH_SEMITONES,
  clampPitchSemitones,
  formatPitchLabel,
  formatPitchShort,
  pitchBadgeDelta,
  pitchBadgeText,
  stepPitchSemitones,
} from "./pitch.ts";

test("clampPitchSemitones bounds values to [-6, 6] and defaults invalid values to 0", () => {
  assert.equal(clampPitchSemitones(0), 0);
  assert.equal(Object.is(clampPitchSemitones(-0), 0), true);
  assert.equal(clampPitchSemitones(3), 3);
  assert.equal(clampPitchSemitones(-4), -4);
  assert.equal(clampPitchSemitones(99), MAX_PITCH_SEMITONES);
  assert.equal(clampPitchSemitones(-99), MIN_PITCH_SEMITONES);
  assert.equal(clampPitchSemitones("2"), 2);
  assert.equal(clampPitchSemitones("-3"), -3);
  assert.equal(clampPitchSemitones(2.6), 3);
  assert.equal(clampPitchSemitones(null), 0);
  assert.equal(clampPitchSemitones(undefined), 0);
  assert.equal(clampPitchSemitones("abc"), 0);
  assert.equal(clampPitchSemitones(NaN), 0);
});

test("stepPitchSemitones moves by notches without exceeding limits", () => {
  assert.equal(stepPitchSemitones(0, -1), -1);
  assert.equal(stepPitchSemitones(-1, -1), -2);
  assert.equal(stepPitchSemitones(MIN_PITCH_SEMITONES, -1), MIN_PITCH_SEMITONES);
  assert.equal(stepPitchSemitones(MAX_PITCH_SEMITONES, 1), MAX_PITCH_SEMITONES);
  assert.equal(stepPitchSemitones(-1, 1), 0);
});

test("pitch formatting produces concise Hebrew labels and card badges", () => {
  assert.equal(formatPitchShort(0), "מקורי");
  assert.equal(formatPitchShort(2), "+2");
  assert.equal(formatPitchShort(-3), "-3");

  assert.equal(formatPitchLabel(0), "טון מקורי");
  assert.equal(formatPitchLabel(1), "גבוה ב-1 חצי טון");
  assert.equal(formatPitchLabel(-1), "נמוך ב-1 חצי טון");
  assert.equal(formatPitchLabel(2), "גבוה ב-2 חצאי טון");
  assert.equal(formatPitchLabel(-4), "נמוך ב-4 חצאי טון");

  assert.equal(pitchBadgeDelta(0), null);
  assert.equal(pitchBadgeDelta(2), "+2");
  assert.equal(pitchBadgeDelta(-3), "-3");

  assert.equal(pitchBadgeText(0), null);
  assert.equal(pitchBadgeText(undefined), null);
  assert.equal(pitchBadgeText(null), null);
  assert.equal(pitchBadgeText(2), "טון +2");
  assert.equal(pitchBadgeText(-3), "טון -3");
});
