import { test } from "node:test";
import assert from "node:assert/strict";
import { moveItem, orderByBpm, performanceColors, searchPerformances, searchSongs, sortPerformances, totalMinutes } from "./performances.ts";
import type { Performance, Song } from "./types.ts";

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

test("the total length is in whole minutes", () => {
  assert.equal(totalMinutes([]), 0);
  assert.equal(totalMinutes([song("1", "a", "", 90), song("2", "b", "", 60)]), 3);
  assert.equal(totalMinutes([song("1", "a", "", 100), song("2", "b")]), 2);
});
