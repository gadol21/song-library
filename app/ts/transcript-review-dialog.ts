import { $, icon } from "./dom.ts";
import { formatTime } from "./format.ts";
import { SafeHtml, html, setHtml } from "./html.ts";
import { hasActionableAudit } from "./lyrics-audit.ts";
import { openLyricsAuditModal } from "./lyrics-audit-dialog.ts";
import { playReviewClip, preloadSingerAudio, releaseSingerAudio, stopClipPlayback } from "./singer-clip-player.ts";
import { studio } from "./state.ts";
import { recordStudioChange } from "./studio-history.ts";
import { updateLivePreview } from "./studio-preview.ts";
import { scheduleSongSave } from "./studio-song.ts";
import { renderVersesList } from "./studio-verses.ts";
import { sendTimingFeedback } from "./telemetry.ts";
import { showToast } from "./toast.ts";
import {
  acceptAll,
  acceptGroup,
  addHeardGroup,
  addHeardGroups,
  applyReview,
  dropGroupWords,
  editToken,
  extraRunAt,
  giveToken,
  isAddedGroup,
  linkWithNext,
  placed,
  removeAddedGroup,
  shouldShowTranscriptDiffBanner,
  startReview,
  takeToken,
  tokenStarts,
  unlinkAt,
  useHeard,
  verseOfGroups,
} from "./transcript-review.ts";
import type { Placed, Review } from "./transcript-review.ts";
import { syncVersesFromLyrics } from "./verse-sync.ts";
import { firstUntimedVerseIndex } from "./verses.ts";

// The dialog that checks the transcript against the lyrics (the logic is in transcript-review.ts). One row of the words
// that were heard, per verse: green when the word is the lyrics' word, red when it is not (with the lyrics' word under it),
// gray when heard but missing from the lyrics (can be added individually or in bulk). Clicking a word opens a small box to
// fix or add it; joining two heard words, splitting one into two lyric words and "not in the song" are buttons in that box.
// The times never change.

let review: Review | null = null;
/** the group whose box is open (index into the review's groups) */
let open: number | null = null;
/** multi-select mode for adding several extra heard words at once */
let pickMode = false;
let picked = new Set<number>();
let lastPicked: number | null = null;
let bulkNewLine = true;
let bulkModeManual = false;
/** the transcript of the saved song, fetched once */
let fetched: { songId: string; data: unknown } | null = null;
let reviewOffsetSeconds = 0;
let refreshSeq = 0;

function exitPickMode(): void {
  pickMode = false;
  picked.clear();
  lastPicked = null;
  bulkNewLine = true;
  bulkModeManual = false;
}

function enterPickMode(initial: number[]): void {
  open = null;
  pickMode = true;
  picked = new Set(initial);
  lastPicked = initial.length > 0 ? initial[initial.length - 1]! : null;
  bulkModeManual = false;
  bulkNewLine = picked.size >= 2;
}

/** The transcript of what is in the studio: the one just made, or the one stored with the song */
async function currentTranscript(): Promise<unknown> {
  if (studio.transcript) return studio.transcript;
  const song = studio.song;
  if (!song || !song.has_transcript || studio.singerFile) return null;
  if (fetched?.songId === song.id) return fetched.data;
  try {
    const res = await fetch(`/api/songs/${encodeURIComponent(song.id)}/transcript`);
    if (!res.ok) return null;
    fetched = { songId: song.id, data: await res.json() };
    return fetched.data;
  } catch {
    return null;
  }
}

