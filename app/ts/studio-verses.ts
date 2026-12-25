// The DAW Studio's bottom timeline dock:
// 1. Focused Verse & Word Strip (#timeline-word-strip): clickable word chips + single contextual toolbar.
// 2. Visual Timeline (#timeline-ruler, #verses-list draggable colored verse blocks, waveform scrubbing, playhead, zoom).

import { $, $one, icon } from "./dom.ts";
import { formatTime, round2, textDirection } from "./format.ts";
import { NO_HTML, SafeHtml, html, setHtml } from "./html.ts";
import { analyzeSongTiming } from "./song-readiness.ts";
import { studio } from "./state.ts";
import { retimeVerseWithAi } from "./studio-ai.ts";
import { updateTimingLock } from "./studio-audio.ts";
import { openStudioDrawer } from "./studio-drawer.ts";
import { recordStudioChange } from "./studio-history.ts";
import { renderDawPitchLane, updatePitchPlayhead } from "./studio-pitch.ts";
import { updateLivePreview } from "./studio-preview.ts";
import { scheduleSongSave } from "./studio-song.ts";
import { drawWaveform, setWaveformPlayheadRatio } from "./studio-waveform.ts";
import { noteManualVerseEdit } from "./telemetry.ts";
import {
  clampDraggedVerseEnd,
  clampDraggedVerseStart,
  computeRulerTicks,
  computeVerseBlocks,
  effectiveTimelineDuration,
  formatShortTime,
  pixelToTime,
  timeToPercent,
} from "./timeline.ts";
import { verseQualityBadge } from "./timing-results.ts";
import type { Verse } from "./types.ts";
import { activeVerseIndex, isVerseTimed } from "./verses.ts";
import {
  clearVerseTiming,
  nudgeSelectedWord,
  playFromSelectedWord,
  retimeFromSelectedWord,
  selectWord,
  selectedWordContext,
  stampSelectedWord,
} from "./word-editor.ts";
import { WORD_STEP, firstUntappedIndex, moveVerseStart, refreshWordTimes, setWordStart, verseHasWords, verseWords } from "./words.ts";

const ZOOM_STEPS = [1, 1.5, 2, 3, 4, 6, 8] as const;

let timelineZoomIdx = 0;
let timelineSetupDone = false;
let lastRenderedStripKey = "";
let draggingBlock = false;

// Cached references to avoid querySelectorAll and redundant style writes in the 60fps playback loop
let cachedBlockEls: { verseId: number; el: HTMLElement }[] = [];
let cachedStripChips: { verseId: number; els: HTMLElement[]; starts: number[]; lastCurrent: number } | null = null;
let lastPlayingVerseId: number | null = null;
let lastPlayheadPctStr = "";

export function currentTimelineDuration(): number {
  const audio = $("studio-audio");
  return effectiveTimelineDuration(audio.duration, studio.verses, studio.song?.duration);
}

export function resetTimelineZoom(): void {
  timelineZoomIdx = 0;
  applyTimelineZoom(false);
}

function currentZoom(): number {
  return ZOOM_STEPS[timelineZoomIdx] ?? 1;
}

function applyTimelineZoom(preservePlayheadCenter = true): void {
  const viewport = $("timeline-viewport");
  const content = $("timeline-track-content");
  const zoom = currentZoom();
  const prevWidth = content.clientWidth || viewport.clientWidth || 1;
  const audio = $("studio-audio");
  const dur = currentTimelineDuration();
  const playRatio = dur > 0 ? Math.max(0, Math.min(1, (audio.currentTime || 0) / dur)) : 0;

  content.style.width = `${zoom * 100}%`;
  $("timeline-zoom-label").textContent = `${Math.round(zoom * 100)}%`;
  $("btn-timeline-zoom-out").disabled = timelineZoomIdx <= 0;
  $("btn-timeline-zoom-in").disabled = timelineZoomIdx >= ZOOM_STEPS.length - 1;

  if (preservePlayheadCenter && zoom > 1 && viewport.clientWidth > 0) {
    const newWidth = viewport.clientWidth * zoom;
    const targetX = playRatio * newWidth - viewport.clientWidth * 0.5;
    viewport.scrollLeft = Math.max(0, Math.min(newWidth - viewport.clientWidth, targetX));
  } else if (zoom === 1 && prevWidth > viewport.clientWidth) {
    viewport.scrollLeft = 0;
  }

  renderTimelineRuler();
  drawWaveform(true);
}

