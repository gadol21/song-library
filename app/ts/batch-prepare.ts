// Pure helpers for Phase 2 multi-song AI batch preparation: bulk-paste parser, row validation,
// duplicate detection, status metadata, header pill formatting, and Studio next-song navigation.
import { findDuplicateSong, findSameTitleOtherArtistSongs } from "./ai-prepare.ts";
import type { AudioMode, BatchRowSnapshot, BatchRowStatus, BatchSnapshot, Song } from "./types.ts";

export type BatchSourcePane = "file" | "link" | "search";

export interface BatchDraftRow {
  id: string;
  title: string;
  artist: string;
  audio_mode: AudioMode;
  karaoke_file?: File | null;
  karaoke_url: string;
  karaoke_picked_title?: string;
  karaoke_request?: string;
  karaoke_tab?: BatchSourcePane;
  singer_file?: File | null;
  singer_url: string;
  singer_picked_title?: string;
  singer_request?: string;
  singer_tab?: BatchSourcePane;
  lyrics?: string;
  guidance: string;
  skip: boolean;
  /** True once user explicitly toggled skip so auto-duplicate checks don't fight manual overrides. */
  skipTouched?: boolean;
  expanded?: boolean;
}

export function hasPinnedKaraokeSource(row: Pick<BatchDraftRow, "karaoke_file" | "karaoke_url">): boolean {
  return Boolean(row.karaoke_file || row.karaoke_url.trim());
}

export function hasBatchRowExtras(row: BatchDraftRow): boolean {
  return Boolean(row.karaoke_file || row.karaoke_url.trim() || row.singer_file || row.singer_url.trim() || (row.lyrics ?? "").trim() || row.guidance.trim());
}

export function isBatchRowBlank(row: BatchDraftRow): boolean {
  return !row.title.trim() && !row.artist.trim() && !hasBatchRowExtras(row);
}

/**
 * Maintains the single trailing blank row invariant in the batch setup table:
 * - Always ensures there is a blank row at the end when the list is empty or the last row has input.
 * - Collapses redundant trailing unexpanded blank rows if the user types into the last row and then clears it.
 */
export function reconcileTrailingBlankRow(rows: BatchDraftRow[], createBlank: () => BatchDraftRow): { appended: BatchDraftRow | null; removedIds: string[] } {
  const removedIds: string[] = [];
  while (rows.length > 1 && isBatchRowBlank(rows[rows.length - 1]!) && !rows[rows.length - 1]!.expanded && isBatchRowBlank(rows[rows.length - 2]!)) {
    const popped = rows.pop()!;
    removedIds.push(popped.id);
  }
  if (rows.length === 0 || !isBatchRowBlank(rows[rows.length - 1]!)) {
    const blank = createBlank();
    rows.push(blank);
    return { appended: blank, removedIds };
  }
  return { appended: null, removedIds };
}

export function formatSourceSelectionStatus(file: File | null | undefined, url: string, pickedTitle?: string): string {
  if (file) return `קובץ: ${file.name}`;
  if (url.trim()) return pickedTitle?.trim() ? `יוטיוב: ${pickedTitle.trim()}` : "קישור יוטיוב";
  return "";
}

export interface ParsedBatchLine {
  title: string;
  artist: string;
  karaoke_url?: string;
  singer_url?: string;
  guidance?: string;
}

const YOUTUBE_URL_RE = /https?:\/\/(?:www\.|m\.)?(?:youtube\.com\/\S+|youtu\.be\/\S+)/i;

const HEADER_TITLE_CELLS = new Set(["song", "title", "song title", "song name", "שיר", "שם שיר", "שם השיר"]);
const HEADER_ARTIST_CELLS = new Set(["artist", "singer", "performer", "אמן", "שם אמן", "שם האמן", "זמר", "מבצע"]);

function looksLikeHeaderRow(col0: string, col1: string): boolean {
  const a = col0.trim().toLowerCase();
  const b = col1.trim().toLowerCase();
  return (HEADER_TITLE_CELLS.has(a) && HEADER_ARTIST_CELLS.has(b)) || (HEADER_ARTIST_CELLS.has(a) && HEADER_TITLE_CELLS.has(b));
}

