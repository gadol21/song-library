import { $ } from "./dom.ts";
import { scaledDurationMs } from "./playback-speed.ts";
import { studio } from "./state.ts";
import { showToast } from "./toast.ts";

// Short-clip playback for the studio's review dialogs ("בדיקת תמלול" and "בדיקת התאמה אוטומטית").
// Plays the singer recording (so the user can hear the actual sung words), shifting timestamps from
// the karaoke timeline back to the singer timeline via offset_seconds (karaoke = singer + offset_seconds).
// Falls back to #studio-audio when no singer recording is available.

export interface ClipPlayOptions {
  /** Shift between singer and karaoke timelines (karaoke = singer + offsetSeconds). Defaults to 0. */
  offsetSeconds?: number;
  /** Seconds to start before `start`. Defaults to 0.15. */
  preRollSeconds?: number;
  /** Minimum clip duration in ms. Defaults to 1200. */
  minDurationMs?: number;
  /** Extra seconds to play after `end`. Defaults to 0.8. */
  postRollSeconds?: number;
  /** Fallback duration in ms when `end` is null or <= `start`. Defaults to 2200. */
  defaultDurationMs?: number;
}

let playTimer: ReturnType<typeof setTimeout> | undefined;
let singerAudio: HTMLAudioElement | null = null;
let singerSource: { file: File | null; url: string; objectUrl: boolean } | null = null;
let cancelPendingPlay: (() => void) | null = null;
let playSeq = 0;

export function stopClipPlayback(): void {
  playSeq++;
  clearTimeout(playTimer);
  cancelPendingPlay?.();
  cancelPendingPlay = null;
  if (singerAudio) singerAudio.pause();
}

export function releaseSingerAudio(): void {
  stopClipPlayback();
  if (singerAudio) {
    singerAudio.removeAttribute("src");
    singerAudio.load();
    singerAudio = null;
  }
  if (singerSource?.objectUrl) URL.revokeObjectURL(singerSource.url);
  singerSource = null;
}

/** Returns a cached <audio> element for the song's singer recording (in-memory file or saved /singer), or null if unavailable */
function ensureSingerAudio(): HTMLAudioElement | null {
  const file = studio.singerFile;
  if (file) {
    if (singerSource?.file === file && singerAudio) return singerAudio;
    releaseSingerAudio();
    const url = URL.createObjectURL(file);
    singerSource = { file, url, objectUrl: true };
    singerAudio = new Audio(url);
    singerAudio.preload = "auto";
    return singerAudio;
  }
  const song = studio.song;
  if (song?.has_singer) {
    const url = `/api/songs/${encodeURIComponent(song.id)}/singer?v=${Math.floor(song.updated_at || 0)}`;
    if (singerSource && !singerSource.objectUrl && singerSource.url === url && singerAudio) return singerAudio;
    releaseSingerAudio();
    singerSource = { file: null, url, objectUrl: false };
    singerAudio = new Audio(url);
    singerAudio.preload = "auto";
    return singerAudio;
  }
  releaseSingerAudio();
  return null;
}

/** Preloads the singer recording (if available) so the first clip plays immediately */
export function preloadSingerAudio(): void {
  ensureSingerAudio();
}

function playElementClip(audio: HTMLAudioElement, start: number, end: number | null, seq: number, opts: ClipPlayOptions): void {
  const preRoll = opts.preRollSeconds ?? 0.15;
  const minDurMs = opts.minDurationMs ?? 1200;
  const postRoll = opts.postRollSeconds ?? 0.8;
  const defaultDurMs = opts.defaultDurationMs ?? 2200;
  const from = Math.max(0, start - preRoll);
  const durMs = end !== null && end > start ? Math.max(minDurMs, (end - start + postRoll) * 1000) : defaultDurMs;

  const startPlaying = () => {
    if (seq !== playSeq) return;
    audio.currentTime = from;
    void audio
      .play()
      .then(() => {
        if (seq !== playSeq) {
          audio.pause();
          return;
        }
        clearTimeout(playTimer);
        playTimer = setTimeout(
          () => {
            if (seq === playSeq) audio.pause();
          },
          scaledDurationMs(durMs, audio.playbackRate),
        );
      })
      .catch(() => undefined);
  };

  if (audio.readyState >= HTMLMediaElement.HAVE_METADATA) {
    startPlaying();
    return;
  }
  const onReady = () => {
    cleanup();
    startPlaying();
  };
  const onError = () => {
    cleanup();
    if (seq === playSeq) showToast("לא ניתן לטעון את גרסת הזמר להשמעה", "error");
  };
  const cleanup = () => {
    audio.removeEventListener("loadedmetadata", onReady);
    audio.removeEventListener("error", onError);
    if (cancelPendingPlay === cleanup) cancelPendingPlay = null;
  };
  cancelPendingPlay = cleanup;
  audio.addEventListener("loadedmetadata", onReady, { once: true });
  audio.addEventListener("error", onError, { once: true });
  audio.load();
}

/** Plays a short clip on the singer version (falling back to #studio-audio when no singer track exists) */
export function playReviewClip(start: number, end: number | null, opts: ClipPlayOptions = {}): void {
  stopClipPlayback();
  const studioAudio = $("studio-audio");
  const singer = ensureSingerAudio();
  const seq = playSeq;
  if (singer) {
    studioAudio.pause();
    const offset = opts.offsetSeconds ?? 0;
    const singerStart = Math.max(0, start - offset);
    const singerEnd = end !== null ? Math.max(0, end - offset) : null;
    playElementClip(singer, singerStart, singerEnd, seq, opts);
    return;
  }
  if (!studioAudio.src) {
    showToast("אין קובץ שמע טעון בנגן", "error");
    return;
  }
  playElementClip(studioAudio, start, end, seq, opts);
}
