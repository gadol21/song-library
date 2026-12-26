// Pure logic for the DAW Timing Studio: timeline scaling, ruler ticks, verse block geometry, drag clamping,
// audio peak downsampling, and right-rail drawer state. Separated from DOM code so it is unit-tested directly.

import { formatClock, round2 } from "./format.ts";
import type { Verse } from "./types.ts";
import { isVerseTimed } from "./verses.ts";
import { timedNeighbours, verseHasWords, verseWords } from "./words.ts";

/** Fallback timeline duration when no audio is loaded and no verses are timed */
export const DEFAULT_TIMELINE_DURATION = 180;
/** Minimum visual duration (seconds) of a verse block when its end is unknown */
const FALLBACK_VERSE_SPAN = 10;
/** Minimum gap (seconds) kept between adjacent verse blocks while dragging */
export const MIN_VERSE_GAP = 0.1;
/** Minimum duration (seconds) of a verse block when resizing its end edge */
export const MIN_VERSE_SPAN = 0.3;

export type StudioDrawerId = "audio" | "lyrics" | "theme" | "hidot";

export interface TimelineTick {
  time: number;
  leftPct: number;
  label: string;
}

export interface TimelineVerseBlock {
  verseIndex: number;
  verseId: number;
  start: number;
  end: number;
  leftPct: number;
  widthPct: number;
  timeLabel: string;
  previewText: string;
  hasWords: boolean;
  /** Cycling accent index 0..3 for visual distinction between neighboring verses */
  colorSlot: number;
}

/**
 * Total duration (seconds) covered by the timeline: prefers the loaded audio's length, expanding if any timed verse
 * runs past it, and falling back to saved duration or a sensible default so the ruler is always readable.
 */
export function effectiveTimelineDuration(audioDuration: number, verses: readonly Verse[], savedDuration?: number | null): number {
  let maxVerseEnd = 0;
  for (const v of verses) {
    if (isVerseTimed(v)) {
      const end = typeof v.end_time === "number" && v.end_time > v.start_time! ? v.end_time : v.start_time! + FALLBACK_VERSE_SPAN;
      if (end > maxVerseEnd) maxVerseEnd = end;
    }
  }
  const base =
    Number.isFinite(audioDuration) && audioDuration > 0
      ? audioDuration
      : typeof savedDuration === "number" && Number.isFinite(savedDuration) && savedDuration > 0
        ? savedDuration
        : 0;
  if (base > 0) {
    return Math.max(base, maxVerseEnd > base ? maxVerseEnd + 2 : base);
  }
  if (maxVerseEnd > 0) {
    return Math.max(30, Math.ceil((maxVerseEnd + 5) / 10) * 10);
  }
  return DEFAULT_TIMELINE_DURATION;
}

/** Converts a timestamp in seconds to a percentage [0, 100] along the timeline */
export function timeToPercent(time: number, duration: number): number {
  if (!(duration > 0) || !Number.isFinite(time)) return 0;
  return Math.max(0, Math.min(100, (time / duration) * 100));
}

/** Converts a pointer's horizontal position on an LTR timeline track into clamped seconds */
export function pixelToTime(clientX: number, trackLeft: number, trackWidth: number, duration: number): number {
  if (!(trackWidth > 0) || !(duration > 0)) return 0;
  const ratio = Math.max(0, Math.min(1, (clientX - trackLeft) / trackWidth));
  return round2(ratio * duration);
}

const NICE_TICK_STEPS = [1, 2, 5, 10, 15, 30, 60, 120, 300] as const;

/**
 * Computes evenly spaced ruler ticks whose labels stay at least ~75 px apart for the given pixel track width.
 */
export function computeRulerTicks(duration: number, trackWidthPx: number): TimelineTick[] {
  if (!(duration > 0) || !(trackWidthPx > 0)) return [];
  const minPxPerTick = 78;
  const maxTicks = Math.max(2, Math.floor(trackWidthPx / minPxPerTick));
  const rawStep = duration / maxTicks;
  const step = NICE_TICK_STEPS.find((s) => s >= rawStep) ?? Math.ceil(rawStep / 60) * 60;

  const ticks: TimelineTick[] = [];
  for (let t = 0; t <= duration + 1e-6; t += step) {
    const clamped = Math.min(t, duration);
    ticks.push({
      time: round2(clamped),
      leftPct: timeToPercent(clamped, duration),
      label: formatClock(clamped),
    });
  }
  // Always ensure the end time is shown when there is enough visual room after the last major tick
  const last = ticks[ticks.length - 1];
  const trailingPx = last && duration > 0 ? ((duration - last.time) / duration) * trackWidthPx : 0;
  if (last && duration - last.time >= step * 0.45 && trailingPx >= 56) {
    ticks.push({
      time: round2(duration),
      leftPct: 100,
      label: formatClock(duration),
    });
  }
  return ticks;
}

