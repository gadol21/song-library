import { test } from "node:test";
import assert from "node:assert/strict";
import {
  applyAutoSlideDrop,
  autoScrollSpeed,
  canLinkNext,
  defaultAutoIncludeItems,
  dropIndexForY,
  formatSlideTotalDuration,
  insertItemAtGroup,
  isPointInRect,
  moveItem,
  normalizePerformanceItems,
  orderByBpm,
  orderItemsByBpm,
  partitionAutoSlides,
  performanceColors,
  performanceGroups,
  removePerformanceItem,
  reorderGroup,
  reorderItem,
  searchPerformances,
  searchSongs,
  slideDurationSeconds,
  sortPerformances,
  toggleLinkNext,
  totalMinutes,
  totalSlideSeconds,
} from "./performances.ts";
import type { CustomSlide, Performance, PerformanceItem, Song } from "./types.ts";

const perf = (id: string, title: string, date: string): Performance => ({ id, title, date, song_ids: [] });
const song = (id: string, title: string, artist?: string, duration?: number): Song => ({ id, title, artist, duration, verses: [] });

test("performances are listed newest event first", () => {
  const list = [perf("a", "A", "2026-01-01"), perf("b", "B", "2026-03-01"), perf("c", "C", "2026-02-01"), perf("d", "D", "")];
  assert.deepEqual(
    sortPerformances(list).map((p) => p.id),
    ["b", "c", "a", "d"],
  );
  assert.deepEqual(
    list.map((p) => p.id),
    ["a", "b", "c", "d"],
  ); // the list itself is not reordered
  // events on the same day keep the server's order
  assert.deepEqual(
    sortPerformances([perf("x", "X", "2026-01-01"), perf("y", "Y", "2026-01-01")]).map((p) => p.id),
    ["x", "y"],
  );
});

test("performances are found by title or date", () => {
  const list = [perf("a", "Friday Night", "2026-01-01"), perf("b", "Shabbat", "2026-03-01")];
  assert.equal(searchPerformances(list, "").length, 2);
  assert.equal(searchPerformances(list, "  ").length, 2);
  assert.deepEqual(
    searchPerformances(list, "FRIDAY").map((p) => p.id),
    ["a"],
  );
  assert.deepEqual(
    searchPerformances(list, "2026-03").map((p) => p.id),
    ["b"],
  );
  assert.equal(searchPerformances(list, "nothing").length, 0);
});

test("songs are found by title or artist, ignoring case", () => {
  const songs = [song("1", "Stand By Me", "Ben E. King"), song("2", "Hello", undefined)];
  assert.deepEqual(
    searchSongs(songs, "STAND").map((s) => s.id),
    ["1"],
  );
  assert.deepEqual(
    searchSongs(songs, "king").map((s) => s.id),
    ["1"],
  );
  assert.equal(searchSongs(songs, "").length, 2);
  assert.equal(searchSongs(songs, "zzz").length, 0);
});

test("a performance's colors are its valid ones, in lower case, else the defaults", () => {
  assert.deepEqual(performanceColors(undefined), { bg_color: "#0b1120", text_color: "#ffffff", title_color: "#38bdf8" });
  assert.deepEqual(performanceColors({ bg_color: "#ABCDEF", text_color: "red", title_color: undefined }), {
    bg_color: "#abcdef",
    text_color: "#ffffff",
    title_color: "#38bdf8",
  });
});

test("songs are ordered from the slowest to the fastest, songs without a tempo last", () => {
  const bpms = { a: 120, b: 80, c: null, d: undefined, e: 100 };
  assert.deepEqual(orderByBpm(["a", "b", "c", "d", "e"], bpms), ["b", "e", "a", "c", "d"]);
  // a song twice in the list stays twice; unknown ids count as having no tempo
  assert.deepEqual(orderByBpm(["a", "x", "a", "b"], bpms), ["b", "a", "a", "x"]);
  assert.deepEqual(orderByBpm([], bpms), []);
});

