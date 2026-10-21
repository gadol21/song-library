import { test } from "node:test";
import assert from "node:assert/strict";
import { formatBpm, formatClock, formatIsoDateHe, formatTime, formatVideoLength, isHebrew, round2, textDirection } from "./format.ts";

test("formatTime", () => {
  assert.equal(formatTime(0), "00:00.0");
  assert.equal(formatTime(75.25), "01:15.3");
  assert.equal(formatTime(9.96), "00:10.0"); // the seconds are rounded to a tenth
  assert.equal(formatTime(-1), "00:00.0");
  assert.equal(formatTime(NaN), "00:00.0");
  assert.equal(formatTime(3600), "60:00.0");
});

test("formatClock", () => {
  assert.equal(formatClock(0), "0:00");
  assert.equal(formatClock(75), "1:15");
  assert.equal(formatClock(3725), "1:02:05");
  assert.equal(formatClock(-5), "0:00");
  assert.equal(formatClock(59.6), "1:00");
});

test("formatVideoLength", () => {
  assert.equal(formatVideoLength(185), "3:05");
  assert.equal(formatVideoLength(5), "0:05");
});

test("formatIsoDateHe", () => {
  assert.equal(formatIsoDateHe("2026-03-04"), "4.3.2026");
  assert.equal(formatIsoDateHe("2026-12-31"), "31.12.2026");
});

test("formatBpm shows whole tempos without a decimal", () => {
  assert.equal(formatBpm(120), "120");
  assert.equal(formatBpm(98.5), "98.5");
  assert.equal(formatBpm(98.54), "98.5");
});

test("Hebrew text", () => {
  assert.ok(isHebrew("שלום"));
  assert.ok(isHebrew("mixed שלום"));
  assert.ok(!isHebrew("hello"));
  assert.equal(textDirection("שלום"), "rtl");
  assert.equal(textDirection("hello"), "ltr");
});

test("round2", () => {
  assert.equal(round2(1.005), 1);
  assert.equal(round2(2.345), 2.35);
  assert.equal(round2(-0.004), -0);
});
