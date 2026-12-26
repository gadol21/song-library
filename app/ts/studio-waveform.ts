// Decodes the studio's loaded audio into waveform peaks and renders a theme-aware, viewport-virtualized retina
// canvas inside the DAW dock. Bars are cached into played/unplayed offscreen bitmaps so 60fps playback updates
// require only two GPU drawImage blits and never exceed browser canvas size limits at high zoom levels.

import { $ } from "./dom.ts";
import { downsamplePeaks, placeholderPeaks, samplePeakRange, timeToPercent, waitForMediaReady, waveformFetchUrl } from "./timeline.ts";
import type { MediaReadyTarget } from "./timeline.ts";

const PEAK_CACHE_SIZE = 12;
const HIGH_RES_PEAKS = 1200;
const MAX_CANVAS_CSS_WIDTH = 4096;

interface ThemeColors {
  played: string;
  unplayed: string;
  centerLine: string;
}

const peakCache = new Map<string, number[]>();
let currentSrcKey = "";
let currentPeaks: number[] = placeholderPeaks(HIGH_RES_PEAKS);
let peaksVersion = 0;
let isRealAudio = false;
let currentPlayheadRatio = 0;
let decodeSeq = 0;
let decodeAbort: AbortController | null = null;

let waveformSetupDone = false;
let themeVersion = 0;
let cachedColors: ThemeColors | null = null;

// Cached offscreen bar bitmaps for the currently visible viewport slice
let unplayedCanvas: HTMLCanvasElement | null = null;
let playedCanvas: HTMLCanvasElement | null = null;
let lastRenderKey = "";
let lastTrackWidth = 0;
let lastVisLeft = 0;
let lastVisW = 0;
let lastHeight = 0;
let lastDpr = 1;
let lastCompositeSplitPx = -1;

function rememberPeaks(key: string, peaks: number[]): void {
  // Ephemeral blob: URLs are revoked when audio is replaced; avoid evicting reusable server URLs
  if (key.startsWith("blob:")) return;
  if (peakCache.size >= PEAK_CACHE_SIZE) {
    const oldest = peakCache.keys().next().value;
    if (oldest !== undefined) peakCache.delete(oldest);
  }
  peakCache.set(key, peaks);
}

function getThemeColors(): ThemeColors {
  if (!cachedColors) {
    const styles = getComputedStyle(document.documentElement);
    cachedColors = {
      played: styles.getPropertyValue("--primary").trim() || "#38bdf8",
      unplayed: styles.getPropertyValue("--border-strong").trim() || "#374151",
      centerLine: styles.getPropertyValue("--border").trim() || "#263248",
    };
  }
  return cachedColors;
}

function invalidateThemeColors(): void {
  cachedColors = null;
  themeVersion++;
}

function ensureOffscreen(existing: HTMLCanvasElement | null, w: number, h: number): HTMLCanvasElement {
  const c = existing ?? document.createElement("canvas");
  if (c.width !== w || c.height !== h) {
    c.width = w;
    c.height = h;
  }
  return c;
}

function drawBarsIntoLayer(
  ctx: CanvasRenderingContext2D,
  visLeft: number,
  visW: number,
  height: number,
  trackWidth: number,
  dpr: number,
  barColor: string,
  barAlpha: number,
  centerLineColor: string,
): void {
  ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
  ctx.clearRect(0, 0, visW, height);

  // Subtle horizontal center baseline
  const midY = height / 2;
  ctx.fillStyle = centerLineColor;
  ctx.globalAlpha = 0.45;
  ctx.fillRect(0, midY - 0.5, visW, 1);

  const barPitch = 5; // ~2.8px bar + ~2.2px gap
  const barWidth = 2.8;
  const totalBars = Math.max(24, Math.floor(trackWidth / barPitch));
  const step = trackWidth / totalBars;
  const maxBarH = Math.max(8, height - 10);

  const firstBar = Math.max(0, Math.floor(visLeft / step) - 1);
  const lastBar = Math.min(totalBars - 1, Math.ceil((visLeft + visW) / step) + 1);

  ctx.fillStyle = barColor;
  ctx.globalAlpha = barAlpha;
  ctx.beginPath();
  for (let i = firstBar; i <= lastBar; i++) {
    const amp = samplePeakRange(currentPeaks, i, totalBars);
    const h = Math.max(3, amp * maxBarH);
    const x = i * step + (step - barWidth) / 2 - visLeft;
    const y = midY - h / 2;
    ctx.roundRect(x, y, barWidth, h, 1.4);
  }
  ctx.fill();
  ctx.globalAlpha = 1;
}

