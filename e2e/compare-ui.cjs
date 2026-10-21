// Drives the UI through a fixed script against a running server and writes what the page did: the DOM after every step,
// the toasts, the dialogs, and every request to the API. Run it against two builds (two servers, each with a fresh
// SINGALONG_HOME) and `diff -r` the two output folders to see whether the page behaves the same.
//
//   node e2e/compare-ui.cjs http://127.0.0.1:8801 /tmp/out-old
//
// Compare builds of the same kind (both debug, or both optimized): the tempo of a song that was just saved is detected in
// the background, and an optimized server finishes before the next step's snapshot while a debug one has not.
// Needs Playwright (npm i -g playwright, or NODE_PATH pointing at it) and a Chromium (PLAYWRIGHT_BROWSERS_PATH).
// Everything the page asks of the AI, YouTube and the exporters is answered with canned data here, so no key or
// credit is used and the server only has to serve the page and store songs.
const fs = require("fs");
const path = require("path");
const { chromium } = require("playwright");

const [base, outDir] = process.argv.slice(2);
if (!base || !outDir) {
  console.error("usage: node e2e/compare-ui.cjs <server url> <output folder>");
  process.exit(2);
}
fs.rmSync(outDir, { recursive: true, force: true });
fs.mkdirSync(outDir, { recursive: true });

// ---------- canned data ----------
function wav(seconds = 1, rate = 8000) {
  const n = seconds * rate, data = Buffer.alloc(44 + n * 2);
  data.write("RIFF", 0); data.writeUInt32LE(36 + n * 2, 4); data.write("WAVEfmt ", 8);
  data.writeUInt32LE(16, 16); data.writeUInt16LE(1, 20); data.writeUInt16LE(1, 22); data.writeUInt32LE(rate, 24);
  data.writeUInt32LE(rate * 2, 28); data.writeUInt16LE(2, 32); data.writeUInt16LE(16, 34); data.write("data", 36);
  data.writeUInt32LE(n * 2, 40);
  for (let i = 0; i < n; i++) data.writeInt16LE(Math.round(Math.sin(i / 20) * 3000), 44 + i * 2);
  return data;
}
const WAV = wav(2);
const PNG_1PX = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";
const word = (text, s, e) => ({ text, start_time: s, end_time: e });
const WORDS_SONG = {
  id: "words-demo", title: "Words Demo", artist: "Tester", duration: 12, theme: "aurora",
  bg_color: "#102030", text_color: "#fefefe", title_color: "#33ccff", glow_color: "#ff00aa",
  verses: [
    { id: 1, start_time: 1, end_time: 5, text: "hello big world\nsecond line here", lines: [
      { text: "hello big world", start_time: 1, end_time: 3, words: [word("hello", 1, 1.6), word("big", 1.6, 2.2), word("world", 2.2, 3)] },
      { text: "second line here", start_time: 3, end_time: 5, words: [word("second", 3, 3.6), word("line", 3.6, 4.2), word("here", 4.2, 5)] }] },
    { id: 2, start_time: 6, end_time: 9, text: "שלום עולם\nשיר שני", lines: [
      { text: "שלום עולם", start_time: 6, end_time: 7.5, words: [word("שלום", 6, 6.8), word("עולם", 6.8, 7.5)] },
      { text: "שיר שני", start_time: 7.5, end_time: 9, words: [word("שיר", 7.5, 8.2), word("שני", 8.2, 9)] }] },
    { id: 3, start_time: 9.5, end_time: 11.5, text: "plain verse\nwithout words" }
  ]
};
const THROWAWAY = { id: "throwaway", title: "Throwaway", artist: "", duration: 8, verses: [{ id: 1, start_time: 1, end_time: 4, text: "bye" }] };
const VIDEO_SONG = { id: "vid-song", title: "Video Song", artist: "Clip", duration: 185, source: "video", has_video: true, has_audio: false,
  verses: [], updated_at: 1700000000, bpm: 98.5 };