/** Shows the button (and reuses the single banner slot for either a pending AI lyrics audit or Scribe diffs) */
export async function refreshTranscriptReview(forgetStored = false): Promise<void> {
  const seq = ++refreshSeq;
  if (forgetStored) {
    fetched = null;
    releaseSingerAudio();
  }
  const transcript = await currentTranscript();
  if (seq !== refreshSeq) return;
  const button = $("btn-review-transcript");
  const banner = $("transcript-banner");
  const bannerBtn = $("btn-banner-review");
  const probe = transcript ? startReview(studio.verses, transcript) : null;
  const available = !!probe && probe.heard.length > 0 && probe.tokens.length > 0;
  button.hidden = !available;

  // Pending AI lyrics audit takes priority in the single banner slot (never show two banners)
  const pendingAudit = studio.pendingLyricsAudit;
  if (pendingAudit && hasActionableAudit(pendingAudit.audit)) {
    banner.hidden = false;
    banner.classList.add("is-audit");
    banner.dataset.mode = "audit";
    $("transcript-banner-text").textContent = pendingAudit.audit.summary_he || "נראה שחלק מהמילים לא תואמות להקלטה. יש הצעות לתיקון ממתינות לאישור.";
    bannerBtn.textContent = "הצג הצעות לתיקון";
    return;
  }
  banner.classList.remove("is-audit");
  delete banner.dataset.mode;
  bannerBtn.textContent = "בדיקת התמלול";

  if (!available || !probe) {
    banner.hidden = true;
    return;
  }
  const differing = placed(probe)
    .filter((p) => p.status === "fix")
    .reduce((n, p) => n + p.group.heard, 0);
  // The banner is for a transcript that was just made in this session and not yet reviewed; suppressed when good Forced Alignment is chosen
  const showBanner = shouldShowTranscriptDiffBanner({
    available,
    differingWords: differing,
    transcriptFresh: studio.transcriptFresh,
    activeTimingSource: studio.activeTimingSource,
    recommendedTimingSource: studio.recommendedTimingSource,
    forcedAlignmentQuality: studio.forcedAlignmentQuality,
  });
  banner.hidden = !showBanner;
  if (showBanner) {
    $("transcript-banner-text").textContent =
      `${differing} מתוך ${probe.heard.length} המילים שהתמלול שמע שונות ממה שכתבת. הזמנים נראים תקינים, אפשר לתקן רק את המילים.`;
  }
}

export function setupTranscriptReview(): void {
  const openDialog = () => void openTranscriptReview();
  $("btn-review-transcript").addEventListener("click", openDialog);
  $("btn-banner-review").addEventListener("click", () => {
    if ($("transcript-banner").dataset.mode === "audit") {
      openLyricsAuditModal();
    } else {
      openDialog();
    }
  });
  $("tr-close").addEventListener("click", closeDialog);
  $("tr-cancel").addEventListener("click", closeDialog);
  $("tr-apply").addEventListener("click", applyAndClose);
  $("tr-accept-all").addEventListener("click", () => {
    if (!review) return;
    acceptAll(review);
    open = null;
    render();
  });
  const body = $("tr-body");
  body.addEventListener("click", onClick);
  body.addEventListener("keydown", onKey);
  $("tr-bulk-bar").addEventListener("click", onBulkClick);
  document.addEventListener("keydown", (e) => {
    if (e.key === "Escape" && pickMode && $("transcript-modal").classList.contains("active")) {
      e.preventDefault();
      e.stopPropagation();
      exitPickMode();
      render();
    }
  });
}

async function openTranscriptReview(): Promise<void> {
  syncVersesFromLyrics(); // apply any edit still waiting for the delay
  if (studio.verses.length === 0) {
    showToast("נא להוסיף מילים לפני בדיקת התמלול", "error");
    return;
  }
  const transcript = await currentTranscript();
  const next = transcript ? startReview(studio.verses, transcript) : null;
  if (!next || next.heard.length === 0) {
    showToast("אין תמלול לשיר הזה. הרץ קודם תזמון מילים אוטומטי.", "error");
    return;
  }
  const rawOffset = (transcript as { offset_seconds?: unknown } | null)?.offset_seconds;
  reviewOffsetSeconds = typeof rawOffset === "number" && Number.isFinite(rawOffset) ? rawOffset : 0;
  review = next;
  open = null;
  exitPickMode();
  $("transcript-modal").classList.add("active");
  preloadSingerAudio();
  render();
}

function closeDialog(): void {
  stopClipPlayback();
  $("transcript-modal").classList.remove("active");
  review = null;
  reviewOffsetSeconds = 0;
  open = null;
  exitPickMode();
}

