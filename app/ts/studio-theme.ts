import { AI_DIALOG_BACKGROUND, renderAiCost, setAiDialogText, showAiError, showAiProgress, showAiResult } from "./ai-dialog.ts";
import { errorDetail, sendJson } from "./api.ts";
import { shouldApplyAutoBackground, shouldAutoGenerateBackground } from "./auto-background.ts";
import {
  DEFAULT_TEXT_BG_COLOR,
  backgroundIsStale,
  colorLuminance,
  defaultSongColors,
  effectiveBrightness as effectiveBrightnessOf,
  effectiveColor as effectiveColorOf,
  setTextBackground,
  songHighlightColor,
  spotlightStageColor,
} from "./colors.ts";
import { $, icon } from "./dom.ts";
import { html, setHtml } from "./html.ts";
import { songLyricsDisplay } from "./scroll-lyrics.ts";
import { songTheme } from "./songs.ts";
import { studio } from "./state.ts";
import { updateStudioRailStatus } from "./studio-drawer.ts";
import { ensureStudioBackgroundCached, recordStudioChange } from "./studio-history.ts";
import { updateLivePreview } from "./studio-preview.ts";
import { scheduleSongSave } from "./studio-song.ts";
import { showToast } from "./toast.ts";
import type { ColorKey, SongTheme } from "./types.ts";

// The song's theme in the studio: the background of its slides and video, and its colors.

// The color settings of a song (studio), with the input of each; which are shown depends on the theme
const SONG_COLOR_INPUTS = {
  bg_color: "song-bg-color",
  text_color: "song-text-color",
  title_color: "song-title-color",
  glow_color: "song-glow-color", // Aurora Glow only; follows the title color until set
  light_color: "song-light-color", // Spotlight Stage only; follows the title color until set
} as const;

const THEME_COLOR_HINTS: Record<SongTheme, string> = {
  blank: "צבעי הרקע, המילים והכותרת של השקופיות והסרטון.",
  aurora: "צבע הרקע הוא בסיס הזוהר, וצבע הזוהר קובע את גווניו. צבע הכותרת הוא צבע הטקסט של הכותרת בלבד.",
  spotlight: "צבע הרקע הוא הבמה, ובהירות הבמה מכהה או מבהירה אותו. צבע האור קובע את גוון הזרקור. על במה בהירה מאוד מומלץ צבע מילים כהה.",
  ai: "הרקע הוא התמונה עצמה. צבע המילים נשלח לבינה המלאכותית כדי שהתמונה תנוגד לו, ולכן בחר אותו לפני יצירת הרקע. צבע הכותרת משפיע על כותרת השיר בלבד.",
};

const COLOR_KEYS = Object.keys(SONG_COLOR_INPUTS) as ColorKey[];

// Tracks automatic and manual AI background generations so stale or cancelled runs never overwrite newer state
let backgroundGenerationSeq = 0;
let autoBackgroundAbort: AbortController | null = null;
let autoBackgroundBusy = false;

// A color of the song as it will be exported (the default shows while the song has none of its own)
function effectiveColor(key: ColorKey): string {
  return effectiveColorOf(studio.colors, key);
}

// The stage color the exports will draw: the background color toward black below 100%, toward white above
function stageColor(): string {
  return spotlightStageColor(effectiveColor("bg_color"), effectiveBrightnessOf(studio.colors, studio.brightness));
}

export function effectiveTextColor(): string {
  return effectiveColor("text_color");
}

// Writing to a color input that is open (the eyedropper sends an input event for every pixel it passes over)
// resets the browser's picker and ends the eyedropper, so only write when the value really differs.
function setColorValue(input: HTMLInputElement, color: string): void {
  if (input.value.toLowerCase() !== color.toLowerCase()) input.value = color;
}