/** Resolves which verse is currently shown in the Word Strip */
export function resolveFocusedVerse(): Verse | null {
  if (studio.verses.length === 0) return null;
  if (studio.selectedWord) {
    const found = studio.verses.find((v) => v.id === studio.selectedWord!.verseId);
    if (found) return found;
  }
  if (studio.expandedVerseId !== null) {
    const found = studio.verses.find((v) => v.id === studio.expandedVerseId);
    if (found) return found;
  }
  const audio = $("studio-audio");
  const playingIdx = activeVerseIndex(studio.verses, audio.currentTime || 0);
  if (playingIdx >= 0 && studio.verses[playingIdx]) return studio.verses[playingIdx]!;
  return studio.verses[studio.nextUntimedIndex] ?? studio.verses[0] ?? null;
}

function focusVerse(verse: Verse, seek: boolean): void {
  studio.expandedVerseId = verse.id;
  if (studio.selectedWord && studio.selectedWord.verseId !== verse.id) {
    studio.selectedWord = null;
  }
  const audio = $("studio-audio");
  if (seek && isVerseTimed(verse)) {
    audio.currentTime = verse.start_time!;
    updateTimelinePlayhead(audio.currentTime);
  }
  for (const item of cachedBlockEls) {
    item.el.classList.toggle("selected", item.verseId === verse.id);
  }
  renderWordStrip(true);
  updateLivePreview(audio.currentTime);
  updatePitchPlayhead(audio.currentTime, false);
}

function moveVerseAndSave(verse: Verse, newStart: number): void {
  const prevStart = verse.start_time;
  moveVerseStart(verse, newStart);
  noteManualVerseEdit(prevStart !== null ? Math.abs(newStart - prevStart) * 1000 : undefined);
  renderVersesList();
  updateLivePreview($("studio-audio").currentTime);
  recordStudioChange();
  scheduleSongSave();
}

function renderTimelineRuler(): void {
  const ruler = $("timeline-ruler");
  const content = $("timeline-track-content");
  const dur = currentTimelineDuration();
  const widthPx = content.clientWidth || $("timeline-viewport").clientWidth || 960;
  const ticks = computeRulerTicks(dur, widthPx);

  setHtml(
    ruler,
    html`${ticks.map(
      (tick) => html`
      <span class="daw-ruler-tick${tick.leftPct >= 99.5 ? " is-end" : ""}" style="left:${tick.leftPct.toFixed(3)}%">
        <span class="daw-ruler-mark"></span>
        <span class="daw-ruler-label">${tick.label}</span>
      </span>`,
    )}`,
  );
}

