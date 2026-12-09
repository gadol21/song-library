// Pure pitch-shift (karaoke key transposition) logic shared across the studio and library UI.

export const MIN_PITCH_SEMITONES = -6;
export const MAX_PITCH_SEMITONES = 6;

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

/** Descriptive Hebrew label for the current key shift. */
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
