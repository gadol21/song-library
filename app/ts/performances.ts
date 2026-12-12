// Ordering, searching and coloring of performances and the songs in them (the pure part of the setlist tab).
import { DEFAULT_PERF_COLORS } from "./colors.ts";
import type { CustomSlide, Performance, PerformanceItem, Song } from "./types.ts";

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

/** Moves the item at `from` to `to`, shifting everything between them. True when it moved. */
export function reorderItem<T>(items: T[], from: number, to: number): boolean {
  if (!Number.isInteger(from) || !Number.isInteger(to)) return false;
  if (from === to || from < 0 || from >= items.length || to < 0 || to >= items.length) return false;
  const [item] = items.splice(from, 1);
  items.splice(to, 0, item!);
  return true;
}

/** Target index for a dragged row at vertical position `y`, given the vertical midpoints of the other rows in order. */
export function dropIndexForY(y: number, otherCenters: readonly number[]): number {
  let index = 0;
  for (const center of otherCenters) {
    if (y > center) index++;
  }
  return index;
}

/** Whether a point `(x, y)` lies within a non-empty rectangular drop target. */
export function isPointInRect(x: number, y: number, rect: { left: number; right: number; top: number; bottom: number }): boolean {
  if (rect.right <= rect.left || rect.bottom <= rect.top) return false;
  return x >= rect.left && x <= rect.right && y >= rect.top && y <= rect.bottom;
}

/**
 * Vertical auto-scroll speed (px/s) while dragging near or past the top/bottom edges of a scrollable list.
 * Negative scrolls up, positive scrolls down, 0 means inside the stationary middle zone.
 */
export function autoScrollSpeed(pointerY: number, containerTop: number, containerBottom: number, edgeZone = 48, maxSpeed = 650): number {
  const height = containerBottom - containerTop;
  if (height <= 0 || edgeZone <= 0 || maxSpeed <= 0) return 0;
  // Never let the top and bottom edge zones overlap, even in a very short list
  const zone = Math.min(edgeZone, height / 3);
  const topDepth = containerTop + zone - pointerY;
  if (topDepth > 0) {
    const t = Math.min(1, topDepth / zone);
    return -maxSpeed * (0.2 + 0.8 * t * t);
  }
  const bottomDepth = pointerY - (containerBottom - zone);
  if (bottomDepth > 0) {
    const t = Math.min(1, bottomDepth / zone);
    return maxSpeed * (0.2 + 0.8 * t * t);
  }
  return 0;
}

/** The whole minutes the songs last together */
export function totalMinutes(songs: readonly Pick<Song, "duration">[]): number {
  return Math.round(songs.reduce((sum, s) => sum + (s.duration || 0), 0) / 60);
}

/**
 * Effective duration of a custom slide in seconds: probed audio/video length when present,
 * falling back to the optional `mp4_duration` override, or `null` for static slides.
 */
export function slideDurationSeconds(slide: Pick<CustomSlide, "duration" | "mp4_duration"> | null | undefined): number | null {
  if (!slide) return null;
  if (typeof slide.duration === "number" && Number.isFinite(slide.duration) && slide.duration > 0) {
    return slide.duration;
  }
  if (typeof slide.mp4_duration === "number" && Number.isFinite(slide.mp4_duration) && slide.mp4_duration > 0) {
    return slide.mp4_duration;
  }
  return null;
}

/** Sum of effective durations (seconds) across the given slides, ignoring static slides without one */
export function totalSlideSeconds(slides: readonly Pick<CustomSlide, "duration" | "mp4_duration">[]): number {
  let sum = 0;
  for (const s of slides) {
    const d = slideDurationSeconds(s);
    if (d !== null) sum += d;
  }
  return sum;
}

/** Format a total slide duration for the performance header (seconds under 1 min, whole minutes from 1 min on; empty when 0) */
export function formatSlideTotalDuration(seconds: number): string {
  if (!Number.isFinite(seconds) || seconds <= 0) return "";
  const rounded = Math.max(1, Math.round(seconds));
  if (rounded < 60) return `${rounded} שנ'`;
  return `${Math.round(rounded / 60)} דק'`;
}

