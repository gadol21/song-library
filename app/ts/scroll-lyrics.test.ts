import assert from "node:assert/strict";
import { describe, it } from "node:test";
import { buildScrollPlan, scrollLaneStyle, scrollPositionAt, songLyricsDisplay } from "./scroll-lyrics.ts";
import type { Verse } from "./types.ts";

function timedVerse(id: number, start: number, lines: Array<{ text: string; words: Array<[string, number, number]> }>): Verse {
  const end = lines[lines.length - 1]!.words[lines[lines.length - 1]!.words.length - 1]![2];
  return {
    id,
    text: lines.map((l) => l.text).join("\n"),
    start_time: start,
    end_time: end,
    lines: lines.map((l) => ({
      text: l.text,
      start_time: l.words[0]![1],
      end_time: l.words[l.words.length - 1]![2],
      words: l.words.map(([text, start_time, end_time]) => ({ text, start_time, end_time })),
    })),
  };
}

describe("scroll-lyrics", () => {
  it("normalizes songLyricsDisplay to scroll by default (including legacy songs)", () => {
    assert.equal(songLyricsDisplay(undefined), "scroll");
    assert.equal(songLyricsDisplay(null), "scroll");
    assert.equal(songLyricsDisplay("other"), "scroll");
    assert.equal(songLyricsDisplay("scroll"), "scroll");
    assert.equal(songLyricsDisplay("verse"), "verse");
  });

  it("returns null when no verse has usable line timing", () => {
    const v: Verse = { id: 1, text: "שורה א\nשורה ב", start_time: 1, end_time: 5 };
    assert.equal(buildScrollPlan([v]), null);
  });

  it("flattens timed lines and guarantees non-overlapping steps that land before next line starts", () => {
    const v1 = timedVerse(1, 4.0, [
      {
        text: "ארצנו הקטנטונת",
        words: [
          ["ארצנו", 4.0, 4.6],
          ["הקטנטונת", 4.7, 5.2],
        ],
      },
      {
        text: "שורה מהירה",
        words: [
          ["שורה", 5.25, 5.6],
          ["מהירה", 5.65, 6.0],
        ],
      },
      {
        text: "שורה שלישית",
        words: [
          ["שורה", 6.6, 7.1],
          ["שלישית", 7.15, 7.8],
        ],
      },
    ]);
    const plan = buildScrollPlan([v1]);
    assert.ok(plan);
    assert.equal(plan.lines.length, 3);
    assert.equal(plan.steps.length, 2);
    assert.ok(Math.abs(plan.windowAppears - 1.0) < 1e-6);

    for (let i = 0; i < plan.steps.length; i++) {
      const s = plan.steps[i]!;
      const nextStart = plan.lines[i + 1]!.start;
      assert.ok(s.slideStart + s.slideDur <= nextStart + 1e-6, `step ${i} must finish before next line starts`);
      if (i > 0) {
        const prev = plan.steps[i - 1]!;
        assert.ok(s.slideStart >= prev.slideStart + prev.slideDur - 1e-6, `steps ${i - 1} and ${i} must not overlap`);
      }
    }
  });

  it("glides smoothly between contiguous intra-verse lines where last word ends at next line start", () => {
    const v = timedVerse(1, 4.0, [
      {
        text: "שורה ראשונה",
        words: [
          ["שורה", 4.0, 4.6],
          ["ראשונה", 4.6, 5.8],
        ],
      },
      {
        text: "שורה שנייה",
        words: [
          ["שורה", 5.8, 6.2],
          ["שנייה", 6.2, 6.8],
        ],
      },
      {
        text: "שורה שלישית",
        words: [
          ["שורה", 6.8, 7.2],
          ["שלישית", 7.2, 8.0],
        ],
      },
    ]);
    const plan = buildScrollPlan([v])!;
    assert.ok(Math.abs(plan.steps[0]!.slideDur - 0.36) < 1e-6);
    assert.ok(plan.steps[0]!.slideStart + plan.steps[0]!.slideDur < 5.8);
    assert.ok(plan.lines[0]!.words[1]!.end_time <= plan.steps[0]!.slideStart + 1e-6);
    assert.ok(plan.steps[1]!.slideDur >= 0.25);
    assert.ok(plan.steps[1]!.slideStart + plan.steps[1]!.slideDur < 6.8);
    assert.ok(plan.lines[1]!.words[1]!.end_time <= plan.steps[1]!.slideStart + 1e-6);
  });

  it("interpolates position smoothly during a step and stays stationary while singing", () => {
    const v = timedVerse(1, 2.0, [
      { text: "One", words: [["One", 2.0, 3.0]] },
      { text: "Two", words: [["Two", 4.0, 5.0]] },
    ]);
    const plan = buildScrollPlan([v])!;
    assert.deepEqual(scrollPositionAt(plan, 2.5), { position: 0, activeStep: 0, inTransition: false });
    const mid = plan.steps[0]!.slideStart + plan.steps[0]!.slideDur * 0.5;
    const midPos = scrollPositionAt(plan, mid);
    assert.equal(midPos.inTransition, true);
    assert.ok(Math.abs(midPos.position - 0.5) < 1e-6);
    assert.deepEqual(scrollPositionAt(plan, 4.0), { position: 1, activeStep: 1, inTransition: false });
  });

  it("computes lane visibility and emphasis across lanes -1..+2", () => {
    assert.equal(scrollLaneStyle(-2).opacity, 0);
    assert.equal(scrollLaneStyle(3).opacity, 0);
    assert.ok(scrollLaneStyle(0).opacity === 1.0);
    assert.ok(scrollLaneStyle(1).opacity > 0.7 && scrollLaneStyle(1).opacity < 1.0);
    assert.ok(scrollLaneStyle(-1).opacity > 0.2 && scrollLaneStyle(-1).opacity < 0.5);
  });
});