function applyAndClose(): void {
  if (!review) return;
  exitPickMode();
  let changedCount = 0;
  try {
    const changed = applyReview(studio.verses, review);
    changedCount = changed.length;
    if (changed.length > 0) {
      // The lyrics box is the source of truth; set it to the corrected text (no input event, so nothing is re-split)
      $("song-raw-lyrics").value = studio.verses.map((v) => v.text).join("\n\n");
    }
    studio.nextUntimedIndex = firstUntimedVerseIndex(studio.verses);
    studio.tapProgress = null;
    renderVersesList();
    updateLivePreview($("studio-audio").currentTime);
  } catch (err) {
    // Say so: the dialog stays open, and a click that seems to do nothing is worse than a message
    console.error(err);
    showToast(`החלת התיקונים נכשלה: ${err instanceof Error ? err.message : String(err)}`, "error");
    return;
  }
  sendTimingFeedback("transcript_review_applied", { changed_verses: changedCount });
  studio.transcriptFresh = false;
  closeDialog();
  recordStudioChange();
  scheduleSongSave(true);
  showToast("המילים תוקנו לפי התמלול, והזמנים נשארו.", "success");
  void refreshTranscriptReview();
}

// ---------- Drawing ----------

const wordTime = (seconds: number): string => formatTime(seconds);

const truncateText = (text: string, maxLen = 44): string => (text.length <= maxLen ? text : `${text.slice(0, maxLen - 1).trimEnd()}…`);

function heardTextOfIndices(r: Review, all: readonly Placed[], indices: readonly number[]): string {
  return indices
    .flatMap((gi) => {
      const p = all[gi];
      return p ? r.heard.slice(p.firstHeard, p.firstHeard + p.group.heard).map((w) => w.text) : [];
    })
    .join(" ");
}

function chip(text: string, time: string, attr: SafeHtml | null, extra = ""): SafeHtml {
  const inner = html`<span>${text}</span><small>${time}</small>`;
  return attr === null ? html`<span class="tr-c${extra}">${inner}</span>` : html`<button type="button" class="tr-c${extra}" ${attr}>${inner}</button>`;
}

