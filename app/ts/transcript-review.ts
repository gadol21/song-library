import { round2 } from "./format.ts";
import type { ForcedAlignmentQuality, TimingSource } from "./timing-results.ts";
import type { Line, Verse } from "./types.ts";
import { refreshWordTimes, WORD_GAP } from "./words.ts";

// Checking the speech-to-text against the lyrics. The transcript says when each word was sung, so the times are right even
// when the words it heard are wrong; the lyrics have the right words. This pairs the two: the words that were heard are
// cut into groups, each group standing for some words of the lyrics, and the lyrics' words get the group's time.
// Pure logic (no DOM); the dialog is in transcript-review-dialog.ts.

/** The same lead the server subtracts from every word start (word_timing.rs `LEAD_SECONDS`, the UI's WORD_LEAD_SECONDS) */
export const HEARD_LEAD_SECONDS = 0.2;

/** A word the speech-to-text heard, with its times on the karaoke timeline */
export interface HeardWord {
  text: string;
  start: number;
  end: number;
}

/** A word of the lyrics: its text with the punctuation around it, and where it is */
export interface Token {
  verse: number;
  line: number;
  text: string;
}

/**
 * Some of the heard words and some of the lyrics' words that mean the same thing. Both sequences are cut into runs in order,
 * so a group is just two counts: how many heard words and how many lyric words it takes. A group with no lyric words is
 * something heard that the lyrics do not have; one with no heard words is a lyric word nobody was heard to sing.
 */
export interface Group {
  heard: number;
  tokens: number;
}

export type GroupStatus = "ok" | "fix" | "extra" | "missing";

const letters = (s: string): string => s.toLowerCase().replace(/[^\p{L}\p{N}]/gu, "");

// ---------- Reading the inputs ----------

/** The heard words of a stored/received transcript (the whole Scribe answer with `offset_seconds`) on the karaoke timeline */
export function heardWordsOf(transcript: unknown): HeardWord[] {
  const t = transcript as { offset_seconds?: unknown; response?: { words?: unknown } } | null;
  const words = t?.response?.words;
  if (!Array.isArray(words)) return [];
  const shift = (typeof t?.offset_seconds === "number" ? t.offset_seconds : 0) - HEARD_LEAD_SECONDS;
  const heard: HeardWord[] = [];
  for (const w of words as { text?: unknown; start?: unknown; end?: unknown; type?: unknown }[]) {
    if (w.type !== "word" || typeof w.text !== "string" || typeof w.start !== "number" || typeof w.end !== "number") continue;
    if (!letters(w.text)) continue;
    heard.push({
      text: w.text.replace(/^[^\p{L}\p{N}]+|[^\p{L}\p{N}]+$/gu, ""),
      start: Math.max(0, round2(w.start + shift)),
      end: Math.max(0, round2(w.end + shift)),
    });
  }
  return heard;
}

/** Original line index each lyric token came from (used to merge a split line back if an added line is undone) */
const initialLine = new WeakMap<Token, number>();

/** The words of every verse in order. A piece of punctuation standing alone belongs to the word before it. */
export function tokensOf(verses: readonly { text: string }[]): Token[] {
  const tokens: Token[] = [];
  verses.forEach((verse, vi) => {
    verse.text
      .split("\n")
      .map((l) => l.trim())
      .filter(Boolean)
      .forEach((line, li) => {
        const first = tokens.length;
        for (const piece of line.split(/\s+/)) {
          if (!letters(piece) && tokens.length > first) {
            tokens[tokens.length - 1]!.text += ` ${piece}`;
          } else {
            const token: Token = { verse: vi, line: li, text: piece };
            initialLine.set(token, li);
            tokens.push(token);
          }
        }
      });
  });
  return tokens;
}

// ---------- Pairing ----------

function levenshtein(a: string, b: string): number {
  const prev = Array.from({ length: b.length + 1 }, (_, i) => i);
  for (let i = 1; i <= a.length; i++) {
    let diag = prev[0]!;
    prev[0] = i;
    for (let j = 1; j <= b.length; j++) {
      const up = prev[j]!;
      prev[j] = Math.min(up + 1, prev[j - 1]! + 1, diag + (a[i - 1] === b[j - 1] ? 0 : 1));
      diag = up;
    }
  }
  return prev[b.length]!;
}

const dissimilarity = (a: string, b: string): number => (a === b ? 0 : levenshtein(a, b) / Math.max(a.length, b.length, 1));

