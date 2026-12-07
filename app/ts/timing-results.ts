// Putting the server's automatic word timing into the studio's verses.
import { round2 } from "./format.ts";
import type { Line, Verse } from "./types.ts";
import { refreshWordTimes, setWordStart, timedNeighbours, verseHasWords, verseWords } from "./words.ts";

/** When a verse starts and ends, as the server found it (null: no word of the verse was found) */
export interface VerseTiming {
  start_time: number | null;
  end_time: number | null;
}

export type TimingSource = "forced_alignment" | "scribe";

/** One complete timing result returned by the server so the user can switch between Forced Alignment and Scribe */
export interface TimingVersion {
  verses: string[];
  timings: VerseTiming[];
  lines?: (Line[] | null | undefined)[];
}

export type TimingVersions = Partial<Record<TimingSource, TimingVersion>>;

export type ForcedAlignmentLevel = "good" | "partial" | "poor";

export type ForcedAlignmentWordStatus = "ok" | "mismatch" | "low_confidence" | "collapsed" | "stretched" | "unheard";

export type ForcedAlignmentConfidence = "high" | "medium" | "low";

export interface ForcedAlignmentWordQuality {
  text: string;
  status: ForcedAlignmentWordStatus;
  fa_start: number | null;
  fa_end: number | null;
  scribe_start: number | null;
  scribe_end: number | null;
  loss?: number | null;
  confidence?: ForcedAlignmentConfidence | null;
}

export interface ForcedAlignmentLineIssue {
  verse?: number;
  line: number;
  text: string;
  reason: string;
}

export interface ForcedAlignmentVerseQuality {
  verse: number;
  status: "good" | "partial" | "unfitted";
  properly_timed: number;
  total_words: number;
  shared_anchors: number;
  agreeing_anchors: number;
  reason: string;
  unfitted_lines: ForcedAlignmentLineIssue[];
  lines?: ForcedAlignmentWordQuality[][];
}

export interface ForcedAlignmentQuality {
  accepted: boolean;
  level: ForcedAlignmentLevel;
  reason: string;
  properly_timed: number;
  total_words: number;
  shared_anchors: number;
  agreeing_anchors: number;
  loss: number;
  median_loss?: number | null;
  unfitted_verses: number[];
  unfitted_lines: ForcedAlignmentLineIssue[];
  /** Shift applied to map singer-timeline timestamps onto the karaoke timeline (karaoke = singer + offset_seconds) */
  offset_seconds?: number;
  verses: ForcedAlignmentVerseQuality[];
}

/** Human-readable Hebrew label for a word's relative alignment confidence */
export function formatConfidenceLabel(confidence: ForcedAlignmentConfidence | null | undefined): string | null {
  if (confidence === "high") return "גבוה";
  if (confidence === "medium") return "בינוני";
  if (confidence === "low") return "נמוך";
  return null;
}

/** Counts ok, mismatch (diverged from Scribe), lowConfidence (high relative loss), and bad (collapsed/stretched/unheard) words */
export function countWordStatuses(q: ForcedAlignmentQuality): { ok: number; mismatch: number; lowConfidence: number; bad: number } {
  let ok = 0;
  let mismatch = 0;
  let lowConfidence = 0;
  let bad = 0;
  for (const v of q.verses) {
    for (const line of v.lines ?? []) {
      for (const w of line) {
        if (w.status === "ok") ok++;
        else if (w.status === "mismatch") mismatch++;
        else if (w.status === "low_confidence") lowConfidence++;
        else bad++;
      }
    }
  }
  return { ok, mismatch, lowConfidence, bad };
}

const FA_REASON_HE: Record<string, string> = {
  collapsed_or_missing: "מילים נדחסו או חסרות",
  mismatched_with_scribe: "שונה מהשירה שנשמעה בתמלול",
  not_heard_by_scribe: "הבית לא זוהה בהקלטת השירה",
  unfitted_lines: "חלק מהשורות לא הותאמו היטב",
  low_properly_timed_share: "חלק מהמילים לא תוזמנו היטב",
  low_anchor_agreement: "פער מול התמלול",
  low_confidence: "ביטחון התאמה נמוך בחלק מהמילים",
  too_few_scribe_anchors: "מעט מדי מילים משותפות עם התמלול",
  omitted_repeats: "זוהו חזרות חסרות במילים",
};

