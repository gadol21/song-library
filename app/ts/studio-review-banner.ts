// Compact single-line Studio AI Review Banner + full Details / Escalation / Lyrics Diff / Retry modal dialog.
import { cancelJob, errorDetail, pollJob } from "./api.ts";
import { DEFAULT_MAX_AGENT_TURNS, agentStepStatusClass, aiReviewBadgeMeta, formatPrepCost } from "./ai-prepare.ts";
import { countRemainingBatchReviews, findNextBatchReviewRow } from "./batch-prepare.ts";
import { getActiveBatchSnapshot, openBatchPreparationTab, openBatchSongInStudio, refreshActiveBatchNow } from "./batch-prepare-view.ts";
import { $, icon } from "./dom.ts";
import { SafeHtml, html, setHtml } from "./html.ts";
import { loadSongs } from "./library.ts";
import { computeLyricsDiff } from "./lyrics-diff.ts";
import { switchTab } from "./navigation.ts";
import { app, studio } from "./state.ts";
import { flushPendingPitch } from "./studio-pitch.ts";
import { flushSongSave, loadSongIntoStudio, resetStudio } from "./studio-song.ts";
import { sendTelemetryEvent } from "./telemetry.ts";
import { showToast } from "./toast.ts";
import type { AgentSessionPayload, AiPrepResult, BatchRowSnapshot, Song } from "./types.ts";

let currentSession: AgentSessionPayload | null = null;
let loadedSongId: string | null = null;
let retryJobId: string | null = null;
let retryBusy = false;
let retryLiveText = "";
let reviewOpenedAt = 0;
let modalWired = false;

function batchReviewContext(songId: string): {
  inBatch: boolean;
  nextRow: BatchRowSnapshot | null;
  remaining: number;
  stillRunning: number;
} {
  const batch = getActiveBatchSnapshot();
  if (!batch) return { inBatch: false, nextRow: null, remaining: 0, stillRunning: 0 };
  const inBatch = batch.rows.some((r) => r.song_id === songId);
  if (!inBatch) return { inBatch: false, nextRow: null, remaining: 0, stillRunning: 0 };
  return {
    inBatch: true,
    nextRow: findNextBatchReviewRow(batch, songId),
    remaining: countRemainingBatchReviews(batch, songId),
    stillRunning: batch.counts.in_progress + batch.counts.queued,
  };
}

function renderLyricsDiffHtml(initialLyrics: string | null, currentLyrics: string): SafeHtml {
  if (!initialLyrics) return html``;
  const diff = computeLyricsDiff(initialLyrics, currentLyrics);
  if (!diff.changed) {
    return html`<p class="ai-review-muted">המילים לא שונו מהגרסה המקורית.</p>`;
  }
  return html`
    <div class="ai-review-diff">
      <div class="ai-review-diff-head">
        <strong>שינויים במילים</strong>
        <span class="ai-review-diff-stats" dir="ltr">+${diff.addedLines} / -${diff.removedLines}</span>
      </div>
      <div class="ai-review-diff-body" dir="auto">
        ${diff.lines.map(
          (line) =>
            html`<div class="ai-diff-line is-${line.kind}"><span class="ai-diff-sign">${line.kind === "add" ? "+" : line.kind === "del" ? "−" : " "}</span><span>${line.text || "\u00a0"}</span></div>`,
        )}
      </div>
    </div>
  `;
}

function wireModalShell(): void {
  if (modalWired) return;
  modalWired = true;
  const modal = $("ai-review-modal");
  const close = () => modal.classList.remove("active");
  $("ai-review-modal-close").addEventListener("click", close);
  $("btn-ai-review-modal-cancel").addEventListener("click", close);
  modal.addEventListener("click", (e) => {
    if (e.target === modal) close();
  });
  document.addEventListener("keydown", (e) => {
    if (e.key === "Escape" && modal.classList.contains("active")) close();
  });
  $("btn-ai-review-modal-approve").addEventListener("click", () => {
    const song = studio.song;
    const inBatch = song ? batchReviewContext(song.id).inBatch : false;
    void approveCurrentSong(inBatch);
  });
}

function closeReviewModal(): void {
  $("ai-review-modal").classList.remove("active");
}