function stripListPrefix(line: string): string {
  return line
    .trim()
    .replace(/^(?:\d+[.)]\s+|[-*•–—]\s+)/, "")
    .trim();
}

function isYoutubeUrl(s: string): boolean {
  return YOUTUBE_URL_RE.test(s.trim());
}

/**
 * Parses a pasted multi-line song list into structured `(title, artist, optional url/guidance)` items.
 * Supports:
 * - Tab-separated rows pasted from Excel / Google Sheets (`Title\tArtist[\tURL|\tGuidance]`), skipping optional header rows
 * - Dash-separated lines (`Title - Artist`, `Title – Artist`, `Title — Artist`) while preserving hyphenated words
 * - Numbered or bulleted lines (`1. אבניבי - יזהר כהן`, `• Yesterday - The Beatles`)
 * - Title-only lines (returned with `artist: ""` so the interactive table highlights them for completion)
 */
export function parseBulkPasteLines(raw: string): ParsedBatchLine[] {
  const out: ParsedBatchLine[] = [];
  const rawLines = raw.replace(/\r\n?/g, "\n").split("\n");

  for (const rawLine of rawLines) {
    const trimmed = rawLine.trim();
    if (!trimmed) continue;

    // 1. Tab-separated (Excel / Google Sheets paste)
    if (trimmed.includes("\t")) {
      const cols = trimmed.split("\t").map((c) => c.trim());
      const col0 = stripListPrefix(cols[0] ?? "");
      const col1 = (cols[1] ?? "").trim();
      if (!col0 && !col1) continue;
      if (out.length === 0 && looksLikeHeaderRow(col0, col1)) continue;

      let karaokeUrl: string | undefined;
      let guidance: string | undefined;
      for (const extra of cols.slice(2)) {
        if (!extra) continue;
        if (!karaokeUrl && isYoutubeUrl(extra)) {
          karaokeUrl = extra;
        } else if (!guidance) {
          guidance = extra;
        }
      }
      out.push({
        title: col0,
        artist: col1,
        ...(karaokeUrl ? { karaoke_url: karaokeUrl } : {}),
        ...(guidance ? { guidance } : {}),
      });
      continue;
    }

    // 2. Plain text line (extract any trailing/inline YouTube URL first)
    let working = stripListPrefix(trimmed);
    let url: string | undefined;
    const urlMatch = working.match(YOUTUBE_URL_RE);
    if (urlMatch) {
      url = urlMatch[0];
      working = working.replace(urlMatch[0], " ").replace(/\s+/g, " ").trim();
      working = working.replace(/[-–—|:,]+$/, "").trim();
    }
    if (!working) continue;

    // Split on spaced separator: " - ", " – ", " — ", or " | "
    const sepMatch = working.match(/\s+(?:[-–—|])\s+/);
    let title = working;
    let artist = "";
    if (sepMatch && sepMatch.index !== undefined) {
      title = working.slice(0, sepMatch.index).trim();
      artist = working.slice(sepMatch.index + sepMatch[0].length).trim();
    } else if (working.includes("—") || working.includes("–")) {
      const idx = working.search(/[–—]/);
      title = working.slice(0, idx).trim();
      artist = working.slice(idx + 1).trim();
    }
    if (out.length === 0 && looksLikeHeaderRow(title, artist)) continue;
    if (!title && !artist) continue;

    out.push({
      title,
      artist,
      ...(url ? { karaoke_url: url } : {}),
    });
  }
  return out;
}

export interface BatchRowValidation {
  rowId: string;
  isBlank: boolean;
  missingTitle: boolean;
  missingArtist: boolean;
  duplicate: Song | null;
  otherArtistMatches: Song[];
  willRun: boolean;
}

export interface BatchDraftSummary {
  validations: Map<string, BatchRowValidation>;
  runnableCount: number;
  skippedCount: number;
  invalidCount: number;
  duplicateCount: number;
  otherArtistCount: number;
}

