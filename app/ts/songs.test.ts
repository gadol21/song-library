import { test } from "node:test";
import assert from "node:assert/strict";
import { isVideoSong, songTheme } from "./songs.ts";
import type { Song } from "./types.ts";

const song = (extra: Partial<Song>): Song => ({ id: "x", title: "X", verses: [], ...extra });

test("a video song needs the mark and the file", () => {
  assert.ok(isVideoSong(song({ source: "video", has_video: true })));
  assert.ok(!isVideoSong(song({ source: "video" })));
  assert.ok(!isVideoSong(song({ has_video: true })));
  assert.ok(!isVideoSong(null));
  assert.ok(!isVideoSong(undefined));
});

test("unknown themes are blank", () => {
  assert.equal(songTheme("aurora"), "aurora");
  assert.equal(songTheme("spotlight"), "spotlight");
  assert.equal(songTheme("ai"), "ai");
  assert.equal(songTheme("blank"), "blank");
  assert.equal(songTheme("neon"), "blank");
  assert.equal(songTheme(undefined), "blank");
});
