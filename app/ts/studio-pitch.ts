import { errorDetail, sendJson } from "./api.ts";
import { $, icon } from "./dom.ts";
import { formatTime } from "./format.ts";
import { NO_HTML, SafeHtml, html, setHtml } from "./html.ts";
import {
  MAX_PITCH_SEGMENTS,
  MAX_PITCH_SEMITONES,
  MIN_PITCH_SEGMENT_SECONDS,
  MIN_PITCH_SEMITONES,
  type PitchSegment,
  type PitchSnapTarget,
  activePitchSegmentIndex,
  canSplitPitchAt,
  canonicalPitchSegments,
  clampPitchSemitones,
  defaultPitchSegments,
  formatPitchClock,
  formatPitchLabel,
  formatPitchShort,
  hasPitchShift,
  isolatePitchRange,
  movePitchBoundary,
  normalizePitchSegments,
  parsePitchTimeInput,
  pitchProfileEquals,
  pitchSegmentBounds,
  removePitchSegment,
  setPitchSegmentSemitones,
  splitPitchSegments,
  stepPitchSemitones,
} from "./pitch.ts";
import { app, studio } from "./state.ts";
import { loadStudioAudioFromUrl, studioHasKaraoke, studioHasPlayableAudio, studioPlaysSinger } from "./studio-audio.ts";
import { activeStudioDrawer, openStudioDrawer, updateStudioRailStatus } from "./studio-drawer.ts";
import { recordStudioChange } from "./studio-history.ts";
import { flushSongSave, setSongSaveStatus } from "./studio-song.ts";
import { computeVerseBlocks, effectiveTimelineDuration, pixelToTime, timeToPercent } from "./timeline.ts";
import { showToast } from "./toast.ts";
import type { Song } from "./types.ts";
import { activeVerseIndex, isVerseTimed } from "./verses.ts";

// Karaoke key transposition (pitch shift in semitones, -6..+6) in the Studio — whole song or piecewise per section.
// Works uniformly for all three karaoke types:
// 1. Two-versions mode (uploaded / YouTube karaoke file)
// 2. Singer-only mode (karaoke derived by vocal removal)
// 3. Imported karaoke video (MP4 remuxed with piecewise pitch-shifted AAC audio, lossless video copy)

const PITCH_DEBOUNCE_MS = 400;

let pitchBusy = false;
let pitchError = "";
let pitchDebounceTimer: ReturnType<typeof setTimeout> | undefined;
let pitchRequestSeq = 0;
let activePitchPromise: Promise<void> = Promise.resolve();
let lastAppliedProfile: PitchSegment[] = defaultPitchSegments(0);

// Playhead sync caches (avoid DOM writes at 60fps when nothing changed)
let lastRegularPlayheadPct = "";
let lastVideoPlayheadPct = "";
let lastRegularPlayingIdx = -1;
let lastVideoPlayingIdx = -1;
let lastRegularSplitLabel = "";
let lastVideoSplitLabel = "";
let lastIsolateVerseKey = "";
let isDraggingBoundary = false;

function clearPitchTimer(): void {
  if (pitchDebounceTimer !== undefined) {
    clearTimeout(pitchDebounceTimer);
    pitchDebounceTimer = undefined;
  }
}

/** Records the canonical profile currently rendered on disk/player so redundant no-op splits do not re-render audio. */
export function syncAppliedPitchProfile(segments: readonly PitchSegment[]): void {
  lastAppliedProfile = canonicalPitchSegments(segments);
}

/** Cancels any pending pitch work (called when loading another song or resetting the studio). */
export function resetPitchState(): void {
  clearPitchTimer();
  pitchRequestSeq++;
  pitchBusy = false;
  pitchError = "";
  lastAppliedProfile = defaultPitchSegments(0);
  lastRegularPlayheadPct = "";
  lastVideoPlayheadPct = "";
  lastRegularPlayingIdx = -1;
  lastVideoPlayingIdx = -1;
  lastRegularSplitLabel = "";
  lastVideoSplitLabel = "";
  lastIsolateVerseKey = "";
}

/** Cancels only a pending debounce timer (used when an explicit save is about to persist `studio.pitchSegments`). */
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

function activeMediaElement(videoMode: boolean): HTMLMediaElement {
  return videoMode ? $("studio-video-preview") : $("studio-audio");
}

function pitchDuration(videoMode: boolean): number {
  if (videoMode) {
    const vid = $("studio-video-preview");
    if (Number.isFinite(vid.duration) && vid.duration > 0) return vid.duration;
    return studio.song?.duration && studio.song.duration > 0 ? studio.song.duration : 0;
  }
  const audio = $("studio-audio");
  if (Number.isFinite(audio.duration) && audio.duration > 0) return audio.duration;
  if (studio.song?.duration && studio.song.duration > 0) return studio.song.duration;
  const fallback = effectiveTimelineDuration(audio.duration, studio.verses, studio.song?.duration);
  return studio.verses.some(isVerseTimed) ? fallback : 0;
}

function ensureSegmentsValid(): PitchSegment[] {
  if (!Array.isArray(studio.pitchSegments) || studio.pitchSegments.length === 0) {
    studio.pitchSegments = defaultPitchSegments(0);
  }
  studio.selectedPitchIndex = Math.max(0, Math.min(studio.pitchSegments.length - 1, studio.selectedPitchIndex));
  return studio.pitchSegments;
}

function pitchToneClass(semitones: number): string {
  const n = clampPitchSemitones(semitones);
  if (n > 0) return "is-up";
  if (n < 0) return "is-down";
  return "is-neutral";
}

function verseSnapTargets(duration: number): PitchSnapTarget[] {
  if (studio.videoSongMode || studio.verses.length === 0 || !(duration > 0)) return [];
  const blocks = computeVerseBlocks(studio.verses, duration);
  const targets: PitchSnapTarget[] = [];
  for (const b of blocks) {
    targets.push({ time: b.start, label: `תחילת בית ${b.verseIndex + 1}` });
    targets.push({ time: b.end, label: `סוף בית ${b.verseIndex + 1}` });
  }
  return targets;
}

