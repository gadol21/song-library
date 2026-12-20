// Step-Up Scrolling Window timeline & DOM renderer, mirroring src/scroll.rs so the Studio preview,
// Library player, Live Stage, MP4 video, and PowerPoint all follow the exact same choreography.

import { fitFontPx } from "./fit-text.ts";
import { textDirection } from "./format.ts";
import { SafeHtml, html, joinHtml, setHtml } from "./html.ts";
import type { Line, LyricsDisplay, Verse, Word, WordRef } from "./types.ts";
import { isVerseTimed } from "./verses.ts";
import { verseHasWords, wordFill } from "./words.ts";

export const STEP_LEAD_SECONDS = 3.0;
export const STEP_AFTER_END = 0.12;
export const STEP_SLIDE_DUR = 0.36;
export const STEP_MIN_DUR = 0.14;
const STEP_LAND_BUFFER = 0.04;
const STEP_MIN_WORD_FRAC = 0.4;
const STEP_MIN_WORD_CAP = 0.3;
const STEP_MIN_ANIM_DUR = 0.08;

export function songLyricsDisplay(value: string | null | undefined): LyricsDisplay {
  return value === "verse" ? "verse" : "scroll";
}

export interface ScrollLine {
  index: number;
  verseId: number;
  verseIndex: number;
  verseTotal: number;
  lineInVerse: number;
  text: string;
  words: Word[];
  start: number;
  end: number;
}

export interface ScrollStep {
  fromIndex: number;
  slideStart: number;
  slideDur: number;
}

export interface ScrollPlan {
  lines: ScrollLine[];
  steps: ScrollStep[];
  windowAppears: number;
}

export function easeInOutCubic(x: number): number {
  const u = Math.max(0, Math.min(1, x));
  return u < 0.5 ? 4 * u * u * u : 1 - Math.pow(-2 * u + 2, 3) / 2;
}

function verseTextLines(verse: Verse): string[] {
  return (verse.text || "")
    .trim()
    .split("\n")
    .map((l) => l.trim())
    .filter((l) => l.length > 0);
}

function sameWords(a: string, b: string): boolean {
  const aw = a.trim().split(/\s+/).filter(Boolean);
  const bw = b.trim().split(/\s+/).filter(Boolean);
  return aw.length === bw.length && aw.every((w, i) => w === bw[i]);
}

function verseMatchingLines(verse: Verse): Line[] | null {
  if (!verse.lines || verse.lines.length === 0) return null;
  const shown = verseTextLines(verse);
  if (verse.lines.length !== shown.length) return null;
  let prevStart = -Infinity;
  const out: Line[] = [];
  for (let i = 0; i < shown.length; i++) {
    const line = verse.lines[i]!;
    const text = shown[i]!;
    if (!sameWords(line.text || "", text)) return null;
    if (verseHasWords(verse) && line.words && line.words.length > 0) {
      const ws: Word[] = [];
      for (const w of line.words) {
        if (typeof w.start_time !== "number" || w.start_time < prevStart) return null;
        prevStart = w.start_time;
        const end = typeof w.end_time === "number" ? Math.max(w.end_time, w.start_time) : w.start_time;
        ws.push({ text: w.text, start_time: w.start_time, end_time: end });
      }
      out.push({ text, start_time: ws[0]!.start_time, end_time: ws[ws.length - 1]!.end_time, words: ws });
    } else if (typeof line.start_time === "number" && line.start_time >= prevStart) {
      prevStart = line.start_time;
      const end = typeof line.end_time === "number" ? Math.max(line.end_time, line.start_time) : line.start_time;
      out.push({ text, start_time: line.start_time, end_time: end, words: [{ text, start_time: line.start_time, end_time: end }] });
    } else {
      return null;
    }
  }
  return out;
}

/**
 * Builds the flat Step-Up Scrolling Window plan from a song's verses (mirrors `src/scroll.rs::build_scroll_plan`).
 * Returns null if no timed verse has usable per-line/word timing (callers fall back to verse-by-verse display).
 */
