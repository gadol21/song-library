import { errorDetail, sendJson, sleep } from "./api.ts";
import { deriveStatus, karaokeSourceStatus, singerSourceStatus, timingHint } from "./audio-status.ts";
import type { AudioFacts } from "./audio-status.ts";
import { $, icon } from "./dom.ts";
import { html, raw, setHtml } from "./html.ts";
import { studio } from "./state.ts";
import { clearTimingVersions, updateAiLyricsButton } from "./studio-ai.ts";
import { clearCut, cutToSave, updateCutUi } from "./studio-cut.ts";
import { updateStudioRailStatus } from "./studio-drawer.ts";
import { recordStudioChange } from "./studio-history.ts";
import { defaultPitchSegments } from "./pitch.ts";
import { resetPitchState, updatePitchUi } from "./studio-pitch.ts";
import { updateRecordingUi } from "./studio-recording.ts";
import { saveCurrentSong, scheduleSongSave } from "./studio-song.ts";
import { loadWaveformForSrc } from "./studio-waveform.ts";
import { showToast } from "./toast.ts";
import { refreshForcedAlignmentReview } from "./forced-alignment-review-dialog.ts";
import { refreshTranscriptReview } from "./transcript-review-dialog.ts";
import type { AudioMode, JobStatus, Song } from "./types.ts";
import { isVerseTimed } from "./verses.ts";

// The song's audio: karaoke + singer versions, or a singer version alone.
// Words are timed from the version with the singer (a transcript says when every word is sung). The karaoke version is
// either its own recording, which the server lines up with the singer version by their music, or is made from the
// singer version by removing the voice, so both share one timeline and nothing needs lining up.

/** words light up this long before the singer starts them (LEAD_SECONDS in word_timing.rs) */
export const WORD_LEAD_SECONDS = 0.2;

/** Which track #studio-audio is currently loaded with */
type PlayingTrack = "none" | "karaoke" | "singer";
let playingTrack: PlayingTrack = "none";
let studioAudioObjectUrl: string | null = null;

function setStudioAudioSrc(src: string, track: PlayingTrack, isObjectUrl = false): void {
  const audio = $("studio-audio");
  if (studioAudioObjectUrl && studioAudioObjectUrl !== src) {
    URL.revokeObjectURL(studioAudioObjectUrl);
    studioAudioObjectUrl = null;
  }
  if (isObjectUrl) studioAudioObjectUrl = src;
  playingTrack = track;
  if (!src) {
    audio.pause();
    audio.removeAttribute("src");
    audio.load();
    $("audio-time-display").innerText = "00:00.0 / 00:00.0";
    $("audio-scrubber").value = "0";
    loadWaveformForSrc("");
    return;
  }
  audio.src = src;
  audio.load();
  loadWaveformForSrc(src, audio);
}

export function resetStudioAudioPlayer(): void {
  setStudioAudioSrc("", "none");
}

export function loadStudioAudioFromUrl(url: string, track: "karaoke" | "singer", isObjectUrl = false): void {
  setStudioAudioSrc(url, track, isObjectUrl);
}

export function studioHasKaraoke(): boolean {
  return !!studio.karaokeFile || !!(studio.song && studio.song.has_audio);
}

export function studioHasSinger(): boolean {
  return !!studio.singerFile || !!(studio.song && studio.song.has_singer);
}

/** True when the studio player plays the singer track (singer_only mode before vocal removal, or when karaoke is stale) */
export function studioPlaysSinger(): boolean {
  return studio.audioMode === "singer_only" && (!studioHasKaraoke() || studio.karaokeStale) && studioHasSinger();
}

/** True when #studio-audio has a playable track (karaoke, or singer in singer_only mode before vocal removal) */
export function studioHasPlayableAudio(): boolean {
  return studioHasKaraoke() || studioPlaysSinger();
}

/** Loads the right audio track for a saved song being opened in the studio */
export function loadStudioAudioForSong(song: Song): void {
  const v = song.updated_at || 0;
  if (studioPlaysSinger() && song.has_singer) {
    setStudioAudioSrc(`/api/songs/${encodeURIComponent(song.id)}/singer?v=${v}`, "singer");
  } else if (song.has_audio) {
    setStudioAudioSrc(`/api/songs/${encodeURIComponent(song.id)}/audio?v=${v}`, "karaoke");
  } else {
    setStudioAudioSrc("", "none");
  }
}

