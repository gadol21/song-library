import { $, icon } from "./dom.ts";
import { formatTime } from "./format.ts";
import { SafeHtml, html } from "./html.ts";
import { studio } from "./state.ts";
import { updateLivePreview } from "./studio-preview.ts";
import { renderVersesList } from "./studio-verses.ts";
import { showToast } from "./toast.ts";
import { acceptAll, acceptGroup, applyReview, editToken, giveToken, linkWithNext, placed, startReview, takeToken, unlinkAt } from "./transcript-review.ts";
import type { Placed, Review } from "./transcript-review.ts";
import { syncVersesFromLyrics } from "./verse-sync.ts";
import { firstUntimedVerseIndex } from "./verses.ts";

// The dialog that checks the transcript against the lyrics (the logic is in transcript-review.ts): the words that were
// heard are green when they are the lyrics' words and red when they are not, with the lyrics' word under them to accept,
// edit or regroup. The times never change.

let review: Review | null = null;
/** the lyric word being typed (index), if any */
let editing: number | null = null;
/** the transcript of the saved song, fetched once */
let fetched: { songId: string; data: unknown } | null = null;
/** the transcript the user has applied: its banner is not shown again */
let reviewed: unknown = null;
let playTimer: ReturnType<typeof setTimeout> | undefined;