function renderReviewModal(): void {
  wireModalShell();
  const song = studio.song;
  const badge = song ? aiReviewBadgeMeta(song) : null;
  if (!song || !badge) {
    closeReviewModal();
    return;
  }

  const sess = currentSession?.song_id === song.id ? currentSession : null;
  const summary = sess?.summary_he || song.ai_review_summary || badge.tooltip;
  const issues = sess?.issues_he ?? [];
  const suggestedActions = sess?.suggested_user_actions_he ?? [];
  const notes = sess?.notes_for_reviewer_he ?? [];
  const log = sess?.action_log ?? [];
  const triedVideos = sess?.tried_videos ?? [];
  const costStr = formatPrepCost(sess?.cost?.total_usd);
  const roundLabel = sess && sess.round_number > 1 ? `סבב ${sess.round_number}` : sess?.has_history ? "סבב 1" : "";
  const currentLyrics = $("song-raw-lyrics").value || song.verses.map((v) => v.text).join("\n\n");

  const titleEl = $("ai-review-modal-title");
  setHtml(
    titleEl,
    html`${icon(badge.iconName)}<span>${badge.status === "needs_attention" ? "שיר הדורש טיפול — פירוט ותיקון" : "פירוט הכנת AI ותיקון חוזר"}</span>`,
  );
  const subParts = [song.title, song.artist].filter(Boolean);
  $("ai-review-modal-subtitle").textContent = subParts.join(" — ");

  const modalApproveBtn = $("btn-ai-review-modal-approve");
  modalApproveBtn.disabled = retryBusy;

  const existingGuidance = (document.getElementById("ai-retry-guidance") as HTMLInputElement | null)?.value ?? "";
  const inBatch = batchReviewContext(song.id).inBatch;

  setHtml(
    $("ai-review-modal-body"),
    html`
      <div class="ai-review-modal-meta">
        <span class="review-badge ${badge.cssClass}">${icon(badge.iconName)}<span>${badge.label}</span></span>
        ${roundLabel ? html`<span class="chip">${roundLabel}</span>` : ""}
        ${costStr ? html`<span class="chip" dir="ltr" title="עלות מצטברת של ההכנה">${costStr}</span>` : ""}
      </div>

      <p class="ai-review-modal-summary" dir="auto">${summary}</p>

      ${
        issues.length || suggestedActions.length
          ? html`
            <div class="ai-review-escalation">
              ${
                issues.length
                  ? html`<div class="ai-review-list"><strong>בעיות שהסוכן לא פתר לבד:</strong><ul>${issues.map((x) => html`<li>${x}</li>`)}</ul></div>`
                  : ""
              }
              ${
                suggestedActions.length
                  ? html`<div class="ai-review-list"><strong>המלצות לתיקון:</strong><ul>${suggestedActions.map((x) => html`<li>${x}</li>`)}</ul></div>`
                  : ""
              }
            </div>`
          : ""
      }

      ${
        notes.length
          ? html`<div class="ai-review-notes-box ai-review-list"><strong>הערות לבדיקה:</strong><ul>${notes.map((n) => html`<li>${n}</li>`)}</ul></div>`
          : ""
      }

      <div class="ai-review-retry-box">
        <label class="form-label" for="ai-retry-guidance"
          >${
            inBatch
              ? "הרצה חוזרת עם הנחיה לסוכן (תרוץ ברקע בלוח ההכנה — הסוכן זוכר את השיחה הקודמת ורואה כל עריכה ידנית שביצעת)"
              : "הרצה חוזרת עם הנחיה לסוכן (הסוכן זוכר את השיחה הקודמת ורואה כל עריכה ידנית שביצעת)"
          }</label
        >
        <div class="ai-review-retry-row">
          <input
            type="text"
            id="ai-retry-guidance"
            class="ai-retry-input"
            value="${existingGuidance}"
            placeholder="למשל: נסה גרסת אולפן ולא הופעה חיה / חתוך את ההקדמה..."
            ${retryBusy ? "disabled" : ""}
          />
          <button
            type="button"
            class="btn btn-secondary btn-sm"
            id="btn-ai-retry-song"
            title="${inBatch ? "הפעל סוכן ברקע וחזור ללוח ההכנה" : "הרץ את הסוכן שוב עם ההנחיה"}"
            ${retryBusy ? "disabled" : ""}
          >
            ${icon("sync")}<span>${retryBusy ? (inBatch ? "שולח לרשימה..." : "מריץ סוכן...") : "הרץ סוכן שוב"}</span>
          </button>
          ${retryBusy && !inBatch ? html`<button type="button" class="btn btn-ghost btn-sm" id="btn-ai-retry-cancel">עצור</button>` : ""}
        </div>
        <div id="ai-retry-live-status" class="ai-retry-live-status" ${retryBusy ? "" : "hidden"}>${retryLiveText}</div>
      </div>

      ${renderLyricsDiffHtml(sess?.initial_lyrics ?? null, currentLyrics)}

      ${
        log.length
          ? html`
            <div class="ai-review-log-wrap">
              <strong>מה הסוכן ביצע (${log.length} פעולות):</strong>
              <ul class="ai-prep-log">
                ${log.map(
                  (entry) =>
                    html`<li class="ai-prep-step ${agentStepStatusClass(entry.status)}">
                      <span class="ai-prep-step-round">סבב ${entry.round}</span>
                      <span dir="auto">${entry.summary_he}</span>
                    </li>`,
                )}
              </ul>
            </div>`
          : ""
      }

      ${
        triedVideos.length
          ? html`
            <div class="ai-review-tried">
              <strong>סרטונים שנפסלו:</strong>
              <ul>
                ${triedVideos.map((v) => html`<li><a href="${v.url}" target="_blank" rel="noopener" dir="auto">${v.title}</a> — <span>${v.reason_he}</span></li>`)}
              </ul>
            </div>`
          : ""
      }
    `,
  );

  const retryBtn = document.getElementById("btn-ai-retry-song");
  const retryInput = document.getElementById("ai-retry-guidance") as HTMLInputElement | null;
  retryBtn?.addEventListener("click", () => void retryCurrentSong(retryInput?.value.trim() || ""));
  retryInput?.addEventListener("keydown", (e) => {
    if (e.key === "Enter") {
      e.preventDefault();
      void retryCurrentSong(retryInput.value.trim());
    }
  });
  document.getElementById("btn-ai-retry-cancel")?.addEventListener("click", () => {
    if (retryJobId) void cancelJob(retryJobId);
  });
}