/** Switches #studio-audio when the audio mode changes between singer_only and two_versions */
export function syncStudioAudioForMode(): void {
  const wanted: PlayingTrack = studioPlaysSinger() ? "singer" : studioHasKaraoke() ? "karaoke" : "none";
  if (wanted === playingTrack) return;
  clearCut();
  if (wanted === "singer") {
    if (studio.singerFile) {
      setStudioAudioSrc(URL.createObjectURL(studio.singerFile), "singer", true);
    } else if (studio.song?.has_singer) {
      setStudioAudioSrc(`/api/songs/${encodeURIComponent(studio.song.id)}/singer?v=${studio.song.updated_at || 0}`, "singer");
    }
  } else if (wanted === "karaoke") {
    if (studio.karaokeFile) {
      setStudioAudioSrc(URL.createObjectURL(studio.karaokeFile), "karaoke", true);
    } else if (studio.song?.has_audio) {
      setStudioAudioSrc(`/api/songs/${encodeURIComponent(studio.song.id)}/audio?v=${studio.song.updated_at || 0}`, "karaoke");
    }
  } else {
    setStudioAudioSrc("", "none");
  }
}

/** True when a transcript already exists for the current singer recording (in memory or saved with the song) */
export function studioHasReusableTranscript(): boolean {
  if (studio.transcript) return true;
  if (studio.singerFile || !studio.song?.has_transcript) return false;
  // Cutting a shared-timeline song (studio-recorded singer or singer-only mode) cuts the singer file itself,
  // so its pre-cut transcript no longer matches its audio
  const sharedTimeline = !!(studio.song.singer_recorded || studio.song.karaoke_from_singer || studio.song.audio_mode === "singer_only");
  return !(sharedTimeline && (studio.song.audio_trim_start ?? 0) > 0);
}

// A saved song whose karaoke audio was made from its singer version (older songs did not keep the singer version itself)
function savedKaraokeFromSinger(): boolean {
  return !!(studio.song && studio.song.has_audio && studio.song.karaoke_from_singer && !studio.karaokeFile);
}

function audioFacts(): AudioFacts {
  return {
    mode: studio.audioMode,
    hasKaraoke: studioHasKaraoke(),
    hasSinger: studioHasSinger(),
    karaokeFromUnkeptSinger: savedKaraokeFromSinger(),
    derived: studio.karaokeDerived,
    stale: studio.karaokeStale,
    recorded: studio.singerRecorded,
    recordingStale: studio.recordingStale,
    hasLyrics: !!$("song-raw-lyrics").value.trim(),
    hasTranscript: studioHasReusableTranscript(),
  };
}

function showSourceStatus(el: HTMLElement, status: { text: string; kind: string }): void {
  el.textContent = status.text;
  el.className = `source-status ${status.kind || ""}`.trim();
}

// Brings everything the audio choices control in line with the current state
export function updateAudioUi(): void {
  const singerOnly = studio.audioMode === "singer_only";
  for (const r of document.querySelectorAll<HTMLInputElement>('input[name="audio-mode"]')) r.checked = r.value === studio.audioMode;
  $("source-karaoke").hidden = singerOnly;
  $("derive-box").hidden = !singerOnly;
  $("singer-subtitle").textContent = singerOnly ? "(ממנה ייווצר הקריוקי, והיא משמשת גם לתזמון המילים)" : "(משמשת לתזמון המילים)";

  const facts = audioFacts();
  const saved = studio.song;
  showSourceStatus($("karaoke-status"), karaokeSourceStatus(facts, { fileName: studio.karaokeFile?.name ?? null, saved: !!saved?.has_audio }));
  showSourceStatus($("singer-status"), singerSourceStatus(facts, { fileName: studio.singerFile?.name ?? null, saved: !!saved?.has_singer }));

  // Singer-only: the button that makes the karaoke version, and what it says about the current one
  const button = $("btn-derive-karaoke");
  const status = $("derive-status");
  if (!studio.deriveBusy) {
    button.disabled = !facts.hasSinger;
    setHtml(button, html`${icon("scissors")}<span>${facts.hasKaraoke ? "הסר שירה מחדש" : "הסר שירה"}</span>`);
    const derive = deriveStatus(facts);
    status.textContent = derive.text;
    status.className = derive.kind ? `derive-status ${derive.kind}` : "derive-status";
  }
  updateRecordingUi();
  updateCutUi();
  updatePitchUi();
  updateTimingHint();
  updateTimingLock();
  updateStudioRailStatus();
}