/** Short summary and tooltip for the Forced Alignment quality badge in the switcher bar and dialog */
export function formatQualitySummary(q: ForcedAlignmentQuality): { level: ForcedAlignmentLevel; label: string; detail: string } {
  const pct = q.total_words > 0 ? Math.round((q.properly_timed / q.total_words) * 100) : 0;
  const anchorPct = q.shared_anchors > 0 ? Math.round((q.agreeing_anchors / q.shared_anchors) * 100) : null;
  const levelText = q.level === "good" ? "איכות גבוהה" : q.level === "partial" ? "איכות חלקית" : "איכות נמוכה";
  const issues: string[] = [];
  if (q.unfitted_verses.length === 1) issues.push(`בית ${q.unfitted_verses[0]! + 1} לא הותאם`);
  else if (q.unfitted_verses.length > 1) issues.push(`${q.unfitted_verses.length} בתים לא הותאמו`);
  const badLines = q.unfitted_lines.filter((l) => l.reason !== "mismatched_with_scribe");
  const mismatchLines = q.unfitted_lines.filter((l) => l.reason === "mismatched_with_scribe");
  if (badLines.length === 1) issues.push("שורה 1 לא הותאמה");
  else if (badLines.length > 1) issues.push(`${badLines.length} שורות לא הותאמו`);
  if (mismatchLines.length === 1) issues.push("פער מול התמלול בשורה 1");
  else if (mismatchLines.length > 1) issues.push(`פער מול התמלול ב-${mismatchLines.length} שורות`);

  const label = issues.length ? `${levelText} · ${issues.join(", ")}` : `${levelText} · ${pct}% הותאמו`;
  const detailParts = [`${q.properly_timed}/${q.total_words} מילים תוזמנו (${pct}%)`];
  if (anchorPct !== null) detailParts.push(`הסכמה עם התמלול: ${q.agreeing_anchors}/${q.shared_anchors} (${anchorPct}%)`);
  if (q.reason !== "ok" && FA_REASON_HE[q.reason]) detailParts.push(FA_REASON_HE[q.reason]!);
  return { level: q.level, label, detail: detailParts.join(" · ") };
}

/** Per-verse quality warning badge for the studio's verses list (null when the verse fitted cleanly) */
export function verseQualityBadge(v: ForcedAlignmentVerseQuality | undefined): { kind: "unfitted" | "partial"; text: string; title: string } | null {
  if (!v || v.status === "good") return null;
  const why = FA_REASON_HE[v.reason] || "התאמה חלשה לשירה";
  if (v.status === "unfitted") {
    return {
      kind: "unfitted",
      text: "לא הותאם היטב",
      title: `התאמה ישירה: ${why} (${v.properly_timed}/${v.total_words} מילים)`,
    };
  }
  const onlyScribeMismatch = v.unfitted_lines.length > 0 && v.unfitted_lines.every((l) => l.reason === "mismatched_with_scribe");
  if (v.unfitted_lines.length === 1) {
    const line = v.unfitted_lines[0]!;
    return {
      kind: "partial",
      text: onlyScribeMismatch ? `פער מול התמלול בשורה ${line.line + 1}` : `שורה ${line.line + 1} לא הותאמה`,
      title: `התאמה ישירה: שורה ${line.line + 1} (${FA_REASON_HE[line.reason] || why})`,
    };
  }
  if (v.unfitted_lines.length > 1) {
    const nums = v.unfitted_lines.map((l) => l.line + 1).join(", ");
    return {
      kind: "partial",
      text: onlyScribeMismatch ? `פער מול התמלול בשורות ${nums}` : `שורות ${nums} לא הותאמו`,
      title: onlyScribeMismatch ? `התאמה ישירה: פער מול התמלול בשורות ${nums}` : `התאמה ישירה: שורות ${nums} לא הותאמו היטב`,
    };
  }
  const partialText = v.reason === "mismatched_with_scribe" || v.reason === "low_anchor_agreement" ? "פער מול התמלול" : "התאמה חלקית";
  return {
    kind: "partial",
    text: partialText,
    title: `התאמה ישירה: ${why} (${v.properly_timed}/${v.total_words} מילים)`,
  };
}

