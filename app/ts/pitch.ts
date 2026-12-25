// Pure pitch-shift (karaoke key transposition) logic shared across the studio, DAW timeline, and library UI.
// Supports both uniform whole-song transposition and piecewise multi-part pitch sections.

import { type AudioCut, MIN_KEPT_SECONDS, cutProblem, effectiveCut } from "./audio-cut.ts";
import type { PitchSegment, Song } from "./types.ts";

export type { PitchSegment };

export const MIN_PITCH_SEMITONES = -6;
export const MAX_PITCH_SEMITONES = 6;
export const MIN_PITCH_SEGMENT_SECONDS = 1.0;
export const MAX_PITCH_SEGMENTS = 32;
export const PITCH_SNAP_SECONDS = 0.4;

export interface PitchSnapTarget {
  time: number;
  label: string;
}

export interface PitchBadgeMeta {
  /** Compact Hebrew text for library card chips ("טון" or "טון משתנה") */
  text: string;
  /** Signed LTR delta ("+2", "-3") for uniform shifts, or null for multi-part variable pitch */
  delta: string | null;
  /** Descriptive Hebrew tooltip (lists every part when multi-part) */
  title: string;
  /** True when the song has 2+ sections with different pitch values */
  isVariable: boolean;
}

function round2(n: number): number {
  return Math.round(n * 100) / 100;
}

/** Clamps any input to a valid integer semitone shift in [-6, 6] (0 = original pitch, never -0). */
export function clampPitchSemitones(value: unknown): number {
  const num = typeof value === "number" ? value : typeof value === "string" && value.trim() !== "" ? Number(value) : NaN;
  if (!Number.isFinite(num)) return 0;
  const clamped = Math.max(MIN_PITCH_SEMITONES, Math.min(MAX_PITCH_SEMITONES, Math.round(num)));
  return clamped === 0 ? 0 : clamped;
}

/** Steps the current semitone shift by `delta`, clamped to [-6, 6]. */
export function stepPitchSemitones(current: number, delta: number): number {
  return clampPitchSemitones(clampPitchSemitones(current) + delta);
}

/** Short signed value for the stepper pill ("מקורי", "+2", "-3"). */
export function formatPitchShort(semitones: number): string {
  const n = clampPitchSemitones(semitones);
  if (n === 0) return "מקורי";
  return n > 0 ? `+${n}` : `${n}`;
}

/** Descriptive Hebrew label for a key shift. */
export function formatPitchLabel(semitones: number): string {
  const n = clampPitchSemitones(semitones);
  if (n === 0) return "טון מקורי";
  const abs = Math.abs(n);
  const unit = abs === 1 ? "חצי טון" : "חצאי טון";
  return n > 0 ? `גבוה ב-${abs} ${unit}` : `נמוך ב-${abs} ${unit}`;
}

/** Signed delta text ("+2", "-3") for library badges, or null when unshifted (wrap in dir="ltr" beside "טון"). */
export function pitchBadgeDelta(semitones: number | null | undefined): string | null {
  const n = clampPitchSemitones(semitones);
  if (n === 0) return null;
  return n > 0 ? `+${n}` : `${n}`;
}

/** Compact badge text for library cards, or null when unshifted. */
export function pitchBadgeText(semitones: number | null | undefined): string | null {
  const delta = pitchBadgeDelta(semitones);
  return delta ? `טון ${delta}` : null;
}

/** Concise MM:SS (or MM:SS.d when tenths are non-zero) for pitch segment timestamps. */
export function formatPitchClock(seconds: number): string {
  if (!Number.isFinite(seconds) || seconds <= 0) return "00:00";
  const rounded = Math.round(seconds * 10) / 10;
  const whole = Math.floor(rounded);
  const tenths = Math.round((rounded - whole) * 10);
  const mins = Math.floor(whole / 60);
  const secs = whole % 60;
  const base = `${String(mins).padStart(2, "0")}:${String(secs).padStart(2, "0")}`;
  return tenths > 0 ? `${base}.${tenths}` : base;
}