test("moving an item swaps it with its neighbour", () => {
  const items = ["a", "b", "c"];
  assert.ok(moveItem(items, 1, -1));
  assert.deepEqual(items, ["b", "a", "c"]);
  assert.ok(moveItem(items, 1, 1));
  assert.deepEqual(items, ["b", "c", "a"]);
  assert.ok(!moveItem(items, 0, -1));
  assert.ok(!moveItem(items, 2, 1));
  assert.ok(!moveItem(items, 5, -1));
  assert.deepEqual(items, ["b", "c", "a"]);
});

test("reordering moves an item from one index to another, shifting the ones between", () => {
  const items = ["a", "b", "c", "d"];
  assert.ok(reorderItem(items, 0, 3));
  assert.deepEqual(items, ["b", "c", "d", "a"]);
  assert.ok(reorderItem(items, 3, 1));
  assert.deepEqual(items, ["b", "a", "c", "d"]);
  assert.ok(!reorderItem(items, 2, 2));
  assert.ok(!reorderItem(items, -1, 2));
  assert.ok(!reorderItem(items, 1, 4));
  assert.ok(!reorderItem(items, 1.5, 2));
  assert.deepEqual(items, ["b", "a", "c", "d"]);
});

test("dropIndexForY picks the slot matching how many other rows sit above the pointer", () => {
  const centers = [100, 140, 180];
  assert.equal(dropIndexForY(50, centers), 0);
  assert.equal(dropIndexForY(100, centers), 0);
  assert.equal(dropIndexForY(101, centers), 1);
  assert.equal(dropIndexForY(160, centers), 2);
  assert.equal(dropIndexForY(220, centers), 3);
  assert.equal(dropIndexForY(120, []), 0);
});

test("autoScrollSpeed scrolls near or past the edges and stops in the middle", () => {
  // Container spans y = 100..400, default zone = 48 (top zone 100..148, bottom zone 352..400)
  assert.equal(autoScrollSpeed(250, 100, 400), 0);
  assert.equal(autoScrollSpeed(148, 100, 400), 0);
  assert.equal(autoScrollSpeed(352, 100, 400), 0);

  // Near top edge: negative speed, stronger closer to the edge, capped past the edge
  const gentleUp = autoScrollSpeed(140, 100, 400, 48, 600);
  const fastUp = autoScrollSpeed(100, 100, 400, 48, 600);
  const pastTop = autoScrollSpeed(50, 100, 400, 48, 600);
  assert.ok(gentleUp < 0 && fastUp < gentleUp);
  assert.equal(fastUp, -600);
  assert.equal(pastTop, -600);

  // Near bottom edge: positive speed, stronger closer to the edge, capped past the edge
  const gentleDown = autoScrollSpeed(360, 100, 400, 48, 600);
  const fastDown = autoScrollSpeed(400, 100, 400, 48, 600);
  const pastBottom = autoScrollSpeed(500, 100, 400, 48, 600);
  assert.ok(gentleDown > 0 && fastDown > gentleDown);
  assert.equal(fastDown, 600);
  assert.equal(pastBottom, 600);

  // Very short container keeps a stationary middle third instead of overlapping zones
  assert.equal(autoScrollSpeed(130, 100, 160, 48, 600), 0);
  assert.ok(autoScrollSpeed(105, 100, 160, 48, 600) < 0);
  assert.ok(autoScrollSpeed(155, 100, 160, 48, 600) > 0);
  assert.equal(autoScrollSpeed(100, 100, 100), 0);
});

test("the total length is in whole minutes", () => {
  assert.equal(totalMinutes([]), 0);
  assert.equal(totalMinutes([song("1", "a", "", 90), song("2", "b", "", 60)]), 3);
  assert.equal(totalMinutes([song("1", "a", "", 100), song("2", "b")]), 2);
});