// ---------------------------------------------------------------- interleaved performance items & linked groups

/** Read `perf.items` if present, or synthesize items from legacy `perf.song_ids`. */
export function normalizePerformanceItems(perf: Pick<Performance, "items" | "song_ids">): PerformanceItem[] {
  if (Array.isArray(perf.items)) {
    const cloned: PerformanceItem[] = perf.items.map((it) =>
      it.type === "slide"
        ? { type: "slide", slide_id: it.slide_id, ...(it.link_next ? { link_next: true } : {}) }
        : {
            type: "song",
            song_id: it.song_id,
            ...(it.hida_mode && it.hida_mode !== "inherit" ? { hida_mode: it.hida_mode } : {}),
            ...(it.hida_mode === "specific" && it.hida_id ? { hida_id: it.hida_id } : {}),
            ...(it.link_next ? { link_next: true } : {}),
          },
    );
    sanitizeLinks(cloned);
    return cloned;
  }
  return (perf.song_ids || []).map((song_id) => ({ type: "song" as const, song_id }));
}

export function performanceSongIds(items: readonly PerformanceItem[]): string[] {
  return items.filter((it): it is Extract<PerformanceItem, { type: "song" }> => it.type === "song").map((it) => it.song_id);
}

/** Connected block of items linked via `link_next`. Contains at most one song. */
export interface PerformanceGroup {
  start: number;
  end: number; // inclusive
  items: PerformanceItem[];
  /** Song id inside this group, or null for a custom-slides-only group */
  songId: string | null;
}

/** Partition `items` into connected groups joined by `link_next`. */
export function performanceGroups(items: readonly PerformanceItem[]): PerformanceGroup[] {
  const groups: PerformanceGroup[] = [];
  let i = 0;
  while (i < items.length) {
    const start = i;
    while (i + 1 < items.length && items[i]!.link_next) {
      i++;
    }
    const end = i;
    const slice = items.slice(start, end + 1);
    const song = slice.find((it): it is Extract<PerformanceItem, { type: "song" }> => it.type === "song");
    groups.push({ start, end, items: slice, songId: song ? song.song_id : null });
    i = end + 1;
  }
  return groups;
}

/** Count how many songs are in the connected component containing `index`. */
function groupSongCountAt(items: readonly PerformanceItem[], index: number): number {
  let left = index;
  while (left > 0 && items[left - 1]!.link_next) left--;
  let right = index;
  while (right + 1 < items.length && items[right]!.link_next) right++;
  let songs = 0;
  for (let i = left; i <= right; i++) {
    if (items[i]!.type === "song") songs++;
  }
  return songs;
}

/**
 * Whether `items[index]` can be linked to `items[index + 1]`.
 * Linking is allowed whenever at least one neighbor is a custom slide AND merging their groups yields at most one song.
 */
export function canLinkNext(items: readonly PerformanceItem[], index: number): boolean {
  if (index < 0 || index + 1 >= items.length) return false;
  const a = items[index]!;
  const b = items[index + 1]!;
  if (a.type === "song" && b.type === "song") return false;
  if (a.link_next) return true; // already linked, so unlinking is always allowed
  return groupSongCountAt(items, index) + groupSongCountAt(items, index + 1) <= 1;
}

/** Toggle `link_next` on `items[index]`. Returns true if changed. */
export function toggleLinkNext(items: PerformanceItem[], index: number): boolean {
  if (index < 0 || index + 1 >= items.length) return false;
  const cur = items[index]!;
  if (cur.link_next) {
    delete cur.link_next;
    return true;
  }
  if (!canLinkNext(items, index)) return false;
  cur.link_next = true;
  return true;
}