export function formatOtherArtistWarning(matches: readonly Song[]): string {
  const artists = [...new Set(matches.map((s) => (s.artist || "").trim()).filter(Boolean))];
  if (artists.length === 0) return "קיים כבר בספרייה";
  return `קיים כבר בביצוע ${artists.join(", ")}`;
}

export function validateBatchDraft(rows: readonly BatchDraftRow[], librarySongs: readonly Song[]): BatchDraftSummary {
  const validations = new Map<string, BatchRowValidation>();
  let runnableCount = 0;
  let skippedCount = 0;
  let invalidCount = 0;
  let duplicateCount = 0;
  let otherArtistCount = 0;

  for (const row of rows) {
    const title = row.title.trim();
    const artist = row.artist.trim();
    if (isBatchRowBlank(row)) {
      validations.set(row.id, {
        rowId: row.id,
        isBlank: true,
        missingTitle: false,
        missingArtist: false,
        duplicate: null,
        otherArtistMatches: [],
        willRun: false,
      });
      continue;
    }

    const duplicate = findDuplicateSong(librarySongs, title, artist);
    const otherArtistMatches = duplicate ? [] : findSameTitleOtherArtistSongs(librarySongs, title, artist);
    if (duplicate) duplicateCount++;
    const missingTitle = !title;
    const missingArtist = !artist;

    if (row.skip) {
      skippedCount++;
      validations.set(row.id, {
        rowId: row.id,
        isBlank: false,
        missingTitle,
        missingArtist,
        duplicate,
        otherArtistMatches,
        willRun: false,
      });
      continue;
    }

    if (otherArtistMatches.length > 0) otherArtistCount++;
    const valid = !missingTitle && !missingArtist;
    if (valid) runnableCount++;
    else invalidCount++;

    validations.set(row.id, {
      rowId: row.id,
      isBlank: false,
      missingTitle,
      missingArtist,
      duplicate,
      otherArtistMatches,
      willRun: valid,
    });
  }

  return { validations, runnableCount, skippedCount, invalidCount, duplicateCount, otherArtistCount };
}

export interface BatchRowStatusMeta {
  label: string;
  cssClass: string;
  iconName: "clock" | "sparkles" | "check-circle" | "alert" | "x-circle" | "square" | "check";
}

export function batchRowStatusMeta(status: BatchRowStatus): BatchRowStatusMeta {
  switch (status) {
    case "queued":
      return { label: "בתור", cssClass: "batch-status-queued", iconName: "clock" };
    case "in_progress":
      return { label: "בעבודה", cssClass: "batch-status-running", iconName: "sparkles" };
    case "needs_review":
      return { label: "ממתין לבדיקה", cssClass: "batch-status-review", iconName: "sparkles" };
    case "needs_attention":
      return { label: "דורש טיפול", cssClass: "batch-status-attention", iconName: "alert" };
    case "approved":
      return { label: "אושר", cssClass: "batch-status-approved", iconName: "check-circle" };
    case "skipped":
      return { label: "דולג", cssClass: "batch-status-skipped", iconName: "check" };
    case "failed":
      return { label: "שגיאה", cssClass: "batch-status-failed", iconName: "x-circle" };
    case "cancelled":
      return { label: "בוטל", cssClass: "batch-status-cancelled", iconName: "square" };
  }
}

export function isBatchRowReviewable(row: Pick<BatchRowSnapshot, "status" | "song_id">): boolean {
  return !!row.song_id && (row.status === "needs_review" || row.status === "needs_attention");
}

/**
 * Picks the next song to review in Studio for "אשר ועבור לבא בתור":
 * prioritizes ready (`needs_review`) rows after `currentSongId` (wrapping around), then `needs_attention` rows.
 */