function wordStripHtml(verse: Verse, idx: number, total: number): SafeHtml {
  const isTimed = isVerseTimed(verse);
  const hasWords = verseHasWords(verse);
  const timeStr = isTimed ? formatTime(verse.start_time!) : "לא מתוזמן";
  const faVerses = studio.activeTimingSource === "forced_alignment" ? studio.forcedAlignmentQuality?.verses : undefined;
  const badge = faVerses ? verseQualityBadge(faVerses[idx]) : null;
  const untimedCount = studio.verses.filter((v) => !isVerseTimed(v)).length;

  const selCtx = selectedWordContext();
  const sel = selCtx && selCtx.verse.id === verse.id ? selCtx : null;

  const navSection = html`
    <div class="daw-strip-nav">
      <button type="button" class="icon-btn icon-btn-sm icon-btn-ghost daw-strip-arrow" data-strip-nav="-1" ${idx <= 0 ? "disabled" : ""} title="בית קודם" aria-label="בית קודם">
        ${icon("chevron-right")}
      </button>
      <span class="daw-strip-verse-pill${isTimed ? "" : " is-untimed"}" title="בית ${idx + 1} מתוך ${total}">
        <strong>בית ${idx + 1}/${total}</strong>
        <span class="daw-strip-time" dir="ltr">${timeStr}</span>
      </span>
      <button type="button" class="icon-btn icon-btn-sm icon-btn-ghost daw-strip-arrow" data-strip-nav="1" ${idx >= total - 1 ? "disabled" : ""} title="בית הבא" aria-label="בית הבא">
        ${icon("chevron-left")}
      </button>
      ${badge ? html`<span class="verse-quality-badge ${badge.kind}" title="${badge.title}">${icon("alert")}<span>${badge.text}</span></span>` : NO_HTML}
      ${untimedCount > 0 && isTimed ? html`<button type="button" class="daw-untimed-pill" data-strip-next-untimed="1" title="קפוץ לבית הבא שממתין לתזמון">${untimedCount} ממתינים לתזמון</button>` : NO_HTML}
    </div>
  `;

  let middleSection: SafeHtml;
  if (hasWords) {
    const dir = textDirection(verse.text);
    const allLines = verse.lines.map((line, li) => {
      const chips = line.words.map((w, wi) => {
        const isSel = !!(sel && sel.ref.li === li && sel.ref.wi === wi);
        return html`<button type="button" class="word-chip daw-word-chip${isSel ? " selected" : ""}" data-verse-id="${verse.id}" data-li="${li}" data-wi="${wi}" data-start="${w.start_time}" title="לחץ לכוון את המילה (מקשים: ← → , . Enter רווח)">
          <span>${w.text}</span><small dir="ltr">${formatShortTime(w.start_time)}</small>
        </button>`;
      });
      return li > 0 ? html`<span class="daw-line-sep" aria-hidden="true">·</span>${chips}` : html`${chips}`;
    });
    middleSection = html`<div class="daw-word-chips" dir="${dir}">${allLines}</div>`;
  } else {
    const snippet = verse.text.replace(/\s*\n\s*/g, " · ");
    middleSection = html`<div class="daw-verse-snippet" dir="${textDirection(verse.text)}" title="${verse.text}">${snippet}</div>`;
  }

  let actionsSection: SafeHtml;
  if (sel) {
    actionsSection = html`
      <div class="daw-strip-actions daw-strip-word-actions">
        <span class="daw-selected-word-badge" dir="auto" title="מקשים: ← → בחירה · , . הזזה ב-0.05 שנ׳ · Enter כעת · רווח נגן/עצור">${sel.ref.word.text} <small dir="ltr">${sel.ref.word.start_time.toFixed(2)}</small></span>
        <button type="button" class="mini-btn" data-word-act="nudge" data-delta="${-WORD_STEP}" title="הקדם מילה ב-0.05 שניות (,)">−0.05</button>
        <button type="button" class="mini-btn" data-word-act="nudge" data-delta="${WORD_STEP}" title="אחר מילה ב-0.05 שניות (.)">+0.05</button>
        <button type="button" class="mini-btn" data-word-act="stamp" title="קבע מילה לזמן הנוכחי (Enter)">${icon("timer")}<span>כעת</span></button>
        <button type="button" class="mini-btn" data-word-act="play" title="נגן מהמילה הזו">${icon("play")}<span>מכאן</span></button>
        <button type="button" class="mini-btn" data-word-act="clear" title="נקה ממילה זו והלאה">${icon("eraser")}</button>
        <button type="button" class="icon-btn icon-btn-sm icon-btn-ghost" data-word-act="deselect" title="סגור עריכת מילה (Esc)" aria-label="סגור עריכת מילה">${icon("x")}</button>
      </div>
    `;
  } else {
    actionsSection = html`
      <div class="daw-strip-actions">
        <button type="button" class="mini-btn btn-seek" title="נגן מבית זה" ${isTimed ? "" : "disabled"}>${icon("play")}<span>נגן</span></button>
        <button type="button" class="mini-btn btn-nudge-minus" title="הקדם את הבית ב-0.5 שניות" ${isTimed ? "" : "disabled"}>−0.5</button>
        <button type="button" class="mini-btn btn-nudge-plus" title="אחר את הבית ב-0.5 שניות" ${isTimed ? "" : "disabled"}>+0.5</button>
        <button type="button" class="icon-btn icon-btn-sm btn-set-now" title="קבע התחלת בית לזמן הנוכחי">${icon("timer")}</button>
        <button type="button" class="mini-btn btn-retime" title="תמלל ותזמן מחדש את המילים של בית זה עם AI">${icon("sparkles")}<span>תזמן</span></button>
        <button type="button" class="icon-btn icon-btn-sm btn-clear-verse" title="נקה את התזמון של בית זה" ${isTimed ? "" : "disabled"}>${icon("eraser")}</button>
      </div>
    `;
  }

  return html`${navSection}${middleSection}${actionsSection}`;
}