function openReviewModal(): void {
  renderReviewModal();
  $("ai-review-modal").classList.add("active");
}

function renderBanner(): void {
  const banner = $("studio-ai-review-banner");
  const song = studio.song;
  const badge = song ? aiReviewBadgeMeta(song) : null;
  if (!song || !badge) {
    banner.hidden = true;
    setHtml(banner, html``);
    closeReviewModal();
    return;
  }

  const sess = currentSession?.song_id === song.id ? currentSession : null;
  const summary = sess?.summary_he || song.ai_review_summary || badge.tooltip;
  const costStr = formatPrepCost(sess?.cost?.total_usd);
  const roundLabel = sess && sess.round_number > 1 ? `סבב ${sess.round_number}` : "";
  const isAttention = badge.status === "needs_attention";
  const detailsBtnLabel = retryBusy ? "מעבד..." : isAttention ? "פירוט הבעיות ותיקון" : "פרטים ותיקון חוזר";
  const batchCtx = batchReviewContext(song.id);

  banner.hidden = false;
  banner.className = `studio-ai-review-banner ${isAttention ? "is-attention" : "is-pending"}`;

  setHtml(
    banner,
    html`
      <div class="ai-review-bar">
        <div class="ai-review-headline">
          <span class="review-badge ${badge.cssClass}">${icon(badge.iconName)}<span>${badge.label}</span></span>
          ${roundLabel ? html`<span class="chip">${roundLabel}</span>` : ""}
          ${costStr ? html`<span class="chip" dir="ltr" title="עלות מצטברת של ההכנה">${costStr}</span>` : ""}
          <span class="ai-review-summary" dir="auto" title="${retryBusy ? retryLiveText : summary}">${retryBusy ? retryLiveText : summary}</span>
        </div>
        <div class="ai-review-top-actions">
          <button
            type="button"
            class="btn btn-sm ${isAttention ? "btn-ai-attention-trigger" : "btn-secondary"}"
            id="btn-ai-review-details"
          >
            ${icon(isAttention ? "alert" : "sliders")}<span>${detailsBtnLabel}</span>
          </button>
          ${
            batchCtx.inBatch
              ? batchCtx.nextRow
                ? html`
                  <button type="button" class="btn btn-secondary btn-sm" id="btn-ai-approve-song" ${retryBusy ? "disabled" : ""}>
                    ${icon("check-circle")}<span>אשר שיר</span>
                  </button>
                  <button
                    type="button"
                    class="btn btn-primary btn-sm"
                    id="btn-ai-approve-next"
                    title="אשר שיר זה ועבור לבדיקת &quot;${batchCtx.nextRow.title}&quot;"
                    ${retryBusy ? "disabled" : ""}
                  >
                    ${icon("check-circle")}<span>אשר ועבור לבא בתור (${batchCtx.remaining})</span>
                  </button>
                `
                : html`
                  <button
                    type="button"
                    class="btn btn-primary btn-sm"
                    id="btn-ai-approve-next"
                    title="${batchCtx.stillRunning > 0 ? "אשר שיר זה וחזור ללוח ההכנה להמשך מעקב" : "אשר שיר זה וחזור ללוח ההכנה"}"
                    ${retryBusy ? "disabled" : ""}
                  >
                    ${icon("check-circle")}<span>אשר וחזור ללוח ההכנה</span>
                  </button>
                `
              : html`
                <button type="button" class="btn btn-primary btn-sm" id="btn-ai-approve-song" ${retryBusy ? "disabled" : ""}>
                  ${icon("check-circle")}<span>אשר שיר</span>
                </button>
              `
          }
        </div>
      </div>
    `,
  );

  document.getElementById("btn-ai-review-details")?.addEventListener("click", openReviewModal);
  document.getElementById("btn-ai-approve-song")?.addEventListener("click", () => void approveCurrentSong(false));
  document.getElementById("btn-ai-approve-next")?.addEventListener("click", () => void approveCurrentSong(true));

  if ($("ai-review-modal").classList.contains("active")) {
    renderReviewModal();
  }
}