/** Locks (greys out) the timing controls while the words still have to be timed automatically (keeping playback, waveform scrubbing, empty-state lyrics CTA, and tools open) */
export function updateTimingLock(): void {
  const locked = studio.timingNeeded;
  $("studio-daw-shell").classList.toggle("timing-locked", locked);
  $("timing-lock-banner").hidden = !locked;
  $("btn-tap-sync").inert = locked;
  $("verses-list").inert = locked;
  $("timeline-word-strip").inert = locked && studio.verses.length > 0;
}

/** The words need timing again (new song, or the audio they were timed on changed) */
export function requireTiming(): void {
  studio.timingNeeded = true;
  updateTimingLock();
}

// The line next to the automatic-timing button: what it still needs, or that it is ready
export function updateTimingHint(): void {
  const hint = timingHint(audioFacts());
  const element = $("ai-timing-hint");
  element.textContent = hint.text;
  element.className = `ai-timing-hint daw-ai-hint ${hint.kind}`;
  $("btn-ai-timing").title = hint.text || "תמלול גרסת הזמר ותזמון כל מילה בשיר";
}

export function setKaraoke(file: File, url: string | null, derived = false): void {
  studio.karaokeFile = file;
  studio.youtubeUrl = url;
  studio.karaokeDerived = derived;
  studio.karaokeStale = false;
  studio.recordingTrimApplied = null;
  if (!derived) {
    studio.pitchSegments = defaultPitchSegments(0);
    studio.selectedPitchIndex = 0;
    resetPitchState();
    clearCut();
    clearTimingVersions();
    requireTiming();
  }
  // A recording sung along with the earlier karaoke version does not fit this one
  if (studio.singerRecorded && !derived) {
    studio.recordingStale = true;
    studio.recordingTrimSeconds = null;
  }
  setStudioAudioSrc(URL.createObjectURL(file), "karaoke", true);
  updateAudioUi();
  scheduleSongSave(true);
}

function setSinger(file: File, url: string | null, autosave = true): void {
  const hadSinger = studioHasSinger();
  studio.singerFile = file;
  studio.singerUrl = url;
  studio.transcript = null;
  studio.transcriptFresh = false;
  clearTimingVersions();
  requireTiming();
  studio.singerRecorded = false;
  studio.recordingStale = false;
  studio.recordingTrimSeconds = null;
  studio.recordingTrimApplied = null;
  // A karaoke version made from a kept singer recording becomes stale when that singer is replaced.
  // An older library song did not keep its singer version, so choosing the singer version again is taken to be that same recording.
  if (studio.karaokeDerived && (studio.karaokeFile || hadSinger)) studio.karaokeStale = true;
  if (studioPlaysSinger()) {
    clearCut();
    setStudioAudioSrc(URL.createObjectURL(file), "singer", true);
  }
  updateAudioUi();
  void refreshTranscriptReview(true);
  void refreshForcedAlignmentReview(true);
  if (autosave) scheduleSongSave(true);
}

/** The singer version was recorded in the studio, singing along with the karaoke version (one timeline, nothing to line up) */
export function setRecordedSinger(file: File, trimSeconds: number | null): void {
  setSinger(file, null, false);
  studio.singerRecorded = true;
  studio.recordingTrimSeconds = trimSeconds;
  updateAudioUi();
}