/** The transcript of what is in the studio: the one just made, or the one stored with the song */
async function currentTranscript(): Promise<unknown> {
  if (studio.transcript) return studio.transcript;
  const song = studio.song;
  if (!song || !song.has_transcript) return null;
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
  const transcript = await currentTranscript();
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
  const open = () => void openTranscriptReview();
  $("btn-review-transcript").addEventListener("click", open);
  $("btn-banner-review").addEventListener("click", open);
  $("tr-close").addEventListener("click", closeDialog);
  $("tr-cancel").addEventListener("click", closeDialog);
  $("tr-apply").addEventListener("click", applyAndClose);
  $("tr-accept-all").addEventListener("click", () => {
    if (!review) return;
    acceptAll(review);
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
  const transcript = await currentTranscript();
  const next = transcript ? startReview(studio.verses, transcript) : null;
  if (!next || next.heard.length === 0) {
    showToast("אין תמלול לשיר הזה. הרץ קודם תזמון מילים אוטומטי.", "error");
    return;
  }
  review = next;
  editing = null;
  $("transcript-modal").classList.add("active");
  render();
}

function closeDialog(): void {
  $("transcript-modal").classList.remove("active");
  review = null;
  editing = null;
}

function applyAndClose(): void {
  if (!review) return;
  reviewed = studio.transcript;
  const changed = applyReview(studio.verses, review);
  if (changed.length > 0) {
    // The lyrics box is the source of truth; set it to the corrected text (no input event, so nothing is re-split)
    $("song-raw-lyrics").value = studio.verses.map((v) => v.text).join("\n\n");
  }
  studio.nextUntimedIndex = firstUntimedVerseIndex(studio.verses);
  renderVersesList();
  updateLivePreview($("studio-audio").currentTime);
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

function groupHtml(r: Review, p: Placed): SafeHtml {
  const { group, status } = p;
  const cls = status === "fix" && p.accepted ? "done" : status;
  const words = r.heard.slice(p.firstHeard, p.firstHeard + group.heard);
  const chips = words.map((w, k) => {
    const chip = html`<button type="button" class="tr-chip" data-play="${p.firstHeard + k}"><span>${w.text}</span><small>${wordTime(w.start)}</small></button>`;
    const cut =
      k < words.length - 1
        ? html`<button type="button" class="tr-lk on" data-unlink="${p.index}:${k + 1}" title="פירוק הקבוצה">${icon("link")}</button>`
        : null;
    return html`${chip}${cut}`;
  });
  const heardPart = group.heard === 0 ? html`<span class="tr-chip"><span>—</span><small>לא נשמע</small></span>` : html`${chips}`;
  const tokenIndexes = Array.from({ length: group.tokens }, (_, k) => p.firstToken + k);
  const slots =
    group.tokens === 0
      ? html`<span class="tr-none">לא בשיר</span>`
      : html`${tokenIndexes.map((ti) =>
          editing === ti
            ? html`<input class="tr-input" dir="rtl" data-input="${ti}" value="${r.tokens[ti]!.text}" />`
            : html`<span class="tr-slot"><span>${r.tokens[ti]!.text}</span><button type="button" class="tr-mini" data-edit="${ti}" title="עריכת המילה">✎</button></span>`,
        )}`;
  const controls =
    status === "ok" || group.heard === 0
      ? null
      : html`<button type="button" class="tr-mini" data-take="${p.index}" title="הקבוצה שווה מילה נוספת מהשיר">+</button><button type="button" class="tr-mini" data-give="${p.index}" title="הקבוצה שווה מילה אחת פחות">−</button>${
          status === "fix" && !p.accepted
            ? html`<button type="button" class="tr-mini" data-accept="${p.index}" title="קבלת ההצעה">${icon("check")}</button>`
            : null
        }`;
  const was = status === "fix" && p.accepted ? html`<div class="tr-was">${words.map((w) => w.text).join(" ")}</div>` : null;
  return html`<div class="tr-group tr-${cls}${group.heard > 1 ? " is-merged" : ""}">
    <div class="tr-heard">${heardPart}</div>
    <div class="tr-slots">${slots}${controls}</div>
    ${was}
  </div>`;
}

function render(): void {
  if (!review) return;
  const r = review;
  const all = placed(r);
  const verseOf = verseOfGroups(r);
  const body = $("tr-body");
  const scroll = body.scrollTop;
  const pending = all.filter((p) => p.status === "fix" && !p.accepted).length;
  const matching = all.filter((p) => p.status === "ok" || (p.status === "fix" && p.accepted)).length;
  $("tr-summary").innerHTML =
    html`${pending > 0 ? html`<span class="tr-pill tr-pill-fix">${pending} לתיקון</span>` : null}<span class="tr-pill tr-pill-ok">${matching} תואמות</span>`.value;

  const verseCount = studio.verses.length;
  const blocks: SafeHtml[] = [];
  for (let v = 0; v < verseCount; v++) {
    const mine = all.filter((p) => verseOf[p.index] === v);
    if (mine.length === 0) continue;
    const todo = mine.filter((p) => p.status === "fix" && !p.accepted).length;
    const parts: SafeHtml[] = [];
    mine.forEach((p, k) => {
      parts.push(groupHtml(r, p));
      const next = mine[k + 1];
      if (next && p.group.heard > 0 && next.group.heard > 0) {
        parts.push(html`<button type="button" class="tr-lk" data-link="${p.index}" title="חיבור שתי המילים האלה לקבוצה אחת">${icon("link")}</button>`);
      }
    });
    blocks.push(html`<div class="tr-verse">
      <div class="tr-verse-head">
        <b>בית ${v + 1}</b>
        <span class="tr-spacer"></span>
        ${todo > 0 ? html`<span class="tr-pill tr-pill-fix">${todo} לתיקון</span><button type="button" class="btn btn-sm btn-secondary" data-accept-verse="${v}">קבל את כל ההצעות בבית</button>` : html`<span class="tr-pill tr-pill-ok">${icon("check")} תואם למילים</span>`}
      </div>
      <div class="tr-row">${parts}</div>
    </div>`);
  }
  body.innerHTML = html`${blocks}`.value;
  body.scrollTop = scroll;
  const input = body.querySelector<HTMLInputElement>("input[data-input]");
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

function groupOfToken(r: Review, token: number): number {
  return placed(r).findIndex((p) => token >= p.firstToken && token < p.firstToken + p.group.tokens);
}

function commitInput(input: HTMLInputElement): void {
  if (!review) return;
  const token = Number(input.dataset.input);
  editToken(review, token, input.value);
  const g = groupOfToken(review, token);
  if (g >= 0) acceptGroup(review, g);
  editing = null;
  render();
}

function onKey(e: KeyboardEvent): void {
  const input = (e.target as HTMLElement).closest<HTMLInputElement>("input[data-input]");
  if (!input) return;
  if (e.key === "Enter") {
    e.preventDefault();
    commitInput(input);
  } else if (e.key === "Escape") {
    e.preventDefault();
    e.stopPropagation();
    editing = null;
    render();
  }
}

function onClick(e: MouseEvent): void {
  if (!review) return;
  const el = (e.target as HTMLElement).closest<HTMLElement>(
    "[data-play], [data-accept], [data-edit], [data-take], [data-give], [data-link], [data-unlink], [data-accept-verse]",
  );
  if (!el) return;
  const d = el.dataset;
  if (d.play !== undefined) return playHeard(Number(d.play));
  if (d.edit !== undefined) editing = Number(d.edit);
  else if (d.accept !== undefined) acceptGroup(review, Number(d.accept));
  else if (d.take !== undefined) takeToken(review, Number(d.take));
  else if (d.give !== undefined) giveToken(review, Number(d.give));
  else if (d.link !== undefined) linkWithNext(review, Number(d.link));
  else if (d.unlink !== undefined) {
    const [g, after] = d.unlink.split(":").map(Number);
    unlinkAt(review, g!, after!);
  } else if (d.acceptVerse !== undefined) acceptAll(review, Number(d.acceptVerse));
  render();
}