/** Heard words and lyric words taken together in one step, as (heard, lyric words) */
const STEPS: readonly (readonly [number, number])[] = [
  [1, 1],
  [2, 1],
  [1, 2],
  [3, 1],
  [1, 3],
  [1, 0],
  [0, 1],
];
/** What an unpaired word costs; more than any pair of different words, so a wrong word is swapped, not dropped and added */
const UNPAIRED = 1;
/** What taking several words together costs on top of how different they are (so that equal words stay one to one) */
const GROUPING = 0.6;

/** The best cutting of the two sequences into groups (dynamic programming, like aligning two strings) */
export function alignGroups(heard: readonly string[], lyrics: readonly string[]): Group[] {
  const h = heard.map(letters);
  const l = lyrics.map(letters);
  const n = h.length;
  const m = l.length;
  const width = m + 1;
  const cost = new Float64Array((n + 1) * width).fill(Infinity);
  const from = new Int8Array((n + 1) * width).fill(-1);
  cost[0] = 0;
  for (let i = 0; i <= n; i++) {
    for (let j = 0; j <= m; j++) {
      const here = cost[i * width + j]!;
      if (here === Infinity) continue;
      STEPS.forEach(([a, b], s) => {
        if (i + a > n || j + b > m) return;
        let step: number;
        if (a === 0 || b === 0) {
          step = UNPAIRED;
        } else {
          step = dissimilarity(h.slice(i, i + a).join(""), l.slice(j, j + b).join("")) * Math.max(a, b) + (a > 1 || b > 1 ? GROUPING * (a + b - 2) : 0);
        }
        const at = (i + a) * width + j + b;
        if (here + step < cost[at]! - 1e-9) {
          cost[at] = here + step;
          from[at] = s;
        }
      });
    }
  }
  const groups: Group[] = [];
  let i = n;
  let j = m;
  while (i > 0 || j > 0) {
    const [a, b] = STEPS[from[i * width + j]!]!;
    groups.push({ heard: a, tokens: b });
    i -= a;
    j -= b;
  }
  return groups.reverse();
}

export function groupStatus(group: Group, heard: readonly HeardWord[], tokens: readonly Token[], firstHeard: number, firstToken: number): GroupStatus {
  if (group.tokens === 0) return "extra";
  if (group.heard === 0) return "missing";
  const said = letters(
    heard
      .slice(firstHeard, firstHeard + group.heard)
      .map((w) => w.text)
      .join(""),
  );
  const written = letters(
    tokens
      .slice(firstToken, firstToken + group.tokens)
      .map((t) => t.text)
      .join(""),
  );
  return said === written ? "ok" : "fix";
}

// ---------- The editable state ----------

export interface Review {
  heard: HeardWord[];
  tokens: Token[];
  groups: Group[];
  /** the words of the lyrics changed by hand, by index */
  edited: Set<number>;
  /** words inserted into the lyrics from heard words during this review, by index */
  added?: Set<number>;
  /** groups the user has looked at and accepted (by the index of their first heard word, or of their first lyric word) */
  accepted: Set<string>;
}

export function startReview(verses: readonly { text: string }[], transcript: unknown): Review {
  const heard = heardWordsOf(transcript);
  const tokens = tokensOf(verses);
  return {
    heard,
    tokens,
    groups: alignGroups(
      heard.map((w) => w.text),
      tokens.map((t) => t.text),
    ),
    edited: new Set(),
    added: new Set(),
    accepted: new Set(),
  };
}

/** A group with where it starts in both sequences */
export interface Placed {
  index: number;
  group: Group;
  firstHeard: number;
  firstToken: number;
  status: GroupStatus;
  /** the user looked at it (accepted the suggestion or typed a word) */
  accepted: boolean;
}

/** The key that identifies a group while the others around it change */
const keyOf = (firstHeard: number, firstToken: number, group: Group): string => `${firstHeard}:${group.heard}/${firstToken}:${group.tokens}`;

export function placed(review: Review): Placed[] {
  let hi = 0;
  let ti = 0;
  return review.groups.map((group, index) => {
    const p: Placed = {
      index,
      group,
      firstHeard: hi,
      firstToken: ti,
      status: groupStatus(group, review.heard, review.tokens, hi, ti),
      accepted: review.accepted.has(keyOf(hi, ti, group)),
    };
    hi += group.heard;
    ti += group.tokens;
    return p;
  });
}

export function acceptGroup(review: Review, index: number): void {
  const p = placed(review)[index];
  if (p) review.accepted.add(keyOf(p.firstHeard, p.firstToken, p.group));
}

export function acceptAll(review: Review, verse?: number): void {
  for (const p of placed(review)) {
    if (p.status !== "fix") continue;
    if (verse !== undefined && review.tokens[p.firstToken]?.verse !== verse) continue;
    review.accepted.add(keyOf(p.firstHeard, p.firstToken, p.group));
  }
}