/** Parses "MM:SS", "MM:SS.d", or raw seconds text into finite non-negative seconds (or null if invalid). */
export function parsePitchTimeInput(raw: string): number | null {
  const trimmed = raw.trim();
  if (!trimmed) return null;
  if (trimmed.includes(":")) {
    const parts = trimmed.split(":");
    if (parts.length !== 2) return null;
    const minsStr = parts[0]!.trim();
    const secsStr = parts[1]!.trim();
    if (!/^\d+$/.test(minsStr) || !/^\d+(\.\d+)?$/.test(secsStr)) return null;
    const mins = Number(minsStr);
    const secs = Number(secsStr);
    if (!Number.isFinite(mins) || !Number.isFinite(secs) || secs >= 60) return null;
    return round2(mins * 60 + secs);
  }
  if (!/^\d+(\.\d+)?$/.test(trimmed)) return null;
  const num = Number(trimmed);
  return Number.isFinite(num) && num >= 0 ? round2(num) : null;
}

/** Default single-section pitch profile covering the whole song from 0.0. */
export function defaultPitchSegments(semitones = 0): PitchSegment[] {
  return [{ start_time: 0, semitones: clampPitchSemitones(semitones) }];
}

/**
 * Normalizes a pitch segment list: clamps semitones, sorts by start_time, collapses duplicate timestamps, anchors
 * segment 0 at `0`, and optionally merges adjacent segments with identical semitones (`mergeAdjacent = true`).
 */
export function normalizePitchSegments(raw: readonly PitchSegment[] | null | undefined, fallbackStart = 0, mergeAdjacent = false): PitchSegment[] {
  const fallback = clampPitchSemitones(fallbackStart);
  if (!raw || raw.length === 0) return defaultPitchSegments(fallback);

  const cleaned: PitchSegment[] = [];
  for (const seg of raw) {
    const t = typeof seg?.start_time === "number" ? seg.start_time : Number(seg?.start_time);
    if (!Number.isFinite(t) || t < 0) continue;
    cleaned.push({
      start_time: round2(Math.max(0, t)),
      semitones: clampPitchSemitones(seg?.semitones),
    });
  }
  if (cleaned.length === 0) return defaultPitchSegments(fallback);

  cleaned.sort((a, b) => a.start_time - b.start_time);

  // Deduplicate timestamps within 0.005 s (later entry wins)
  const dedup: PitchSegment[] = [];
  for (const seg of cleaned) {
    const last = dedup[dedup.length - 1];
    if (last && Math.abs(seg.start_time - last.start_time) < 0.005) {
      last.semitones = seg.semitones;
      continue;
    }
    dedup.push(seg);
  }

  if (dedup[0]!.start_time > 0) {
    dedup.unshift({ start_time: 0, semitones: fallback });
  } else {
    dedup[0]!.start_time = 0;
  }

  if (!mergeAdjacent) {
    return dedup.slice(0, MAX_PITCH_SEGMENTS);
  }

  const merged: PitchSegment[] = [];
  for (const seg of dedup) {
    const last = merged[merged.length - 1];
    if (last && last.semitones === seg.semitones) continue;
    merged.push(seg);
    if (merged.length >= MAX_PITCH_SEGMENTS) break;
  }
  return merged.length > 0 ? merged : defaultPitchSegments(fallback);
}

/** Canonical pitch profile (adjacent equal-pitch sections merged) — matches the server's persisted representation. */
export function canonicalPitchSegments(segments: readonly PitchSegment[] | null | undefined): PitchSegment[] {
  return normalizePitchSegments(segments, 0, true);
}