/** The word box of a group: what the words are, and adding, joining, splitting and removing */
function boxHtml(r: Review, all: readonly Placed[], p: Placed, starts: number[], totalExtras: number): SafeHtml {
  const { group } = p;
  const words = r.heard.slice(p.firstHeard, p.firstHeard + group.heard);
  const heardText = words.map((w) => w.text).join(" ");
  const lastHeard = p.firstHeard + group.heard - 1;
  const tokenIndexes = Array.from({ length: group.tokens }, (_, k) => p.firstToken + k);
  const hasNextHeard = r.groups.slice(p.index + 1).some((g) => g.heard > 0);
  const hasNextToken = r.groups.slice(p.index + 1).some((g) => g.tokens > 0);

  if (group.tokens === 0) {
    const run = extraRunAt(r, p.index);
    const runText = run.length >= 2 ? heardTextOfIndices(r, all, run) : "";
    const runBtn =
      run.length >= 2
        ? html`<button type="button" class="btn btn-sm tr-use-heard" data-act="add-run" data-g="${p.index}">
            ${icon("plus")}
            <span>הוסף את כל ${run.length} המילים הרצופות כשורה חדשה: <b>${truncateText(runText)}</b></span>
          </button>`
        : null;
    const buttons: SafeHtml[] = [];
    if (run.length >= 2)
      buttons.push(
        html`<button type="button" class="btn btn-secondary btn-sm" data-act="pick-run" data-g="${p.index}">בחר חלק מהמילים / אפשרויות הוספה...</button>`,
      );
    else if (totalExtras >= 2)
      buttons.push(html`<button type="button" class="btn btn-secondary btn-sm" data-act="pick-one" data-g="${p.index}">בחר כמה מילים להוספה יחד...</button>`);
    if (hasNextHeard) buttons.push(html`<button type="button" class="btn btn-secondary btn-sm" data-act="join" data-g="${p.index}">חבר עם המילה הבאה</button>`);
    if (group.heard > 1)
      buttons.push(html`<button type="button" class="btn btn-secondary btn-sm" data-act="unjoin" data-g="${p.index}">פרק לשתי מילים שנשמעו</button>`);

    return html`<div class="tr-box" data-box>
      <h4>${group.heard > 1 ? "מילים שלא בשיר" : "מילה שלא בשיר"}</h4>
      <div class="tr-box-heard">שמענו: <b>${heardText}</b> · הזמן נשמר: ${wordTime(words[0]!.start)}</div>
      <div class="tr-inputs"><input dir="rtl" data-add-input value="${heardText}" placeholder="מילה או מילים להוספה" /></div>
      <label class="tr-box-check"><input type="checkbox" data-add-newline /><span>הוסף כשורה חדשה</span></label>
      <div class="tr-box-ok">
        <button type="button" class="btn btn-primary btn-sm" data-act="add-word" data-g="${p.index}">${icon("plus")} הוסף למילים (Enter)</button>
        <button type="button" class="btn btn-secondary btn-sm" data-play="${p.firstHeard}" data-play-end="${lastHeard}">${icon("play")} השמע</button>
      </div>
      ${runBtn}
      ${buttons.length > 0 ? html`<div class="tr-box-more"><span>אפשרויות נוספות:</span>${buttons}</div>` : null}
    </div>`;
  }

  const inputs = html`<div class="tr-inputs">${tokenIndexes.map((ti) => html`<input dir="rtl" data-token="${ti}" value="${r.tokens[ti]!.text}" />`)}</div>
    <div class="tr-times">${tokenIndexes.map((ti, k) => html`<span>${k >= group.heard ? "~" : ""}${wordTime(starts[ti]!)}</span>`)}</div>`;
  const useHeardBtn =
    p.status === "fix"
      ? html`<button type="button" class="btn btn-sm tr-use-heard" data-act="use-heard" data-g="${p.index}">
          ${icon("check")}
          <span>${group.heard > 1 ? "בחר במילים שנשמעו:" : "בחר במילה שנשמעה:"} <b>${heardText}</b></span>
        </button>`
      : null;
  const added = isAddedGroup(r, p.index);
  const buttons: SafeHtml[] = [];
  if (hasNextHeard) buttons.push(html`<button type="button" class="btn btn-secondary btn-sm" data-act="join" data-g="${p.index}">חבר עם המילה הבאה</button>`);
  if (group.heard > 1)
    buttons.push(html`<button type="button" class="btn btn-secondary btn-sm" data-act="unjoin" data-g="${p.index}">פרק לשתי מילים שנשמעו</button>`);
  else if (group.tokens >= 2)
    buttons.push(html`<button type="button" class="btn btn-secondary btn-sm" data-act="unsplit" data-g="${p.index}">חזרה למילה אחת בשיר</button>`);
  else if (group.tokens === 1 && hasNextToken)
    buttons.push(html`<button type="button" class="btn btn-secondary btn-sm" data-act="split" data-g="${p.index}">פצל לשתי מילים</button>`);
  if (added) buttons.push(html`<button type="button" class="btn btn-secondary btn-sm" data-act="remove-added" data-g="${p.index}">הסר מילה שנוספה</button>`);
  else buttons.push(html`<button type="button" class="btn btn-secondary btn-sm" data-act="drop" data-g="${p.index}">המילה הזו לא בשיר</button>`);
  return html`<div class="tr-box" data-box>
    <h4>מה המילה הנכונה?</h4>
    <div class="tr-box-heard">שמענו: <b>${heardText}</b> · הזמן נשמר: ${wordTime(words[0]!.start)}</div>
    ${inputs}
    <div class="tr-box-ok">
      <button type="button" class="btn btn-primary btn-sm" data-act="ok" data-g="${p.index}">אישור (Enter)</button>
      <button type="button" class="btn btn-secondary btn-sm" data-play="${p.firstHeard}" data-play-end="${lastHeard}">${icon("play")} השמע</button>
    </div>
    ${useHeardBtn}
    ${buttons.length > 0 ? html`<div class="tr-box-more"><span>אם זה לא מילה אחת:</span>${buttons}</div>` : null}
  </div>`;
}

