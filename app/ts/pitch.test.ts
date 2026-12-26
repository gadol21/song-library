import assert from "node:assert/strict";
import { test } from "node:test";

import {
  MAX_PITCH_SEMITONES,
  MIN_PITCH_SEMITONES,
  activePitchSegmentIndex,
  canSplitClipAt,
  canSplitPitchAt,
  canonicalPitchSegments,
  clampPitchSemitones,
  defaultPitchSegments,
  edgeClipDeletedKind,
  formatPitchClock,
  formatPitchLabel,
  formatPitchShort,
  hasPitchShift,
  isolatePitchRange,
  movePitchBoundary,
  movePitchBoundaryWithCut,
  normalizePitchSegments,
  parsePitchTimeInput,
  pitchBadgeDelta,
  pitchBadgeMeta,
  pitchBadgeText,
  pitchProfileEquals,
  pitchSegmentsFromSong,
  removePitchSegment,
  removePitchSegmentWithCut,
  setPitchSegmentSemitones,
  songPitchPayload,
  splitClipSegments,
  splitPitchSegments,
  stepPitchSemitones,
  toggleEdgeClipDeleted,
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

test("formatPitchClock and parsePitchTimeInput handle MM:SS, tenths, and raw seconds", () => {
  assert.equal(formatPitchClock(0), "00:00");
  assert.equal(formatPitchClock(72), "01:12");
  assert.equal(formatPitchClock(72.5), "01:12.5");
  assert.equal(formatPitchClock(125.04), "02:05");

  assert.equal(parsePitchTimeInput("01:12"), 72);
  assert.equal(parsePitchTimeInput("1:12.5"), 72.5);
  assert.equal(parsePitchTimeInput("45.25"), 45.25);
  assert.equal(parsePitchTimeInput("0:00"), 0);
  assert.equal(parsePitchTimeInput("01:65"), null);
  assert.equal(parsePitchTimeInput("-5"), null);
  assert.equal(parsePitchTimeInput("abc"), null);
  assert.equal(parsePitchTimeInput(""), null);
});

test("normalizePitchSegments, canonicalPitchSegments, and songPitchPayload preserve canonical invariants", () => {
  const raw = [
    { start_time: 60, semitones: -2 },
    { start_time: 20, semitones: 0 },
    { start_time: 90, semitones: -2 },
  ];
  // Without merging adjacent equal values (editing mode): keeps 0, 20, 60, 90
  const edit = normalizePitchSegments(raw, 0, false);
  assert.deepEqual(edit, [
    { start_time: 0, semitones: 0 },
    { start_time: 20, semitones: 0 },
    { start_time: 60, semitones: -2 },
    { start_time: 90, semitones: -2 },
  ]);

  // Canonical (persistence/DSP mode): merges adjacent equal semitones
  const canon = canonicalPitchSegments(edit);
  assert.deepEqual(canon, [
    { start_time: 0, semitones: 0 },
    { start_time: 60, semitones: -2 },
  ]);

  // Payload for multi-part pitch omits pitch_semitones
  assert.deepEqual(songPitchPayload(edit), {
    pitch_segments: [
      { start_time: 0, semitones: 0 },
      { start_time: 60, semitones: -2 },
    ],
  });

  // Payload for uniform pitch uses legacy pitch_semitones
  assert.deepEqual(
    songPitchPayload([
      { start_time: 0, semitones: 3 },
      { start_time: 40, semitones: 3 },
    ]),
    { pitch_semitones: 3 },
  );

  // Payload for unshifted song is empty
  assert.deepEqual(songPitchPayload(defaultPitchSegments(0)), {});

  // Unchanged audio profile check ignores unshifted splits
  assert.equal(
    pitchProfileEquals(
      [{ start_time: 0, semitones: 0 }],
      [
        { start_time: 0, semitones: 0 },
        { start_time: 45, semitones: 0 },
      ],
    ),
    true,
  );
  assert.equal(
    pitchProfileEquals(
      [{ start_time: 0, semitones: 0 }],
      [
        { start_time: 0, semitones: 0 },
        { start_time: 45, semitones: -1 },
      ],
    ),
    false,
  );
});

test("splitPitchSegments splits at playhead or smartly falls back to midpoint", () => {
  const base = defaultPitchSegments(-1);
  // Split at valid playhead time 42.5 inside 120s song
  const r1 = splitPitchSegments(base, 42.5, 120, 0);
  assert.ok("segments" in r1);
  assert.equal(r1.usedFallback, false);
  assert.equal(r1.newIndex, 1);
  assert.deepEqual(r1.segments, [
    { start_time: 0, semitones: -1 },
    { start_time: 42.5, semitones: -1 },
  ]);

  // Split when playhead is at 0.0 -> falls back to midpoint of selected segment (index 1: 42.5..120 -> 81.25)
  const r2 = splitPitchSegments(r1.segments, 0, 120, 1);
  assert.ok("segments" in r2);
  assert.equal(r2.usedFallback, true);
  assert.equal(r2.newIndex, 2);
  assert.equal(r2.splitTime, 81.25);

  // Too short song returns Hebrew error
  const tooShort = splitPitchSegments(base, 0.5, 1.5, 0);
  assert.ok("error" in tooShort);
  assert.equal(canSplitPitchAt(base, 0.4, 10), false);
  assert.equal(canSplitPitchAt(base, 5.0, 10), true);
});

test("isolatePitchRange creates a dedicated segment for a verse range", () => {
  const base = defaultPitchSegments(0);
  const res = isolatePitchRange(base, 35.2, 68.8, 180);
  assert.ok("segments" in res);
  assert.equal(res.rangeIndex, 1);
  assert.deepEqual(res.segments, [
    { start_time: 0, semitones: 0 },
    { start_time: 35.2, semitones: 0 },
    { start_time: 68.8, semitones: 0 },
  ]);

  // Isolating a verse at the very start of the song (from < 1s) creates only a trailing boundary
  const atStart = isolatePitchRange(base, 0.3, 25, 180);
  assert.ok("segments" in atStart);
  assert.equal(atStart.rangeIndex, 0);
  assert.deepEqual(atStart.segments, [
    { start_time: 0, semitones: 0 },
    { start_time: 25, semitones: 0 },
  ]);

  // Updating the isolated verse pitch keeps surrounding parts unchanged
  const shifted = setPitchSegmentSemitones(res.segments, res.rangeIndex, -2);
  assert.deepEqual(shifted, [
    { start_time: 0, semitones: 0 },
    { start_time: 35.2, semitones: -2 },
    { start_time: 68.8, semitones: 0 },
  ]);
  assert.equal(hasPitchShift(shifted), true);
  assert.equal(activePitchSegmentIndex(shifted, 10), 0);
  assert.equal(activePitchSegmentIndex(shifted, 40), 1);
  assert.equal(activePitchSegmentIndex(shifted, 100), 2);
});

test("movePitchBoundary clamps between neighbors and magnetically snaps to verse edges", () => {
  const segs = [
    { start_time: 0, semitones: 0 },
    { start_time: 30, semitones: -2 },
    { start_time: 80, semitones: 1 },
  ];
  // Clamping below min (1s after prev) and above max (1s before next)
  assert.equal(movePitchBoundary(segs, 1, -5, 120).time, 1);
  assert.equal(movePitchBoundary(segs, 1, 95, 120).time, 79);

  // Magnetic snap within 0.4s to verse boundary
  const snapped = movePitchBoundary(segs, 1, 41.75, 120, [
    { time: 42.0, label: "תחילת בית 3" },
    { time: 65.0, label: "סוף בית 3" },
  ]);
  assert.equal(snapped.time, 42);
  assert.equal(snapped.snappedLabel, "תחילת בית 3");

  // Farther than 0.4s does not snap
  const free = movePitchBoundary(segs, 1, 40.5, 120, [{ time: 42.0, label: "תחילת בית 3" }]);
  assert.equal(free.time, 40.5);
  assert.equal(free.snappedLabel, null);
});

test("removePitchSegment merges cleanly and promotes segment 1 when removing segment 0", () => {
  const segs = [
    { start_time: 0, semitones: 1 },
    { start_time: 30, semitones: -2 },
    { start_time: 70, semitones: 0 },
  ];
  const dropMid = removePitchSegment(segs, 1);
  assert.equal(dropMid.selectedIndex, 0);
  assert.deepEqual(dropMid.segments, [
    { start_time: 0, semitones: 1 },
    { start_time: 70, semitones: 0 },
  ]);

  const dropFirst = removePitchSegment(dropMid.segments, 0);
  assert.equal(dropFirst.selectedIndex, 0);
  assert.deepEqual(dropFirst.segments, [{ start_time: 0, semitones: 0 }]);
});

test("pitchSegmentsFromSong and pitchBadgeMeta handle unshifted, uniform, and multi-part songs", () => {
  assert.equal(pitchBadgeMeta({}), null);
  assert.equal(pitchBadgeMeta({ pitch_semitones: 0 }), null);

  const uniform = pitchBadgeMeta({ pitch_semitones: -2 });
  assert.ok(uniform);
  assert.equal(uniform.isVariable, false);
  assert.equal(uniform.text, "טון");
  assert.equal(uniform.delta, "-2");

  const multi = pitchBadgeMeta({
    duration: 180,
    pitch_segments: [
      { start_time: 0, semitones: 0 },
      { start_time: 65, semitones: -2 },
      { start_time: 120, semitones: -3 },
    ],
  });
  assert.ok(multi);
  assert.equal(multi.isVariable, true);
  assert.equal(multi.text, "טון משתנה");
  assert.equal(multi.delta, null);
  assert.match(multi.title, /00:00–01:05: מקורי/);
  assert.match(multi.title, /01:05–02:00: -2/);
  assert.match(multi.title, /02:00–03:00: -3/);

  assert.deepEqual(pitchSegmentsFromSong({ pitch_semitones: 2 }), [{ start_time: 0, semitones: 2 }]);
  assert.deepEqual(
    pitchSegmentsFromSong({
      pitch_segments: [
        { start_time: 0, semitones: 1 },
        { start_time: 50, semitones: -2 },
      ],
    }),
    [
      { start_time: 0, semitones: 1 },
      { start_time: 50, semitones: -2 },
    ],
  );
});

test("toggleEdgeClipDeleted stages and restores first/last clips while blocking middle clips and too-short cuts", () => {
  const segs = [
    { start_time: 0, semitones: 0 },
    { start_time: 4, semitones: -2 },
    { start_time: 10, semitones: 2 },
  ];
  const noCut = { from: 0, to: null };

  // Middle clip cannot be deleted
  const mid = toggleEdgeClipDeleted(segs, 1, noCut, 14);
  assert.ok("error" in mid);

  // First clip deleted -> sets cut.from = 4
  const delStart = toggleEdgeClipDeleted(segs, 0, noCut, 14);
  assert.ok("cut" in delStart);
  assert.equal(delStart.deleted, true);
  assert.deepEqual(delStart.cut, { from: 4, to: null });
  assert.equal(edgeClipDeletedKind(segs, 0, delStart.cut, 14), "start");
  assert.equal(edgeClipDeletedKind(segs, 1, delStart.cut, 14), null);

  // Last clip deleted -> sets cut.to = 10 (keeps 6s >= 5s)
  const delBoth = toggleEdgeClipDeleted(segs, 2, delStart.cut, 14);
  assert.ok("cut" in delBoth);
  assert.deepEqual(delBoth.cut, { from: 4, to: 10 });
  assert.equal(edgeClipDeletedKind(segs, 2, delBoth.cut, 14), "end");

  // Restore first clip -> cut.from = 0, keeps cut.to = 10
  const restored = toggleEdgeClipDeleted(segs, 0, delBoth.cut, 14);
  assert.ok("cut" in restored);
  assert.equal(restored.deleted, false);
  assert.deepEqual(restored.cut, { from: 0, to: 10 });

  // Deleting an edge that leaves < 5s fails cleanly
  const tooShort = toggleEdgeClipDeleted(
    [
      { start_time: 0, semitones: 0 },
      { start_time: 9, semitones: 0 },
    ],
    0,
    noCut,
    12,
  );
  assert.ok("error" in tooShort);
});

test("movePitchBoundaryWithCut, splitClipSegments, and removePitchSegmentWithCut stay synchronized with staged trim", () => {
  const segs = [
    { start_time: 0, semitones: 0 },
    { start_time: 4, semitones: -1 },
    { start_time: 12, semitones: 2 },
  ];
  const cut = { from: 4, to: 12 };

  // Cannot split inside deleted start (2s) or deleted end (14s), can split inside active middle (8s)
  assert.equal(canSplitClipAt(segs, 2, cut, 16), false);
  assert.equal(canSplitClipAt(segs, 14, cut, 16), false);
  assert.equal(canSplitClipAt(segs, 8, cut, 16), true);

  // Fallback split skips deleted clip 0 and splits active middle clip [4..12] at 8s
  const splitRes = splitClipSegments(segs, 1, cut, 16, 0);
  assert.ok("segments" in splitRes);
  assert.equal(splitRes.usedFallback, true);
  assert.equal(splitRes.splitTime, 8);
  assert.equal(splitRes.newIndex, 2);

  // Dragging boundary 1 right while start clip is deleted moves cut.from and clamps to keep >= 5s (<= 7s since cut.to=12)
  const movedStart = movePitchBoundaryWithCut(segs, 1, 9.5, cut, 16);
  assert.equal(movedStart.time, 7);
  assert.equal(movedStart.cut.from, 7);
  assert.equal(movedStart.cut.to, 12);

  // Dragging boundary 2 left while end clip is deleted moves cut.to and clamps to keep >= 5s (>= 12s since cut.from=7)
  const movedEnd = movePitchBoundaryWithCut(movedStart.segments, 2, 10, movedStart.cut, 16);
  assert.equal(movedEnd.time, 12);
  assert.equal(movedEnd.cut.to, 12);

  // Merging clip 0 clears cut.from while keeping cut.to
  const merged = removePitchSegmentWithCut(segs, 0, cut, 16);
  assert.equal(merged.segments.length, 2);
  assert.deepEqual(merged.cut, { from: 0, to: 12 });

  // Merging last remaining split down to 1 clip clears all staged cuts
  const mergedAll = removePitchSegmentWithCut(merged.segments, 1, merged.cut, 16);
  assert.equal(mergedAll.segments.length, 1);
  assert.deepEqual(mergedAll.cut, { from: 0, to: null });
});