/** Reads the initial editing segments from a Song object (supports both legacy `pitch_semitones` and `pitch_segments`). */
export function pitchSegmentsFromSong(song: Pick<Song, "pitch_semitones" | "pitch_segments"> | null | undefined): PitchSegment[] {
  if (!song) return defaultPitchSegments(0);
  const base = clampPitchSemitones(song.pitch_semitones);
  if (Array.isArray(song.pitch_segments) && song.pitch_segments.length > 0) {
    return normalizePitchSegments(song.pitch_segments, base, true);
  }
  return defaultPitchSegments(base);
}

/** True when any section shifts the song's pitch away from original (0). */
export function hasPitchShift(segments: readonly PitchSegment[] | null | undefined): boolean {
  if (!segments || segments.length === 0) return false;
  return segments.some((s) => clampPitchSemitones(s.semitones) !== 0);
}

/** True when the canonical pitch profile differs between two segment lists (determines whether audio needs re-rendering). */
export function pitchProfileEquals(a: readonly PitchSegment[], b: readonly PitchSegment[]): boolean {
  const ca = canonicalPitchSegments(a);
  const cb = canonicalPitchSegments(b);
  if (ca.length !== cb.length) return false;
  for (let i = 0; i < ca.length; i++) {
    if (ca[i]!.semitones !== cb[i]!.semitones) return false;
    if (Math.abs(ca[i]!.start_time - cb[i]!.start_time) >= 0.005) return false;
  }
  return true;
}

/** True when two segment lists match exactly, including unshifted split points (for Undo/Redo comparison). */
export function pitchSegmentsExactEqual(a: readonly PitchSegment[], b: readonly PitchSegment[]): boolean {
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) {
    if (a[i]!.semitones !== b[i]!.semitones) return false;
    if (Math.abs(a[i]!.start_time - b[i]!.start_time) >= 0.005) return false;
  }
  return true;
}

/** Canonical song JSON fields for saving (`pitch_semitones` for uniform, `pitch_segments` for multi-part, empty for 0). */
export function songPitchPayload(segments: readonly PitchSegment[]): {
  pitch_semitones?: number;
  pitch_segments?: PitchSegment[];
} {
  const canon = canonicalPitchSegments(segments);
  if (canon.length <= 1) {
    const s = canon[0]?.semitones ?? 0;
    return s !== 0 ? { pitch_semitones: s } : {};
  }
  return { pitch_segments: canon };
}

/** Returns the index of the pitch segment active at `time` seconds. */
export function activePitchSegmentIndex(segments: readonly PitchSegment[], time: number): number {
  if (segments.length <= 1) return 0;
  const t = Number.isFinite(time) && time > 0 ? time : 0;
  let active = 0;
  for (let i = 1; i < segments.length; i++) {
    if (segments[i]!.start_time <= t + 1e-6) active = i;
    else break;
  }
  return active;
}

/** Returns the `[start, end]` bounds (in seconds) of segment `index` given total song `duration`. */
export function pitchSegmentBounds(segments: readonly PitchSegment[], index: number, duration: number): { start: number; end: number } {
  const seg = segments[index];
  if (!seg) return { start: 0, end: Math.max(0, duration) };
  const next = segments[index + 1];
  const dur = Number.isFinite(duration) && duration > 0 ? duration : seg.start_time;
  const end = next ? next.start_time : Math.max(seg.start_time, dur);
  return { start: seg.start_time, end };
}

/** Checks whether `time` is a valid split point (far enough from 0, `duration`, and every existing boundary). */
export function canSplitPitchAt(segments: readonly PitchSegment[], time: number, duration: number): boolean {
  if (segments.length >= MAX_PITCH_SEGMENTS) return false;
  if (!Number.isFinite(duration) || duration < MIN_PITCH_SEGMENT_SECONDS * 2) return false;
  if (!Number.isFinite(time)) return false;
  const t = round2(time);
  if (t < MIN_PITCH_SEGMENT_SECONDS - 1e-6 || t > duration - MIN_PITCH_SEGMENT_SECONDS + 1e-6) return false;
  for (const seg of segments) {
    if (Math.abs(seg.start_time - t) < MIN_PITCH_SEGMENT_SECONDS - 1e-6) return false;
  }
  return true;
}