function compositeWaveform(force = false): void {
  if (!unplayedCanvas || lastVisW <= 0 || lastHeight <= 0) return;
  const canvas = $("timeline-waveform-canvas");
  const targetW = unplayedCanvas.width;
  const targetH = unplayedCanvas.height;
  if (canvas.width !== targetW || canvas.height !== targetH) {
    canvas.width = targetW;
    canvas.height = targetH;
    force = true;
  }

  const playXTrack = currentPlayheadRatio * lastTrackWidth;
  const splitCssRaw = Math.max(0, Math.min(lastVisW, playXTrack - lastVisLeft));
  const splitPx = isRealAudio ? Math.round(splitCssRaw * lastDpr) : 0;
  if (!force && splitPx === lastCompositeSplitPx) return;
  lastCompositeSplitPx = splitPx;

  const ctx = canvas.getContext("2d");
  if (!ctx) return;
  ctx.setTransform(1, 0, 0, 1, 0, 0);
  ctx.clearRect(0, 0, targetW, targetH);

  if (!isRealAudio || !playedCanvas || splitPx <= 0) {
    ctx.drawImage(unplayedCanvas, 0, 0);
  } else if (splitPx >= targetW) {
    ctx.drawImage(playedCanvas, 0, 0);
  } else {
    ctx.drawImage(playedCanvas, 0, 0, splitPx, targetH, 0, 0, splitPx, targetH);
    ctx.drawImage(unplayedCanvas, splitPx, 0, targetW - splitPx, targetH, splitPx, 0, targetW - splitPx, targetH);
  }
}

/** Loads and decodes waveform peaks for the current audio URL (or resets to subtle placeholder when empty) */
export function loadWaveformForSrc(src: string, media?: MediaReadyTarget | null): void {
  if (src === currentSrcKey) return;
  currentSrcKey = src;
  decodeSeq++;
  if (decodeAbort) {
    decodeAbort.abort();
    decodeAbort = null;
  }

  if (!src) {
    isRealAudio = false;
    currentPlayheadRatio = 0;
    currentPeaks = placeholderPeaks(HIGH_RES_PEAKS);
    peaksVersion++;
    drawWaveform(true);
    return;
  }

  const cached = peakCache.get(src);
  if (cached) {
    isRealAudio = true;
    currentPeaks = cached;
    peaksVersion++;
    drawWaveform(true);
    return;
  }

  // Show muted placeholder while decoding asynchronously
  isRealAudio = false;
  currentPeaks = placeholderPeaks(HIGH_RES_PEAKS);
  peaksVersion++;
  drawWaveform(true);

  const seq = decodeSeq;
  const controller = new AbortController();
  decodeAbort = controller;
  const isLocalUrl = src.startsWith("blob:") || src.startsWith("data:");

  void (async () => {
    try {
      if (!isLocalUrl) {
        // Let <audio> grab an HTTP/1.1 connection and buffer playable frames first
        const ready = await waitForMediaReady(media, controller.signal);
        if (!ready || seq !== decodeSeq || controller.signal.aborted) return;
      }
      const fetchUrl = isLocalUrl ? src : waveformFetchUrl(src);
      const fetchInit: RequestInit = isLocalUrl
        ? { signal: controller.signal }
        : ({ signal: controller.signal, cache: "no-store", priority: "low" } as RequestInit);
      const res = await fetch(fetchUrl, fetchInit);
      if (!res.ok) return;
      const buf = await res.arrayBuffer();
      if (seq !== decodeSeq || controller.signal.aborted) return;

      const AudioCtx = window.AudioContext || (window as unknown as { webkitAudioContext?: typeof AudioContext }).webkitAudioContext;
      if (!AudioCtx) return;
      const ctx = new AudioCtx();
      try {
        const audioBuf = await ctx.decodeAudioData(buf);
        if (seq !== decodeSeq || controller.signal.aborted) return;
        const ch0 = audioBuf.getChannelData(0);
        const peaks = downsamplePeaks(ch0, HIGH_RES_PEAKS);
        rememberPeaks(src, peaks);
        isRealAudio = true;
        currentPeaks = peaks;
        peaksVersion++;
        drawWaveform(true);
      } finally {
        void ctx.close().catch(() => {});
      }
    } catch {
      // Decoding failure or abort is non-fatal: placeholder bars stay visible
    } finally {
      if (decodeAbort === controller) decodeAbort = null;
    }
  })();
}

/** Updates only the playhead progress ratio and composites the cached waveform layers in O(1) */
export function setWaveformPlayheadRatio(ratio: number): void {
  const clamped = Math.max(0, Math.min(1, Number.isFinite(ratio) ? ratio : 0));
  const pixelScale = Math.max(1000, lastTrackWidth);
  if (Math.abs(clamped - currentPlayheadRatio) * pixelScale < 0.4) return;
  currentPlayheadRatio = clamped;
  if (lastRenderKey) {
    compositeWaveform();
  } else {
    drawWaveform();
  }
}

