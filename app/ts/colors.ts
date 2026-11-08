import type { ColorKey, Song, SongColors } from "./types.ts";

// Colors of a song as it is shown and exported.

/** Default show colors (keep in sync with Theme::default in src/theme.rs) */
export const DEFAULT_PERF_COLORS = {
  bg_color: "#0b1120",
  text_color: "#ffffff",
  title_color: "#38bdf8",
};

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