export function buildScrollPlan(verses: Verse[]): ScrollPlan | null {
  const timed = verses.filter(isVerseTimed).sort((a, b) => a.start_time! - b.start_time!);
  if (timed.length === 0) return null;

  const verseTotal = timed.length;
  let anyRealLineTiming = false;
  const lines: ScrollLine[] = [];
  let prevStart = 0;

  for (let vi = 0; vi < timed.length; vi++) {
    const v = timed[vi]!;
    const matched = verseMatchingLines(v);
    if (matched) {
      anyRealLineTiming = true;
      for (let li = 0; li < matched.length; li++) {
        const ml = matched[li]!;
        const words = ml.words.map((w) => {
          const s = Math.max(w.start_time, prevStart);
          const e = Math.max(w.end_time, s);
          return { text: w.text, start_time: s, end_time: e };
        });
        const start = words[0]?.start_time ?? Math.max(ml.start_time, prevStart);
        const end = Math.max(words[words.length - 1]?.end_time ?? ml.end_time, start);
        prevStart = start;
        lines.push({
          index: lines.length,
          verseId: v.id,
          verseIndex: vi,
          verseTotal,
          lineInVerse: li,
          text: ml.text,
          words,
          start,
          end,
        });
      }
    } else {
      const textLines = verseTextLines(v);
      if (textLines.length === 0) continue;
      const vStart = Math.max(v.start_time!, prevStart);
      const nextVerse = timed[vi + 1];
      const fallbackEnd = nextVerse ? Math.max(nextVerse.start_time! - 0.2, vStart + 1.0) : vStart + 5.0;
      const vEnd = Math.max(v.end_time && v.end_time > vStart ? v.end_time : fallbackEnd, vStart + 0.5);
      const slice = (vEnd - vStart) / textLines.length;
      for (let li = 0; li < textLines.length; li++) {
        const start = Math.max(vStart + li * slice, prevStart);
        const end = Math.max(vStart + (li + 1) * slice, start);
        prevStart = start;
        lines.push({
          index: lines.length,
          verseId: v.id,
          verseIndex: vi,
          verseTotal,
          lineInVerse: li,
          text: textLines[li]!,
          words: [],
          start,
          end,
        });
      }
    }
  }

  if (!anyRealLineTiming || lines.length === 0) return null;

  const steps: ScrollStep[] = [];
  let prevSlideEnd = 0;
  for (let i = 0; i < lines.length - 1; i++) {
    const curLine = lines[i]!;
    const curEnd = curLine.end;
    const nextStart = lines[i + 1]!.start;
    const explicitGap = Math.max(0, nextStart - curEnd);

    let slideStart: number;
    let slideDur: number;
    if (explicitGap >= STEP_MIN_DUR + STEP_LAND_BUFFER) {
      const extra = Math.max(0, explicitGap - STEP_SLIDE_DUR - STEP_LAND_BUFFER);
      slideStart = Math.max(curEnd + Math.min(STEP_AFTER_END, extra), prevSlideEnd);
      const avail = Math.max(0, nextStart - slideStart - STEP_LAND_BUFFER);
      slideDur = Math.min(STEP_SLIDE_DUR, avail);
    } else {
      const lastWord = curLine.words[curLine.words.length - 1];
      const lastWordStart = Math.max(lastWord ? lastWord.start_time : curLine.start, prevSlideEnd);
      const tailSpan = Math.max(0, nextStart - lastWordStart);
      const landBuf = Math.min(STEP_LAND_BUFFER, tailSpan * 0.12);
      const keepWord = Math.min(tailSpan * STEP_MIN_WORD_FRAC, STEP_MIN_WORD_CAP);
      const latestStart = Math.max(nextStart - landBuf, prevSlideEnd);
      const desiredStart = Math.max(Math.min(Math.max(nextStart - landBuf - STEP_SLIDE_DUR, lastWordStart + keepWord), latestStart), prevSlideEnd);
      const avail = Math.max(0, nextStart - desiredStart - landBuf);
      if (avail >= STEP_MIN_ANIM_DUR) {
        slideStart = desiredStart;
        slideDur = Math.min(STEP_SLIDE_DUR, avail);
      } else {
        slideStart = Math.max(Math.min(curEnd, nextStart), prevSlideEnd);
        slideDur = 0;
      }
    }

    if (slideDur > 0) {
      const lastWord = curLine.words[curLine.words.length - 1];
      if (lastWord && lastWord.end_time > slideStart) {
        lastWord.end_time = Math.max(slideStart, lastWord.start_time);
      }
      if (curLine.end > slideStart) {
        curLine.end = Math.max(slideStart, curLine.start);
      }
    }

    prevSlideEnd = slideStart + slideDur;
    steps.push({ fromIndex: i, slideStart, slideDur });
  }

  const windowAppears = Math.max(0, lines[0]!.start - STEP_LEAD_SECONDS);
  return { lines, steps, windowAppears };
}