/** First line of a verse, trimmed for compact display inside a timeline block */
function compactVerseSnippet(text: string): string {
  const firstLine = text.split("\n").find((l) => l.trim().length > 0) ?? "";
  return firstLine.trim();
}

/**
 * Computes positioned horizontal blocks for every timed verse on the timeline.
 * Blocks never visually overlap the next timed verse and always have a readable start/end span.
 */
export function computeVerseBlocks(verses: readonly Verse[], duration: number): TimelineVerseBlock[] {
  if (!(duration > 0)) return [];
  const timedIndices: number[] = [];
  verses.forEach((v, i) => {
    if (isVerseTimed(v)) timedIndices.push(i);
  });

  return timedIndices.map((verseIndex, pos) => {
    const verse = verses[verseIndex]!;
    const start = Math.max(0, Math.min(duration, verse.start_time!));
    const nextTimedIndex = timedIndices[pos + 1];
    const nextStart = nextTimedIndex !== undefined ? Math.max(start, verses[nextTimedIndex]!.start_time!) : duration;
    const maxEnd = nextTimedIndex !== undefined ? Math.max(start + 0.1, nextStart - 0.05) : duration;

    let end: number;
    if (typeof verse.end_time === "number" && verse.end_time > start) {
      end = Math.min(verse.end_time, maxEnd);
    } else if (nextTimedIndex !== undefined) {
      end = maxEnd;
    } else {
      end = Math.min(duration, start + FALLBACK_VERSE_SPAN);
    }
    end = Math.max(start + 0.1, Math.min(duration, end));

    const leftPct = timeToPercent(start, duration);
    const rightPct = timeToPercent(end, duration);
    return {
      verseIndex,
      verseId: verse.id,
      start: round2(start),
      end: round2(end),
      leftPct,
      widthPct: Math.max(0.6, rightPct - leftPct),
      timeLabel: formatShortTime(start),
      previewText: compactVerseSnippet(verse.text),
      hasWords: verseHasWords(verse),
      colorSlot: verseIndex % 4,
    };
  });
}

/**
 * Clamps a dragged verse's start time so it remains in chronological order with its timed neighbours and inside
 * `[0, duration]`. When dragging the whole block (`preserveSpan = true`), leaves room for the block's duration
 * where possible while still letting the user nudge right up to a neighbour.
 */
export function clampDraggedVerseStart(verses: Verse[], verseIndex: number, desiredStart: number, duration: number, preserveSpan = true): number {
  const verse = verses[verseIndex];
  if (!verse || !isVerseTimed(verse)) return Math.max(0, round2(desiredStart));
  const { before, after } = timedNeighbours(verses, verseIndex);
  const lo = before ? round2(before.start_time! + MIN_VERSE_GAP) : 0;

  let span = MIN_VERSE_SPAN;
  if (preserveSpan) {
    if (verseHasWords(verse)) {
      const words = verseWords(verse);
      const lastWordStart = words[words.length - 1]!.word.start_time;
      span = Math.max(MIN_VERSE_SPAN, lastWordStart - verse.start_time! + 0.1);
    } else if (typeof verse.end_time === "number" && verse.end_time > verse.start_time!) {
      span = Math.max(MIN_VERSE_SPAN, verse.end_time - verse.start_time!);
    }
  }

  const maxLimit = after ? after.start_time! - MIN_VERSE_GAP : duration;
  const hi = Math.max(lo, round2(maxLimit - (preserveSpan ? Math.min(span, Math.max(0, maxLimit - lo)) : MIN_VERSE_GAP)));
  return round2(Math.max(lo, Math.min(hi, desiredStart)));
}

/** Compact M:SS.t timestamp for word chips, rounding tenths cleanly without whole-second/fraction mismatch */
export function formatShortTime(seconds: number): string {
  const safe = Number.isFinite(seconds) && seconds > 0 ? seconds : 0;
  const totalTenths = Math.round(safe * 10);
  const whole = Math.floor(totalTenths / 10);
  const frac = totalTenths % 10;
  const mins = Math.floor(whole / 60);
  const secs = whole % 60;
  return `${mins}:${String(secs).padStart(2, "0")}.${frac}`;
}

