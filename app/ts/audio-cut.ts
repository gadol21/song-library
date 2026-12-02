// Cutting the start and/or the end off the song's audio by hand: what is asked, checked, and how it reads. Pure (no DOM).

/** The least the cut song may keep (seconds) */
export const MIN_KEPT_SECONDS = 5;

/** A cut: the song starts at `from` and ends at `to` (null: its end). Seconds on the audio the studio plays. */
export interface AudioCut {
  from: number;
  to: number | null;
}

export const NO_CUT: AudioCut = { from: 0, to: null };

/** Cuts shorter than this are noise from a click near the edge, not a cut */
const EDGE_SECONDS = 0.05;

/** A cut with the edges that are really the song's edges taken away; null when nothing is cut */
export function effectiveCut(cut: AudioCut, duration: number): AudioCut | null {
  if (!(Number.isFinite(duration) && duration > 0)) return null;
  const from = cut.from > EDGE_SECONDS ? cut.from : 0;
  const to = cut.to !== null && cut.to < duration - EDGE_SECONDS ? cut.to : null;
  return from === 0 && to === null ? null : { from, to };
}

/** The length the song keeps */
export function keptSeconds(cut: AudioCut, duration: number): number {
  return (cut.to ?? duration) - cut.from;
}

/** Why this cut cannot be made (Hebrew), or null when it can */
export function cutProblem(cut: AudioCut, duration: number): string | null {
  if (!(duration > 0)) return "השיר עוד לא נטען";
  if (keptSeconds(cut, duration) < MIN_KEPT_SECONDS) return `השיר חייב להישאר באורך של ${MIN_KEPT_SECONDS} שניות לפחות`;
  return null;
}

/** The kept part as shares (0 to 1) of the song, for the bar under the player */
export function keptShares(cut: AudioCut, duration: number): { start: number; end: number } {
  if (!(duration > 0)) return { start: 0, end: 1 };
  return { start: Math.min(1, Math.max(0, cut.from / duration)), end: Math.min(1, Math.max(0, (cut.to ?? duration) / duration)) };
}