function focusedTimedVerseRange(duration: number): { verseNum: number; start: number; end: number } | null {
  if (studio.videoSongMode || studio.verses.length === 0 || !(duration > 0)) return null;
  let idx = -1;
  if (studio.selectedWord) {
    idx = studio.verses.findIndex((v) => v.id === studio.selectedWord!.verseId);
  }
  if (idx < 0 && studio.expandedVerseId !== null) {
    idx = studio.verses.findIndex((v) => v.id === studio.expandedVerseId);
  }
  if (idx < 0) {
    idx = activeVerseIndex(studio.verses, $("studio-audio").currentTime || 0);
  }
  if (idx < 0) return null;
  const blocks = computeVerseBlocks(studio.verses, duration);
  const block = blocks.find((b) => b.verseIndex === idx);
  if (!block || block.end - block.start < MIN_PITCH_SEGMENT_SECONDS) return null;
  return { verseNum: idx + 1, start: block.start, end: block.end };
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

function renderMiniTrack(blocksEl: HTMLElement, playheadEl: HTMLElement, videoMode: boolean, canAdjust: boolean, duration: number): void {
  const segs = ensureSegmentsValid();
  const dur = duration > 0 ? duration : Math.max(1, (segs[segs.length - 1]?.start_time ?? 0) + 10);
  const media = activeMediaElement(videoMode);
  const curTime = Number.isFinite(media.currentTime) ? media.currentTime : 0;
  const playingIdx = activePitchSegmentIndex(segs, curTime);
  const disabled = !canAdjust || pitchBusy;

  const partsHtml: SafeHtml[] = [];
  for (let i = 0; i < segs.length; i++) {
    const seg = segs[i]!;
    const { start, end } = pitchSegmentBounds(segs, i, dur);
    const leftPct = timeToPercent(start, dur);
    const rightPct = i === segs.length - 1 ? 100 : timeToPercent(end, dur);
    const widthPct = Math.max(1, rightPct - leftPct);
    const tone = pitchToneClass(seg.semitones);
    const isSelected = studio.selectedPitchIndex === i;
    const isPlaying = playingIdx === i;
    const shortVal = formatPitchShort(seg.semitones);
    const title = `חלק ${i + 1} (${formatPitchClock(start)}–${formatPitchClock(end)}): ${formatPitchLabel(seg.semitones)}`;

    partsHtml.push(html`
      <button
        type="button"
        class="pitch-mini-block ${tone}${isSelected ? " selected" : ""}${isPlaying ? " is-playing" : ""}"
        data-pitch-idx="${i}"
        style="left:${leftPct.toFixed(3)}%;width:${widthPct.toFixed(3)}%"
        title="${title}"
        aria-label="${title}"
        aria-pressed="${String(isSelected)}"
      ><span dir="ltr">${shortVal}</span></button>
    `);
  }

  // Draggable/keyboard-accessible dividers sit on the track element (sibling of blocks) so grips aren't clipped
  const track = blocksEl.parentElement!;
  track.querySelectorAll(".pitch-mini-divider").forEach((el) => el.remove());
  setHtml(blocksEl, html`${partsHtml}`);

  blocksEl.querySelectorAll<HTMLButtonElement>(".pitch-mini-block").forEach((btn) => {
    btn.addEventListener("click", () => {
      const idx = Number(btn.dataset.pitchIdx);
      selectPitchSegment(idx, true, videoMode);
    });
  });

  if (!disabled && dur > 0) {
    for (let i = 1; i < segs.length; i++) {
      const seg = segs[i]!;
      const leftPct = timeToPercent(seg.start_time, dur);
      const minT = segs[i - 1]!.start_time + MIN_PITCH_SEGMENT_SECONDS;
      const maxT = (segs[i + 1]?.start_time ?? dur) - MIN_PITCH_SEGMENT_SECONDS;
      const div = document.createElement("button");
      div.type = "button";
      div.className = "pitch-mini-divider";
      div.dataset.pitchDivider = String(i);
      div.style.left = `${leftPct.toFixed(3)}%`;
      div.setAttribute("role", "slider");
      div.setAttribute("aria-label", `גבול בין חלק ${i} לחלק ${i + 1}`);
      div.setAttribute("aria-valuemin", String(Math.round(minT * 10) / 10));
      div.setAttribute("aria-valuemax", String(Math.round(Math.max(minT, maxT) * 10) / 10));
      div.setAttribute("aria-valuenow", String(seg.start_time));
      div.setAttribute("aria-valuetext", formatPitchClock(seg.start_time));
      div.title = `גרור להזזת הגבול (${formatPitchClock(seg.start_time)}) · חצים להזזה מדויקת`;
      wireBoundaryHandle(div, i, track, videoMode, false);
      track.appendChild(div);
    }
  }

  const playPct = `${timeToPercent(curTime, dur).toFixed(2)}%`;
  playheadEl.style.left = playPct;
  if (videoMode) {
    lastVideoPlayheadPct = playPct;
    lastVideoPlayingIdx = playingIdx;
  } else {
    lastRegularPlayheadPct = playPct;
    lastRegularPlayingIdx = playingIdx;
  }
}

function renderPartsList(listEl: HTMLElement, videoMode: boolean, canAdjust: boolean, duration: number): void {
  const segs = ensureSegmentsValid();
  const dur = duration > 0 ? duration : Math.max(1, (segs[segs.length - 1]?.start_time ?? 0) + 10);
  const media = activeMediaElement(videoMode);
  const curTime = Number.isFinite(media.currentTime) ? media.currentTime : 0;
  const playingIdx = activePitchSegmentIndex(segs, curTime);
  const disabled = !canAdjust || pitchBusy;

  const rows = segs.map((seg, i) => {
    const { start, end } = pitchSegmentBounds(segs, i, dur);
    const tone = pitchToneClass(seg.semitones);
    const isSelected = studio.selectedPitchIndex === i;
    const isPlaying = playingIdx === i;
    const startStr = formatPitchClock(start);
    const endStr = i === segs.length - 1 && duration <= 0 ? "סוף" : formatPitchClock(end);
    const downDisabled = disabled || seg.semitones <= MIN_PITCH_SEMITONES;
    const upDisabled = disabled || seg.semitones >= MAX_PITCH_SEMITONES;

    return html`
      <li
        class="pitch-part-row${isSelected ? " selected" : ""}${isPlaying ? " is-playing" : ""}"
        data-pitch-row="${i}"
      >
        <div class="pitch-part-head">
          <span class="pitch-part-title">
            <span class="pitch-part-dot ${tone}" aria-hidden="true"></span>
            <span>חלק ${i + 1}</span>
          </span>
          <span class="pitch-part-range">
            ${
              i === 0
                ? html`<span>${startStr}</span>`
                : html`<input
                    type="text"
                    class="pitch-time-input"
                    data-pitch-time="${i}"
                    value="${startStr}"
                    aria-label="זמן התחלה של חלק ${i + 1}"
                    title="ערוך זמן התחלה (MM:SS) · חצים למעלה/למטה להזזה"
                    ${disabled ? "disabled" : ""}
                  />`
            }
            <span aria-hidden="true">–</span>
            <span>${endStr}</span>
          </span>
        </div>
        <div class="pitch-part-controls">
          <div class="pitch-seg pitch-seg-compact" role="group" aria-label="שינוי טון לחלק ${i + 1}">
            <button
              type="button"
              class="pitch-seg-btn"
              data-pitch-act="down"
              data-pitch-idx="${i}"
              title="הנמך את חלק ${i + 1} בחצי טון"
              aria-label="הנמך חלק ${i + 1} בחצי טון"
              ${downDisabled ? "disabled" : ""}
            >${icon("minus")}</button>
            <span
              class="pitch-seg-val ${seg.semitones !== 0 ? tone : ""}"
              dir="ltr"
              title="${formatPitchLabel(seg.semitones)}"
            >${formatPitchShort(seg.semitones)}</span>
            <button
              type="button"
              class="pitch-seg-btn"
              data-pitch-act="up"
              data-pitch-idx="${i}"
              title="העלה את חלק ${i + 1} בחצי טון"
              aria-label="העלה חלק ${i + 1} בחצי טון"
              ${upDisabled ? "disabled" : ""}
            >${icon("plus")}</button>
          </div>
          <div class="pitch-part-actions">
            ${
              i > 0
                ? html`<button
                    type="button"
                    class="pitch-part-icon-btn"
                    data-pitch-act="snap-now"
                    data-pitch-idx="${i}"
                    title="העבר את תחילת חלק ${i + 1} למיקום הנגן הנוכחי"
                    aria-label="קבע התחלת חלק ${i + 1} לזמן הנגן"
                    ${disabled ? "disabled" : ""}
                  >${icon("timer")}</button>`
                : NO_HTML
            }
            <button
              type="button"
              class="pitch-part-icon-btn"
              data-pitch-act="play"
              data-pitch-idx="${i}"
              title="השמע מחלק ${i + 1}"
              aria-label="השמע מחלק ${i + 1}"
              ${pitchBusy ? "disabled" : ""}
            >${icon("play")}</button>
            <button
              type="button"
              class="pitch-part-icon-btn is-remove"
              data-pitch-act="remove"
              data-pitch-idx="${i}"
              title="מזג והסר את חלק ${i + 1}"
              aria-label="הסר את חלק ${i + 1}"
              ${disabled ? "disabled" : ""}
            >${icon("x")}</button>
          </div>
        </div>
      </li>
    `;
  });

  setHtml(listEl, html`${rows}`);

  // Wire row selection, steppers, play, snap-to-playhead, remove, and inline start-time editing
  listEl.querySelectorAll<HTMLElement>("[data-pitch-row]").forEach((row) => {
    row.addEventListener("click", (e) => {
      if ((e.target as HTMLElement).closest("button, input")) return;
      const idx = Number(row.dataset.pitchRow);
      selectPitchSegment(idx, true, videoMode);
    });
  });

  listEl.querySelectorAll<HTMLButtonElement>("[data-pitch-act]").forEach((btn) => {
    btn.addEventListener("click", (e) => {
      e.stopPropagation();
      btn.blur();
      const idx = Number(btn.dataset.pitchIdx);
      const act = btn.dataset.pitchAct;
      const cur = ensureSegmentsValid();
      if (act === "down" || act === "up") {
        const seg = cur[idx];
        if (!seg) return;
        const nextVal = stepPitchSemitones(seg.semitones, act === "up" ? 1 : -1);
        updateSegmentSemitones(idx, nextVal);
      } else if (act === "play") {
        const seg = cur[idx];
        if (!seg) return;
        studio.selectedPitchIndex = idx;
        media.currentTime = seg.start_time;
        void media.play().catch(() => {});
        updatePitchUi();
      } else if (act === "snap-now") {
        const now = Number.isFinite(media.currentTime) ? media.currentTime : 0;
        const d = pitchDuration(videoMode);
        const prevStart = cur[idx - 1]?.start_time ?? 0;
        const nextStart = cur[idx + 1]?.start_time ?? d;
        if (now < prevStart + MIN_PITCH_SEGMENT_SECONDS - 0.05 || now > nextStart - MIN_PITCH_SEGMENT_SECONDS + 0.05) {
          showToast(
            `מיקום הנגן (${formatPitchClock(now)}) מחוץ לטווח של חלק ${iLabel(idx)} (${formatPitchClock(prevStart + MIN_PITCH_SEGMENT_SECONDS)}–${formatPitchClock(nextStart - MIN_PITCH_SEGMENT_SECONDS)})`,
            "error",
          );
          return;
        }
        commitBoundaryMove(idx, now, d, false);
      } else if (act === "remove") {
        deletePitchSegment(idx);
      }
    });
  });

  listEl.querySelectorAll<HTMLInputElement>("[data-pitch-time]").forEach((input) => {
    const idx = Number(input.dataset.pitchTime);
    const commitInput = () => {
      const parsed = parsePitchTimeInput(input.value);
      const cur = ensureSegmentsValid();
      const seg = cur[idx];
      if (!seg) return;
      if (parsed === null) {
        input.value = formatPitchClock(seg.start_time);
        return;
      }
      const d = pitchDuration(videoMode);
      commitBoundaryMove(idx, parsed, d, false);
    };
    input.addEventListener("click", (e) => e.stopPropagation());
    input.addEventListener("keydown", (e) => {
      if (e.key === "Enter") {
        e.preventDefault();
        commitInput();
        input.blur();
      } else if (e.key === "Escape") {
        e.preventDefault();
        const seg = ensureSegmentsValid()[idx];
        if (seg) input.value = formatPitchClock(seg.start_time);
        input.blur();
      } else if (e.key === "ArrowUp" || e.key === "ArrowDown") {
        e.preventDefault();
        const step = e.shiftKey ? 2.0 : 0.5;
        const delta = e.key === "ArrowUp" ? step : -step;
        const seg = ensureSegmentsValid()[idx];
        if (!seg) return;
        commitBoundaryMove(idx, seg.start_time + delta, pitchDuration(videoMode), false);
        const refreshed = listEl.querySelector<HTMLInputElement>(`[data-pitch-time="${idx}"]`);
        refreshed?.focus();
      }
    });
    input.addEventListener("blur", commitInput);
  });
}

function iLabel(idx: number): string {
  return String(idx + 1);
}

/** Renders the full-width DAW Timeline Pitch Lane synced 1:1 with the Ruler, Verses, Waveform, and Playhead. */
export function renderDawPitchLane(): void {
  const lane = $("timeline-pitch-lane");
  const hasKaraoke = studioHasKaraoke() && !studio.karaokeStale;
  const segs = ensureSegmentsValid();
  const visible = !studio.videoSongMode && hasKaraoke && (segs.length > 1 || activeStudioDrawer() === "tools");
  lane.hidden = !visible;
  if (!visible) return;

  const dur = pitchDuration(false);
  const effectiveDur = dur > 0 ? dur : Math.max(1, (segs[segs.length - 1]?.start_time ?? 0) + 10);
  const audio = $("studio-audio");
  const curTime = Number.isFinite(audio.currentTime) ? audio.currentTime : 0;
  const playingIdx = activePitchSegmentIndex(segs, curTime);
  const canAdjust = hasKaraoke && !studio.deriveBusy && !pitchBusy;

  const blocksHtml = segs.map((seg, i) => {
    const { start, end } = pitchSegmentBounds(segs, i, effectiveDur);
    const leftPct = timeToPercent(start, effectiveDur);
    const rightPct = i === segs.length - 1 ? 100 : timeToPercent(end, effectiveDur);
    const widthPct = Math.max(0.8, rightPct - leftPct);
    const tone = pitchToneClass(seg.semitones);
    const isSelected = segs.length > 1 && studio.selectedPitchIndex === i;
    const isPlaying = segs.length > 1 && playingIdx === i;
    const label = segs.length === 1 ? `טון: ${formatPitchShort(seg.semitones)}` : formatPitchShort(seg.semitones);
    const title =
      segs.length === 1
        ? `טון כל השיר: ${formatPitchLabel(seg.semitones)} · לחץ לניווט ופתיחת כלי הטון`
        : `חלק ${i + 1} (${formatPitchClock(start)}–${formatPitchClock(end)}): ${formatPitchLabel(seg.semitones)} · לחץ לבחירה · לחיצה כפולה להשמעה`;

    return html`
      <div
        class="daw-pitch-block ${tone}${isSelected ? " selected" : ""}${isPlaying ? " is-playing" : ""}"
        data-daw-pitch-idx="${i}"
        style="left:${leftPct.toFixed(3)}%;width:${widthPct.toFixed(3)}%"
        title="${title}"
      >
        <span class="daw-pitch-block-label" dir="rtl">${icon("music")}<span dir="ltr">${label}</span></span>
      </div>
    `;
  });

  setHtml(lane, html`${blocksHtml}`);

  lane.querySelectorAll<HTMLElement>("[data-daw-pitch-idx]").forEach((el) => {
    const idx = Number(el.dataset.dawPitchIdx);
    el.addEventListener("click", (e) => {
      e.stopPropagation();
      // Seek to clicked position along the timeline and select this pitch part
      const rect = $("timeline-track-content").getBoundingClientRect();
      if (rect.width > 0 && dur > 0) {
        const clickedTime = pixelToTime(e.clientX, rect.left, rect.width, dur);
        if (Number.isFinite(audio.duration) && audio.duration > 0) {
          audio.currentTime = Math.min(audio.duration, clickedTime);
        }
      }
      studio.selectedPitchIndex = idx;
      if (activeStudioDrawer() !== "tools") {
        openStudioDrawer("tools");
      }
      updatePitchUi();
    });
    el.addEventListener("dblclick", (e) => {
      e.stopPropagation();
      const seg = ensureSegmentsValid()[idx];
      if (!seg) return;
      studio.selectedPitchIndex = idx;
      audio.currentTime = seg.start_time;
      void audio.play().catch(() => {});
      updatePitchUi();
    });
  });

  if (canAdjust && dur > 0) {
    for (let i = 1; i < segs.length; i++) {
      const seg = segs[i]!;
      const leftPct = timeToPercent(seg.start_time, effectiveDur);
      const minT = segs[i - 1]!.start_time + MIN_PITCH_SEGMENT_SECONDS;
      const maxT = (segs[i + 1]?.start_time ?? effectiveDur) - MIN_PITCH_SEGMENT_SECONDS;
      const div = document.createElement("button");
      div.type = "button";
      div.className = "daw-pitch-divider";
      div.dataset.pitchDivider = String(i);
      div.style.left = `${leftPct.toFixed(3)}%`;
      div.setAttribute("role", "slider");
      div.setAttribute("aria-label", `גבול בין חלק טון ${i} לחלק ${i + 1}`);
      div.setAttribute("aria-valuemin", String(Math.round(minT * 10) / 10));
      div.setAttribute("aria-valuemax", String(Math.round(Math.max(minT, maxT) * 10) / 10));
      div.setAttribute("aria-valuenow", String(seg.start_time));
      div.setAttribute("aria-valuetext", formatPitchClock(seg.start_time));
      div.title = `גרור להזזת נקודת שינוי הטון (${formatPitchClock(seg.start_time)}) · Shift לביטול הצמדה לבתים`;
      wireBoundaryHandle(div, i, $("timeline-track-content"), false, true);
      lane.appendChild(div);
    }
  }
}

function wireBoundaryHandle(handle: HTMLButtonElement, index: number, trackEl: HTMLElement, videoMode: boolean, isDawLane: boolean): void {
  // Keyboard nudge on slider handle (ArrowLeft/ArrowRight along the LTR timeline)
  handle.addEventListener("keydown", (e) => {
    if (e.key !== "ArrowLeft" && e.key !== "ArrowRight") return;
    e.preventDefault();
    e.stopPropagation();
    const step = e.shiftKey ? 2.0 : 0.5;
    const delta = e.key === "ArrowRight" ? step : -step;
    const cur = ensureSegmentsValid()[index];
    if (!cur) return;
    commitBoundaryMove(index, cur.start_time + delta, pitchDuration(videoMode), false);
    // Restore focus to the rebuilt divider handle so repeated Arrow taps keep working smoothly
    const container = isDawLane ? $("timeline-pitch-lane") : trackEl;
    container.querySelector<HTMLElement>(`[data-pitch-divider="${index}"]`)?.focus();
  });

  handle.addEventListener("pointerdown", (e) => {
    if (e.button !== 0 || pitchBusy) return;
    e.preventDefault();
    e.stopPropagation();

    const dur = pitchDuration(videoMode);
    if (!(dur > 0)) return;
    const preDragSegments = structuredClone(ensureSegmentsValid());
    const snapTargets = isDawLane ? verseSnapTargets(dur) : [];
    const tooltip = isDawLane ? $("timeline-drag-tooltip") : null;
    let moved = false;

    handle.setPointerCapture(e.pointerId);
    handle.classList.add("is-dragging");
    isDraggingBoundary = true;

    const finish = (cancelled: boolean, pointerId?: number) => {
      handle.removeEventListener("pointermove", onMove);
      handle.removeEventListener("pointerup", onUp);
      handle.removeEventListener("pointercancel", onCancel);
      window.removeEventListener("keydown", onKeyCancel, true);
      if (pointerId !== undefined) {
        try {
          handle.releasePointerCapture(pointerId);
        } catch {
          // Ignore if capture was already released
        }
      }
      handle.classList.remove("is-dragging");
      if (tooltip) tooltip.hidden = true;
      isDraggingBoundary = false;

      if (cancelled) {
        studio.pitchSegments = preDragSegments;
        updatePitchUi();
        return;
      }

      if (moved) {
        const prevT = preDragSegments[index]?.start_time;
        const nextT = studio.pitchSegments[index]?.start_time;
        if (prevT !== nextT) {
          studio.selectedPitchIndex = index;
          recordStudioChange("pitch-boundary");
          updatePitchUi();
          maybeSchedulePitchApply();
          return;
        }
      }
      updatePitchUi();
    };

    const onKeyCancel = (ke: KeyboardEvent) => {
      if (ke.key !== "Escape") return;
      ke.preventDefault();
      ke.stopImmediatePropagation();
      finish(true, e.pointerId);
    };

    const onMove = (ev: PointerEvent) => {
      moved = true;
      const rect = trackEl.getBoundingClientRect();
      if (!(rect.width > 0)) return;
      const rawTime = pixelToTime(ev.clientX, rect.left, rect.width, dur);
      const targets = ev.shiftKey ? [] : snapTargets;
      const res = movePitchBoundary(studio.pitchSegments, index, rawTime, dur, targets);
      studio.pitchSegments = res.segments;

      // Update visuals in place without rebuilding the DOM while dragging
      const pct = timeToPercent(res.time, dur);
      handle.style.left = `${pct.toFixed(3)}%`;
      handle.setAttribute("aria-valuenow", String(res.time));
      handle.setAttribute("aria-valuetext", formatPitchClock(res.time));

      const prevSeg = res.segments[index - 1]!;
      const nextSeg = res.segments[index + 1];
      const prevLeft = timeToPercent(prevSeg.start_time, dur);
      const nextRight = nextSeg ? timeToPercent(nextSeg.start_time, dur) : 100;

      const blockAttr = isDawLane ? "data-daw-pitch-idx" : "data-pitch-idx";
      const scope = isDawLane ? $("timeline-pitch-lane") : trackEl;
      const leftBlock = scope.querySelector<HTMLElement>(`[${blockAttr}="${index - 1}"]`);
      const rightBlock = scope.querySelector<HTMLElement>(`[${blockAttr}="${index}"]`);
      if (leftBlock) {
        leftBlock.style.width = `${Math.max(0.8, pct - prevLeft).toFixed(3)}%`;
      }
      if (rightBlock) {
        rightBlock.style.left = `${pct.toFixed(3)}%`;
        rightBlock.style.width = `${Math.max(0.8, nextRight - pct).toFixed(3)}%`;
      }

      // Live-update the matching input value in the parts list
      const listId = videoMode ? "video-pitch-parts-list" : "pitch-parts-list";
      const timeInput = $(listId).querySelector<HTMLInputElement>(`[data-pitch-time="${index}"]`);
      if (timeInput) timeInput.value = formatPitchClock(res.time);

      if (tooltip) {
        tooltip.hidden = false;
        tooltip.textContent = res.snappedLabel ? `${formatTime(res.time)} · ${res.snappedLabel}` : formatTime(res.time);
        tooltip.style.left = `${pct.toFixed(2)}%`;
      }
    };

    const onUp = (ev: PointerEvent) => finish(false, ev.pointerId);
    const onCancel = (ev: PointerEvent) => finish(true, ev.pointerId);

    window.addEventListener("keydown", onKeyCancel, true);
    handle.addEventListener("pointermove", onMove);
    handle.addEventListener("pointerup", onUp);
    handle.addEventListener("pointercancel", onCancel);
  });
}

function updateSplitButtonLabel(videoMode: boolean, curTime: number, dur: number): void {
  const segs = ensureSegmentsValid();
  const canSplitNow = canSplitPitchAt(segs, curTime, dur);
  const label = canSplitNow ? `פצל ב-${formatPitchClock(curTime)}` : segs.length > 1 ? "פצל מקטע" : "פצל לחלקים";
  if (videoMode) {
    if (label !== lastVideoSplitLabel) {
      lastVideoSplitLabel = label;
      $("video-pitch-split-label").textContent = label;
    }
  } else {
    if (label !== lastRegularSplitLabel) {
      lastRegularSplitLabel = label;
      $("pitch-split-label").textContent = label;
    }
  }
}

function updateIsolateVerseButton(canAdjust: boolean, dur: number): void {
  const btn = $("btn-pitch-isolate-verse");
  const focused = canAdjust ? focusedTimedVerseRange(dur) : null;
  const key = focused ? `${focused.verseNum}:${focused.start}:${focused.end}:${pitchBusy ? 1 : 0}` : "none";
  if (key === lastIsolateVerseKey) return;
  lastIsolateVerseKey = key;

  if (!focused) {
    btn.hidden = true;
    return;
  }
  btn.hidden = false;
  btn.disabled = pitchBusy || ensureSegmentsValid().length >= MAX_PITCH_SEGMENTS;
  $("pitch-isolate-verse-label").textContent = `מקטע לבית ${focused.verseNum}`;
  btn.title = `צור מקטע טון נפרד לבית ${focused.verseNum} (${formatPitchClock(focused.start)}–${formatPitchClock(focused.end)})`;
}

/** Lightweight O(1) playhead updater called during playback without rebuilding DOM. */
export function updatePitchPlayhead(curTime: number, videoMode = studio.videoSongMode): void {
  if (isDraggingBoundary) return;
  const segs = ensureSegmentsValid();
  const dur = pitchDuration(videoMode);
  const safeTime = Number.isFinite(curTime) && curTime > 0 ? curTime : 0;

  if (dur > 0) {
    updateSplitButtonLabel(videoMode, safeTime, dur);
  }
  if (!videoMode) {
    const canAdjust = studioHasKaraoke() && !studio.karaokeStale && !studio.deriveBusy;
    updateIsolateVerseButton(canAdjust, dur);
  }

  if (segs.length <= 1 || !(dur > 0)) return;

  const pctStr = `${timeToPercent(safeTime, dur).toFixed(2)}%`;
  const playingIdx = activePitchSegmentIndex(segs, safeTime);

  if (videoMode) {
    if (pctStr !== lastVideoPlayheadPct) {
      lastVideoPlayheadPct = pctStr;
      $("video-pitch-mini-playhead").style.left = pctStr;
    }
    if (playingIdx !== lastVideoPlayingIdx) {
      lastVideoPlayingIdx = playingIdx;
      $("video-pitch-mini-blocks")
        .querySelectorAll<HTMLElement>("[data-pitch-idx]")
        .forEach((el) => el.classList.toggle("is-playing", Number(el.dataset.pitchIdx) === playingIdx));
      $("video-pitch-parts-list")
        .querySelectorAll<HTMLElement>("[data-pitch-row]")
        .forEach((el) => el.classList.toggle("is-playing", Number(el.dataset.pitchRow) === playingIdx));
    }
  } else {
    if (pctStr !== lastRegularPlayheadPct) {
      lastRegularPlayheadPct = pctStr;
      $("pitch-mini-playhead").style.left = pctStr;
    }
    if (playingIdx !== lastRegularPlayingIdx) {
      lastRegularPlayingIdx = playingIdx;
      $("pitch-mini-blocks")
        .querySelectorAll<HTMLElement>("[data-pitch-idx]")
        .forEach((el) => el.classList.toggle("is-playing", Number(el.dataset.pitchIdx) === playingIdx));
      $("pitch-parts-list")
        .querySelectorAll<HTMLElement>("[data-pitch-row]")
        .forEach((el) => el.classList.toggle("is-playing", Number(el.dataset.pitchRow) === playingIdx));
      $("timeline-pitch-lane")
        .querySelectorAll<HTMLElement>("[data-daw-pitch-idx]")
        .forEach((el) => el.classList.toggle("is-playing", Number(el.dataset.dawPitchIdx) === playingIdx));
    }
  }
}

function renderPitchBox(opts: {
  videoMode: boolean;
  boxId: "pitch-box" | "video-pitch-box";
  singleRowId: "pitch-single-row" | "video-pitch-single-row";
  multiWrapId: "pitch-mini-wrap" | "video-pitch-multi-wrap";
  miniBlocksId: "pitch-mini-blocks" | "video-pitch-mini-blocks";
  miniPlayheadId: "pitch-mini-playhead" | "video-pitch-mini-playhead";
  partsListId: "pitch-parts-list" | "video-pitch-parts-list";
  splitBtnId: "btn-pitch-split" | "btn-video-pitch-split";
  downId: "btn-pitch-down" | "btn-video-pitch-down";
  upId: "btn-pitch-up" | "btn-video-pitch-up";
  resetId: "btn-pitch-reset" | "btn-video-pitch-reset";
  valueId: "pitch-value" | "video-pitch-value";
  busyId: "pitch-busy" | "video-pitch-busy";
  helpId: "pitch-help" | "video-pitch-help";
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

  const segs = ensureSegmentsValid();
  const isMulti = segs.length > 1;
  const dur = pitchDuration(opts.videoMode);
  const media = activeMediaElement(opts.videoMode);
  const curTime = Number.isFinite(media.currentTime) ? media.currentTime : 0;
  const disabled = !opts.canAdjust || pitchBusy;

  // Toggle single-segment fast stepper vs multi-part interactive editor
  $(opts.singleRowId).hidden = isMulti;
  $(opts.multiWrapId).hidden = !isMulti;
  if (!opts.videoMode) {
    $(opts.partsListId).hidden = !isMulti;
  }

  if (!isMulti) {
    const semitones = clampPitchSemitones(segs[0]?.semitones ?? 0);
    const valueEl = $(opts.valueId);
    valueEl.textContent = formatPitchShort(semitones);
    valueEl.classList.toggle("is-shifted", semitones !== 0);
    valueEl.classList.toggle("is-up", semitones > 0);
    valueEl.classList.toggle("is-down", semitones < 0);
    valueEl.title = formatPitchLabel(semitones);
    $(opts.downId).disabled = disabled || semitones <= MIN_PITCH_SEMITONES;
    $(opts.upId).disabled = disabled || semitones >= MAX_PITCH_SEMITONES;
  } else {
    renderMiniTrack($(opts.miniBlocksId), $(opts.miniPlayheadId), opts.videoMode, opts.canAdjust, dur);
    renderPartsList($(opts.partsListId), opts.videoMode, opts.canAdjust, dur);
  }

  // Split button & verse-isolate button
  const canSplitAny = !disabled && dur >= MIN_PITCH_SEGMENT_SECONDS * 2 && segs.length < MAX_PITCH_SEGMENTS;
  $(opts.splitBtnId).disabled = !canSplitAny;
  // Reset cached label so single<->multi text updates immediately
  if (opts.videoMode) lastVideoSplitLabel = "";
  else lastRegularSplitLabel = "";
  updateSplitButtonLabel(opts.videoMode, curTime, dur);

  if (!opts.videoMode) {
    lastIsolateVerseKey = "";
    updateIsolateVerseButton(opts.canAdjust, dur);
  }

  // Busy & Reset controls
  $(opts.busyId).hidden = !pitchBusy;
  const resetBtn = $(opts.resetId);
  const canReset = hasPitchShift(segs) || isMulti;
  resetBtn.hidden = !canReset || pitchBusy;
  resetBtn.disabled = disabled;

  // Helper copy
  const helpEl = $(opts.helpId);
  if (isMulti) {
    helpEl.textContent = opts.videoMode
      ? `${segs.length} חלקים · גרור את הגבולות על הפס או ערוך זמן וטון לכל חלק.`
      : `${segs.length} חלקים · מעבר חלק בין הטונים. גרור גבולות בציר הזמן או ערוך כאן.`;
  } else {
    helpEl.textContent = opts.videoMode ? "חצאי טון (±6), לכל השיר או לפי חלקים" : "חצאי טון (±6) לכל השיר, או פצל לחלקים עם טון שונה לכל קטע.";
  }

  // Error / blocked status line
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
    videoMode: false,
    boxId: "pitch-box",
    singleRowId: "pitch-single-row",
    multiWrapId: "pitch-mini-wrap",
    miniBlocksId: "pitch-mini-blocks",
    miniPlayheadId: "pitch-mini-playhead",
    partsListId: "pitch-parts-list",
    splitBtnId: "btn-pitch-split",
    downId: "btn-pitch-down",
    upId: "btn-pitch-up",
    resetId: "btn-pitch-reset",
    valueId: "pitch-value",
    busyId: "pitch-busy",
    helpId: "pitch-help",
    statusId: "pitch-status",
    visible: !studio.videoSongMode && studioHasPlayableAudio(),
    canAdjust: hasKaraoke && !studio.deriveBusy,
    blockedReason,
  });
  $("audio-tools-bar").hidden = $("pitch-box").hidden && $("cut-box").hidden;

  renderPitchBox({
    videoMode: true,
    boxId: "video-pitch-box",
    singleRowId: "video-pitch-single-row",
    multiWrapId: "video-pitch-multi-wrap",
    miniBlocksId: "video-pitch-mini-blocks",
    miniPlayheadId: "video-pitch-mini-playhead",
    partsListId: "video-pitch-parts-list",
    splitBtnId: "btn-video-pitch-split",
    downId: "btn-video-pitch-down",
    upId: "btn-video-pitch-up",
    resetId: "btn-video-pitch-reset",
    valueId: "video-pitch-value",
    busyId: "video-pitch-busy",
    helpId: "video-pitch-help",
    statusId: "video-pitch-status",
    visible: studio.videoSongMode && !!studio.song?.has_video,
    canAdjust: studio.videoSongMode && !!studio.song?.id && !!studio.song.has_video,
    blockedReason: "",
  });

  renderDawPitchLane();
  updateStudioRailStatus();
}