/** Gives every verse its times and word timing; returns how many verses got a start. */
export function applyTimings(verses: Verse[], timings: VerseTiming[], lines: (Line[] | null | undefined)[] | undefined): number {
  let timed = 0;
  timings.forEach((timing, i) => {
    const verse = verses[i]!;
    verse.start_time = timing.start_time;
    verse.end_time = timing.end_time;
    delete verse.lines;
    const verseLines = lines && lines[i];
    if (verseLines) verse.lines = structuredClone(verseLines);
    if (timing.start_time !== null) timed++;
  });
  return timed;
}

/** A repeated verse (or verse ending, or minified-verse expansion) heard in the recording that is not written in the lyrics */
export interface SuggestedRepeat {
  after_verse: number | null;
  /** When set, replace this 0-based verse with `text` (expanding a minified verse) instead of inserting a new verse */
  replace_verse?: number | null;
  source_verse: number;
  from_line: number;
  text: string;
  start_time: number;
  end_time: number;
  heard: string;
  message: string;
}

/**
 * Returns a new list of verse texts with the chosen repeat/expansion suggestions applied.
 * Entries with `replace_verse` replace that 0-based verse in place; all other entries are inserted after
 * `after_verse` (or before the first verse when `after_verse` is `null`).
 */
export function insertSuggestedRepeats(
  verseTexts: readonly string[],
  repeats: readonly Pick<SuggestedRepeat, "after_verse" | "replace_verse" | "text">[],
): string[] {
  const replacements = new Map<number, string>();
  const insertions: Pick<SuggestedRepeat, "after_verse" | "text">[] = [];
  for (const r of repeats) {
    if (r.replace_verse !== undefined && r.replace_verse !== null) {
      replacements.set(r.replace_verse, r.text);
    } else {
      insertions.push(r);
    }
  }
  const out: string[] = [];
  for (const r of insertions) if (r.after_verse === null) out.push(r.text);
  verseTexts.forEach((text, i) => {
    out.push(replacements.get(i) ?? text);
    for (const r of insertions) if (r.after_verse === i) out.push(r.text);
  });
  return out;
}

/** A verse written in ellipsis shorthand (e.g. "הכל פתוח עוד לא מאוחר...") that matches the opening of a longer verse */
export interface MinifiedVerseMatch {
  target_verse: number;
  source_verse: number;
  short_text: string;
  expanded_text: string;
}

function normalizeVerseWords(text: string): string[] {
  return text
    .replace(/[\u0591-\u05C7]/g, "")
    .toLowerCase()
    .split(/\s+/)
    .map((w) => w.replace(/[^\p{L}\p{N}]+/gu, ""))
    .filter((w) => w.length > 0);
}

/**
 * Finds verses that end with an ellipsis (`...` or `…`) and whose words are an exact strict prefix of a longer
 * verse in the same song (preferring the earliest matching full verse).
 */
export function findMinifiedVerses(verseTexts: readonly string[]): MinifiedVerseMatch[] {
  const normalized = verseTexts.map(normalizeVerseWords);
  const matches: MinifiedVerseMatch[] = [];
  for (let i = 0; i < verseTexts.length; i++) {
    const trimmed = verseTexts[i].trim();
    if (!/(?:\.{3}|…)\s*$/.test(trimmed)) continue;
    const shortWords = normalized[i];
    if (shortWords.length < 2) continue;
    const shortLines = trimmed.split("\n").filter((l) => l.trim().length > 0).length;
    let source = -1;
    for (let j = 0; j < verseTexts.length; j++) {
      if (j === i) continue;
      const fullWords = normalized[j];
      if (fullWords.length < shortWords.length + 2) continue;
      const fullLines = verseTexts[j].split("\n").filter((l) => l.trim().length > 0).length;
      if (fullLines <= shortLines) continue;
      if (shortWords.every((w, k) => fullWords[k] === w)) {
        source = j;
        break;
      }
    }
    if (source !== -1) {
      matches.push({
        target_verse: i,
        source_verse: source,
        short_text: trimmed,
        expanded_text: verseTexts[source],
      });
    }
  }
  return matches;
}

/** Returns a new verse list with the given minified verses expanded to their matched full texts. */
export function expandMinifiedVerses(verseTexts: readonly string[], matches: readonly MinifiedVerseMatch[]): string[] {
  if (matches.length === 0) return [...verseTexts];
  const byIndex = new Map(matches.map((m) => [m.target_verse, m.expanded_text]));
  return verseTexts.map((t, i) => byIndex.get(i) ?? t);
}

/**
 * Where a verse is in the server's answer when it timed the whole song: repeats that the lyrics leave out come back as
 * extra verses, so the verse is further down by the ones inserted before it.
 */
