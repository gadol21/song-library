import { $, icon } from "./dom.ts";
import { SafeHtml, html, setHtml } from "./html.ts";
import { applyLyricsAuditChanges, formatAudioRange, formatVerseList, hasActionableAudit, originalVersesForChange } from "./lyrics-audit.ts";
import type { AuditChangeSelection } from "./lyrics-audit.ts";
import { studio } from "./state.ts";
import { scheduleSongSave } from "./studio-song.ts";
import { sendTimingFeedback } from "./telemetry.ts";
import { showToast } from "./toast.ts";
import type { LyricsAudit } from "./types.ts";
import { syncVersesFromLyrics } from "./verse-sync.ts";

// Minimalist review & approval modal for Gemini's audio-vs-lyrics audit.
// Never modifies lyrics until the user explicitly clicks "אשר ותזמן מחדש".
// Plays audio snippets directly from the singer recording (singer.mp3), not the karaoke track.

let selections: AuditChangeSelection[] = [];
let matchingExpanded = false;
let singerObjectUrl: string | null = null;
let playingIndex: number | null = null;
let playStopTimer: ReturnType<typeof setTimeout> | undefined;
let onApproveRetime: (() => Promise<void>) | null = null;
let onDialogClose: (() => void) | null = null;

function stopSingerSnippet(): void {
  clearTimeout(playStopTimer);
  playStopTimer = undefined;
  const audio = $("la-singer-audio");
  if (!audio.paused) audio.pause();
  playingIndex = null;
  updatePlayButtons();
}

function revokeSingerUrl(): void {
  if (singerObjectUrl) {
    URL.revokeObjectURL(singerObjectUrl);
    singerObjectUrl = null;
  }
}

function singerAudioSrc(): string | null {
  if (studio.singerFile) {
    if (!singerObjectUrl) singerObjectUrl = URL.createObjectURL(studio.singerFile);
    return singerObjectUrl;
  }
  if (studio.song?.id && studio.song.has_singer) {
    return `/api/songs/${encodeURIComponent(studio.song.id)}/singer`;
  }
  return null;
}

function updatePlayButtons(): void {
  document.querySelectorAll<HTMLButtonElement>("#la-body [data-la-play]").forEach((btn) => {
    const idx = Number(btn.dataset.laPlay);
    const isPlaying = playingIndex === idx;
    btn.classList.toggle("playing", isPlaying);
    const range = btn.dataset.laRange || "";
    btn.innerHTML = isPlaying ? `<span>⏹</span><span>עצור</span>` : `<span>▶</span><span>השמע זמר</span>${range ? `<span class="la-ltr">${range}</span>` : ""}`;
  });
}

function togglePlaySnippet(index: number): void {
  const pending = studio.pendingLyricsAudit;
  if (!pending) return;
  if (playingIndex === index) {
    stopSingerSnippet();
    return;
  }
  const change = pending.audit.changes[index];
  if (!change || change.approx_start == null) return;
  const src = singerAudioSrc();
  if (!src) {
    showToast("אין הקלטת זמר זמינה להשמעה", "error");
    return;
  }
  stopSingerSnippet();
  const audio = $("la-singer-audio");
  const start = Math.max(0, change.approx_start);
  const end = change.approx_end != null && change.approx_end > start ? change.approx_end : start + 15;
  const beginPlayback = () => {
    audio.currentTime = start;
    playingIndex = index;
    updatePlayButtons();
    void audio.play().catch(() => {
      stopSingerSnippet();
    });
    playStopTimer = setTimeout(() => stopSingerSnippet(), Math.max(1500, (end - start + 0.6) * 1000));
  };
  if (audio.dataset.loadedSrc !== src) {
    audio.dataset.loadedSrc = src;
    audio.src = src;
    audio.addEventListener("loadedmetadata", beginPlayback, { once: true });
    audio.load();
  } else {
    beginPlayback();
  }
}

function updateApproveButton(): void {
  const checkedCount = selections.filter((s) => s.checked).length;
  const btn = $("la-approve");
  btn.disabled = checkedCount === 0;
  btn.textContent = checkedCount > 1 ? `אשר ותזמן מחדש (${checkedCount} שינויים)` : checkedCount === 1 ? "אשר ותזמן מחדש (שינוי 1)" : "אשר ותזמן מחדש";
}

