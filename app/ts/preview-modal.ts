import { DEFAULT_PERF_COLORS, colorLuminance, setTextBackground, songHighlightColor, spotlightStageColor, validBrightness, validHex } from "./colors.ts";
import { $, $one, icon } from "./dom.ts";
import { exportSongPptx, exportSongVideo } from "./exports.ts";
import { FS_LINE_HEIGHT, fitFontPx, stageVerseLines } from "./fit-text.ts";
import { textDirection } from "./format.ts";
import { html, setHtml } from "./html.ts";
import { setupPlaybackSpeed } from "./playback-speed.ts";
import type { SpeedController } from "./playback-speed.ts";
import { buildScrollPlan, createScrollWindowCache, fitScrollFontPx, renderScrollWindow, songLyricsDisplay } from "./scroll-lyrics.ts";
import type { ScrollPlan, ScrollWindowCache } from "./scroll-lyrics.ts";
import { isVideoSong, songTheme } from "./songs.ts";
import { forgetPreviewText, renderWordFill, setPreviewText } from "./studio-preview.ts";
import type { WordFillCache } from "./studio-preview.ts";
import type { Song } from "./types.ts";
import { playingVerseIndex } from "./verses.ts";
import { verseHasWords } from "./words.ts";

// The library's player: a song's lyrics with its audio, or an imported video.

interface ModalPlayer {
  song: Song;
  cache: WordFillCache;
  scrollPlan: ScrollPlan | null;
  scrollCache: ScrollWindowCache;
  frame: number | null;
  /** The font size at which every verse (or scroll line) fits the player (measured once per screen size) */
  fitSize?: number;
}

// The library player's lyrics box shows the song's own colors (as the live stage does); without them, the default panel
let modalPlayer: ModalPlayer | null = null;
let modalSpeed: SpeedController | null = null;

export function setupPreviewModal(): void {
  modalSpeed = setupPlaybackSpeed($("modal-speed"), () => [$("modal-audio"), $("modal-video")]);
  $("modal-close-btn").addEventListener("click", () => {
    const modal = $("preview-modal");
    setModalFullscreen(false);
    modalPlayer = null;
    modal.classList.remove("active");
    const box = $("modal-preview-lyrics");
    box.classList.remove("scroll-lyrics-stage");
    box.parentElement?.classList.remove("has-scroll-lyrics");
    const audio = $("modal-audio");
    audio.pause();
    audio.src = "";
    const video = $("modal-video");
    video.pause();
    video.removeAttribute("src");
    video.load();
  });
  setupModalFullscreen();
}

