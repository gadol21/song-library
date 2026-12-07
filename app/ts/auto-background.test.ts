import assert from "node:assert/strict";
import test from "node:test";
import { shouldApplyAutoBackground, shouldAutoGenerateBackground } from "./auto-background.ts";

test("shouldAutoGenerateBackground runs for blank or ai theme when title and lyrics exist and no background exists", () => {
  assert.equal(shouldAutoGenerateBackground({ title: "הללויה", lyrics: "הללויה לעולם", theme: "blank", hasBackground: false }), true);
  assert.equal(shouldAutoGenerateBackground({ title: "הללויה", lyrics: "הללויה לעולם", theme: "ai", hasBackground: false }), true);
});

test("shouldAutoGenerateBackground skips when title or lyrics are missing", () => {
  assert.equal(shouldAutoGenerateBackground({ title: "   ", lyrics: "הללויה לעולם", theme: "blank", hasBackground: false }), false);
  assert.equal(shouldAutoGenerateBackground({ title: "הללויה", lyrics: "\n  ", theme: "blank", hasBackground: false }), false);
});

test("shouldAutoGenerateBackground skips when a background already exists or a procedural theme is selected", () => {
  assert.equal(shouldAutoGenerateBackground({ title: "הללויה", lyrics: "הללויה לעולם", theme: "ai", hasBackground: true }), false);
  assert.equal(shouldAutoGenerateBackground({ title: "הללויה", lyrics: "הללויה לעולם", theme: "blank", hasBackground: true }), false);
  assert.equal(shouldAutoGenerateBackground({ title: "הללויה", lyrics: "הללויה לעולם", theme: "aurora", hasBackground: false }), false);
  assert.equal(shouldAutoGenerateBackground({ title: "הללויה", lyrics: "הללויה לעולם", theme: "spotlight", hasBackground: false }), false);
});

test("shouldApplyAutoBackground only applies when no background exists and theme is still blank or ai", () => {
  assert.equal(shouldApplyAutoBackground({ theme: "blank", hasBackground: false }), true);
  assert.equal(shouldApplyAutoBackground({ theme: "ai", hasBackground: false }), true);
  assert.equal(shouldApplyAutoBackground({ theme: "ai", hasBackground: true }), false);
  assert.equal(shouldApplyAutoBackground({ theme: "aurora", hasBackground: false }), false);
  assert.equal(shouldApplyAutoBackground({ theme: "spotlight", hasBackground: false }), false);
});