/**
 * Splits `segments` at `preferredTime` if valid, or falls back to splitting the selected (or longest) segment at its
 * midpoint so the Split button always produces a useful result when the song is long enough.
 */
export function splitPitchSegments(
  segments: readonly PitchSegment[],
  preferredTime: number,
  duration: number,
  selectedIndex = 0,
): { segments: PitchSegment[]; newIndex: number; splitTime: number; usedFallback: boolean } | { error: string } {
  const norm = normalizePitchSegments(segments, 0, false);
  if (norm.length >= MAX_PITCH_SEGMENTS) {
    return { error: `ניתן להגדיר עד ${MAX_PITCH_SEGMENTS} חלקי טון בשיר` };
  }
  if (!Number.isFinite(duration) || duration < MIN_PITCH_SEGMENT_SECONDS * 2) {
    return { error: "השיר קצר מדי לפיצול טון" };
  }

  let splitTime: number | null = null;
  let usedFallback = false;

  const preferred = round2(preferredTime);
  if (canSplitPitchAt(norm, preferred, duration)) {
    splitTime = preferred;
  } else {
    // Try splitting the selected segment in half, else the longest splittable segment
    const tryOrder: number[] = [];
    if (selectedIndex >= 0 && selectedIndex < norm.length) tryOrder.push(selectedIndex);
    const byLength = norm
      .map((_, i) => {
        const b = pitchSegmentBounds(norm, i, duration);
        return { i, len: b.end - b.start };
      })
      .sort((a, b) => b.len - a.len)
      .map((x) => x.i);
    for (const i of byLength) {
      if (!tryOrder.includes(i)) tryOrder.push(i);
    }
    for (const i of tryOrder) {
      const { start, end } = pitchSegmentBounds(norm, i, duration);
      if (end - start >= MIN_PITCH_SEGMENT_SECONDS * 2) {
        const mid = round2((start + end) / 2);
        if (canSplitPitchAt(norm, mid, duration)) {
          splitTime = mid;
          usedFallback = true;
          break;
        }
      }
    }
  }

  if (splitTime === null) {
    return { error: "אין מקום פנוי לפיצול נוסף (מינימום שנייה לכל חלק)" };
  }

  const hostIdx = activePitchSegmentIndex(norm, splitTime);
  const inherited = norm[hostIdx]!.semitones;
  const next = norm.map((s) => ({ ...s }));
  next.splice(hostIdx + 1, 0, { start_time: splitTime, semitones: inherited });
  return {
    segments: next,
    newIndex: hostIdx + 1,
    splitTime,
    usedFallback,
  };
}

/**
 * Isolates a `[from, to]` time range (such as a timed verse or chorus) as its own contiguous pitch segment,
 * preserving the pitch before `from` and after `to`.
 */