/**
 * Clamps a verse's end time while dragging its trailing edge handle: never before its last word + 0.1 s (or
 * start + MIN_VERSE_SPAN for plain verses), and never overlapping the next timed verse or song duration.
 */
export function clampDraggedVerseEnd(verses: Verse[], verseIndex: number, desiredEnd: number, duration: number): number {
  const verse = verses[verseIndex];
  if (!verse || !isVerseTimed(verse)) return Math.max(0, round2(desiredEnd));
  const { after } = timedNeighbours(verses, verseIndex);

  let minEnd = round2(verse.start_time! + MIN_VERSE_SPAN);
  if (verseHasWords(verse)) {
    const words = verseWords(verse);
    const lastWordStart = words[words.length - 1]!.word.start_time;
    minEnd = Math.max(minEnd, round2(lastWordStart + 0.1));
  }
  const maxEnd = after ? Math.max(minEnd, round2(after.start_time! - MIN_VERSE_GAP)) : Math.max(minEnd, duration);
  return round2(Math.max(minEnd, Math.min(maxEnd, desiredEnd)));
}

/**
 * Downsamples a decoded PCM channel array into `barCount` normalized peak values in [0.06, 1] for crisp waveform
 * rendering. Uses RMS + peak blend so quiet passages stay visible while transients pop clearly.
 */
export function downsamplePeaks(channelData: ArrayLike<number>, barCount: number): number[] {
  const count = Math.max(1, Math.floor(barCount));
  const len = channelData.length;
  if (len === 0) return new Array<number>(count).fill(0.08);

  const raw = new Array<number>(count);
  let globalMax = 0;
  const step = len / count;

  for (let i = 0; i < count; i++) {
    const start = Math.floor(i * step);
    const end = Math.max(start + 1, Math.min(len, Math.floor((i + 1) * step)));
    // Stride through very large buckets so decoding a 5-minute song stays instantaneous
    const stride = Math.max(1, Math.floor((end - start) / 128));
    let peak = 0;
    let sumSq = 0;
    let samples = 0;
    for (let j = start; j < end; j += stride) {
      const v = Math.abs(channelData[j]!);
      if (v > peak) peak = v;
      sumSq += v * v;
      samples++;
    }
    const rms = samples > 0 ? Math.sqrt(sumSq / samples) : 0;
    const val = peak * 0.65 + rms * 0.35;
    raw[i] = val;
    if (val > globalMax) globalMax = val;
  }

  if (globalMax <= 1e-6) return new Array<number>(count).fill(0.08);
  return raw.map((v) => Math.max(0.06, Math.min(1, v / globalMax)));
}

/**
 * Samples the visual bar amplitude for bar `barIndex` out of `totalBars` from a higher-resolution peak array,
 * taking the max across the bar's source bucket so zoomed-out waveforms never drop sharp transients.
 */
export function samplePeakRange(peaks: readonly number[], barIndex: number, totalBars: number): number {
  const len = peaks.length;
  if (len === 0 || !(totalBars > 0)) return 0.1;
  const clampedIdx = Math.max(0, Math.min(totalBars - 1, barIndex));
  const from = Math.floor((clampedIdx / totalBars) * len);
  const to = Math.max(from + 1, Math.min(len, Math.ceil(((clampedIdx + 1) / totalBars) * len)));
  let maxVal = 0;
  for (let k = from; k < to; k++) {
    const v = peaks[k]!;
    if (v > maxVal) maxVal = v;
  }
  return maxVal || 0.1;
}

/** Subtle deterministic placeholder peaks when no audio has been loaded/decoded yet */
export function placeholderPeaks(barCount: number): number[] {
  const count = Math.max(1, Math.floor(barCount));
  const peaks = new Array<number>(count);
  for (let i = 0; i < count; i++) {
    const t = i / count;
    const envelope = Math.min(1, t * 8, (1 - t) * 8);
    const wave = 0.25 + 0.3 * Math.abs(Math.sin(i * 0.29 + 0.5)) + 0.2 * Math.abs(Math.cos(i * 0.71));
    peaks[i] = Math.max(0.08, Math.min(0.75, wave * envelope));
  }
  return peaks;
}

export interface InitialDrawerFacts {
  videoSongMode: boolean;
  convertingVideoSong: boolean;
  hasPlayableAudio: boolean;
  hasSinger: boolean;
  hasLyrics: boolean;
}

/**
 * Picks which slide-over drawer should open automatically when entering the Studio:
 * - Imported karaoke video: closed (video preview is hero; user can open trivia)
 * - Converting a video: audio drawer (needs singer version)
 * - Brand new or missing audio: audio drawer
 * - Has audio but no lyrics yet: lyrics drawer
 * - Ready or already timed song: closed (full-bleed Hero Stage + DAW Timeline!)
 */