export function updateSongThemeUi(): void {
  for (const key of COLOR_KEYS) {
    setColorValue($(SONG_COLOR_INPUTS[key]), effectiveColor(key));
  }
  // Only the colors that matter for the chosen theme are shown
  for (const field of document.querySelectorAll<HTMLElement>("#color-settings .color-field")) {
    field.hidden = !field.dataset.themes!.split(" ").includes(studio.theme);
  }
  const brightness = effectiveBrightnessOf(studio.colors, studio.brightness);
  $("song-stage-brightness").value = String(brightness);
  $("song-stage-brightness-value").value = `${brightness}%`;
  $("btn-reset-colors").hidden = !(Object.values(studio.colors).some(Boolean) || studio.brightness !== null || studio.textBg !== null);
  $("song-text-bg-on").checked = studio.textBg !== null;
  $("song-text-bg-color").disabled = studio.textBg === null;
  setColorValue($("song-text-bg-color"), studio.textBg ?? DEFAULT_TEXT_BG_COLOR);
  $("color-settings-hint").innerText = THEME_COLOR_HINTS[studio.theme];
  $("song-bg-color-label").innerText = studio.theme === "spotlight" ? "צבע הבמה" : "צבע רקע";
  const warning = $("ai-background-warning");
  const stale = backgroundIsStale(studio.background?.textColor, effectiveTextColor());
  warning.hidden = !stale;
  if (stale) {
    setHtml(
      warning,
      html`${icon("alert")}<span>הרקע נוצר עבור טקסט בצבע <bdi dir="ltr">${studio.background!.textColor}</bdi>. מומלץ ליצור רקע חדש לצבע שנבחר.</span>`,
    );
  }
  for (const radio of document.querySelectorAll<HTMLInputElement>('input[name="song-theme"]')) {
    radio.checked = radio.value === studio.theme;
  }
  for (const radio of document.querySelectorAll<HTMLInputElement>('input[name="song-lyrics-display"]')) {
    radio.checked = radio.value === studio.lyricsDisplay;
  }
  $("theme-card-ai").classList.toggle("is-generating", autoBackgroundBusy);
  $("theme-ai-icon").toggleAttribute("hidden", autoBackgroundBusy);
  $("theme-ai-spinner").hidden = !autoBackgroundBusy;
  $("theme-ai-subtitle").innerText = autoBackgroundBusy ? "יוצר רקע..." : "תמונה שנוצרת לפי השיר";
  $("ai-background-status").hidden = !autoBackgroundBusy;
  $("stage-preview-bg-loading").hidden = !autoBackgroundBusy;
  $("ai-background-box").hidden = studio.theme !== "ai";

  const preview = $("ai-background-preview");
  preview.hidden = !studio.background;
  if (studio.background) preview.src = studio.background.url;
  $("btn-ai-background-icon").toggleAttribute("hidden", autoBackgroundBusy);
  $("btn-ai-background-spinner").hidden = !autoBackgroundBusy;
  $("btn-ai-background-text").innerText = autoBackgroundBusy ? "יוצר רקע..." : studio.background ? "צור רקע חדש" : "צור רקע";

  const ready = !!($("song-title").value.trim() && $("song-raw-lyrics").value.trim());
  $("btn-ai-background").disabled = !ready || autoBackgroundBusy;
  $("btn-ai-background").setAttribute("aria-busy", String(autoBackgroundBusy));
  $("theme-prompt").disabled = autoBackgroundBusy;
  $("ai-background-hint").hidden = ready;

  // The live preview shows the chosen look
  const box = $("stage-preview-box");
  box.classList.remove("theme-aurora", "theme-spotlight", "theme-ai");
  box.style.backgroundImage = "";
  box.style.background = studio.theme === "blank" ? effectiveColor("bg_color") : "";
  box.style.setProperty("--prev-bg", effectiveColor("bg_color"));
  box.style.setProperty("--prev-glow", effectiveColor("glow_color"));
  box.style.setProperty("--prev-light", effectiveColor("light_color"));
  box.style.setProperty("--prev-stage", stageColor());
  const textColor = effectiveColor("text_color");
  box.style.setProperty("--prev-highlight", songHighlightColor(studio.song, textColor));
  $("stage-preview-title").style.color = effectiveColor("title_color");
  const previewText = $("stage-preview-text");
  previewText.style.color = textColor;
  previewText.style.textShadow = colorLuminance(textColor) >= 0.5 ? "" : "0 2px 10px rgba(255, 255, 255, 0.7)";
  setTextBackground(box, studio.textBg);
  if (studio.theme === "aurora" || studio.theme === "spotlight") {
    box.classList.add(`theme-${studio.theme}`);
  } else if (studio.theme === "ai" && studio.background) {
    box.classList.add("theme-ai");
    box.style.backgroundImage = `url("${studio.background.url}")`;
  }
  updateStudioRailStatus();
}

// Picking a color anywhere on the screen. The eyedropper of the native color popup does nothing in the desktop
// window, and neither does the browser's EyeDropper there, so the desktop app answers the color under the mouse
// (`/__desktop/pixel`); the browser uses its EyeDropper.
interface EyeDropperApi {
  open(): Promise<{ sRGBHex: string }>;
}

interface PixelReading {
  color: string | null;
  down: boolean;
  escape: boolean;
}

const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));

async function readPixel(): Promise<PixelReading | null> {
  try {
    const res = await fetch("/__desktop/pixel");
    return res.ok ? ((await res.json()) as PixelReading) : null;
  } catch {
    return null;
  }
}

