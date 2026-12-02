import assert from "node:assert/strict";
import { test } from "node:test";
import { MIN_KEPT_SECONDS, NO_CUT, cutProblem, effectiveCut, keptSeconds, keptShares } from "./audio-cut.ts";

test("edges that are the song's own edges are not a cut", () => {
  assert.equal(effectiveCut(NO_CUT, 200), null);
  assert.equal(effectiveCut({ from: 0.02, to: 199.99 }, 200), null);
  assert.deepEqual(effectiveCut({ from: 12, to: null }, 200), { from: 12, to: null });
  assert.deepEqual(effectiveCut({ from: 0, to: 150 }, 200), { from: 0, to: 150 });
  assert.deepEqual(effectiveCut({ from: 12, to: 150 }, 200), { from: 12, to: 150 });
  assert.equal(effectiveCut({ from: 12, to: 150 }, NaN), null);
  assert.equal(effectiveCut({ from: 12, to: 150 }, 0), null);
});

test("the kept length is the end minus the start", () => {
  assert.equal(keptSeconds({ from: 10, to: 100 }, 200), 90);
  assert.equal(keptSeconds({ from: 10, to: null }, 200), 190);
  assert.equal(keptSeconds(NO_CUT, 200), 200);
});

test("a cut that leaves too little is refused", () => {
  assert.equal(cutProblem({ from: 10, to: 150 }, 200), null);
  assert.match(cutProblem({ from: 100, to: 100 + MIN_KEPT_SECONDS - 1 }, 200)!, /לפחות/);
  assert.match(cutProblem({ from: 198, to: null }, 200)!, /לפחות/);
  assert.match(cutProblem({ from: 0, to: 100 }, 0)!, /נטען/);
});

test("the kept part as shares of the song", () => {
  assert.deepEqual(keptShares({ from: 50, to: 150 }, 200), { start: 0.25, end: 0.75 });
  assert.deepEqual(keptShares({ from: 0, to: null }, 200), { start: 0, end: 1 });
  assert.deepEqual(keptShares({ from: 0, to: null }, 0), { start: 0, end: 1 });
});