export function recommendedInitialDrawer(facts: InitialDrawerFacts): StudioDrawerId | null {
  if (facts.videoSongMode) return null;
  if (facts.convertingVideoSong) return "audio";
  if (!facts.hasPlayableAudio && !facts.hasSinger) return "audio";
  if (!facts.hasLyrics) return "lyrics";
  return null;
}

export type RailDotKind = "none" | "ok" | "warn" | "accent";

export interface RailStatusFacts {
  hasKaraoke: boolean;
  hasSinger: boolean;
  audioMode: "singer_only" | "two_versions";
  karaokeStale: boolean;
  recordingStale: boolean;
  verseCount: number;
  theme: string;
  hidotCount: number;
}

export interface RailStatus {
  audioDot: RailDotKind;
  lyricsDot: RailDotKind;
  themeDot: RailDotKind;
  hidotBadge: string;
}

/** Computes status dots and count badges for the 4 right-edge rail icons */
export function computeRailStatus(facts: RailStatusFacts): RailStatus {
  let audioDot: RailDotKind = "none";
  if (facts.karaokeStale || facts.recordingStale) {
    audioDot = "warn";
  } else if (facts.audioMode === "singer_only") {
    audioDot = facts.hasSinger && facts.hasKaraoke ? "ok" : facts.hasSinger ? "warn" : "none";
  } else {
    audioDot = facts.hasKaraoke && facts.hasSinger ? "ok" : facts.hasKaraoke || facts.hasSinger ? "warn" : "none";
  }

  return {
    audioDot,
    lyricsDot: facts.verseCount > 0 ? "ok" : "none",
    themeDot: facts.theme !== "blank" ? "accent" : "none",
    hidotBadge: facts.hidotCount > 0 ? String(facts.hidotCount) : "",
  };
}

export interface MediaReadyTarget {
  readonly readyState: number;
  addEventListener(type: string, listener: () => void, options?: { once?: boolean }): void;
  removeEventListener(type: string, listener: () => void): void;
}

/** Fallback ceiling (ms) before starting deferred background work if <audio> never fires `canplay` */
export const MEDIA_READY_FALLBACK_MS = 1500;

/**
 * Returns the URL to fetch for waveform decoding. Adds a distinct `&waveform=1` query parameter to HTTP URLs
 * so waveform `fetch()` never shares Chromium/WebView2's per-URL HTTP cache lock with `<audio>` range requests,
 * while leaving ephemeral `blob:` / `data:` URLs untouched.
 */
export function waveformFetchUrl(src: string): string {
  if (!src || src.startsWith("blob:") || src.startsWith("data:")) return src;
  const hashIdx = src.indexOf("#");
  const base = hashIdx >= 0 ? src.slice(0, hashIdx) : src;
  const hash = hashIdx >= 0 ? src.slice(hashIdx) : "";
  if (/[?&]waveform=1(?:&|$)/.test(base)) return src;
  const sep = base.includes("?") ? "&" : "?";
  return `${base}${sep}waveform=1${hash}`;
}

/**
 * Waits until `media` has buffered enough to play (`canplay` / `readyState >= 3`), errors, or `fallbackMs` elapses.
 * Resolves to `false` if `signal` aborts first so callers can skip stale background fetches.
 */
export function waitForMediaReady(media: MediaReadyTarget | null | undefined, signal: AbortSignal, fallbackMs = MEDIA_READY_FALLBACK_MS): Promise<boolean> {
  if (signal.aborted) return Promise.resolve(false);
  if (!media || media.readyState >= 3) return Promise.resolve(true);

  return new Promise<boolean>((resolve) => {
    let settled = false;
    let timer: ReturnType<typeof setTimeout> | undefined;

    const cleanup = () => {
      if (timer !== undefined) {
        clearTimeout(timer);
        timer = undefined;
      }
      media.removeEventListener("canplay", onReady);
      media.removeEventListener("error", onReady);
      signal.removeEventListener("abort", onAbort);
    };

    const settle = (ok: boolean) => {
      if (settled) return;
      settled = true;
      cleanup();
      resolve(ok);
    };

    const onReady = () => settle(true);
    const onAbort = () => settle(false);

    media.addEventListener("canplay", onReady, { once: true });
    media.addEventListener("error", onReady, { once: true });
    signal.addEventListener("abort", onAbort, { once: true });
    timer = setTimeout(onReady, fallbackMs);
  });
}