// Follows the mouse over the whole screen, showing the color under it in the input, until a click (keeps it) or Escape
async function pickFromDesktopScreen(input: HTMLInputElement): Promise<void> {
  const before = input.value;
  const apply = (color: string) => {
    if (color === input.value) return;
    input.value = color;
    input.dispatchEvent(new Event("input", { bubbles: true }));
  };
  // The click on the button itself is still down
  while ((await readPixel())?.down) await sleep(30);
  document.body.classList.add("picking-color");
  try {
    for (;;) {
      const reading = await readPixel();
      if (!reading) return apply(before);
      if (reading.escape) return apply(before);
      if (reading.color) apply(reading.color);
      if (reading.down) return;
      await sleep(40);
    }
  } finally {
    document.body.classList.remove("picking-color");
    // The click that chose the color must not also press something under the mouse
    while ((await readPixel())?.down) await sleep(30);
  }
}

async function pickColor(input: HTMLInputElement): Promise<void> {
  if (window.desktopWindow) return pickFromDesktopScreen(input);
  const EyeDropper = (window as unknown as { EyeDropper?: new () => EyeDropperApi }).EyeDropper;
  if (!EyeDropper) return;
  try {
    const { sRGBHex } = await new EyeDropper().open();
    input.value = sRGBHex;
    input.dispatchEvent(new Event("input", { bubbles: true }));
  } catch {
    // Cancelled with Escape
  }
}

// Put a pipette button after each color input
function addEyedroppers(): void {
  const available = !!window.desktopWindow || "EyeDropper" in window;
  if (!available) return;
  const inputs = [...COLOR_KEYS.map((key) => $(SONG_COLOR_INPUTS[key])), $("song-text-bg-color")];
  for (const input of inputs) {
    const button = document.createElement("button");
    button.type = "button";
    button.className = "eyedropper-btn";
    button.title = "טפטפת: בחירת צבע מהמסך";
    button.setAttribute("aria-label", button.title);
    setHtml(button, icon("pipette"));
    button.addEventListener("click", (e) => {
      e.preventDefault();
      if (!input.disabled) void pickColor(input);
    });
    input.after(button);
  }
}

export function setupSongTheme(): void {
  addEyedroppers();
  for (const radio of document.querySelectorAll<HTMLInputElement>('input[name="song-theme"]')) {
    radio.addEventListener("change", () => {
      studio.theme = songTheme(radio.value);
      if (studio.theme !== "ai") cancelAutoBackground();
      updateSongThemeUi();
      recordStudioChange();
      scheduleSongSave();
    });
  }
  for (const radio of document.querySelectorAll<HTMLInputElement>('input[name="song-lyrics-display"]')) {
    radio.addEventListener("change", () => {
      studio.lyricsDisplay = songLyricsDisplay(radio.value);
      updateSongThemeUi();
      updateLivePreview($("studio-audio").currentTime);
      recordStudioChange();
      scheduleSongSave();
    });
  }
  for (const id of ["song-title", "song-raw-lyrics"] as const) {
    $(id).addEventListener("input", updateSongThemeUi);
  }
  for (const key of COLOR_KEYS) {
    $(SONG_COLOR_INPUTS[key]).addEventListener("input", (e) => {
      studio.colors[key] = (e.target as HTMLInputElement).value;
      updateSongThemeUi();
      recordStudioChange(`color:${key}`);
      scheduleSongSave();
    });
  }
  $("song-text-bg-on").addEventListener("change", (e) => {
    studio.textBg = (e.target as HTMLInputElement).checked ? $("song-text-bg-color").value : null;
    updateSongThemeUi();
    recordStudioChange();
    scheduleSongSave();
  });
  $("song-text-bg-color").addEventListener("input", (e) => {
    studio.textBg = (e.target as HTMLInputElement).value;
    updateSongThemeUi();
    recordStudioChange("color:text_bg");
    scheduleSongSave();
  });
  $("song-stage-brightness").addEventListener("input", (e) => {
    studio.brightness = Number((e.target as HTMLInputElement).value);
    updateSongThemeUi();
    recordStudioChange("stage-brightness");
    scheduleSongSave();
  });
  $("btn-reset-colors").addEventListener("click", () => {
    studio.colors = defaultSongColors();
    studio.textBg = DEFAULT_TEXT_BG_COLOR;
    studio.brightness = null;
    updateSongThemeUi();
    recordStudioChange();
    scheduleSongSave();
  });
  $("btn-ai-background").addEventListener("click", generateBackgroundWithAi);
  $("theme-prompt").addEventListener("keydown", (e) => {
    if (e.key === "Enter") {
      e.preventDefault();
      if (!$("btn-ai-background").disabled) generateBackgroundWithAi();
    }
  });
  updateSongThemeUi();
}

