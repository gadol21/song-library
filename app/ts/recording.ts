// Pure helpers for recording the singer version while the karaoke version plays (no DOM, no audio devices).
//
// The microphone is captured by an AudioWorklet that reports every block with the context frame it belongs to, and the karaoke
// version is started at a known context frame, so the recording can be put on the karaoke's own timeline sample by sample.

import { splitLyricsIntoVerses } from "./verses.ts";

/** One batch of microphone samples, with the audio context frame of its first sample */
export interface CapturedChunk {
  frame: number;
  samples: Float32Array;
}

/** The sample rate of the stored recording: speech needs no more, and the file stays small (a 4 minute song is about 7.7 MB) */
export const RECORDING_SAMPLE_RATE = 16000;

/** Longest delay between what the singer hears and what the microphone delivers that is believed (bluetooth headphones are ~0.2 s) */
export const MAX_LATENCY_SECONDS = 0.6;

/** Silent count-in before a full recording from 0:00 */
export const COUNT_IN_SECONDS = 3;

/** Seconds of karaoke pre-roll played before a slice punch-in starts capturing */
export const PREROLL_SECONDS = 4;

/** Short crossfade at splice seams so patched audio never clicks or pops */
export const SPLICE_CROSSFADE_SECONDS = 0.04;

/** Shortest slice duration allowed when an explicit end time is chosen */
export const MIN_SLICE_SECONDS = 0.5;

/**
 * How late the singer's voice reaches the recording compared with the karaoke version's own timeline: the singer sings along
 * with what they hear (the output latency late), and then the microphone delivers it its own latency late.
 */
export function totalLatencySeconds(outputLatency: number | undefined, inputLatency: number | undefined): number {
  const valid = (v: number | undefined) => (typeof v === "number" && Number.isFinite(v) && v > 0 ? v : 0);
  return Math.min(MAX_LATENCY_SECONDS, valid(outputLatency) + valid(inputLatency));
}

/**
 * The samples of the singer's recording on the karaoke timeline: sample 0 is the moment the karaoke version starts to sound,
 * `latencyFrames` are skipped because the voice arrives that much late, and the recording ends with the last captured sample.
 * Frames nobody captured stay silent. `maxFrames` (the karaoke version's length) cuts the recording there.
 */
export function assembleOnKaraokeTimeline(chunks: CapturedChunk[], karaokeStartFrame: number, latencyFrames: number, maxFrames = Infinity): Float32Array {
  const origin = karaokeStartFrame + Math.max(0, Math.round(latencyFrames));
  let end = origin;
  for (const chunk of chunks) end = Math.max(end, chunk.frame + chunk.samples.length);
  end = Math.min(end, origin + maxFrames);
  const out = new Float32Array(end - origin);
  for (const chunk of chunks) {
    const at = chunk.frame - origin;
    const skip = Math.max(0, -at);
    const take = Math.min(chunk.samples.length, out.length - at); // nothing past the end
    if (skip >= take) continue;
    out.set(chunk.samples.subarray(skip, take), at + skip);
  }
  return out;
}

/** A user-chosen time slice on the karaoke timeline to re-record (`to === null` means record until manual stop or end) */
export interface RecordingSlice {
  from: number | null;
  to: number | null;
}

/** Validates a slice against the song duration; returns a Hebrew error message or null when valid */
export function sliceProblem(slice: RecordingSlice, duration: number): string | null {
  if (!Number.isFinite(duration) || duration <= 0) return "אורך השיר אינו ידוע עדיין";
  if (slice.from === null) return "יש לקבוע קודם נקודת התחלה לקטע";
  if (!Number.isFinite(slice.from) || slice.from < 0 || slice.from > duration - MIN_SLICE_SECONDS) {
    return "נקודת ההתחלה חייבת להיות לפני סוף השיר";
  }
  if (slice.to !== null) {
    if (!Number.isFinite(slice.to) || slice.to <= slice.from + MIN_SLICE_SECONDS) {
      return "נקודת הסוף חייבת להיות אחרי ההתחלה (לפחות חצי שנייה)";
    }
    if (slice.to > duration + 0.05) {
      return "נקודת הסוף חורגת מאורך השיר";
    }
  }
  return null;
}