export function findNextBatchReviewRow(batch: BatchSnapshot | null, currentSongId?: string | null): BatchRowSnapshot | null {
  if (!batch) return null;
  const rows = batch.rows;
  const currentIdx = currentSongId ? rows.findIndex((r) => r.song_id === currentSongId) : -1;
  const ordered = currentIdx >= 0 ? [...rows.slice(currentIdx + 1), ...rows.slice(0, currentIdx)] : rows;

  const ready = ordered.find((r) => r.song_id && r.song_id !== currentSongId && r.status === "needs_review");
  if (ready) return ready;
  const attention = ordered.find((r) => r.song_id && r.song_id !== currentSongId && r.status === "needs_attention");
  return attention ?? null;
}

/** Counts how many songs in the batch are currently open for review (excluding `excludeSongId` if given). */
export function countRemainingBatchReviews(batch: BatchSnapshot | null, excludeSongId?: string | null): number {
  if (!batch) return 0;
  return batch.rows.filter((r) => isBatchRowReviewable(r) && r.song_id !== excludeSongId).length;
}

/** Concise Hebrew status label for the top-header live batch pill (`""` when nothing needs attention or is running). */
export function formatBatchHeaderPill(batch: BatchSnapshot | null): string {
  if (!batch) return "";
  const c = batch.counts;
  const runnable = Math.max(1, c.total - c.skipped);
  const ready = c.needs_review + c.needs_attention;
  const finished = c.needs_review + c.needs_attention + c.approved + c.failed + c.cancelled;

  if (batch.state === "paused_bot_check") {
    return "הכנה מרובה: מושהה (נדרשת התחברות ליוטיוב)";
  }
  if (batch.state === "paused") {
    return `הכנה מרובה: מושהה (${finished}/${runnable})`;
  }
  if (batch.state === "running") {
    if (ready > 0) {
      return `הכנה מרובה: ${finished}/${runnable} · ${ready} לבדיקה`;
    }
    return `הכנה מרובה: ${c.in_progress} בעבודה (${finished}/${runnable})`;
  }
  if (ready > 0) {
    return ready === 1 ? "הכנה מרובה: שיר 1 ממתין לבדיקה" : `הכנה מרובה: ${ready} שירים ממתינים לבדיקה`;
  }
  return "";
}

export interface DashTooltipRect {
  left: number;
  right: number;
  top: number;
  bottom: number;
}

export interface DashTooltipPlacementInput {
  trigger: DashTooltipRect;
  tooltipWidth: number;
  tooltipHeight: number;
  viewportWidth: number;
  viewportHeight: number;
  rtl: boolean;
  gap?: number;
  margin?: number;
}

export interface DashTooltipPlacement {
  left: number;
  top: number;
  below: boolean;
}

/**
 * Places a floating tooltip above its truncated table cell (flipping below when near the top),
 * aligned to the cell's inline-start edge (right in RTL, left in LTR) and clamped inside the viewport.
 */
export function computeDashTooltipPosition(input: DashTooltipPlacementInput): DashTooltipPlacement {
  const gap = input.gap ?? 8;
  const margin = input.margin ?? 12;
  const maxLeft = Math.max(margin, input.viewportWidth - input.tooltipWidth - margin);
  const rawLeft = input.rtl ? input.trigger.right - input.tooltipWidth : input.trigger.left;
  const left = Math.round(Math.max(margin, Math.min(maxLeft, rawLeft)));

  const aboveTop = input.trigger.top - input.tooltipHeight - gap;
  const maxTop = Math.max(margin, input.viewportHeight - input.tooltipHeight - margin);
  if (aboveTop >= margin) {
    return { left, top: Math.round(aboveTop), below: false };
  }
  const belowTop = input.trigger.bottom + gap;
  if (belowTop + input.tooltipHeight + margin <= input.viewportHeight) {
    return { left, top: Math.round(belowTop), below: true };
  }
  const spaceAbove = input.trigger.top - margin;
  const spaceBelow = input.viewportHeight - input.trigger.bottom - margin;
  if (spaceBelow >= spaceAbove) {
    return { left, top: Math.round(Math.max(margin, Math.min(maxTop, belowTop))), below: true };
  }
  return { left, top: Math.round(Math.max(margin, Math.min(maxTop, aboveTop))), below: false };
}
