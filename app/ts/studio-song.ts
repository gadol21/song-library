// The song in the studio as a whole: saving it, opening a saved one, starting a new one.
import { errorDetail } from "./api.ts";
import { $ } from "./dom.ts";
import { noColors, validBrightness, validHex } from "./colors.ts";
import { switchTab } from "./navigation.ts";
import { songTheme } from "./songs.ts";
import { studio } from "./state.ts";
import { updateAiLyricsButton } from "./studio-ai.ts";
import { revokeKaraokeUrl, showSourceTab, studioHasKaraoke, studioHasSinger, updateAudioUi } from "./studio-audio.ts";
import { syncFilePicker } from "./studio.ts";
import { resetRecordingUi } from "./studio-recording.ts";
import { clearCut, cutToSave } from "./studio-cut.ts";
import { updateLivePreview } from "./studio-preview.ts";
import { updateSongThemeUi } from "./studio-theme.ts";
import { renderVersesList } from "./studio-verses.ts";
import { showToast } from "./toast.ts";
import type { ColorKey, Song } from "./types.ts";
import { forgetRemovedVerses, syncVersesFromLyrics } from "./verse-sync.ts";
import { firstUntimedVerseIndex, isVerseTimed } from "./verses.ts";
import { refreshTranscriptReview } from "./transcript-review-dialog.ts";
import { updateConvertBanner } from "./video-import.ts";

const COLOR_KEYS: ColorKey[] = ["bg_color", "text_color", "title_color", "glow_color", "light_color"];

/** Checks that the song can be saved; says what is wrong (and returns false) when it cannot */
function songIsReadyToSave(title: string): boolean {
  if (!title) {
    showToast("נא להזין שם שיר", "error");
    return false;
  }
  if (studio.verses.length === 0) {
    showToast("נא לפצל את המילים לבתים", "error");
    return false;
  }
  if (studio.theme === "ai" && !studio.background) {
    showToast("בחרת רקע AI. צור רקע, או בחר עיצוב אחר.", "error");
    return false;
  }
  if (studio.audioMode === "singer_only" && studioHasSinger() && !studioHasKaraoke()) {
    showToast('יש לך גרסת זמר אבל עוד לא נוצרה גרסת קריוקי. לחץ "הסר שירה" בחלק של השמע.', "error");
    return false;
  }
  if (studio.audioMode === "singer_only" && studio.karaokeStale) {
    showToast('גרסת הקריוקי נוצרה מהקלטה קודמת. לחץ "הסר שירה מחדש" לפני השמירה.', "error");
    return false;
  }
  return true;
}

/** Where the karaoke audio is cut when saving: the singer stopped early and the "cut the song" box is ticked */
function trimSecondsToSave(): number | null {
  const seconds = studio.recordingTrimSeconds;
  if (seconds === null || !studio.singerRecorded || studio.recordingStale || !$("record-trim").checked) return null;
  return seconds;
}

/** The song as the studio sends it (what is left undefined is not sent) */
function songToSave(title: string, artist: string, newDuration: number | null): Record<string, unknown> {
  return {
    id: studio.song ? studio.song.id : undefined,
    title,
    artist,
    theme: studio.theme,
    bg_color: studio.colors.bg_color || undefined,
    text_color: studio.colors.text_color || undefined,
    title_color: studio.colors.title_color || undefined,
    text_bg_color: studio.textBg || undefined,
    glow_color: studio.theme === "aurora" ? studio.colors.glow_color || undefined : undefined,
    light_color: studio.theme === "spotlight" ? studio.colors.light_color || undefined : undefined,
    stage_brightness: studio.theme === "spotlight" && studio.brightness !== null ? studio.brightness : undefined,
    background_text_color: studio.theme === "ai" && studio.background && studio.background.textColor ? studio.background.textColor : undefined,
    theme_prompt: $("theme-prompt").value.trim() || undefined,
    youtube_url: studio.youtubeUrl || undefined,
    singer_youtube_url: studio.singerUrl || undefined,
    audio_mode: studio.audioMode,
    karaoke_from_singer: studio.karaokeDerived || undefined,
    singer_recorded: (studio.singerRecorded && !studio.recordingStale) || undefined,
    convert_from_video: studio.convertingVideoSong || undefined,
    duration:
      newDuration !== null && Number.isFinite(newDuration)
        ? newDuration
        : $("studio-audio").duration || (studio.verses[studio.verses.length - 1]?.start_time ?? 0) + 6.0,
    verses: studio.verses,
  };
}