/** How many groups still differ (and have not been accepted) */
export function pendingCount(review: Review): number {
  return placed(review).filter((p) => p.status === "fix" && !p.accepted).length;
}

function tidy(review: Review): void {
  review.groups = review.groups.filter((g) => g.heard > 0 || g.tokens > 0);
}

/** Join the group with the next one that has heard words, together with the lyric-only groups between them */
export function linkWithNext(review: Review, index: number): void {
  const groups = review.groups;
  if (groups[index]!.heard === 0) return;
  let next = index + 1;
  while (next < groups.length && groups[next]!.heard === 0) next++;
  if (next >= groups.length) return;
  const merged: Group = { heard: 0, tokens: 0 };
  for (const g of groups.slice(index, next + 1)) {
    merged.heard += g.heard;
    merged.tokens += g.tokens;
  }
  groups.splice(index, next - index + 1, merged);
}

/** Cut a group after its `after`-th heard word (1 to heard-1); the lyric words are divided the same way, as far as they go */
export function unlinkAt(review: Review, index: number, after: number): void {
  const g = review.groups[index]!;
  if (after < 1 || after >= g.heard) return;
  let left = Math.round((g.tokens * after) / g.heard);
  if (g.tokens > 0 && left === 0) left = 1;
  review.groups.splice(index, 1, { heard: after, tokens: left }, { heard: g.heard - after, tokens: g.tokens - left });
  tidy(review);
}

/** Make the group stand for one more word of the lyrics: it takes the first one of the groups after it */
export function takeToken(review: Review, index: number): void {
  const groups = review.groups;
  let from = index + 1;
  while (from < groups.length && groups[from]!.tokens === 0) from++;
  if (from >= groups.length) return;
  groups[index]!.tokens++;
  groups[from]!.tokens--;
  tidy(review);
}

/** ...or for one word less: its last word goes to the next group */
export function giveToken(review: Review, index: number): void {
  const groups = review.groups;
  if (groups[index]!.tokens === 0) return;
  groups[index]!.tokens--;
  if (index + 1 < groups.length) groups[index + 1]!.tokens++;
  else groups.push({ heard: 0, tokens: 1 });
  tidy(review);
}

/** The heard word is not in the song: the lyric words the group had go to the group after it (or wait with no heard word) */
export function dropGroupWords(review: Review, index: number): void {
  const group = review.groups[index];
  if (!group || group.tokens === 0) return;
  const next = review.groups[index + 1];
  if (next) next.tokens += group.tokens;
  else review.groups.push({ heard: 0, tokens: group.tokens });
  group.tokens = 0;
  tidy(review);
}

/** Change a word of the lyrics by hand (what is around its letters, such as a comma, stays) */
export function editToken(review: Review, tokenIndex: number, text: string): void {
  const token = review.tokens[tokenIndex]!;
  const typed = text.trim();
  if (!typed) return;
  const open = /^[^\p{L}\p{N}]*/u.exec(token.text)![0];
  const close = /[^\p{L}\p{N}]*$/u.exec(token.text)![0];
  const core = typed.replace(/^[^\p{L}\p{N}]+|[^\p{L}\p{N}]+$/gu, "") || typed;
  const next = `${open}${core}${close}`;
  if (next !== token.text) {
    token.text = next;
    review.edited.add(tokenIndex);
  }
}

/** Shift token-indexed review state (edited, added, accepted) after splicing [tokenStart, tokenStart + oldCount) -> newCount tokens */
function shiftReviewTokens(
  review: Review,
  tokenStart: number,
  oldCount: number,
  newCount: number,
  options: { markEdited?: boolean; markAdded?: boolean; dropGroup?: { firstHeard: number; firstToken: number } } = {},
): void {
  const delta = newCount - oldCount;
  const shiftSet = (set: Set<number>): Set<number> => {
    const next = new Set<number>();
    for (const ti of set) {
      if (ti < tokenStart) next.add(ti);
      else if (ti >= tokenStart + oldCount) next.add(ti + delta);
    }
    return next;
  };

  const nextEdited = shiftSet(review.edited);
  if (options.markEdited) {
    for (let k = 0; k < newCount; k++) nextEdited.add(tokenStart + k);
  }
  review.edited = nextEdited;

  if (review.added || options.markAdded) {
    const nextAdded = shiftSet(review.added ?? new Set());
    if (options.markAdded) {
      for (let k = 0; k < newCount; k++) nextAdded.add(tokenStart + k);
    }
    review.added = nextAdded;
  }

  const nextAccepted = new Set<string>();
  for (const key of review.accepted) {
    const m = /^(\d+):(\d+)\/(\d+):(\d+)$/.exec(key);
    if (!m) continue;
    const fh = Number(m[1]);
    const gh = Number(m[2]);
    const ft = Number(m[3]);
    const gt = Number(m[4]);
    if (ft >= tokenStart + oldCount) {
      nextAccepted.add(`${fh}:${gh}/${ft + delta}:${gt}`);
    } else if (ft < tokenStart && (!options.dropGroup || fh !== options.dropGroup.firstHeard || ft !== options.dropGroup.firstToken)) {
      nextAccepted.add(key);
    }
  }
  review.accepted = nextAccepted;
}