function groupHtml(r: Review, all: readonly Placed[], p: Placed, starts: number[], totalExtras: number): SafeHtml {
  const { group, status } = p;
  const done = status === "fix" && p.accepted;
  const kind = done || status === "ok" ? "ok" : status === "fix" ? "bad" : "none";
  const words = r.heard.slice(p.firstHeard, p.firstHeard + group.heard);
  const tokens = r.tokens.slice(p.firstToken, p.firstToken + group.tokens);
  const heardText = words.map((w) => w.text).join(" ");
  const lyricText = tokens.map((t) => t.text).join(" ");

  if (pickMode) {
    if (status === "extra") {
      const isPicked = picked.has(p.index);
      const chips = chip(heardText, wordTime(words[0]!.start), html`data-pick="${p.index}" aria-pressed="${String(isPicked)}"`);
      return html`<div class="tr-w tr-none tr-pick${isPicked ? " tr-pick-on" : ""}">
        <div class="tr-chips">${chips}</div>
        <div class="tr-note">${isPicked ? "נבחרה להוספה" : "לחץ לבחירה"}</div>
      </div>`;
    }
    const label = status === "missing" ? lyricText : done ? tokens.map((t) => t.text).join(" ") : heardText;
    const time = status === "missing" ? "לא נשמעה" : wordTime(words[0]!.start);
    return html`<div class="tr-w tr-${kind} tr-dim">
      <div class="tr-chips">${chip(label, time, null)}</div>
    </div>`;
  }

  let chips: SafeHtml;
  const openAttr = html`data-open="${p.index}"`;
  if (status === "missing") {
    chips = chip(lyricText, "לא נשמעה", null);
  } else if (done) {
    chips = html`${tokens.map((t, k) => chip(t.text, `${k >= group.heard ? "~" : ""}${wordTime(starts[p.firstToken + k]!)}`, openAttr, k >= group.heard ? " est" : ""))}`;
  } else if (group.heard > 1 && status === "fix") {
    chips = html`<button type="button" class="tr-c tr-pair" data-open="${p.index}">${words.map((w, k) => html`${k > 0 ? html`<span class="tr-link">${icon("link")}</span>` : null}<span class="tr-p"><span>${w.text}</span><small>${wordTime(w.start)}</small></span>`)}</button>`;
  } else {
    chips = chip(heardText, wordTime(words[0]!.start), openAttr);
  }
  let under: SafeHtml | null = null;
  if (status === "fix" && !done) {
    under = html`${tokens.map((t) => html`<button type="button" class="tr-sug" data-accept="${p.index}" title="קבלת המילה מהשיר">${t.text}</button>`)}`;
  } else if (done) {
    under = html`<div class="tr-was">${heardText}</div>`;
  } else if (status === "extra") {
    under = html`<button type="button" class="tr-add-quick" data-quick-add="${p.index}" title="הוסף מילה זו למילים">+ הוסף</button>`;
  } else if (status === "ok" && lyricText !== heardText) {
    under = html`<div class="tr-note">${lyricText}</div>`;
  }
  const undo = group.heard > 1 && status !== "ok" ? html`<button type="button" class="tr-undo" data-act="unjoin" data-g="${p.index}">פרק</button>` : null;
  return html`<div class="tr-w tr-${kind}${open === p.index ? " sel" : ""}">
    <div class="tr-chips">${chips}</div>${under}${undo}
    ${open === p.index ? boxHtml(r, all, p, starts, totalExtras) : null}
  </div>`;
}