export function isolatePitchRange(
  segments: readonly PitchSegment[],
  from: number,
  to: number,
  duration: number,
): { segments: PitchSegment[]; rangeIndex: number } | { error: string } {
  const norm = normalizePitchSegments(segments, 0, false);
  if (!Number.isFinite(duration) || duration < MIN_PITCH_SEGMENT_SECONDS) {
    return { error: "משך השיר אינו ידוע עדיין" };
  }
  let start = round2(Math.max(0, Math.min(duration, from)));
  let end = round2(Math.max(0, Math.min(duration, to)));
  if (end - start < MIN_PITCH_SEGMENT_SECONDS) {
    return { error: "הקטע קצר מדי ליצירת מקטע טון נפרד" };
  }
  // Snap tiny leading/trailing slivers to song edges so no sub-second slivers are left behind
  if (start < MIN_PITCH_SEGMENT_SECONDS) start = 0;
  if (duration - end < MIN_PITCH_SEGMENT_SECONDS) end = duration;

  const pitchBefore = norm[activePitchSegmentIndex(norm, start)]!.semitones;
  const pitchAfter = end < duration ? norm[activePitchSegmentIndex(norm, end)]!.semitones : pitchBefore;

  const out: PitchSegment[] = [];
  // Keep segments strictly before `start` (excluding any boundary too close to `start`)
  for (const seg of norm) {
    if (seg.start_time === 0) {
      out.push({ start_time: 0, semitones: seg.semitones });
    } else if (seg.start_time <= start - MIN_PITCH_SEGMENT_SECONDS + 1e-6) {
      out.push({ ...seg });
    }
  }

  let rangeIndex: number;
  if (start === 0) {
    rangeIndex = 0;
  } else {
    rangeIndex = out.length;
    out.push({ start_time: start, semitones: pitchBefore });
  }

  if (end < duration) {
    out.push({ start_time: end, semitones: pitchAfter });
    for (const seg of norm) {
      if (seg.start_time >= end + MIN_PITCH_SEGMENT_SECONDS - 1e-6 && seg.start_time < duration - MIN_PITCH_SEGMENT_SECONDS + 1e-6) {
        out.push({ ...seg });
      }
    }
  }

  if (out.length > MAX_PITCH_SEGMENTS) {
    return { error: `ניתן להגדיר עד ${MAX_PITCH_SEGMENTS} חלקי טון בשיר` };
  }

  return { segments: out, rangeIndex };
}

/** Updates the semitone shift of segment `index`. */
export function setPitchSegmentSemitones(segments: readonly PitchSegment[], index: number, semitones: number): PitchSegment[] {
  const norm = normalizePitchSegments(segments, 0, false);
  if (index < 0 || index >= norm.length) return norm;
  const clamped = clampPitchSemitones(semitones);
  return norm.map((s, i) => (i === index ? { ...s, semitones: clamped } : { ...s }));
}

/**
 * Moves the start boundary of segment `index` (`index >= 1`), clamping safely between its neighboring boundaries and
 * optionally snapping magnetically within `PITCH_SNAP_SECONDS` to nearby verse edges.
 */
export function movePitchBoundary(
  segments: readonly PitchSegment[],
  index: number,
  rawTime: number,
  duration: number,
  snapTargets?: readonly PitchSnapTarget[],
): { segments: PitchSegment[]; time: number; snappedLabel: string | null } {
  const norm = normalizePitchSegments(segments, 0, false);
  if (index <= 0 || index >= norm.length) {
    return { segments: norm, time: norm[index]?.start_time ?? 0, snappedLabel: null };
  }
  const prevStart = norm[index - 1]!.start_time;
  const nextStart = norm[index + 1]?.start_time ?? Math.max(duration, norm[index]!.start_time + MIN_PITCH_SEGMENT_SECONDS);
  const minT = round2(prevStart + MIN_PITCH_SEGMENT_SECONDS);
  const maxT = round2(Math.max(minT, nextStart - MIN_PITCH_SEGMENT_SECONDS));
  let clamped = round2(Math.max(minT, Math.min(maxT, Number.isFinite(rawTime) ? rawTime : minT)));
  let snappedLabel: string | null = null;

  if (snapTargets && snapTargets.length > 0) {
    let bestDist = PITCH_SNAP_SECONDS + 1e-6;
    for (const target of snapTargets) {
      if (!Number.isFinite(target.time) || target.time < minT || target.time > maxT) continue;
      const dist = Math.abs(target.time - clamped);
      if (dist < bestDist) {
        bestDist = dist;
        clamped = round2(target.time);
        snappedLabel = target.label;
      }
    }
  }

  const next = norm.map((s, i) => (i === index ? { ...s, start_time: clamped } : { ...s }));
  return { segments: next, time: clamped, snappedLabel };
}

