// Ordering, searching and coloring of performances and the songs in them (the pure part of the setlist tab).
import { DEFAULT_PERF_COLORS } from "./colors.ts";
import type { Performance, Song } from "./types.ts";

/** Most recent event first (the server's order, newest saved first, breaks ties) */
export function sortPerformances(list: Performance[]): Performance[] {
  return [...list].sort((a, b) => (b.date || "").localeCompare(a.date || ""));
}

/** The performances whose title or date contains the search (all of them when it is empty) */
export function searchPerformances(list: Performance[], search: string): Performance[] {
  const needle = search.trim().toLowerCase();
  return list.filter((p) => !needle || (p.title || "").toLowerCase().includes(needle) || (p.date || "").includes(needle));
}

/** The songs whose title or artist contains the search */
export function searchSongs(songs: Song[], search: string): Song[] {
  const needle = search.toLowerCase();
  return songs.filter((s) => s.title.toLowerCase().includes(needle) || (s.artist && s.artist.toLowerCase().includes(needle)));
}

/** The show's colors that an older performance carries (the songs' own colors win): its valid ones, else the defaults */
export function performanceColors(perf: Pick<Performance, "bg_color" | "text_color" | "title_color"> | null | undefined): typeof DEFAULT_PERF_COLORS {
  const colors = { ...DEFAULT_PERF_COLORS };
  for (const key of Object.keys(DEFAULT_PERF_COLORS) as (keyof typeof DEFAULT_PERF_COLORS)[]) {
    const value = perf && perf[key];
    colors[key] = /^#[0-9a-f]{6}$/i.test(value || "") ? value!.toLowerCase() : DEFAULT_PERF_COLORS[key];
  }
  return colors;
}

/** The song ids from the slowest tempo to the fastest; songs without a tempo go last (and keep their order) */
export function orderByBpm(ids: readonly string[], bpms: Readonly<Record<string, number | null | undefined>>): string[] {
  const key = (id: string) => (typeof bpms[id] === "number" ? (bpms[id] as number) : Infinity);
  return [...ids].sort((a, b) => key(a) - key(b));
}

/** Swaps the item at `index` with the one before it (`direction` -1) or after it (1); nothing at the ends. True when it moved. */
export function moveItem<T>(items: T[], index: number, direction: -1 | 1): boolean {
  const other = index + direction;
  if (index < 0 || index >= items.length || other < 0 || other >= items.length) return false;
  [items[index], items[other]] = [items[other]!, items[index]!];
  return true;
}

/** The whole minutes the songs last together */
export function totalMinutes(songs: readonly Pick<Song, "duration">[]): number {
  return Math.round(songs.reduce((sum, s) => sum + (s.duration || 0), 0) / 60);
}