/** Persists (or previews, for unsaved conversions) the current `studio.pitchSegments` on the karaoke media. */
export function applyPitchNow(): Promise<void> {
  const run = runApplyPitchNow();
  activePitchPromise = run;
  return run;
}

async function runApplyPitchNow(): Promise<void> {
  clearPitchTimer();
  const targetProfile = canonicalPitchSegments(studio.pitchSegments);
  const shifted = hasPitchShift(targetProfile);
  const seq = ++pitchRequestSeq;

  // Regular song with an unpersisted in-memory karaoke file while converting an imported video:
  // preview via /api/audio/pitch-shift without touching the video song on disk until explicit Save.
  if (studio.convertingVideoSong && studio.karaokeFile) {
    pitchBusy = true;
    pitchError = "";
    updatePitchUi();
    try {
      if (!shifted) {
        if (seq !== pitchRequestSeq) return;
        lastAppliedProfile = targetProfile;
        reloadMediaPreservingPosition($("studio-audio"), URL.createObjectURL(studio.karaokeFile), "audio", true);
      } else {
        const form = new FormData();
        form.append("audio", studio.karaokeFile, studio.karaokeFile.name || "karaoke.mp3");
        form.append("pitch_segments", JSON.stringify(targetProfile));
        const res = await fetch("/api/audio/pitch-shift", { method: "POST", body: form });
        if (!res.ok) throw new Error(await errorDetail(res, "שינוי הטון נכשל"));
        const blob = await res.blob();
        if (seq !== pitchRequestSeq) return;
        lastAppliedProfile = targetProfile;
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
      return;
    }
    if (!studio.videoSongMode && !song.has_audio) {
      return;
    }
    if (studio.videoSongMode && !song.has_video) {
      return;
    }

    const body = targetProfile.length <= 1 ? { pitch_semitones: targetProfile[0]?.semitones ?? 0 } : { pitch_segments: targetProfile };
    const res = await sendJson(`/api/songs/${encodeURIComponent(song.id)}/pitch`, "PUT", body);
    if (!res.ok) throw new Error(await errorDetail(res, "שינוי הטון נכשל"));
    const updated: Song = await res.json();
    if (seq !== pitchRequestSeq) return;

    lastAppliedProfile = targetProfile;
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

/** Schedules a server pitch re-render only when the canonical pitch profile actually differs from the rendered audio. */
function maybeSchedulePitchApply(): void {
  if (pitchProfileEquals(studio.pitchSegments, lastAppliedProfile)) {
    updatePitchUi();
    return;
  }
  schedulePitchApply();
}

function selectPitchSegment(index: number, seek: boolean, videoMode: boolean): void {
  const segs = ensureSegmentsValid();
  if (index < 0 || index >= segs.length) return;
  studio.selectedPitchIndex = index;
  if (seek) {
    const media = activeMediaElement(videoMode);
    const seg = segs[index]!;
    if (Number.isFinite(media.duration) && media.duration > 0) {
      media.currentTime = Math.min(media.duration, seg.start_time);
    }
  }
  updatePitchUi();
}

function updateSegmentSemitones(index: number, nextSemitones: number): void {
  const segs = ensureSegmentsValid();
  const seg = segs[index];
  if (!seg) return;
  const clamped = clampPitchSemitones(nextSemitones);
  if (clamped === seg.semitones) return;
  studio.pitchSegments = setPitchSegmentSemitones(segs, index, clamped);
  studio.selectedPitchIndex = index;
  recordStudioChange(`pitch-${index}`);
  maybeSchedulePitchApply();
}

function splitAtCurrentPlayhead(videoMode: boolean): void {
  const segs = ensureSegmentsValid();
  const dur = pitchDuration(videoMode);
  const media = activeMediaElement(videoMode);
  const curTime = Number.isFinite(media.currentTime) ? media.currentTime : 0;
  const result = splitPitchSegments(segs, curTime, dur, studio.selectedPitchIndex);
  if ("error" in result) {
    showToast(result.error, "error");
    return;
  }
  studio.pitchSegments = result.segments;
  studio.selectedPitchIndex = result.newIndex;
  recordStudioChange();
  updatePitchUi();
  if (result.usedFallback) {
    showToast(`נוסף פיצול ב-${formatPitchClock(result.splitTime)} — שנה את הטון או גרור את הגבול`, "info");
  }
}

function isolateFocusedVerse(): void {
  const dur = pitchDuration(false);
  const focused = focusedTimedVerseRange(dur);
  if (!focused) return;
  const result = isolatePitchRange(ensureSegmentsValid(), focused.start, focused.end, dur);
  if ("error" in result) {
    showToast(result.error, "error");
    return;
  }
  studio.pitchSegments = result.segments;
  studio.selectedPitchIndex = result.rangeIndex;
  recordStudioChange();
  updatePitchUi();
  showToast(`נוצר מקטע נפרד לבית ${focused.verseNum} (${formatPitchClock(focused.start)}–${formatPitchClock(focused.end)})`, "info");
}

function commitBoundaryMove(index: number, targetTime: number, duration: number, allowSnap: boolean): void {
  const segs = ensureSegmentsValid();
  if (index <= 0 || index >= segs.length) return;
  const targets = allowSnap ? verseSnapTargets(duration) : [];
  const res = movePitchBoundary(segs, index, targetTime, duration, targets);
  if (Math.abs(res.time - segs[index]!.start_time) < 0.005) {
    updatePitchUi();
    return;
  }
  studio.pitchSegments = normalizePitchSegments(res.segments, 0, false);
  studio.selectedPitchIndex = index;
  recordStudioChange("pitch-boundary");
  maybeSchedulePitchApply();
}

function deletePitchSegment(index: number): void {
  const segs = ensureSegmentsValid();
  const res = removePitchSegment(segs, index);
  studio.pitchSegments = res.segments;
  studio.selectedPitchIndex = res.selectedIndex;
  recordStudioChange();
  maybeSchedulePitchApply();
}

function resetAllPitch(): void {
  const segs = ensureSegmentsValid();
  if (segs.length === 1 && segs[0]!.semitones === 0) return;
  studio.pitchSegments = defaultPitchSegments(0);
  studio.selectedPitchIndex = 0;
  recordStudioChange();
  maybeSchedulePitchApply();
}

export function setupAudioPitch(): void {
  const wire = (
    videoMode: boolean,
    downId: "btn-pitch-down" | "btn-video-pitch-down",
    upId: "btn-pitch-up" | "btn-video-pitch-up",
    resetId: "btn-pitch-reset" | "btn-video-pitch-reset",
    splitId: "btn-pitch-split" | "btn-video-pitch-split",
  ) => {
    $(downId).addEventListener("click", () => {
      $(downId).blur();
      const cur = ensureSegmentsValid()[0]?.semitones ?? 0;
      updateSegmentSemitones(0, stepPitchSemitones(cur, -1));
    });
    $(upId).addEventListener("click", () => {
      $(upId).blur();
      const cur = ensureSegmentsValid()[0]?.semitones ?? 0;
      updateSegmentSemitones(0, stepPitchSemitones(cur, 1));
    });
    $(resetId).addEventListener("click", () => {
      $(resetId).blur();
      resetAllPitch();
    });
    $(splitId).addEventListener("click", () => {
      $(splitId).blur();
      splitAtCurrentPlayhead(videoMode);
    });
  };

  wire(false, "btn-pitch-down", "btn-pitch-up", "btn-pitch-reset", "btn-pitch-split");
  wire(true, "btn-video-pitch-down", "btn-video-pitch-up", "btn-video-pitch-reset", "btn-video-pitch-split");

  $("btn-pitch-isolate-verse").addEventListener("click", () => {
    $("btn-pitch-isolate-verse").blur();
    isolateFocusedVerse();
  });

  // Keep video mode pitch bar & split button synced with <video id="studio-video-preview">
  const videoEl = $("studio-video-preview");
  videoEl.addEventListener("loadedmetadata", () => {
    if (studio.videoSongMode) updatePitchUi();
  });
  videoEl.addEventListener("timeupdate", () => {
    if (studio.videoSongMode) updatePitchPlayhead(videoEl.currentTime, true);
  });
  videoEl.addEventListener("seeked", () => {
    if (studio.videoSongMode) updatePitchPlayhead(videoEl.currentTime, true);
  });

  // Also refresh regular pitch UI when audio metadata finishes loading so duration-dependent controls enable
  $("studio-audio").addEventListener("loadedmetadata", () => {
    if (!studio.videoSongMode) updatePitchUi();
  });

  updatePitchUi();
}