export function positionAfterInsertions(index: number, inserted: readonly { index: number }[]): number {
  let at = index;
  for (const ins of inserted) if (ins.index <= at) at++;
  return at;
}

/**
 * Gives one verse the times found for it when it was timed again. It stays between its neighbours, its words keep to its
 * new bounds, and the timed verse before it ends earlier than it starts.
 */
export function applyRetiming(verses: Verse[], verse: Verse, timing: { start_time: number; end_time: number | null }, lines: Line[] | null | undefined): void {
  const { before, after } = timedNeighbours(verses, verses.indexOf(verse));
  verse.start_time = before ? Math.max(timing.start_time, round2(before.start_time! + 0.1)) : timing.start_time;
  verse.end_time = timing.end_time;
  if (after) verse.end_time = round2(Math.max(verse.start_time + 0.1, Math.min(verse.end_time!, after.start_time! - 0.1)));
  delete verse.lines;
  if (lines) verse.lines = lines;
  if (verseHasWords(verse)) {
    // Words keep to the verse's new bounds, and the verse before it ends earlier than this one starts
    verseWords(verse).forEach(({ word }) => {
      word.start_time = round2(Math.max(word.start_time, verse.start_time!));
    });
    refreshWordTimes(verse);
  }
  if (before && typeof before.end_time === "number" && before.end_time > verse.start_time - 0.05) {
    before.end_time = round2(Math.max(before.start_time! + 0.1, verse.start_time - 0.1));
    if (verseHasWords(before)) refreshWordTimes(before);
  }
}

const TIMING_MATCH_EPS = 0.015;

/** Full playable [start, end] range of a verse for the Forced Alignment review dialog */
export function versePlayableRange(v: ForcedAlignmentVerseQuality, verse?: Verse): { start: number; end: number | null } | null {
  if (verse && verse.start_time !== null && verse.start_time !== undefined) {
    const start = verse.start_time;
    let end: number | null = typeof verse.end_time === "number" && verse.end_time > start ? verse.end_time : null;
    if (end === null && Array.isArray(verse.lines)) {
      for (let li = verse.lines.length - 1; li >= 0; li--) {
        const words = verse.lines[li]?.words;
        if (words && words.length > 0) {
          const last = words[words.length - 1]!;
          const candidate = Math.max(last.end_time, last.start_time);
          if (candidate > start) end = candidate;
          break;
        }
      }
    }
    return { start, end };
  }
  let minStart = Infinity;
  let maxEnd = -Infinity;
  for (const line of v.lines ?? []) {
    for (const w of line) {
      if (w.fa_start !== null) {
        minStart = Math.min(minStart, w.fa_start);
        maxEnd = Math.max(maxEnd, w.fa_end ?? w.fa_start);
      }
    }
  }
  if (Number.isFinite(minStart)) {
    return { start: minStart, end: maxEnd > minStart ? maxEnd : null };
  }
  for (const line of v.lines ?? []) {
    for (const w of line) {
      if (w.scribe_start !== null) {
        minStart = Math.min(minStart, w.scribe_start);
        maxEnd = Math.max(maxEnd, w.scribe_end ?? w.scribe_start);
      }
    }
  }
  if (Number.isFinite(minStart)) {
    return { start: minStart, end: maxEnd > minStart ? maxEnd : null };
  }
  return null;
}

/** Replaces a single word's timing in `verses[vi]` from the chosen timing version (Scribe or Forced Alignment) */
export function applyWordTimingFromVersion(
  verses: Verse[],
  vi: number,
  li: number,
  wi: number,
  versions: TimingVersions | null | undefined,
  source: TimingSource,
): boolean {
  const verse = verses[vi];
  if (!verse || !verseHasWords(verse)) return false;
  const targetWord = versions?.[source]?.lines?.[vi]?.[li]?.words?.[wi];
  if (!targetWord || typeof targetWord.start_time !== "number" || !Number.isFinite(targetWord.start_time)) return false;
  const currentWord = verse.lines[li]?.words?.[wi];
  if (!currentWord) return false;
  const all = verseWords(verse);
  const isLast = all.length > 0 && all[all.length - 1]!.li === li && all[all.length - 1]!.wi === wi;
  setWordStart(verses, verse, { li, wi }, targetWord.start_time);
  if (isLast && typeof targetWord.end_time === "number" && Number.isFinite(targetWord.end_time)) {
    const { after } = timedNeighbours(verses, vi);
    const nextCap = after ? round2(after.start_time! - 0.05) : Infinity;
    const desiredEnd = round2(Math.min(Math.max(currentWord.start_time + 0.1, targetWord.end_time), nextCap));
    verse.end_time = desiredEnd;
    currentWord.end_time = desiredEnd;
    refreshWordTimes(verse);
  }
  return true;
}

