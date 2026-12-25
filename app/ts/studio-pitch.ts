import { errorDetail, sendJson } from "./api.ts";
import { NO_CUT } from "./audio-cut.ts";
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
  canSplitClipAt,
  canonicalPitchSegments,
  clampPitchSemitones,
  defaultPitchSegments,
  edgeClipDeletedKind,
  formatPitchClock,
  formatPitchLabel,
  formatPitchShort,
  hasPitchShift,
  isolatePitchRange,
  movePitchBoundaryWithCut,
  normalizePitchSegments,
  parsePitchTimeInput,
  pitchProfileEquals,
  pitchSegmentBounds,
  removePitchSegmentWithCut,
  setPitchSegmentSemitones,
  splitClipSegments,
  stepPitchSemitones,
  toggleEdgeClipDeleted,
} from "./pitch.ts";
import { app, studio } from "./state.ts";
import { loadStudioAudioFromUrl, studioHasKaraoke, studioHasPlayableAudio, studioPlaysSinger } from "./studio-audio.ts";
import { applyStagedCut, isPendingRecordingCut, setCutChangedListener, updateCutUi } from "./studio-cut.ts";
import { recordStudioChange } from "./studio-history.ts";
import { flushSongSave, setSongSaveStatus } from "./studio-song.ts";
import { computeVerseBlocks, effectiveTimelineDuration, pixelToTime, timeToPercent } from "./timeline.ts";
import { showToast } from "./toast.ts";
import type { Song } from "./types.ts";
import { activeVerseIndex, isVerseTimed } from "./verses.ts";

// Unified Audio Clips (Pitch + Staged Edge Trim) in the Studio — directly on the DAW timeline and in a
// proportional clip track for imported karaoke videos. Clicking any clip opens an anchored top-layer popover.
// Works uniformly for all three karaoke types:
// 1. Two-versions mode (uploaded / YouTube karaoke file)
// 2. Singer-only mode (karaoke derived by vocal removal; edge trimming also works before vocal removal)
// 3. Imported karaoke video (MP4 remuxed with piecewise pitch-shifted AAC audio, lossless video copy)

const PITCH_DEBOUNCE_MS = 400;

let pitchBusy = false;
let pitchError = "";
let pitchDebounceTimer: ReturnType<typeof setTimeout> | undefined;
let pitchRequestSeq = 0;
let activePitchPromise: Promise<void> = Promise.resolve();
let lastAppliedProfile: PitchSegment[] = defaultPitchSegments(0);

// Top-layer clip popover state
let popoverOpen = false;
let popoverVideoMode = false;

// Playhead sync caches (avoid DOM writes at 60fps when nothing changed)
let lastVideoPlayheadPct = "";
let lastRegularPlayingIdx = -1;
let lastVideoPlayingIdx = -1;
let lastRegularSplitLabel = "";
let lastVideoSplitLabel = "";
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

/** Closes the anchored Audio Clip popover if it is currently open. */
export function closeClipPopover(): void {
  const pop = $("clip-popover");
  popoverOpen = false;
  pop.classList.remove("is-open", "is-below");
  if ("hidePopover" in pop && typeof pop.hidePopover === "function") {
    try {
      if (pop.matches(":popover-open")) {
        pop.hidePopover();
      }
    } catch {
      // Ignore if already closed
    }
  }
  syncBlockSelectionAria();
}

