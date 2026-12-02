import { round2 } from "./format.ts";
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
            tokens.push({ verse: vi, line: li, text: piece });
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
  const delta = newCount - oldCount;
  review.tokens.splice(p.firstToken, oldCount, ...replacement);
  review.groups[index]!.tokens = newCount;

  const nextEdited = new Set<number>();
  for (const ti of review.edited) {
    if (ti < p.firstToken) nextEdited.add(ti);
    else if (ti >= p.firstToken + oldCount) nextEdited.add(ti + delta);
  }
  for (let k = 0; k < newCount; k++) nextEdited.add(p.firstToken + k);
  const removedVerses = new Set(oldTokens.map((t) => t.verse));
  removedVerses.delete(first.verse);
  for (const vi of removedVerses) {
    const survivor = review.tokens.findIndex((t) => t.verse === vi);
    if (survivor !== -1) nextEdited.add(survivor);
  }
  review.edited = nextEdited;

  const nextAccepted = new Set<string>();
  for (const key of review.accepted) {
    const m = /^(\d+):(\d+)\/(\d+):(\d+)$/.exec(key);
    if (!m) continue;
    const fh = Number(m[1]);
    const gh = Number(m[2]);
    const ft = Number(m[3]);
    const gt = Number(m[4]);
    if (ft >= p.firstToken + oldCount) {
      nextAccepted.add(`${fh}:${gh}/${ft + delta}:${gt}`);
    } else if (fh !== p.firstHeard || ft !== p.firstToken) {
      nextAccepted.add(key);
    }
  }
  review.accepted = nextAccepted;
  acceptGroup(review, index);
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