function renderBulkBar(r: Review, all: readonly Placed[]): void {
  const bar = $("tr-bulk-bar");
  bar.hidden = !pickMode;
  if (!pickMode) return;
  const sorted = [...picked].sort((a, b) => a - b);
  const wordCount = sorted.reduce((sum, gi) => sum + (all[gi]?.group.heard ?? 0), 0);
  const preview = sorted.length > 0 ? truncateText(heardTextOfIndices(r, all, sorted), 56) : "";
  setHtml(
    bar,
    html`<div class="tr-bulk-info">
        <span class="tr-bulk-count">
          ${wordCount > 0 ? `נבחרו ${wordCount} ${wordCount === 1 ? "מילה" : "מילים"} להוספה` : "לחץ על מילים אפורות לבחירה (Shift+לחיצה לבחירת טווח)"}
        </span>
        ${preview ? html`<span class="tr-bulk-preview" dir="rtl">${preview}</span>` : null}
      </div>
      <div class="tr-bulk-actions">
        ${wordCount > 0 ? html`<button type="button" class="btn btn-secondary btn-sm" data-bulk="play">${icon("play")} השמע</button>` : null}
        <div class="tr-bulk-mode" role="group" aria-label="מיקום ההוספה">
          <button type="button" class="tr-seg-btn${bulkNewLine ? " active" : ""}" data-bulk="mode-line" aria-pressed="${String(bulkNewLine)}">כשורה חדשה</button>
          <button type="button" class="tr-seg-btn${!bulkNewLine ? " active" : ""}" data-bulk="mode-inline" aria-pressed="${String(!bulkNewLine)}">באותה שורה</button>
        </div>
        <button type="button" class="btn btn-primary btn-sm" data-bulk="apply" ${wordCount === 0 ? "disabled" : ""}>
          ${icon("plus")} ${wordCount > 0 ? `הוסף ${wordCount} ${wordCount === 1 ? "מילה" : "מילים"} למילים` : "הוסף למילים"}
        </button>
        <button type="button" class="btn btn-secondary btn-sm" data-bulk="cancel">ביטול</button>
      </div>`,
  );
}

function render(): void {
  if (!review) return;
  const r = review;
  const all = placed(r);
  const starts = tokenStarts(r);
  const verseOf = verseOfGroups(r);
  const extraGroups = all.filter((p) => p.status === "extra");
  if (pickMode) {
    picked = new Set([...picked].filter((gi) => all[gi]?.status === "extra"));
    if (extraGroups.length === 0) exitPickMode();
  }
  const body = $("tr-body");
  const scroll = body.scrollTop;
  const pending = all.filter((p) => p.status === "fix" && !p.accepted).length;
  const matching = all.filter((p) => p.status === "ok" || (p.status === "fix" && p.accepted)).length;
  setHtml(
    $("tr-summary"),
    html`${pending > 0 ? html`<span class="tr-pill tr-pill-fix">${pending} לתיקון</span>` : null}${extraGroups.length > 0 ? html`<span class="tr-pill tr-pill-extra">${extraGroups.length} לא בשיר</span>` : null}<span class="tr-pill tr-pill-ok">${matching} תואמות</span>`,
  );

  const blocks: SafeHtml[] = [];
  for (let v = 0; v < studio.verses.length; v++) {
    const mine = all.filter((p) => verseOf[p.index] === v);
    if (mine.length === 0) continue;
    const todo = mine.filter((p) => p.status === "fix" && !p.accepted).length;
    const extraInVerse = mine.filter((p) => p.status === "extra");
    let verseAction: SafeHtml | null = null;
    if (pickMode && extraInVerse.length > 0) {
      const allPicked = extraInVerse.every((p) => picked.has(p.index));
      verseAction = html`<button type="button" class="btn btn-secondary btn-sm tr-verse-pick" data-act="pick-verse" data-v="${v}">
        ${allPicked ? "בטל בחירה בבית" : `בחר הכל בבית (${extraInVerse.length})`}
      </button>`;
    } else if (!pickMode && extraInVerse.length >= 2) {
      verseAction = html`<button type="button" class="btn btn-secondary btn-sm tr-verse-pick" data-act="start-pick" data-v="${v}">
        ${icon("plus")} הוסף קבוצת מילים (${extraInVerse.length})
      </button>`;
    }
    blocks.push(html`<div class="tr-verse">
      <div class="tr-verse-head">
        <b>בית ${v + 1}</b>
        <span class="tr-spacer"></span>
        ${verseAction}
        ${todo > 0 ? html`<span class="tr-pill tr-pill-fix">${todo} לתיקון</span>` : html`<span class="tr-pill tr-pill-ok">${icon("check")} תואם למילים</span>`}
      </div>
      <div class="tr-row">${mine.map((p) => groupHtml(r, all, p, starts, extraGroups.length))}</div>
    </div>`);
  }
  setHtml(body, html`${blocks}`);
  renderBulkBar(r, all);
  body.scrollTop = scroll;
  placeBox(body);
}

