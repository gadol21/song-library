import type { Verse } from "./types.ts";

// Fitting lyrics to a box: the largest font size at which every verse fits (the live stage and the player's fullscreen).

export const FS_LINE_HEIGHT = 1.4;
export const FS_FIT_SAFETY = 0.95;

type MeasuringElement = HTMLElement & { canvas?: HTMLCanvasElement };
let measuringCanvas: HTMLCanvasElement | undefined;

/** Width of each line at 100px in the given element's font, via canvas (handles Hebrew shaping) */
export function measureLinesAt100px(el: MeasuringElement, lines: string[]): number[] {
  const ctx = (measuringCanvas ||= document.createElement("canvas")).getContext("2d")!;
  const style = getComputedStyle(el);
  ctx.font = `${style.fontWeight} 100px ${style.fontFamily}`;
  return lines.map((line) => ctx.measureText(line).width / 100);
}

/** Largest px size at which every block of lines fits a boxW x boxH box */
export function fitFontPx(el: HTMLElement, blocks: string[][], boxW: number, boxH: number, lineHeight: number, maxPx: number): number {
  let size = maxPx;
  blocks.forEach((lines) => {
    if (!lines.length) return;
    const widest = Math.max(...measureLinesAt100px(el, lines));
    if (widest > 0) size = Math.min(size, (boxW * FS_FIT_SAFETY) / widest);
    size = Math.min(size, (boxH * FS_FIT_SAFETY) / (lines.length * lineHeight));
  });
  return Math.floor(size);
}

/** A verse's lines as shown on a stage: trimmed, without the empty ones */
export function stageVerseLines(verse: Pick<Verse, "text">): string[] {
  return (verse.text || "")
    .split("\n")
    .map((l) => l.trim())
    .filter(Boolean);
}