/** A slice of the studio recording was re-recorded (or undone): keeps existing verse timings unlocked so the user can either re-time the whole song or just individual verses */
export function setPatchedSinger(file: File, trimSeconds: number | null): void {
  studio.singerFile = file;
  studio.singerUrl = null;
  studio.transcript = null;
  studio.transcriptFresh = false;
  clearTimingVersions();
  if (!studio.verses.some(isVerseTimed)) requireTiming();
  studio.singerRecorded = true;
  studio.recordingStale = false;
  studio.recordingTrimSeconds = trimSeconds;
  updateAudioUi();
  void refreshTranscriptReview(true);
  void refreshForcedAlignmentReview(true);
}

// Downloads the audio of a YouTube (or other video) link as MP3
async function downloadAudioFromUrl(url: string, button: HTMLButtonElement): Promise<{ file: File; title: string; artist: string }> {
  const label = button.innerHTML;
  button.disabled = true;
  setHtml(button, html`<span class="ai-spinner-inline"></span><span>מוריד…</span>`);
  try {
    const res = await sendJson("/api/audio/from-url", "POST", { url });
    if (!res.ok) throw new Error(await errorDetail(res, "ההורדה נכשלה"));
    const title = decodeURIComponent(res.headers.get("X-Audio-Title") || "");
    const artist = decodeURIComponent(res.headers.get("X-Audio-Artist") || "");
    const blob = await res.blob();
    return { file: new File([blob], `${title || "audio"}.mp3`, { type: "audio/mpeg" }), title, artist };
  } finally {
    button.disabled = false;
    setHtml(button, raw(label));
  }
}

// Fill in the details only if the user hasn't typed their own
function fillDetailsIfEmpty(title: string, artist: string): void {
  const titleInput = $("song-title");
  const artistInput = $("song-artist");
  if (title && !titleInput.value.trim()) titleInput.value = title;
  if (artist && !artistInput.value.trim()) artistInput.value = artist;
  updateAiLyricsButton(); // setting a value from code fires no input event
  recordStudioChange();
}

export function showSourceTab(boxId: string, pane: string): void {
  const box = $(boxId);
  box.querySelectorAll<HTMLElement>(".source-tab").forEach((t) => t.classList.toggle("active", t.dataset.pane === pane));
  box.querySelectorAll<HTMLElement>(".source-pane").forEach((p) => {
    p.hidden = p.dataset.pane !== pane;
  });
}

function wireLinkDownload(
  inputId: "karaoke-url" | "singer-url",
  buttonId: "btn-karaoke-url" | "btn-singer-url",
  onDownloaded: (file: File, url: string) => void,
): void {
  const input = $(inputId);
  const button = $(buttonId);
  const run = async () => {
    const url = input.value.trim();
    if (!url) {
      showToast("נא להדביק קישור", "error");
      return;
    }
    try {
      const { file, title, artist } = await downloadAudioFromUrl(url, button);
      fillDetailsIfEmpty(title, artist);
      onDownloaded(file, url);
      showToast(`השמע הורד והומר בהצלחה${title ? `: ${title}` : ""}`, "success");
    } catch (err) {
      showToast((err as Error).message, "error");
    }
  };
  button.addEventListener("click", run);
  input.addEventListener("keydown", (e) => {
    if (e.key === "Enter") {
      e.preventDefault();
      run();
    }
  });
}

export function setupAudioSources(): void {
  for (const radio of document.querySelectorAll<HTMLInputElement>('input[name="audio-mode"]')) {
    radio.addEventListener("change", () => {
      studio.audioMode = radio.value as AudioMode;
      syncStudioAudioForMode();
      updateAudioUi();
      recordStudioChange();
      scheduleSongSave();
    });
  }
  for (const box of document.querySelectorAll<HTMLElement>(".source-box")) {
    box.querySelectorAll<HTMLElement>(".source-tab").forEach((tab) => tab.addEventListener("click", () => showSourceTab(box.id, tab.dataset.pane!)));
  }
  $("karaoke-file").addEventListener("change", (e) => {
    const file = (e.target as HTMLInputElement).files![0];
    if (file) {
      setKaraoke(file, null);
      showToast(`גרסת הקריוקי נטענה: ${file.name}`, "info");
    }
  });
  $("singer-file").addEventListener("change", (e) => {
    const file = (e.target as HTMLInputElement).files![0];
    if (file) {
      setSinger(file, null);
      showToast(`גרסת הזמר נטענה: ${file.name}`, "info");
    }
  });
  wireLinkDownload("karaoke-url", "btn-karaoke-url", (file, url) => setKaraoke(file, url));
  wireLinkDownload("singer-url", "btn-singer-url", (file, url) => setSinger(file, url));
  $("btn-derive-karaoke").addEventListener("click", deriveKaraoke);
}