const COST = { model: "gemini-test", input_tokens: 12345, output_tokens: 678, thinking_tokens: 90, input_tokens_by_modality: { text: 12000, audio: 345 },
  input_price_per_million: 0.5, output_price_per_million: 3, input_cost_usd: 0.0061, output_cost_usd: 0.002, total_cost_usd: 0.0081,
  search_query_count: 2, search_price_per_1000: 35, search_free_per_month: 5000, search_cost_usd: 0.07, price_valid_through: "2026-12-31" };
const VIDEO_HIT = (n) => ({ url: `https://www.youtube.com/watch?v=abc${n}`, title: `Result <${n}> & "quotes"`, channel: "Chan", duration: 200 + n, views: 12345 * n });

// ---------- recording ----------
const log = { requests: [], toasts: [], dialogs: [], errors: [] };
let stepNo = 0;
let page;
const dialogAnswers = [];

function normalize(text) {
  return text
    .replace(/----WebKitFormBoundary\w+/g, "BOUNDARY")
    .replace(/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/g, "UUID")
    .replace(/\?v=\d+/g, "?v=N")
    .replace(/_\d{10}\./g, "_TS.")
    .replace(/blob:http[^"')]*/g, "blob:URL")
    .replace(/"updated_at":[0-9.]+/g, '"updated_at":N')
    .replace(/>\s+</g, "><")
    .replace(/\s+/g, " ")
    .replace(/<(input|textarea|select|button)\b/g, "\n<$1")
    .replace(/(<\/(div|section|li|ul|tr|table|details|header|footer)>)/g, "$1\n");
}

async function snap(name) {
  await page.waitForTimeout(250);
  stepNo++;
  const html = await page.evaluate(() => {
    const clone = document.body.cloneNode(true);
    clone.querySelectorAll("script, svg[style*='display: none'], #toast-container").forEach((el) => el.remove());
    const values = [...document.querySelectorAll("input, textarea, select")].map((e) =>
      `${e.id || e.name || e.className}=${e.type === "file" ? [...(e.files || [])].map((f) => f.name) : e.type === "checkbox" || e.type === "radio" ? e.checked : e.value}`);
    const state = { theme: document.documentElement.dataset.theme, classes: document.documentElement.className, active: document.activeElement && (document.activeElement.id || document.activeElement.tagName) };
    return clone.innerHTML + "\n<!--VALUES\n" + values.join("\n") + "\n" + JSON.stringify(state) + "\n-->";
  });
  fs.writeFileSync(path.join(outDir, `${String(stepNo).padStart(2, "0")}-${name}.html`), normalize(html));
  const record = { step: name, requests: log.requests.map(normalize).sort(), toasts: log.toasts.map(normalize), dialogs: log.dialogs.map(normalize), errors: log.errors };
  fs.appendFileSync(path.join(outDir, "events.jsonl"), JSON.stringify(record) + "\n");
  log.requests = []; log.toasts = []; log.dialogs = []; log.errors = [];
}

const click = (selector, opts) => page.locator(selector).first().click(opts);

// ---------- the run ----------
(async () => {
  // seed the server (the page reads songs on load)
  for (const song of [WORDS_SONG, THROWAWAY]) {
    const form = new FormData();
    form.append("song_json", JSON.stringify(song));
    const res = await fetch(`${base}/api/songs`, { method: "POST", body: form });
    if (!res.ok) throw new Error("seed failed " + (await res.text()));
  }

  const browser = await chromium.launch({ args: ["--autoplay-policy=no-user-gesture-required"] });
  const context = await browser.newContext({ viewport: { width: 1400, height: 900 }, locale: "he-IL", timezoneId: "UTC" });
  await context.addInitScript(() => {
    // toasts are recorded as they appear (they fade out on a timer)
    window.__toasts = [];
    document.addEventListener("DOMContentLoaded", () => {
      new MutationObserver((records) => {
        for (const r of records) for (const n of r.addedNodes) if (n.nodeType === 1 && n.classList.contains("toast")) {
          window.__toasts.push(`${n.className}: ${n.textContent}`);
          if (n.querySelector(".progress-bar")) window.__toasts.push("(progress toast)");
        }
      }).observe(document.getElementById("toast-container"), { childList: true });
    });
    Math.random = () => 0.5;
    // Playback is faked so the clock does not make two runs differ: play() only flips `paused` and fires the events
    const fake = (el, paused) => { Object.defineProperty(el, "paused", { value: paused, configurable: true }); el.dispatchEvent(new Event(paused ? "pause" : "play")); };
    HTMLMediaElement.prototype.play = function () { fake(this, false); return Promise.resolve(); };
    HTMLMediaElement.prototype.pause = function () { if (!this.paused) fake(this, true); };
  });
  page = await context.newPage();
  page.on("pageerror", (e) => log.errors.push("pageerror: " + e.message));
  page.on("console", (m) => { if (m.type() === "error" && !/Failed to load resource/.test(m.text())) log.errors.push("console.error: " + m.text()); });
  page.on("dialog", async (d) => {
    log.dialogs.push(`${d.type()}: ${d.message()}`);
    const answer = dialogAnswers.shift();
    if (answer === "dismiss") await d.dismiss();
    else await d.accept(typeof answer === "string" ? answer : d.defaultValue());
  });
  page.on("request", (r) => {
    const url = new URL(r.url());
    if (url.origin !== base && !/er-api/.test(url.host)) return;
    if (/^\/(static|favicon)/.test(url.pathname) || url.pathname === "/") return;
    if (/\/background$/.test(url.pathname)) return;  // a CSS background image: when it loads depends on painting, not on the page's logic
    if (/\/background$/.test(url.pathname)) return;  // a CSS background image: when it loads depends on painting, not on the page's logic
    let body = r.postData() || "";
    if (/multipart/.test(r.headers()["content-type"] || "")) body = body.replace(/filename="[^"]*"\r\nContent-Type: [^\r]*\r\n\r\n[\s\S]*?(?=\r\n--)/g, (m) => m.slice(0, m.indexOf("\r\n\r\n")) + `\r\n\r\n<${m.length} bytes>`);
    log.requests.push(`${r.method()} ${url.pathname}${url.search} ${body}`.trim());
  });
  setInterval(async () => { try { log.toasts.push(...(await page.evaluate(() => window.__toasts.splice(0)))); } catch (e) { /* page closed */ } }, 50);

  // ---------- canned answers ----------
  const json = (route, data, status = 200) => route.fulfill({ status, contentType: "application/json", body: JSON.stringify(data) });
  await page.route(/open\.er-api\.com/, (r) => json(r, { rates: { ILS: 3.5 } }));
  await page.route(/fonts\.(googleapis|gstatic)\.com/, (r) => r.abort());
  await page.route("**/api/downloads/**", (r) => r.fulfill({ status: 204 }));
  await page.route("**/api/export/pptx", (r) => json(r, { download_url: "/api/downloads/exports/test.pptx", song_count: 2 }));
  await page.route("**/api/export/video", (r) => json(r, { download_url: "/api/downloads/exports/test.mp4", song_count: 2 }));
  await page.route("**/api/export/video/progress/**", (r) => json(r, { progress: 0.5 }));
  await page.route("**/api/ai/find-lyrics", (r) => json(r, { lyrics: "First line\nsecond line\n\nThird line\nfourth line\n\nChorus line\nlast line", source_url: "https://www.example.com/lyrics", cost: COST }));
  await page.route("**/api/ai/find-karaoke", (r) => json(r, { video: VIDEO_HIT(1), alternatives: [VIDEO_HIT(2), VIDEO_HIT(3)], reason: "Because <b>reasons</b>", candidate_count: 17 }));
  await page.route("**/api/ai/find-singer", (r) => json(r, { video: VIDEO_HIT(4), alternatives: [], reason: "", candidate_count: 3 }));
  await page.route("**/api/ai/generate-background", (r) => json(r, { png_base64: PNG_1PX, cost: COST }));
  await page.route("**/api/audio/from-url", (r) => r.fulfill({ status: 200, contentType: "audio/mpeg", headers: { "X-Audio-Title": encodeURIComponent("Fetched Title"), "X-Audio-Artist": encodeURIComponent("Fetched Artist") }, body: WAV }));
  let timeWordsCall = 0;
  await page.route("**/api/ai/time-words", async (r) => {
    timeWordsCall++;
    const form = r.request().postData() || "";
    const windowed = /name="window_start"/.test(form);
    const verses = JSON.parse(/name="verses"\r\n\r\n(.*?)\r\n--/s.exec(form)?.[1] || "[]");
    const timings = verses.map((t, i) => ({ start_time: windowed ? 2 : 1 + i * 3, end_time: windowed ? 4 : 3.5 + i * 3 }));
    const lines = verses.map((t, i) => t.split("\n").map((line, li) => {
      const ws = line.split(/\s+/).filter(Boolean);
      const start = (windowed ? 2 : 1 + i * 3) + li;
      return { text: line, start_time: start, end_time: start + 1, words: ws.map((w, wi) => word(w, start + wi * 0.3, start + wi * 0.3 + 0.3)) };
    }));
    json(r, { timings, lines, warnings: ["אזהרה לדוגמה <b>x</b>"], verses, inserted: [], transcript: { text: "t", words: [] }, offset_seconds: 0.4,
      usage: { audio_seconds: 93, price_per_hour: 0.22, cost_usd: 0.0057 } });
  });
  let jobPolls = {};
  await page.route("**/api/audio/remove-vocals", (r) => json(r, { job_id: "vocals1" }));
  await page.route("**/api/songs/import-video", (r) => json(r, { job_id: "imp1" }));
  await page.route("**/api/songs/import-csv/active", (r) => json(r, { job_id: null }));
  await page.route("**/api/songs/import-csv", (r) => json(r, { job_id: "csv1", count: 3 }));
  await page.route("**/api/jobs/*/result", (r) => {
    const id = /jobs\/(\w+)\/result/.exec(r.request().url())[1];
    if (id === "vocals1") return r.fulfill({ status: 200, contentType: "audio/mpeg", body: WAV });
    if (id === "imp1") return json(r, { id: "imported-vid", title: "Imported <Video>" });
    return json(r, { imported: [{ title: "A", artist: "X" }], skipped: [{ title: "B", artist: "" }], failed: [{ title: "C<", artist: "Y", line: 4, reason: "לא נמצא" }], not_processed: 2, cancelled: false, stopped: "" });
  });
  await page.route("**/api/jobs/*/cancel", (r) => json(r, { ok: true }));
  await page.route(/\/api\/jobs\/[^/]+$/, (r) => {
    const id = /jobs\/(\w+)$/.exec(r.request().url())[1];
    const n = jobPolls[id] = (jobPolls[id] || 0) + 1;
    if (id === "csv1") {
      return json(r, n < 2
        ? { state: "running", stage: "1 מתוך 3: Song · מחפש", elapsed_seconds: 5, progress: null, cancelling: false,
            detail: { total: 3, index: 1, current: "Song – Artist", imported: 0, skipped: 0, failed: 1, recent_failures: [{ title: "T<", artist: "A", reason: "bad <r>" }] } }
        : { state: "done", stage: "done", elapsed_seconds: 9, progress: 1, detail: { total: 3, index: 3, imported: 1, skipped: 1, failed: 1 } });
    }
    return json(r, n < 2 ? { state: "running", stage: "מעבד", elapsed_seconds: 3, progress: id === "vocals1" ? 0.4 : null }
      : { state: "done", stage: "done", elapsed_seconds: 4, progress: 1 });
  });
  let videoSongMock = false;
  await page.route(/\/api\/songs(\?.*)?$/, async (r) => {
    if (r.request().method() !== "GET" || !videoSongMock) return r.continue();
    const res = await r.fetch();
    json(r, [...(await res.json()), VIDEO_SONG]);
  });
  await page.route("**/api/songs/vid-song/video-audio", (r) => r.fulfill({ status: 200, contentType: "audio/mpeg", body: WAV }));

  const wavFile = (name) => ({ name, mimeType: "audio/wav", buffer: WAV });

  // ---------- library ----------
  await page.goto(base + "/");
  await page.waitForSelector("#songs-container .card");
  await snap("library-loaded");

  await click("#btn-theme"); await snap("theme-menu-open");
  await click('[data-theme-option="dark"]'); await snap("theme-dark");
  await click("#btn-theme"); await click('[data-theme-option="original"]'); await snap("theme-original");

  await page.fill("#library-search", "stand"); await snap("library-search");
  await page.fill("#library-search", ""); await snap("library-search-cleared");

  dialogAnswers.push("100,5"); await click(".card .bpm-badge"); await snap("bpm-edit-valid");
  dialogAnswers.push("abc"); await click(".card .bpm-badge"); await snap("bpm-edit-invalid");
  dialogAnswers.push(""); await click(".card .bpm-badge"); await snap("bpm-edit-clear");

  await click(".card .btn-preview"); await snap("preview-open");
  await click("#modal-fullscreen-btn"); await snap("preview-fullscreen");
  await page.evaluate(() => { const a = document.getElementById("modal-audio"); a.currentTime = 0.1; a.dispatchEvent(new Event("timeupdate")); });
  await click("#modal-fullscreen-btn"); await snap("preview-fullscreen-off");
  await click("#modal-close-btn"); await snap("preview-closed");

  await page.locator(".card", { hasText: "Words Demo" }).locator(".btn-preview").click(); await snap("preview-words-song");
  await page.evaluate(() => { const a = document.getElementById("modal-audio"); Object.defineProperty(a, "currentTime", { value: 2, configurable: true }); a.dispatchEvent(new Event("timeupdate")); });
  await snap("preview-words-song-t2");
  await click("#modal-export-pptx"); await snap("pptx-dialog-from-preview");
  await page.keyboard.press("Escape"); await snap("pptx-dialog-escaped");
  await click("#modal-close-btn");

  await page.locator(".card", { hasText: "Stand By Me" }).locator(".btn-pptx").click(); await snap("pptx-options");
  await page.uncheck("#pptx-word-anim"); await click("#pptx-options-confirm"); await snap("pptx-export");
  await page.locator(".card", { hasText: "Stand By Me" }).locator(".btn-video").click(); await snap("video-options");
  await page.fill("#video-fps", "0"); await click("#video-options-confirm"); await snap("video-options-invalid");
  await page.fill("#video-fps", "15"); await click("#video-options-confirm"); await snap("video-export");

  dialogAnswers.push(true); await page.locator(".card", { hasText: "Throwaway" }).locator(".btn-delete").click(); await snap("song-deleted");

  // ---------- studio ----------
  await click("#btn-add-new-song"); await snap("studio-new");
  await page.fill("#song-title", "Test Song"); await page.fill("#song-artist", "Test Artist"); await snap("studio-title-artist");
  await page.fill("#song-raw-lyrics", "line one\nline two\n\nline three\nline four\n\nline five"); await snap("studio-lyrics-typed");
  await click(".verse-item:nth-child(1) .btn-set-now"); await click(".verse-item:nth-child(1) .btn-nudge-plus");
  await click(".verse-item:nth-child(2) .btn-set-now"); for (let i = 0; i < 4; i++) await click(".verse-item:nth-child(2) .btn-nudge-plus");
  await snap("studio-verses-timed");
  await page.fill("#song-raw-lyrics", "line one\nline two\n\nline three changed\nline four\n\nbrand new verse\n\nline five"); await snap("studio-lyrics-edited");
  await page.fill("#song-raw-lyrics", "line one\nline two\n\nline five"); await snap("studio-lyrics-removed-verse");
  await page.fill("#song-raw-lyrics", "line one\nline two\n\nline three changed\nline four\n\nline five"); await snap("studio-lyrics-restored-verse");
  await click("#btn-tap-sync"); await snap("studio-tap-sync");
  await click(".verse-item:nth-child(1) .btn-seek"); await snap("studio-seek");
  await click("#btn-clear-timings"); await snap("studio-clear-timings");

  await click('label:has(input[value="two_versions"])'); await snap("audio-two-versions");
  await click('#source-karaoke .source-tab[data-pane="link"]'); await snap("audio-karaoke-link-tab");
  await page.fill("#karaoke-url", "https://youtu.be/x"); await click("#btn-karaoke-url"); await snap("audio-karaoke-downloaded");
  await page.setInputFiles("#singer-file", wavFile("singer.wav")); await snap("audio-singer-file");
  await page.setInputFiles("#karaoke-file", wavFile("karaoke.wav")); await snap("audio-karaoke-file");
  await click('label:has(input[value="singer_only"])'); await snap("audio-singer-only");
  await click("#btn-derive-karaoke"); await page.waitForSelector("#derive-progress", { state: "hidden" }); await snap("audio-derived");

  await page.fill("#song-raw-lyrics", "line one\nline two\n\nline three\nline four"); await page.waitForTimeout(300);
  await click("#btn-ai-timing"); await page.waitForSelector("#ai-modal-result:not([hidden])"); await snap("ai-timing-result");
  await click("#ai-modal-close"); await snap("ai-timing-closed");
  await click(".verse-item:nth-child(1) .btn-words"); await snap("words-open");
  await click(".verse-item:nth-child(1) .word-chip:nth-child(2)"); await snap("words-selected");
  for (const key of ["Comma", "Period", "Period", "ArrowRight", "ArrowLeft", "Enter"]) { await page.keyboard.press(key); await snap(`words-key-${key}`); }
  await click('[data-word-act="nudge"]'); await snap("words-toolbar-nudge");
  await click('[data-word-act="stamp"]'); await snap("words-toolbar-stamp");
  await click('[data-word-act="play"]'); await snap("words-toolbar-play");
  await page.keyboard.press("Escape"); await snap("words-escape");
  await click(".verse-item:nth-child(2) .btn-nudge-plus"); await snap("verse-nudge-with-words");
  await click(".verse-item:nth-child(2) .btn-retime"); await page.waitForSelector("#ai-modal-result:not([hidden])"); await snap("retime-result");
  await click("#ai-modal-close");
  await click("#btn-ai-lyrics"); dialogAnswers.length = 0; dialogAnswers.push(true);
  await page.waitForSelector("#ai-modal-result:not([hidden])"); await snap("ai-lyrics-result");
  await click("#ai-modal-close");
  await click('label:has(input[value="two_versions"])');
  await click('#source-karaoke .source-tab[data-pane="search"]');
  await click("#btn-ai-karaoke"); await page.waitForSelector("#ai-modal-result:not([hidden])"); await snap("find-karaoke");
  await click('#ai-modal-result [data-source-url]'); await snap("find-karaoke-picked");
  await click('#source-singer .source-tab[data-pane="search"]');
  await page.fill("#singer-request", "live"); await page.press("#singer-request", "Enter"); await page.waitForSelector("#ai-modal-result:not([hidden])"); await snap("find-singer");
  await click("#ai-modal-close");

  // themes and colors
  for (const theme of ["aurora", "spotlight", "ai", "blank"]) {
    await click(`label:has(input[name="song-theme"][value="${theme}"])`); await snap(`theme-${theme}`);
  }
  await page.locator("#song-text-color").evaluate((el) => { el.value = "#112233"; el.dispatchEvent(new Event("input", { bubbles: true })); }); await snap("color-text-dark");
  await click('label:has(input[name="song-theme"][value="spotlight"])');
  await page.locator("#song-stage-brightness").evaluate((el) => { el.value = "170"; el.dispatchEvent(new Event("input", { bubbles: true })); }); await snap("spotlight-brightness");
  await click('label:has(input[name="song-theme"][value="ai"])');
  await page.fill("#theme-prompt", "stars"); await click("#btn-ai-background"); await page.waitForSelector("#ai-modal-result:not([hidden])"); await snap("ai-background");
  await click("#ai-modal-close");
  await page.locator("#song-text-color").evaluate((el) => { el.value = "#eeeeee"; el.dispatchEvent(new Event("input", { bubbles: true })); }); await snap("ai-background-stale");
  await click("#btn-reset-colors"); await snap("colors-reset");

  await click("#btn-save-song"); await page.waitForSelector('.nav-btn[data-tab="library"].active'); await snap("song-saved");
  await page.locator(".card", { hasText: "Words Demo" }).locator(".btn-edit").click(); await snap("studio-edit-existing");
  // the studio keeps the open verse's id across songs (a quirk): open the words only if they are not open already
  if (!(await page.locator(".verse-item:nth-child(1) .word-chip").count())) await click(".verse-item:nth-child(1) .btn-words");
  await click(".verse-item:nth-child(1) .word-chip:nth-child(3)"); await page.keyboard.press("Period"); await snap("studio-edit-words");
  await click("#btn-studio-reset"); await snap("studio-reset");

  // ---------- imported karaoke video songs ----------
  videoSongMock = true;
  await click('.nav-btn[data-tab="library"]'); await page.waitForSelector(".card:has-text('Video Song')"); await snap("library-with-video-song");
  await page.locator(".card", { hasText: "Video Song" }).locator(".btn-preview").click(); await snap("preview-video-song");
  await click("#modal-close-btn");
  dialogAnswers.push("New Title", "New Artist"); await page.locator(".card", { hasText: "Video Song" }).locator(".btn-rename").click(); await snap("video-song-renamed");
  await page.locator(".card", { hasText: "Video Song" }).locator(".btn-convert").click(); await snap("video-song-convert");
  await click("#btn-cancel-convert"); await snap("convert-cancelled");

  await click("#btn-import-video"); await snap("import-video-open");
  await page.fill("#import-title", "Some Title"); await page.fill("#import-artist", "Some Artist"); await snap("import-video-filled");
  await click('#source-import .source-tab[data-pane="search"]');
  await click("#btn-import-search"); await page.waitForSelector("#ai-modal-result:not([hidden])"); await snap("import-video-search");
  await click('#ai-modal-result [data-source-target="import"]'); await page.waitForSelector("#import-progress", { state: "hidden" }); await snap("import-video-done");
  await click("#btn-import-video"); await click("#btn-import-file"); await snap("import-video-no-file");
  await click("#import-close");

  await click("#btn-import-csv"); await snap("csv-open");
  await click("#btn-csv-start"); await snap("csv-no-file");
  await page.setInputFiles("#csv-file", { name: "list.csv", mimeType: "text/csv", buffer: Buffer.from("title,artist\nA,X\n") });
  await click("#btn-csv-start"); await page.waitForSelector("#csv-result:not([hidden])", { timeout: 15000 }); await snap("csv-result");
  await click("#csv-again"); await snap("csv-again");
  await click("#csv-close");

  // ---------- setlist ----------
  await click('.nav-btn[data-tab="setlist"]'); await snap("setlist-list-view");
  await click("#btn-new-performance"); await snap("setlist-new");
  await page.fill("#perf-title", "Friday <Night>"); await page.fill("#perf-date", "2026-01-02");
  for (const name of ["Stand By Me", "Words Demo", "Video Song", "Words Demo"]) {
    await page.locator("#setlist-available-songs .row-item", { hasText: name }).first().locator(".btn-add-to-set").click();
  }
  await snap("setlist-songs-added");
  await page.waitForTimeout(900); await snap("setlist-autosaved");
  await click("#perf-songs-list .row-item:nth-child(2) .btn-up"); await snap("setlist-move-up");
  await click("#perf-songs-list .row-item:nth-child(2) .btn-down"); await snap("setlist-move-down");
  await click("#perf-songs-list .row-item:nth-child(4) .btn-remove"); await snap("setlist-remove");
  await click("#btn-order-by-bpm"); await snap("setlist-order-bpm");
  await page.fill("#setlist-search", "stand"); await snap("setlist-search");
  await page.fill("#setlist-search", "");
  await click("#btn-export-perf-pptx"); await click("#pptx-options-confirm"); await snap("setlist-export-pptx");
  await click("#btn-export-perf-video"); await click("#video-options-confirm"); await snap("setlist-export-video");
  await click("#btn-launch-fullscreen"); await snap("stage-open");
  for (const key of ["ArrowRight", "ArrowRight", "ArrowLeft", "ArrowDown", "ArrowUp", "PageDown", "PageDown", "PageDown", "PageDown", "Space"]) {
    await page.keyboard.press(key); await snap(`stage-key-${key}`);
  }
  await click("#fs-toggle-autosync"); await snap("stage-autosync-off");
  await click("#fs-next-song"); await snap("stage-next-song");
  await click("#fs-next-song"); await snap("stage-next-song-2");
  await page.keyboard.press("Escape"); await snap("stage-closed");
  await click("#btn-clear-setlist-queue"); await snap("setlist-cleared");
  await click("#btn-back-performances"); await snap("setlist-back-to-list");
  await page.fill("#perf-search", "friday"); await snap("setlist-perf-search");
  await page.locator("#perf-list .perf-item").first().click(); await snap("setlist-perf-selected");
  dialogAnswers.push(true); await click("#btn-delete-performance"); await snap("setlist-perf-deleted");

  // ---------- desktop shell: window chrome and self-update ----------
  const desk = await context.newPage();
  desk.on("pageerror", (e) => log.errors.push("desk pageerror: " + e.message));
  await desk.addInitScript(() => {
    window.__sent = [];
    window.desktopWindow = { send: (c) => window.__sent.push(c) };
    window.pywebview = { api: { save_export: async (f, n) => `C:/saved/${f}/${n}` } };
  });
  let updateState = "checking", updateCalls = 0;
  await desk.route("**/__desktop/update/status", (r) => {
    updateCalls++;
    if (updateCalls > 2 && updateState === "checking") updateState = "available";
    json(r, { state: updateState, size: 12582912, done: 3145728, published: "2026-03-04T10:20:30Z", error: updateState === "failed" ? "boom" : null });
  });
  await desk.route("**/__desktop/update/install", (r) => { updateState = "failed"; json(r, { state: "downloading", size: 12582912, done: 1048576, published: null, error: null }); });
  await desk.route(/open\.er-api\.com/, (r) => json(r, { rates: { ILS: 3.5 } }));
  await desk.route(/fonts\./, (r) => r.abort());
  page = desk;
  await desk.goto(base + "/");
  await desk.waitForSelector("#update-modal.active", { timeout: 20000 });
  await snap("desktop-update-available");
  await click("#update-install"); await desk.waitForTimeout(1500); await snap("desktop-update-failed");
  await click("#update-dismiss"); await snap("desktop-update-dismissed");
  await click(".window-maximize"); await click(".window-minimize"); await click(".window-close");
  await desk.mouse.move(600, 10); await desk.mouse.down(); await desk.mouse.up();
  await desk.evaluate(() => window.setWindowMaximized(true)); await snap("desktop-window-maximized");
  await desk.evaluate(() => window.setWindowMaximized(false));
  await desk.locator(".resize-nw").dispatchEvent("mousedown", { button: 0 });
  log.dialogs.push("sent: " + JSON.stringify(await desk.evaluate(() => window.__sent)));
  await click('.nav-btn[data-tab="library"]');
  await desk.locator(".card", { hasText: "Stand By Me" }).locator(".btn-pptx").click(); await click("#pptx-options-confirm"); await snap("desktop-save-export");

  await browser.close();
  console.log(`done: ${stepNo} steps -> ${outDir}`);
  process.exit(0);
})().catch((e) => { console.error(e); process.exit(1); });
