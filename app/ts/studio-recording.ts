import { $, setIcon } from "./dom.ts";
import { formatClock } from "./format.ts";
import { html, setHtml } from "./html.ts";
import {
  RECORDER_WORKLET_SOURCE,
  RECORDING_SAMPLE_RATE,
  assembleOnKaraokeTimeline,
  decayedPeak,
  encodeWav,
  levelState,
  peakLevel,
  totalLatencySeconds,
  trimSecondsFor,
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
let recordingStarting = false;
let recordingGen = 0;
let previewUrl: string | null = null;

/** The microphone chosen in the list ("" = the system's default); kept while the page is open (device ids change between launches) */
let selectedMic = "";

function micConstraints(): MediaStreamConstraints {
  return {
    audio: {
      channelCount: 1,
      echoCancellation: true,
      noiseSuppression: false,
      autoGainControl: false,
      ...(selectedMic ? { deviceId: { exact: selectedMic } } : {}),
    },
  };
}

/** Opens the chosen microphone; one that has been unplugged since falls back to the default */
async function openMicrophone(): Promise<MediaStream> {
  try {
    return await navigator.mediaDevices.getUserMedia(micConstraints());
  } catch (err) {
    const name = err instanceof DOMException ? err.name : "";
    if (selectedMic && (name === "OverconstrainedError" || name === "NotFoundError")) {
      selectedMic = "";
      return await navigator.mediaDevices.getUserMedia(micConstraints());
    }
    throw err;
  }
}

// ---------- The level meter: live while the tab is open (the monitor) and while recording ----------
const LEVEL_TEXT: Record<ReturnType<typeof levelState>, { text: string; kind: "" | "ok" | "warn" }> = {
  silent: { text: "לא נקלט קול. דבר או שיר, או בחר מיקרופון אחר.", kind: "warn" },
  low: { text: "שקט מדי. התקרב למיקרופון, או בחר מיקרופון אחר.", kind: "warn" },
  good: { text: "רמה טובה.", kind: "ok" },
  loud: { text: "חזק מדי, ייתכן עיוות. התרחק מהמיקרופון.", kind: "warn" },
};
let barPeak = 0;
let textPeak = 0;
let lastLevelAt = 0;

/** Draws the level of the latest block of microphone samples: the bar follows quickly, the words judge the last couple of seconds */
function showLevel(peak: number): void {
  const now = performance.now();
  const elapsed = lastLevelAt ? (now - lastLevelAt) / 1000 : 0;
  lastLevelAt = now;
  barPeak = decayedPeak(barPeak, peak, elapsed, 0.15);
  textPeak = decayedPeak(textPeak, peak, elapsed, 2);
  $("record-level-bar").style.width = `${Math.round(Math.sqrt(barPeak) * 100)}%`;
  const verdict = LEVEL_TEXT[levelState(textPeak)];
  const text = $("record-level-text");
  text.textContent = verdict.text;
  text.className = verdict.kind ? `derive-status ${verdict.kind}` : "derive-status";
}

function clearLevel(message = ""): void {
  barPeak = textPeak = lastLevelAt = 0;
  $("record-level-bar").style.width = "0";
  const text = $("record-level-text");
  text.textContent = message;
  text.className = "derive-status";
}

// ---------- The monitor: listens to the chosen microphone, only to show its level ----------
let monitor: { ctx: AudioContext; stream: MediaStream; frame: number } | null = null;
let monitorStarting = false;

function recordPaneWanted(): boolean {
  return (
    studio.audioMode === "two_versions" &&
    session === null &&
    !recordingStarting &&
    $("tab-studio").classList.contains("active") &&
    $("singer-record-tab").classList.contains("active")
  );
}

/** Starts or stops the monitor to match what the page shows: it listens only while the recording tab is open and nothing records */
function syncMonitor(): void {
  const wanted = recordPaneWanted();
  if (wanted && !monitor && !monitorStarting) void startMonitor();
  else if (!wanted && monitor) stopMonitor();
}

function stopMonitor(): void {
  if (!monitor) return;
  cancelAnimationFrame(monitor.frame);
  monitor.stream.getTracks().forEach((t) => t.stop());
  void monitor.ctx.close();
  monitor = null;
  clearLevel();
}

async function startMonitor(): Promise<void> {
  monitorStarting = true;
  const gen = recordingGen;
  try {
    if (!navigator.mediaDevices?.getUserMedia) throw new Error("no microphone support");
    const stream = await openMicrophone();
    await refreshMicList(stream);
    if (recordingGen !== gen || !recordPaneWanted()) {
      // The tab was left, recording started, or the studio reset while asking for permission
      stream.getTracks().forEach((t) => t.stop());
      return;
    }
    const ctx = new AudioContext();
    void ctx.resume();
    const analyser = ctx.createAnalyser();
    analyser.fftSize = 2048;
    ctx.createMediaStreamSource(stream).connect(analyser);
    const block = new Float32Array(analyser.fftSize);
    const current = { ctx, stream, frame: 0 };
    const tick = () => {
      analyser.getFloatTimeDomainData(block);
      showLevel(peakLevel(block));
      current.frame = requestAnimationFrame(tick);
    };
    current.frame = requestAnimationFrame(tick);
    monitor = current;
  } catch (err) {
    if (recordingGen !== gen || !recordPaneWanted()) return;
    clearLevel(microphoneError(err));
    $("record-level-text").className = "derive-status error";
  } finally {
    monitorStarting = false;
  }
}

/** Fills the list with the microphones the browser knows (names are only given once the user allowed the microphone) */
async function refreshMicList(openStream?: MediaStream): Promise<void> {
  const select = $("record-mic-select");
  let devices: MediaDeviceInfo[] = [];
  try {
    devices = (await navigator.mediaDevices.enumerateDevices()).filter((d) => d.kind === "audioinput");
  } catch {
    /* the list just stays as it was */
  }
  // Chrome lists the system default again under these two ids
  const named = devices.filter((d) => d.deviceId !== "default" && d.deviceId !== "communications");
  const inUse = openStream?.getAudioTracks()[0]?.label;
  const defaultLabel = inUse && !selectedMic ? `ברירת מחדל של המערכת (${inUse.replace(/^Default - /, "")})` : "ברירת מחדל של המערכת";
  if (selectedMic && !named.some((d) => d.deviceId === selectedMic)) selectedMic = "";
  setHtml(
    select,
    html`<option value="">${defaultLabel}</option>${named.map(
      (d, i) => html`<option value="${d.deviceId}" ${d.deviceId === selectedMic ? "selected" : ""}>${d.label || `מיקרופון ${i + 1}`}</option>`,
    )}`,
  );
  select.value = selectedMic;
}

export function isRecording(): boolean {
  return session !== null || recordingStarting;
}

/** Brings the recording pane in line with the state: it needs the karaoke version, and is only for the two-versions mode */
export function updateRecordingUi(): void {
  const twoVersions = studio.audioMode === "two_versions";
  const tab = $("singer-record-tab");
  tab.hidden = !twoVersions;
  if (!twoVersions && tab.classList.contains("active")) tab.parentElement!.querySelector<HTMLElement>('[data-pane="file"]')!.click();
  const ready = studioHasKaraoke();
  $("btn-record").disabled = recordingStarting || (session === null && !ready);
  if (!session) setButton(false);
  const hint = $("record-hint");
  hint.hidden = ready;
  const trim = studio.recordingTrimSeconds;
  $("record-trim-row").hidden = trim === null || studio.recordingStale || !studio.singerRecorded;
  syncMonitor();
  if (studio.recordingStale && !session && !recordingStarting) {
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

/** The karaoke version as bytes: the file in memory, else the one saved with the song (its full length one when the saved
 * one was cut to an earlier recording, so a longer recording is possible) */
async function karaokeBytes(): Promise<ArrayBuffer> {
  if (studio.karaokeFile) return await studio.karaokeFile.arrayBuffer();
  if (studio.song && studio.song.has_audio) {
    // A saved song whose start was cut has its verse times on the cut audio, so the full one does not fit it
    const which = studio.song.has_full_audio && !studio.song.audio_trim_start ? "audio-full" : "audio";
    const res = await fetch(`/api/songs/${encodeURIComponent(studio.song.id)}/${which}`);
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
  if (session || recordingStarting || !studioHasKaraoke()) return;
  const gen = recordingGen;
  recordingStarting = true;
  const button = $("btn-record");
  button.disabled = true;
  stopMonitor(); // the microphone is opened again for the recording
  setStatus("מכין את המיקרופון…");
  let ctx: AudioContext | null = null;
  let stream: MediaStream | null = null;
  const cleanup = () => {
    stream?.getTracks().forEach((t) => t.stop());
    if (ctx) void ctx.close();
    stream = null;
    ctx = null;
  };
  try {
    if (!navigator.mediaDevices?.getUserMedia) throw new Error("no microphone support");
    stream = await openMicrophone();
    if (recordingGen !== gen) return cleanup();
    ctx = new AudioContext({ latencyHint: "interactive" });
    await ctx.resume();
    if (recordingGen !== gen) return cleanup();
    const karaoke = await ctx.decodeAudioData(await karaokeBytes());
    if (recordingGen !== gen) return cleanup();

    const workletUrl = URL.createObjectURL(new Blob([RECORDER_WORKLET_SOURCE], { type: "text/javascript" }));
    try {
      await ctx.audioWorklet.addModule(workletUrl);
    } finally {
      URL.revokeObjectURL(workletUrl);
    }
    if (recordingGen !== gen) return cleanup();
    const node = new AudioWorkletNode(ctx, "singer-recorder");
    const chunks: CapturedChunk[] = [];
    clearLevel();
    node.port.onmessage = (e: MessageEvent<CapturedChunk>) => {
      chunks.push(e.data);
      showLevel(peakLevel(e.data.samples));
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
      const closeAudio = () => {
        stream!.getTracks().forEach((t) => t.stop());
        node.disconnect();
        void ctx!.close();
        if (session?.ctx === ctx) session = null;
      };
      if (!save) {
        closeAudio();
        clearLevel();
        $("record-lyrics").hidden = true;
        setButton(false);
        return;
      }
      node.port.postMessage("flush");
      // The last batch comes back through the port
      window.setTimeout(() => {
        const latency = totalLatencySeconds(
          ctx!.outputLatency || ctx!.baseLatency,
          (stream!.getAudioTracks()[0]?.getSettings() as { latency?: number } | undefined)?.latency,
        );
        const rate = ctx!.sampleRate;
        closeAudio();
        if (recordingGen !== gen) return;
        clearLevel();
        $("record-lyrics").hidden = true;
        setButton(false);
        void saveRecording(chunks, karaokeStartFrame, latency, rate, duration, gen);
        syncMonitor(); // listening again, so the level shows after the recording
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
    setButton(true);
    button.disabled = false;
  } catch (err) {
    cleanup();
    if (recordingGen !== gen) return;
    session = null;
    clearLevel();
    const message = microphoneError(err);
    setStatus(message, "error");
    showToast(message, "error");
    setButton(false);
    updateRecordingUi();
    syncMonitor();
  } finally {
    recordingStarting = false;
    if (recordingGen === gen && !session) updateRecordingUi();
  }
}

/** Puts the recording on the karaoke timeline, stores it as a 16 kHz WAV and makes it the song's singer version */
async function saveRecording(
  chunks: CapturedChunk[],
  karaokeStartFrame: number,
  latencySeconds: number,
  rate: number,
  maxSeconds: number,
  gen: number,
): Promise<void> {
  setStatus("שומר את ההקלטה…");
  try {
    const samples = assembleOnKaraokeTimeline(chunks, karaokeStartFrame, latencySeconds * rate, Math.floor(maxSeconds * rate));
    if (samples.length < rate) throw new Error("ההקלטה קצרה מדי");
    const mono = await resample(samples, rate, RECORDING_SAMPLE_RATE);
    if (recordingGen !== gen) return;
    const title = $("song-title").value.trim();
    const file = new File([encodeWav(mono, RECORDING_SAMPLE_RATE)], `${title || "singer"}-recording.wav`, { type: "audio/wav" });
    const trim = trimSecondsFor(samples.length / rate, maxSeconds);
    setRecordedSinger(file, trim);
    $("record-trim").checked = true; // selected by default
    if (trim !== null) {
      $("record-trim-label").textContent =
        `חתוך את השיר לאורך ההקלטה (${formatClock(trim)} מתוך ${formatClock(maxSeconds)}). הגרסה המלאה נשמרת, ואפשר להקליט שוב ארוך יותר.`;
    }
    updateRecordingUi();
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
    if (recordingGen !== gen) return;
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
  $("record-mic-select").addEventListener("change", () => {
    selectedMic = $("record-mic-select").value;
    stopMonitor();
    syncMonitor(); // listens to the new one
  });
  // The monitor follows the page: on while the recording tab is open, off when another tab or page comes up
  for (const tab of document.querySelectorAll<HTMLElement>("#source-singer .source-tab"))
    tab.addEventListener("click", () => window.setTimeout(syncMonitor, 0));
  new MutationObserver(syncMonitor).observe($("tab-studio"), { attributes: true, attributeFilter: ["class"] });
  navigator.mediaDevices?.addEventListener?.("devicechange", () => {
    if (monitor) void refreshMicList(monitor.stream);
  });
  $("btn-record").addEventListener("click", () => {
    if (session) session.finish(true);
    else void startRecording();
  });
  updateRecordingUi();
  updateAudioUi();
}

/** Called when the studio opens another song or starts a new one */
export function resetRecordingUi(): void {
  recordingGen++;
  recordingStarting = false;
  session?.finish(false);
  stopMonitor();
  if (previewUrl) URL.revokeObjectURL(previewUrl);
  previewUrl = null;
  const preview = $("record-preview");
  preview.pause();
  preview.hidden = true;
  preview.removeAttribute("src");
  preview.load();
  setStatus("");
  setButton(false);
  updateRecordingUi();
}