test("linking allows custom+custom and custom+song, but prevents linking two songs into one group", () => {
  const items: PerformanceItem[] = [
    { type: "slide", slide_id: "s1" },
    { type: "slide", slide_id: "s2" },
    { type: "song", song_id: "a" },
    { type: "slide", slide_id: "solo" },
    { type: "song", song_id: "b" },
  ];
  assert.ok(canLinkNext(items, 0)); // slide + slide
  assert.ok(toggleLinkNext(items, 0));
  assert.ok(canLinkNext(items, 1)); // (slide+slide) + song a -> still only 1 song!
  assert.ok(toggleLinkNext(items, 1));
  assert.ok(canLinkNext(items, 2)); // (s1+s2+a) + slide solo -> still only 1 song!
  assert.ok(toggleLinkNext(items, 2));
  assert.ok(!canLinkNext(items, 3)); // would join song a and song b -> forbidden!
  assert.ok(!toggleLinkNext(items, 3));

  // Unlink song a from solo, then solo can link to song b!
  assert.ok(toggleLinkNext(items, 2));
  assert.ok(canLinkNext(items, 3));
  assert.ok(toggleLinkNext(items, 3));
  assert.equal(performanceGroups(items).length, 2);
});

test("reorderGroup moves an entire linked group together", () => {
  const items: PerformanceItem[] = [
    { type: "slide", slide_id: "intro1", link_next: true },
    { type: "slide", slide_id: "intro2" },
    { type: "song", song_id: "a" },
    { type: "slide", slide_id: "solo", link_next: true },
    { type: "song", song_id: "b" },
  ];
  // Move (solo + b) [group 2] before song a [group 1]
  assert.ok(reorderGroup(items, 2, 1));
  assert.deepEqual(
    items.map((it) => (it.type === "song" ? it.song_id : it.slide_id)),
    ["intro1", "intro2", "solo", "b", "a"],
  );
  assert.equal(items[2]!.link_next, true);
  assert.equal(items[3]!.link_next, undefined);
});

test("orderItemsByBpm keeps unlinked custom slides in place and carries linked custom slides with their song", () => {
  const items: PerformanceItem[] = [
    { type: "slide", slide_id: "intro1", link_next: true },
    { type: "slide", slide_id: "intro2" },
    { type: "song", song_id: "fast" },
    { type: "slide", slide_id: "mid-pic" },
    { type: "slide", slide_id: "solo", link_next: true },
    { type: "song", song_id: "slow" },
  ];
  const ordered = orderItemsByBpm(items, { fast: 140, slow: 80 });
  assert.deepEqual(
    ordered.map((it) => (it.type === "song" ? it.song_id : it.slide_id)),
    ["intro1", "intro2", "solo", "slow", "mid-pic", "fast"],
  );
  // Link between solo and slow survived the BPM sort
  assert.equal(ordered[2]!.link_next, true);
  assert.equal(ordered[3]!.link_next, undefined);
});

test("removePerformanceItem safely unlinks neighbors so two songs never merge", () => {
  const items: PerformanceItem[] = [
    { type: "song", song_id: "a", link_next: true },
    { type: "slide", slide_id: "s1" },
    { type: "song", song_id: "b" },
  ];
  assert.ok(removePerformanceItem(items, 1));
  assert.equal(items.length, 2);
  assert.equal(items[0]!.link_next, undefined);
});

test("normalizePerformanceItems falls back to legacy song_ids and autoInclude sorts by auto_order", () => {
  const legacy = normalizePerformanceItems({ song_ids: ["x", "y"] });
  assert.deepEqual(legacy, [
    { type: "song", song_id: "x" },
    { type: "song", song_id: "y" },
  ]);
  const slides: CustomSlide[] = [
    { id: "s2", title: "About", kind: "image", text: "", media_end: "loop", auto_include: true, auto_order: 2 },
    { id: "s1", title: "Welcome", kind: "image", text: "", media_end: "loop", auto_include: true, auto_order: 1 },
    { id: "opt", title: "Solo", kind: "image", text: "מי ישיר?", media_end: "loop", auto_include: false, auto_order: 0 },
  ];
  assert.deepEqual(defaultAutoIncludeItems(slides), [
    { type: "slide", slide_id: "s1" },
    { type: "slide", slide_id: "s2" },
  ]);
});

test("slideDurationSeconds prefers probed media duration, falls back to mp4_duration, else null", () => {
  assert.equal(slideDurationSeconds(undefined), null);
  assert.equal(slideDurationSeconds(null), null);
  assert.equal(slideDurationSeconds({ duration: null, mp4_duration: null }), null);
  assert.equal(slideDurationSeconds({ duration: 0, mp4_duration: 0 }), null);
  assert.equal(slideDurationSeconds({ duration: 42.5, mp4_duration: 10 }), 42.5);
  assert.equal(slideDurationSeconds({ duration: null, mp4_duration: 15 }), 15);
  assert.equal(slideDurationSeconds({ duration: 0, mp4_duration: 15 }), 15);
});