export function openPreviewModal(song: Song): void {
  const modal = $("preview-modal");
  $("modal-song-title").innerText = song.title;
  $("modal-song-artist").innerText = song.artist || "";
  const audio = $("modal-audio");
  const video = $("modal-video");
  const lyricsBox = $("modal-preview-lyrics");
  lyricsBox.classList.remove("scroll-lyrics-stage");
  lyricsBox.parentElement?.classList.remove("has-scroll-lyrics");
  lyricsBox.style.fontSize = "";
  lyricsBox.innerText = song.verses && song.verses.length > 0 ? song.verses[0]!.text : "(אין מילים שמורות)";
  forgetPreviewText(lyricsBox);
  lyricsBox.setAttribute("dir", song.verses && song.verses.length > 0 && textDirection(song.verses[0]!.text) === "rtl" ? "rtl" : "ltr");
  setModalFullscreenLabel(false);
  modalSpeed?.setSpeed(1);

  // An imported karaoke video is played as the video it is; our songs show their lyrics with the audio
  const videoSong = isVideoSong(song);
  lyricsBox.parentElement!.style.display = videoSong ? "none" : "";
  audio.style.display = videoSong ? "none" : "";
  video.hidden = !videoSong;
  $("modal-export-pptx").onclick = () => exportSongPptx(song.id);
  $("modal-export-video").onclick = () => exportSongVideo(song.id);
  const v = Math.floor(song.updated_at || 0);
  if (videoSong) {
    audio.pause();
    audio.removeAttribute("src");
    video.src = `/api/songs/${encodeURIComponent(song.id)}/video?v=${v}`;
    modal.classList.add("active");
    video.play().catch(() => {});
    return;
  }

  audio.src = `/api/songs/${encodeURIComponent(song.id)}/audio?v=${v}`;
  const scrollPlan = songLyricsDisplay(song.lyrics_display) === "scroll" ? buildScrollPlan(song.verses || []) : null;
  const player: ModalPlayer = {
    song,
    cache: { key: null, els: [] },
    scrollPlan,
    scrollCache: createScrollWindowCache(),
    frame: null,
  };
  modalPlayer = player;
  applyModalColors(song);
  const render = () => renderModalLyrics(audio.currentTime);
  // timeupdate fires only ~4 times a second, so a word's fill is driven by animation frames while playing
  const tick = () => {
    render();
    player.frame = audio.paused ? null : requestAnimationFrame(tick);
  };
  audio.onplay = () => {
    if (player.frame === null) player.frame = requestAnimationFrame(tick);
  };
  audio.ontimeupdate = render;
  audio.onseeked = render;

  modal.classList.add("active");
  render();
  audio.play().catch(() => {});
}

function applyModalColors(song: Song): void {
  const box = $("modal-preview-lyrics");
  const stage = box.parentElement!;
  const bg = validHex(song.bg_color) || DEFAULT_PERF_COLORS.bg_color;
  const text = validHex(song.text_color) || DEFAULT_PERF_COLORS.text_color;
  const title = validHex(song.title_color) || DEFAULT_PERF_COLORS.title_color;
  const lightText = colorLuminance(text) >= 0.5;
  box.style.color = text;
  box.style.textShadow = lightText ? "" : "0 2px 10px rgba(255, 255, 255, 0.7)";
  stage.style.setProperty("--prev-highlight", songHighlightColor(song, text));
  setTextBackground(stage, song.text_bg_color);

  // The song's theme, drawn as the studio's live preview and the exports do (dark text needs its light background)
  const theme = songTheme(song.theme);
  const brightness = validBrightness(song.stage_brightness) ?? (lightText ? 45 : 150);
  stage.classList.remove("theme-aurora", "theme-spotlight", "theme-ai");
  stage.style.backgroundImage = "";
  stage.style.background = theme === "blank" ? bg : "";
  stage.style.setProperty("--prev-bg", bg);
  stage.style.setProperty("--prev-glow", validHex(song.glow_color) || title);
  stage.style.setProperty("--prev-light", validHex(song.light_color) || title);
  stage.style.setProperty("--prev-stage", spotlightStageColor(bg, brightness));
  if (theme === "aurora" || theme === "spotlight") {
    stage.classList.add(`theme-${theme}`);
  } else if (theme === "ai" && song.has_background) {
    stage.classList.add("theme-ai");
    stage.style.backgroundImage = `url("/api/songs/${encodeURIComponent(song.id)}/background?v=${Math.floor(song.updated_at || 0)}")`;
  } else if (theme === "ai") {
    stage.style.background = bg; // no picture yet: the exports fall back to the flat color
  }
}

function renderModalLyrics(curTime: number): void {
  if (!modalPlayer || !modalPlayer.song.verses) return;
  const { song, cache, scrollPlan, scrollCache } = modalPlayer;
  const box = $("modal-preview-lyrics");
  if (scrollPlan) {
    box.classList.add("scroll-lyrics-stage");
    box.parentElement?.classList.add("has-scroll-lyrics");
    fitModalLyrics();
    renderScrollWindow(box, scrollPlan, curTime, scrollCache);
    return;
  }
  const index = playingVerseIndex(song.verses, curTime, () => curTime + 5);
  fitModalLyrics();
  if (index < 0) return;
  const verse = song.verses[index]!;
  box.setAttribute("dir", textDirection(verse.text));
  if (verseHasWords(verse)) {
    renderWordFill(box, verse, curTime, cache);
  } else {
    setPreviewText(box, verse.text);
  }
}