/** Replace a group's lyric word(s) with the word(s) that were heard, keeping surrounding punctuation */
export function useHeard(review: Review, index: number): void {
  const p = placed(review)[index];
  if (!p || p.group.heard === 0 || p.group.tokens === 0) return;
  const words = review.heard.slice(p.firstHeard, p.firstHeard + p.group.heard);
  if (p.group.heard === p.group.tokens) {
    words.forEach((w, k) => editToken(review, p.firstToken + k, w.text));
    acceptGroup(review, index);
    return;
  }
  const oldTokens = review.tokens.slice(p.firstToken, p.firstToken + p.group.tokens);
  const first = oldTokens[0]!;
  const last = oldTokens[oldTokens.length - 1]!;
  const open = letters(first.text) ? /^[^\p{L}\p{N}]*/u.exec(first.text)![0] : "";
  const close = letters(last.text) ? /[^\p{L}\p{N}]*$/u.exec(last.text)![0] : "";
  const replacement: Token[] = words.map((w, k) => {
    const core = w.text.replace(/^[^\p{L}\p{N}]+|[^\p{L}\p{N}]+$/gu, "") || w.text;
    const text = `${k === 0 ? open : ""}${core}${k === words.length - 1 ? close : ""}`;
    return { verse: first.verse, line: first.line, text };
  });
  const oldCount = p.group.tokens;
  const newCount = replacement.length;
  review.tokens.splice(p.firstToken, oldCount, ...replacement);
  review.groups[index]!.tokens = newCount;

  shiftReviewTokens(review, p.firstToken, oldCount, newCount, {
    markEdited: true,
    dropGroup: { firstHeard: p.firstHeard, firstToken: p.firstToken },
  });
  const removedVerses = new Set(oldTokens.map((t) => t.verse));
  removedVerses.delete(first.verse);
  for (const vi of removedVerses) {
    const survivor = review.tokens.findIndex((t) => t.verse === vi);
    if (survivor !== -1) review.edited.add(survivor);
  }
  acceptGroup(review, index);
}

/**
 * Which verse each group belongs to. Groups with lyric words belong to their first lyric word's verse; extra heard words
 * between two verses go to whichever verse is closer in heard time (splitting at a large internal pause when both verses
 * have trailing/leading extras).
 */
export function verseOfGroups(review: Review): number[] {
  const all = placed(review);
  const n = all.length;
  const result = new Array<number>(n).fill(review.tokens[0]?.verse ?? 0);
  const assigned = new Array<boolean>(n).fill(false);

  for (let i = 0; i < n; i++) {
    const p = all[i]!;
    if (p.group.tokens > 0) {
      result[i] = review.tokens[p.firstToken]!.verse;
      assigned[i] = true;
    }
  }

  let i = 0;
  while (i < n) {
    if (assigned[i]) {
      i++;
      continue;
    }
    let j = i;
    while (j < n && !assigned[j]) j++;
    const prevIdx = i - 1;
    const nextIdx = j < n ? j : -1;
    const prevVerse = prevIdx >= 0 ? review.tokens[all[prevIdx]!.firstToken + all[prevIdx]!.group.tokens - 1]!.verse : null;
    const nextVerse = nextIdx >= 0 ? review.tokens[all[nextIdx]!.firstToken]!.verse : null;

    if (prevVerse === null && nextVerse !== null) {
      for (let k = i; k < j; k++) result[k] = nextVerse;
    } else if (nextVerse === null && prevVerse !== null) {
      for (let k = i; k < j; k++) result[k] = prevVerse;
    } else if (prevVerse !== null && nextVerse !== null) {
      if (prevVerse === nextVerse) {
        for (let k = i; k < j; k++) result[k] = prevVerse;
      } else {
        const prevHeardIdx = all[i]!.firstHeard - 1;
        const nextHeardIdx = all[nextIdx]!.firstHeard;
        const prevEnd = prevHeardIdx >= 0 && all[prevIdx]!.group.heard > 0 ? review.heard[prevHeardIdx]!.end : null;
        const nextStart = all[nextIdx]!.group.heard > 0 && nextHeardIdx < review.heard.length ? review.heard[nextHeardIdx]!.start : null;
        if (prevEnd === null || nextStart === null) {
          for (let k = i; k < j; k++) result[k] = prevVerse;
        } else {
          const runFirstStart = review.heard[all[i]!.firstHeard]!.start;
          const runLastEnd = review.heard[all[j - 1]!.firstHeard + all[j - 1]!.group.heard - 1]!.end;
          const gapBefore = Math.max(0, runFirstStart - prevEnd);
          const gapAfter = Math.max(0, nextStart - runLastEnd);
          let splitAt = -1;
          let maxInternalGap = Math.max(gapBefore, gapAfter);
          for (let k = i; k < j - 1; k++) {
            const leftEnd = review.heard[all[k]!.firstHeard + all[k]!.group.heard - 1]!.end;
            const rightStart = review.heard[all[k + 1]!.firstHeard]!.start;
            const gap = rightStart - leftEnd;
            if (gap > maxInternalGap) {
              maxInternalGap = gap;
              splitAt = k + 1;
            }
          }
          if (splitAt !== -1) {
            for (let k = i; k < splitAt; k++) result[k] = prevVerse;
            for (let k = splitAt; k < j; k++) result[k] = nextVerse;
          } else {
            const target = gapAfter < gapBefore ? nextVerse : prevVerse;
            for (let k = i; k < j; k++) result[k] = target;
          }
        }
      }
    }
    i = j;
  }
  return result;
}