export interface ScrollPosition {
  position: number;
  activeStep: number;
  inTransition: boolean;
}

export function scrollPositionAt(plan: ScrollPlan, curTime: number): ScrollPosition {
  if (plan.steps.length === 0) return { position: 0, activeStep: 0, inTransition: false };
  // Binary search for first step with slideStart > curTime
  let lo = 0;
  let hi = plan.steps.length;
  while (lo < hi) {
    const mid = (lo + hi) >> 1;
    if (plan.steps[mid]!.slideStart <= curTime) lo = mid + 1;
    else hi = mid;
  }
  if (lo === 0) return { position: 0, activeStep: 0, inTransition: false };
  const s = plan.steps[lo - 1]!;
  if (s.slideDur > 1e-6 && curTime < s.slideStart + s.slideDur) {
    const u = (curTime - s.slideStart) / s.slideDur;
    return { position: s.fromIndex + easeInOutCubic(u), activeStep: s.fromIndex, inTransition: true };
  }
  const target = s.fromIndex + 1;
  return { position: target, activeStep: target, inTransition: false };
}

/** Lane visual styling (opacity & scale) as a function of `rel = line.index - position`, matching video.rs. */
export function scrollLaneStyle(rel: number): { opacity: number; scale: number } {
  if (rel < -1.5 || rel > 2.6) return { opacity: 0, scale: 0.84 };
  if (rel < -0.5) {
    const fade = Math.max(0, Math.min(1, 1 - (-rel - 1) / 0.5));
    return { opacity: 0.36 * fade, scale: 0.86 };
  }
  if (rel <= 0.5) {
    const dist = Math.abs(rel);
    return { opacity: 1.0 - dist * 0.22, scale: 1.06 - dist * 0.14 };
  }
  if (rel <= 1.5) {
    const u = rel - 0.5;
    return { opacity: 0.86 - u * 0.14, scale: 0.94 - u * 0.04 };
  }
  const fade = Math.max(0, Math.min(1, 1 - (rel - 2) / 0.6));
  return { opacity: 0.44 * fade, scale: 0.86 };
}

// ==================== DOM RENDERER FOR STAGE & PREVIEWS ====================

export interface ScrollWindowCache {
  key: string | null;
  plan: ScrollPlan | null;
  lineEls: HTMLElement[];
  wordEls: HTMLElement[][];
}

export function createScrollWindowCache(): ScrollWindowCache {
  return { key: null, plan: null, lineEls: [], wordEls: [] };
}

export function resetScrollWindowCache(cache: ScrollWindowCache): void {
  cache.key = null;
  cache.plan = null;
  cache.lineEls = [];
  cache.wordEls = [];
}

function scrollLineWordsHtml(line: ScrollLine): SafeHtml {
  if (line.words.length === 0) return html`${line.text}`;
  const text = line.text || "";
  let pos = 0;
  return joinHtml(
    line.words.map((w) => {
      let gap = "";
      while (pos < text.length && /\s/.test(text[pos]!)) {
        gap = " ";
        pos++;
      }
      pos += w.text.length;
      return html`${gap}<span class="pw">${w.text}</span>`;
    }),
  );
}

function planCacheKey(plan: ScrollPlan): string {
  return plan.lines
    .map((l) => `${l.verseId}:${l.lineInVerse}:${l.text}:${l.words.map((w) => `${w.text}@${w.start_time}-${w.end_time}`).join("\0")}`)
    .join("\n");
}

