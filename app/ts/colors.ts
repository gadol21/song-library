import { songTheme } from "./songs.ts";
import type { ColorKey, Song, SongColors, SongTheme } from "./types.ts";

// Colors of a song as it is shown and exported.

/** Default show colors (keep in sync with Theme::default in src/theme.rs) */
export const DEFAULT_PERF_COLORS = {
  bg_color: "#0b1120",
  text_color: "#ffffff",
  title_color: "#38bdf8",
};

/** Default text background color for new songs (keep in sync with DEFAULT_TEXT_BG_COLOR in src/theme.rs) */
export const DEFAULT_TEXT_BG_COLOR = "#ffffff";

/** The color if it is #rrggbb, else null */
export function validHex(value: string | null | undefined): string | null {
  return /^#[0-9a-f]{6}$/i.test(value || "") ? (value as string) : null;
}

/** Relative brightness of #rrggbb, 0 to 1 */
export function colorLuminance(hex: string): number {
  const c = (i: number) => parseInt(hex.slice(i, i + 2), 16) / 255;
  return 0.2126 * c(1) + 0.7152 * c(3) + 0.0722 * c(5);
}

/** The stage color the exports draw: the background color toward black below 100%, toward white above */
export function spotlightStageColor(hex: string, brightness: number): string {
  const [target, t] = brightness <= 100 ? [0, 1 - brightness / 100] : [255, (brightness - 100) / 100];
  const ch = (i: number) => Math.round(parseInt(hex.slice(i, i + 2), 16) * (1 - t!) + target! * t!);
  return `rgb(${ch(1)}, ${ch(3)}, ${ch(5)})`;
}

/** The karaoke highlight color the video will use: the song's own, else gold on light text and crimson on dark text */
export function songHighlightColor(song: Pick<Song, "highlight_color"> | null, textColor: string): string {
  const own = song && song.highlight_color;
  if (typeof own === "string" && /^#[0-9a-fA-F]{6}$/.test(own)) return own;
  return colorLuminance(textColor) * 255 >= 128 ? "#FFD84D" : "#D81B60";
}

/** Show (or, for null, remove) the box behind the text on a stage; the lyrics and header styles read these variables */
export function setTextBackground(el: { style: Pick<CSSStyleDeclaration, "setProperty" | "removeProperty"> }, hex: string | null | undefined): void {
  const color = validHex(hex);
  if (color) {
    el.style.setProperty("--text-bg", color);
    el.style.setProperty("--text-bg-pad", "0.08em 0.4em");
  } else {
    el.style.removeProperty("--text-bg");
    el.style.removeProperty("--text-bg-pad");
  }
}

/** A song's brightness for Spotlight Stage when it is valid (0-200), else null */
export function validBrightness(value: number | null | undefined): number | null {
  return Number.isFinite(value) && (value as number) >= 0 && (value as number) <= 200 ? (value as number) : null;
}

export const noColors = (): SongColors => ({ bg_color: null, text_color: null, title_color: null, glow_color: null, light_color: null });

function hslToRgb(h: number, s: number, l: number): [number, number, number] {
  const c = (1 - Math.abs(2 * l - 1)) * s;
  const x = c * (1 - Math.abs(((h / 60) % 2) - 1));
  const m = l - c / 2;
  let r = 0;
  let g = 0;
  let b = 0;
  if (h < 60) [r, g, b] = [c, x, 0];
  else if (h < 120) [r, g, b] = [x, c, 0];
  else if (h < 180) [r, g, b] = [0, c, x];
  else if (h < 240) [r, g, b] = [0, x, c];
  else if (h < 300) [r, g, b] = [x, 0, c];
  else [r, g, b] = [c, 0, x];
  return [(r + m) * 255, (g + m) * 255, (b + m) * 255];
}

/** A randomized dark #rrggbb color (clearly dark across all hues, rich enough not to be plain black) */
export function randomDarkColor(random: () => number = Math.random): string {
  const h = (((random() % 1) + 1) % 1) * 360;
  const s = 0.25 + random() * 0.55;
  const l = 0.12 + random() * 0.14;
  let [r, g, b] = hslToRgb(h, s, l);
  const lum = (0.2126 * r + 0.7152 * g + 0.0722 * b) / 255;
  if (lum > 0.22) {
    const scale = 0.22 / lum;
    r *= scale;
    g *= scale;
    b *= scale;
  }
  const hex = (n: number) =>
    Math.min(255, Math.max(0, Math.round(n)))
      .toString(16)
      .padStart(2, "0");
  return `#${hex(r)}${hex(g)}${hex(b)}`;
}

/** Starting colors for a new song (or after resetting): a fresh randomized dark lyrics color, other slots unset */
export const defaultSongColors = (random: () => number = Math.random): SongColors => ({
  ...noColors(),
  text_color: randomDarkColor(random),
});

/** A color of the song as it will be exported (the default shows while the song has none of its own) */
export function effectiveColor(colors: SongColors, key: ColorKey): string {
  if (key === "glow_color" || key === "light_color") return colors[key] || effectiveColor(colors, "title_color");
  return colors[key] || DEFAULT_PERF_COLORS[key];
}

/** Spotlight's stage: 45% for light text, 150% for dark text (as the exports do), unless the song says otherwise */
export function effectiveBrightness(colors: SongColors, brightness: number | null): number {
  if (brightness !== null) return brightness;
  return colorLuminance(effectiveColor(colors, "text_color")) >= 0.5 ? 45 : 150;
}

/** Whether a picture made for text of `madeFor` no longer suits the text color now */
export function backgroundIsStale(madeFor: string | null | undefined, textColor: string): boolean {
  return !!madeFor && madeFor.toLowerCase() !== textColor.toLowerCase();
}

export interface StageAppearance {
  theme: SongTheme;
  bg: string;
  text: string;
  title: string;
  glow: string;
  light: string;
  stage: string;
  highlight: string;
  textBg: string | null;
  lightText: boolean;
  backgroundUrl: string | null;
}

/** Resolve a song's complete stage styling (theme, colors, spotlight brightness, highlight, text box, AI background URL) */
export function resolveStageAppearance(
  song: Pick<
    Song,
    | "id"
    | "theme"
    | "bg_color"
    | "text_color"
    | "title_color"
    | "glow_color"
    | "light_color"
    | "highlight_color"
    | "text_bg_color"
    | "stage_brightness"
    | "has_background"
    | "updated_at"
  >,
  fallback: { bg_color: string; text_color: string; title_color: string } = DEFAULT_PERF_COLORS,
): StageAppearance {
  const theme = songTheme(song.theme);
  const bg = validHex(song.bg_color) || fallback.bg_color;
  const text = validHex(song.text_color) || fallback.text_color;
  const title = validHex(song.title_color) || fallback.title_color;
  const lightText = colorLuminance(text) >= 0.5;
  const brightness = validBrightness(song.stage_brightness) ?? (lightText ? 45 : 150);
  const backgroundUrl =
    theme === "ai" && song.has_background && song.id ? `/api/songs/${encodeURIComponent(song.id)}/background?v=${Math.floor(song.updated_at || 0)}` : null;

  return {
    theme,
    bg,
    text,
    title,
    glow: validHex(song.glow_color) || title,
    light: validHex(song.light_color) || title,
    stage: spotlightStageColor(bg, brightness),
    highlight: songHighlightColor(song, text),
    textBg: validHex(song.text_bg_color),
    lightText,
    backgroundUrl,
  };
}
