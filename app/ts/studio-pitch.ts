import { errorDetail, sendJson } from "./api.ts";
import { $ } from "./dom.ts";
import { MAX_PITCH_SEMITONES, MIN_PITCH_SEMITONES, clampPitchSemitones, formatPitchLabel, formatPitchShort, stepPitchSemitones } from "./pitch.ts";
import { app, studio } from "./state.ts";
import { loadStudioAudioFromUrl, studioHasKaraoke, studioHasPlayableAudio, studioPlaysSinger } from "./studio-audio.ts";
import { updateStudioRailStatus } from "./studio-drawer.ts";
import { recordStudioChange } from "./studio-history.ts";
import { flushSongSave, setSongSaveStatus } from "./studio-song.ts";
import { showToast } from "./toast.ts";
import type { Song } from "./types.ts";

// Karaoke key transposition (pitch shift in semitones, -6..+6) in the Studio.
// Works uniformly for all three karaoke types:
// 1. Two-versions mode (uploaded / YouTube karaoke file)
// 2. Singer-only mode (karaoke derived by vocal removal)
// 3. Imported karaoke video (MP4 remuxed with pitch-shifted AAC audio, lossless video copy)

const PITCH_DEBOUNCE_MS = 350;

let pitchBusy = false;
let pitchError = "";
let pitchDebounceTimer: ReturnType<typeof setTimeout> | undefined;
let pitchRequestSeq = 0;
let activePitchPromise: Promise<void> = Promise.resolve();

function clearPitchTimer(): void {
  if (pitchDebounceTimer !== undefined) {
    clearTimeout(pitchDebounceTimer);
    pitchDebounceTimer = undefined;
  }
}

/** Cancels any pending pitch work (called when loading another song or resetting the studio). */
export function resetPitchState(): void {
  clearPitchTimer();
  pitchRequestSeq++;
  pitchBusy = false;
  pitchError = "";
}

/** Cancels only a pending debounce timer (used when an explicit save is about to persist `studio.pitchSemitones`). */
export function cancelPendingPitchTimer(): void {
  clearPitchTimer();
}

/** Flushes any debounced or in-flight pitch change before navigating away or exporting. */
export function flushPendingPitch(): Promise<void> {
  if (pitchDebounceTimer !== undefined) {
    return applyPitchNow();
  }
  return activePitchPromise;
}

function reloadMediaPreservingPosition(media: HTMLMediaElement, src: string, kind: "audio" | "video", isObjectUrl = false): void {
  const wasPlaying = !media.paused && !media.ended;
  const savedTime = Number.isFinite(media.currentTime) ? media.currentTime : 0;

  const restore = () => {
    const dur = media.duration;
    if (savedTime > 0 && (!Number.isFinite(dur) || dur <= 0 || savedTime < dur)) {
      media.currentTime = savedTime;
    }
    if (wasPlaying) {
      media.play().catch(() => {});
    }
  };
  media.addEventListener("loadedmetadata", restore, { once: true });

  if (kind === "audio") {
    loadStudioAudioFromUrl(src, "karaoke", isObjectUrl);
  } else {
    media.src = src;
    media.load();
  }
}

