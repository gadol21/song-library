// Pure in-memory rollup tracker for studio editing sessions.
// Keeps zero-network counters while the user types, autosaves, and nudges timings, emitting at most one
// `studio_session` summary payload when the user leaves the song (tab switch, reset/new song, or page hide/close).

export interface StudioSessionSnapshot {
  song_id?: string;
  attempt_id?: string;
  title?: string;
  artist?: string;
  audio_mode?: string;
  theme?: string;
  has_word_timing?: boolean;
  singer_recorded?: boolean;
}

export interface StudioSessionPayload {
  event_type: "studio_session";
  song_id?: string;
  attempt_id?: string;
  title?: string;
  artist?: string;
  audio_mode?: string;
  theme?: string;
  has_word_timing?: boolean;
  singer_recorded?: boolean;
  duration_sec: number;
  manual_word_edits: number;
  manual_verse_edits: number;
  cleared_verses: number;
  median_edit_delta_ms?: number;
  autosave_errors: number;
}

const MAX_DELTAS = 200;

export function medianOf(values: readonly number[]): number | undefined {
  const finite = values.filter((v) => Number.isFinite(v) && v >= 0);
  if (finite.length === 0) return undefined;
  const sorted = [...finite].sort((a, b) => a - b);
  const mid = Math.floor(sorted.length / 2);
  const raw = sorted.length % 2 === 1 ? sorted[mid]! : (sorted[mid - 1]! + sorted[mid]!) / 2;
  return Math.round(raw * 10) / 10;
}

export class StudioSessionTracker {
  private dirty = false;
  private manualWordEdits = 0;
  private manualVerseEdits = 0;
  private clearedVerses = 0;
  private autosaveErrors = 0;
  private editDeltasMs: number[] = [];
  private startedAtMs: number;

  constructor(nowMs = Date.now()) {
    this.startedAtMs = nowMs;
  }

  /** Mark the current studio song as having at least one change worth summarizing on exit. */
  markDirty(): void {
    this.dirty = true;
  }

  recordWordEdit(deltaMs?: number): void {
    this.dirty = true;
    this.manualWordEdits++;
    this.pushDelta(deltaMs);
  }

  recordVerseEdit(deltaMs?: number): void {
    this.dirty = true;
    this.manualVerseEdits++;
    this.pushDelta(deltaMs);
  }

  recordVerseClear(count = 1): void {
    if (count <= 0) return;
    this.dirty = true;
    this.clearedVerses += count;
  }

  recordAutosaveError(): void {
    this.dirty = true;
    this.autosaveErrors++;
  }

  isDirty(): boolean {
    return this.dirty;
  }

  /**
   * Consume the current session summary if anything changed since the last flush.
   * Resets dirty & counters immediately so back-to-back `visibilitychange` + `pagehide` never double-emit.
   */
  consumeSummary(snapshot: StudioSessionSnapshot, nowMs = Date.now()): StudioSessionPayload | null {
    if (!this.dirty) return null;
    const durationSec = Math.max(0, Math.round(((nowMs - this.startedAtMs) / 1000) * 10) / 10);
    const median = medianOf(this.editDeltasMs);
    const payload: StudioSessionPayload = {
      event_type: "studio_session",
      song_id: snapshot.song_id || undefined,
      attempt_id: snapshot.attempt_id || undefined,
      title: snapshot.title || undefined,
      artist: snapshot.artist || undefined,
      audio_mode: snapshot.audio_mode || undefined,
      theme: snapshot.theme || undefined,
      has_word_timing: snapshot.has_word_timing,
      singer_recorded: snapshot.singer_recorded,
      duration_sec: durationSec,
      manual_word_edits: this.manualWordEdits,
      manual_verse_edits: this.manualVerseEdits,
      cleared_verses: this.clearedVerses,
      ...(median !== undefined ? { median_edit_delta_ms: median } : {}),
      autosave_errors: this.autosaveErrors,
    };
    this.reset(nowMs);
    return payload;
  }

  reset(nowMs = Date.now()): void {
    this.dirty = false;
    this.manualWordEdits = 0;
    this.manualVerseEdits = 0;
    this.clearedVerses = 0;
    this.autosaveErrors = 0;
    this.editDeltasMs = [];
    this.startedAtMs = nowMs;
  }

  private pushDelta(deltaMs?: number): void {
    if (typeof deltaMs === "number" && Number.isFinite(deltaMs) && deltaMs >= 0 && this.editDeltasMs.length < MAX_DELTAS) {
      this.editDeltasMs.push(deltaMs);
    }
  }
}
