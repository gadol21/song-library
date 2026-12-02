import { $, icon } from "./dom.ts";
import { formatTime } from "./format.ts";
import { SafeHtml, html } from "./html.ts";
import { studio } from "./state.ts";
import { updateLivePreview } from "./studio-preview.ts";
import { renderVersesList } from "./studio-verses.ts";
import { showToast } from "./toast.ts";
import {
  acceptAll,
  acceptGroup,
  applyReview,
  dropGroupWords,
  editToken,
  giveToken,
  linkWithNext,
  placed,
  startReview,
  takeToken,
  tokenStarts,
  unlinkAt,
  useHeard,
} from "./transcript-review.ts";
import type { Placed, Review } from "./transcript-review.ts";
import { syncVersesFromLyrics } from "./verse-sync.ts";
import { firstUntimedVerseIndex } from "./verses.ts";

// The dialog that checks the transcript against the lyrics (the logic is in transcript-review.ts). One row of the words
// that were heard, per verse: green when the word is the lyrics' word, red when it is not (with the lyrics' word under it).
// Clicking a word opens a small box to fix it; joining two heard words, splitting one into two lyric words and "not in the
// song" are buttons in that box. The times never change.

let review: Review | null = null;
/** the group whose box is open (index into the review's groups) */
let open: number | null = null;
/** the transcript of the saved song, fetched once */
let fetched: { songId: string; data: unknown } | null = null;
/** the transcript the user has applied: its banner is not shown again */
let reviewed: unknown = null;
let playTimer: ReturnType<typeof setTimeout> | undefined;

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

/** Shows the button (and the banner when some heard words differ from the lyrics) when the song has a transcript */
export async function refreshTranscriptReview(forgetStored = false): Promise<void> {
  if (forgetStored) fetched = null;
  const epoch = studio.epoch;
  const transcript = await currentTranscript();
  if (studio.epoch !== epoch) return;
  const button = $("btn-review-transcript");
  const banner = $("transcript-banner");
  const probe = transcript ? startReview(studio.verses, transcript) : null;
  const available = !!probe && probe.heard.length > 0 && probe.tokens.length > 0;
  button.hidden = !available;
  if (!available || !probe) {
    banner.hidden = true;
    return;
  }
  const differing = placed(probe)
    .filter((p) => p.status === "fix")
    .reduce((n, p) => n + p.group.heard, 0);
  // The banner is for a transcript that was just made (and not yet saved); the button is always there
  banner.hidden = differing === 0 || !studio.transcript || transcript === reviewed;
  $("transcript-banner-text").textContent =
    `${differing} מתוך ${probe.heard.length} המילים שהתמלול שמע שונות ממה שכתבת. הזמנים נראים תקינים, אפשר לתקן רק את המילים.`;
}

export function setupTranscriptReview(): void {
  const openDialog = () => void openTranscriptReview();
  $("btn-review-transcript").addEventListener("click", openDialog);
  $("btn-banner-review").addEventListener("click", openDialog);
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
}

async function openTranscriptReview(): Promise<void> {
  syncVersesFromLyrics(); // apply any edit still waiting for the delay
  if (studio.verses.length === 0) {
    showToast("נא להוסיף מילים לפני בדיקת התמלול", "error");
    return;
  }
  const epoch = studio.epoch;
  const transcript = await currentTranscript();
  if (studio.epoch !== epoch) return;
  const next = transcript ? startReview(studio.verses, transcript) : null;
  if (!next || next.heard.length === 0) {
    showToast("אין תמלול לשיר הזה. הרץ קודם תזמון מילים אוטומטי.", "error");
    return;
  }
  review = next;
  open = null;
  $("transcript-modal").classList.add("active");
  render();
}

function closeDialog(): void {
  clearTimeout(playTimer);
  $("transcript-modal").classList.remove("active");
  review = null;
  open = null;
}