function renderPitchBox(opts: {
  boxId: "pitch-box" | "video-pitch-box";
  downId: "btn-pitch-down" | "btn-video-pitch-down";
  upId: "btn-pitch-up" | "btn-video-pitch-up";
  resetId: "btn-pitch-reset" | "btn-video-pitch-reset";
  valueId: "pitch-value" | "video-pitch-value";
  busyId: "pitch-busy" | "video-pitch-busy";
  statusId: "pitch-status" | "video-pitch-status";
  visible: boolean;
  canAdjust: boolean;
  blockedReason: string;
}): void {
  const box = $(opts.boxId);
  box.hidden = !opts.visible;
  const statusEl = $(opts.statusId);
  if (!opts.visible) {
    $(opts.busyId).hidden = true;
    statusEl.hidden = true;
    statusEl.textContent = "";
    return;
  }

  const semitones = clampPitchSemitones(studio.pitchSemitones);
  const valueEl = $(opts.valueId);
  valueEl.textContent = formatPitchShort(semitones);
  valueEl.classList.toggle("is-shifted", semitones !== 0);
  valueEl.title = formatPitchLabel(semitones);

  const disabled = !opts.canAdjust || pitchBusy;
  $(opts.downId).disabled = disabled || semitones <= MIN_PITCH_SEMITONES;
  $(opts.upId).disabled = disabled || semitones >= MAX_PITCH_SEMITONES;
  $(opts.busyId).hidden = !pitchBusy;
  const resetBtn = $(opts.resetId);
  resetBtn.hidden = semitones === 0 || pitchBusy;
  resetBtn.disabled = disabled;

  if (pitchError) {
    statusEl.textContent = pitchError;
    statusEl.className = "audio-tools-note derive-status error";
    statusEl.hidden = false;
  } else if (!pitchBusy && !opts.canAdjust && opts.blockedReason) {
    statusEl.textContent = opts.blockedReason;
    statusEl.className = "audio-tools-note derive-status warn";
    statusEl.hidden = false;
  } else {
    statusEl.textContent = "";
    statusEl.className = "audio-tools-note derive-status";
    statusEl.hidden = true;
  }
}

export function updatePitchUi(): void {
  const hasKaraoke = studioHasKaraoke() && !studio.karaokeStale;
  const waitingForVocalRemoval = studioPlaysSinger() || (studio.audioMode === "singer_only" && !hasKaraoke);
  const blockedReason = studio.deriveBusy ? "הסרת השירה עדיין רצה..." : waitingForVocalRemoval ? 'לחץ קודם "הסר שירה" כדי לשנות את טון גרסת הקריוקי' : "";

  renderPitchBox({
    boxId: "pitch-box",
    downId: "btn-pitch-down",
    upId: "btn-pitch-up",
    resetId: "btn-pitch-reset",
    valueId: "pitch-value",
    busyId: "pitch-busy",
    statusId: "pitch-status",
    visible: !studio.videoSongMode && studioHasPlayableAudio(),
    canAdjust: hasKaraoke && !studio.deriveBusy,
    blockedReason,
  });
  $("audio-tools-bar").hidden = $("pitch-box").hidden && $("cut-box").hidden;

  renderPitchBox({
    boxId: "video-pitch-box",
    downId: "btn-video-pitch-down",
    upId: "btn-video-pitch-up",
    resetId: "btn-video-pitch-reset",
    valueId: "video-pitch-value",
    busyId: "video-pitch-busy",
    statusId: "video-pitch-status",
    visible: studio.videoSongMode && !!studio.song?.has_video,
    canAdjust: studio.videoSongMode && !!studio.song?.id && !!studio.song.has_video,
    blockedReason: "",
  });
  updateStudioRailStatus();
}

/** Persists (or previews, for unsaved conversions) the current `studio.pitchSemitones` on the karaoke media. */
export function applyPitchNow(): Promise<void> {
  const run = runApplyPitchNow();
  activePitchPromise = run;
  return run;
}