// The recording with the singer: the one in memory, else the one saved with the song
async function singerBlob(): Promise<Blob | null> {
  if (studio.singerFile) return studio.singerFile;
  if (studio.song && studio.song.has_singer) {
    const res = await fetch(`/api/songs/${encodeURIComponent(studio.song.id)}/singer?v=${Date.now()}`);
    if (res.ok) return await res.blob();
  }
  return null;
}

// Removes the singer's voice from the singer version, in a background job the page follows
async function deriveKaraoke(): Promise<void> {
  if (studio.deriveBusy) return;
  if (!studioHasSinger()) {
    showToast("חסרה גרסה עם זמר", "error");
    return;
  }
  if (studioHasKaraoke() && !studio.karaokeDerived && !confirm("גרסת הקריוקי הקיימת תוחלף בגרסה שתיווצר מגרסת הזמר. להמשיך?")) return;

  // Apply any pending cut before vocal removal so vocals are removed only from the kept portion
  if (cutToSave()) {
    if (studio.convertingVideoSong) {
      showToast('לחץ קודם "החל חיתוך" או בטל את החיתוך לפני הסרת השירה', "error");
      return;
    }
    const saved = await saveCurrentSong(false, { applyCut: true, validate: false });
    if (!saved) return;
  }

  const button = $("btn-derive-karaoke");
  const bar = $("derive-progress-bar");
  const status = $("derive-status");
  studio.deriveBusy = true;
  button.disabled = true;
  updatePitchUi();
  $("derive-progress").hidden = false;
  status.className = "derive-status";
  status.textContent = "מתחיל...";
  bar.className = "progress-bar indeterminate";
  try {
    const singer = await singerBlob();
    if (!singer) throw new Error("לא ניתן לקרוא את גרסת הזמר");
    const form = new FormData();
    form.append("audio", singer, (singer as File).name || "singer.mp3");
    const start = await fetch("/api/audio/remove-vocals", { method: "POST", body: form });
    if (!start.ok) throw new Error(await errorDetail(start, "הסרת השירה נכשלה"));
    const started: { job_id: string } = await start.json();

    for (;;) {
      await sleep(1000);
      const res = await fetch(`/api/jobs/${started.job_id}`);
      if (!res.ok) throw new Error("המשימה אבדה (ייתכן שהשרת הופעל מחדש). נסה שוב.");
      const job: JobStatus = await res.json();
      if (job.state === "failed") throw new Error(job.error || "הסרת השירה נכשלה");
      const percent = job.progress === null ? "" : ` ${Math.round(job.progress * 100)}%`;
      status.textContent = `${job.stage}${percent} · ${job.elapsed_seconds} שניות`;
      if (job.progress === null) {
        bar.className = "progress-bar indeterminate";
      } else {
        bar.className = "progress-bar";
        bar.style.width = `${Math.round(job.progress * 100)}%`;
      }
      if (job.state === "done") break;
    }
    const result = await fetch(`/api/jobs/${started.job_id}/result`);
    if (!result.ok) throw new Error("לא ניתן להוריד את גרסת הקריוקי שנוצרה");
    const title = $("song-title").value.trim();
    setKaraoke(new File([await result.blob()], `${title || "karaoke"}.mp3`, { type: "audio/mpeg" }), null, true);
    showToast("גרסת הקריוקי נוצרה. אפשר להשמיע אותה בנגן", "success");
  } catch (err) {
    status.textContent = (err as Error).message;
    status.className = "derive-status error";
    showToast((err as Error).message, "error");
  } finally {
    studio.deriveBusy = false;
    $("derive-progress").hidden = true;
    const failed = status.classList.contains("error");
    const message = status.textContent;
    updateAudioUi();
    if (failed) {
      status.textContent = message;
      status.className = "derive-status error";
    }
  }
}