/** Normalized [0..1] positions for drawing the slice and its pre-roll zone on a timeline bar */
export function sliceShares(
  slice: RecordingSlice,
  duration: number,
  prerollSeconds = PREROLL_SECONDS,
): { prerollStart: number; start: number; end: number; openEnded: boolean } | null {
  if (slice.from === null || !Number.isFinite(duration) || duration <= 0) return null;
  const from = Math.max(0, Math.min(duration, slice.from));
  const openEnded = slice.to === null;
  const to = openEnded ? duration : Math.max(from, Math.min(duration, slice.to!));
  const prerollFrom = Math.max(0, from - Math.max(0, prerollSeconds));
  return {
    prerollStart: prerollFrom / duration,
    start: from / duration,
    end: to / duration,
    openEnded,
  };
}

/** How playback and punch-in are timed on the karaoke buffer */
export interface SliceSchedule {
  /** Offset into the karaoke audio where pre-roll playback begins (seconds) */
  karaokeOffset: number;
  /** Silent count-in before karaoke playback starts (seconds; > 0 only when punchStart is near 0:00) */
  silentCountInSeconds: number;
  /** Karaoke pre-roll audio played before punch-in engages (seconds) */
  prerollAudioSeconds: number;
  /** Total lead-in time before punch-in engages (`silentCountInSeconds + prerollAudioSeconds`) */
  totalLeadInSeconds: number;
  /** Exact karaoke timeline moment where mic capture begins (seconds) */
  punchStart: number;
  /** Optional karaoke timeline moment where mic capture stops automatically (seconds) */
  punchEnd: number | null;
}

/** Computes karaoke offset and pre-roll timing for recording a slice (or a full song when `punchStart === 0`) */
export function sliceSchedule(punchStart: number, punchEnd: number | null, duration: number, prerollSeconds = PREROLL_SECONDS): SliceSchedule {
  const safeDuration = Math.max(0, duration);
  const start = Math.max(0, Math.min(safeDuration, punchStart));
  const end = punchEnd === null ? null : Math.max(start, Math.min(safeDuration, punchEnd));
  const karaokeOffset = Math.max(0, start - Math.max(0, prerollSeconds));
  const prerollAudioSeconds = start - karaokeOffset;
  // Near 0:00 there isn't enough music before `start` for a full cue, so pad with a short silent count-in
  const silentCountInSeconds = prerollAudioSeconds < 1.5 ? Math.max(0, COUNT_IN_SECONDS - prerollAudioSeconds) : 0;
  return {
    karaokeOffset,
    silentCountInSeconds,
    prerollAudioSeconds,
    totalLeadInSeconds: silentCountInSeconds + prerollAudioSeconds,
    punchStart: start,
    punchEnd: end,
  };
}

/**
 * Replaces `[startFrame, actualEnd)` in `existing` with `patch` (where `patch[0]` sits at `startFrame`),
 * applying a short linear crossfade at any interior seam so there is no click.
 * If `patch` extends past `existing.length`, the output grows to fit it; if `patch` is empty, `existing` is kept unchanged.
 */