/** Removes segment `index` by merging it cleanly with its neighbor. */
export function removePitchSegment(segments: readonly PitchSegment[], index: number): { segments: PitchSegment[]; selectedIndex: number } {
  const norm = normalizePitchSegments(segments, 0, false);
  if (norm.length <= 1) {
    return { segments: defaultPitchSegments(0), selectedIndex: 0 };
  }
  if (index <= 0) {
    const rest = norm.slice(1).map((s) => ({ ...s }));
    rest[0]!.start_time = 0;
    return { segments: rest, selectedIndex: 0 };
  }
  if (index >= norm.length) {
    return { segments: norm, selectedIndex: norm.length - 1 };
  }
  const next = norm.filter((_, i) => i !== index).map((s) => ({ ...s }));
  return { segments: next, selectedIndex: Math.max(0, index - 1) };
}

/** Metadata for rendering the pitch chip on library song cards (handles both uniform and multi-part pitch). */
export function pitchBadgeMeta(song: Pick<Song, "pitch_semitones" | "pitch_segments" | "duration"> | null | undefined): PitchBadgeMeta | null {
  if (!song) return null;
  const canon = canonicalPitchSegments(pitchSegmentsFromSong(song));
  if (!hasPitchShift(canon)) return null;
  if (canon.length === 1) {
    const s = canon[0]!.semitones;
    return {
      text: "טון",
      delta: formatPitchShort(s),
      title: `שינוי טון (סולם) הקריוקי: ${formatPitchLabel(s)}`,
      isVariable: false,
    };
  }
  const dur = typeof song.duration === "number" && Number.isFinite(song.duration) && song.duration > 0 ? song.duration : 0;
  const lines = canon.map((seg, i) => {
    const next = canon[i + 1];
    const startStr = formatPitchClock(seg.start_time);
    const endStr = next ? formatPitchClock(next.start_time) : dur > seg.start_time ? formatPitchClock(dur) : "סוף";
    return `${startStr}–${endStr}: ${formatPitchShort(seg.semitones)}`;
  });
  return {
    text: "טון משתנה",
    delta: null,
    title: `טון משתנה לפי חלקי השיר (${canon.length} חלקים):\n${lines.join("\n")}`,
    isVariable: true,
  };
}

/**
 * Returns `"start"` if clip `0` is currently marked for staged removal, `"end"` if the last clip is marked for
 * staged removal, or `null` when clip `index` is kept.
 */
export function edgeClipDeletedKind(segments: readonly PitchSegment[], index: number, cut: AudioCut, duration: number): "start" | "end" | null {
  if (segments.length < 2 || !(duration > 0)) return null;
  const eff = effectiveCut(cut, duration);
  if (!eff) return null;
  if (index === 0 && eff.from > 0 && Math.abs(eff.from - segments[1]!.start_time) < 0.1) {
    return "start";
  }
  if (index === segments.length - 1 && eff.to !== null && Math.abs(eff.to - segments[segments.length - 1]!.start_time) < 0.1) {
    return "end";
  }
  return null;
}

/**
 * Marks or restores the first or last clip as staged for trimming (`AudioCut`), enforcing `MIN_KEPT_SECONDS`.
 * Middle clips cannot be deleted (returns an explanatory Hebrew error).
 */