test("totalSlideSeconds sums only slides with an effective duration", () => {
  assert.equal(totalSlideSeconds([]), 0);
  assert.equal(
    totalSlideSeconds([
      { duration: 30, mp4_duration: null },
      { duration: null, mp4_duration: null },
      { duration: null, mp4_duration: 12 },
    ]),
    42,
  );
});

test("formatSlideTotalDuration formats seconds under a minute and whole minutes from 1 min on", () => {
  assert.equal(formatSlideTotalDuration(0), "");
  assert.equal(formatSlideTotalDuration(-5), "");
  assert.equal(formatSlideTotalDuration(NaN), "");
  assert.equal(formatSlideTotalDuration(0.4), "1 שנ'");
  assert.equal(formatSlideTotalDuration(45), "45 שנ'");
  assert.equal(formatSlideTotalDuration(59.4), "59 שנ'");
  assert.equal(formatSlideTotalDuration(59.6), "1 דק'");
  assert.equal(formatSlideTotalDuration(60), "1 דק'");
  assert.equal(formatSlideTotalDuration(90), "2 דק'");
  assert.equal(formatSlideTotalDuration(180), "3 דק'");
});

test("isPointInRect matches points inside or on edges of a non-empty rect and rejects outside or collapsed rects", () => {
  const rect = { left: 100, right: 300, top: 50, bottom: 250 };
  assert.ok(isPointInRect(200, 150, rect));
  assert.ok(isPointInRect(100, 50, rect));
  assert.ok(isPointInRect(300, 250, rect));
  assert.ok(!isPointInRect(99, 150, rect));
  assert.ok(!isPointInRect(301, 150, rect));
  assert.ok(!isPointInRect(200, 49, rect));
  assert.ok(!isPointInRect(200, 251, rect));
  assert.ok(!isPointInRect(100, 50, { left: 100, right: 100, top: 50, bottom: 250 }));
  assert.ok(!isPointInRect(200, 50, { left: 100, right: 300, top: 50, bottom: 50 }));
});

test("insertItemAtGroup inserts songs and slides at group boundaries without breaking linked groups", () => {
  const items: PerformanceItem[] = [];
  assert.equal(insertItemAtGroup(items, { type: "song", song_id: "a" }, 0), 0);
  assert.equal(insertItemAtGroup(items, { type: "slide", slide_id: "intro", link_next: true }, 0), 0);
  // Newly inserted item is stripped of link_next
  assert.equal(items[0]!.link_next, undefined);
  // Link intro + song a into group 0
  assert.ok(toggleLinkNext(items, 0));
  assert.equal(insertItemAtGroup(items, { type: "song", song_id: "b" }, 1), 2);
  // Groups are now: [0: intro+a], [1: b]
  // Insert slide between group 0 and group 1 -> flat index 2
  assert.equal(insertItemAtGroup(items, { type: "slide", slide_id: "mid" }, 1), 2);
  // Insert song before group 0 (clamps negative index) -> flat index 0
  assert.equal(insertItemAtGroup(items, { type: "song", song_id: "first" }, -2), 0);
  // Insert slide after last group (clamps large index) -> flat index end
  assert.equal(insertItemAtGroup(items, { type: "slide", slide_id: "outro" }, 99), 5);
  assert.deepEqual(
    items.map((it) => (it.type === "song" ? it.song_id : it.slide_id)),
    ["first", "intro", "a", "mid", "b", "outro"],
  );
  // Linked group (intro + a) stayed intact at indices 1..2
  assert.equal(items[0]!.link_next, undefined);
  assert.equal(items[1]!.link_next, true);
  assert.equal(items[2]!.link_next, undefined);
});