/** Rebuilds #timeline-word-strip for the currently focused verse */
export function renderWordStrip(force = true): void {
  const strip = $("timeline-word-strip");
  if (studio.verses.length === 0) {
    cachedStripChips = null;
    if (!force && lastRenderedStripKey === "empty") return;
    lastRenderedStripKey = "empty";
    setHtml(
      strip,
      html`
      <div class="daw-strip-empty">
        <span>הדבק מילים במגירת <strong>מילים</strong> והן יופיעו כאן ובציר הזמן.</span>
        <button type="button" class="btn btn-secondary btn-sm" id="btn-strip-open-lyrics">${icon("text")}<span>פתח מילים</span></button>
      </div>`,
    );
    strip.querySelector("#btn-strip-open-lyrics")?.addEventListener("click", () => openStudioDrawer("lyrics"));
    return;
  }

  const verse = resolveFocusedVerse();
  if (!verse) return;
  const idx = studio.verses.indexOf(verse);
  const sel = studio.selectedWord;
  const untimedCount = studio.verses.filter((v) => !isVerseTimed(v)).length;
  const faVerses = studio.activeTimingSource === "forced_alignment" ? studio.forcedAlignmentQuality?.verses : undefined;
  const badgeText = faVerses ? (verseQualityBadge(faVerses[idx])?.text ?? "") : "";
  const stripKey = `${verse.id}|${idx}|${studio.verses.length}|${untimedCount}|${badgeText}|${verse.start_time}|${verse.end_time}|${sel ? `${sel.verseId}:${sel.li}:${sel.wi}` : ""}|${
    verseHasWords(verse)
      ? verseWords(verse)
          .map((r) => `${r.word.text}:${r.word.start_time}`)
          .join(",")
      : verse.text
  }`;
  if (!force && stripKey === lastRenderedStripKey) return;
  lastRenderedStripKey = stripKey;

  setHtml(strip, wordStripHtml(verse, idx, studio.verses.length));

  const audio = $("studio-audio");
  strip.querySelectorAll<HTMLButtonElement>("[data-strip-nav]").forEach((btn) => {
    btn.addEventListener("click", () => {
      btn.blur();
      const delta = Number(btn.dataset.stripNav);
      const next = studio.verses[idx + delta];
      if (next) focusVerse(next, true);
    });
  });

  strip.querySelector<HTMLButtonElement>("[data-strip-next-untimed]")?.addEventListener("click", (e) => {
    (e.currentTarget as HTMLButtonElement).blur();
    const untimed = studio.verses.find((v) => !isVerseTimed(v));
    if (untimed) focusVerse(untimed, false);
  });

  const chipEls = Array.from(strip.querySelectorAll<HTMLButtonElement>(".word-chip"));
  chipEls.forEach((chip) => {
    chip.addEventListener("click", () => {
      studio.expandedVerseId = verse.id;
      selectWord(verse, Number(chip.dataset.li), Number(chip.dataset.wi));
    });
  });
  cachedStripChips =
    chipEls.length > 0
      ? {
          verseId: verse.id,
          els: chipEls,
          starts: chipEls.map((c) => Number(c.dataset.start)),
          lastCurrent: -2,
        }
      : null;

  strip.querySelectorAll<HTMLButtonElement>("[data-word-act]").forEach((btn) => {
    btn.addEventListener("click", () => {
      btn.blur();
      const act = btn.dataset.wordAct;
      if (act === "nudge") nudgeSelectedWord(Number(btn.dataset.delta));
      else if (act === "stamp") stampSelectedWord();
      else if (act === "play") playFromSelectedWord();
      else if (act === "clear") retimeFromSelectedWord();
      else if (act === "deselect") {
        studio.selectedWord = null;
        renderVersesList();
        updateLivePreview(audio.currentTime);
      }
    });
  });

  strip.querySelector<HTMLButtonElement>(".btn-seek")?.addEventListener("click", (e) => {
    (e.currentTarget as HTMLButtonElement).blur();
    if (verse.start_time !== null) {
      audio.currentTime = verse.start_time;
      void audio.play();
    }
  });
  strip.querySelector<HTMLButtonElement>(".btn-nudge-minus")?.addEventListener("click", (e) => {
    (e.currentTarget as HTMLButtonElement).blur();
    if (verse.start_time !== null) moveVerseAndSave(verse, round2(verse.start_time - 0.5));
  });
  strip.querySelector<HTMLButtonElement>(".btn-nudge-plus")?.addEventListener("click", (e) => {
    (e.currentTarget as HTMLButtonElement).blur();
    if (verse.start_time !== null) moveVerseAndSave(verse, round2(verse.start_time + 0.5));
  });
  strip.querySelector<HTMLButtonElement>(".btn-set-now")?.addEventListener("click", (e) => {
    (e.currentTarget as HTMLButtonElement).blur();
    moveVerseAndSave(verse, round2(audio.currentTime));
  });
  strip.querySelector<HTMLButtonElement>(".btn-clear-verse")?.addEventListener("click", (e) => {
    (e.currentTarget as HTMLButtonElement).blur();
    clearVerseTiming(verse);
  });
  strip.querySelector<HTMLButtonElement>(".btn-retime")?.addEventListener("click", (e) => {
    (e.currentTarget as HTMLButtonElement).blur();
    void retimeVerseWithAi(verse);
  });

  updateWordChipHighlights(audio.currentTime || 0);
  // Keep selected word centered in the horizontal chip row
  strip.querySelector<HTMLElement>(".word-chip.selected")?.scrollIntoView({ behavior: "smooth", block: "nearest", inline: "center" });
}