export async function saveCurrentSong(redirect = true): Promise<Song | null> {
  syncVersesFromLyrics(); // apply any edit still waiting for the delay
  const title = $("song-title").value.trim();
  const artist = $("song-artist").value.trim();
  if (!songIsReadyToSave(title)) return null;

  // A cut made by hand wins over the one that follows the recording (the box for that one is off while this one is set)
  const cut = cutToSave();
  const trimSeconds = cut ? null : trimSecondsToSave();
  // Recorded on the full-length version kept beside a cut one, and not cut again: the full one is the song's audio again
  const restoreFull =
    trimSeconds === null &&
    studio.singerRecorded &&
    !studio.recordingStale &&
    !!studio.singerFile &&
    !studio.karaokeFile &&
    !!studio.song?.has_full_audio &&
    !studio.song.audio_trim_start;
  const formData = new FormData();
  const duration = $("studio-audio").duration;
  const rawNewDuration = cut ? (cut.to ?? duration) - cut.from : trimSeconds;
  const newDuration = rawNewDuration !== null && Number.isFinite(rawNewDuration) ? rawNewDuration : null;
  formData.append("song_json", JSON.stringify(songToSave(title, artist, newDuration)));
  if (cut) {
    formData.append("cut_audio_from", String(cut.from));
    if (cut.to !== null) formData.append("cut_audio_to", String(cut.to));
  }
  if (trimSeconds !== null) formData.append("trim_audio_to", String(trimSeconds));
  if (restoreFull) formData.append("restore_full_audio", "1");
  if (studio.karaokeFile) {
    formData.append("audio_file", studio.karaokeFile);
  }
  // The singer version is always kept with the song, so it need not be found again when editing
  if (studio.singerFile) {
    formData.append("singer_file", studio.singerFile);
  }
  if (studio.theme === "ai" && studio.background && studio.background.base64) {
    formData.append("background_png", studio.background.base64);
  }
  if (studio.transcript) {
    formData.append("transcript_json", JSON.stringify(studio.transcript));
  }

  const epoch = studio.epoch;
  showToast("שומר שיר במאגר הקבצים...", "info");
  try {
    const res = await fetch("/api/songs", {
      method: "POST",
      body: formData,
    });
    if (!res.ok) throw new Error(await errorDetail(res, "שגיאה בשמירת השיר"));
    const saved: Song & { background_text_color?: string } = await res.json();
    if (studio.epoch !== epoch) return saved;
    studio.song = saved;
    if (trimSeconds !== null || restoreFull || cut) {
      // The server holds the song's audio now (cut, or the full one again): play that one, not the file in memory
      studio.karaokeFile = null;
      studio.recordingTrimSeconds = null;
      if (cut) {
        // The server moved the verse times with the cut, and cut a recording of the singer the same way
        studio.verses = JSON.parse(JSON.stringify(saved.verses || []));
        studio.nextUntimedIndex = firstUntimedVerseIndex(studio.verses);
        studio.selectedWord = null;
        studio.expandedVerseId = null;
        studio.tapProgress = null;
        if (studio.singerRecorded) studio.singerFile = null;
        clearCut();
        renderVersesList();
        updateLivePreview(0);
      }
      revokeKaraokeUrl();
      const audio = $("studio-audio");
      audio.src = `/api/songs/${encodeURIComponent(saved.id)}/audio?v=${Date.now()}`;
      audio.load();
    }
    if (studio.convertingVideoSong) {
      studio.convertingVideoSong = false; // the video was replaced by this song
      updateConvertBanner();
    }
    if (saved.has_singer) studio.singerFile = null; // stored on the server now
    studio.transcript = null; // stored on the server now
    void refreshTranscriptReview(true);
    updateAudioUi();
    // The picture is on the server now
    studio.background = saved.has_background
      ? { url: `/api/songs/${encodeURIComponent(saved.id)}/background?v=${Date.now()}`, textColor: saved.background_text_color || null }
      : null;
    updateSongThemeUi();
    showToast(`השיר "${saved.title}" נשמר בהצלחה בספרייה!`, "success");
    if (redirect) {
      resetStudio();
      switchTab("library");
    }
    return saved;
  } catch (err) {
    showToast((err as Error).message || "שגיאה בשמירת השיר", "error");
    console.error(err);
    return null;
  }
}