/** The contiguous run of `extra` group indexes in the same verse containing `index` */
export function extraRunAt(review: Review, index: number): number[] {
  const all = placed(review);
  if (all[index]?.status !== "extra") return [];
  const verses = verseOfGroups(review);
  const v = verses[index]!;
  let start = index;
  while (start > 0 && all[start - 1]!.status === "extra" && verses[start - 1] === v) start--;
  let end = index;
  while (end + 1 < all.length && all[end + 1]!.status === "extra" && verses[end + 1] === v) end++;
  return Array.from({ length: end - start + 1 }, (_, k) => start + k);
}

/** Whether every lyric token in this group was added from heard words during this review */
export function isAddedGroup(review: Review, index: number): boolean {
  const p = placed(review)[index];
  if (!p || p.group.tokens === 0 || !review.added || review.added.size === 0) return false;
  for (let k = 0; k < p.group.tokens; k++) {
    if (!review.added.has(p.firstToken + k)) return false;
  }
  return true;
}

export interface AddHeardOptions {
  /** Custom space-separated word(s) to insert instead of the heard text */
  text?: string;
  /** Place the inserted word(s) on their own new line instead of inside an adjacent line */
  newLine?: boolean;
}

function splitAddedWords(text: string): string[] {
  const pieces = text.trim().split(/\s+/).filter(Boolean);
  const words: string[] = [];
  for (const piece of pieces) {
    if (!letters(piece) && words.length > 0) {
      words[words.length - 1] += ` ${piece}`;
    } else {
      words.push(piece);
    }
  }
  return words;
}

function normalizeVerseLines(tokens: Token[], verse: number): void {
  let nextLine = 0;
  let lastOld = -1;
  for (const t of tokens) {
    if (t.verse !== verse) continue;
    if (t.line !== lastOld) {
      lastOld = t.line;
      t.line = nextLine++;
    } else {
      t.line = nextLine - 1;
    }
  }
}

/** When the first heard word of the group that a lyric word belongs to started, or null when nobody was heard to sing it */
function heardStartOfToken(review: Review, token: number): number | null {
  const p = placed(review).find((q) => token >= q.firstToken && token < q.firstToken + q.group.tokens);
  if (!p || p.group.heard === 0) return null;
  return review.heard[p.firstHeard]!.start;
}