export function spliceRecording(
  existing: Float32Array,
  patch: Float32Array,
  startFrame: number,
  endFrame: number | null = null,
  crossfadeFrames = Math.round(SPLICE_CROSSFADE_SECONDS * RECORDING_SAMPLE_RATE),
): Float32Array {
  const safeStart = Math.max(0, Math.round(startFrame));
  const maxPatchLen = endFrame !== null ? Math.max(0, Math.round(endFrame) - safeStart) : patch.length;
  const patchLen = Math.min(patch.length, maxPatchLen);
  if (patchLen <= 0) return existing.slice();

  const actualEnd = safeStart + patchLen;
  const out = new Float32Array(Math.max(existing.length, actualEnd));
  out.set(existing, 0);
  out.set(patch.subarray(0, patchLen), safeStart);

  const maxFade = Math.min(Math.max(0, Math.round(crossfadeFrames)), Math.floor(patchLen / 2));
  // Smooth entry when patching after existing audio
  if (maxFade > 0 && safeStart > 0 && safeStart < existing.length) {
    const fadeIn = Math.min(maxFade, existing.length - safeStart);
    for (let k = 0; k < fadeIn; k++) {
      const alpha = (k + 1) / (fadeIn + 1);
      const idx = safeStart + k;
      out[idx] = existing[idx]! * (1 - alpha) + patch[k]! * alpha;
    }
  }
  // Smooth exit when existing audio continues after the patch
  if (maxFade > 0 && actualEnd < existing.length) {
    const fadeOut = Math.min(maxFade, existing.length - (actualEnd - maxFade));
    const fadeStart = actualEnd - fadeOut;
    for (let j = 0; j < fadeOut; j++) {
      const idx = fadeStart + j;
      if (idx >= existing.length) break;
      const alpha = (j + 1) / (fadeOut + 1);
      const patchIdx = idx - safeStart;
      out[idx] = patch[patchIdx]! * (1 - alpha) + existing[idx]! * alpha;
    }
  }
  return out;
}

/** One verse prepared for the recording teleprompter */
export interface TeleprompterVerse {
  index: number;
  lines: { globalIndex: number; text: string }[];
  startTime: number | null;
  endTime: number | null;
}

/** Turns raw studio lyrics (plus any existing verse timings) into structured verses and numbered lines for the teleprompter */
export function buildTeleprompterVerses(
  rawLyrics: string,
  timedVerses: readonly { text: string; start_time: number | null; end_time: number | null }[],
): TeleprompterVerse[] {
  const texts = splitLyricsIntoVerses(rawLyrics);
  let globalIndex = 0;
  return texts.map((text, index) => {
    const match = timedVerses[index]?.text === text ? timedVerses[index] : undefined;
    const lines = text
      .split("\n")
      .map((l) => l.trim())
      .filter(Boolean)
      .map((lineText) => ({ globalIndex: globalIndex++, text: lineText }));
    return {
      index,
      lines,
      startTime: match && typeof match.start_time === "number" && Number.isFinite(match.start_time) ? match.start_time : null,
      endTime: match && typeof match.end_time === "number" && Number.isFinite(match.end_time) ? match.end_time : null,
    };
  });
}

/** Picks the best initial line index to highlight for a given target time (first line of the nearest timed verse, else 0) */
export function initialTeleprompterLine(verses: readonly TeleprompterVerse[], targetTime: number | null): number {
  if (verses.length === 0) return 0;
  if (targetTime === null || !Number.isFinite(targetTime) || targetTime <= 0) return 0;
  let bestLine: number | null = null;
  let bestDistance = Infinity;
  for (let i = 0; i < verses.length; i++) {
    const v = verses[i]!;
    if (v.startTime === null || v.lines.length === 0) continue;
    const nextTimed = verses.slice(i + 1).find((n) => n.startTime !== null);
    const inferredEnd = nextTimed ? nextTimed.startTime! : v.startTime + 8;
    const end = v.endTime !== null ? v.endTime : inferredEnd;
    if (targetTime >= v.startTime - 0.5 && targetTime < end) {
      return v.lines[0]!.globalIndex;
    }
    const dist = Math.abs(v.startTime - targetTime);
    if (dist < bestDistance) {
      bestDistance = dist;
      bestLine = v.lines[0]!.globalIndex;
    }
  }
  return bestLine ?? 0;
}

