import { describe, it } from "node:test";
import assert from "node:assert/strict";
import {
  agentStepStatusClass,
  aiReviewBadgeMeta,
  canStartAiPrepare,
  countReviewStatuses,
  findDuplicateSong,
  formatPrepCost,
  formatRunningBackgroundPill,
  matchesReviewFilter,
} from "./ai-prepare.ts";
import type { Song } from "./types.ts";

function makeSong(overrides: Partial<Song>): Song {
  return {
    id: "s1",
    title: "שיר לדוגמה",
    artist: "אמן",
    verses: [],
    ...overrides,
  };
}

describe("ai-prepare pure helpers", () => {
  it("builds review badge metadata and counts", () => {
    const s1 = makeSong({ id: "1", ai_review_status: "needs_review", ai_review_summary: "מוכן" });
    const s2 = makeSong({ id: "2", ai_review_status: "needs_attention", ai_review_summary: "בעיה" });
    const s3 = makeSong({ id: "3" });

    assert.equal(aiReviewBadgeMeta(s1)?.label, "ממתין לבדיקה");
    assert.equal(aiReviewBadgeMeta(s2)?.label, "דורש טיפול");
    assert.equal(aiReviewBadgeMeta(s3), null);

    assert.deepEqual(countReviewStatuses([s1, s2, s3]), {
      needsReview: 1,
      needsAttention: 1,
      totalUnapproved: 2,
    });
    assert.equal(matchesReviewFilter(s1, "needs_review"), true);
    assert.equal(matchesReviewFilter(s1, "needs_attention"), false);
    assert.equal(matchesReviewFilter(s2, "unapproved"), true);
    assert.equal(matchesReviewFilter(s3, "unapproved"), false);
  });

  it("detects duplicate title+artist case-insensitively and requires both fields", () => {
    const songs = [makeSong({ id: "hello", title: "Hello", artist: "Adele" })];
    assert.equal(findDuplicateSong(songs, "  hello ", "ADELE")?.id, "hello");
    assert.equal(findDuplicateSong(songs, "Hello", "Lionel Richie"), null);
    assert.equal(canStartAiPrepare("Hello", "Adele"), true);
    assert.equal(canStartAiPrepare("Hello", "   "), false);
  });

  it("formats preparation costs cleanly", () => {
    assert.equal(formatPrepCost(0), "");
    assert.equal(formatPrepCost(0.004), "<$0.01");
    assert.equal(formatPrepCost(0.094), "$0.09");
  });

  it("formats running background header pill for zero, one, and multiple concurrent jobs", () => {
    assert.equal(formatRunningBackgroundPill([]), "");
    assert.equal(formatRunningBackgroundPill([{ title: "אבניבי", stage: "מתזמן" }]), "מכין: אבניבי · מתזמן");
    assert.equal(
      formatRunningBackgroundPill([
        { title: "אבניבי", stage: "מתזמן" },
        { title: "אהבת נעוריי", stage: "מאזין" },
      ]),
      "מכין 2 שירים ברקע...",
    );
  });

  it("maps agent step statuses to CSS classes consistently", () => {
    assert.equal(agentStepStatusClass("ok"), "is-ok");
    assert.equal(agentStepStatusClass("error"), "is-error");
    assert.equal(agentStepStatusClass("rejected"), "is-warn");
    assert.equal(agentStepStatusClass("info"), "is-info");
    assert.equal(agentStepStatusClass("other"), "is-info");
  });
});