/** Cancels any pending pitch work (called when loading another song or resetting the studio). */
export function resetPitchState(): void {
  clearPitchTimer();
  closeClipPopover();
  pitchRequestSeq++;
  pitchBusy = false;
  pitchError = "";
  lastAppliedProfile = defaultPitchSegments(0);
  lastVideoPlayheadPct = "";
  lastRegularPlayingIdx = -1;
  lastVideoPlayingIdx = -1;
  lastRegularSplitLabel = "";
  lastVideoSplitLabel = "";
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

function pitchAdjustCapability(videoMode: boolean): { canAdjust: boolean; blockedReason: string } {
  if (videoMode) {
    const ok = studio.videoSongMode && !!studio.song?.id && !!studio.song.has_video;
    return { canAdjust: ok, blockedReason: "" };
  }
  const hasKaraoke = studioHasKaraoke() && !studio.karaokeStale;
  const waitingForVocalRemoval = studioPlaysSinger() || (studio.audioMode === "singer_only" && !hasKaraoke);
  const blockedReason = studio.deriveBusy
    ? "הסרת השירה עדיין רצה..."
    : waitingForVocalRemoval
      ? 'לחץ קודם "הסר שירה" במגירת השמע כדי לשנות את טון הקריוקי'
      : "";
  return { canAdjust: hasKaraoke && !studio.deriveBusy, blockedReason };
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

function syncBlockSelectionAria(): void {
  const lane = $("timeline-pitch-lane");
  lane.querySelectorAll<HTMLElement>("[data-daw-pitch-idx]").forEach((el) => {
    const idx = Number(el.dataset.dawPitchIdx);
    const active = popoverOpen && !popoverVideoMode && studio.selectedPitchIndex === idx;
    el.classList.toggle("selected", active);
    el.setAttribute("aria-expanded", String(active));
  });
  const videoBlocks = $("video-pitch-mini-blocks");
  videoBlocks.querySelectorAll<HTMLElement>("[data-pitch-idx]").forEach((el) => {
    const idx = Number(el.dataset.pitchIdx);
    const active = popoverOpen && popoverVideoMode && studio.selectedPitchIndex === idx;
    el.classList.toggle("selected", active);
    el.setAttribute("aria-expanded", String(active));
  });
}

function anchorElementForPopover(): HTMLElement | null {
  const idx = studio.selectedPitchIndex;
  if (popoverVideoMode) {
    return $("video-pitch-mini-blocks").querySelector<HTMLElement>(`[data-pitch-idx="${idx}"]`);
  }
  return $("timeline-pitch-lane").querySelector<HTMLElement>(`[data-daw-pitch-idx="${idx}"]`);
}

/** Positions the open clip popover above (or below if tight) the currently selected clip, clamped inside the viewport. */
export function repositionClipPopover(): void {
  if (!popoverOpen) return;
  const pop = $("clip-popover");
  const anchor = anchorElementForPopover();
  if (!anchor) {
    closeClipPopover();
    return;
  }
  const rect = anchor.getBoundingClientRect();
  if (rect.width <= 0 || rect.height <= 0) {
    closeClipPopover();
    return;
  }

  let anchorCenterX = rect.left + rect.width / 2;
  if (!popoverVideoMode) {
    const vpRect = $("timeline-viewport").getBoundingClientRect();
    const visLeft = Math.max(rect.left, vpRect.left);
    const visRight = Math.min(rect.right, vpRect.right);
    if (visRight <= visLeft + 2) {
      closeClipPopover();
      return;
    }
    anchorCenterX = (visLeft + visRight) / 2;
  }

  const popW = pop.offsetWidth || 320;
  const popH = pop.offsetHeight || 110;
  const margin = 12;
  const gap = 10;

  let top = rect.top - popH - gap;
  let below = false;
  if (top < margin) {
    top = Math.min(window.innerHeight - popH - margin, rect.bottom + gap);
    below = true;
  }
  const left = Math.max(margin, Math.min(window.innerWidth - popW - margin, anchorCenterX - popW / 2));
  const caretX = Math.max(18, Math.min(popW - 18, anchorCenterX - left));

  pop.classList.toggle("is-below", below);
  pop.style.left = `${Math.round(left)}px`;
  pop.style.top = `${Math.round(top)}px`;
  pop.style.setProperty("--caret-x", `${Math.round(caretX)}px`);
}

function renderClipPopover(): void {
  const pop = $("clip-popover");
  if (!popoverOpen) return;
  const segs = ensureSegmentsValid();
  const idx = studio.selectedPitchIndex;
  const seg = segs[idx];
  if (!seg) {
    closeClipPopover();
    return;
  }

  const videoMode = popoverVideoMode;
  const dur = pitchDuration(videoMode);
  const effectiveDur = dur > 0 ? dur : Math.max(1, (segs[segs.length - 1]?.start_time ?? 0) + 10);
  const { start, end } = pitchSegmentBounds(segs, idx, effectiveDur);
  const startStr = formatPitchClock(start);
  const endStr = idx === segs.length - 1 && dur <= 0 ? "סוף" : formatPitchClock(end);
  const deletedKind = videoMode ? null : edgeClipDeletedKind(segs, idx, studio.cut, effectiveDur);
  const tone = deletedKind ? "is-deleted" : pitchToneClass(seg.semitones);
  const titleText = segs.length === 1 ? "כל השיר" : `חלק ${idx + 1}`;
  const { canAdjust, blockedReason } = pitchAdjustCapability(videoMode);
  const pitchDisabled = !canAdjust || pitchBusy;
  const downDisabled = pitchDisabled || seg.semitones <= MIN_PITCH_SEMITONES;
  const upDisabled = pitchDisabled || seg.semitones >= MAX_PITCH_SEMITONES;
  const isEdge = !videoMode && segs.length > 1 && (idx === 0 || idx === segs.length - 1);
  const recCutBlocking = !videoMode && isPendingRecordingCut();
  const focusedVerse = !videoMode && !deletedKind ? focusedTimedVerseRange(dur) : null;
  const canIsolateVerse = !!focusedVerse && !pitchBusy && segs.length < MAX_PITCH_SEGMENTS;

  const bodyHtml = deletedKind
    ? html`
        <div class="clip-pop-deleted-banner">
          <span>חלק זה מסומן להסרה בחיתוך</span>
        </div>
        <div class="clip-pop-body">
          <div class="clip-pop-actions">
            <button type="button" class="clip-pop-btn" data-clip-act="toggle-delete" ${pitchBusy ? "disabled" : ""}>
              ${icon("restart")}<span>שחזר חלק</span>
            </button>
            <button type="button" class="clip-pop-btn is-primary" data-clip-act="apply-cut" ${pitchBusy ? "disabled" : ""}>
              ${icon("check")}<span>החל חיתוך</span>
            </button>
          </div>
        </div>
      `
    : html`
        <div class="clip-pop-body">
          <div class="clip-pop-pitch-group">
            <span class="clip-pop-field-label">טון:</span>
            <div class="pitch-seg pitch-seg-compact" role="group" aria-label="שינוי טון ל${titleText}">
              <button
                type="button"
                class="pitch-seg-btn"
                data-clip-act="down"
                title="הנמך בחצי טון"
                aria-label="הנמך בחצי טון"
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
                data-clip-act="up"
                title="העלה בחצי טון"
                aria-label="העלה בחצי טון"
                ${upDisabled ? "disabled" : ""}
              >${icon("plus")}</button>
            </div>
          </div>

          <div class="clip-pop-actions">
            <button
              type="button"
              class="clip-pop-btn"
              data-clip-act="play"
              title="השמע מתחילת ${titleText}"
              ${pitchBusy ? "disabled" : ""}
            >${icon("play")}<span>נגן</span></button>
            ${
              idx > 0
                ? html`<button
                    type="button"
                    class="clip-pop-btn"
                    data-clip-act="snap-now"
                    title="העבר את תחילת החלק למיקום הנגן הנוכחי"
                    ${pitchBusy ? "disabled" : ""}
                  >${icon("timer")}<span>לכאן</span></button>`
                : NO_HTML
            }
            ${
              segs.length > 1
                ? html`<button
                    type="button"
                    class="clip-pop-btn"
                    data-clip-act="merge"
                    title="מזג חלק זה בחזרה בלי למחוק שמע"
                    ${pitchBusy ? "disabled" : ""}
                  >${icon("link")}<span>מזג</span></button>`
                : NO_HTML
            }
            ${
              isEdge
                ? html`<button
                    type="button"
                    class="clip-pop-btn is-danger"
                    data-clip-act="toggle-delete"
                    title="${recCutBlocking ? "החיתוך לפי ההקלטה פעיל — בטל אותו במגירת השמע" : "סמן חלק קצה זה להסרה בחיתוך השמע"}"
                    ${pitchBusy || recCutBlocking ? "disabled" : ""}
                  >${icon("trash")}<span>הסר</span></button>`
                : NO_HTML
            }
          </div>
        </div>
      `;

  let footerNote: SafeHtml = NO_HTML;
  if (pitchError) {
    footerNote = html`<span class="clip-pop-note is-error">${pitchError}</span>`;
  } else if (!canAdjust && blockedReason && !deletedKind) {
    footerNote = html`<span class="clip-pop-note is-warn">${blockedReason}</span>`;
  } else if (isEdge && recCutBlocking && !deletedKind) {
    footerNote = html`<span class="clip-pop-note is-warn">החיתוך לפי ההקלטה פעיל — בטל אותו במגירת השמע כדי לחתוך ידנית.</span>`;
  }

  const isolateBtn =
    canIsolateVerse && focusedVerse
      ? html`<button
          type="button"
          class="clip-pop-btn"
          data-clip-act="isolate-verse"
          title="פצל אוטומטית סביב בית ${focusedVerse.verseNum} (${formatPitchClock(focusedVerse.start)}–${formatPitchClock(focusedVerse.end)})"
        >${icon("split")}<span>פצל סביב בית ${focusedVerse.verseNum}</span></button>`
      : NO_HTML;

  const hasFooter = footerNote !== NO_HTML || isolateBtn !== NO_HTML;

  setHtml(
    pop,
    html`
      <div class="clip-pop-head">
        <span class="clip-pop-title">
          <span class="pitch-part-dot ${tone}" aria-hidden="true"></span>
          <span>${titleText}</span>
        </span>
        <div class="clip-pop-head-end">
          <span class="pitch-part-range">
            ${
              idx === 0
                ? html`<span>${startStr}</span>`
                : html`<input
                    type="text"
                    class="pitch-time-input"
                    data-pitch-time="${idx}"
                    value="${startStr}"
                    aria-label="זמן התחלה של חלק ${idx + 1}"
                    title="ערוך זמן התחלה (MM:SS) · חצים למעלה/למטה להזזה"
                    ${pitchBusy ? "disabled" : ""}
                  />`
            }
            <span aria-hidden="true">–</span>
            <span>${endStr}</span>
          </span>
          <button type="button" class="clip-pop-close" data-clip-act="close" title="סגור (Esc)" aria-label="סגור">
            ${icon("x")}
          </button>
        </div>
      </div>
      ${bodyHtml}
      ${hasFooter ? html`<div class="clip-pop-footer">${isolateBtn}${footerNote}</div>` : NO_HTML}
    `,
  );

  wirePopoverControls(pop, idx, videoMode);
  repositionClipPopover();
}

function wirePopoverControls(pop: HTMLElement, idx: number, videoMode: boolean): void {
  const media = activeMediaElement(videoMode);

  pop.querySelectorAll<HTMLButtonElement>("[data-clip-act]").forEach((btn) => {
    btn.addEventListener("click", (e) => {
      e.stopPropagation();
      btn.blur();
      const act = btn.dataset.clipAct;
      const cur = ensureSegmentsValid();
      const seg = cur[idx];
      if (act === "close") {
        closeClipPopover();
        return;
      }
      if (!seg) return;

      if (act === "down" || act === "up") {
        updateSegmentSemitones(idx, stepPitchSemitones(seg.semitones, act === "up" ? 1 : -1));
      } else if (act === "play") {
        media.currentTime = seg.start_time;
        void media.play().catch(() => {});
      } else if (act === "snap-now") {
        const now = Number.isFinite(media.currentTime) ? media.currentTime : 0;
        const d = pitchDuration(videoMode);
        const prevStart = cur[idx - 1]?.start_time ?? 0;
        const nextStart = cur[idx + 1]?.start_time ?? d;
        if (now < prevStart + MIN_PITCH_SEGMENT_SECONDS - 0.05 || now > nextStart - MIN_PITCH_SEGMENT_SECONDS + 0.05) {
          showToast(
            `מיקום הנגן (${formatPitchClock(now)}) מחוץ לטווח של חלק ${idx + 1} (${formatPitchClock(prevStart + MIN_PITCH_SEGMENT_SECONDS)}–${formatPitchClock(nextStart - MIN_PITCH_SEGMENT_SECONDS)})`,
            "error",
          );
          return;
        }
        commitBoundaryMove(idx, now, d, false, videoMode);
      } else if (act === "merge") {
        mergePitchSegment(idx, videoMode);
      } else if (act === "toggle-delete") {
        toggleDeleteEdgeClip(idx);
      } else if (act === "apply-cut") {
        closeClipPopover();
        void flushPendingPitch().then(() => applyStagedCut());
      } else if (act === "isolate-verse") {
        isolateFocusedVerse();
      }
    });
  });

  const timeInput = pop.querySelector<HTMLInputElement>("[data-pitch-time]");
  if (timeInput) {
    const commitInput = () => {
      const parsed = parsePitchTimeInput(timeInput.value);
      const cur = ensureSegmentsValid();
      const seg = cur[idx];
      if (!seg) return;
      if (parsed === null) {
        timeInput.value = formatPitchClock(seg.start_time);
        return;
      }
      commitBoundaryMove(idx, parsed, pitchDuration(videoMode), false, videoMode);
    };
    timeInput.addEventListener("click", (e) => e.stopPropagation());
    timeInput.addEventListener("keydown", (e) => {
      if (e.key === "Enter") {
        e.preventDefault();
        commitInput();
        timeInput.blur();
      } else if (e.key === "Escape") {
        e.preventDefault();
        e.stopPropagation();
        const seg = ensureSegmentsValid()[idx];
        if (seg) timeInput.value = formatPitchClock(seg.start_time);
        timeInput.blur();
      } else if (e.key === "ArrowUp" || e.key === "ArrowDown") {
        e.preventDefault();
        const step = e.shiftKey ? 2.0 : 0.5;
        const delta = e.key === "ArrowUp" ? step : -step;
        const seg = ensureSegmentsValid()[idx];
        if (!seg) return;
        commitBoundaryMove(idx, seg.start_time + delta, pitchDuration(videoMode), false, videoMode);
        pop.querySelector<HTMLInputElement>(`[data-pitch-time="${idx}"]`)?.focus();
      }
    });
    timeInput.addEventListener("blur", commitInput);
  }
}

function openClipPopover(index: number, videoMode: boolean): void {
  const segs = ensureSegmentsValid();
  if (index < 0 || index >= segs.length) return;
  studio.selectedPitchIndex = index;
  popoverOpen = true;
  popoverVideoMode = videoMode;

  const pop = $("clip-popover");
  if ("showPopover" in pop && typeof pop.showPopover === "function") {
    try {
      if (!pop.matches(":popover-open")) {
        pop.showPopover();
      }
    } catch {
      pop.classList.add("is-open");
    }
  } else {
    pop.classList.add("is-open");
  }
  pop.classList.add("is-open");
  syncBlockSelectionAria();
  renderClipPopover();
}

function renderVideoMiniTrack(blocksEl: HTMLElement, playheadEl: HTMLElement, canAdjust: boolean, duration: number): void {
  const segs = ensureSegmentsValid();
  const dur = duration > 0 ? duration : Math.max(1, (segs[segs.length - 1]?.start_time ?? 0) + 10);
  const vid = $("studio-video-preview");
  const curTime = Number.isFinite(vid.currentTime) ? vid.currentTime : 0;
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
    const isSelected = popoverOpen && popoverVideoMode && studio.selectedPitchIndex === i;
    const isPlaying = segs.length > 1 && playingIdx === i;
    const shortVal = formatPitchShort(seg.semitones);
    const labelHtml =
      segs.length === 1
        ? html`${icon("music")}<span>טון: </span><span dir="ltr">${shortVal}</span>${seg.semitones === 0 ? html`<span class="daw-pitch-block-hint">· לחץ לעריכה</span>` : NO_HTML}`
        : html`${icon("music")}<span dir="ltr">${shortVal}</span>`;
    const title =
      segs.length === 1
        ? `טון כל הסרטון: ${formatPitchLabel(seg.semitones)} · לחץ לשינוי טון`
        : `חלק ${i + 1} (${formatPitchClock(start)}–${formatPitchClock(end)}): ${formatPitchLabel(seg.semitones)} · לחץ לעריכה`;

    partsHtml.push(html`
      <button
        type="button"
        class="pitch-mini-block ${tone}${isSelected ? " selected" : ""}${isPlaying ? " is-playing" : ""}"
        data-pitch-idx="${i}"
        style="left:${leftPct.toFixed(3)}%;width:${widthPct.toFixed(3)}%"
        title="${title}"
        aria-label="${title}"
        aria-expanded="${String(isSelected)}"
      >${labelHtml}</button>
    `);
  }

  const track = blocksEl.parentElement!;
  track.querySelectorAll(".pitch-mini-divider").forEach((el) => el.remove());
  setHtml(blocksEl, html`${partsHtml}`);

  blocksEl.querySelectorAll<HTMLButtonElement>(".pitch-mini-block").forEach((btn) => {
    const idx = Number(btn.dataset.pitchIdx);
    btn.addEventListener("click", (e) => {
      e.stopPropagation();
      btn.blur();
      if (popoverOpen && popoverVideoMode && studio.selectedPitchIndex === idx) {
        closeClipPopover();
      } else {
        openClipPopover(idx, true);
      }
    });
    btn.addEventListener("dblclick", (e) => {
      e.stopPropagation();
      const seg = ensureSegmentsValid()[idx];
      if (!seg) return;
      vid.currentTime = seg.start_time;
      void vid.play().catch(() => {});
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
      wireBoundaryHandle(div, i, track, true, false);
      track.appendChild(div);
    }
  }

  const playPct = `${timeToPercent(curTime, dur).toFixed(2)}%`;
  playheadEl.style.left = playPct;
  lastVideoPlayheadPct = playPct;
  lastVideoPlayingIdx = playingIdx;
}

/** Renders the unified Audio Clips lane on the DAW timeline synced 1:1 with the Ruler, Verses, Waveform, and Playhead. */
export function renderDawPitchLane(): void {
  const lane = $("timeline-pitch-lane");
  const visible = !studio.videoSongMode && studioHasPlayableAudio();
  lane.hidden = !visible;
  if (!visible) {
    if (popoverOpen && !popoverVideoMode) closeClipPopover();
    return;
  }

  const segs = ensureSegmentsValid();
  const dur = pitchDuration(false);
  const effectiveDur = dur > 0 ? dur : Math.max(1, (segs[segs.length - 1]?.start_time ?? 0) + 10);
  const audio = $("studio-audio");
  const curTime = Number.isFinite(audio.currentTime) ? audio.currentTime : 0;
  const playingIdx = activePitchSegmentIndex(segs, curTime);

  const blocksHtml = segs.map((seg, i) => {
    const { start, end } = pitchSegmentBounds(segs, i, effectiveDur);
    const leftPct = timeToPercent(start, effectiveDur);
    const rightPct = i === segs.length - 1 ? 100 : timeToPercent(end, effectiveDur);
    const widthPct = Math.max(0.8, rightPct - leftPct);
    const deletedKind = edgeClipDeletedKind(segs, i, studio.cut, effectiveDur);
    const tone = deletedKind ? "is-deleted" : pitchToneClass(seg.semitones);
    const isSelected = popoverOpen && !popoverVideoMode && studio.selectedPitchIndex === i;
    const isPlaying = !deletedKind && segs.length > 1 && playingIdx === i;

    let labelHtml: SafeHtml;
    let title: string;
    if (deletedKind) {
      labelHtml = html`<span class="daw-pitch-block-label" dir="rtl">${icon("scissors")}<span>יוסר</span></span>`;
      title = `חלק ${i + 1} (${formatPitchClock(start)}–${formatPitchClock(end)}) מסומן להסרה · לחץ לשחזור או להחלת החיתוך`;
    } else if (segs.length === 1) {
      const shortVal = formatPitchShort(seg.semitones);
      labelHtml = html`<span class="daw-pitch-block-label" dir="rtl">${icon("music")}<span>טון: </span><span dir="ltr">${shortVal}</span>${seg.semitones === 0 ? html`<span class="daw-pitch-block-hint">· לחץ לעריכה</span>` : NO_HTML}</span>`;
      title = `טון כל השיר: ${formatPitchLabel(seg.semitones)} · לחץ לשינוי טון או פיצול`;
    } else {
      labelHtml = html`<span class="daw-pitch-block-label" dir="rtl">${icon("music")}<span dir="ltr">${formatPitchShort(seg.semitones)}</span></span>`;
      title = `חלק ${i + 1} (${formatPitchClock(start)}–${formatPitchClock(end)}): ${formatPitchLabel(seg.semitones)} · לחץ לעריכה · לחיצה כפולה להשמעה`;
    }

    return html`
      <button
        type="button"
        class="daw-pitch-block ${tone}${isSelected ? " selected" : ""}${isPlaying ? " is-playing" : ""}"
        data-daw-pitch-idx="${i}"
        style="left:${leftPct.toFixed(3)}%;width:${widthPct.toFixed(3)}%"
        title="${title}"
        aria-label="${title}"
        aria-expanded="${String(isSelected)}"
      >${labelHtml}</button>
    `;
  });

  setHtml(lane, html`${blocksHtml}`);

  lane.querySelectorAll<HTMLButtonElement>("[data-daw-pitch-idx]").forEach((btn) => {
    const idx = Number(btn.dataset.dawPitchIdx);
    btn.addEventListener("click", (e) => {
      e.stopPropagation();
      btn.blur();
      if (popoverOpen && !popoverVideoMode && studio.selectedPitchIndex === idx) {
        closeClipPopover();
      } else {
        openClipPopover(idx, false);
      }
    });
    btn.addEventListener("dblclick", (e) => {
      e.stopPropagation();
      const seg = ensureSegmentsValid()[idx];
      if (!seg) return;
      if (edgeClipDeletedKind(ensureSegmentsValid(), idx, studio.cut, effectiveDur)) return;
      audio.currentTime = seg.start_time;
      void audio.play().catch(() => {});
    });
  });

  if (!pitchBusy && dur > 0) {
    const firstDeleted = edgeClipDeletedKind(segs, 0, studio.cut, effectiveDur) === "start";
    const lastDeleted = edgeClipDeletedKind(segs, segs.length - 1, studio.cut, effectiveDur) === "end";
    for (let i = 1; i < segs.length; i++) {
      const seg = segs[i]!;
      const leftPct = timeToPercent(seg.start_time, effectiveDur);
      const minT = segs[i - 1]!.start_time + MIN_PITCH_SEGMENT_SECONDS;
      const maxT = (segs[i + 1]?.start_time ?? effectiveDur) - MIN_PITCH_SEGMENT_SECONDS;
      const isCutEdge = (i === 1 && firstDeleted) || (i === segs.length - 1 && lastDeleted);
      const div = document.createElement("button");
      div.type = "button";
      div.className = `daw-pitch-divider${isCutEdge ? " is-cut-edge" : ""}`;
      div.dataset.pitchDivider = String(i);
      div.style.left = `${leftPct.toFixed(3)}%`;
      div.setAttribute("role", "slider");
      div.setAttribute("aria-label", `גבול בין חלק ${i} לחלק ${i + 1}`);
      div.setAttribute("aria-valuemin", String(Math.round(minT * 10) / 10));
      div.setAttribute("aria-valuemax", String(Math.round(Math.max(minT, maxT) * 10) / 10));
      div.setAttribute("aria-valuenow", String(seg.start_time));
      div.setAttribute("aria-valuetext", formatPitchClock(seg.start_time));
      div.title = isCutEdge
        ? `גרור לדיוק נקודת החיתוך (${formatPitchClock(seg.start_time)}) · Shift לביטול הצמדה לבתים`
        : `גרור להזזת נקודת הפיצול (${formatPitchClock(seg.start_time)}) · Shift לביטול הצמדה לבתים`;
      wireBoundaryHandle(div, i, $("timeline-track-content"), false, true);
      lane.appendChild(div);
    }
  }

  lastRegularPlayingIdx = playingIdx;
  if (popoverOpen && !popoverVideoMode) {
    renderClipPopover();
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
    commitBoundaryMove(index, cur.start_time + delta, pitchDuration(videoMode), false, videoMode);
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
    const preDragCut = { from: studio.cut.from, to: studio.cut.to };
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
        studio.cut = preDragCut;
        if (!videoMode) updateCutUi();
        updatePitchUi();
        return;
      }

      if (moved) {
        const prevT = preDragSegments[index]?.start_time;
        const nextT = studio.pitchSegments[index]?.start_time;
        const cutChanged = studio.cut.from !== preDragCut.from || studio.cut.to !== preDragCut.to;
        if (prevT !== nextT || cutChanged) {
          studio.selectedPitchIndex = index;
          recordStudioChange("pitch-boundary");
          if (!videoMode) updateCutUi();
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
      const currentCut = videoMode ? NO_CUT : studio.cut;
      const res = movePitchBoundaryWithCut(studio.pitchSegments, index, rawTime, currentCut, dur, targets);
      studio.pitchSegments = res.segments;
      if (!videoMode && (res.cut.from !== studio.cut.from || res.cut.to !== studio.cut.to)) {
        studio.cut = res.cut;
        updateCutUi();
      }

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

      // Live-update the matching input value in the open popover if visible
      if (popoverOpen) {
        const timeInput = $("clip-popover").querySelector<HTMLInputElement>(`[data-pitch-time="${index}"]`);
        if (timeInput) timeInput.value = formatPitchClock(res.time);
        repositionClipPopover();
      }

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
  const cut = videoMode ? NO_CUT : studio.cut;
  const canSplitNow = canSplitClipAt(segs, curTime, cut, dur);
  const label = canSplitNow ? `פצל ב-${formatPitchClock(curTime)}` : segs.length > 1 ? "פצל חלק" : "פצל כאן";
  if (videoMode) {
    if (label !== lastVideoSplitLabel) {
      lastVideoSplitLabel = label;
      $("video-pitch-split-label").textContent = label;
    }
  } else {
    if (label !== lastRegularSplitLabel) {
      lastRegularSplitLabel = label;
      $("clip-split-label").textContent = label;
    }
  }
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
    }
  } else if (playingIdx !== lastRegularPlayingIdx) {
    lastRegularPlayingIdx = playingIdx;
    $("timeline-pitch-lane")
      .querySelectorAll<HTMLElement>("[data-daw-pitch-idx]")
      .forEach((el) => {
        const idx = Number(el.dataset.dawPitchIdx);
        const deleted = el.classList.contains("is-deleted");
        el.classList.toggle("is-playing", !deleted && idx === playingIdx);
      });
  }
}

function renderTransportControls(): void {
  const visible = !studio.videoSongMode && studioHasPlayableAudio();
  const splitBtn = $("btn-clip-split");
  const resetBtn = $("btn-pitch-reset");
  const busyEl = $("pitch-busy");

  splitBtn.hidden = !visible;
  if (!visible) {
    resetBtn.hidden = true;
    busyEl.hidden = true;
    return;
  }

  const segs = ensureSegmentsValid();
  const dur = pitchDuration(false);
  const audio = $("studio-audio");
  const curTime = Number.isFinite(audio.currentTime) ? audio.currentTime : 0;
  const canSplitAny = !pitchBusy && dur >= MIN_PITCH_SEGMENT_SECONDS * 2 && segs.length < MAX_PITCH_SEGMENTS;
  splitBtn.disabled = !canSplitAny;
  lastRegularSplitLabel = "";
  updateSplitButtonLabel(false, curTime, dur);

  busyEl.hidden = !pitchBusy;
  const canReset = hasPitchShift(segs) || segs.length > 1;
  resetBtn.hidden = !canReset || pitchBusy;
  resetBtn.disabled = pitchBusy;
}

function renderVideoPitchBox(): void {
  const visible = studio.videoSongMode && !!studio.song?.has_video;
  const box = $("video-pitch-box");
  box.hidden = !visible;
  const statusEl = $("video-pitch-status");
  if (!visible) {
    $("video-pitch-busy").hidden = true;
    statusEl.hidden = true;
    statusEl.textContent = "";
    if (popoverOpen && popoverVideoMode) closeClipPopover();
    return;
  }

  const segs = ensureSegmentsValid();
  const dur = pitchDuration(true);
  const vid = $("studio-video-preview");
  const curTime = Number.isFinite(vid.currentTime) ? vid.currentTime : 0;
  const { canAdjust } = pitchAdjustCapability(true);
  const disabled = !canAdjust || pitchBusy;

  renderVideoMiniTrack($("video-pitch-mini-blocks"), $("video-pitch-mini-playhead"), canAdjust, dur);

  const canSplitAny = !disabled && dur >= MIN_PITCH_SEGMENT_SECONDS * 2 && segs.length < MAX_PITCH_SEGMENTS;
  $("btn-video-pitch-split").disabled = !canSplitAny;
  lastVideoSplitLabel = "";
  updateSplitButtonLabel(true, curTime, dur);

  $("video-pitch-busy").hidden = !pitchBusy;
  const resetBtn = $("btn-video-pitch-reset");
  const canReset = hasPitchShift(segs) || segs.length > 1;
  resetBtn.hidden = !canReset || pitchBusy;
  resetBtn.disabled = disabled;

  $("video-pitch-help").textContent =
    segs.length > 1 ? `${segs.length} חלקים · לחץ על חלק לשינוי טון או גרור את הגבולות` : "לחץ על הפס לשינוי טון (±6), או פצל לחלקים במיקום הנגן";

  if (pitchError) {
    statusEl.textContent = pitchError;
    statusEl.className = "audio-tools-note derive-status error";
    statusEl.hidden = false;
  } else {
    statusEl.textContent = "";
    statusEl.className = "audio-tools-note derive-status";
    statusEl.hidden = true;
  }

  if (popoverOpen && popoverVideoMode) {
    renderClipPopover();
  }
}

export function updatePitchUi(): void {
  renderTransportControls();
  renderDawPitchLane();
  renderVideoPitchBox();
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
  const cut = videoMode ? NO_CUT : studio.cut;
  const result = splitClipSegments(segs, curTime, cut, dur, studio.selectedPitchIndex);
  if ("error" in result) {
    showToast(result.error, "error");
    return;
  }
  studio.pitchSegments = result.segments;
  studio.selectedPitchIndex = result.newIndex;
  recordStudioChange();
  updatePitchUi();
  openClipPopover(result.newIndex, videoMode);
  if (result.usedFallback) {
    showToast(`נוסף פיצול ב-${formatPitchClock(result.splitTime)} — שנה טון, הסר קצה או גרור את הגבול`, "info");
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
  openClipPopover(result.rangeIndex, false);
  showToast(`נוצר חלק נפרד לבית ${focused.verseNum} (${formatPitchClock(focused.start)}–${formatPitchClock(focused.end)})`, "info");
}

function commitBoundaryMove(index: number, targetTime: number, duration: number, allowSnap: boolean, videoMode: boolean): void {
  const segs = ensureSegmentsValid();
  if (index <= 0 || index >= segs.length) return;
  const targets = allowSnap && !videoMode ? verseSnapTargets(duration) : [];
  const currentCut = videoMode ? NO_CUT : studio.cut;
  const res = movePitchBoundaryWithCut(segs, index, targetTime, currentCut, duration, targets);
  const cutChanged = !videoMode && (res.cut.from !== studio.cut.from || res.cut.to !== studio.cut.to);
  if (Math.abs(res.time - segs[index]!.start_time) < 0.005 && !cutChanged) {
    updatePitchUi();
    return;
  }
  studio.pitchSegments = normalizePitchSegments(res.segments, 0, false);
  if (cutChanged) {
    studio.cut = res.cut;
    updateCutUi();
  }
  studio.selectedPitchIndex = index;
  recordStudioChange("pitch-boundary");
  maybeSchedulePitchApply();
}

function mergePitchSegment(index: number, videoMode: boolean): void {
  const segs = ensureSegmentsValid();
  const dur = pitchDuration(videoMode);
  const currentCut = videoMode ? NO_CUT : studio.cut;
  const res = removePitchSegmentWithCut(segs, index, currentCut, dur);
  studio.pitchSegments = res.segments;
  if (!videoMode && (res.cut.from !== studio.cut.from || res.cut.to !== studio.cut.to)) {
    studio.cut = res.cut;
    updateCutUi();
  }
  studio.selectedPitchIndex = res.selectedIndex;
  recordStudioChange();
  maybeSchedulePitchApply();
  if (popoverOpen) {
    openClipPopover(res.selectedIndex, videoMode);
  }
}

function toggleDeleteEdgeClip(index: number): void {
  if (studio.videoSongMode) return;
  if (isPendingRecordingCut()) {
    showToast("החיתוך לפי ההקלטה פעיל. בטל אותו במגירת השמע כדי לחתוך ידנית.", "error");
    return;
  }
  const segs = ensureSegmentsValid();
  const dur = pitchDuration(false);
  const res = toggleEdgeClipDeleted(segs, index, studio.cut, dur);
  if ("error" in res) {
    showToast(res.error, "error");
    return;
  }
  studio.cut = res.cut;
  updateCutUi();
  recordStudioChange();
  updatePitchUi();
}

function resetAllPitch(videoMode: boolean): void {
  const segs = ensureSegmentsValid();
  const hadCut = !videoMode && (studio.cut.from > 0 || studio.cut.to !== null);
  if (segs.length === 1 && segs[0]!.semitones === 0 && !hadCut) return;
  studio.pitchSegments = defaultPitchSegments(0);
  studio.selectedPitchIndex = 0;
  if (hadCut) {
    studio.cut = { ...NO_CUT };
    updateCutUi();
  }
  closeClipPopover();
  recordStudioChange();
  maybeSchedulePitchApply();
}

export function setupAudioPitch(): void {
  $("btn-clip-split").addEventListener("click", () => {
    $("btn-clip-split").blur();
    splitAtCurrentPlayhead(false);
  });
  $("btn-pitch-reset").addEventListener("click", () => {
    $("btn-pitch-reset").blur();
    resetAllPitch(false);
  });
  $("btn-video-pitch-split").addEventListener("click", () => {
    $("btn-video-pitch-split").blur();
    splitAtCurrentPlayhead(true);
  });
  $("btn-video-pitch-reset").addEventListener("click", () => {
    $("btn-video-pitch-reset").blur();
    resetAllPitch(true);
  });

  // Refresh clips lane & popover whenever staged cut is cleared or recording-trim toggled from studio-cut.ts
  setCutChangedListener(() => {
    updatePitchUi();
  });

  // Dismiss clip popover on outside pointerdown or Escape key
  document.addEventListener("pointerdown", (e) => {
    if (!popoverOpen) return;
    const target = e.target as Element | null;
    if (
      target?.closest("#clip-popover") ||
      target?.closest("[data-daw-pitch-idx]") ||
      target?.closest("[data-pitch-idx]") ||
      target?.closest("#btn-clip-split") ||
      target?.closest("#btn-video-pitch-split")
    ) {
      return;
    }
    closeClipPopover();
  });

  window.addEventListener("keydown", (e) => {
    if (!popoverOpen || e.key !== "Escape" || e.defaultPrevented) return;
    e.preventDefault();
    closeClipPopover();
  });

  $("timeline-viewport").addEventListener("scroll", () => repositionClipPopover(), { passive: true });
  window.addEventListener("resize", () => repositionClipPopover(), { passive: true });

  // Keep video mode clip bar & split button synced with <video id="studio-video-preview">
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

  // Also refresh regular clips UI when audio metadata finishes loading so duration-dependent controls enable
  $("studio-audio").addEventListener("loadedmetadata", () => {
    if (!studio.videoSongMode) updatePitchUi();
  });

  updatePitchUi();
}