function renderMatchingSection(audit: LyricsAudit, sentTexts: readonly string[]): void {
  const toggle = $("la-matching-toggle");
  const list = $("la-matching-list");
  const count = audit.matching_verses.length;
  if (count === 0) {
    toggle.hidden = true;
    list.hidden = true;
    return;
  }
  const nums = formatVerseList(audit.matching_verses);
  const arrow = matchingExpanded ? "▴" : "▾";
  const label = matchingExpanded ? "הסתר" : "הצג";
  toggle.hidden = false;
  toggle.setAttribute("aria-expanded", String(matchingExpanded));
  setHtml(toggle, html`<span>✓ ${count} בתים תואמים במדויק (<span class="la-ltr">${nums}</span>)</span><span>${label} ${arrow}</span>`);
  list.hidden = !matchingExpanded;
  if (!matchingExpanded) return;
  const items: SafeHtml[] = audit.matching_verses.map((vNum) => {
    const raw = sentTexts[vNum - 1] ?? "";
    const firstLine = raw.split("\n")[0] ?? "";
    const preview = firstLine.length > 60 ? `${firstLine.slice(0, 59)}…` : firstLine;
    return html`<div class="la-matching-item"><strong>בית ${vNum}:</strong><span>${preview}</span></div>`;
  });
  setHtml(list, html`${items}`);
}

function renderAuditModal(): void {
  const pending = studio.pendingLyricsAudit;
  if (!pending) return;
  const { sentTexts, audit } = pending;

  const title = $("song-title").value.trim() || studio.song?.title || "";
  $("la-song-title").textContent = title ? `· ${title}` : "";
  setHtml($("la-summary-text"), html`<strong>סיכום AI:</strong> ${audit.summary_he || "זוהו הבדלים בין המילים הכתובות למה שמושר בהקלטה."}`);
  renderMatchingSection(audit, sentTexts);

  const canPlay = singerAudioSrc() !== null;
  const cards: SafeHtml[] = audit.changes.map((c, idx) => {
    const sel = selections[idx]!;
    const orig = originalVersesForChange(sentTexts, c);
    const range = formatAudioRange(c.approx_start, c.approx_end);
    const playBtn =
      canPlay && c.approx_start != null
        ? html`<button type="button" class="la-play-btn" data-la-play="${idx}" data-la-range="${range}"><span>▶</span><span>השמע זמר</span>${range ? html`<span class="la-ltr">${range}</span>` : null}</button>`
        : null;

    const oldCol =
      orig.length > 0 ? html`<div class="la-old-box">${orig.join("\n\n")}</div>` : html`<div class="la-empty-note">קטע שמושר בהקלטה ואינו מופיע במילים</div>`;

    const newCol =
      c.kind === "delete"
        ? html`<div class="la-delete-note">בתים אלה לא מושרים בהקלטה ויימחקו לאחר האישור.</div>`
        : html`<textarea class="la-new-textarea" data-la-edit="${idx}" rows="${Math.max(3, Math.min(8, sel.editedText.split("\n").length))}">${sel.editedText}</textarea>`;

    return html`
      <div class="la-card${sel.checked ? "" : " unchecked"}" data-la-card="${idx}">
        <div class="la-card-head">
          <label class="la-check-label">
            <input type="checkbox" data-la-check="${idx}" ${sel.checked ? "checked" : ""} />
            <span>${c.title_he}</span>
          </label>
          ${playBtn}
        </div>
        <div class="la-cols">
          <div class="la-col la-col-old">
            <div class="la-col-lbl la-col-lbl-old"><span>${c.kind === "insert" ? "במילים כרגע" : "כתוב כרגע (לא מושר)"}</span></div>
            ${oldCol}
          </div>
          <div class="la-col la-col-new">
            <div class="la-col-lbl la-col-lbl-new">
              <span>${c.kind === "delete" ? "פעולה מוצעת" : "מושר בהקלטה"}</span>
              ${c.kind === "delete" ? null : html`<span class="la-edit-hint">${icon("edit")} ניתן לעריכה</span>`}
            </div>
            ${newCol}
          </div>
        </div>
      </div>`;
  });

  setHtml($("la-body"), html`${cards}`);
  updatePlayButtons();
  updateApproveButton();
}