// Fullscreen (and scroll mode in both compact & fullscreen): pick the largest uniform font size that fits the box.
// The size is measured once per screen size (`fitSize` is cleared when that changes).
function fitModalLyrics(): void {
  const box = $("modal-preview-lyrics");
  if (!modalPlayer) {
    box.style.fontSize = "";
    return;
  }
  if (modalPlayer.scrollPlan) {
    if (modalPlayer.fitSize === undefined) {
      const stage = box.parentElement!;
      const w = stage.clientWidth || 480;
      const h = stage.clientHeight || 220;
      modalPlayer.fitSize = fitScrollFontPx(box, modalPlayer.scrollPlan, Math.max(120, w - 32), Math.max(80, h - 24));
    }
    box.style.fontSize = `${modalPlayer.fitSize}px`;
    return;
  }
  if (!isModalFullscreen()) {
    box.style.fontSize = "";
    return;
  }
  if (modalPlayer.fitSize === undefined) {
    const stage = box.parentElement!;
    box.style.fontSize = "";
    modalPlayer.fitSize = Math.max(
      20,
      fitFontPx(
        box,
        modalPlayer.song.verses.map(stageVerseLines),
        (stage.clientWidth - 48) * 0.9,
        stage.clientHeight - 48,
        FS_LINE_HEIGHT,
        stage.clientHeight * 0.25,
      ),
    );
  }
  box.style.fontSize = `${modalPlayer.fitSize}px`;
}

function modalContent(): HTMLElement {
  return $one("#preview-modal .modal-content");
}

function isModalFullscreen(): boolean {
  return modalContent().classList.contains("pm-full");
}

function setModalFullscreenLabel(on: boolean): void {
  setHtml($("modal-fullscreen-btn"), html`${icon("screen")}<span>${on ? "יציאה ממסך מלא" : "מסך מלא"}</span>`);
}

// The player fills the screen: the browser's real fullscreen where allowed, plus a full-window layout that works anyway
function setModalFullscreen(on: boolean): void {
  const content = modalContent();
  if (on === isModalFullscreen()) return;
  content.classList.toggle("pm-full", on);
  setModalFullscreenLabel(on);
  if (on) {
    if (content.requestFullscreen) content.requestFullscreen().catch(() => {});
  } else if (document.fullscreenElement) {
    document.exitFullscreen().catch(() => {});
  }
  if (modalPlayer) {
    modalPlayer.fitSize = undefined;
    renderModalLyrics($("modal-audio").currentTime);
  }
}

function setupModalFullscreen(): void {
  $("modal-fullscreen-btn").addEventListener("click", () => {
    const video = $("modal-video");
    if (!video.hidden) {
      // An imported karaoke video is the picture itself: the video element goes fullscreen with its own controls
      if (video.requestFullscreen) video.requestFullscreen().catch(() => {});
      return;
    }
    setModalFullscreen(!isModalFullscreen());
  });
  // Esc leaves the browser's fullscreen on its own: the layout follows. Without real fullscreen Esc is ours.
  document.addEventListener("fullscreenchange", () => {
    if (!document.fullscreenElement && isModalFullscreen()) setModalFullscreen(false);
  });
  document.addEventListener("keydown", (e) => {
    if (e.key === "Escape" && isModalFullscreen() && !document.fullscreenElement) setModalFullscreen(false);
  });
  window.addEventListener("resize", () => {
    if (!modalPlayer) return;
    if (!isModalFullscreen() && !modalPlayer.scrollPlan) return;
    modalPlayer.fitSize = undefined;
    renderModalLyrics($("modal-audio").currentTime);
  });
}