/** Choose (and make room for, when `newLine`) the line index in `targetVerse` for tokens inserted at `insertAt` */
function prepareInsertionLine(review: Review, insertAt: number, targetVerse: number, heardStart: number, heardEnd: number, newLine: boolean): number {
  const prev = insertAt > 0 && review.tokens[insertAt - 1]!.verse === targetVerse ? review.tokens[insertAt - 1]! : null;
  const next = insertAt < review.tokens.length && review.tokens[insertAt]!.verse === targetVerse ? review.tokens[insertAt]! : null;
  const shiftFrom = (delta: number) => {
    for (let k = insertAt; k < review.tokens.length; k++) {
      if (review.tokens[k]!.verse === targetVerse) review.tokens[k]!.line += delta;
    }
  };
  if (newLine) {
    if (!prev && !next) return 0;
    if (!prev && next) {
      shiftFrom(1);
      return 0;
    }
    if (prev && !next) return prev.line + 1;
    // prev && next
    shiftFrom(prev!.line === next!.line ? 2 : 1);
    return prev!.line + 1;
  }
  if (!prev && !next) return 0;
  if (!prev && next) return next.line;
  if (prev && !next) return prev.line;
  if (prev!.line === next!.line) return prev!.line;
  // Between two lines of the same verse: attach to whichever line is closer in heard time
  const prevEnd = heardEndOfToken(review, insertAt - 1);
  const nextStart = heardStartOfToken(review, insertAt);
  if (prevEnd !== null && nextStart !== null && nextStart - heardEnd < heardStart - prevEnd) {
    return next!.line;
  }
  return prev!.line;
}

/** Add an `extra` heard group (heard but missing from the lyrics) into the lyrics, keeping its heard timestamp */
export function addHeardGroup(review: Review, index: number, options: AddHeardOptions = {}): boolean {
  const all = placed(review);
  const p = all[index];
  if (!p || p.group.heard === 0 || p.group.tokens > 0) return false;
  const words = options.text !== undefined ? splitAddedWords(options.text) : review.heard.slice(p.firstHeard, p.firstHeard + p.group.heard).map((w) => w.text);
  if (words.length === 0) return false;

  const targetVerse = verseOfGroups(review)[index] ?? review.tokens[0]?.verse ?? 0;
  const heardStart = review.heard[p.firstHeard]!.start;
  const heardEnd = review.heard[p.firstHeard + p.group.heard - 1]!.end;
  const line = prepareInsertionLine(review, p.firstToken, targetVerse, heardStart, heardEnd, !!options.newLine);
  const inserted: Token[] = words.map((text) => ({ verse: targetVerse, line, text }));

  review.tokens.splice(p.firstToken, 0, ...inserted);
  review.groups[index]!.tokens = inserted.length;
  normalizeVerseLines(review.tokens, targetVerse);
  shiftReviewTokens(review, p.firstToken, 0, inserted.length, { markEdited: true, markAdded: true });
  acceptGroup(review, index);
  return true;
}

/**
 * Add multiple `extra` heard groups to the lyrics at once. Groups that land at the same lyric position and verse stay
 * together (sharing one new line when `newLine` is true), and every heard word keeps its own timestamp.
 * Returns the number of groups added.
 */
export function addHeardGroups(review: Review, indices: readonly number[], options: { newLine?: boolean } = {}): number {
  const all = placed(review);
  const verses = verseOfGroups(review);
  const valid = [...new Set(indices)]
    .filter((i) => {
      const p = all[i];
      return !!p && p.group.heard > 0 && p.group.tokens === 0;
    })
    .sort((a, b) => a - b);
  if (valid.length === 0) return 0;

  // Cluster by (verse, firstToken) so words at the same spot form one line when newLine is set
  const clusters: { verse: number; insertAt: number; indices: number[] }[] = [];
  for (const idx of valid) {
    const verse = verses[idx] ?? review.tokens[0]?.verse ?? 0;
    const insertAt = all[idx]!.firstToken;
    const last = clusters[clusters.length - 1];
    if (last && last.verse === verse && last.insertAt === insertAt) {
      last.indices.push(idx);
    } else {
      clusters.push({ verse, insertAt, indices: [idx] });
    }
  }

  // Apply from last to first so earlier clusters' token indexes remain valid
  for (let c = clusters.length - 1; c >= 0; c--) {
    const cluster = clusters[c]!;
    const firstP = all[cluster.indices[0]!]!;
    const lastP = all[cluster.indices[cluster.indices.length - 1]!]!;
    const heardStart = review.heard[firstP.firstHeard]!.start;
    const heardEnd = review.heard[lastP.firstHeard + lastP.group.heard - 1]!.end;
    const line = prepareInsertionLine(review, cluster.insertAt, cluster.verse, heardStart, heardEnd, !!options.newLine);

    const inserted: Token[] = [];
    for (const gi of cluster.indices) {
      const p = all[gi]!;
      const words = review.heard.slice(p.firstHeard, p.firstHeard + p.group.heard);
      for (const w of words) inserted.push({ verse: cluster.verse, line, text: w.text });
      review.groups[gi]!.tokens = words.length;
    }

    review.tokens.splice(cluster.insertAt, 0, ...inserted);
    normalizeVerseLines(review.tokens, cluster.verse);
    shiftReviewTokens(review, cluster.insertAt, 0, inserted.length, { markEdited: true, markAdded: true });
    for (const gi of cluster.indices) acceptGroup(review, gi);
  }
  return valid.length;
}

