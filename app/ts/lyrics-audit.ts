import { formatClock } from "./format.ts";
import type { LyricsAudit, LyricsAuditChange } from "./types.ts";

// Pure logic for the Gemini audio-vs-lyrics audit review dialog (no DOM).

export interface AuditChangeSelection {
  checked: boolean;
  /** User-edited text from the proposed textarea (verses separated by blank lines); ignored for "delete" */
  editedText: string;
}

/** True when the audit found concrete differences worth showing the user for approval */
export function hasActionableAudit(audit: LyricsAudit | null | undefined): audit is LyricsAudit {
  return !!audit && audit.overall_match !== "exact" && Array.isArray(audit.changes) && audit.changes.length > 0;
}

/** Returns the original written verse texts covered by a replace/delete change (empty for insert) */
export function originalVersesForChange(sentTexts: readonly string[], change: LyricsAuditChange): string[] {
  if (change.kind === "insert" || change.from_verse == null || change.to_verse == null) return [];
  const start = Math.max(0, change.from_verse - 1);
  const end = Math.min(sentTexts.length, change.to_verse);
  return start < end ? sentTexts.slice(start, end) : [];
}

/** Splits an edited textarea block into clean non-empty verses separated by blank lines */
export function splitEditedVerses(text: string): string[] {
  return text
    .replace(/\r\n/g, "\n")
    .split(/\n\s*\n+/)
    .map((block) =>
      block
        .split("\n")
        .map((line) => line.trim())
        .filter(Boolean)
        .join("\n"),
    )
    .filter(Boolean);
}

/**
 * Applies only the checked audit changes (using each change's inline-edited text) to `sentTexts`,
 * returning the updated verse list without mutating `sentTexts`.
 */
export function applyLyricsAuditChanges(
  sentTexts: readonly string[],
  changes: readonly LyricsAuditChange[],
  selections: readonly AuditChangeSelection[],
): string[] {
  const n = sentTexts.length;
  // Build per-verse replacement slots and after-verse insertions (index 0 = before verse 1)
  const replacedBy = new Map<number, { end: number; verses: string[] }>();
  const insertsAfter = new Map<number, string[][]>();

  for (let i = 0; i < changes.length; i++) {
    const sel = selections[i];
    if (!sel?.checked) continue;
    const c = changes[i]!;
    if (c.kind === "insert") {
      const after = Math.max(0, Math.min(n, c.after_verse ?? n));
      const verses = splitEditedVerses(sel.editedText);
      if (verses.length === 0) continue;
      const list = insertsAfter.get(after) ?? [];
      list.push(verses);
      insertsAfter.set(after, list);
    } else if (c.from_verse != null && c.to_verse != null) {
      const from = Math.max(1, Math.min(n, c.from_verse));
      const to = Math.max(from, Math.min(n, c.to_verse));
      const verses = c.kind === "delete" ? [] : splitEditedVerses(sel.editedText);
      replacedBy.set(from, { end: to, verses });
    }
  }

  const out: string[] = [];
  const pushInserts = (after: number) => {
    const groups = insertsAfter.get(after);
    if (!groups) return;
    for (const g of groups) out.push(...g);
  };

  pushInserts(0);
  let v = 1;
  while (v <= n) {
    const rep = replacedBy.get(v);
    if (rep) {
      out.push(...rep.verses);
      for (let k = v; k <= rep.end; k++) pushInserts(k);
      v = rep.end + 1;
    } else {
      out.push(sentTexts[v - 1]!);
      pushInserts(v);
      v += 1;
    }
  }
  return out;
}

/** Formats a singer-audio snippet range like "1:24–1:42" (or "1:24" when end is missing) */
export function formatAudioRange(start: number | null | undefined, end: number | null | undefined): string {
  if (start == null || !Number.isFinite(start) || start < 0) return "";
  const s = formatClock(start);
  if (end != null && Number.isFinite(end) && end > start + 0.5) {
    return `${s}–${formatClock(end)}`;
  }
  return s;
}

/** Formats sorted 1-based verse numbers cleanly (e.g. [1, 2, 6] -> "1, 2, 6") */
export function formatVerseList(verses: readonly number[]): string {
  return [...verses].sort((a, b) => a - b).join(", ");
}
