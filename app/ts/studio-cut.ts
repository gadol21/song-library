import { NO_CUT, cutProblem, effectiveCut, keptSeconds, keptShares } from "./audio-cut.ts";
import { $ } from "./dom.ts";
import { formatClock } from "./format.ts";
import { studio } from "./state.ts";
import { studioHasPlayableAudio } from "./studio-audio.ts";
import { updateStudioRailStatus } from "./studio-drawer.ts";
import { recordStudioChange } from "./studio-history.ts";
import { saveCurrentSong, scheduleSongSave } from "./studio-song.ts";
import { updateWaveformCutMasks } from "./studio-waveform.ts";
import { showToast } from "./toast.ts";
import { isVerseTimed } from "./verses.ts";

// Cutting the start and/or the end off the song's audio by hand. Nothing is cut until the user clicks "החל חיתוך"
// (or explicitly saves / exports / starts automatic timing or vocal removal), so autosave never truncates the audio
// while the user is still choosing edges. Until then the player plays all of it, except that it starts at the cut start
// and stops at the cut end.

/** The cut the song is saved with, or null (nothing is cut) */
export function cutToSave(): { from: number; to: number | null } | null {
  return effectiveCut(studio.cut, $("studio-audio").duration);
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
  const visible = studioHasPlayableAudio();
  $("cut-box").hidden = !visible;
  $("audio-tools-bar").hidden = $("pitch-box").hidden && $("cut-box").hidden;
  const cut = known ? effectiveCut(studio.cut, duration) : null;
  updateWaveformCutMasks(cut, known ? duration : 0);
  const pendingRecordingCut =
    studio.recordingTrimSeconds !== null &&
    studio.recordingTrimSeconds !== studio.recordingTrimApplied &&
    studio.singerRecorded &&
    !studio.recordingStale &&
    $("record-trim").checked;
  for (const id of ["btn-cut-start", "btn-cut-end"] as const) $(id).disabled = !known || pendingRecordingCut;
  $("cut-pending").hidden = !cut;
  $("cut-hint").title = studio.verses.some(isVerseTimed)
    ? 'עצור את הנגן במקום הרצוי ולחץ, ואז לחץ "החל חיתוך". זמני הבתים זזים בהתאם, והגרסה המלאה נשמרת.'
    : 'עצור את הנגן במקום הרצוי ולחץ, ואז לחץ "החל חיתוך". התזמון האוטומטי והסרת השירה ירוצו רק על הקטע שנשמר.';
  const warn = $("cut-warn");
  const status = $("cut-status");
  if (!cut) {
    status.textContent = "";
    status.className = "derive-status";
    if (pendingRecordingCut) {
      warn.textContent = "החיתוך לפי ההקלטה פעיל. בטל אותו קודם כדי לחתוך ידנית.";
      warn.className = "audio-tools-note derive-status warn";
      warn.hidden = false;
    } else {
      warn.textContent = "";
      warn.className = "audio-tools-note derive-status";
      warn.hidden = true;
    }
    updateStudioRailStatus();
    return;
  }
  warn.textContent = "";
  warn.className = "audio-tools-note derive-status";
  warn.hidden = true;
  const shares = keptShares(cut, duration);
  const keep = $("cut-keep");
  keep.style.insetInlineStart = `${(shares.start * 100).toFixed(2)}%`;
  keep.style.width = `${((shares.end - shares.start) * 100).toFixed(2)}%`;
  status.textContent = `יישמר ${formatClock(cut.from)} עד ${formatClock(cut.to ?? duration)} (${formatClock(keptSeconds(cut, duration))} מתוך ${formatClock(duration)})`;
  status.className = "derive-status ok";
  updateStudioRailStatus();
}

function setEdge(edge: "from" | "to"): void {
  const audio = $("studio-audio");
  const duration = audio.duration;
  const position = Math.round(audio.currentTime * 10) / 10;
  const next = edge === "from" ? { from: position, to: studio.cut.to } : { from: studio.cut.from, to: position };
  const problem = cutProblem(next, duration);
  if (problem) {
    showToast(problem, "error");
    return;
  }
  studio.cut = next;
  updateCutUi();
  recordStudioChange();
}

export function setupAudioCut(): void {
  const audio = $("studio-audio");
  $("btn-cut-start").addEventListener("click", () => setEdge("from"));
  $("btn-cut-end").addEventListener("click", () => setEdge("to"));
  $("btn-cut-apply").addEventListener("click", () => {
    if (!cutToSave()) return;
    void saveCurrentSong(false, { applyCut: true, validate: false });
  });
  $("btn-cut-clear").addEventListener("click", () => {
    clearCut();
    recordStudioChange();
  });
  $("record-trim").addEventListener("change", () => {
    updateCutUi();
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
