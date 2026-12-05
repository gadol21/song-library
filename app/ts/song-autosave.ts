// Pure helpers for studio song autosave: deciding when a song can be autosaved, what title/duration to send when
// fields are still incomplete, and whether the recording's auto-trim needs to be applied or undone.

export const FALLBACK_SONG_TITLE = "שיר ללא שם";

const GENERIC_AUDIO_STEMS = new Set(["audio", "karaoke", "singer", "recording"]);

/** Strips the file extension (and a trailing "-recording" tag) from an uploaded audio filename to guess a title */
function stemFromFileName(name: string | null | undefined): string {
  if (!name) return "";
  const withoutExt = name
    .replace(/\.[^./\\]+$/, "")
    .replace(/-recording$/i, "")
    .trim();
  if (!withoutExt || GENERIC_AUDIO_STEMS.has(withoutExt.toLowerCase())) return "";
  return withoutExt;
}

/**
 * Title sent when autosaving a song whose title box may still be empty (for example, the user uploaded karaoke audio
 * and sang a 5-minute recording before typing a title): prefers the typed title, then the song's saved title, then
 * a meaningful audio filename, and finally a placeholder so the recording is never left unsaved.
 */
export function fallbackTitle(inputTitle: string, existingTitle: string | null | undefined, fileNames: (string | null | undefined)[]): string {
  const typed = inputTitle.trim();
  if (typed) return typed;
  const saved = existingTitle?.trim();
  if (saved) return saved;
  for (const name of fileNames) {
    const stem = stemFromFileName(name);
    if (stem) return stem;
  }
  return FALLBACK_SONG_TITLE;
}

export interface AutosaveFacts {
  /** the studio is converting an imported karaoke video: never autosave over the video until explicit save */
  convertingVideoSong: boolean;
  /** the song already exists in the library (has an id) */
  hasExistingSong: boolean;
  hasLyrics: boolean;
  hasKaraoke: boolean;
  hasSinger: boolean;
  hasBackground: boolean;
}

/** True when the song in the studio has enough substance to autosave (never creates a blank shell song, never overwrites a video conversion) */
export function canAutosaveSong(facts: AutosaveFacts): boolean {
  if (facts.convertingVideoSong) return false;
  if (facts.hasExistingSong) return true;
  return facts.hasLyrics || facts.hasKaraoke || facts.hasSinger || facts.hasBackground;
}

export interface RecordingTrimFacts {
  /** where the last recording stopped early (null when it was nearly full length or none was recorded) */
  recordingTrimSeconds: number | null;
  /** trim length already applied on the server during this session (null if not currently trimmed by this recording) */
  recordingTrimApplied: number | null;
  trimChecked: boolean;
  singerRecorded: boolean;
  recordingStale: boolean;
  hasNewSingerFile: boolean;
  hasNewKaraokeFile: boolean;
  hasFullAudio: boolean;
  audioTrimStart: number;
  applyingManualCut: boolean;
}

/**
 * What the next save should do with the recording's auto-trim: trim to `trimTo`, restore the kept full-length audio
 * (`restoreFull`), or leave the saved audio alone (already matches what the checkbox asks for).
 */
export function recordingTrimAction(facts: RecordingTrimFacts): { trimTo: number | null; restoreFull: boolean } {
  if (facts.applyingManualCut) return { trimTo: null, restoreFull: false };
  const wanted = facts.recordingTrimSeconds !== null && facts.singerRecorded && !facts.recordingStale && facts.trimChecked ? facts.recordingTrimSeconds : null;
  if (wanted !== null && wanted !== facts.recordingTrimApplied) {
    return { trimTo: wanted, restoreFull: false };
  }
  const shouldRestore =
    wanted === null &&
    facts.singerRecorded &&
    !facts.recordingStale &&
    !facts.hasNewKaraokeFile &&
    facts.hasFullAudio &&
    !facts.audioTrimStart &&
    (facts.recordingTrimApplied !== null || facts.hasNewSingerFile);
  return { trimTo: null, restoreFull: shouldRestore };
}

/** Duration sent when saving: handles empty verses and an audio element whose metadata has not loaded yet */
export function songDurationForSave(
  newDuration: number | null,
  audioDuration: number,
  verses: readonly { start_time: number | null; end_time?: number | null }[],
  savedDuration: number | null | undefined,
): number {
  if (newDuration !== null && Number.isFinite(newDuration) && newDuration > 0) return newDuration;
  if (Number.isFinite(audioDuration) && audioDuration > 0) return audioDuration;
  let maxEnd = 0;
  for (const v of verses) {
    if (typeof v.end_time === "number" && Number.isFinite(v.end_time)) maxEnd = Math.max(maxEnd, v.end_time);
    else if (typeof v.start_time === "number" && Number.isFinite(v.start_time)) maxEnd = Math.max(maxEnd, v.start_time + 6.0);
  }
  if (maxEnd > 0) return maxEnd;
  if (typeof savedDuration === "number" && Number.isFinite(savedDuration) && savedDuration > 0) return savedDuration;
  return 0;
}