/** Updates .sung / .now highlights on the Word Strip chips in-place at 60 fps without DOM queries */
export function updateWordChipHighlights(curTime: number): void {
  const cache = cachedStripChips;
  if (!cache || cache.els.length === 0) return;
  const untapped = firstUntappedIndex(studio.tapProgress, cache.verseId, studio.verses[studio.nextUntimedIndex]?.id);
  let current = -1;
  for (let i = 0; i < cache.starts.length; i++) {
    if (i < untapped && curTime >= cache.starts[i]!) current = i;
  }
  if (current === cache.lastCurrent) return;
  cache.lastCurrent = current;
  for (let i = 0; i < cache.els.length; i++) {
    const chip = cache.els[i]!;
    chip.classList.toggle("sung", i <= current);
    chip.classList.toggle("now", i === current);
  }
}

/** Updates the playhead line, waveform progress, active block highlight, and auto-follow during playback */
export function updateTimelinePlayhead(curTime: number): void {
  const dur = currentTimelineDuration();
  const pct = timeToPercent(curTime, dur);
  const pctStr = `${pct.toFixed(3)}%`;
  if (pctStr !== lastPlayheadPctStr) {
    lastPlayheadPctStr = pctStr;
    $("timeline-playhead").style.left = pctStr;
  }
  setWaveformPlayheadRatio(pct / 100);
  updatePitchPlayhead(curTime, false);

  const audio = $("studio-audio");
  const playingIdx = activeVerseIndex(studio.verses, curTime);
  const playingVerse = playingIdx >= 0 ? studio.verses[playingIdx]! : null;
  const playingId = playingVerse?.id ?? null;

  // Only mutate block classes when the active playing verse actually changes
  if (playingId !== lastPlayingVerseId) {
    lastPlayingVerseId = playingId;
    for (const item of cachedBlockEls) {
      item.el.classList.toggle("is-playing", item.verseId === playingId);
    }
  }

  // During playback (when no single word is pinned for editing), auto-follow the playing verse in the Word Strip
  if (!audio.paused && !draggingBlock && !studio.selectedWord && playingVerse && studio.expandedVerseId !== playingVerse.id) {
    studio.expandedVerseId = playingVerse.id;
    for (const item of cachedBlockEls) {
      item.el.classList.toggle("selected", item.verseId === playingVerse.id);
    }
    renderWordStrip(false);
  } else {
    updateWordChipHighlights(curTime);
  }

  // Keep playhead visible when zoomed in and playing
  if (!audio.paused && currentZoom() > 1) {
    const viewport = $("timeline-viewport");
    const contentW = $("timeline-track-content").clientWidth;
    const playX = (pct / 100) * contentW;
    const margin = viewport.clientWidth * 0.15;
    if (playX < viewport.scrollLeft + margin || playX > viewport.scrollLeft + viewport.clientWidth - margin) {
      viewport.scrollLeft = Math.max(0, playX - viewport.clientWidth * 0.3);
      drawWaveform();
    }
  }
}

