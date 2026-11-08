import { $, setIcon } from "./dom.ts";
import { formatClock } from "./format.ts";
import {
  RECORDER_WORKLET_SOURCE,
  RECORDING_SAMPLE_RATE,
  assembleOnKaraokeTimeline,
  encodeWav,
  peakLevel,
  totalLatencySeconds,
  type CapturedChunk,
} from "./recording.ts";
import { studio } from "./state.ts";
import { setRecordedSinger, studioHasKaraoke, updateAudioUi } from "./studio-audio.ts";
import { showToast } from "./toast.ts";

// Recording the singer version in the studio: the karaoke version plays and the user sings along. Both are on the same
// timeline (the recording starts when the karaoke version does), so the server needs no lining up and the words are timed
// from the transcript of this recording.

const COUNT_IN_SECONDS = 3;

interface Session {
  ctx: AudioContext;
  stream: MediaStream;
  node: AudioWorkletNode;
  source: AudioBufferSourceNode;
  chunks: CapturedChunk[];
  karaokeStartFrame: number;
  /** ends the recording (called by the stop button, or when the song and its tail are over) */
  finish: (save: boolean) => void;
  timers: number[];
}

let session: Session | null = null;
let previewUrl: string | null = null;

export function isRecording(): boolean {
  return session !== null;
}

/** Brings the recording pane in line with the state: it needs the karaoke version, and is only for the two-versions mode */
export function updateRecordingUi(): void {
  const twoVersions = studio.audioMode === "two_versions";
  const tab = $("singer-record-tab");
  tab.hidden = !twoVersions;
  if (!twoVersions && tab.classList.contains("active")) tab.parentElement!.querySelector<HTMLElement>('[data-pane="file"]')!.click();
  const ready = studioHasKaraoke();
  $("btn-record").disabled = session === null && !ready;
  if (!session) setButton(false);
  const hint = $("record-hint");
  hint.hidden = ready;
  if (studio.recordingStale && !session) {
    $("record-status").textContent = "ההקלטה נעשתה על גרסת קריוקי אחרת. הקלט מחדש.";
    $("record-status").className = "derive-status warn";
  }
}

function setStatus(text: string, kind: "" | "ok" | "warn" | "error" = ""): void {
  const status = $("record-status");
  status.textContent = text;
  status.className = kind ? `derive-status ${kind}` : "derive-status";
}

function setButton(recording: boolean): void {
  $("btn-record").classList.toggle("recording", recording);
  $("record-label").textContent = recording ? "עצור" : studio.singerRecorded && !studio.recordingStale ? "הקלט מחדש" : "הקלט";
  setIcon($("record-icon"), recording ? "square" : "mic");
}

/** The karaoke version as bytes: the file in memory, else the one saved with the song */
async function karaokeBytes(): Promise<ArrayBuffer> {
  if (studio.karaokeFile) return await studio.karaokeFile.arrayBuffer();
  if (studio.song && studio.song.has_audio) {
    const res = await fetch(`/api/songs/${encodeURIComponent(studio.song.id)}/audio`);
    if (res.ok) return await res.arrayBuffer();
  }
  throw new Error("לא ניתן לקרוא את גרסת הקריוקי");
}

function microphoneError(err: unknown): string {
  const name = err instanceof DOMException ? err.name : "";
  if (!navigator.mediaDevices?.getUserMedia) return "הדפדפן לא מאפשר הקלטה בכתובת הזאת (נדרש חיבור מאובטח או localhost)";
  if (name === "NotAllowedError" || name === "SecurityError") return "אין הרשאה להשתמש במיקרופון";
  if (name === "NotFoundError" || name === "OverconstrainedError") return "לא נמצא מיקרופון";
  if (name === "NotReadableError") return "המיקרופון תפוס על ידי תוכנה אחרת";
  return err instanceof Error ? err.message : "ההקלטה נכשלה";
}

