import { describe, it } from "node:test";
import assert from "node:assert/strict";
import { computeLyricsDiff } from "./lyrics-diff.ts";

describe("computeLyricsDiff", () => {
  it("reports unchanged lyrics cleanly", () => {
    const res = computeLyricsDiff("שורה 1\nשורה 2", "שורה 1\r\nשורה 2\n");
    assert.equal(res.changed, false);
    assert.equal(res.addedLines, 0);
    assert.equal(res.removedLines, 0);
    assert.equal(res.lines.length, 2);
  });

  it("computes minimal additions and deletions across verses", () => {
    const res = computeLyricsDiff("בית 1\nמילה שגויה\n\nפזמון", "בית 1\nמילה נכונה\n\nפזמון\n\nפזמון");
    assert.equal(res.changed, true);
    assert.equal(res.removedLines, 1);
    assert.equal(res.addedLines, 3);
    assert.ok(res.lines.some((l) => l.kind === "del" && l.text === "מילה שגויה"));
    assert.ok(res.lines.some((l) => l.kind === "add" && l.text === "מילה נכונה"));
  });
});
