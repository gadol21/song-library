import { errorDetail, sleep } from "./api.ts";
import { clearImportArtistSuggestions } from "./artist-picker.ts";
import { $ } from "./dom.ts";
import { loadSongs } from "./library.ts";
import { switchTab } from "./navigation.ts";
import { hasPitchShift, pitchSegmentsFromSong, songPitchPayload } from "./pitch.ts";
import { studio } from "./state.ts";
import { findVersion, updateAiLyricsButton } from "./studio-ai.ts";
import { setKaraoke, showSourceTab } from "./studio-audio.ts";
import { syncInitialStudioDrawer } from "./studio-drawer.ts";
import { renderStudioHidot } from "./studio-hidot.ts";
import { resetStudioHistory } from "./studio-history.ts";
import { applyPitchNow, updatePitchUi } from "./studio-pitch.ts";
import { updateLivePreview } from "./studio-preview.ts";
import { flushSongSave, resetStudio, setSongSaveStatus, updateStudioDeleteUi } from "./studio-song.ts";
import { showToast } from "./toast.ts";
import type { JobStatus, Song, SongSavePayload } from "./types.ts";

let importBusy = false;
let importTimer: ReturnType<typeof setInterval> | undefined;

function updateImportSearchButton(): void {
  const ready = !!($("import-title").value.trim() && $("import-artist").value.trim());
  $("btn-import-search").disabled = !ready;
  $("import-search-hint").hidden = ready;
}

function openVideoImport(): void {
  if (!importBusy) {
    for (const id of ["import-title", "import-artist", "import-url", "import-request", "import-file"] as const) $(id).value = "";
    clearImportArtistSuggestions();
    showSourceTab("source-import", "file");
    showImportError("");
    updateImportSearchButton();
  }
  $("video-import-modal").classList.add("active");
}

function closeVideoImport(): void {
  if (importBusy) {
    showToast("הייבוא עדיין רץ. אפשר לסגור כשהוא יסתיים.", "info");
    return;
  }
  $("video-import-modal").classList.remove("active");
}

function showImportError(message: string): void {
  const el = $("import-error");
  el.textContent = message;
  el.hidden = !message;
}

function setImportBusy(busy: boolean, text = ""): void {
  importBusy = busy;
  clearInterval(importTimer);
  $("import-progress").hidden = !busy;
  $("import-progress-text").textContent = text;
  for (const id of ["btn-import-file", "btn-import-url", "import-close"] as const) $(id).disabled = busy;
  if (busy) {
    showImportError("");
    const started = Date.now();
    const elapsed = $("import-elapsed");
    elapsed.textContent = "0";
    importTimer = setInterval(() => {
      elapsed.textContent = String(Math.floor((Date.now() - started) / 1000));
    }, 1000);
  } else {
    updateImportSearchButton();
  }
}

// Follows a background job until it is done; resolves to the job's JSON result
async function followImportJob(jobId: string): Promise<Song> {
  for (;;) {
    await sleep(1000);
    const res = await fetch(`/api/jobs/${jobId}`);
    if (!res.ok) throw new Error("הייבוא נכשל");
    const status: JobStatus = await res.json();
    if (status.state === "failed") throw new Error(status.error || "הייבוא נכשל");
    $("import-progress-text").textContent = status.stage || "";
    if (status.state === "done") {
      const result = await fetch(`/api/jobs/${jobId}/result`);
      if (!result.ok) throw new Error("הייבוא נכשל");
      return await result.json();
    }
  }
}

// Imports a video from a file (`file`) or a YouTube link (`url`) and adds it to the library as it is
export async function importVideo({ file = null, url = "" }: { file?: File | null; url?: string }): Promise<void> {
  if (importBusy) return;
  const form = new FormData();
  form.append("title", $("import-title").value.trim());
  form.append("artist", $("import-artist").value.trim());
  if (file) form.append("video_file", file);
  else form.append("url", url);
  $("video-import-modal").classList.add("active");
  setImportBusy(true, file ? "מעלה את הסרטון" : "מתחיל");
  try {
    const res = await fetch("/api/songs/import-video", { method: "POST", body: form });
    if (!res.ok) throw new Error(await errorDetail(res, "הייבוא נכשל"));
    const song = await followImportJob((await res.json()).job_id);
    setImportBusy(false);
    $("video-import-modal").classList.remove("active");
    showToast(`הסרטון "${song.title}" נוסף לספרייה`, "success");
    loadSongs();
  } catch (err) {
    setImportBusy(false);
    showImportError((err as Error).message);
  }
}

