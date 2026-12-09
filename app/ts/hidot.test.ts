import { test } from "node:test";
import assert from "node:assert/strict";
import { defaultHidaDifficultyForPerf, effectiveAnswerImage, hidaLabelAndBody, hidaSummaryText, resolveHida } from "./hidot.ts";
import type { Hida, Song } from "./types.ts";

const easy: Hida = { id: "e1", difficulty: "easy", question: "חידה: מי שר?", answer: "תשובה: אריק" };
const easy2: Hida = { id: "e2", difficulty: "easy", question: "באיזו שנה?", answer: "1975" };
const hard: Hida = { id: "h1", difficulty: "hard", question: "מה המקור של הלחן?", answer: "גרמניה" };

test("defaultHidaDifficultyForPerf matches hard when performance is hard, otherwise easy", () => {
  assert.equal(defaultHidaDifficultyForPerf("hard"), "hard");
  assert.equal(defaultHidaDifficultyForPerf("easy"), "easy");
  assert.equal(defaultHidaDifficultyForPerf("none"), "easy");
  assert.equal(defaultHidaDifficultyForPerf(undefined), "easy");
});

test("resolveHida picks matching difficulty with symmetric fallback", () => {
  const onlyHard: Pick<Song, "hidot"> = { hidot: [hard] };
  assert.equal(resolveHida(onlyHard, "easy")?.id, "h1");
  assert.equal(resolveHida(onlyHard, "hard")?.id, "h1");
  assert.equal(resolveHida(onlyHard, "none"), null);

  const onlyEasy: Pick<Song, "hidot"> = { hidot: [easy] };
  assert.equal(resolveHida(onlyEasy, "hard")?.id, "e1");
  assert.equal(resolveHida(onlyEasy, "easy")?.id, "e1");

  const mixed: Pick<Song, "hidot"> = { hidot: [easy, easy2, hard] };
  assert.equal(resolveHida(mixed, "easy")?.id, "e1");
  assert.equal(resolveHida(mixed, "hard")?.id, "h1");
});

test("resolveHida respects per-song none and specific overrides", () => {
  const mixed: Pick<Song, "hidot"> = { hidot: [easy, easy2, hard] };
  assert.equal(resolveHida(mixed, "easy", "none"), null);
  assert.equal(resolveHida(mixed, "easy", "specific", "e2")?.id, "e2");
  assert.equal(resolveHida(mixed, "none", "specific", "h1")?.id, "h1");
  assert.equal(resolveHida(mixed, "easy", "specific", "deleted"), null);
});

test("effectiveAnswerImage reuses question image by default and respects none/custom", () => {
  assert.equal(effectiveAnswerImage({ question_image: "q.png" }), "q.png");
  assert.equal(effectiveAnswerImage({ question_image: "q.png", answer_image: "a.png", answer_image_mode: "custom" }), "a.png");
  assert.equal(effectiveAnswerImage({ question_image: "q.png", answer_image_mode: "none" }), null);
  assert.equal(effectiveAnswerImage({}), null);
});

test("hidaLabelAndBody strips duplicate prefixes cleanly", () => {
  assert.deepEqual(hidaLabelAndBody("החידה: שאלה", false), { label: "חידה:", body: "שאלה" });
  assert.deepEqual(hidaLabelAndBody("שאלה", false), { label: "חידה:", body: "שאלה" });
  assert.deepEqual(hidaLabelAndBody("תשובה: ככה", true), { label: "תשובה:", body: "ככה" });
});

test("hidaSummaryText formats difficulty and trims long questions", () => {
  assert.equal(hidaSummaryText(easy), "[קל] מי שר?");
  assert.equal(hidaSummaryText(hard), "[קשה] מה המקור של הלחן?");
});
