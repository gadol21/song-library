import { test } from "node:test";
import assert from "node:assert/strict";
import {
  DEFAULT_TEXT_BG_COLOR,
  backgroundIsStale,
  colorLuminance,
  defaultSongColors,
  effectiveBrightness,
  effectiveColor,
  noColors,
  randomDarkColor,
  resolveStageAppearance,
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

test("randomDarkColor always picks a valid, genuinely dark color across all hues", () => {
  for (let h = 0; h < 24; h++) {
    for (const s of [0, 0.5, 0.999]) {
      for (const l of [0, 0.5, 0.999]) {
        const values = [h / 24, s, l];
        let i = 0;
        const color = randomDarkColor(() => values[i++]!);
        assert.match(color, /^#[0-9a-f]{6}$/);
        const lum = colorLuminance(color);
        assert.ok(lum >= 0.03 && lum <= 0.23, `expected dark luminance for ${color}, got ${lum}`);
        const maxCh = Math.max(parseInt(color.slice(1, 3), 16), parseInt(color.slice(3, 5), 16), parseInt(color.slice(5, 7), 16));
        assert.ok(maxCh >= 38 && maxCh <= 125, `expected dark non-black channels for ${color}, max was ${maxCh}`);
      }
    }
  }
});

test("randomDarkColor varies across calls and defaultSongColors uses it for text_color", () => {
  const seen = new Set(Array.from({ length: 20 }, () => randomDarkColor()));
  assert.ok(seen.size > 5, `expected varied random colors, got only ${seen.size}`);

  const colors = defaultSongColors();
  assert.equal(colors.bg_color, null);
  assert.equal(colors.title_color, null);
  assert.equal(colors.glow_color, null);
  assert.equal(colors.light_color, null);
  assert.ok(colors.text_color && validHex(colors.text_color));
  assert.ok(colorLuminance(colors.text_color!) < 0.25);
  assert.equal(DEFAULT_TEXT_BG_COLOR, "#ffffff");
  assert.equal(colorLuminance(DEFAULT_TEXT_BG_COLOR), 1);
  assert.equal(effectiveBrightness(colors, null), 150);
  assert.equal(songHighlightColor(null, colors.text_color!), "#D81B60");
});

test("resolveStageAppearance resolves AI background URL, procedural theme colors, and dark text contrast", () => {
  const aiSong = resolveStageAppearance({
    id: "my song",
    theme: "ai",
    has_background: true,
    updated_at: 1700000123.9,
    text_color: "#1a2b3c",
    title_color: "#e11d48",
    text_bg_color: "#f8fafc",
  });
  assert.equal(aiSong.theme, "ai");
  assert.equal(aiSong.backgroundUrl, "/api/songs/my%20song/background?v=1700000123");
  assert.equal(aiSong.lightText, false);
  assert.equal(aiSong.highlight, "#D81B60");
  assert.equal(aiSong.textBg, "#f8fafc");
  assert.equal(aiSong.glow, "#e11d48");
  assert.equal(aiSong.light, "#e11d48");

  const aiNoImage = resolveStageAppearance({ id: "s1", theme: "ai", has_background: false });
  assert.equal(aiNoImage.theme, "ai");
  assert.equal(aiNoImage.backgroundUrl, null);

  const spotlight = resolveStageAppearance(
    {
      id: "s2",
      theme: "spotlight",
      bg_color: "#102030",
      light_color: "#ffcc00",
      stage_brightness: 100,
    },
    { bg_color: "#000000", text_color: "#ffffff", title_color: "#38bdf8" },
  );
  assert.equal(spotlight.theme, "spotlight");
  assert.equal(spotlight.light, "#ffcc00");
  assert.equal(spotlight.stage, "rgb(16, 32, 48)");
  assert.equal(spotlight.lightText, true);
  assert.equal(spotlight.highlight, "#FFD84D");
  assert.equal(spotlight.backgroundUrl, null);
});