/** Enforce link invariants in place (no trailing link, and no group may contain more than one song). */
export function sanitizeLinks(items: PerformanceItem[]): void {
  if (items.length === 0) return;
  delete items[items.length - 1]!.link_next;
  let songsInGroup = 0;
  for (let i = 0; i < items.length; i++) {
    if (items[i]!.type === "song") songsInGroup++;
    if (i + 1 < items.length && items[i]!.link_next) {
      const nextIsSong = items[i + 1]!.type === "song";
      if (songsInGroup + (nextIsSong ? 1 : 0) > 1) {
        delete items[i]!.link_next;
        songsInGroup = 0;
      }
    } else {
      songsInGroup = 0;
    }
  }
}

/** Move entire linked group `fromGroupIdx` to `toGroupIdx`. Returns true if changed. */
export function reorderGroup(items: PerformanceItem[], fromGroupIdx: number, toGroupIdx: number): boolean {
  const groups = performanceGroups(items);
  if (fromGroupIdx === toGroupIdx || fromGroupIdx < 0 || fromGroupIdx >= groups.length || toGroupIdx < 0 || toGroupIdx >= groups.length) {
    return false;
  }
  const [moved] = groups.splice(fromGroupIdx, 1);
  groups.splice(toGroupIdx, 0, moved!);
  const flattened = groups.flatMap((g) => g.items);
  sanitizeLinks(flattened);
  items.splice(0, items.length, ...flattened);
  return true;
}

/**
 * Insert a new unlinked song or slide before linked group `groupIndex` (or at the end when `groupIndex >= groups.length`).
 * Returns the flat index where the item was inserted.
 */
export function insertItemAtGroup(items: PerformanceItem[], item: PerformanceItem, groupIndex: number): number {
  const groups = performanceGroups(items);
  const clean: PerformanceItem =
    item.type === "slide"
      ? { type: "slide", slide_id: item.slide_id }
      : {
          type: "song",
          song_id: item.song_id,
          ...(item.hida_mode && item.hida_mode !== "inherit" ? { hida_mode: item.hida_mode } : {}),
          ...(item.hida_mode === "specific" && item.hida_id ? { hida_id: item.hida_id } : {}),
        };
  const clampedGroup = Math.max(0, Math.min(groups.length, Math.trunc(groupIndex)));
  const insertIdx = clampedGroup >= groups.length ? items.length : groups[clampedGroup]!.start;
  items.splice(insertIdx, 0, clean);
  sanitizeLinks(items);
  return insertIdx;
}

/** Remove `items[index]` safely without accidentally merging two neighboring songs into one linked group. */
export function removePerformanceItem(items: PerformanceItem[], index: number): boolean {
  if (index < 0 || index >= items.length) return false;
  if (index > 0) {
    delete items[index - 1]!.link_next;
  }
  items.splice(index, 1);
  sanitizeLinks(items);
  return true;
}

/**
 * Order a performance's items by BPM:
 * - Unlinked custom slides and custom-only linked groups stay pinned at their exact group slots.
 * - Song groups (each carrying any custom slides linked before/after that song) are sorted slowest to fastest,
 *   with songs lacking a BPM placed last.
 */
export function orderItemsByBpm(items: readonly PerformanceItem[], bpms: Readonly<Record<string, number | null | undefined>>): PerformanceItem[] {
  const groups = performanceGroups(items);
  const songSlots: number[] = [];
  const songGroups: PerformanceGroup[] = [];
  groups.forEach((g, idx) => {
    if (g.songId !== null) {
      songSlots.push(idx);
      songGroups.push(g);
    }
  });
  const key = (id: string) => (typeof bpms[id] === "number" ? (bpms[id] as number) : Infinity);
  songGroups.sort((a, b) => key(a.songId!) - key(b.songId!));
  const outGroups = [...groups];
  songSlots.forEach((slotIdx, i) => {
    outGroups[slotIdx] = songGroups[i]!;
  });
  const result: PerformanceItem[] = outGroups.flatMap((g) => g.items.map((it) => ({ ...it })));
  sanitizeLinks(result);
  return result;
}

export interface AutoSlidePartition {
  unpinned: CustomSlide[];
  pinned: CustomSlide[];
  other: CustomSlide[];
}

function compareByAutoOrder(a: CustomSlide, b: CustomSlide): number {
  return (a.auto_order || 0) - (b.auto_order || 0) || a.title.localeCompare(b.title);
}

