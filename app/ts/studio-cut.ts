import { NO_CUT, effectiveCut, keptSeconds } from "./audio-cut.ts";
import { $ } from "./dom.ts";
import { formatClock } from "./format.ts";
import { studio } from "./state.ts";
import { studioHasPlayableAudio } from "./studio-audio.ts";
import { recordStudioChange } from "./studio-history.ts";
import { saveCurrentSong, scheduleSongSave } from "./studio-song.ts";
import { updateWaveformCutMasks } from "./studio-waveform.ts";
import { isVerseTimed } from "./verses.ts";

// Cutting the start and/or the end off the song's audio via staged edge-clip deletion. Nothing is cut on disk until
// the user clicks "החל חיתוך" (or explicitly saves / exports / starts automatic timing or vocal removal), so autosave
// never truncates the audio while the user is still choosing edges. Until then the player skips the deleted ends.

let onCutChanged: (() => void) | null = null;

/** Registers a callback fired when cut state changes from the staged bar or recording-trim checkbox */
export function setCutChangedListener(fn: () => void): void {
  onCutChanged = fn;
}

/** Whether the recording-length trim checkbox in the Audio drawer is currently blocking manual edge cuts */
export function isPendingRecordingCut(): boolean {
  return (
    studio.recordingTrimSeconds !== null &&
    studio.recordingTrimSeconds !== studio.recordingTrimApplied &&
    studio.singerRecorded &&
    !studio.recordingStale &&
    $("record-trim").checked
  );
}

/** The cut the song is saved with, or null (nothing is cut) */
export function cutToSave(): { from: number; to: number | null } | null {
  return effectiveCut(studio.cut, $("studio-audio").duration);
}

/** Applies the currently staged edge cut on the server */
export function applyStagedCut(): void {
  if (!cutToSave()) return;
  void saveCurrentSong(false, { applyCut: true, validate: false });
}

/** Forgets the cut (a new song, another song, or after it was applied by saving) */
export function clearCut(): void {
  studio.cut = { ...NO_CUT };
  updateCutUi();
}

export function updateCutUi(): void {
  const audio = $("studio-audio");
  const duration = audio.duration;
  const known = Number.isFinite(duration) && duration > 0;
  const visible = !studio.videoSongMode && studioHasPlayableAudio();
  const cut = visible && known ? effectiveCut(studio.cut, duration) : null;
  updateWaveformCutMasks(cut, known ? duration : 0);

  const bar = $("cut-staged-bar");
  const status = $("cut-status");
  if (!cut) {
    bar.hidden = true;
    status.textContent = "";
    return;
  }

  bar.hidden = false;
  const kept = formatClock(keptSeconds(cut, duration));
  const total = formatClock(duration);
  const tailNote = studio.verses.some(isVerseTimed) ? " · זמני הבתים והחלקים יזוזו אוטומטית" : "";
  status.textContent = `חיתוך ממתין: יישמר ${formatClock(cut.from)}–${formatClock(cut.to ?? duration)} (${kept} מתוך ${total})${tailNote}`;
}

export function setupAudioCut(): void {
  const audio = $("studio-audio");
  $("btn-cut-apply").addEventListener("click", () => {
    $("btn-cut-apply").blur();
    applyStagedCut();
  });
  $("btn-cut-clear").addEventListener("click", () => {
    $("btn-cut-clear").blur();
    clearCut();
    recordStudioChange();
    onCutChanged?.();
  });
  $("record-trim").addEventListener("change", () => {
    updateCutUi();
    onCutChanged?.();
    scheduleSongSave(true);
  });
  audio.addEventListener("loadedmetadata", updateCutUi);
  // Playing starts at the cut start, and stops at the cut end
  audio.addEventListener("play", () => {
    const cut = cutToSave();
    if (cut && audio.currentTime < cut.from) audio.currentTime = cut.from;
  });
  audio.addEventListener("timeupdate", () => {
    const cut = cutToSave();
    if (cut && cut.to !== null && !audio.paused && audio.currentTime >= cut.to) {
      audio.pause();
      audio.currentTime = cut.to;
    }
  });
  updateCutUi();
}
