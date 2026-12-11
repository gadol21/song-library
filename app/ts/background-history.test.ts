import assert from "node:assert/strict";
import test from "node:test";
import { BackgroundHistoryCache, bytesToBase64, normalizeImageMime } from "./background-history.ts";
import { UndoHistory } from "./history.ts";
import type { StudioBackground } from "./state.ts";

test("bytesToBase64 encodes small, empty, and large multi-chunk binary payloads", () => {
  assert.equal(bytesToBase64(new Uint8Array()), "");
  assert.equal(bytesToBase64(new Uint8Array([0xff, 0xd8, 0xff, 0xe0])), Buffer.from([0xff, 0xd8, 0xff, 0xe0]).toString("base64"));

  const big = new Uint8Array(100_000);
  for (let i = 0; i < big.length; i++) big[i] = i & 0xff;
  assert.equal(bytesToBase64(big), Buffer.from(big).toString("base64"));
});

test("normalizeImageMime extracts image MIME types and falls back to image/png", () => {
  assert.equal(normalizeImageMime("image/jpeg; charset=binary"), "image/jpeg");
  assert.equal(normalizeImageMime("IMAGE/PNG"), "image/png");
  assert.equal(normalizeImageMime("application/octet-stream"), "image/png");
  assert.equal(normalizeImageMime(null), "image/png");
});

test("undo restores an existing server-loaded background once its bytes are cached before replacement", () => {
  const cache = new BackgroundHistoryCache();
  interface Snap {
    title: string;
    background: StudioBackground | null;
  }
  const history = new UndoHistory<Snap>({
    equals: (a, b) => a.title === b.title && cache.equal(a.background, b.background),
  });

  // 1. Song loaded from library: background exists only as a server URL (no base64 yet)
  const initialUrl = "/api/songs/my-song/background?v=1700000000";
  history.reset({ title: "שיר", background: { url: initialUrl, textColor: "#ffffff" } });

  // 2. Before generating a new background, existing image bytes are fetched and cached
  cache.remember(initialUrl, "T0xEX0pQRUc=", "image/jpeg");

  // Unrelated edit after caching does not create a spurious background diff against snap0
  history.push({ title: "שיר מעודכן", background: cache.resolve({ url: initialUrl, textColor: "#ffffff" }) });
  assert.equal(history.undoCount(), 1);

  // 3. New AI background is generated (overwriting disk on save)
  const newBg: StudioBackground = {
    url: "data:image/jpeg;base64,TkVXX0pQRUc=",
    base64: "TkVXX0pQRUc=",
    mimeType: "image/jpeg",
    textColor: "#ffffff",
  };
  history.push({ title: "שיר מעודכן", background: newBg });
  assert.equal(history.undoCount(), 2);

  // 4. Undo restores the previous background as a JPEG data URL WITH base64 so autosave restores disk
  const afterUndo = history.undo()!;
  const restored = cache.toRestored(afterUndo.background)!;
  assert.equal(restored.base64, "T0xEX0pQRUc=");
  assert.equal(restored.mimeType, "image/jpeg");
  assert.equal(restored.url, "data:image/jpeg;base64,T0xEX0pQRUc=");
  assert.equal(restored.textColor, "#ffffff");

  // 5. Undoing the title edit sees the same background key as snap0 (no unnecessary background re-upload)
  const beforeTitle = history.undo()!;
  assert.ok(cache.equal(beforeTitle.background, afterUndo.background));
  assert.equal(beforeTitle.title, "שיר");

  // 6. Redoing twice brings the newly generated background back cleanly
  history.redo();
  const afterRedo = history.redo()!;
  const restoredNew = cache.toRestored(afterRedo.background)!;
  assert.equal(restoredNew.base64, "TkVXX0pQRUc=");
  assert.equal(restoredNew.url, "data:image/jpeg;base64,TkVXX0pQRUc=");
});

test("undoing a newly generated background when none existed restores null and redo brings it back", () => {
  const cache = new BackgroundHistoryCache();
  interface Snap {
    background: StudioBackground | null;
  }
  const history = new UndoHistory<Snap>({
    equals: (a, b) => cache.equal(a.background, b.background),
  });

  history.reset({ background: null });
  const generated: StudioBackground = {
    url: "data:image/png;base64,R0VORVJBVEVE",
    base64: "R0VORVJBVEVE",
    mimeType: "image/png",
    textColor: "#112233",
  };
  history.push({ background: generated });

  const undone = history.undo()!;
  assert.equal(undone.background, null);
  assert.equal(cache.toRestored(undone.background), null);

  const redone = cache.toRestored(history.redo()!.background);
  assert.deepEqual(redone, generated);
});
