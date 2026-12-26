import { describe, it } from "node:test";
import assert from "node:assert/strict";
import {
  batchRowStatusMeta,
  computeDashTooltipPosition,
  countRemainingBatchReviews,
  findNextBatchReviewRow,
  formatBatchHeaderPill,
  formatOtherArtistWarning,
  formatSourceSelectionStatus,
  hasBatchRowExtras,
  hasPinnedKaraokeSource,
  isBatchRowBlank,
  parseBulkPasteLines,
  reconcileTrailingBlankRow,
  validateBatchDraft,
  type BatchDraftRow,
} from "./batch-prepare.ts";
import type { BatchSnapshot, Song } from "./types.ts";

function makeSong(overrides: Partial<Song>): Song {
  return {
    id: "s1",
    title: "אבניבי",
    artist: "יזהר כהן",
    verses: [],
    ...overrides,
  };
}

function makeDraft(overrides: Partial<BatchDraftRow> & { id: string }): BatchDraftRow {
  return {
    title: "",
    artist: "",
    audio_mode: "singer_only",
    karaoke_file: null,
    karaoke_url: "",
    singer_file: null,
    singer_url: "",
    lyrics: "",
    guidance: "",
    skip: false,
    ...overrides,
  };
}

describe("batch-prepare pure helpers", () => {
  it("parses dash-separated, numbered, tab-separated, header, and title-only lines", () => {
    const raw = [
      "שיר\tאמן",
      "אבניבי\tיזהר כהן\thttps://youtu.be/abc12345678\tגרסה מקורית",
      '1. שיר לשלום - להקת הנח"ל',
      "• סופר-סטאר — רוני דואני",
      "2) Yesterday – The Beatles https://www.youtube.com/watch?v=xyz98765432",
      "שיר בלי אמן",
      "",
    ].join("\n");

    const parsed = parseBulkPasteLines(raw);
    assert.equal(parsed.length, 5);
    assert.deepEqual(parsed[0], {
      title: "אבניבי",
      artist: "יזהר כהן",
      karaoke_url: "https://youtu.be/abc12345678",
      guidance: "גרסה מקורית",
    });
    assert.deepEqual(parsed[1], { title: "שיר לשלום", artist: 'להקת הנח"ל' });
    assert.deepEqual(parsed[2], { title: "סופר-סטאר", artist: "רוני דואני" });
    assert.deepEqual(parsed[3], {
      title: "Yesterday",
      artist: "The Beatles",
      karaoke_url: "https://www.youtube.com/watch?v=xyz98765432",
    });
    assert.deepEqual(parsed[4], { title: "שיר בלי אמן", artist: "" });
  });

  it("validates draft rows, flags missing artists, exact duplicates, same-title different-artist warnings, and file-attached rows", () => {
    const library = [
      makeSong({ id: "abanibi", title: "אבניבי", artist: "יזהר כהן" }),
      makeSong({ id: "artzenu", title: "ארצנו הקטנטונת", artist: "יגאל בשן" }),
    ];
    const fakeFile = new File(["audio"], "my_karaoke.mp3", { type: "audio/mpeg" });
    const rows = [
      makeDraft({ id: "r1", title: "אבניבי", artist: "יזהר כהן", skip: true }),
      makeDraft({ id: "r2", title: "אהבת נעוריי", artist: "שלום חנוך", karaoke_file: fakeFile }),
      makeDraft({ id: "r3", title: "שיר חסר אמן", artist: "" }),
      makeDraft({ id: "r4", title: "ארצנו הקטנטונת", artist: "רמי קלינשטיין" }),
      makeDraft({ id: "r5" }), // blank row ignored
      makeDraft({ id: "r6", karaoke_file: fakeFile }), // file attached without title/artist -> flagged invalid, not blank
    ];

    const summary = validateBatchDraft(rows, library);
    assert.equal(summary.runnableCount, 2);
    assert.equal(summary.skippedCount, 1);
    assert.equal(summary.invalidCount, 2);
    assert.equal(summary.duplicateCount, 1);
    assert.equal(summary.otherArtistCount, 1);
    assert.equal(summary.validations.get("r1")?.duplicate?.id, "abanibi");
    assert.equal(summary.validations.get("r1")?.otherArtistMatches.length, 0);
    assert.equal(summary.validations.get("r3")?.missingArtist, true);
    const otherMatch = summary.validations.get("r4")?.otherArtistMatches ?? [];
    assert.equal(otherMatch.length, 1);
    assert.equal(otherMatch[0]?.id, "artzenu");
    assert.equal(formatOtherArtistWarning(otherMatch), "קיים כבר בביצוע יגאל בשן");
    assert.equal(summary.validations.get("r4")?.willRun, true);
    assert.equal(summary.validations.get("r5")?.isBlank, true);
    assert.equal(summary.validations.get("r6")?.isBlank, false);
    assert.equal(summary.validations.get("r6")?.missingTitle, true);
    assert.equal(hasPinnedKaraokeSource(rows[1]!), true);
    assert.equal(hasBatchRowExtras(rows[1]!), true);
    assert.equal(formatSourceSelectionStatus(fakeFile, ""), "קובץ: my_karaoke.mp3");
    assert.equal(formatSourceSelectionStatus(null, "https://youtu.be/abc", "Official Karaoke"), "יוטיוב: Official Karaoke");
    assert.equal(formatSourceSelectionStatus(null, "https://youtu.be/abc"), "קישור יוטיוב");
    assert.equal(formatSourceSelectionStatus(null, ""), "");
  });

  it("navigates to the next ready-to-review song before needs_attention and formats header pill", () => {
    const batch: BatchSnapshot = {
      batch_id: "b1",
      state: "running",
      paused: false,
      paused_bot_check: false,
      youtube_login_busy: false,
      vocal_queue_busy: true,
      elapsed_seconds: 25,
      total_cost_usd: 0.14,
      counts: {
        total: 4,
        queued: 1,
        in_progress: 0,
        needs_review: 2,
        needs_attention: 1,
        approved: 0,
        skipped: 0,
        failed: 0,
        cancelled: 0,
      },
      rows: [
        {
          row_index: 0,
          row_id: "row-1",
          title: "שיר 1",
          artist: "אמן 1",
          audio_mode: "singer_only",
          status: "needs_attention",
          song_id: "s1",
          stage: "דורש טיפול",
          turn: 5,
          max_turns: 30,
          cost_usd: 0.05,
          elapsed_seconds: 12,
        },
        {
          row_index: 1,
          row_id: "row-2",
          title: "שיר 2",
          artist: "אמן 2",
          audio_mode: "singer_only",
          status: "needs_review",
          song_id: "s2",
          stage: "מוכן לבדיקה",
          turn: 1,
          max_turns: 30,
          cost_usd: 0.04,
          elapsed_seconds: 10,
        },
        {
          row_index: 2,
          row_id: "row-3",
          title: "שיר 3",
          artist: "אמן 3",
          audio_mode: "singer_only",
          status: "needs_review",
          song_id: "s3",
          stage: "מוכן לבדיקה",
          turn: 2,
          max_turns: 30,
          cost_usd: 0.05,
          elapsed_seconds: 11,
        },
        {
          row_index: 3,
          row_id: "row-4",
          title: "שיר 4",
          artist: "אמן 4",
          audio_mode: "singer_only",
          status: "queued",
          song_id: null,
          stage: "ממתין בתור...",
          turn: 0,
          max_turns: 30,
          cost_usd: 0,
          elapsed_seconds: 0,
        },
      ],
    };

    // Starting at s2 -> picks s3 (needs_review), then s1 (needs_attention)
    assert.equal(findNextBatchReviewRow(batch, "s2")?.song_id, "s3");
    batch.rows[2]!.status = "approved";
    assert.equal(findNextBatchReviewRow(batch, "s2")?.song_id, "s1");
    assert.equal(countRemainingBatchReviews(batch, "s2"), 1);

    assert.equal(formatBatchHeaderPill(batch), "הכנה מרובה: 3/4 · 3 לבדיקה");
    batch.state = "paused_bot_check";
    assert.equal(formatBatchHeaderPill(batch), "הכנה מרובה: מושהה (נדרשת התחברות ליוטיוב)");
    assert.equal(batchRowStatusMeta("approved").label, "אושר");
    assert.equal(batchRowStatusMeta("needs_attention").label, "דורש טיפול");
  });

  it("maintains a single trailing blank row on init, typing, clearing, and paste", () => {
    let seq = 1;
    const makeBlank = () => makeDraft({ id: `auto-${seq++}` });

    // Empty list -> seeds 1 blank row
    const rows: BatchDraftRow[] = [];
    const r0 = reconcileTrailingBlankRow(rows, makeBlank);
    assert.equal(rows.length, 1);
    assert.equal(r0.appended?.id, "auto-1");
    assert.equal(isBatchRowBlank(rows[0]!), true);

    // Calling again while still blank -> no-op
    const r1 = reconcileTrailingBlankRow(rows, makeBlank);
    assert.equal(rows.length, 1);
    assert.equal(r1.appended, null);
    assert.deepEqual(r1.removedIds, []);

    // Typing into the blank row -> automatically appends a 2nd blank row
    rows[0]!.title = "הילדה הכי יפה בגן";
    const r2 = reconcileTrailingBlankRow(rows, makeBlank);
    assert.equal(rows.length, 2);
    assert.equal(r2.appended?.id, "auto-2");
    assert.deepEqual(r2.removedIds, []);

    // Clearing the typed row -> collapses the redundant trailing blank row back to 1
    rows[0]!.title = "";
    const r3 = reconcileTrailingBlankRow(rows, makeBlank);
    assert.equal(rows.length, 1);
    assert.equal(r3.appended, null);
    assert.deepEqual(r3.removedIds, ["auto-2"]);

    // Attaching a karaoke file to the last row also appends a new trailing blank row
    rows[0]!.karaoke_file = new File(["wav"], "demo.wav", { type: "audio/wav" });
    const r4 = reconcileTrailingBlankRow(rows, makeBlank);
    assert.equal(rows.length, 2);
    assert.equal(r4.appended?.id, "auto-3");
  });

  it("positions dashboard tooltips above by default, aligns inline-start for RTL/LTR, flips below near top, and clamps to viewport", () => {
    // RTL: right-aligned to trigger.right, positioned above trigger
    const rtlAbove = computeDashTooltipPosition({
      trigger: { left: 260, right: 870, top: 400, bottom: 420 },
      tooltipWidth: 420,
      tooltipHeight: 80,
      viewportWidth: 1400,
      viewportHeight: 900,
      rtl: true,
    });
    assert.deepEqual(rtlAbove, { left: 450, top: 312, below: false });

    // LTR: left-aligned to trigger.left, positioned above trigger
    const ltrAbove = computeDashTooltipPosition({
      trigger: { left: 260, right: 870, top: 400, bottom: 420 },
      tooltipWidth: 420,
      tooltipHeight: 80,
      viewportWidth: 1400,
      viewportHeight: 900,
      rtl: false,
    });
    assert.deepEqual(ltrAbove, { left: 260, top: 312, below: false });

    // Near top of viewport: flips below trigger
    const flippedBelow = computeDashTooltipPosition({
      trigger: { left: 300, right: 700, top: 40, bottom: 60 },
      tooltipWidth: 400,
      tooltipHeight: 80,
      viewportWidth: 1400,
      viewportHeight: 900,
      rtl: true,
    });
    assert.deepEqual(flippedBelow, { left: 300, top: 68, below: true });

    // Near left edge in RTL: clamps left to viewport margin
    const clampedLeft = computeDashTooltipPosition({
      trigger: { left: 10, right: 180, top: 300, bottom: 320 },
      tooltipWidth: 420,
      tooltipHeight: 60,
      viewportWidth: 1000,
      viewportHeight: 800,
      rtl: true,
    });
    assert.deepEqual(clampedLeft, { left: 12, top: 232, below: false });

    // Near right edge in LTR: clamps left so tooltip stays inside viewport
    const clampedRight = computeDashTooltipPosition({
      trigger: { left: 820, right: 980, top: 300, bottom: 320 },
      tooltipWidth: 420,
      tooltipHeight: 60,
      viewportWidth: 1000,
      viewportHeight: 800,
      rtl: false,
    });
    assert.deepEqual(clampedRight, { left: 568, top: 232, below: false });
  });
});