/** Renders the timing error banner, the ruler, the draggable verse blocks on the DAW track, and the Word Strip */
export function renderVersesList(): void {
  const container = $("verses-list");
  const timing = analyzeSongTiming({ verses: studio.verses, has_audio: true });
  const errorBanner = $("studio-timing-error");
  if (timing.isPartiallyBrokenInStudio && timing.studioErrorText) {
    setHtml(errorBanner, html`${icon("alert")}<span>${timing.studioErrorText}</span>`);
    errorBanner.hidden = false;
  } else {
    errorBanner.hidden = true;
    errorBanner.innerHTML = "";
  }

  renderTimelineRuler();
  const dur = currentTimelineDuration();
  const blocks = computeVerseBlocks(studio.verses, dur);
  const focused = resolveFocusedVerse();
  const audio = $("studio-audio");
  const playingIdx = activeVerseIndex(studio.verses, audio.currentTime || 0);
  const playingId = playingIdx >= 0 ? studio.verses[playingIdx]!.id : null;
  const faVerses = studio.activeTimingSource === "forced_alignment" ? studio.forcedAlignmentQuality?.verses : undefined;
  const brokenVerseNums = timing.isPartiallyBrokenInStudio ? new Set([...timing.untimedVerses, ...timing.outOfOrderVerses]) : null;

  container.innerHTML = "";
  cachedBlockEls = [];
  lastPlayingVerseId = playingId;

  if (blocks.length === 0) {
    const msg =
      studio.verses.length === 0
        ? "הוסף מילים במגירת המילים כדי להתחיל לתזמן על ציר הזמן"
        : 'לחץ "תזמון מילים אוטומטי" או על "סמן תחילת מילה" במהלך הנגינה — הבתים יופיעו כאן כבלוקים';
    setHtml(container, html`<div class="daw-lane-empty" dir="rtl">${msg}</div>`);
  } else {
    for (const block of blocks) {
      const verse = studio.verses[block.verseIndex]!;
      const badge = faVerses ? verseQualityBadge(faVerses[block.verseIndex]) : null;
      const isBroken = brokenVerseNums?.has(block.verseIndex + 1) ?? false;
      const isSelected = focused?.id === verse.id;
      const isPlaying = playingId === verse.id;

      const el = document.createElement("div");
      el.id = `verse-row-${verse.id}`;
      el.className = [
        "timeline-verse-block",
        `slot-${block.colorSlot}`,
        isSelected ? "selected" : "",
        isPlaying ? "is-playing" : "",
        badge ? `fa-${badge.kind}` : "",
        isBroken ? "verse-item-error" : "",
      ]
        .filter(Boolean)
        .join(" ");
      el.dataset.verseId = String(verse.id);
      el.dataset.verseIndex = String(block.verseIndex);
      el.style.left = `${block.leftPct.toFixed(3)}%`;
      el.style.width = `${block.widthPct.toFixed(3)}%`;
      el.title = `בית ${block.verseIndex + 1} (${formatTime(block.start)}–${formatTime(block.end)})\n${verse.text}\nגרור להזזה · לחיצה כפולה לנגינה`;

      setHtml(
        el,
        html`
        <span class="vblock-handle vblock-handle-start" data-drag-edge="start" title="גרור לשינוי התחלת הבית"></span>
        <div class="vblock-content" dir="rtl">
          <span class="vblock-title">בית ${block.verseIndex + 1}</span>
          <span class="vblock-snippet">${block.previewText}</span>
          ${badge ? html`<span class="vblock-warn" title="${badge.title}">${icon("alert")}</span>` : NO_HTML}
          <span class="vblock-time" dir="ltr">${block.timeLabel}</span>
        </div>
        <span class="vblock-handle vblock-handle-end" data-drag-edge="end" title="גרור לשינוי סיום הבית"></span>`,
      );

      wireVerseBlockInteraction(el, verse, block.verseIndex, block.end);
      cachedBlockEls.push({ verseId: verse.id, el });
      container.appendChild(el);
    }
  }

  renderWordStrip(true);
  renderDawPitchLane();
  updateTimingLock();
  updateTimelinePlayhead(audio.currentTime || 0);
}

