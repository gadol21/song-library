import { test } from "node:test";
import assert from "node:assert/strict";
import { csvProgress, csvStepText } from "./csv-progress.ts";

test("the step is what follows the last separator of the stage", () => {
  assert.equal(csvStepText("3 מתוך 10: Song · מוריד"), "מוריד");
  assert.equal(csvStepText("3 מתוך 10: A · B · מחפש"), "מחפש");
  assert.equal(csvStepText("3 מתוך 10: Song"), "");
  assert.equal(csvStepText(undefined), "");
});

test("progress before the job has said how many songs there are", () => {
  assert.deepEqual(csvProgress({}, 5), { position: "מתחיל...", bar: "0", eta: "" });
  assert.deepEqual(csvProgress({ total: 0, index: 0 }, 5), { position: "מתחיל...", bar: "0", eta: "" });
});

test("the bar counts the songs finished before the current one", () => {
  assert.equal(csvProgress({ total: 10, index: 1 }, 5).bar, "0%");
  assert.equal(csvProgress({ total: 10, index: 6 }, 5).bar, "50%");
  assert.equal(csvProgress({ total: 3, index: 3 }, 5).bar, "67%");
  assert.equal(csvProgress({ total: 10, index: 6 }, 5).position, "שיר 6 מתוך 10");
});

test("an estimate only once a few songs are done", () => {
  assert.equal(csvProgress({ total: 10, index: 3 }, 60).eta, "");
  // 3 songs done in 60 s: 7 left take 140 s
  assert.equal(csvProgress({ total: 10, index: 4 }, 60).eta, "נשארו בערך 2:20");
});
