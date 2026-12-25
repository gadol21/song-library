import { $, icon, setIcon } from "./dom.ts";
import { formatClock, formatTime, textDirection } from "./format.ts";
import { NO_HTML, html, setHtml } from "./html.ts";
import { hasPitchShift } from "./pitch.ts";
import {
  COUNT_IN_SECONDS,
  MIN_SLICE_SECONDS,
  PREROLL_SECONDS,
  RECORDER_WORKLET_SOURCE,
  RECORDING_SAMPLE_RATE,
  assembleOnKaraokeTimeline,
  buildTeleprompterVerses,
  decayedPeak,
  encodeWav,
  initialTeleprompterLine,
  levelState,
  peakLevel,
  sliceProblem,
  sliceSchedule,
  sliceShares,
  spliceRecording,
  totalLatencySeconds,
  trimSecondsFor,
  type CapturedChunk,
  type RecordingSlice,
  type SliceSchedule,
  type TeleprompterVerse,
} from "./recording.ts";
import { studio } from "./state.ts";
import { setPatchedSinger, setRecordedSinger, studioHasKaraoke, updateAudioUi } from "./studio-audio.ts";
import { saveSongNow } from "./studio-song.ts";
import { sendTelemetryEvent } from "./telemetry.ts";
import { showToast } from "./toast.ts";
import { isVerseTimed } from "./verses.ts";

// Recording the singer version in the studio: full song or a time-slice punch-in.
// Both share the karaoke timeline (the recording starts at an exact AudioContext frame), so the server needs no lining up,
// and a slice patch splices cleanly into the existing 16 kHz mono WAV with a short crossfade at the seams.

interface SliceContext {
  existing16k: Float32Array;
  previousFile: File;
  previousTrimSeconds: number | null;
}

interface Session {
  ctx: AudioContext;
  stream: MediaStream;
  node: AudioWorkletNode;
  source: AudioBufferSourceNode;
  chunks: CapturedChunk[];
  schedule: SliceSchedule;
  punchInAt: number;
  punchInFrame: number;
  audioStartAt: number;
  karaokeDuration: number;
  sliceCtx: SliceContext | null;
  /** ends the recording (save = true writes the recording / patch; save = false cancels without changing anything) */
  finish: (save: boolean) => void;
  timers: number[];
  rafId: number;
}

interface UndoSnapshot {
  file: File;
  trimSeconds: number | null;
  label: string;
}

let session: Session | null = null;
let previewUrl: string | null = null;
let loadedPreviewSongKey: string | null = null;
let syncedKaraokeSrc = "";

/** The microphone chosen in the list ("" = the system's default); kept while the page is open (device ids change between launches) */
let selectedMic = "";

/** User-chosen slice to re-record (`from` required, `to` optional) */
let slice: RecordingSlice = { from: null, to: null };
/** Whichever player the user played or scrubbed most recently — "קבע התחלה/סוף מכאן" reads from it */
let lastActivePlayer: "preview" | "studio" = "preview";
/** 1-step Undo snapshot kept after a slice patch */
let undoSnapshot: UndoSnapshot | null = null;

/** Teleprompter state while the recording modal is open */
let teleprompterVerses: TeleprompterVerse[] = [];
let teleprompterLineCount = 0;
let activeLineIndex = 0;
let lastBannerPhase: "preparing" | "preroll" | "recording" | "ending" = "preparing";
let punchFlashTimer = 0;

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
  const pct = `${Math.round(Math.sqrt(barPeak) * 100)}%`;
  $("record-level-bar").style.width = pct;
  $("rec-modal-level-bar").style.width = pct;
  const verdict = LEVEL_TEXT[levelState(textPeak)];
  const text = $("record-level-text");
  text.textContent = verdict.text;
  text.className = verdict.kind ? `derive-status ${verdict.kind}` : "derive-status";
}