function wireVerseBlockInteraction(el: HTMLElement, verse: Verse, verseIndex: number, blockEnd: number): void {
  el.addEventListener("dblclick", (e) => {
    e.stopPropagation();
    if (studio.timingNeeded || verse.start_time === null) return;
    const audio = $("studio-audio");
    studio.expandedVerseId = verse.id;
    if (studio.selectedWord && studio.selectedWord.verseId !== verse.id) {
      studio.selectedWord = null;
    }
    for (const item of cachedBlockEls) {
      item.el.classList.toggle("selected", item.verseId === verse.id);
    }
    audio.currentTime = verse.start_time;
    renderWordStrip(true);
    updateLivePreview(verse.start_time);
    void audio.play();
  });

  el.addEventListener("pointerdown", (e) => {
    if (e.button !== 0 || studio.timingNeeded) return;
    e.stopPropagation();
    const target = e.target as HTMLElement;
    const edge = target.closest<HTMLElement>("[data-drag-edge]")?.dataset.dragEdge as "start" | "end" | undefined;
    const mode: "move" | "start" | "end" = edge ?? "move";

    const track = $("timeline-track-content");
    const rect = track.getBoundingClientRect();
    const dur = currentTimelineDuration();
    if (!(rect.width > 0) || !(dur > 0) || !isVerseTimed(verse)) return;

    const startClientX = e.clientX;
    const origStart = verse.start_time!;
    const origEndProp = verse.end_time;
    const origEnd = typeof verse.end_time === "number" && verse.end_time > origStart ? verse.end_time : blockEnd;
    const pointerOffsetSec = pixelToTime(startClientX, rect.left, rect.width, dur) - (mode === "end" ? origEnd : origStart);
    let moved = false;
    let preDragSnapshot: Verse[] | null = null;

    el.setPointerCapture(e.pointerId);
    const tooltip = $("timeline-drag-tooltip");

    const finishDrag = (cancelled: boolean, pointerId?: number) => {
      el.removeEventListener("pointermove", onMove);
      el.removeEventListener("pointerup", onEnd);
      el.removeEventListener("pointercancel", onCancel);
      window.removeEventListener("keydown", onKeyCancel, true);
      if (pointerId !== undefined) {
        try {
          el.releasePointerCapture(pointerId);
        } catch {
          // Ignore if capture was already lost
        }
      }
      el.classList.remove("is-dragging");
      tooltip.hidden = true;
      draggingBlock = false;

      if (cancelled) {
        if (preDragSnapshot) {
          studio.verses = preDragSnapshot;
          if ($("studio-audio").paused) $("studio-audio").currentTime = origStart;
          renderVersesList();
          updateLivePreview($("studio-audio").currentTime);
        }
        return;
      }

      if (moved) {
        const changed = verse.start_time !== origStart || verse.end_time !== origEndProp;
        if (changed) {
          const deltaSec = mode === "end" ? Math.abs((verse.end_time ?? origEnd) - origEnd) : Math.abs((verse.start_time ?? origStart) - origStart);
          noteManualVerseEdit(deltaSec * 1000);
          renderVersesList();
          updateLivePreview($("studio-audio").currentTime);
          recordStudioChange();
          scheduleSongSave();
        } else {
          renderVersesList();
        }
      } else {
        focusVerse(verse, true);
      }
    };

    const onKeyCancel = (ke: KeyboardEvent) => {
      if (ke.key !== "Escape") return;
      ke.preventDefault();
      ke.stopImmediatePropagation();
      finishDrag(true, e.pointerId);
    };

    const onMove = (ev: PointerEvent) => {
      if (!moved && Math.abs(ev.clientX - startClientX) < 4) return;
      if (!moved) {
        moved = true;
        draggingBlock = true;
        preDragSnapshot = structuredClone(studio.verses);
        el.classList.add("is-dragging");
        studio.expandedVerseId = verse.id;
        if (studio.selectedWord && studio.selectedWord.verseId !== verse.id) studio.selectedWord = null;
        window.addEventListener("keydown", onKeyCancel, true);
      }
      const curRect = track.getBoundingClientRect();
      const rawTime = pixelToTime(ev.clientX, curRect.left, curRect.width, dur);

      if (mode === "move") {
        const desired = rawTime - pointerOffsetSec;
        const clamped = clampDraggedVerseStart(studio.verses, verseIndex, desired, dur, true);
        moveVerseStart(verse, clamped);
        const end = typeof verse.end_time === "number" && verse.end_time > clamped ? verse.end_time : origEnd + (clamped - origStart);
        el.style.left = `${timeToPercent(clamped, dur).toFixed(3)}%`;
        el.style.width = `${Math.max(0.6, timeToPercent(end, dur) - timeToPercent(clamped, dur)).toFixed(3)}%`;
        $one(".vblock-time", el).textContent = formatShortTime(clamped);
        tooltip.hidden = false;
        tooltip.textContent = formatTime(clamped);
        tooltip.style.left = `${timeToPercent(clamped, dur).toFixed(2)}%`;
        if ($("studio-audio").paused) {
          $("studio-audio").currentTime = clamped;
        }
        updateLivePreview($("studio-audio").currentTime);
      } else if (mode === "start") {
        const clamped = clampDraggedVerseStart(studio.verses, verseIndex, rawTime, dur, false);
        if (verseHasWords(verse)) {
          const firstRef = verseWords(verse)[0]!;
          setWordStart(studio.verses, verse, firstRef, clamped);
        } else {
          const safeStart = Math.min(clamped, round2(origEnd - 0.3));
          verse.start_time = Math.max(0, safeStart);
        }
        const curStart = verse.start_time!;
        const end = typeof verse.end_time === "number" && verse.end_time > curStart ? verse.end_time : origEnd;
        el.style.left = `${timeToPercent(curStart, dur).toFixed(3)}%`;
        el.style.width = `${Math.max(0.6, timeToPercent(end, dur) - timeToPercent(curStart, dur)).toFixed(3)}%`;
        $one(".vblock-time", el).textContent = formatShortTime(curStart);
        tooltip.hidden = false;
        tooltip.textContent = formatTime(curStart);
        tooltip.style.left = `${timeToPercent(curStart, dur).toFixed(2)}%`;
        if ($("studio-audio").paused) {
          $("studio-audio").currentTime = curStart;
        }
        updateLivePreview($("studio-audio").currentTime);
      } else {
        const clampedEnd = clampDraggedVerseEnd(studio.verses, verseIndex, rawTime, dur);
        verse.end_time = clampedEnd;
        if (verseHasWords(verse)) refreshWordTimes(verse);
        el.style.width = `${Math.max(0.6, timeToPercent(clampedEnd, dur) - timeToPercent(verse.start_time!, dur)).toFixed(3)}%`;
        tooltip.hidden = false;
        tooltip.textContent = formatTime(clampedEnd);
        tooltip.style.left = `${timeToPercent(clampedEnd, dur).toFixed(2)}%`;
        updateLivePreview($("studio-audio").currentTime);
      }
    };

    const onEnd = (ev: PointerEvent) => finishDrag(false, ev.pointerId);
    const onCancel = (ev: PointerEvent) => finishDrag(true, ev.pointerId);

    el.addEventListener("pointermove", onMove);
    el.addEventListener("pointerup", onEnd);
    el.addEventListener("pointercancel", onCancel);
  });
}

