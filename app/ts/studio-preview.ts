import { songHighlightColor } from "./colors.ts";
import { $ } from "./dom.ts";
import { formatTime, textDirection } from "./format.ts";
import { SafeHtml, html, joinHtml, setHtml } from "./html.ts";
import { buildScrollPlan, createScrollWindowCache, fitScrollFontPx, renderScrollWindow, resetScrollWindowCache } from "./scroll-lyrics.ts";
import type { ScrollPlan } from "./scroll-lyrics.ts";
import { studio } from "./state.ts";
import { effectiveTextColor } from "./studio-theme.ts";
import { updateTimelinePlayhead } from "./studio-verses.ts";
import type { Line, Verse, WordRef } from "./types.ts";
import { activeVerseIndex, isVerseTimed } from "./verses.ts";
import { selectedWordContext } from "./word-editor.ts";
import { firstUntappedIndex, verseHasWords, verseWords, wordFill } from "./words.ts";
import type { VerseWithWords } from "./words.ts";

// The studio's live preview of the stage: the title, the verse being sung with its words coloring in, and the next verse.

// What each preview element shows now, so its text is set only when it changed (the preview is redrawn every animation
// frame during playback)
const shownText = new WeakMap<HTMLElement, string | null>();

export function setPreviewText(el: HTMLElement, text: string, dir?: string): void {
  if (dir) el.setAttribute("dir", dir);
  if (shownText.get(el) === text) return;
  el.innerText = text;
  shownText.set(el, text);
}

/** The next setPreviewText sets the text again, even if it is the one shown */
export function forgetPreviewText(el: HTMLElement): void {
  shownText.set(el, null);
}

function previewHighlightColor(): string {
  return songHighlightColor(studio.song, effectiveTextColor());
}