/** Re-renders banner action buttons when background batch progress adds/removes reviewable songs. */
export function refreshStudioReviewBannerActions(): void {
  if (app.activeTab === "studio" && studio.song?.ai_review_status) {
    renderBanner();
  }
}

async function approveCurrentSong(advanceInBatch = false): Promise<void> {
  const song = studio.song;
  if (!song) return;
  const approveBtn = document.getElementById("btn-ai-approve-song") as HTMLButtonElement | null;
  const approveNextBtn = document.getElementById("btn-ai-approve-next") as HTMLButtonElement | null;
  const modalApproveBtn = $("btn-ai-review-modal-approve");
  if (approveBtn) approveBtn.disabled = true;
  if (approveNextBtn) approveNextBtn.disabled = true;
  modalApproveBtn.disabled = true;
  try {
    await flushSongSave();
    const res = await fetch(`/api/songs/${encodeURIComponent(song.id)}/approve-review`, { method: "POST" });
    if (!res.ok) throw new Error(await errorDetail(res, "אישור השיר נכשל"));
    const data: { song: Song } = await res.json();
    sendTelemetryEvent({
      event_type: "agent_review_approved",
      attempt_id: currentSession?.last_run_id ?? undefined,
      song_id: song.id,
      title: song.title,
      artist: song.artist,
      duration_sec: reviewOpenedAt > 0 ? (Date.now() - reviewOpenedAt) / 1000 : undefined,
      detail: {
        previous_status: song.ai_review_status,
        retry_rounds: currentSession?.round_number ?? 1,
        advanced_next: advanceInBatch,
      },
    });
    studio.song = data.song;
    currentSession = null;
    loadedSongId = null;
    closeReviewModal();
    renderBanner();
    await loadSongs();
    const updatedBatch = await refreshActiveBatchNow();

    if (advanceInBatch) {
      const next = findNextBatchReviewRow(updatedBatch, song.id);
      if (next?.song_id) {
        showToast(`השיר "${song.title}" אושר — עובר אל "${next.title}"`, "success", "studio-nav");
        await openBatchSongInStudio(next.song_id, { silent: true });
        return;
      }
      const stillRunning = (updatedBatch?.counts.in_progress ?? 0) + (updatedBatch?.counts.queued ?? 0);
      showToast(
        stillRunning > 0
          ? `השיר "${song.title}" אושר — חוזר ללוח ההכנה (${stillRunning} שירים עדיין בעבודה)`
          : `השיר "${song.title}" אושר — כל השירים ברשימה נבדקו!`,
        "success",
        "studio-nav",
      );
      switchTab("batch");
      return;
    }

    showToast(`השיר "${song.title}" אושר ומוכן לשימוש`, "success", "studio-nav");
  } catch (err) {
    showToast(err instanceof Error && err.message ? err.message : "אישור השיר נכשל", "error");
    if (approveBtn) approveBtn.disabled = false;
    if (approveNextBtn) approveNextBtn.disabled = false;
    modalApproveBtn.disabled = false;
  }
}