function applyAndClose(): void {
  if (!review) return;
  try {
    const changed = applyReview(studio.verses, review);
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
  reviewed = studio.transcript;
  closeDialog();
  showToast("המילים תוקנו לפי התמלול, והזמנים נשארו. אפשר לשמור את השיר.", "success");
  void refreshTranscriptReview();
}

// ---------- Drawing ----------

const wordTime = (seconds: number): string => formatTime(seconds);

function verseOfGroups(r: Review): number[] {
  let last = 0;
  return placed(r).map((p) => {
    if (p.group.tokens > 0) last = r.tokens[p.firstToken]!.verse;
    return last;
  });
}

function chip(text: string, time: string, g: number | null, extra = ""): SafeHtml {
  const inner = html`<span>${text}</span><small>${time}</small>`;
  return g === null ? html`<span class="tr-c${extra}">${inner}</span>` : html`<button type="button" class="tr-c${extra}" data-open="${g}">${inner}</button>`;
}

/** The word box of a group: what the words are, and joining, splitting and removing */
function boxHtml(r: Review, p: Placed, starts: number[]): SafeHtml {
  const { group } = p;
  const words = r.heard.slice(p.firstHeard, p.firstHeard + group.heard);
  const heardText = words.map((w) => w.text).join(" ");
  const tokenIndexes = Array.from({ length: group.tokens }, (_, k) => p.firstToken + k);
  const hasNextHeard = r.groups.slice(p.index + 1).some((g) => g.heard > 0);
  const hasNextToken = r.groups.slice(p.index + 1).some((g) => g.tokens > 0);
  const inputs =
    group.tokens === 0
      ? html`<p class="tr-box-note">המילה הזו לא נמצאה בשיר, ולכן היא לא משפיעה על התוצאה. אפשר לחבר אותה למילה שליד.</p>`
      : html`<div class="tr-inputs">${tokenIndexes.map((ti) => html`<input dir="rtl" data-token="${ti}" value="${r.tokens[ti]!.text}" />`)}</div>
          <div class="tr-times">${tokenIndexes.map((ti, k) => html`<span>${k >= group.heard ? "~" : ""}${wordTime(starts[ti]!)}</span>`)}</div>`;
  const useHeardBtn =
    p.status === "fix"
      ? html`<button type="button" class="btn btn-sm tr-use-heard" data-act="use-heard" data-g="${p.index}">
          ${icon("check")}
          <span>${group.heard > 1 ? "בחר במילים שנשמעו:" : "בחר במילה שנשמעה:"} <b>${heardText}</b></span>
        </button>`
      : null;
  const buttons: SafeHtml[] = [];
  if (hasNextHeard) buttons.push(html`<button type="button" class="btn btn-secondary btn-sm" data-act="join" data-g="${p.index}">חבר עם המילה הבאה</button>`);
  if (group.heard > 1)
    buttons.push(html`<button type="button" class="btn btn-secondary btn-sm" data-act="unjoin" data-g="${p.index}">פרק לשתי מילים שנשמעו</button>`);
  else if (group.tokens >= 2)
    buttons.push(html`<button type="button" class="btn btn-secondary btn-sm" data-act="unsplit" data-g="${p.index}">חזרה למילה אחת בשיר</button>`);
  else if (group.tokens === 1 && hasNextToken)
    buttons.push(html`<button type="button" class="btn btn-secondary btn-sm" data-act="split" data-g="${p.index}">פצל לשתי מילים</button>`);
  if (group.tokens > 0)
    buttons.push(html`<button type="button" class="btn btn-secondary btn-sm" data-act="drop" data-g="${p.index}">המילה הזו לא בשיר</button>`);
  return html`<div class="tr-box" data-box>
    <h4>${group.tokens === 0 ? "מילה שלא בשיר" : "מה המילה הנכונה?"}</h4>
    <div class="tr-box-heard">שמענו: <b>${heardText}</b> · הזמן נשמר: ${wordTime(words[0]!.start)}</div>
    ${inputs}
    <div class="tr-box-ok">
      ${group.tokens > 0 ? html`<button type="button" class="btn btn-primary btn-sm" data-act="ok" data-g="${p.index}">אישור (Enter)</button>` : null}
      <button type="button" class="btn btn-secondary btn-sm" data-play="${p.firstHeard}">${icon("play")} השמע</button>
    </div>
    ${useHeardBtn}
    ${buttons.length > 0 ? html`<div class="tr-box-more"><span>אם זה לא מילה אחת:</span>${buttons}</div>` : null}
  </div>`;
}

function groupHtml(r: Review, p: Placed, starts: number[]): SafeHtml {
  const { group, status } = p;
  const done = status === "fix" && p.accepted;
  const kind = done || status === "ok" ? "ok" : status === "fix" ? "bad" : "none";
  const words = r.heard.slice(p.firstHeard, p.firstHeard + group.heard);
  const tokens = r.tokens.slice(p.firstToken, p.firstToken + group.tokens);
  const heardText = words.map((w) => w.text).join(" ");
  const lyricText = tokens.map((t) => t.text).join(" ");
  let chips: SafeHtml;
  if (status === "missing") {
    chips = chip(lyricText, "לא נשמעה", null);
  } else if (done) {
    chips = html`${tokens.map((t, k) => chip(t.text, `${k >= group.heard ? "~" : ""}${wordTime(starts[p.firstToken + k]!)}`, p.index, k >= group.heard ? " est" : ""))}`;
  } else if (group.heard > 1 && status === "fix") {
    chips = html`<button type="button" class="tr-c tr-pair" data-open="${p.index}">${words.map((w, k) => html`${k > 0 ? html`<span class="tr-link">${icon("link")}</span>` : null}<span class="tr-p"><span>${w.text}</span><small>${wordTime(w.start)}</small></span>`)}</button>`;
  } else {
    chips = chip(heardText, wordTime(words[0]!.start), p.index);
  }
  let under: SafeHtml | null = null;
  if (status === "fix" && !done) {
    under = html`${tokens.map((t) => html`<button type="button" class="tr-sug" data-accept="${p.index}" title="קבלת המילה מהשיר">${t.text}</button>`)}`;
  } else if (done) {
    under = html`<div class="tr-was">${heardText}</div>`;
  } else if (status === "extra") {
    under = html`<div class="tr-note">לא נמצאה בשיר</div>`;
  } else if (status === "ok" && lyricText !== heardText) {
    under = html`<div class="tr-note">${lyricText}</div>`;
  }
  const undo = group.heard > 1 && status !== "ok" ? html`<button type="button" class="tr-undo" data-act="unjoin" data-g="${p.index}">פרק</button>` : null;
  return html`<div class="tr-w tr-${kind}${open === p.index ? " sel" : ""}">
    <div class="tr-chips">${chips}</div>${under}${undo}
    ${open === p.index ? boxHtml(r, p, starts) : null}
  </div>`;
}

function render(): void {
  if (!review) return;
  const r = review;
  const all = placed(r);
  const starts = tokenStarts(r);
  const verseOf = verseOfGroups(r);
  const body = $("tr-body");
  const scroll = body.scrollTop;
  const pending = all.filter((p) => p.status === "fix" && !p.accepted).length;
  const matching = all.filter((p) => p.status === "ok" || (p.status === "fix" && p.accepted)).length;
  $("tr-summary").innerHTML =
    html`${pending > 0 ? html`<span class="tr-pill tr-pill-fix">${pending} לתיקון</span>` : null}<span class="tr-pill tr-pill-ok">${matching} תואמות</span>`.value;

  const blocks: SafeHtml[] = [];
  for (let v = 0; v < studio.verses.length; v++) {
    const mine = all.filter((p) => verseOf[p.index] === v);
    if (mine.length === 0) continue;
    const todo = mine.filter((p) => p.status === "fix" && !p.accepted).length;
    blocks.push(html`<div class="tr-verse">
      <div class="tr-verse-head">
        <b>בית ${v + 1}</b>
        <span class="tr-spacer"></span>
        ${todo > 0 ? html`<span class="tr-pill tr-pill-fix">${todo} לתיקון</span>` : html`<span class="tr-pill tr-pill-ok">${icon("check")} תואם למילים</span>`}
      </div>
      <div class="tr-row">${mine.map((p) => groupHtml(r, p, starts))}</div>
    </div>`);
  }
  body.innerHTML = html`${blocks}`.value;
  body.scrollTop = scroll;
  placeBox(body);
}

/** Keeps the open box inside the dialog and puts the cursor in its first field */
function placeBox(body: HTMLElement): void {
  const box = body.querySelector<HTMLElement>("[data-box]");
  if (!box) return;
  const limits = body.getBoundingClientRect();
  if (box.getBoundingClientRect().left < limits.left + 4) {
    // It would stick out on the left: line its left edge up with the word instead
    box.style.insetInlineStart = "auto";
    box.style.insetInlineEnd = "-0.5rem";
  }
  box.scrollIntoView({ block: "nearest" });
  const input = box.querySelector<HTMLInputElement>("input");
  if (input) {
    input.focus();
    input.select();
  }
}

// ---------- Actions ----------

function playHeard(index: number): void {
  if (!review) return;
  const w = review.heard[index];
  const audio = $("studio-audio");
  if (!w || !audio.src) return;
  clearTimeout(playTimer);
  audio.currentTime = Math.max(0, w.start);
  void audio.play().catch(() => undefined);
  playTimer = setTimeout(() => audio.pause(), Math.max(900, (w.end - w.start + 0.5) * 1000));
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

function onKey(e: KeyboardEvent): void {
  const target = e.target as HTMLElement;
  if (!target.closest("[data-box]")) return;
  if (e.key === "Enter" && target instanceof HTMLInputElement) {
    e.preventDefault();
    if (open !== null) confirmBox(open);
  } else if (e.key === "Escape") {
    e.preventDefault();
    e.stopPropagation();
    open = null;
    render();
  }
}

function onClick(e: MouseEvent): void {
  if (!review) return;
  const target = e.target as HTMLElement;
  const el = target.closest<HTMLElement>("[data-open], [data-accept], [data-act], [data-play]");
  if (!el) {
    // A click anywhere else than the open box closes it
    if (open !== null && !target.closest("[data-box]")) {
      open = null;
      render();
    }
    return;
  }
  const d = el.dataset;
  if (d.play !== undefined) return playHeard(Number(d.play));
  if (d.open !== undefined) {
    const g = Number(d.open);
    open = open === g ? null : g;
  } else if (d.accept !== undefined) {
    acceptGroup(review, Number(d.accept));
    open = null;
  } else if (d.act !== undefined) {
    const g = Number(d.g);
    if (d.act === "ok") return confirmBox(g);
    if (d.act === "use-heard") {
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