/** Keeps the open box inside the dialog and puts the cursor in its first field */
function placeBox(body: HTMLElement): void {
  const box = body.querySelector<HTMLElement>("[data-box]");
  if (!box) return;
  const limits = body.getBoundingClientRect();
  const rect = box.getBoundingClientRect();
  if (rect.left < limits.left + 4) {
    // It would stick out on the left: line its left edge up with the word instead
    box.style.insetInlineStart = "auto";
    box.style.insetInlineEnd = "-0.5rem";
  }
  const anchor = box.parentElement?.getBoundingClientRect();
  if (anchor && rect.bottom > limits.bottom - 4 && anchor.top - limits.top > limits.bottom - anchor.bottom) {
    box.classList.add("tr-box-up");
  }
  box.scrollIntoView({ block: "nearest" });
  const input = box.querySelector<HTMLInputElement>('input:not([type="checkbox"])');
  if (input) {
    input.focus();
    input.select();
  }
}

// ---------- Actions ----------

function playHeardRange(fromIndex: number, toIndex = fromIndex): void {
  if (!review) return;
  const first = review.heard[fromIndex];
  const last = review.heard[toIndex];
  if (!first || !last) return;
  playReviewClip(Math.max(0, first.start), Math.max(first.end, last.end), {
    offsetSeconds: reviewOffsetSeconds,
    preRollSeconds: 0,
    minDurationMs: 900,
    postRollSeconds: 0.5,
  });
}

/** What was typed in the open box goes into the lyrics' words; the group counts as checked */
function confirmBox(group: number): void {
  if (!review) return;
  document
    .querySelectorAll<HTMLInputElement>("#tr-body [data-box] input[data-token]")
    .forEach((input) => editToken(review!, Number(input.dataset.token), input.value));
  acceptGroup(review, group);
  open = null;
  render();
}

/** Add an extra heard group from its open box (using the typed text and optional new-line flag) */
function confirmAddBox(group: number): void {
  if (!review) return;
  const input = document.querySelector<HTMLInputElement>("#tr-body [data-box] input[data-add-input]");
  const newLine = document.querySelector<HTMLInputElement>("#tr-body [data-box] input[data-add-newline]")?.checked ?? false;
  if (addHeardGroup(review, group, { text: input?.value, newLine })) {
    open = null;
    render();
  }
}

function onKey(e: KeyboardEvent): void {
  const target = e.target as HTMLElement;
  if (!target.closest("[data-box]")) return;
  if (e.key === "Enter" && target instanceof HTMLInputElement && target.type !== "checkbox") {
    e.preventDefault();
    if (open === null) return;
    if (target.dataset.addInput !== undefined) confirmAddBox(open);
    else confirmBox(open);
  } else if (e.key === "Escape") {
    e.preventDefault();
    e.stopPropagation();
    open = null;
    render();
  }
}

function onBulkClick(e: MouseEvent): void {
  if (!review || !pickMode) return;
  const el = (e.target as HTMLElement).closest<HTMLElement>("[data-bulk]");
  if (!el) return;
  const act = el.dataset.bulk;
  if (act === "cancel") {
    exitPickMode();
  } else if (act === "mode-line") {
    bulkNewLine = true;
    bulkModeManual = true;
  } else if (act === "mode-inline") {
    bulkNewLine = false;
    bulkModeManual = true;
  } else if (act === "play") {
    const all = placed(review);
    const sorted = [...picked].sort((a, b) => a - b);
    const first = sorted.length > 0 ? all[sorted[0]!] : null;
    const last = sorted.length > 0 ? all[sorted[sorted.length - 1]!] : null;
    if (first && last) playHeardRange(first.firstHeard, last.firstHeard + last.group.heard - 1);
    return;
  } else if (act === "apply") {
    if (addHeardGroups(review, [...picked], { newLine: bulkNewLine }) > 0) {
      exitPickMode();
    }
  }
  render();
}