/** Aborts any in-flight automatic background generation (e.g. on studio reset or switching to a non-AI theme) */
export function cancelAutoBackground(): void {
  backgroundGenerationSeq++;
  if (autoBackgroundAbort) {
    autoBackgroundAbort.abort();
    autoBackgroundAbort = null;
  }
  if (autoBackgroundBusy) {
    autoBackgroundBusy = false;
    updateSongThemeUi();
  }
}

/**
 * Kicks off AI background generation from the song's lyrics in the background without opening the AI modal.
 * Returns true if generation started.
 */
export function maybeAutoGenerateBackground(params: { title: string; artist: string; lyrics: string }): boolean {
  const title = params.title.trim();
  const artist = params.artist.trim();
  const lyrics = params.lyrics.trim();
  if (!shouldAutoGenerateBackground({ title, lyrics, theme: studio.theme, hasBackground: !!studio.background })) {
    return false;
  }

  cancelAutoBackground();
  const seq = ++backgroundGenerationSeq;
  const controller = new AbortController();
  autoBackgroundAbort = controller;
  autoBackgroundBusy = true;
  const textColor = effectiveTextColor();
  const prompt = $("theme-prompt").value.trim();
  updateSongThemeUi();

  void (async () => {
    try {
      const res = await sendJson("/api/ai/generate-background", "POST", { title, artist, lyrics, prompt, text_color: textColor }, controller.signal);
      if (!res.ok) throw new Error(await errorDetail(res, "יצירת הרקע נכשלה"));
      const data = await res.json();
      if (seq !== backgroundGenerationSeq || controller.signal.aborted) return;

      autoBackgroundAbort = null;
      autoBackgroundBusy = false;
      if (shouldApplyAutoBackground({ theme: studio.theme, hasBackground: !!studio.background })) {
        const mimeType = data.mime_type || "image/png";
        studio.theme = "ai";
        studio.background = { url: `data:${mimeType};base64,${data.png_base64}`, base64: data.png_base64, mimeType, textColor };
        updateSongThemeUi();
        recordStudioChange();
        scheduleSongSave(true);
        showToast("נוצר רקע מותאם למילים", "success");
      } else {
        updateSongThemeUi();
      }
    } catch (err) {
      if (seq !== backgroundGenerationSeq || controller.signal.aborted) return;
      autoBackgroundAbort = null;
      autoBackgroundBusy = false;
      updateSongThemeUi();
      const message = err instanceof Error && err.message ? err.message : "יצירת הרקע נכשלה";
      showToast(`יצירת הרקע האוטומטית נכשלה: ${message}`, "error");
    }
  })();

  return true;
}

async function generateBackgroundWithAi(): Promise<void> {
  if (autoBackgroundBusy) return;
  const title = $("song-title").value.trim();
  const artist = $("song-artist").value.trim();
  const lyrics = $("song-raw-lyrics").value.trim();
  if (!title || !lyrics) return;

  const seq = ++backgroundGenerationSeq;
  const textColor = effectiveTextColor();
  // Snapshot any existing server-stored background bytes before the new image overwrites disk
  const cacheExisting = ensureStudioBackgroundCached(studio.background);

  setAiDialogText(AI_DIALOG_BACKGROUND);
  showAiProgress(`יוצר רקע לשיר "${title}"...`);
  try {
    const res = await sendJson("/api/ai/generate-background", "POST", {
      title,
      artist,
      lyrics,
      prompt: $("theme-prompt").value.trim(),
      text_color: textColor,
    });
    if (!res.ok) throw new Error(await errorDetail(res, "יצירת הרקע נכשלה"));
    const data = await res.json();
    await cacheExisting;
    if (seq !== backgroundGenerationSeq) return;

    const mimeType = data.mime_type || "image/png";
    studio.background = { url: `data:${mimeType};base64,${data.png_base64}`, base64: data.png_base64, mimeType, textColor };
    updateSongThemeUi();
    recordStudioChange();
    scheduleSongSave(true);
    showAiResult(html`
      <p class="result-status success">${icon("check-circle")} הרקע נוצר</p>
      <img src="${studio.background.url}" alt="" class="ai-result-image">
      <p class="ai-note">הרקע נשמר אוטומטית עם השיר. לא אהבת? אפשר ליצור שוב.</p>
      ${renderAiCost(data.cost)}
    `);
  } catch (err) {
    if (seq !== backgroundGenerationSeq) return;
    showAiError(err);
  }
}