export interface RenderScrollOptions {
  /** Returns true when a word is currently selected in the Studio word editor */
  isEditing?: (verseId: number, ref: WordRef) => boolean;
  /** Returns true when a word is still awaiting manual tap timing */
  isUntapped?: (verseId: number, ref: WordRef) => boolean;
}

/**
 * Renders the Step-Up Scrolling Window inside `container` (an element with `.scroll-lyrics-stage`)
 * and returns the active `ScrollLine` so callers can update verse progress headers.
 */
export function renderScrollWindow(
  container: HTMLElement,
  plan: ScrollPlan,
  curTime: number,
  cache: ScrollWindowCache,
  options?: RenderScrollOptions,
): ScrollLine {
  const key = planCacheKey(plan);
  if (cache.key !== key || cache.lineEls.length !== plan.lines.length || !container.querySelector(".scroll-lyrics-track")) {
    const linesHtml = joinHtml(plan.lines.map((l) => html`<div class="scroll-line" dir="${textDirection(l.text)}">${scrollLineWordsHtml(l)}</div>`));
    setHtml(container, html`<div class="scroll-focus-band" aria-hidden="true"></div><div class="scroll-lyrics-track">${linesHtml}</div>`);
    cache.key = key;
    cache.plan = plan;
    cache.lineEls = Array.from(container.querySelectorAll<HTMLElement>(".scroll-line"));
    cache.wordEls = cache.lineEls.map((el) => Array.from(el.querySelectorAll<HTMLElement>(".pw")));
  }

  const { position, activeStep } = scrollPositionAt(plan, curTime);
  const focusPct = 36; // Lane 0 vertical center (% of container height)
  const pitchPct = 22.5; // Vertical spacing between adjacent rows (% of container height)

  for (let i = 0; i < plan.lines.length; i++) {
    const line = plan.lines[i]!;
    const lineEl = cache.lineEls[i]!;
    const rel = i - position;
    const { opacity, scale } = scrollLaneStyle(rel);
    const visible = opacity > 0.005;
    lineEl.style.visibility = visible ? "visible" : "hidden";
    if (!visible) continue;

    lineEl.style.top = `${(focusPct + rel * pitchPct).toFixed(2)}%`;
    lineEl.style.transform = `translate(-50%, -50%) scale(${scale.toFixed(3)})`;
    lineEl.style.opacity = opacity.toFixed(3);
    lineEl.classList.toggle("is-active", Math.abs(rel) < 0.5);

    const spans = cache.wordEls[i]!;
    for (let wi = 0; wi < line.words.length; wi++) {
      const span = spans[wi]!;
      const w = line.words[wi]!;
      const ref: WordRef = { li: line.lineInVerse, wi, word: w };
      const untapped = !!options?.isUntapped && options.isUntapped(line.verseId, ref);
      const fill = untapped ? 0 : wordFill(w.start_time, w.end_time, curTime);
      span.style.setProperty("--fill", `${(fill * 100).toFixed(1)}%`);
      span.classList.toggle("sung", fill >= 1);
      span.classList.toggle("singing", fill > 0 && fill < 1);
      span.classList.toggle("editing", !!options?.isEditing && options.isEditing(line.verseId, ref));
    }
  }

  return plan.lines[Math.min(activeStep, plan.lines.length - 1)]!;
}

/**
 * Largest uniform font size (px) at which every single line of `plan` fits within `boxW` (with headroom for the
 * 1.06× active-row scale) and 1 row fits inside the 4-row vertical pitch of `boxH`.
 */
export function fitScrollFontPx(measureEl: HTMLElement, plan: ScrollPlan, boxW: number, boxH: number): number {
  const blocks = plan.lines.map((l) => [l.text]);
  const maxWidth = Math.max(80, boxW * 0.9);
  const maxRowHeight = Math.max(16, boxH * 0.165);
  return Math.max(12, fitFontPx(measureEl, blocks, maxWidth, maxRowHeight, 1.15, maxRowHeight));
}