/** Mono 16 bit PCM WAV file bytes */
export function encodeWav(samples: Float32Array, sampleRate: number): ArrayBuffer {
  const dataBytes = samples.length * 2;
  const buffer = new ArrayBuffer(44 + dataBytes);
  const view = new DataView(buffer);
  const text = (offset: number, value: string) => {
    for (let i = 0; i < value.length; i++) view.setUint8(offset + i, value.charCodeAt(i));
  };
  text(0, "RIFF");
  view.setUint32(4, 36 + dataBytes, true);
  text(8, "WAVE");
  text(12, "fmt ");
  view.setUint32(16, 16, true); // size of this chunk
  view.setUint16(20, 1, true); // PCM
  view.setUint16(22, 1, true); // mono
  view.setUint32(24, sampleRate, true);
  view.setUint32(28, sampleRate * 2, true); // bytes per second
  view.setUint16(32, 2, true); // bytes per frame
  view.setUint16(34, 16, true); // bits per sample
  text(36, "data");
  view.setUint32(40, dataBytes, true);
  for (let i = 0; i < samples.length; i++) {
    const s = Math.max(-1, Math.min(1, samples[i]!));
    view.setInt16(44 + i * 2, s < 0 ? Math.round(s * 0x8000) : Math.round(s * 0x7fff), true);
  }
  return buffer;
}

/** The loudest value of a block of samples, 0 to 1 (for the level meter) */
export function peakLevel(samples: Float32Array): number {
  let peak = 0;
  for (let i = 0; i < samples.length; i++) peak = Math.max(peak, Math.abs(samples[i]!));
  return Math.min(1, peak);
}

/** A recording this much shorter than the song (seconds) means the singer stopped early: the song can be cut there */
export const MIN_TRIM_GAP_SECONDS = 10;

/** Where to cut the song after a recording of `recordedSeconds` for a song of `karaokeSeconds`; null when it is (nearly) as long */
export function trimSecondsFor(recordedSeconds: number, karaokeSeconds: number): number | null {
  return karaokeSeconds - recordedSeconds > MIN_TRIM_GAP_SECONDS ? recordedSeconds : null;
}

/** How the microphone's level reads to the singer */
export type LevelState = "silent" | "low" | "good" | "loud";

/** Judges a recent peak (0 to 1): nothing heard, too quiet to be a good recording, fine, or so loud it may distort */
export function levelState(peak: number): LevelState {
  if (peak < 0.01) return "silent";
  if (peak < 0.1) return "low";
  if (peak < 0.9) return "good";
  return "loud";
}

/** A peak that falls back by half every `halfLifeSeconds` since the last look, and jumps up to a louder sound at once */
export function decayedPeak(held: number, peak: number, elapsedSeconds: number, halfLifeSeconds: number): number {
  return Math.max(peak, held * Math.pow(0.5, Math.max(0, elapsedSeconds) / halfLifeSeconds));
}

/** The worklet that hands the microphone's blocks to the page (loaded from a Blob URL, so it needs no file of its own) */
export const RECORDER_WORKLET_SOURCE = `
class SingerRecorder extends AudioWorkletProcessor {
  constructor() {
    super();
    this.pending = [];
    this.pendingLength = 0;
    this.firstFrame = 0;
    this.port.onmessage = () => this.flush();
  }
  flush() {
    if (this.pendingLength === 0) return;
    const samples = new Float32Array(this.pendingLength);
    let at = 0;
    for (const block of this.pending) { samples.set(block, at); at += block.length; }
    this.port.postMessage({ frame: this.firstFrame, samples }, [samples.buffer]);
    this.pending = [];
    this.pendingLength = 0;
  }
  process(inputs) {
    const channel = inputs[0] && inputs[0][0];
    if (channel) {
      if (this.pendingLength === 0) this.firstFrame = currentFrame;
      this.pending.push(channel.slice());
      this.pendingLength += channel.length;
      if (this.pendingLength >= 2048) this.flush();
    }
    return true;
  }
}
registerProcessor("singer-recorder", SingerRecorder);
`;