async function startRecording(): Promise<void> {
  if (session || !studioHasKaraoke()) return;
  const button = $("btn-record");
  button.disabled = true;
  setStatus("מכין את המיקרופון…");
  let ctx: AudioContext | null = null;
  let stream: MediaStream | null = null;
  try {
    if (!navigator.mediaDevices?.getUserMedia) throw new Error("no microphone support");
    stream = await navigator.mediaDevices.getUserMedia({
      audio: { channelCount: 1, echoCancellation: true, noiseSuppression: false, autoGainControl: false },
    });
    ctx = new AudioContext({ latencyHint: "interactive" });
    await ctx.resume();
    const karaoke = await ctx.decodeAudioData(await karaokeBytes());

    const workletUrl = URL.createObjectURL(new Blob([RECORDER_WORKLET_SOURCE], { type: "text/javascript" }));
    try {
      await ctx.audioWorklet.addModule(workletUrl);
    } finally {
      URL.revokeObjectURL(workletUrl);
    }
    const node = new AudioWorkletNode(ctx, "singer-recorder");
    const chunks: CapturedChunk[] = [];
    const level = $("record-level-bar");
    node.port.onmessage = (e: MessageEvent<CapturedChunk>) => {
      chunks.push(e.data);
      level.style.width = `${Math.round(Math.sqrt(peakLevel(e.data.samples)) * 100)}%`;
    };
    // The worklet is pulled only when something listens to it, so it ends in a silent gain
    const mute = ctx.createGain();
    mute.gain.value = 0;
    ctx.createMediaStreamSource(stream).connect(node);
    node.connect(mute).connect(ctx.destination);

    const source = ctx.createBufferSource();
    source.buffer = karaoke;
    source.connect(ctx.destination);
    const startAt = ctx.currentTime + COUNT_IN_SECONDS;
    const karaokeStartFrame = Math.round(startAt * ctx.sampleRate);
    source.start(startAt);

    const duration = karaoke.duration;
    const timers: number[] = [];
    let finished = false;
    const finish = (save: boolean) => {
      if (finished) return;
      finished = true;
      timers.forEach((t) => window.clearInterval(t)); // clears timeouts too
      try {
        source.onended = null;
        source.stop();
      } catch {
        /* it never started (stopped during the count-in) */
      }
      node.port.postMessage("flush");
      // The last batch comes back through the port
      window.setTimeout(() => {
        stream!.getTracks().forEach((t) => t.stop());
        const latency = totalLatencySeconds(
          ctx!.outputLatency || ctx!.baseLatency,
          (stream!.getAudioTracks()[0]?.getSettings() as { latency?: number } | undefined)?.latency,
        );
        const rate = ctx!.sampleRate;
        node.disconnect();
        void ctx!.close();
        session = null;
        $("record-level").hidden = true;
        $("record-lyrics").hidden = true;
        setButton(false);
        if (save) void saveRecording(chunks, karaokeStartFrame, latency, rate, duration);
        else {
          setStatus("");
          updateRecordingUi();
        }
      }, 120);
    };
    session = { ctx, stream, node, source, chunks, karaokeStartFrame, finish, timers };

    // Count in, then the elapsed time; after the song ends the recording stops by itself
    const began = performance.now();
    // The recording ends with the karaoke version. The voice of its last moments reaches the microphone a little late, so
    // capturing goes on for that latency, and the saved recording is cut at the karaoke's length.
    source.onended = () => {
      const latency = totalLatencySeconds(ctx!.outputLatency || ctx!.baseLatency, undefined);
      timers.push(window.setTimeout(() => finish(true), latency * 1000 + 150));
    };
    timers.push(
      window.setInterval(() => {
        const t = (performance.now() - began) / 1000 - COUNT_IN_SECONDS;
        setStatus(t < 0 ? `מתחילים בעוד ${Math.ceil(-t)}…` : `מקליט ${formatClock(t)} / ${formatClock(duration)}`, "");
      }, 200),
    );
    const lyrics = $("song-raw-lyrics").value.trim();
    $("record-lyrics").textContent = lyrics;
    $("record-lyrics").hidden = !lyrics;
    $("record-level").hidden = false;
    level.style.width = "0";
    setButton(true);
    button.disabled = false;
  } catch (err) {
    stream?.getTracks().forEach((t) => t.stop());
    if (ctx) void ctx.close();
    session = null;
    const message = microphoneError(err);
    setStatus(message, "error");
    showToast(message, "error");
    setButton(false);
    updateRecordingUi();
  }
}

/** Puts the recording on the karaoke timeline, stores it as a 16 kHz WAV and makes it the song's singer version */
async function saveRecording(chunks: CapturedChunk[], karaokeStartFrame: number, latencySeconds: number, rate: number, maxSeconds: number): Promise<void> {
  setStatus("שומר את ההקלטה…");
  try {
    const samples = assembleOnKaraokeTimeline(chunks, karaokeStartFrame, latencySeconds * rate, Math.floor(maxSeconds * rate));
    if (samples.length < rate) throw new Error("ההקלטה קצרה מדי");
    const mono = await resample(samples, rate, RECORDING_SAMPLE_RATE);
    const title = $("song-title").value.trim();
    const file = new File([encodeWav(mono, RECORDING_SAMPLE_RATE)], `${title || "singer"}-recording.wav`, { type: "audio/wav" });
    setRecordedSinger(file);
    if (previewUrl) URL.revokeObjectURL(previewUrl);
    previewUrl = URL.createObjectURL(file);
    const preview = $("record-preview");
    preview.src = previewUrl;
    preview.hidden = false;
    setButton(false);
    setStatus(
      `ההקלטה נשמרה (${formatClock(samples.length / rate)}, הפרש השהיה ${Math.round(latencySeconds * 1000)} ms). אפשר להקשיב לה, להקליט שוב, או לתזמן את המילים.`,
      "ok",
    );
    showToast("ההקלטה מוכנה", "success");
  } catch (err) {
    setStatus((err as Error).message, "error");
    showToast((err as Error).message, "error");
  }
}

async function resample(samples: Float32Array, from: number, to: number): Promise<Float32Array> {
  if (from === to) return samples;
  const length = Math.ceil((samples.length * to) / from);
  const offline = new OfflineAudioContext(1, length, to);
  const buffer = offline.createBuffer(1, samples.length, from);
  buffer.copyToChannel(new Float32Array(samples), 0);
  const source = offline.createBufferSource();
  source.buffer = buffer;
  source.connect(offline.destination);
  source.start();
  return (await offline.startRendering()).getChannelData(0);
}

export function setupSingerRecording(): void {
  $("btn-record").addEventListener("click", () => {
    if (session) session.finish(true);
    else void startRecording();
  });
  updateRecordingUi();
  updateAudioUi();
}

/** Called when the studio opens another song or starts a new one */
export function resetRecordingUi(): void {
  session?.finish(false);
  if (previewUrl) URL.revokeObjectURL(previewUrl);
  previewUrl = null;
  $("record-preview").hidden = true;
  $("record-preview").removeAttribute("src");
  setStatus("");
  setButton(false);
  updateRecordingUi();
}