function scrubTimelineToClientX(clientX: number): void {
  const audio = $("studio-audio");
  const track = $("timeline-track-content");
  const rect = track.getBoundingClientRect();
  const dur = currentTimelineDuration();
  if (!(rect.width > 0) || !(dur > 0)) return;
  const target = pixelToTime(clientX, rect.left, rect.width, dur);
  if (Number.isFinite(audio.duration) && audio.duration > 0) {
    const clamped = Math.min(audio.duration, target);
    audio.currentTime = clamped;
    $("audio-scrubber").value = String((clamped / audio.duration) * 100);
    $("audio-time-display").innerText = `${formatTime(clamped)} / ${formatTime(audio.duration)}`;
    updateLivePreview(clamped);
  } else {
    updateTimelinePlayhead(target);
  }
}

/** Wires timeline scrubbing, zoom buttons, Ctrl+wheel zoom, and ResizeObserver once on startup */
export function setupStudioTimeline(): void {
  if (timelineSetupDone) return;
  timelineSetupDone = true;

  const wireScrubSurface = (surface: HTMLElement) => {
    surface.addEventListener("pointerdown", (e) => {
      if (e.button !== 0) return;
      e.preventDefault();
      surface.setPointerCapture(e.pointerId);
      scrubTimelineToClientX(e.clientX);

      const onMove = (ev: PointerEvent) => scrubTimelineToClientX(ev.clientX);
      const onUp = (ev: PointerEvent) => {
        surface.removeEventListener("pointermove", onMove);
        surface.removeEventListener("pointerup", onUp);
        surface.removeEventListener("pointercancel", onUp);
        try {
          surface.releasePointerCapture(ev.pointerId);
        } catch {
          // Ignore
        }
      };
      surface.addEventListener("pointermove", onMove);
      surface.addEventListener("pointerup", onUp);
      surface.addEventListener("pointercancel", onUp);
    });
  };

  wireScrubSurface($("timeline-ruler"));
  wireScrubSurface($("timeline-wave-lane"));

  $("btn-timeline-zoom-in").addEventListener("click", (e) => {
    (e.currentTarget as HTMLButtonElement).blur();
    if (timelineZoomIdx < ZOOM_STEPS.length - 1) {
      timelineZoomIdx++;
      applyTimelineZoom(true);
    }
  });
  $("btn-timeline-zoom-out").addEventListener("click", (e) => {
    (e.currentTarget as HTMLButtonElement).blur();
    if (timelineZoomIdx > 0) {
      timelineZoomIdx--;
      applyTimelineZoom(true);
    }
  });

  // Ctrl+wheel zooms the timeline smoothly around the playhead
  $("timeline-viewport").addEventListener(
    "wheel",
    (e) => {
      if (!e.ctrlKey && !e.metaKey) return;
      e.preventDefault();
      if (e.deltaY < 0 && timelineZoomIdx < ZOOM_STEPS.length - 1) {
        timelineZoomIdx++;
        applyTimelineZoom(true);
      } else if (e.deltaY > 0 && timelineZoomIdx > 0) {
        timelineZoomIdx--;
        applyTimelineZoom(true);
      }
    },
    { passive: false },
  );

  if (typeof ResizeObserver !== "undefined") {
    new ResizeObserver(() => renderTimelineRuler()).observe($("timeline-viewport"));
  }
  applyTimelineZoom(false);
}