export function toggleEdgeClipDeleted(
  segments: readonly PitchSegment[],
  index: number,
  cut: AudioCut,
  duration: number,
): { cut: AudioCut; deleted: boolean } | { error: string } {
  const norm = normalizePitchSegments(segments, 0, false);
  if (norm.length < 2) {
    return { error: "פצל קודם את השיר כדי להסיר חלק התחלתי או סופי" };
  }
  if (index !== 0 && index !== norm.length - 1) {
    return { error: "ניתן להסיר רק את החלק הראשון או האחרון של השיר" };
  }
  const current = edgeClipDeletedKind(norm, index, cut, duration);
  if (current === "start") {
    return { cut: { from: 0, to: cut.to }, deleted: false };
  }
  if (current === "end") {
    return { cut: { from: cut.from, to: null }, deleted: false };
  }
  const candidate: AudioCut = index === 0 ? { from: norm[1]!.start_time, to: cut.to } : { from: cut.from, to: norm[norm.length - 1]!.start_time };
  const problem = cutProblem(candidate, duration);
  if (problem) return { error: problem };
  return { cut: candidate, deleted: true };
}

/** Checks whether `time` is a valid split point inside the non-deleted portion of the song. */
export function canSplitClipAt(segments: readonly PitchSegment[], time: number, cut: AudioCut, duration: number): boolean {
  if (!canSplitPitchAt(segments, time, duration)) return false;
  const eff = effectiveCut(cut, duration);
  if (!eff) return true;
  if (eff.from > 0 && time <= eff.from + MIN_PITCH_SEGMENT_SECONDS - 1e-6) return false;
  if (eff.to !== null && time >= eff.to - MIN_PITCH_SEGMENT_SECONDS + 1e-6) return false;
  return true;
}

/**
 * Splits `segments` at `preferredTime` if inside a non-deleted region, else falls back to splitting the selected
 * (or longest) non-deleted clip at its midpoint.
 */
export function splitClipSegments(
  segments: readonly PitchSegment[],
  preferredTime: number,
  cut: AudioCut,
  duration: number,
  selectedIndex = 0,
): { segments: PitchSegment[]; newIndex: number; splitTime: number; usedFallback: boolean } | { error: string } {
  const norm = normalizePitchSegments(segments, 0, false);
  if (norm.length >= MAX_PITCH_SEGMENTS) {
    return { error: `ניתן להגדיר עד ${MAX_PITCH_SEGMENTS} חלקים בשיר` };
  }
  if (!Number.isFinite(duration) || duration < MIN_PITCH_SEGMENT_SECONDS * 2) {
    return { error: "השיר קצר מדי לפיצול" };
  }

  const preferred = round2(preferredTime);
  if (canSplitClipAt(norm, preferred, cut, duration)) {
    const hostIdx = activePitchSegmentIndex(norm, preferred);
    const inherited = norm[hostIdx]!.semitones;
    const next = norm.map((s) => ({ ...s }));
    next.splice(hostIdx + 1, 0, { start_time: preferred, semitones: inherited });
    return { segments: next, newIndex: hostIdx + 1, splitTime: preferred, usedFallback: false };
  }

  // Fallback: split selected (or longest) non-deleted clip at its midpoint
  const tryOrder: number[] = [];
  if (selectedIndex >= 0 && selectedIndex < norm.length) tryOrder.push(selectedIndex);
  const byLength = norm
    .map((_, i) => {
      const b = pitchSegmentBounds(norm, i, duration);
      return { i, len: b.end - b.start };
    })
    .sort((a, b) => b.len - a.len)
    .map((x) => x.i);
  for (const i of byLength) {
    if (!tryOrder.includes(i)) tryOrder.push(i);
  }

  for (const i of tryOrder) {
    if (edgeClipDeletedKind(norm, i, cut, duration) !== null) continue;
    const { start, end } = pitchSegmentBounds(norm, i, duration);
    if (end - start >= MIN_PITCH_SEGMENT_SECONDS * 2) {
      const mid = round2((start + end) / 2);
      if (canSplitClipAt(norm, mid, cut, duration)) {
        const next = norm.map((s) => ({ ...s }));
        next.splice(i + 1, 0, { start_time: mid, semitones: norm[i]!.semitones });
        return { segments: next, newIndex: i + 1, splitTime: mid, usedFallback: true };
      }
    }
  }

  return { error: "אין מקום פנוי לפיצול נוסף בחלקים הפעילים" };
}