/** Opens the review modal for `studio.pendingLyricsAudit` (no-op if none or not actionable) */
export function openLyricsAuditModal(): void {
  const pending = studio.pendingLyricsAudit;
  if (!pending || !hasActionableAudit(pending.audit)) return;
  selections = pending.audit.changes.map((c) => ({
    checked: true,
    editedText: c.proposed_verses.join("\n\n"),
  }));
  matchingExpanded = false;
  stopSingerSnippet();
  renderAuditModal();
  $("lyrics-audit-modal").classList.add("active");
}

export function closeLyricsAuditModal(): void {
  const pending = studio.pendingLyricsAudit;
  if (pending && $("lyrics-audit-modal").classList.contains("active")) {
    sendTimingFeedback("lyrics_audit_decision", {
      decision: "dismissed",
      total_count: pending.audit.changes.length,
      overall_match: pending.audit.overall_match,
    });
  }
  stopSingerSnippet();
  revokeSingerUrl();
  const audio = $("la-singer-audio");
  audio.removeAttribute("src");
  delete audio.dataset.loadedSrc;
  $("lyrics-audit-modal").classList.remove("active");
  onDialogClose?.();
}

async function approveAndRetime(): Promise<void> {
  const pending = studio.pendingLyricsAudit;
  if (!pending) return;
  const nextVerses = applyLyricsAuditChanges(pending.sentTexts, pending.audit.changes, selections);
  if (nextVerses.length === 0) {
    showToast("לא ניתן להשאיר את השיר ללא מילים כלל", "error");
    return;
  }
  const selectedCount = selections.filter((s) => s.checked).length;
  const editedCount = selections.filter((s, i) => s.checked && s.editedText !== pending.audit.changes[i]?.proposed_verses.join("\n\n")).length;
  sendTimingFeedback("lyrics_audit_decision", {
    decision: "approved",
    selected_count: selectedCount,
    total_count: pending.audit.changes.length,
    edited_count: editedCount,
    overall_match: pending.audit.overall_match,
  });
  stopSingerSnippet();
  revokeSingerUrl();
  $("lyrics-audit-modal").classList.remove("active");
  studio.pendingLyricsAudit = null;

  $("song-raw-lyrics").value = nextVerses.join("\n\n");
  syncVersesFromLyrics();
  scheduleSongSave(true);
  if (onApproveRetime) {
    await onApproveRetime();
  }
}

export function setupLyricsAuditDialog(callbacks: { onApproveRetime: () => Promise<void>; onClose?: () => void }): void {
  onApproveRetime = callbacks.onApproveRetime;
  onDialogClose = callbacks.onClose ?? null;

  $("la-close").addEventListener("click", closeLyricsAuditModal);
  $("la-cancel").addEventListener("click", closeLyricsAuditModal);
  $("la-approve").addEventListener("click", () => void approveAndRetime());

  $("la-matching-toggle").addEventListener("click", () => {
    const pending = studio.pendingLyricsAudit;
    if (!pending) return;
    matchingExpanded = !matchingExpanded;
    renderMatchingSection(pending.audit, pending.sentTexts);
  });

  $("la-body").addEventListener("click", (e) => {
    const playBtn = (e.target as Element).closest<HTMLElement>("[data-la-play]");
    if (playBtn) {
      togglePlaySnippet(Number(playBtn.dataset.laPlay));
    }
  });

  $("la-body").addEventListener("change", (e) => {
    const cb = (e.target as Element).closest<HTMLInputElement>("[data-la-check]");
    if (!cb) return;
    const idx = Number(cb.dataset.laCheck);
    if (!selections[idx]) return;
    selections[idx]!.checked = cb.checked;
    const card = $("la-body").querySelector<HTMLElement>(`[data-la-card="${idx}"]`);
    card?.classList.toggle("unchecked", !cb.checked);
    updateApproveButton();
  });

  $("la-body").addEventListener("input", (e) => {
    const ta = (e.target as Element).closest<HTMLTextAreaElement>("[data-la-edit]");
    if (!ta) return;
    const idx = Number(ta.dataset.laEdit);
    if (!selections[idx]) return;
    selections[idx]!.editedText = ta.value;
  });

  document.addEventListener("keydown", (e) => {
    if (e.key === "Escape" && $("lyrics-audit-modal").classList.contains("active")) {
      closeLyricsAuditModal();
    }
  });
}