/** Undo adding a group whose tokens were all added during this review, returning it to `extra` */
export function removeAddedGroup(review: Review, index: number): boolean {
  if (!isAddedGroup(review, index)) return false;
  const p = placed(review)[index]!;
  const count = p.group.tokens;
  const verse = review.tokens[p.firstToken]!.verse;
  review.tokens.splice(p.firstToken, count);
  review.groups[index]!.tokens = 0;

  // If inserting on a new line split an original line in two and that inserted line is now empty, merge the original line back
  const prev = p.firstToken > 0 && review.tokens[p.firstToken - 1]!.verse === verse ? review.tokens[p.firstToken - 1]! : null;
  const next = p.firstToken < review.tokens.length && review.tokens[p.firstToken]!.verse === verse ? review.tokens[p.firstToken]! : null;
  if (prev && next && prev.line < next.line) {
    const prevOrig = initialLine.get(prev);
    const nextOrig = initialLine.get(next);
    if (prevOrig !== undefined && prevOrig === nextOrig) {
      const mergeLine = next.line;
      for (const t of review.tokens) {
        if (t.verse === verse && t.line === mergeLine) t.line = prev.line;
      }
    }
  }
  normalizeVerseLines(review.tokens, verse);
  shiftReviewTokens(review, p.firstToken, count, 0, { dropGroup: { firstHeard: p.firstHeard, firstToken: p.firstToken } });
  return true;
}

// ---------- Putting the result into the verses ----------

/** Where every word of the lyrics starts: the time of the heard word it was paired with, spread over a group and filled in between */
export function tokenStarts(review: Review): number[] {
  const { heard, tokens } = review;
  const starts: (number | null)[] = tokens.map(() => null);
  for (const p of placed(review)) {
    if (p.group.heard === 0 || p.group.tokens === 0) continue;
    const words = heard.slice(p.firstHeard, p.firstHeard + p.group.heard);
    if (p.group.heard === p.group.tokens) {
      words.forEach((w, k) => (starts[p.firstToken + k] = w.start));
      continue;
    }
    const from = words[0]!.start;
    const span = Math.max(0, words[words.length - 1]!.end - from);
    const weights = tokens.slice(p.firstToken, p.firstToken + p.group.tokens).map((t) => Math.max(1, letters(t.text).length));
    const total = weights.reduce((a, b) => a + b, 0);
    let before = 0;
    weights.forEach((w, k) => {
      starts[p.firstToken + k] = from + (span * before) / total;
      before += w;
    });
  }
  return fillStarts(
    starts,
    tokens.map((t) => Math.max(1, letters(t.text).length)),
  );
}

/** Words nobody was heard to sing are spread by their letters between the words around them */
function fillStarts(known: (number | null)[], weights: number[]): number[] {
  const out = [...known];
  const n = out.length;
  let i = 0;
  while (i < n) {
    if (out[i] !== null) {
      i++;
      continue;
    }
    let end = i;
    while (end < n && out[end] === null) end++;
    const before = i > 0 ? out[i - 1]! : null;
    const after = end < n ? out[end]! : null;
    for (let k = i; k < end; k++) {
      if (before !== null && after !== null) {
        const part = weights.slice(i - 1, k).reduce((a, b) => a + b, 0);
        const all = weights.slice(i - 1, end).reduce((a, b) => a + b, 0);
        out[k] = before + ((after - before) * part) / all;
      } else if (before !== null) {
        out[k] = before + 0.35 * (k - i + 1);
      } else if (after !== null) {
        out[k] = Math.max(0, after - 0.35 * (end - k));
      } else {
        out[k] = 0.35 * k;
      }
    }
    i = end;
  }
  // Strictly later than the word before, so that no two words start together
  const result: number[] = [];
  (out as number[]).forEach((s, k) => result.push(k === 0 ? round2(s) : round2(Math.max(s, result[k - 1]! + WORD_GAP))));
  return result;
}

/** When the last heard word of the group that a lyric word belongs to ended, or null when nobody was heard to sing it */
function heardEndOfToken(review: Review, token: number): number | null {
  const p = placed(review).find((q) => token >= q.firstToken && token < q.firstToken + q.group.tokens);
  if (!p || p.group.heard === 0) return null;
  return review.heard[p.firstHeard + p.group.heard - 1]!.end;
}

/**
 * Gives every verse the words of the lyrics at the times they were paired with. The verses whose words changed get the new
 * text. A verse with no word keeps what it had. Returns the indexes of the verses whose text changed.
 */
