import assert from "node:assert/strict";
import { describe, it } from "node:test";
import { applyLyricsAuditChanges, formatAudioRange, hasActionableAudit, originalVersesForChange, splitEditedVerses } from "./lyrics-audit.ts";
import type { LyricsAudit, LyricsAuditChange } from "./types.ts";

describe("lyrics-audit pure logic", () => {
  const verses = ["V1", "V2", "V3", "V4", "V5", "V6", "V7", "V8", "V9"];

  it("identifies actionable audits and ignores exact or empty ones", () => {
    const exact: LyricsAudit = { overall_match: "exact", summary_he: "תואם", matching_verses: [1], changes: [] };
    assert.equal(hasActionableAudit(exact), false);
    assert.equal(hasActionableAudit(null), false);

    const mismatch: LyricsAudit = {
      overall_match: "major_mismatch",
      summary_he: "שונה",
      matching_verses: [1, 2, 6],
      changes: [
        {
          title_he: "החלפת בתים 3–5",
          kind: "replace",
          from_verse: 3,
          to_verse: 5,
          after_verse: null,
          approx_start: 84,
          approx_end: 102,
          proposed_verses: ["NEW3"],
          notes_he: "",
        },
      ],
    };
    assert.equal(hasActionableAudit(mismatch), true);
  });

  it("applies only checked replace/delete/insert changes with inline user edits", () => {
    const changes: LyricsAuditChange[] = [
      {
        title_he: "החלפת בתים 3–5",
        kind: "replace",
        from_verse: 3,
        to_verse: 5,
        after_verse: null,
        approx_start: 84,
        approx_end: 102,
        proposed_verses: ["COUNTING"],
        notes_he: "",
      },
      {
        title_he: "החלפת בתים 7–9",
        kind: "replace",
        from_verse: 7,
        to_verse: 9,
        after_verse: null,
        approx_start: 121,
        approx_end: 130,
        proposed_verses: ["OUTRO"],
        notes_he: "",
      },
    ];

    // Both checked, first one edited inline by user into two verses
    const both = applyLyricsAuditChanges(verses, changes, [
      { checked: true, editedText: "COUNTING_EDITED_A\n\nCOUNTING_EDITED_B" },
      { checked: true, editedText: "OUTRO" },
    ]);
    assert.deepEqual(both, ["V1", "V2", "COUNTING_EDITED_A", "COUNTING_EDITED_B", "V6", "OUTRO"]);

    // Only second checked -> V3..V5 stay untouched
    const onlySecond = applyLyricsAuditChanges(verses, changes, [
      { checked: false, editedText: "IGNORED" },
      { checked: true, editedText: "OUTRO" },
    ]);
    assert.deepEqual(onlySecond, ["V1", "V2", "V3", "V4", "V5", "V6", "OUTRO"]);
  });

  it("handles delete and insert changes cleanly", () => {
    const changes: LyricsAuditChange[] = [
      {
        title_he: "הוספה בהתחלה",
        kind: "insert",
        from_verse: null,
        to_verse: null,
        after_verse: 0,
        approx_start: 2,
        approx_end: 8,
        proposed_verses: ["INTRO"],
        notes_he: "",
      },
      {
        title_he: "מחיקת בית 2",
        kind: "delete",
        from_verse: 2,
        to_verse: 2,
        after_verse: null,
        approx_start: null,
        approx_end: null,
        proposed_verses: [],
        notes_he: "",
      },
      {
        title_he: "הוספת סיום",
        kind: "insert",
        from_verse: null,
        to_verse: null,
        after_verse: 3,
        approx_start: 90,
        approx_end: 100,
        proposed_verses: ["FINAL"],
        notes_he: "",
      },
    ];
    const result = applyLyricsAuditChanges(["A", "B", "C"], changes, [
      { checked: true, editedText: "INTRO" },
      { checked: true, editedText: "" },
      { checked: true, editedText: "FINAL" },
    ]);
    assert.deepEqual(result, ["INTRO", "A", "C", "FINAL"]);
  });

  it("extracts original verses and formats audio ranges", () => {
    assert.deepEqual(
      originalVersesForChange(verses, {
        title_he: "",
        kind: "replace",
        from_verse: 3,
        to_verse: 5,
        after_verse: null,
        approx_start: null,
        approx_end: null,
        proposed_verses: [],
        notes_he: "",
      }),
      ["V3", "V4", "V5"],
    );
    assert.equal(formatAudioRange(84, 102), "1:24–1:42");
    assert.equal(formatAudioRange(12, null), "0:12");
    assert.equal(formatAudioRange(null, 50), "");
    assert.deepEqual(splitEditedVerses("  שורה 1 \n שורה 2 \n\n  שורה 3  "), ["שורה 1\nשורה 2", "שורה 3"]);
  });
});
