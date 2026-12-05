import assert from "node:assert/strict";
import { test } from "node:test";
import { UndoHistory, matchHistoryShortcut } from "./history.ts";

interface Doc {
  title: string;
  items: string[];
}

test("reset establishes baseline with nothing to undo or redo", () => {
  const h = new UndoHistory<Doc>();
  h.reset({ title: "A", items: ["1"] });
  assert.equal(h.canUndo(), false);
  assert.equal(h.canRedo(), false);
  assert.equal(h.undo(), null);
  assert.equal(h.redo(), null);
  assert.deepEqual(h.current(), { title: "A", items: ["1"] });
});

test("push, undo, and redo step cleanly through distinct states", () => {
  const h = new UndoHistory<Doc>();
  h.reset({ title: "A", items: [] });

  assert.equal(h.push({ title: "A", items: ["s1"] }), true);
  assert.equal(h.push({ title: "A", items: ["s1", "s2"] }), true);
  assert.equal(h.undoCount(), 2);
  assert.equal(h.redoCount(), 0);

  assert.deepEqual(h.undo(), { title: "A", items: ["s1"] });
  assert.equal(h.canUndo(), true);
  assert.equal(h.canRedo(), true);

  assert.deepEqual(h.undo(), { title: "A", items: [] });
  assert.equal(h.canUndo(), false);
  assert.equal(h.undo(), null);

  assert.deepEqual(h.redo(), { title: "A", items: ["s1"] });
  assert.deepEqual(h.redo(), { title: "A", items: ["s1", "s2"] });
  assert.equal(h.canRedo(), false);
  assert.equal(h.redo(), null);
});

test("no-op pushes identical to the current state are ignored", () => {
  const h = new UndoHistory<Doc>();
  h.reset({ title: "A", items: ["1"] });
  assert.equal(h.push({ title: "A", items: ["1"] }), false);
  assert.equal(h.canUndo(), false);
});

test("pushing a new change after undo clears the redo stack", () => {
  const h = new UndoHistory<Doc>();
  h.reset({ title: "v0", items: [] });
  h.push({ title: "v1", items: [] });
  h.push({ title: "v2", items: [] });
  assert.deepEqual(h.undo(), { title: "v1", items: [] });
  assert.equal(h.canRedo(), true);

  h.push({ title: "v1b", items: [] });
  assert.equal(h.canRedo(), false);
  assert.equal(h.redo(), null);
  assert.deepEqual(h.undo(), { title: "v1", items: [] });
});

test("coalescing merges rapid edits with the same key into one undo step", () => {
  const h = new UndoHistory<Doc>({ coalesceMs: 800 });
  h.reset({ title: "", items: [] });

  h.push({ title: "ה", items: [] }, { coalesceKey: "title", now: 1000 });
  h.push({ title: "הו", items: [] }, { coalesceKey: "title", now: 1200 });
  h.push({ title: "הופ", items: [] }, { coalesceKey: "title", now: 1500 });
  assert.equal(h.undoCount(), 1);
  assert.deepEqual(h.current(), { title: "הופ", items: [] });

  // After the coalesce window expires, a new edit creates a separate undo step
  h.push({ title: "הופעה", items: [] }, { coalesceKey: "title", now: 2500 });
  assert.equal(h.undoCount(), 2);

  assert.deepEqual(h.undo(), { title: "הופ", items: [] });
  assert.deepEqual(h.undo(), { title: "", items: [] });
  assert.deepEqual(h.redo(), { title: "הופ", items: [] });
  assert.deepEqual(h.redo(), { title: "הופעה", items: [] });
});

test("different coalesce keys or discrete actions are never coalesced together", () => {
  const h = new UndoHistory<Doc>({ coalesceMs: 800 });
  h.reset({ title: "", items: [] });

  h.push({ title: "A", items: [] }, { coalesceKey: "title", now: 1000 });
  h.push({ title: "A", items: ["1"] }, { now: 1100 });
  h.push({ title: "AB", items: ["1"] }, { coalesceKey: "title", now: 1200 });
  assert.equal(h.undoCount(), 3);
});

test("history respects maxEntries by dropping the oldest undo states", () => {
  const h = new UndoHistory<Doc>({ maxEntries: 3 });
  h.reset({ title: "0", items: [] });
  h.push({ title: "1", items: [] });
  h.push({ title: "2", items: [] });
  h.push({ title: "3", items: [] });
  h.push({ title: "4", items: [] });

  assert.equal(h.undoCount(), 3);
  assert.deepEqual(h.undo(), { title: "3", items: [] });
  assert.deepEqual(h.undo(), { title: "2", items: [] });
  assert.deepEqual(h.undo(), { title: "1", items: [] });
  assert.equal(h.undo(), null);
});

test("stored snapshots are isolated from external mutations", () => {
  const h = new UndoHistory<Doc>();
  const doc: Doc = { title: "A", items: ["1"] };
  h.reset(doc);
  doc.items.push("mutated");
  assert.deepEqual(h.current(), { title: "A", items: ["1"] });

  h.push({ title: "A", items: ["1", "2"] });
  const restored = h.undo()!;
  restored.items.push("mutated-after-undo");
  assert.deepEqual(h.current(), { title: "A", items: ["1"] });
});

test("updatePresent refreshes derived state without pushing an extra undo entry", () => {
  const h = new UndoHistory<Doc>();
  h.reset({ title: "A", items: ["v1"] });
  h.push({ title: "B", items: ["v1"] }, { coalesceKey: "lyrics", now: 100 });
  h.updatePresent({ title: "B", items: ["v1", "v2"] });

  assert.equal(h.undoCount(), 1);
  assert.deepEqual(h.undo(), { title: "A", items: ["v1"] });
  assert.deepEqual(h.redo(), { title: "B", items: ["v1", "v2"] });
});

test("matchHistoryShortcut recognizes Ctrl/Cmd+Z, Shift+Z, Y, and Hebrew keyboard layout", () => {
  assert.equal(matchHistoryShortcut({ ctrlKey: true, metaKey: false, altKey: false, shiftKey: false, code: "KeyZ", key: "z" }), "undo");
  assert.equal(matchHistoryShortcut({ ctrlKey: true, metaKey: false, altKey: false, shiftKey: false, code: "KeyZ", key: "ז" }), "undo");
  assert.equal(matchHistoryShortcut({ ctrlKey: false, metaKey: true, altKey: false, shiftKey: false, code: "KeyZ", key: "z" }), "undo");
  assert.equal(matchHistoryShortcut({ ctrlKey: true, metaKey: false, altKey: false, shiftKey: true, code: "KeyZ", key: "Z" }), "redo");
  assert.equal(matchHistoryShortcut({ ctrlKey: true, metaKey: false, altKey: false, shiftKey: false, code: "KeyY", key: "ט" }), "redo");
  assert.equal(matchHistoryShortcut({ ctrlKey: true, metaKey: false, altKey: true, shiftKey: false, code: "KeyZ", key: "z" }), null);
  assert.equal(matchHistoryShortcut({ ctrlKey: false, metaKey: false, altKey: false, shiftKey: false, code: "KeyZ", key: "z" }), null);
  assert.equal(matchHistoryShortcut({ ctrlKey: true, metaKey: false, altKey: false, shiftKey: true, code: "KeyY", key: "Y" }), null);
});