/**
 * Moves divider `index`, keeping any staged start/end trim edge attached to that divider and respecting
 * `MIN_KEPT_SECONDS` whenever the divider borders a deleted first or last clip.
 */
export function movePitchBoundaryWithCut(
  segments: readonly PitchSegment[],
  index: number,
  rawTime: number,
  cut: AudioCut,
  duration: number,
  snapTargets?: readonly PitchSnapTarget[],
): { segments: PitchSegment[]; cut: AudioCut; time: number; snappedLabel: string | null } {
  const norm = normalizePitchSegments(segments, 0, false);
  if (index <= 0 || index >= norm.length) {
    return { segments: norm, cut: { ...cut }, time: norm[index]?.start_time ?? 0, snappedLabel: null };
  }
  const startDeleted = edgeClipDeletedKind(norm, 0, cut, duration) === "start";
  const endDeleted = edgeClipDeletedKind(norm, norm.length - 1, cut, duration) === "end";
  const movesStartCut = startDeleted && index === 1;
  const movesEndCut = endDeleted && index === norm.length - 1;

  let effectiveRaw = Number.isFinite(rawTime) ? rawTime : norm[index]!.start_time;
  const keepEnd = cut.to ?? duration;
  const keepStart = cut.from;

  if (movesStartCut) {
    const maxAllowed = round2(Math.max(norm[0]!.start_time + MIN_PITCH_SEGMENT_SECONDS, keepEnd - MIN_KEPT_SECONDS));
    effectiveRaw = Math.min(effectiveRaw, maxAllowed);
  }
  if (movesEndCut) {
    const minAllowed = round2(Math.min(duration - MIN_PITCH_SEGMENT_SECONDS, keepStart + MIN_KEPT_SECONDS));
    effectiveRaw = Math.max(effectiveRaw, minAllowed);
  }

  // Filter snap targets so snapping never violates MIN_KEPT_SECONDS on a trim boundary
  const safeTargets =
    snapTargets && (movesStartCut || movesEndCut)
      ? snapTargets.filter((t) => {
          if (movesStartCut && keepEnd - t.time < MIN_KEPT_SECONDS - 1e-6) return false;
          if (movesEndCut && t.time - keepStart < MIN_KEPT_SECONDS - 1e-6) return false;
          return true;
        })
      : snapTargets;

  const moved = movePitchBoundary(norm, index, effectiveRaw, duration, safeTargets);
  const nextCut: AudioCut = { ...cut };
  if (movesStartCut) nextCut.from = moved.time;
  if (movesEndCut) nextCut.to = moved.time;
  return { segments: moved.segments, cut: nextCut, time: moved.time, snappedLabel: moved.snappedLabel };
}

/**
 * Merges clip `index` with its neighbor (un-splitting without deleting audio) and cleanly clears any staged trim
 * that was anchored to the removed boundary.
 */
export function removePitchSegmentWithCut(
  segments: readonly PitchSegment[],
  index: number,
  cut: AudioCut,
  duration: number,
): { segments: PitchSegment[]; selectedIndex: number; cut: AudioCut } {
  const norm = normalizePitchSegments(segments, 0, false);
  const startDeleted = edgeClipDeletedKind(norm, 0, cut, duration) === "start";
  const endDeleted = edgeClipDeletedKind(norm, norm.length - 1, cut, duration) === "end";
  const nextCut: AudioCut = { ...cut };

  if (norm.length <= 2) {
    // Merging down to 1 clip removes all boundaries, so no staged trim can remain
    nextCut.from = 0;
    nextCut.to = null;
  } else {
    if (startDeleted && (index === 0 || index === 1)) {
      nextCut.from = 0;
    }
    if (endDeleted && index === norm.length - 1) {
      nextCut.to = null;
    }
  }
  const merged = removePitchSegment(norm, index);
  return { ...merged, cut: nextCut };
}