/** Partition reusable slides into unpinned auto-add, pinned-at-end auto-add, and other slides (alphabetical). */
export function partitionAutoSlides(slides: readonly CustomSlide[]): AutoSlidePartition {
  const unpinned: CustomSlide[] = [];
  const pinned: CustomSlide[] = [];
  const other: CustomSlide[] = [];
  for (const slide of slides) {
    if (!slide.auto_include) {
      other.push(slide);
    } else if (slide.auto_pin_end) {
      pinned.push(slide);
    } else {
      unpinned.push(slide);
    }
  }
  unpinned.sort(compareByAutoOrder);
  pinned.sort(compareByAutoOrder);
  other.sort((a, b) => a.title.localeCompare(b.title));
  return { unpinned, pinned, other };
}

/** Build the starting items of a brand-new performance from all `auto_include` custom slides (unpinned first, then pinned). */
export function defaultAutoIncludeItems(slides: readonly CustomSlide[]): PerformanceItem[] {
  const { unpinned, pinned } = partitionAutoSlides(slides);
  return [...unpinned, ...pinned].map((s) => ({ type: "slide" as const, slide_id: s.id }));
}

export interface AutoSlideDropResult {
  changed: boolean;
  unpinnedIds: string[];
  pinnedIds: string[];
  slides: CustomSlide[];
}

/**
 * Compute the updated auto-include order after dragging `slideId` into `zone` at `targetIndex`
 * (where `targetIndex` is the insertion index among the *other* slides already in `zone`).
 */
export function applyAutoSlideDrop(
  slides: readonly CustomSlide[],
  slideId: string,
  zone: "unpinned" | "pinned" | "other",
  targetIndex: number,
): AutoSlideDropResult {
  const before = partitionAutoSlides(slides);
  const prevUnpinned = before.unpinned.map((s) => s.id);
  const prevPinned = before.pinned.map((s) => s.id);

  const target = slides.find((s) => s.id === slideId);
  if (!target) {
    return {
      changed: false,
      unpinnedIds: prevUnpinned,
      pinnedIds: prevPinned,
      slides: [...before.unpinned, ...before.pinned, ...before.other],
    };
  }

  const nextUnpinned = prevUnpinned.filter((id) => id !== slideId);
  const nextPinned = prevPinned.filter((id) => id !== slideId);

  if (zone === "unpinned") {
    const idx = Math.max(0, Math.min(nextUnpinned.length, Math.trunc(targetIndex)));
    nextUnpinned.splice(idx, 0, slideId);
  } else if (zone === "pinned") {
    const idx = Math.max(0, Math.min(nextPinned.length, Math.trunc(targetIndex)));
    nextPinned.splice(idx, 0, slideId);
  }

  const changed =
    nextUnpinned.length !== prevUnpinned.length ||
    nextPinned.length !== prevPinned.length ||
    nextUnpinned.some((id, i) => id !== prevUnpinned[i]) ||
    nextPinned.some((id, i) => id !== prevPinned[i]);

  const unpinnedPos = new Map(nextUnpinned.map((id, i) => [id, i + 1]));
  const pinnedPos = new Map(nextPinned.map((id, i) => [id, i + 1]));

  const updated = slides.map((s): CustomSlide => {
    const uOrder = unpinnedPos.get(s.id);
    if (uOrder !== undefined) {
      return { ...s, auto_include: true, auto_pin_end: false, auto_order: uOrder };
    }
    const pOrder = pinnedPos.get(s.id);
    if (pOrder !== undefined) {
      return { ...s, auto_include: true, auto_pin_end: true, auto_order: pOrder };
    }
    return { ...s, auto_include: false, auto_pin_end: false, auto_order: 0 };
  });

  const sorted = partitionAutoSlides(updated);
  return {
    changed,
    unpinnedIds: nextUnpinned,
    pinnedIds: nextPinned,
    slides: [...sorted.unpinned, ...sorted.pinned, ...sorted.other],
  };
}