test("partitionAutoSlides and defaultAutoIncludeItems place unpinned before pinned-at-end and sort other alphabetically", () => {
  const slides: CustomSlide[] = [
    { id: "o2", title: "Zebra", kind: "image", text: "", media_end: "loop", auto_include: false, auto_order: 0 },
    { id: "p1", title: "Ready", kind: "image", text: "", media_end: "loop", auto_include: true, auto_pin_end: true, auto_order: 1 },
    { id: "u2", title: "Rules", kind: "image", text: "", media_end: "loop", auto_include: true, auto_pin_end: false, auto_order: 2 },
    { id: "o1", title: "Alpha", kind: "image", text: "", media_end: "loop", auto_include: false, auto_order: 0 },
    { id: "u1", title: "Welcome", kind: "image", text: "", media_end: "loop", auto_include: true, auto_order: 1 },
  ];
  const part = partitionAutoSlides(slides);
  assert.deepEqual(
    part.unpinned.map((s) => s.id),
    ["u1", "u2"],
  );
  assert.deepEqual(
    part.pinned.map((s) => s.id),
    ["p1"],
  );
  assert.deepEqual(
    part.other.map((s) => s.id),
    ["o1", "o2"],
  );
  assert.deepEqual(defaultAutoIncludeItems(slides), [
    { type: "slide", slide_id: "u1" },
    { type: "slide", slide_id: "u2" },
    { type: "slide", slide_id: "p1" },
  ]);
});

test("applyAutoSlideDrop handles reordering, pinning, unpinning, promoting, demoting, and no-op drops", () => {
  const initial: CustomSlide[] = [
    { id: "u1", title: "Welcome", kind: "image", text: "", media_end: "loop", auto_include: true, auto_pin_end: false, auto_order: 1 },
    { id: "u2", title: "Rules", kind: "image", text: "", media_end: "loop", auto_include: true, auto_pin_end: false, auto_order: 2 },
    { id: "p1", title: "Start Singing", kind: "image", text: "", media_end: "loop", auto_include: true, auto_pin_end: true, auto_order: 1 },
    { id: "o1", title: "Solo", kind: "image", text: "", media_end: "loop", auto_include: false, auto_order: 0 },
  ];

  // Dropping other slide in other is a no-op
  const noopOther = applyAutoSlideDrop(initial, "o1", "other", 0);
  assert.equal(noopOther.changed, false);

  // Dropping u1 back at index 0 of unpinned is a no-op
  const noopSame = applyAutoSlideDrop(initial, "u1", "unpinned", 0);
  assert.equal(noopSame.changed, false);

  // Reorder u1 after u2 (index 1 among other unpinned rows)
  const reordered = applyAutoSlideDrop(initial, "u1", "unpinned", 1);
  assert.equal(reordered.changed, true);
  assert.deepEqual(reordered.unpinnedIds, ["u2", "u1"]);
  assert.deepEqual(reordered.pinnedIds, ["p1"]);

  // Promote o1 directly into pinned at index 0 (before p1)
  const promotedPinned = applyAutoSlideDrop(reordered.slides, "o1", "pinned", 0);
  assert.equal(promotedPinned.changed, true);
  assert.deepEqual(promotedPinned.unpinnedIds, ["u2", "u1"]);
  assert.deepEqual(promotedPinned.pinnedIds, ["o1", "p1"]);

  // Drag pinned p1 above divider into unpinned at index 1
  const unpinned = applyAutoSlideDrop(promotedPinned.slides, "p1", "unpinned", 1);
  assert.equal(unpinned.changed, true);
  assert.deepEqual(unpinned.unpinnedIds, ["u2", "p1", "u1"]);
  assert.deepEqual(unpinned.pinnedIds, ["o1"]);

  // Demote u2 to other
  const demoted = applyAutoSlideDrop(unpinned.slides, "u2", "other", 0);
  assert.equal(demoted.changed, true);
  assert.deepEqual(demoted.unpinnedIds, ["p1", "u1"]);
  assert.deepEqual(demoted.pinnedIds, ["o1"]);
  const u2After = demoted.slides.find((s) => s.id === "u2")!;
  assert.equal(u2After.auto_include, false);
  assert.equal(u2After.auto_pin_end, false);
  assert.equal(u2After.auto_order, 0);
});