// A line's words as spans, with the spaces the line's own text has (a language written without spaces, like
// Japanese, has one word per character and no space between them)
function lineWordsHtml(line: Line): SafeHtml {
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

/** While a verse's words are being tapped, the words from this index on have only placeholder times and stay uncolored */
function firstUntappedWord(verse: Verse): number {
  return firstUntappedIndex(studio.tapProgress, verse.id, studio.verses[studio.nextUntimedIndex]?.id);
}

/** The word elements a box shows for a verse (`key` says which verse and words they are) */
export interface WordFillCache {
  key: string | null;
  els: HTMLElement[];
}

// A verse with word timing: every word that has started is colored, like the exported video.
// `cache` belongs to the caller's box; `isEditing(wordRef)` marks the word open in the word editor.
export function renderWordFill(box: HTMLElement, verse: VerseWithWords, curTime: number, cache: WordFillCache, isEditing?: (ref: WordRef) => boolean): void {
  const words = verseWords(verse);
  // NUL between words so changing word boundaries (e.g. "a" + "-" -> "a -") always invalidates the cached spans
  const key = `${verse.id}|${verse.lines.map((l) => l.words.map((w) => w.text).join("\0")).join("\n")}`;
  if (cache.key !== key || cache.els.length !== words.length || !cache.els.length || !box.contains(cache.els[0]!)) {
    setHtml(box, joinHtml(verse.lines.map(lineWordsHtml), "\n"));
    forgetPreviewText(box);
    cache.key = key;
    cache.els = Array.from(box.querySelectorAll<HTMLElement>(".pw"));
  }
  const untapped = firstUntappedWord(verse);
  cache.els.forEach((el, i) => {
    // The word fills in gradually from its start to its end (--fill is the colored share of the word)
    const { start_time: start, end_time: end } = words[i]!.word;
    const fill = i >= untapped ? 0 : wordFill(start, end, curTime);
    el.style.setProperty("--fill", `${(fill * 100).toFixed(1)}%`);
    el.classList.toggle("sung", fill >= 1);
    el.classList.toggle("singing", fill > 0 && fill < 1);
    el.classList.toggle("editing", !!isEditing && isEditing(words[i]!));
  });
}

const previewWords: WordFillCache = { key: null, els: [] };
const previewScroll = createScrollWindowCache();
let activeScrollPlan: ScrollPlan | null = null;

function renderPreviewWords(box: HTMLElement, verse: VerseWithWords, curTime: number): void {
  const sel = selectedWordContext();
  renderWordFill(box, verse, curTime, previewWords, (ref) => !!sel && sel.verse === verse && sel.ref.li === ref.li && sel.ref.wi === ref.wi);
}

let previewFrame: number | null = null;
export function startPreviewLoop(): void {
  const audio = $("studio-audio");
  if (previewFrame !== null) return;
  const tick = () => {
    updateLivePreview(audio.currentTime);
    previewFrame = audio.paused ? null : requestAnimationFrame(tick);
  };
  previewFrame = requestAnimationFrame(tick);
}

// The lyrics' font size is reduced when the verse would not fit the preview (a small screen, a long verse), so no text
// falls outside the box. Redone only when the text or the box size changed.
let fittedKey = "";
function fitPreviewLyrics(box: HTMLElement, lyrics: HTMLElement): void {
  if (activeScrollPlan && lyrics.classList.contains("scroll-lyrics-stage")) {
    const key = `scroll|${previewScroll.key}|${box.clientWidth}x${box.clientHeight}`;
    if (key === fittedKey) return;
    fittedKey = key;
    const style = getComputedStyle(box);
    const padX = parseFloat(style.paddingLeft) + parseFloat(style.paddingRight);
    const padY = parseFloat(style.paddingTop) + parseFloat(style.paddingBottom);
    const w = Math.max(100, box.clientWidth - padX);
    const h = Math.max(80, box.clientHeight - padY - 26);
    lyrics.style.fontSize = `${fitScrollFontPx(lyrics, activeScrollPlan, w, h)}px`;
    return;
  }
  const key = `${lyrics.textContent}|${lyrics.getAttribute("dir")}|${box.clientWidth}x${box.clientHeight}`;
  if (key === fittedKey) return;
  fittedKey = key;
  lyrics.style.fontSize = "";
  const rem = parseFloat(getComputedStyle(document.documentElement).fontSize) || 16;
  const style = getComputedStyle(box);
  const padY = parseFloat(style.paddingTop) + parseFloat(style.paddingBottom);
  // room kept for the title above and the "next verse" line below
  const available = box.clientHeight - padY - 2 * 1.9 * rem;
  const needed = lyrics.scrollHeight;
  if (available <= 0 || needed <= available) return;
  const base = parseFloat(getComputedStyle(lyrics).fontSize);
  let size = Math.max(8, Math.floor(base * (available / needed)));
  lyrics.style.fontSize = `${size}px`;
  // line wrapping changes with the size, so step down until it fits
  while (size > 8 && lyrics.scrollHeight > available) {
    size -= 1;
    lyrics.style.fontSize = `${size}px`;
  }
}

/** Forces refitting the stage preview text (e.g. after toggling the slide-over drawer or switching tabs) */
export function refitStagePreview(): void {
  fittedKey = "";
  fitPreviewLyrics($("stage-preview-box"), $("stage-preview-text"));
}

export function updateLivePreview(curTime: number): void {
  updateLivePreviewContent(curTime);
  fitPreviewLyrics($("stage-preview-box"), $("stage-preview-text"));
}

function exitScrollPreview(stageBox: HTMLElement, previewLyrics: HTMLElement): void {
  activeScrollPlan = null;
  if (previewLyrics.classList.contains("scroll-lyrics-stage")) {
    previewLyrics.classList.remove("scroll-lyrics-stage");
    stageBox.classList.remove("has-scroll-lyrics");
    resetScrollWindowCache(previewScroll);
    previewWords.key = null;
    forgetPreviewText(previewLyrics);
    fittedKey = "";
  }
}

function updateLivePreviewContent(curTime: number): void {
  const title = $("song-title").value || "שם השיר";
  const artist = $("song-artist").value;
  setPreviewText($("stage-preview-title"), artist ? `${title} • ${artist}` : title);

  const stageBox = $("stage-preview-box");
  const previewLyrics = $("stage-preview-text");
  const previewNext = $("stage-preview-next");
  stageBox.style.setProperty("--prev-highlight", previewHighlightColor());
  updateTimelinePlayhead(curTime);

  if (!studio.verses || studio.verses.length === 0) {
    exitScrollPreview(stageBox, previewLyrics);
    setPreviewText(previewLyrics, "המילים יופיעו כאן בזמן אמת...");
    setPreviewText(previewNext, "");
    return;
  }

  // If no verses are timed yet, show the first verse as waiting to start!
  const firstTimed = studio.verses.find(isVerseTimed);
  if (!firstTimed) {
    exitScrollPreview(stageBox, previewLyrics);
    const firstV = studio.verses[0]!;
    setPreviewText(previewLyrics, firstV.text, textDirection(firstV.text));
    setPreviewText(previewNext, 'לחץ על "סמן תחילת מילה" כדי לסמן את תחילת הבית הראשון');
    return;
  }

  // Step-Up Scrolling Window mode when enabled on the song and line timing is available
  if (studio.lyricsDisplay === "scroll") {
    const plan = buildScrollPlan(studio.verses);
    if (plan) {
      if (curTime < plan.windowAppears) {
        exitScrollPreview(stageBox, previewLyrics);
        setPreviewText(previewLyrics, "מוזיקת פתיחה...", "rtl");
        const firstLine = plan.lines[0]!.text;
        setPreviewText(previewNext, `בית ראשון מתחיל ב: ${formatTime(plan.lines[0]!.start)} ("${firstLine}")`);
        return;
      }
      if (!previewLyrics.classList.contains("scroll-lyrics-stage")) {
        previewLyrics.classList.add("scroll-lyrics-stage");
        stageBox.classList.add("has-scroll-lyrics");
        previewWords.key = null;
        forgetPreviewText(previewLyrics);
        fittedKey = "";
      }
      activeScrollPlan = plan;
      const sel = selectedWordContext();
      const versesById = new Map(studio.verses.map((v) => [v.id, v]));
      renderScrollWindow(previewLyrics, plan, curTime, previewScroll, {
        isEditing: (verseId, ref) => !!sel && sel.verse.id === verseId && sel.ref.li === ref.li && sel.ref.wi === ref.wi,
        isUntapped: (verseId, ref) => {
          const v = versesById.get(verseId);
          if (!v || !v.lines) return false;
          const untapped = firstUntappedWord(v);
          let flatIdx = 0;
          for (let li = 0; li < ref.li; li++) flatIdx += v.lines[li]?.words.length ?? 0;
          return flatIdx + ref.wi >= untapped;
        },
      });
      setPreviewText(previewNext, "");
      return;
    }
  }

  exitScrollPreview(stageBox, previewLyrics);

  // If the audio is currently playing before the first timed verse starts
  if (curTime < firstTimed.start_time!) {
    setPreviewText(previewLyrics, "מוזיקת פתיחה...", "rtl");
    const firstLine = firstTimed.text.split("\n")[0];
    setPreviewText(previewNext, `בית ראשון מתחיל ב: ${formatTime(firstTimed.start_time!)} ("${firstLine}")`);
    return;
  }

  const activeIndex = activeVerseIndex(studio.verses, curTime);
  if (activeIndex >= 0) {
    const verse = studio.verses[activeIndex]!;
    const dir = textDirection(verse.text);
    if (verseHasWords(verse)) {
      previewLyrics.setAttribute("dir", dir);
      renderPreviewWords(previewLyrics, verse, curTime);
    } else {
      setPreviewText(previewLyrics, verse.text, dir);
    }

    // Preview subsequent verse
    if (activeIndex + 1 < studio.verses.length) {
      const nextV: Verse = studio.verses[activeIndex + 1]!;
      const firstLine = nextV.text.split("\n")[0];
      const isNextTimed = nextV.start_time !== null && nextV.start_time !== undefined;
      const timeTag = isNextTimed ? `[${formatTime(nextV.start_time!)}]` : "(ממתין לתזמון)";
      setPreviewText(previewNext, `הבא ${timeTag}: ${firstLine}`);
    } else {
      setPreviewText(previewNext, "סוף השיר");
    }
  } else {
    setPreviewText(previewLyrics, "סוף השיר");
    setPreviewText(previewNext, "");
  }
}