function clearLevel(message = ""): void {
  barPeak = textPeak = lastLevelAt = 0;
  $("record-level-bar").style.width = "0";
  $("rec-modal-level-bar").style.width = "0";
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
    $("tab-studio").classList.contains("active") &&
    !$("studio-drawer").hidden &&
    !$("drawer-pane-audio").hidden &&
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
  try {
    if (!navigator.mediaDevices?.getUserMedia) throw new Error("no microphone support");
    const stream = await openMicrophone();
    await refreshMicList(stream);
    if (!recordPaneWanted()) {
      // The tab was left while the browser asked for permission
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
  return session !== null;
}

// ---------- Synced preview (recorded voice + optional karaoke) & slice timeline ----------
function desiredPreviewKaraokeSrc(): string {
  if (studio.karaokeFile) return $("studio-audio").src;
  if (studio.song && studio.song.has_audio) {
    const which = studio.song.has_full_audio && !studio.song.audio_trim_start && !hasPitchShift(studio.pitchSegments) ? "audio-full" : "audio";
    return `/api/songs/${encodeURIComponent(studio.song.id)}/${which}?v=${Math.floor(studio.song.updated_at || 0)}`;
  }
  return $("studio-audio").src;
}

function syncPreviewKaraokeSrc(): void {
  const karaokeEl = $("record-preview-karaoke");
  const next = desiredPreviewKaraokeSrc();
  if (next && syncedKaraokeSrc !== next) {
    syncedKaraokeSrc = next;
    karaokeEl.src = next;
    karaokeEl.volume = 0.55;
    karaokeEl.load();
  } else if (!next && syncedKaraokeSrc) {
    syncedKaraokeSrc = "";
    karaokeEl.pause();
    karaokeEl.removeAttribute("src");
  }
}

function pausePreviewPlayers(): void {
  $("record-preview").pause();
  $("record-preview-karaoke").pause();
}

function hasActiveRecording(): boolean {
  return studio.singerRecorded && !studio.recordingStale && studioHasKaraoke();
}

/** Loads a saved song's studio recording into the preview player when opening an existing song or after a cut */
function syncSavedRecordingPreview(): void {
  const preview = $("record-preview");
  if (!hasActiveRecording()) {
    $("record-preview-box").hidden = true;
    return;
  }
  if (!previewUrl && studio.song?.has_singer && !studio.singerFile) {
    const key = `${studio.song.id}:${studio.song.updated_at || 0}`;
    if (loadedPreviewSongKey !== key) {
      loadedPreviewSongKey = key;
      preview.src = `/api/songs/${encodeURIComponent(studio.song.id)}/singer?v=${Math.floor(studio.song.updated_at || Date.now())}`;
      preview.load();
    }
  }
  const hasPreviewSrc = !!preview.getAttribute("src");
  $("record-preview-box").hidden = !hasPreviewSrc;
  if (hasPreviewSrc) syncPreviewKaraokeSrc();
}

function sliceDuration(): number {
  const karaokeEl = $("record-preview-karaoke");
  if (Number.isFinite(karaokeEl.duration) && karaokeEl.duration > 0) return karaokeEl.duration;
  const studioAudio = $("studio-audio");
  if (Number.isFinite(studioAudio.duration) && studioAudio.duration > 0) return studioAudio.duration;
  const preview = $("record-preview");
  if (Number.isFinite(preview.duration) && preview.duration > 0) return preview.duration;
  return studio.song?.duration ?? NaN;
}

function activePlayerTime(): number {
  const preview = $("record-preview");
  const studioAudio = $("studio-audio");
  if (lastActivePlayer === "studio" && Number.isFinite(studioAudio.currentTime)) return studioAudio.currentTime;
  if (Number.isFinite(preview.currentTime)) return preview.currentTime;
  return studioAudio.currentTime || 0;
}

function updateSlicePlayhead(): void {
  const duration = sliceDuration();
  const head = $("record-slice-playhead");
  if (!Number.isFinite(duration) || duration <= 0) {
    head.style.left = "0%";
    return;
  }
  const pos = Math.max(0, Math.min(1, activePlayerTime() / duration));
  head.style.left = `${(pos * 100).toFixed(2)}%`;
}

function updateSliceUi(): void {
  const canSlice = hasActiveRecording();
  $("record-slice-box").hidden = !canSlice;
  if (!canSlice) return;

  const duration = sliceDuration();
  const known = Number.isFinite(duration) && duration > 0;
  $("btn-slice-start").disabled = !known || session !== null;
  $("btn-slice-end").disabled = !known || session !== null;
  const hasFrom = slice.from !== null;
  $("btn-slice-clear").hidden = !hasFrom;

  const problem = hasFrom && known ? sliceProblem(slice, duration) : "missing";
  $("btn-record-slice").disabled = session !== null || !hasFrom || !known || problem !== null;

  const prerollEl = $("record-slice-preroll");
  const rangeEl = $("record-slice-range");
  const status = $("record-slice-status");
  const shares = known ? sliceShares(slice, duration, PREROLL_SECONDS) : null;
  if (shares) {
    const prerollWidth = Math.max(0, shares.start - shares.prerollStart);
    prerollEl.hidden = prerollWidth <= 0;
    prerollEl.style.left = `${(shares.prerollStart * 100).toFixed(2)}%`;
    prerollEl.style.width = `${(prerollWidth * 100).toFixed(2)}%`;

    rangeEl.hidden = false;
    rangeEl.style.left = `${(shares.start * 100).toFixed(2)}%`;
    rangeEl.style.width = `${(Math.max(0.005, shares.end - shares.start) * 100).toFixed(2)}%`;
    rangeEl.classList.toggle("open-ended", shares.openEnded);

    const fromStr = formatTime(slice.from!);
    if (slice.to !== null) {
      const toStr = formatTime(slice.to);
      const len = slice.to - slice.from!;
      const lenStr = len < 60 ? `${len.toFixed(1)} שניות` : formatClock(len);
      status.textContent = `קטע: ${fromStr} – ${toStr} (${lenStr})`;
      $("record-slice-btn-label").textContent = `הקלט קטע (${fromStr}–${toStr})`;
    } else {
      status.textContent = `קטע: מ-${fromStr} עד עצירה`;
      $("record-slice-btn-label").textContent = `הקלט מ-${fromStr}`;
    }
    status.className = "derive-status ok";
  } else {
    prerollEl.hidden = true;
    rangeEl.hidden = true;
    status.textContent = "";
    status.className = "derive-status";
    $("record-slice-btn-label").textContent = "הקלט קטע";
  }
  updateSlicePlayhead();
}

function setSliceEdge(edge: "from" | "to"): void {
  const duration = sliceDuration();
  if (!Number.isFinite(duration) || duration <= 0) {
    showToast("אורך השיר אינו ידוע עדיין", "error");
    return;
  }
  const pos = Math.round(activePlayerTime() * 10) / 10;
  if (edge === "from") {
    const nextTo = slice.to !== null && slice.to > pos + MIN_SLICE_SECONDS ? slice.to : null;
    const candidate: RecordingSlice = { from: pos, to: nextTo };
    const problem = sliceProblem(candidate, duration);
    if (problem) {
      showToast(problem, "error");
      return;
    }
    slice = candidate;
  } else {
    if (slice.from === null) {
      showToast('קבע קודם את נקודת ההתחלה ("קבע התחלה מכאן")', "error");
      return;
    }
    const candidate: RecordingSlice = { from: slice.from, to: pos };
    const problem = sliceProblem(candidate, duration);
    if (problem) {
      showToast(problem, "error");
      return;
    }
    slice = candidate;
  }
  updateSliceUi();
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
  const trim = studio.recordingTrimSeconds;
  $("record-trim-row").hidden = trim === null || studio.recordingStale || !studio.singerRecorded;
  $("btn-record-undo").hidden = !undoSnapshot || session !== null || studio.recordingStale;
  if (studio.recordingStale && !session) {
    undoSnapshot = null;
    slice = { from: null, to: null };
    $("record-status").textContent = "ההקלטה נעשתה על גרסת קריוקי אחרת. הקלט מחדש.";
    $("record-status").className = "derive-status warn";
  }
  syncSavedRecordingPreview();
  updateSliceUi();
  syncMonitor();
}

function setStatus(text: string, kind: "" | "ok" | "warn" | "error" = ""): void {
  const status = $("record-status");
  status.textContent = text;
  status.className = kind ? `derive-status ${kind}` : "derive-status";
}

function setButton(recording: boolean): void {
  $("btn-record").classList.toggle("recording", recording);
  $("record-label").textContent = recording ? "עצור" : studio.singerRecorded && !studio.recordingStale ? "הקלט הכל מחדש" : "הקלט";
  setIcon($("record-icon"), recording ? "square" : "mic");
}

/** The karaoke version as bytes: the file in memory, else the one saved with the song (its full length one when the saved
 * one was cut to an earlier recording, so a longer recording is possible) */
async function karaokeBytes(): Promise<ArrayBuffer> {
  if (studio.karaokeFile) {
    // During video conversion with a live pitch preview, #studio-audio holds the pitch-shifted blob URL
    const currentSrc = $("studio-audio").src;
    if (hasPitchShift(studio.pitchSegments) && currentSrc) {
      const res = await fetch(currentSrc, { cache: "no-store" });
      if (res.ok) return await res.arrayBuffer();
    }
    return await studio.karaokeFile.arrayBuffer();
  }
  if (studio.song && studio.song.has_audio) {
    // A saved song whose start was cut has its verse times on the cut audio; a pitched song uses /audio (which serves the shifted copy)
    const which = studio.song.has_full_audio && !studio.song.audio_trim_start && !hasPitchShift(studio.pitchSegments) ? "audio-full" : "audio";
    const res = await fetch(`/api/songs/${encodeURIComponent(studio.song.id)}/${which}?v=${Math.floor(studio.song.updated_at || 0)}`, {
      cache: "no-store",
    });
    if (res.ok) return await res.arrayBuffer();
  }
  throw new Error("לא ניתן לקרוא את גרסת הקריוקי");
}

/** Reads the current studio singer recording bytes (from memory or saved on disk) for splicing */
async function existingSingerBytes(): Promise<{ bytes: ArrayBuffer; fileName: string; mime: string }> {
  if (studio.singerFile) {
    return {
      bytes: await studio.singerFile.arrayBuffer(),
      fileName: studio.singerFile.name || "singer-recording.wav",
      mime: studio.singerFile.type || "audio/wav",
    };
  }
  if (studio.song && studio.song.has_singer) {
    const res = await fetch(`/api/songs/${encodeURIComponent(studio.song.id)}/singer?v=${Date.now()}`, { cache: "no-store" });
    if (res.ok) {
      const mime = res.headers.get("Content-Type") || "audio/wav";
      const ext = mime.includes("mpeg") ? "mp3" : "wav";
      const title = $("song-title").value.trim() || "singer";
      return { bytes: await res.arrayBuffer(), fileName: `${title}-recording.${ext}`, mime };
    }
  }
  throw new Error("לא נמצאה הקלטה קודמת לתיקון");
}

function microphoneError(err: unknown): string {
  const name = err instanceof DOMException ? err.name : "";
  if (!navigator.mediaDevices?.getUserMedia) return "הדפדפן לא מאפשר הקלטה בכתובת הזאת (נדרש חיבור מאובטח או localhost)";
  if (name === "NotAllowedError" || name === "SecurityError") return "אין הרשאה להשתמש במיקרופון";
  if (name === "NotFoundError" || name === "OverconstrainedError") return "לא נמצא מיקרופון";
  if (name === "NotReadableError") return "המיקרופון תפוס על ידי תוכנה אחרת";
  return err instanceof Error ? err.message : "ההקלטה נכשלה";
}

// ---------- Focused Recording Overlay / Teleprompter ----------
function renderTeleprompter(targetTime: number | null): void {
  const rawLyrics = $("song-raw-lyrics").value.trim();
  teleprompterVerses = buildTeleprompterVerses(rawLyrics, studio.verses);
  teleprompterLineCount = teleprompterVerses.reduce((sum, v) => sum + v.lines.length, 0);
  activeLineIndex = initialTeleprompterLine(teleprompterVerses, targetTime);

  const container = $("rec-modal-lyrics");
  if (teleprompterVerses.length === 0) {
    setHtml(
      container,
      html`<div class="rec-teleprompter-empty">
        ${icon("music")}
        <p>אין מילים עדיין — אפשר לשיר לפי הקריוקי ולהוסיף את המילים אחר כך.</p>
      </div>`,
    );
    return;
  }

  setHtml(
    container,
    html`${teleprompterVerses.map(
      (v) => html`
        <div class="rec-verse" data-verse-index="${v.index}">
          <div class="rec-verse-head">
            <span class="rec-verse-num">בית ${v.index + 1}</span>
            ${v.startTime !== null ? html`<span class="rec-verse-time">${formatTime(v.startTime)}</span>` : NO_HTML}
          </div>
          <div class="rec-verse-lines">
            ${v.lines.map(
              (line) => html`
                <button type="button" class="rec-line" data-line-index="${line.globalIndex}" dir="${textDirection(line.text)}">
                  <span class="rec-line-marker" aria-hidden="true">${icon("arrow-right")}</span>
                  <span class="rec-line-text">${line.text}</span>
                </button>`,
            )}
          </div>
        </div>`,
    )}`,
  );
  applyActiveLine(false);
  // Center the initial line once the modal is laid out
  requestAnimationFrame(() => {
    const active = container.querySelector<HTMLElement>(".rec-line.is-active");
    active?.scrollIntoView({ block: "center", behavior: "instant" });
  });
}

function applyActiveLine(smooth: boolean): void {
  const container = $("rec-modal-lyrics");
  const lines = container.querySelectorAll<HTMLElement>(".rec-line");
  lines.forEach((el) => {
    const idx = Number(el.dataset.lineIndex);
    el.classList.toggle("is-active", idx === activeLineIndex);
    el.classList.toggle("is-past", idx < activeLineIndex);
  });
  container.querySelectorAll<HTMLElement>(".rec-verse").forEach((vEl) => {
    vEl.classList.toggle("has-active", !!vEl.querySelector(".rec-line.is-active"));
  });
  if (smooth) {
    const active = container.querySelector<HTMLElement>(".rec-line.is-active");
    active?.scrollIntoView({ block: "center", behavior: "smooth" });
  }
}

function setActiveLine(nextIndex: number): void {
  if (teleprompterLineCount === 0) return;
  activeLineIndex = Math.max(0, Math.min(teleprompterLineCount - 1, nextIndex));
  applyActiveLine(true);
}

function setModalPhase(phase: "preparing" | "preroll" | "recording" | "ending"): void {
  const banner = $("rec-modal-banner");
  if (phase !== lastBannerPhase) {
    banner.classList.remove("phase-preparing", "phase-preroll", "phase-recording", "phase-ending");
    banner.classList.add(`phase-${phase}`);
    if (lastBannerPhase === "preroll" && phase === "recording") {
      banner.classList.add("just-punched");
      window.clearTimeout(punchFlashTimer);
      punchFlashTimer = window.setTimeout(() => banner.classList.remove("just-punched"), 550);
    }
    lastBannerPhase = phase;
  }
}

function openRecordModal(sliceTarget: { from: number; to: number | null } | null): void {
  lastBannerPhase = "preparing";
  const banner = $("rec-modal-banner");
  banner.className = "rec-cue-banner phase-preparing";
  $("rec-modal-countdown").hidden = true;
  $("rec-modal-dot").hidden = false;
  $("rec-modal-title").textContent = "מכין מיקרופון וקריוקי…";
  $("rec-modal-sub").textContent = sliceTarget
    ? sliceTarget.to !== null
      ? `תיקון קטע ${formatClock(sliceTarget.from)} – ${formatClock(sliceTarget.to)}`
      : `תיקון קטע מ-${formatClock(sliceTarget.from)}`
    : "הקלטה מלאה על ציר הקריוקי";
  $("rec-modal-progress-bar").style.width = "0%";
  $("rec-modal-level-bar").style.width = "0%";
  $("btn-rec-modal-stop").disabled = true;
  $("rec-modal-stop-label").textContent = "עצור ושמור";
  $("rec-modal-info").textContent = sliceTarget
    ? `הקדמה של עד ${PREROLL_SECONDS} שניות (קריוקי בלבד) לפני תחילת ההקלטה`
    : `ספירה לאחור של ${COUNT_IN_SECONDS} שניות לפני תחילת השיר`;
  renderTeleprompter(sliceTarget ? sliceTarget.from : null);
  $("record-modal").classList.add("active");
}

function closeRecordModal(): void {
  window.clearTimeout(punchFlashTimer);
  $("record-modal").classList.remove("active");
}

function updateModalCue(active: Session): void {
  const now = active.ctx.currentTime;
  const { schedule, punchInAt, audioStartAt, karaokeDuration, sliceCtx } = active;
  const countdownEl = $("rec-modal-countdown");
  const dotEl = $("rec-modal-dot");
  const titleEl = $("rec-modal-title");
  const subEl = $("rec-modal-sub");
  const barEl = $("rec-modal-progress-bar");
  const stopBtn = $("btn-rec-modal-stop");
  const stopLabel = $("rec-modal-stop-label");

  const remainingLead = punchInAt - now;
  if (remainingLead > 0) {
    setModalPhase("preroll");
    const secs = Math.max(1, Math.ceil(remainingLead));
    countdownEl.textContent = String(secs);
    countdownEl.hidden = false;
    dotEl.hidden = true;
    const karaokePlaying = now >= audioStartAt && schedule.prerollAudioSeconds > 0;
    if (sliceCtx && karaokePlaying) {
      titleEl.textContent = "הקדמת קריוקי — התכונן לשיר";
      subEl.textContent =
        schedule.punchEnd !== null
          ? `ההקלטה מתחילה ב-${formatClock(schedule.punchStart)} ומסתיימת ב-${formatClock(schedule.punchEnd)}`
          : `ההקלטה מתחילה ב-${formatClock(schedule.punchStart)} (עצור ידנית בסיום)`;
    } else {
      titleEl.textContent = "מתחילים להקליט בעוד…";
      subEl.textContent = sliceCtx ? `קטע מ-${formatClock(schedule.punchStart)}` : `אורך השיר: ${formatClock(karaokeDuration)}`;
    }
    const share = schedule.totalLeadInSeconds > 0 ? Math.max(0, Math.min(1, remainingLead / schedule.totalLeadInSeconds)) : 0;
    barEl.style.width = `${(share * 100).toFixed(1)}%`;
    stopBtn.disabled = true;
    stopLabel.textContent = "עצור ושמור";
    setStatus(karaokePlaying ? `הקדמה… מתחילים בעוד ${secs}` : `מתחילים בעוד ${secs}…`, "");
    return;
  }

  const recorded = Math.max(0, now - punchInAt);
  const songPos = Math.min(karaokeDuration, schedule.punchStart + recorded);
  stopBtn.disabled = false;
  stopLabel.textContent = "עצור ושמור";

  if (schedule.punchEnd !== null) {
    const remainingSlice = schedule.punchEnd - songPos;
    const sliceLen = Math.max(0.1, schedule.punchEnd - schedule.punchStart);
    const pct = Math.max(0, Math.min(100, (recorded / sliceLen) * 100));
    barEl.style.width = `${pct.toFixed(1)}%`;
    if (remainingSlice > 0 && remainingSlice <= 2) {
      setModalPhase("ending");
      countdownEl.textContent = String(Math.max(1, Math.ceil(remainingSlice)));
      countdownEl.hidden = false;
      dotEl.hidden = true;
      titleEl.textContent = "מסיים את הקטע בעוד…";
    } else {
      setModalPhase("recording");
      countdownEl.hidden = true;
      dotEl.hidden = false;
      titleEl.textContent = "מקליט — שיר עכשיו!";
    }
    subEl.textContent = `${formatClock(songPos)} / ${formatClock(schedule.punchEnd)} (קטע מ-${formatClock(schedule.punchStart)})`;
    setStatus(`מקליט קטע ${formatClock(songPos)} / ${formatClock(schedule.punchEnd)}`, "");
  } else {
    setModalPhase("recording");
    countdownEl.hidden = true;
    dotEl.hidden = false;
    titleEl.textContent = "מקליט — שיר עכשיו!";
    subEl.textContent = sliceCtx
      ? `${formatClock(songPos)} / ${formatClock(karaokeDuration)} (תיקון מ-${formatClock(schedule.punchStart)})`
      : `${formatClock(songPos)} / ${formatClock(karaokeDuration)}`;
    const pct = karaokeDuration > 0 ? Math.max(0, Math.min(100, (songPos / karaokeDuration) * 100)) : 0;
    barEl.style.width = `${pct.toFixed(1)}%`;
    setStatus(`מקליט ${formatClock(songPos)} / ${formatClock(karaokeDuration)}`, "");
  }
}

// ---------- Starting a full or time-slice recording ----------
async function startRecording(sliceTarget: { from: number; to: number | null } | null = null): Promise<void> {
  if (session || !studioHasKaraoke()) return;
  pausePreviewPlayers();
  $("studio-audio").pause();

  $("btn-record").disabled = true;
  $("btn-record-slice").disabled = true;
  stopMonitor(); // the microphone is opened again for the recording
  setStatus("מכין את המיקרופון…");
  openRecordModal(sliceTarget);

  let ctx: AudioContext | null = null;
  let stream: MediaStream | null = null;
  try {
    if (!navigator.mediaDevices?.getUserMedia) throw new Error("no microphone support");
    stream = await openMicrophone();
    ctx = new AudioContext({ latencyHint: "interactive" });
    await ctx.resume();

    // Decode karaoke (and existing recording if we are patching a time slice)
    const karaoke = await ctx.decodeAudioData(await karaokeBytes());
    let sliceCtx: SliceContext | null = null;
    if (sliceTarget) {
      const existingRaw = await existingSingerBytes();
      const existingCopy = existingRaw.bytes.slice(0); // decodeAudioData detaches its buffer
      const decodedExisting = await ctx.decodeAudioData(existingRaw.bytes);
      const existing16k = await resample(decodedExisting.getChannelData(0), decodedExisting.sampleRate, RECORDING_SAMPLE_RATE);
      const previousFile = new File([existingCopy], existingRaw.fileName, { type: existingRaw.mime });
      sliceCtx = { existing16k, previousFile, previousTrimSeconds: studio.recordingTrimSeconds };
    }

    const schedule = sliceSchedule(sliceTarget ? sliceTarget.from : 0, sliceTarget ? sliceTarget.to : null, karaoke.duration, PREROLL_SECONDS);

    const workletUrl = URL.createObjectURL(new Blob([RECORDER_WORKLET_SOURCE], { type: "text/javascript" }));
    try {
      await ctx.audioWorklet.addModule(workletUrl);
    } finally {
      URL.revokeObjectURL(workletUrl);
    }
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

    // Karaoke-only pre-roll starts at `audioStartAt` from `karaokeOffset`; mic capture anchors at `punchInAt`
    const audioStartAt = ctx.currentTime + Math.max(0.08, schedule.silentCountInSeconds);
    const punchInAt = audioStartAt + schedule.prerollAudioSeconds;
    const punchInFrame = Math.round(punchInAt * ctx.sampleRate);

    if (schedule.punchEnd !== null) {
      const playDuration = Math.max(0.1, schedule.punchEnd - schedule.karaokeOffset + 0.35);
      source.start(audioStartAt, schedule.karaokeOffset, playDuration);
    } else {
      source.start(audioStartAt, schedule.karaokeOffset);
    }

    const duration = karaoke.duration;
    const timers: number[] = [];
    let finished = false;
    const finish = (save: boolean) => {
      if (finished) return;
      finished = true;
      timers.forEach((t) => window.clearInterval(t));
      if (session) cancelAnimationFrame(session.rafId);
      try {
        source.onended = null;
        source.stop();
      } catch {
        /* it never started (stopped during count-in) */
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
        closeRecordModal();
        clearLevel();
        setButton(false);
        if (save) {
          if (sliceCtx) void saveSlicePatch(chunks, punchInFrame, latency, rate, duration, schedule, sliceCtx);
          else void saveFullRecording(chunks, punchInFrame, latency, rate, duration);
        } else {
          setStatus("");
          updateRecordingUi();
        }
        syncMonitor();
      }, 120);
    };

    const current: Session = {
      ctx,
      stream,
      node,
      source,
      chunks,
      schedule,
      punchInAt,
      punchInFrame,
      audioStartAt,
      karaokeDuration: duration,
      sliceCtx,
      finish,
      timers,
      rafId: 0,
    };
    session = current;

    // Auto-stop at end of bounded slice (after latency tail) or end of karaoke
    const latencyTailMs = totalLatencySeconds(ctx.outputLatency || ctx.baseLatency, undefined) * 1000 + 180;
    if (schedule.punchEnd !== null) {
      const punchOutAt = punchInAt + (schedule.punchEnd - schedule.punchStart);
      const waitMs = Math.max(0, (punchOutAt - ctx.currentTime) * 1000) + latencyTailMs;
      timers.push(window.setTimeout(() => finish(true), waitMs));
    } else {
      source.onended = () => {
        timers.push(window.setTimeout(() => finish(true), latencyTailMs));
      };
    }

    const tick = () => {
      if (session !== current) return;
      updateModalCue(current);
      current.rafId = requestAnimationFrame(tick);
    };
    updateModalCue(current);
    current.rafId = requestAnimationFrame(tick);

    setButton(true);
    $("btn-record").disabled = false;
  } catch (err) {
    stream?.getTracks().forEach((t) => t.stop());
    if (ctx) void ctx.close();
    session = null;
    closeRecordModal();
    clearLevel();
    const message = microphoneError(err);
    const errName = (err && typeof err === "object" && "name" in err ? String((err as { name?: unknown }).name) : "") || "RecordingError";
    sendTelemetryEvent({
      event_type: "singer_recording",
      action: "error",
      status: "error",
      song_id: studio.song?.id || undefined,
      error_stage: errName,
      error_message: err instanceof Error ? err.message : message,
    });
    setStatus(message, "error");
    showToast(message, "error");
    setButton(false);
    updateRecordingUi();
    syncMonitor();
  }
}

function setPreviewFile(file: File, seekTo?: number): void {
  if (previewUrl) URL.revokeObjectURL(previewUrl);
  previewUrl = URL.createObjectURL(file);
  const preview = $("record-preview");
  preview.src = previewUrl;
  preview.load();
  if (typeof seekTo === "number" && seekTo > 0) {
    preview.addEventListener(
      "loadedmetadata",
      () => {
        preview.currentTime = Math.min(seekTo, preview.duration || seekTo);
        updateSlicePlayhead();
      },
      { once: true },
    );
  }
  $("record-preview-box").hidden = false;
  syncPreviewKaraokeSrc();
}

function updateTrimCheckbox(trim: number | null, maxSeconds: number): void {
  if (trim !== null) {
    $("record-trim-label").textContent =
      `חתוך את השיר לאורך ההקלטה (${formatClock(trim)} מתוך ${formatClock(maxSeconds)}). הגרסה המלאה נשמרת, ואפשר להקליט שוב ארוך יותר.`;
  }
}

/** Puts a full recording on the karaoke timeline, stores it as a 16 kHz WAV and makes it the song's singer version */
async function saveFullRecording(chunks: CapturedChunk[], karaokeStartFrame: number, latencySeconds: number, rate: number, maxSeconds: number): Promise<void> {
  setStatus("שומר את ההקלטה…");
  try {
    const samples = assembleOnKaraokeTimeline(chunks, karaokeStartFrame, latencySeconds * rate, Math.floor(maxSeconds * rate));
    if (samples.length < rate) throw new Error("ההקלטה קצרה מדי");
    const mono = await resample(samples, rate, RECORDING_SAMPLE_RATE);
    const title = $("song-title").value.trim();
    const file = new File([encodeWav(mono, RECORDING_SAMPLE_RATE)], `${title || "singer"}-recording.wav`, { type: "audio/wav" });
    const recSeconds = samples.length / rate;
    const trim = trimSecondsFor(recSeconds, maxSeconds);
    undoSnapshot = null;
    slice = { from: null, to: null };
    setRecordedSinger(file, trim);
    $("record-trim").checked = true; // selected by default
    updateTrimCheckbox(trim, maxSeconds);
    setPreviewFile(file);
    updateRecordingUi();
    setButton(false);
    const latencyMs = Math.round(latencySeconds * 1000);
    sendTelemetryEvent({
      event_type: "singer_recording",
      action: "full",
      status: "ok",
      song_id: studio.song?.id || undefined,
      title: title || studio.song?.title || undefined,
      duration_sec: Math.round(recSeconds * 10) / 10,
      detail: {
        latency_ms: latencyMs,
        latency_capped: latencySeconds >= 0.599,
        auto_trim_sec: trim,
        karaoke_sec: Math.round(maxSeconds * 10) / 10,
      },
    });
    const details = `${formatClock(recSeconds)}, הפרש השהיה ${latencyMs} ms`;
    if (studio.convertingVideoSong) {
      setStatus(`ההקלטה מוכנה (${details}). תישמר בספרייה בסיום ההמרה.`, "ok");
      showToast("ההקלטה מוכנה", "success");
    } else {
      setStatus("שומר את ההקלטה בספרייה…");
      const saved = await saveSongNow();
      if (saved) {
        loadedPreviewSongKey = `${saved.id}:${saved.updated_at || 0}`;
        setStatus(`ההקלטה נשמרה בספרייה (${details}). אפשר להקשיב לה, לתקן קטע, או לתזמן את המילים.`, "ok");
        showToast("ההקלטה נשמרה בספרייה", "success");
      } else {
        setStatus(`ההקלטה מוכנה (${details}), אך השמירה האוטומטית נכשלה — לחץ "שמור בספרייה" כדי לשמור.`, "warn");
      }
    }
  } catch (err) {
    sendTelemetryEvent({
      event_type: "singer_recording",
      action: "full",
      status: "error",
      song_id: studio.song?.id || undefined,
      error_stage: "save_full_recording",
      error_message: (err as Error).message,
    });
    setStatus((err as Error).message, "error");
    showToast((err as Error).message, "error");
    updateRecordingUi();
  }
}

/** Splices a re-recorded time slice into the existing 16 kHz singer WAV, preserving everything outside `[punchStart, patchedEnd]` */
async function saveSlicePatch(
  chunks: CapturedChunk[],
  punchInFrame: number,
  latencySeconds: number,
  rate: number,
  maxSeconds: number,
  schedule: SliceSchedule,
  sliceCtx: SliceContext,
): Promise<void> {
  setStatus("משלב את הקטע בהקלטה…");
  try {
    const maxPatchSeconds = schedule.punchEnd !== null ? schedule.punchEnd - schedule.punchStart : maxSeconds - schedule.punchStart;
    const maxPatchFrames = Math.max(0, Math.round(maxPatchSeconds * rate));
    const patchRaw = assembleOnKaraokeTimeline(chunks, punchInFrame, latencySeconds * rate, maxPatchFrames);
    if (patchRaw.length < Math.round(rate * 0.25)) {
      setStatus("ההקלטה נעצרה לפני נקודת ההתחלה — ההקלטה הקודמת נשמרה ללא שינוי.", "warn");
      showToast("ההקלטה נעצרה מוקדם מדי — ההקלטה הקודמת נשמרה", "info");
      updateRecordingUi();
      return;
    }

    const patch16k = await resample(patchRaw, rate, RECORDING_SAMPLE_RATE);
    const startFrame16k = Math.round(schedule.punchStart * RECORDING_SAMPLE_RATE);
    // Stopping early during a bounded slice only overwrites up to where you actually sang
    const merged16k = spliceRecording(sliceCtx.existing16k, patch16k, startFrame16k, null);
    const title = $("song-title").value.trim();
    const file = new File([encodeWav(merged16k, RECORDING_SAMPLE_RATE)], `${title || "singer"}-recording.wav`, { type: "audio/wav" });
    const mergedSeconds = merged16k.length / RECORDING_SAMPLE_RATE;
    const patchSeconds = patch16k.length / RECORDING_SAMPLE_RATE;
    const patchedEndSeconds = schedule.punchStart + patchSeconds;
    const trim = trimSecondsFor(mergedSeconds, maxSeconds);

    const rangeLabel = `${formatClock(schedule.punchStart)}–${formatClock(patchedEndSeconds)}`;
    undoSnapshot = {
      file: sliceCtx.previousFile,
      trimSeconds: sliceCtx.previousTrimSeconds,
      label: rangeLabel,
    };

    const hadTimedVerses = studio.verses.some(isVerseTimed);
    setPatchedSinger(file, trim);
    updateTrimCheckbox(trim, maxSeconds);
    // Jump preview 2 s before the patched slice so the user can press Play right away to verify the seam
    setPreviewFile(file, Math.max(0, schedule.punchStart - 2));
    updateRecordingUi();
    setButton(false);
    sendTelemetryEvent({
      event_type: "singer_recording",
      action: "slice",
      status: "ok",
      song_id: studio.song?.id || undefined,
      title: title || studio.song?.title || undefined,
      duration_sec: Math.round(patchSeconds * 10) / 10,
      detail: {
        latency_ms: Math.round(latencySeconds * 1000),
        latency_capped: latencySeconds >= 0.599,
        auto_trim_sec: trim,
        merged_sec: Math.round(mergedSeconds * 10) / 10,
      },
    });

    if (studio.convertingVideoSong) {
      setStatus(`הקטע ${rangeLabel} עודכן בהקלטה. יישמר בספרייה בסיום ההמרה.`, "ok");
      showToast(`הקטע ${rangeLabel} עודכן`, "success");
    } else {
      setStatus("שומר את ההקלטה המעודכנת…");
      const saved = await saveSongNow();
      if (saved) {
        loadedPreviewSongKey = `${saved.id}:${saved.updated_at || 0}`;
        const nextHint = hadTimedVerses
          ? "אפשר להאזין, לבטל תיקון, להריץ תזמון אוטומטי מחדש, או לתזמן מחדש רק את הבתים שהשתנו."
          : "אפשר להאזין, לתקן קטע נוסף, או לתזמן את המילים.";
        setStatus(`הקטע ${rangeLabel} עודכן ונשמר בספרייה. ${nextHint}`, "ok");
        showToast(`הקטע ${rangeLabel} הוקלט מחדש ונשמר`, "success");
      } else {
        setStatus(`הקטע ${rangeLabel} עודכן, אך השמירה האוטומטית נכשלה — לחץ "שמור בספרייה".`, "warn");
      }
    }
  } catch (err) {
    setStatus((err as Error).message, "error");
    showToast((err as Error).message, "error");
    updateRecordingUi();
  }
}

async function undoLastPatch(): Promise<void> {
  if (!undoSnapshot || session) return;
  const snap = undoSnapshot;
  undoSnapshot = null;
  pausePreviewPlayers();
  setPatchedSinger(snap.file, snap.trimSeconds);
  setPreviewFile(snap.file);
  updateRecordingUi();
  setStatus("משחזר את ההקלטה הקודמת…");
  const saved = await saveSongNow();
  if (saved) {
    loadedPreviewSongKey = `${saved.id}:${saved.updated_at || 0}`;
    setStatus(`התיקון (${snap.label}) בוטל וההקלטה הקודמת שוחזרה.`, "ok");
    showToast("ההקלטה הקודמת שוחזרה", "info");
  } else {
    setStatus("ההקלטה הקודמת שוחזרה, אך השמירה נכשלה.", "warn");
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
  new MutationObserver(syncMonitor).observe($("studio-drawer"), { attributes: true, attributeFilter: ["hidden"] });
  new MutationObserver(syncMonitor).observe($("drawer-pane-audio"), { attributes: true, attributeFilter: ["hidden"] });
  navigator.mediaDevices?.addEventListener?.("devicechange", () => {
    if (monitor) void refreshMicList(monitor.stream);
  });

  $("btn-record").addEventListener("click", () => {
    if (session) session.finish(true);
    else void startRecording(null);
  });
  $("btn-record-slice").addEventListener("click", () => {
    if (session || slice.from === null) return;
    const problem = sliceProblem(slice, sliceDuration());
    if (problem) {
      showToast(problem, "error");
      return;
    }
    void startRecording({ from: slice.from, to: slice.to });
  });
  $("btn-record-undo").addEventListener("click", () => void undoLastPatch());

  // Slice controls
  $("btn-slice-start").addEventListener("click", () => setSliceEdge("from"));
  $("btn-slice-end").addEventListener("click", () => setSliceEdge("to"));
  $("btn-slice-clear").addEventListener("click", () => {
    slice = { from: null, to: null };
    updateSliceUi();
  });
  $("record-slice-track").addEventListener("click", (e) => {
    const duration = sliceDuration();
    if (!Number.isFinite(duration) || duration <= 0) return;
    const rect = $("record-slice-track").getBoundingClientRect();
    const ratio = Math.max(0, Math.min(1, (e.clientX - rect.left) / rect.width));
    const target = ratio * duration;
    const preview = $("record-preview");
    if (preview.getAttribute("src")) {
      preview.currentTime = Math.min(target, Number.isFinite(preview.duration) ? preview.duration : target);
      lastActivePlayer = "preview";
    } else {
      $("studio-audio").currentTime = target;
      lastActivePlayer = "studio";
    }
    updateSlicePlayhead();
  });

  // Synced karaoke + recorded voice preview
  const preview = $("record-preview");
  const karaokeSync = $("record-preview-karaoke");
  const mixToggle = $("record-preview-mix");
  const studioAudio = $("studio-audio");

  const startKaraokeSync = () => {
    if (!mixToggle.checked) return;
    syncPreviewKaraokeSrc();
    if (!karaokeSync.getAttribute("src")) return;
    if (Math.abs(karaokeSync.currentTime - preview.currentTime) > 0.08) {
      karaokeSync.currentTime = preview.currentTime;
    }
    karaokeSync.playbackRate = preview.playbackRate;
    void karaokeSync.play().catch(() => {
      /* browser autoplay policy or unloaded audio */
    });
  };
  preview.addEventListener("play", () => {
    studioAudio.pause();
    lastActivePlayer = "preview";
    startKaraokeSync();
  });
  preview.addEventListener("pause", () => karaokeSync.pause());
  preview.addEventListener("ended", () => karaokeSync.pause());
  preview.addEventListener("seeked", () => {
    lastActivePlayer = "preview";
    if (karaokeSync.getAttribute("src")) karaokeSync.currentTime = preview.currentTime;
    updateSlicePlayhead();
  });
  preview.addEventListener("ratechange", () => {
    karaokeSync.playbackRate = preview.playbackRate;
  });
  preview.addEventListener("timeupdate", () => {
    if (!preview.paused) lastActivePlayer = "preview";
    if (!preview.paused && mixToggle.checked && karaokeSync.getAttribute("src") && Math.abs(karaokeSync.currentTime - preview.currentTime) > 0.14) {
      karaokeSync.currentTime = preview.currentTime;
    }
    updateSlicePlayhead();
  });
  preview.addEventListener("loadedmetadata", updateSliceUi);
  karaokeSync.addEventListener("loadedmetadata", updateSliceUi);
  mixToggle.addEventListener("change", () => {
    if (preview.paused) return;
    if (mixToggle.checked) startKaraokeSync();
    else karaokeSync.pause();
  });

  studioAudio.addEventListener("play", () => {
    pausePreviewPlayers();
    lastActivePlayer = "studio";
  });
  studioAudio.addEventListener("seeked", () => {
    lastActivePlayer = "studio";
    updateSlicePlayhead();
  });
  studioAudio.addEventListener("timeupdate", () => {
    if (!studioAudio.paused) {
      lastActivePlayer = "studio";
      updateSlicePlayhead();
    }
  });
  studioAudio.addEventListener("loadedmetadata", updateSliceUi);

  // Focused Recording Overlay / Teleprompter interactions
  $("btn-rec-modal-stop").addEventListener("click", () => {
    session?.finish(true);
  });
  $("btn-rec-modal-cancel").addEventListener("click", () => {
    session?.finish(false);
  });
  $("rec-modal-lyrics").addEventListener("click", (e) => {
    const lineEl = (e.target as Element).closest<HTMLElement>(".rec-line");
    if (!lineEl) return;
    setActiveLine(Number(lineEl.dataset.lineIndex));
  });
  document.addEventListener("keydown", (e) => {
    if (!$("record-modal").classList.contains("active")) return;
    if (e.code === "ArrowDown" || e.code === "Space") {
      e.preventDefault();
      e.stopPropagation();
      setActiveLine(activeLineIndex + 1);
    } else if (e.code === "ArrowUp") {
      e.preventDefault();
      e.stopPropagation();
      setActiveLine(activeLineIndex - 1);
    } else if (e.key === "Escape") {
      // Only cancel via Escape during preparing/pre-roll so an active recording is never lost by accident
      if (session && session.ctx.currentTime < session.punchInAt) {
        e.preventDefault();
        session.finish(false);
      }
    }
  });

  updateRecordingUi();
  updateAudioUi();
}

/** Clears any in-memory preview blob so the next updateRecordingUi reloads the cut recording from the server */
export function reloadRecordingPreviewFromServer(): void {
  pausePreviewPlayers();
  if (previewUrl) URL.revokeObjectURL(previewUrl);
  previewUrl = null;
  loadedPreviewSongKey = null;
  syncedKaraokeSrc = "";
}

/** Called when the studio opens another song or starts a new one */
export function resetRecordingUi(): void {
  session?.finish(false);
  closeRecordModal();
  stopMonitor();
  pausePreviewPlayers();
  if (previewUrl) URL.revokeObjectURL(previewUrl);
  previewUrl = null;
  loadedPreviewSongKey = null;
  syncedKaraokeSrc = "";
  slice = { from: null, to: null };
  undoSnapshot = null;
  lastActivePlayer = "preview";
  $("record-preview-box").hidden = true;
  $("record-preview").removeAttribute("src");
  $("record-preview-karaoke").removeAttribute("src");
  $("record-slice-box").hidden = true;
  setStatus("");
  setButton(false);
  updateRecordingUi();
}