function onClick(e: MouseEvent): void {
  if (!review) return;
  const target = e.target as HTMLElement;
  const el = target.closest<HTMLElement>("[data-open], [data-accept], [data-quick-add], [data-pick], [data-act], [data-play]");
  if (!el) {
    // A click anywhere else than the open box closes it
    if (open !== null && !target.closest("[data-box]")) {
      open = null;
      render();
    }
    return;
  }
  const d = el.dataset;
  if (d.play !== undefined) {
    const from = Number(d.play);
    const to = d.playEnd !== undefined ? Number(d.playEnd) : from;
    return playHeardRange(from, to);
  }
  if (d.pick !== undefined) {
    const g = Number(d.pick);
    const all = placed(review);
    if (e.shiftKey && lastPicked !== null) {
      const lo = Math.min(lastPicked, g);
      const hi = Math.max(lastPicked, g);
      const select = picked.has(lastPicked);
      for (let i = lo; i <= hi; i++) {
        if (all[i]?.status !== "extra") continue;
        if (select) picked.add(i);
        else picked.delete(i);
      }
    } else if (picked.has(g)) {
      picked.delete(g);
    } else {
      picked.add(g);
    }
    lastPicked = g;
    if (!bulkModeManual) bulkNewLine = picked.size >= 2;
  } else if (d.quickAdd !== undefined) {
    addHeardGroup(review, Number(d.quickAdd));
    open = null;
  } else if (d.open !== undefined) {
    const g = Number(d.open);
    open = open === g ? null : g;
  } else if (d.accept !== undefined) {
    acceptGroup(review, Number(d.accept));
    open = null;
  } else if (d.act !== undefined) {
    const g = Number(d.g);
    if (d.act === "ok") return confirmBox(g);
    if (d.act === "add-word") return confirmAddBox(g);
    if (d.act === "add-run") {
      addHeardGroups(review, extraRunAt(review, g), { newLine: true });
      open = null;
    } else if (d.act === "pick-run") {
      enterPickMode(extraRunAt(review, g));
    } else if (d.act === "pick-one") {
      enterPickMode([g]);
    } else if (d.act === "start-pick") {
      const v = Number(d.v);
      const all = placed(review);
      const verses = verseOfGroups(review);
      const extras = all.filter((p) => p.status === "extra" && verses[p.index] === v).map((p) => p.index);
      // Pre-select immediately when the verse has a single contiguous run of missing words
      const singleRun = extras.length > 0 && extraRunAt(review, extras[0]!).length === extras.length;
      enterPickMode(singleRun ? extras : []);
    } else if (d.act === "pick-verse") {
      const v = Number(d.v);
      const all = placed(review);
      const verses = verseOfGroups(review);
      const extras = all.filter((p) => p.status === "extra" && verses[p.index] === v).map((p) => p.index);
      const allPicked = extras.every((i) => picked.has(i));
      for (const i of extras) {
        if (allPicked) picked.delete(i);
        else picked.add(i);
      }
      lastPicked = extras.length > 0 ? extras[extras.length - 1]! : null;
      if (!bulkModeManual) bulkNewLine = picked.size >= 2;
    } else if (d.act === "remove-added") {
      removeAddedGroup(review, g);
      open = null;
    } else if (d.act === "use-heard") {
      useHeard(review, g);
      open = null;
    } else if (d.act === "join") {
      linkWithNext(review, g);
      open = null;
    } else if (d.act === "unjoin") {
      unlinkAt(review, g, 1);
      open = null;
    } else if (d.act === "split") {
      takeToken(review, g);
    } else if (d.act === "unsplit") {
      giveToken(review, g);
    } else if (d.act === "drop") {
      dropGroupWords(review, g);
      open = null;
    }
  }
  render();
}