async function runApplyPitchNow(): Promise<void> {
  clearPitchTimer();
  const target = clampPitchSemitones(studio.pitchSemitones);
  const seq = ++pitchRequestSeq;

  // Regular song with an unpersisted in-memory karaoke file while converting an imported video:
  // preview via /api/audio/pitch-shift without touching the video song on disk until explicit Save.
  if (studio.convertingVideoSong && studio.karaokeFile) {
    pitchBusy = true;
    pitchError = "";
    updatePitchUi();
    try {
      if (target === 0) {
        if (seq !== pitchRequestSeq) return;
        reloadMediaPreservingPosition($("studio-audio"), URL.createObjectURL(studio.karaokeFile), "audio", true);
      } else {
        const form = new FormData();
        form.append("audio", studio.karaokeFile, studio.karaokeFile.name || "karaoke.mp3");
        form.append("semitones", String(target));
        const res = await fetch("/api/audio/pitch-shift", { method: "POST", body: form });
        if (!res.ok) throw new Error(await errorDetail(res, "שינוי הטון נכשל"));
        const blob = await res.blob();
        if (seq !== pitchRequestSeq) return;
        reloadMediaPreservingPosition($("studio-audio"), URL.createObjectURL(blob), "audio", true);
      }
    } catch (err) {
      if (seq !== pitchRequestSeq) return;
      pitchError = (err as Error).message || "שינוי הטון נכשל";
      showToast(pitchError, "error");
    } finally {
      if (seq === pitchRequestSeq) {
        pitchBusy = false;
        updatePitchUi();
      }
    }
    return;
  }

  // Saved song (regular two-versions, vocal-removed singer-only, or imported karaoke video).
  // Flush any pending autosave first so the audio file and song id exist on disk.
  pitchBusy = true;
  pitchError = "";
  updatePitchUi();
  try {
    await flushSongSave();
    if (seq !== pitchRequestSeq) return;

    const song = studio.song;
    if (!song?.id) {
      // Nothing saved yet (e.g. brand new song without audio)
      return;
    }
    if (!studio.videoSongMode && !song.has_audio) {
      return;
    }
    if (studio.videoSongMode && !song.has_video) {
      return;
    }

    const res = await sendJson(`/api/songs/${encodeURIComponent(song.id)}/pitch`, "PUT", {
      pitch_semitones: target,
    });
    if (!res.ok) throw new Error(await errorDetail(res, "שינוי הטון נכשל"));
    const updated: Song = await res.json();
    if (seq !== pitchRequestSeq) return;

    studio.song = updated;
    const at = app.songs.findIndex((s) => s.id === updated.id);
    if (at >= 0) app.songs[at] = updated;
    else app.songs.push(updated);

    const stamp = Math.floor(updated.updated_at || Date.now());
    if (studio.videoSongMode) {
      reloadMediaPreservingPosition($("studio-video-preview"), `/api/songs/${encodeURIComponent(updated.id)}/video?v=${stamp}`, "video");
    } else {
      reloadMediaPreservingPosition($("studio-audio"), `/api/songs/${encodeURIComponent(updated.id)}/audio?v=${stamp}`, "audio");
    }
    setSongSaveStatus("saved");
  } catch (err) {
    if (seq !== pitchRequestSeq) return;
    pitchError = (err as Error).message || "שינוי הטון נכשל";
    showToast(pitchError, "error");
  } finally {
    if (seq === pitchRequestSeq) {
      pitchBusy = false;
      updatePitchUi();
    }
  }
}

export function schedulePitchApply(): void {
  clearPitchTimer();
  pitchError = "";
  updatePitchUi();
  pitchDebounceTimer = setTimeout(() => {
    pitchDebounceTimer = undefined;
    void applyPitchNow();
  }, PITCH_DEBOUNCE_MS);
}

function setPitch(next: number): void {
  const clamped = clampPitchSemitones(next);
  if (clamped === studio.pitchSemitones) return;
  studio.pitchSemitones = clamped;
  recordStudioChange("pitch");
  schedulePitchApply();
}

export function setupAudioPitch(): void {
  const wire = (
    downId: "btn-pitch-down" | "btn-video-pitch-down",
    upId: "btn-pitch-up" | "btn-video-pitch-up",
    resetId: "btn-pitch-reset" | "btn-video-pitch-reset",
  ) => {
    $(downId).addEventListener("click", () => {
      $(downId).blur();
      setPitch(stepPitchSemitones(studio.pitchSemitones, -1));
    });
    $(upId).addEventListener("click", () => {
      $(upId).blur();
      setPitch(stepPitchSemitones(studio.pitchSemitones, 1));
    });
    $(resetId).addEventListener("click", () => {
      $(resetId).blur();
      setPitch(0);
    });
  };

  wire("btn-pitch-down", "btn-pitch-up", "btn-pitch-reset");
  wire("btn-video-pitch-down", "btn-video-pitch-up", "btn-video-pitch-reset");
  updatePitchUi();
}