async function retryCurrentSong(guidance: string): Promise<void> {
  const song = studio.song;
  if (!song || retryBusy) return;
  const inBatch = batchReviewContext(song.id).inBatch;
  retryBusy = true;
  retryLiveText = inBatch ? "שומר שינויים ידניים ושולח לסוכן ברקע..." : "שומר שינויים ידניים וממשיך עם הסוכן...";
  renderBanner();

  try {
    // Flush any manual Studio edits first so the server detects exact State Delta
    await flushPendingPitch();
    await flushSongSave();
    const form = new FormData();
    if (guidance) form.append("guidance", guidance);

    const res = await fetch(`/api/ai/prepare-song/${encodeURIComponent(song.id)}/retry`, {
      method: "POST",
      body: form,
    });
    if (!res.ok) throw new Error(await errorDetail(res, "לא ניתן להריץ את הסוכן מחדש"));
    const { job_id }: { job_id: string } = await res.json();
    retryJobId = job_id;

    sendTelemetryEvent({
      event_type: "agent_review_retried",
      attempt_id: currentSession?.last_run_id ?? undefined,
      song_id: song.id,
      title: song.title,
      artist: song.artist,
      detail: { had_guidance: !!guidance, round: (currentSession?.round_number ?? 1) + 1 },
    });

    if (inBatch) {
      await refreshActiveBatchNow();
      resetStudio();
      openBatchPreparationTab(true);
      showToast(`הסוכן ממשיך לעבוד על "${song.title}" ברקע`, "info", "studio-nav");
      return;
    }

    const resultRes = await pollJob(job_id, {
      errorFallback: "ההרצה החוזרת נכשלה",
      resultErrorFallback: "לא ניתן לקרוא את תוצאת ההרצה",
      onStatus: (status) => {
        const d = status.detail || {};
        const turnInfo = d.turn && d.turn > 0 ? ` · צעד ${d.turn}/${d.max_turns || DEFAULT_MAX_AGENT_TURNS}` : "";
        retryLiveText = `${status.cancelling ? "עוצר..." : status.stage || "מעבד..."}${turnInfo}`;
        const liveEl = document.getElementById("ai-retry-live-status");
        if (liveEl) liveEl.textContent = retryLiveText;
        const summaryEl = document.querySelector<HTMLElement>("#studio-ai-review-banner .ai-review-summary");
        if (summaryEl) summaryEl.textContent = retryLiveText;
      },
    });
    const result: AiPrepResult = await resultRes.json();
    retryBusy = false;
    retryJobId = null;
    retryLiveText = "";
    closeReviewModal();
    await loadSongs();
    void refreshActiveBatchNow();
    const refreshed = app.songs.find((s) => s.id === result.song_id) ?? result.song;
    loadSongIntoStudio(refreshed, { returnTab: studio.returnTab });
    showToast(
      result.review_status === "needs_attention" ? "הסוכן סיים — עדיין נדרש טיפול" : "הסוכן עדכן את השיר — מוכן לבדיקה",
      result.review_status === "needs_attention" ? "info" : "success",
    );
  } catch (err) {
    retryBusy = false;
    retryJobId = null;
    retryLiveText = "";
    renderBanner();
    showToast(err instanceof Error && err.message ? err.message : "ההרצה החוזרת נכשלה", "error");
  }
}

/** Fetches the in-memory session (if present) and refreshes the Studio AI Review Banner. */
export async function refreshStudioReviewBanner(force = false): Promise<void> {
  const song = studio.song;
  if (!song || !song.ai_review_status) {
    currentSession = null;
    loadedSongId = null;
    renderBanner();
    return;
  }
  if (!force && loadedSongId === song.id && currentSession?.song_id === song.id) {
    renderBanner();
    return;
  }
  loadedSongId = song.id;
  reviewOpenedAt = Date.now();
  renderBanner();
  try {
    const res = await fetch(`/api/songs/${encodeURIComponent(song.id)}/agent-session`);
    if (res.ok && studio.song?.id === song.id) {
      currentSession = (await res.json()) as AgentSessionPayload;
      renderBanner();
    }
  } catch {
    // Banner still renders song.ai_review_status + song.ai_review_summary cleanly
  }
}

export function clearStudioReviewBanner(): void {
  currentSession = null;
  loadedSongId = null;
  retryBusy = false;
  retryJobId = null;
  retryLiveText = "";
  closeReviewModal();
  setHtml($("ai-review-modal-body"), html``);
  renderBanner();
}
