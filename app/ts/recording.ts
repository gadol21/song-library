// Pure helpers for recording the singer version while the karaoke version plays (no DOM, no audio devices).
//
// The microphone is captured by an AudioWorklet that reports every block with the context frame it belongs to, and the karaoke
// version is started at a known context frame, so the recording can be put on the karaoke's own timeline sample by sample.

/** One batch of microphone samples, with the audio context frame of its first sample */
export interface CapturedChunk {
  frame: number;
  samples: Float32Array;
}

/** The sample rate of the stored recording: speech needs no more, and the file stays small (a 4 minute song is about 7.7 MB) */
export const RECORDING_SAMPLE_RATE = 16000;

/** Longest delay between what the singer hears and what the microphone delivers that is believed (bluetooth headphones are ~0.2 s) */
export const MAX_LATENCY_SECONDS = 0.6;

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