/** Replaces an entire verse's timing in `verses[vi]` from the chosen timing version (Scribe or Forced Alignment) */
export function applyVerseTimingFromVersion(verses: Verse[], vi: number, versions: TimingVersions | null | undefined, source: TimingSource): boolean {
  const version = versions?.[source];
  const verse = verses[vi];
  const timing = version?.timings?.[vi];
  if (!version || !verse || !timing || timing.start_time === null || timing.start_time === undefined) return false;
  verse.start_time = timing.start_time;
  verse.end_time = timing.end_time;
  delete verse.lines;
  const lines = version.lines?.[vi];
  if (lines) verse.lines = structuredClone(lines);
  return true;
}

export type WordTimingSource = "forced_alignment" | "scribe" | "custom" | "none";

/** Detects which timing version a single word currently matches */
export function detectWordTimingSource(
  verse: Verse | undefined,
  vi: number,
  li: number,
  wi: number,
  versions: TimingVersions | null | undefined,
): WordTimingSource {
  const cur = verse?.lines?.[li]?.words?.[wi]?.start_time;
  if (typeof cur !== "number") return "none";
  const fa = versions?.forced_alignment?.lines?.[vi]?.[li]?.words?.[wi]?.start_time;
  const sc = versions?.scribe?.lines?.[vi]?.[li]?.words?.[wi]?.start_time;
  const matchesFa = typeof fa === "number" && Math.abs(cur - fa) < TIMING_MATCH_EPS;
  const matchesSc = typeof sc === "number" && Math.abs(cur - sc) < TIMING_MATCH_EPS;
  if (matchesFa && matchesSc) return "forced_alignment";
  if (matchesSc) return "scribe";
  if (matchesFa) return "forced_alignment";
  return "custom";
}

export type VerseTimingState = "forced_alignment" | "scribe" | "mixed" | "cleared" | "custom";

/** Detects whether a verse currently uses Forced Alignment, Scribe, a mix of both, custom edits, or is cleared */
export function detectVerseTimingState(
  verse: Verse | undefined,
  vi: number,
  versions: TimingVersions | null | undefined,
  clampedScribeKeys?: ReadonlySet<string>,
): VerseTimingState {
  if (!verse || verse.start_time === null || verse.start_time === undefined) return "cleared";
  if (verseHasWords(verse) && versions?.forced_alignment?.lines?.[vi] && versions?.scribe?.lines?.[vi]) {
    let differing = 0;
    let onScribe = 0;
    let onFa = 0;
    for (const { li, wi } of verseWords(verse)) {
      const fa = versions.forced_alignment.lines[vi]?.[li]?.words?.[wi]?.start_time;
      const sc = versions.scribe.lines[vi]?.[li]?.words?.[wi]?.start_time;
      if (typeof fa !== "number" || typeof sc !== "number" || Math.abs(fa - sc) < TIMING_MATCH_EPS) continue;
      differing++;
      const src = detectWordTimingSource(verse, vi, li, wi, versions);
      if (src === "scribe" || (src === "custom" && clampedScribeKeys?.has(`${vi}:${li}:${wi}`))) onScribe++;
      else if (src === "forced_alignment") onFa++;
    }
    if (differing > 0) {
      if (onScribe === differing) return "scribe";
      if (onFa === differing) return "forced_alignment";
      if (onScribe > 0) return "mixed";
      return "custom";
    }
    return "forced_alignment";
  }
  const faStart = versions?.forced_alignment?.timings?.[vi]?.start_time;
  const scStart = versions?.scribe?.timings?.[vi]?.start_time;
  const matchesFa = typeof faStart === "number" && Math.abs(verse.start_time - faStart) < TIMING_MATCH_EPS;
  const matchesSc = typeof scStart === "number" && Math.abs(verse.start_time - scStart) < TIMING_MATCH_EPS;
  if (matchesSc && !matchesFa) return "scribe";
  if (matchesFa) return "forced_alignment";
  return "custom";
}
