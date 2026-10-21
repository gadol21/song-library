import { test } from "node:test";
import assert from "node:assert/strict";
import {
  backgroundIsStale,
  colorLuminance,
  effectiveBrightness,
  effectiveColor,
  noColors,
  songHighlightColor,
  spotlightStageColor,
  validBrightness,
  validHex,
} from "./colors.ts";

test("validHex accepts #rrggbb only", () => {
  assert.equal(validHex("#AbCdEf"), "#AbCdEf");
  assert.equal(validHex("#abc"), null);
  assert.equal(validHex("abcdef"), null);
  assert.equal(validHex("#12345g"), null);
  assert.equal(validHex(null), null);
  assert.equal(validHex(undefined), null);
});

test("luminance", () => {
  assert.equal(colorLuminance("#000000"), 0);
  assert.equal(colorLuminance("#ffffff"), 1);
  assert.ok(colorLuminance("#ffff00") > 0.9);
  assert.ok(colorLuminance("#0000ff") < 0.1);
});

test("the stage is darker below 100% and lighter above", () => {
  assert.equal(spotlightStageColor("#102030", 100), "rgb(16, 32, 48)");
  assert.equal(spotlightStageColor("#102030", 0), "rgb(0, 0, 0)");
  assert.equal(spotlightStageColor("#102030", 200), "rgb(255, 255, 255)");
  assert.equal(spotlightStageColor("#ffffff", 45), "rgb(115, 115, 115)");
  assert.equal(spotlightStageColor("#000000", 150), "rgb(128, 128, 128)");
});

test("the highlight color follows the text color unless the song has its own", () => {
  assert.equal(songHighlightColor(null, "#ffffff"), "#FFD84D");
  assert.equal(songHighlightColor(null, "#111111"), "#D81B60");
  assert.equal(songHighlightColor({ highlight_color: "#00ff00" }, "#ffffff"), "#00ff00");
  assert.equal(songHighlightColor({ highlight_color: "green" }, "#ffffff"), "#FFD84D");
});

test("brightness must be 0-200", () => {
  assert.equal(validBrightness(0), 0);
  assert.equal(validBrightness(200), 200);
  assert.equal(validBrightness(201), null);
  assert.equal(validBrightness(-1), null);
  assert.equal(validBrightness(NaN), null);
  assert.equal(validBrightness(undefined), null);
});

test("a song without colors of its own shows the defaults, and glow and light follow the title color", () => {
  const colors = noColors();
  assert.equal(effectiveColor(colors, "bg_color"), "#0b1120");
  assert.equal(effectiveColor(colors, "glow_color"), "#38bdf8");
  colors.title_color = "#ff0000";
  assert.equal(effectiveColor(colors, "glow_color"), "#ff0000");
  assert.equal(effectiveColor(colors, "light_color"), "#ff0000");
  colors.light_color = "#00ff00";
  assert.equal(effectiveColor(colors, "light_color"), "#00ff00");
});

test("the stage is dim for light text and bright for dark text unless set", () => {
  const colors = noColors();
  assert.equal(effectiveBrightness(colors, null), 45);
  assert.equal(effectiveBrightness(colors, 80), 80);
  assert.equal(effectiveBrightness(colors, 0), 0);
  colors.text_color = "#111111";
  assert.equal(effectiveBrightness(colors, null), 150);
});

test("a picture is stale when it was made for another text color", () => {
  assert.ok(!backgroundIsStale(null, "#ffffff"));
  assert.ok(!backgroundIsStale("#FFFFFF", "#ffffff"));
  assert.ok(backgroundIsStale("#ffffff", "#eeeeee"));
});