export function applyReview(verses: Verse[], review: Review): number[] {
  const starts = tokenStarts(review);
  const changedText: number[] = [];
  const byVerse = new Map<number, number[]>();
  review.tokens.forEach((t, k) => byVerse.set(t.verse, [...(byVerse.get(t.verse) ?? []), k]));
  // Where the next verse starts (its first word), for how long the last word of a verse may last
  const nextStart = (vi: number): number | undefined => {
    for (let j = vi + 1; j < verses.length; j++) {
      const first = byVerse.get(j)?.[0];
      if (first !== undefined) return starts[first];
    }
    return undefined;
  };
  for (const [vi, indexes] of byVerse) {
    const verse = verses[vi]!;
    const lines: Line[] = [];
    for (const k of indexes) {
      const token = review.tokens[k]!;
      let line = lines[token.line];
      if (!line) {
        line = { text: "", start_time: 0, end_time: 0, words: [] };
        lines[token.line] = line;
      }
      line.words.push({ text: token.text, start_time: starts[k]!, end_time: starts[k]! + 0.3 });
    }
    const built = lines.filter(Boolean);
    built.forEach((line) => (line.text = line.words.map((w) => w.text).join(" ")));
    if (indexes.some((k) => review.edited.has(k))) {
      verse.text = built.map((l) => l.text).join("\n");
      changedText.push(vi);
    }
    // The last word of a verse has no word after it to end at: it ends where it was heard to end (never sooner than 0.3 s
    // after it starts), or 0.8 s after it starts when nobody was heard to sing it, and before the next verse starts. The
    // words' own ends are derived from the next word's start, so without this it would keep the 0.3 s given above and its
    // fill would run too fast.
    const lastWord = built.at(-1)?.words.at(-1);
    if (lastWord) {
      const next = nextStart(vi);
      const cap = next === undefined ? Infinity : next - 0.1;
      const heardEnd = heardEndOfToken(review, indexes[indexes.length - 1]!);
      const wanted = heardEnd ?? lastWord.start_time + 0.8;
      const end = Math.max(lastWord.start_time + 0.3, Math.min(wanted, cap));
      lastWord.end_time = end;
      // A verse that was left on screen longer than that (its omitted lines are sung) stays as it was
      const old = verse.end_time;
      verse.end_time = typeof old === "number" && old > end && old <= cap ? old : round2(end);
    }
    verse.lines = built;
    refreshWordTimes(verse as Verse & { lines: Line[] });
  }
  // A verse ends before the next one starts
  verses.forEach((verse, i) => {
    const next = verses.slice(i + 1).find((v) => typeof v.start_time === "number");
    if (!next || typeof verse.end_time !== "number") return;
    const lastStart = verse.lines?.at(-1)?.words?.at(-1)?.start_time;
    if (typeof lastStart !== "number") return;
    if (verse.end_time > next.start_time! - 0.1) verse.end_time = round2(Math.max(lastStart + 0.1, next.start_time! - 0.1));
  });
  return changedText;
}

export interface TranscriptDiffBannerContext {
  available: boolean;
  differingWords: number;
  transcriptFresh: boolean;
  activeTimingSource: TimingSource | null;
  recommendedTimingSource: TimingSource | null;
  forcedAlignmentQuality: Pick<ForcedAlignmentQuality, "accepted" | "level"> | null;
}

/**
 * True when Forced Alignment is good/accepted and currently chosen, so Scribe's word-diff
 * warning banner does not need to be shown.
 */
export function isGoodForcedAlignmentChosen(
  activeTimingSource: TimingSource | null,
  recommendedTimingSource: TimingSource | null,
  forcedAlignmentQuality: Pick<ForcedAlignmentQuality, "accepted" | "level"> | null | undefined,
): boolean {
  if (activeTimingSource !== "forced_alignment") return false;
  if (forcedAlignmentQuality) {
    return forcedAlignmentQuality.accepted && forcedAlignmentQuality.level !== "poor";
  }
  return recommendedTimingSource === "forced_alignment";
}

/**
 * True when the Scribe word-diff warning banner ("X מתוך Y המילים שהתמלול שמע שונות ממה שכתבת...")
 * should be shown. Suppressed whenever good/accepted Forced Alignment is chosen.
 */
export function shouldShowTranscriptDiffBanner(ctx: TranscriptDiffBannerContext): boolean {
  if (!ctx.available || ctx.differingWords <= 0 || !ctx.transcriptFresh) return false;
  if (isGoodForcedAlignmentChosen(ctx.activeTimingSource, ctx.recommendedTimingSource, ctx.forcedAlignmentQuality)) {
    return false;
  }
  return true;
}
