// Pure logic for automatic artist lookup when entering a song title.

export const MIN_LOOKUP_TITLE_LEN = 2;
export const LOOKUP_DEBOUNCE_MS = 450;

const NIQQUD_RE = /[\u0591-\u05C7]/g;
const QUOTES_RE = /['"\u2018\u2019\u05F3\u05F4]/g;
const NON_WORD_RE = /[^\p{L}\p{N}]+/gu;
const PARENS_RE = /\s*[([]+[^)\]]*[)\]]+/g;

/** Normalizes a title into a cache key (trimmed, collapsed whitespace, case-folded). */
export function normalizeLookupKey(title: string): string {
  return title.trim().replace(/\s+/g, " ").toLowerCase();
}

/** Compact alphanumeric comparison key that ignores niqqud, quotes, punctuation, and case. */
export function compactLabel(text: string): string {
  return text.replace(NIQQUD_RE, "").replace(QUOTES_RE, "").replace(NON_WORD_RE, "").toLowerCase();
}

/** Whether editing the title should trigger an automatic artist lookup. */
export function shouldAutoLookup(title: string, currentArtist: string, isNewSong: boolean): boolean {
  if (title.trim().length < MIN_LOOKUP_TITLE_LEN) return false;
  return isNewSong || currentArtist.trim().length === 0;
}

/** Whether two artist names refer to the same display choice (ignoring quotes/niqqud/case). */
export function sameArtistName(a: string, b: string): boolean {
  const ca = compactLabel(a);
  const cb = compactLabel(b);
  return ca.length > 0 && ca === cb;
}

/**
 * Whether a suggestion chip should show a subtle matched-title subtitle.
 * Only shown when the matched song title meaningfully differs from what the user typed
 * (for example when the user typed a partial title).
 */
export function shouldShowMatchedTitle(typedTitle: string, matchedTitle?: string): boolean {
  if (!matchedTitle) return false;
  const cleanMatched = matchedTitle.replace(PARENS_RE, " ").trim();
  if (!cleanMatched) return false;
  const typedKey = compactLabel(typedTitle);
  const matchedKey = compactLabel(cleanMatched);
  return matchedKey.length > 0 && typedKey !== matchedKey;
}