export function loadSongIntoStudio(song: Song & { background_text_color?: string }): void {
  resetStudio();
  studio.song = song;
  studio.youtubeUrl = song.youtube_url || null;
  studio.singerUrl = song.singer_youtube_url || null;
  studio.audioMode = song.audio_mode === "singer_only" ? "singer_only" : "two_versions";
  studio.karaokeDerived = !!song.karaoke_from_singer;
  studio.singerRecorded = !!song.singer_recorded && !!song.has_singer;
  $("karaoke-url").value = studio.youtubeUrl || "";
  $("singer-url").value = studio.singerUrl || "";
  $("song-title").value = song.title || "";
  $("song-artist").value = song.artist || "";
  studio.theme = songTheme(song.theme);
  studio.brightness = validBrightness(song.stage_brightness);
  studio.textBg = validHex(song.text_bg_color);
  for (const key of COLOR_KEYS) {
    studio.colors[key] = validHex(song[key]);
  }
  studio.background = song.has_background
    ? { url: `/api/songs/${encodeURIComponent(song.id)}/background?v=${Math.floor(song.updated_at || 0)}`, textColor: song.background_text_color || null }
    : null;
  $("theme-prompt").value = song.theme_prompt || "";
  updateAiLyricsButton();

  // Join verses into raw text
  const rawText = song.verses.map((v) => v.text).join("\n\n");
  $("song-raw-lyrics").value = rawText;
  updateSongThemeUi();

  studio.verses = JSON.parse(JSON.stringify(song.verses || []));
  studio.nextUntimedIndex = studio.verses.length;
  studio.timingNeeded = !studio.verses.some(isVerseTimed); // a saved song that was timed before stays open
  $("verse-count-badge").innerText = `זוהו ${studio.verses.length} בתים`;
  renderVersesList();

  const audio = $("studio-audio");
  // The version keeps the browser from replaying an earlier copy of the audio after it was changed (cut or replaced)
  audio.src = `/api/songs/${encodeURIComponent(song.id)}/audio?v=${song.updated_at || 0}`;
  audio.load();
  updateAudioUi();
  updateLivePreview(0); // the preview showed the song that was open before

  void refreshTranscriptReview(true);
  switchTab("studio");
  showToast(`נטען השיר: ${song.title}`, "info");
}

export function resetStudio(): void {
  studio.epoch++;
  studio.song = null;
  studio.convertingVideoSong = false;
  updateConvertBanner();
  revokeKaraokeUrl();
  studio.karaokeFile = null;
  studio.singerFile = null;
  studio.youtubeUrl = null;
  studio.singerUrl = null;
  studio.audioMode = "singer_only";
  studio.karaokeDerived = false;
  studio.karaokeStale = false;
  studio.singerRecorded = false;
  studio.recordingStale = false;
  studio.recordingTrimSeconds = null;
  clearCut();
  resetRecordingUi();
  studio.verses = [];
  studio.timingNeeded = true;
  forgetRemovedVerses();
  studio.nextUntimedIndex = 0;
  studio.tapProgress = null;
  studio.expandedVerseId = null;
  studio.selectedWord = null;
  $("song-title").value = "";
  $("song-artist").value = "";
  updateAiLyricsButton();
  $("song-raw-lyrics").value = "";
  for (const id of ["karaoke-file", "singer-file", "karaoke-url", "singer-url", "karaoke-request", "singer-request"] as const) $(id).value = "";
  document.querySelectorAll<HTMLInputElement>(".file-picker input[type=file]").forEach(syncFilePicker);
  showSourceTab("source-karaoke", "file");
  showSourceTab("source-singer", "file");
  studio.theme = "blank";
  studio.colors = noColors();
  studio.textBg = null;
  studio.brightness = null;
  studio.background = null;
  studio.transcript = null;
  $("theme-prompt").value = "";
  updateSongThemeUi();
  $("verse-count-badge").innerText = "זוהו 0 בתים";
  const audio = $("studio-audio");
  audio.pause();
  audio.src = "";
  $("audio-time-display").innerText = "00:00.0 / 00:00.0";
  $("audio-scrubber").value = "0";
  renderVersesList();
  updateLivePreview(0); // empty again, like the verse list
  updateAudioUi();
  void refreshTranscriptReview(true);
}