export function setupVideoImport(): void {
  $("btn-import-video").addEventListener("click", openVideoImport);
  $("import-close").addEventListener("click", closeVideoImport);
  const modal = $("video-import-modal");
  modal.addEventListener("click", (e) => {
    if (e.target === modal) closeVideoImport();
  });
  $("source-import")
    .querySelectorAll<HTMLElement>(".source-tab")
    .forEach((tab) => {
      tab.addEventListener("click", () => showSourceTab("source-import", tab.dataset.pane!));
    });
  for (const id of ["import-title", "import-artist"] as const) $(id).addEventListener("input", updateImportSearchButton);

  $("btn-import-file").addEventListener("click", () => {
    const file = $("import-file").files![0];
    if (!file) {
      showToast("נא לבחור קובץ וידאו", "error");
      return;
    }
    importVideo({ file });
  });
  const runLink = () => {
    const url = $("import-url").value.trim();
    if (!url) {
      showToast("נא להדביק קישור", "error");
      return;
    }
    importVideo({ url });
  };
  $("btn-import-url").addEventListener("click", runLink);
  $("import-url").addEventListener("keydown", (e) => {
    if (e.key === "Enter") {
      e.preventDefault();
      runLink();
    }
  });
  $("btn-import-search").addEventListener("click", () => findVersion("import"));
  $("import-request").addEventListener("keydown", (e) => {
    if (e.key === "Enter") {
      e.preventDefault();
      if (!$("btn-import-search").disabled) findVersion("import");
    }
  });
  $("btn-cancel-convert").addEventListener("click", () => {
    resetStudio();
    switchTab("library");
  });
}

// Title and artist of an imported video, changed in place (the video itself stays as it is)
export async function editVideoSongDetails(song: Song): Promise<void> {
  const title = prompt("שם השיר:", song.title);
  if (title === null) return;
  const artist = prompt("שם האמן:", song.artist || "");
  if (artist === null) return;
  if (!title.trim()) {
    showToast("נא להזין שם שיר", "error");
    return;
  }
  const payload: SongSavePayload = {
    id: song.id,
    title: title.trim(),
    artist: artist.trim(),
    source: "video",
    duration: song.duration,
    youtube_url: song.youtube_url || undefined,
    ...songPitchPayload(pitchSegmentsFromSong(song)),
    verses: [],
  };
  const form = new FormData();
  form.append("song_json", JSON.stringify(payload));
  try {
    const res = await fetch("/api/songs", { method: "POST", body: form });
    if (!res.ok) throw new Error();
    showToast("הפרטים עודכנו", "success");
    loadSongs();
  } catch (err) {
    showToast("שגיאה בשמירת הפרטים", "error");
  }
}

export function updateConvertBanner(): void {
  $("convert-banner").hidden = !studio.convertingVideoSong;
}

// Opens an imported video in the studio to become a song of this app: the video's sound is the karaoke version, and the
// song is saved under the same name once it has lyrics (the studio asks for the singer version and the lyrics as usual).
// The video is deleted only when that song is saved; until then it stays in the library as it is.
export async function convertVideoSong(song: Song): Promise<void> {
  if (
    !confirm(
      `להמיר את "${song.title}" לגרסה של האפליקציה?\n\nהשמע של הסרטון ישמש כגרסת הקריוקי. בסטודיו תוסיף גרסה עם זמר ומילים ותתזמן אותם. אחרי השמירה הסרטון המקורי יימחק, ובמקומו תהיה הגרסה שלנו (בלי הסרטון). עד השמירה הסרטון נשאר כמו שהוא.`,
    )
  )
    return;
  showToast("מכין את השמע של הסרטון...", "info");
  let file: File;
  try {
    const res = await fetch(`/api/songs/${encodeURIComponent(song.id)}/video-audio`);
    if (!res.ok) throw new Error(await errorDetail(res, "קריאת השמע של הסרטון נכשלה"));
    file = new File([await res.blob()], `${song.title}.mp3`, { type: "audio/mpeg" });
  } catch (err) {
    showToast((err as Error).message, "error");
    return;
  }
  await flushSongSave();
  resetStudio();
  studio.song = song; // the same name: the song saved from the studio takes the video's place
  updateStudioDeleteUi();
  studio.convertingVideoSong = true;
  studio.hidot = JSON.parse(JSON.stringify(song.hidot || []));
  renderStudioHidot();
  studio.audioMode = "two_versions";
  $("song-title").value = song.title || "";
  $("song-artist").value = song.artist || "";
  $("karaoke-url").value = song.youtube_url || "";
  setKaraoke(file, song.youtube_url || null);
  studio.pitchSegments = pitchSegmentsFromSong(song);
  studio.selectedPitchIndex = 0;
  updatePitchUi();
  if (hasPitchShift(studio.pitchSegments)) {
    void applyPitchNow();
  }
  updateAiLyricsButton();
  updateConvertBanner();
  setSongSaveStatus("converting");
  resetStudioHistory();
  syncInitialStudioDrawer();
  updateLivePreview(0);
  switchTab("studio");
  showToast("השמע של הסרטון נטען כגרסת הקריוקי. הוסף גרסה עם זמר ומילים.", "info");
}