/** Updates the visual cut-off shade overlays on the waveform track when a manual cut is pending */
export function updateWaveformCutMasks(cut: { from: number; to: number | null } | null, duration: number): void {
  const startMask = $("timeline-cut-mask-start");
  const endMask = $("timeline-cut-mask-end");
  if (!cut || !(duration > 0)) {
    startMask.hidden = true;
    endMask.hidden = true;
    return;
  }
  const startPct = timeToPercent(cut.from, duration);
  startMask.hidden = startPct <= 0.05;
  startMask.style.width = `${startPct.toFixed(2)}%`;

  const endPct = cut.to !== null ? timeToPercent(cut.to, duration) : 100;
  const trailingPct = Math.max(0, 100 - endPct);
  endMask.hidden = trailingPct <= 0.05;
  endMask.style.width = `${trailingPct.toFixed(2)}%`;
}

/** Rebuilds visible waveform bar layers when geometry, scroll, audio, or theme changed, then composites */
export function drawWaveform(force = false): void {
  const canvas = $("timeline-waveform-canvas");
  const lane = $("timeline-wave-lane");
  const viewport = $("timeline-viewport");
  const trackWidth = lane.clientWidth;
  const height = lane.clientHeight;
  if (trackWidth <= 0 || height <= 0) return;

  const vpRect = viewport.getBoundingClientRect();
  const laneRect = lane.getBoundingClientRect();
  let visLeft = vpRect.width > 0 ? Math.max(0, Math.floor(vpRect.left - laneRect.left)) : 0;
  let visRight = vpRect.width > 0 ? Math.min(trackWidth, Math.ceil(vpRect.right - laneRect.left)) : Math.min(trackWidth, MAX_CANVAS_CSS_WIDTH);
  if (visRight <= visLeft) {
    visLeft = 0;
    visRight = Math.min(trackWidth, MAX_CANVAS_CSS_WIDTH);
  }
  const visW = Math.max(1, Math.min(MAX_CANVAS_CSS_WIDTH, visRight - visLeft));
  const dpr = Math.min(window.devicePixelRatio || 1, 2);

  const renderKey = `${peaksVersion}|${isRealAudio ? 1 : 0}|${themeVersion}|${trackWidth}|${visLeft}|${visW}|${height}|${dpr}`;
  if (!force && renderKey === lastRenderKey) {
    compositeWaveform();
    return;
  }

  lastRenderKey = renderKey;
  lastTrackWidth = trackWidth;
  lastVisLeft = visLeft;
  lastVisW = visW;
  lastHeight = height;
  lastDpr = dpr;

  canvas.style.left = `${visLeft}px`;
  canvas.style.width = `${visW}px`;

  const targetW = Math.round(visW * dpr);
  const targetH = Math.round(height * dpr);
  const colors = getThemeColors();

  unplayedCanvas = ensureOffscreen(unplayedCanvas, targetW, targetH);
  const uCtx = unplayedCanvas.getContext("2d");
  if (uCtx) {
    drawBarsIntoLayer(uCtx, visLeft, visW, height, trackWidth, dpr, colors.unplayed, isRealAudio ? 0.62 : 0.28, colors.centerLine);
  }

  if (isRealAudio) {
    playedCanvas = ensureOffscreen(playedCanvas, targetW, targetH);
    const pCtx = playedCanvas.getContext("2d");
    if (pCtx) {
      drawBarsIntoLayer(pCtx, visLeft, visW, height, trackWidth, dpr, colors.played, 0.92, colors.centerLine);
    }
  } else {
    playedCanvas = null;
  }

  compositeWaveform(true);
}

export function setupStudioWaveform(): void {
  if (waveformSetupDone) return;
  waveformSetupDone = true;

  const lane = $("timeline-wave-lane");
  const viewport = $("timeline-viewport");

  if (typeof ResizeObserver !== "undefined") {
    new ResizeObserver(() => drawWaveform()).observe(lane);
    new ResizeObserver(() => drawWaveform()).observe(viewport);
  }
  viewport.addEventListener("scroll", () => drawWaveform(), { passive: true });

  // Redraw when user switches between original / dark / light themes
  new MutationObserver(() => {
    invalidateThemeColors();
    drawWaveform(true);
  }).observe(document.documentElement, {
    attributes: true,
    attributeFilter: ["data-theme"],
  });
  drawWaveform(true);
}
