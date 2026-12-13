// Standalone "הוספת שיר עם AI" (Add Song with AI) dialog + concurrent background job tracker
// with stacked, clickable, dismissible completion popups (Phase 1 single-song flow; Phase 2 batch
// uses a central status dashboard instead of per-song completion popups).
import { errorDetail, sleep } from "./api.ts";
import { canStartAiPrepare, findDuplicateSong, formatPrepCost, formatRunningBackgroundPill } from "./ai-prepare.ts";
import { clearAiPrepArtistSuggestions } from "./artist-picker.ts";
import { $, icon } from "./dom.ts";
import { formatClock } from "./format.ts";
import { SafeHtml, html, setHtml } from "./html.ts";
import { loadSongs } from "./library.ts";
import { app } from "./state.ts";
import { findVersion } from "./studio-ai.ts";
import { showSourceTab } from "./studio-audio.ts";
import { flushPendingPitch } from "./studio-pitch.ts";
import { flushSongSave, loadSongIntoStudio } from "./studio-song.ts";
import { syncFilePicker } from "./studio.ts";
import type { AgentStepEntry, AiPrepResult, JobStatus, Song } from "./types.ts";

interface ActivePrepJob {
  jobId: string;
  title: string;
  artist: string;
  startedAt: number;
  lastStatus: Partial<JobStatus>;
}

const activeJobs = new Map<string, ActivePrepJob>();
let viewedJobId: string | null = null;
let viewedResult: AiPrepResult | null = null;

function isModalOpen(): boolean {
  return $("ai-prepare-modal").classList.contains("active");
}

function showPane(pane: "start" | "progress" | "result"): void {
  $("ai-prep-start").hidden = pane !== "start";
  $("ai-prep-progress").hidden = pane !== "progress";
  $("ai-prep-result").hidden = pane !== "result";
}

function showError(message: string): void {
  const el = $("ai-prep-error");
  el.textContent = message;
  el.hidden = !message;
}

function selectedAudioMode(): "singer_only" | "two_versions" {
  const checked = document.querySelector<HTMLInputElement>('input[name="ai-prep-audio-mode"]:checked');
  return checked?.value === "two_versions" ? "two_versions" : "singer_only";
}

function hasPinnedKaraoke(): boolean {
  const url = $("ai-prep-karaoke-url").value.trim();
  const file = $("ai-prep-karaoke-file").files?.[0];
  return !!url || !!file;
}

function updateSourceStatus(kind: "karaoke" | "singer"): void {
  const fileInput = $(kind === "karaoke" ? "ai-prep-karaoke-file" : "ai-prep-singer-file");
  const urlInput = $(kind === "karaoke" ? "ai-prep-karaoke-url" : "ai-prep-singer-url");
  const statusEl = $(kind === "karaoke" ? "ai-prep-karaoke-status" : "ai-prep-singer-status");
  const clearBtn = $(kind === "karaoke" ? "btn-ai-prep-karaoke-clear" : "btn-ai-prep-singer-clear");

  const file = fileInput.files?.[0];
  const url = urlInput.value.trim();
  if (file) {
    statusEl.textContent = `קובץ: ${file.name}`;
    statusEl.className = "source-status ok";
    clearBtn.hidden = false;
  } else if (url) {
    const pickedTitle = urlInput.dataset.pickedTitle?.trim();
    statusEl.textContent = pickedTitle ? `יוטיוב: ${pickedTitle}` : "קישור יוטיוב";
    statusEl.className = "source-status ok";
    clearBtn.hidden = false;
  } else {
    statusEl.textContent = "";
    statusEl.className = "source-status";
    clearBtn.hidden = true;
  }
}

function clearSource(kind: "karaoke" | "singer"): void {
  const fileInput = $(kind === "karaoke" ? "ai-prep-karaoke-file" : "ai-prep-singer-file");
  const urlInput = $(kind === "karaoke" ? "ai-prep-karaoke-url" : "ai-prep-singer-url");
  const reqInput = $(kind === "karaoke" ? "ai-prep-karaoke-request" : "ai-prep-singer-request");
  fileInput.value = "";
  syncFilePicker(fileInput);
  urlInput.value = "";
  delete urlInput.dataset.pickedTitle;
  reqInput.value = "";
  syncFormState();
}

function syncFormState(): void {
  const title = $("ai-prep-title").value;
  const artist = $("ai-prep-artist").value;
  const ready = canStartAiPrepare(title, artist);
  $("btn-ai-prep-start").disabled = !ready;

  $("btn-ai-prep-find-karaoke").disabled = !ready;
  $("ai-prep-karaoke-hint").hidden = ready;
  $("btn-ai-prep-find-singer").disabled = !ready;
  $("ai-prep-singer-hint").hidden = ready;

  updateSourceStatus("karaoke");
  updateSourceStatus("singer");

  const pinnedK = hasPinnedKaraoke();
  $("ai-prep-mode-lock-note").hidden = !pinnedK;
  for (const r of document.querySelectorAll<HTMLInputElement>('input[name="ai-prep-audio-mode"]')) {
    r.disabled = pinnedK;
    if (pinnedK && r.value === "two_versions") r.checked = true;
  }

  const dup = findDuplicateSong(app.songs, title, artist);
  const dupBox = $("ai-prep-duplicate");
  if (dup) {
    dupBox.hidden = false;
    setHtml(
      dupBox,
      html`${icon("alert")}<span>השיר <strong>${dup.title}</strong> מאת ${dup.artist || ""} כבר קיים בספרייה. אפשר לפתוח אותו או להמשיך וליצור גרסה נוספת.</span><button type="button" class="btn btn-secondary btn-sm" data-open-dup="${dup.id}">פתח שיר קיים</button>`,
    );
  } else {
    dupBox.hidden = true;
    setHtml(dupBox, html``);
  }
}

function resetForm(): void {
  $("ai-prep-title").value = "";
  $("ai-prep-artist").value = "";
  for (const kind of ["karaoke", "singer"] as const) {
    const fileInput = $(kind === "karaoke" ? "ai-prep-karaoke-file" : "ai-prep-singer-file");
    const urlInput = $(kind === "karaoke" ? "ai-prep-karaoke-url" : "ai-prep-singer-url");
    const reqInput = $(kind === "karaoke" ? "ai-prep-karaoke-request" : "ai-prep-singer-request");
    fileInput.value = "";
    syncFilePicker(fileInput);
    urlInput.value = "";
    delete urlInput.dataset.pickedTitle;
    reqInput.value = "";
    showSourceTab(kind === "karaoke" ? "source-ai-prep-karaoke" : "source-ai-prep-singer", "file");
  }
  $("ai-prep-lyrics").value = "";
  $("ai-prep-guidance").value = "";
  $("ai-prep-advanced").open = false;
  for (const r of document.querySelectorAll<HTMLInputElement>('input[name="ai-prep-audio-mode"]')) {
    r.checked = r.value === "singer_only";
    r.disabled = false;
  }
  clearAiPrepArtistSuggestions();
  showError("");
  syncFormState();
}

function updateRunningHeaderPill(): void {
  const pill = $("header-ai-prep-pill");
  const modalViewingJob = isModalOpen() && viewedJobId !== null;
  const bgJobs = [...activeJobs.values()].filter((j) => !(modalViewingJob && j.jobId === viewedJobId));
  if (bgJobs.length === 0) {
    pill.hidden = true;
    return;
  }
  const text = formatRunningBackgroundPill(
    bgJobs.map((j) => ({
      title: j.title,
      stage: j.lastStatus.cancelling ? "עוצר..." : j.lastStatus.stage || "מעבד...",
    })),
  );
  pill.hidden = false;
  $("header-ai-prep-text").textContent = text;
}

function renderActionSteps(entries: readonly AgentStepEntry[]): SafeHtml {
  if (!entries.length) {
    return html`<li class="ai-prep-step is-info"><span class="ai-prep-step-dot"></span><span>מתחיל עבודה...</span></li>`;
  }
  return html`${entries.map((entry) => {
    const cls = entry.status === "ok" ? "is-ok" : entry.status === "error" ? "is-error" : entry.status === "rejected" ? "is-warn" : "is-info";
    const stepIcon = entry.status === "ok" ? icon("check") : entry.status === "error" || entry.status === "rejected" ? icon("alert") : icon("sparkles");
    return html`<li class="ai-prep-step ${cls}"><span class="ai-prep-step-icon">${stepIcon}</span><span dir="auto">${entry.summary_he}</span></li>`;
  })}`;
}

function renderJobTabs(): void {
  const bar = $("ai-prep-job-tabs");
  if (activeJobs.size <= 1) {
    bar.hidden = true;
    setHtml(bar, html``);
    return;
  }
  bar.hidden = false;
  setHtml(
    bar,
    html`${[...activeJobs.values()].map(
      (job) =>
        html`<button type="button" class="ai-prep-job-tab${job.jobId === viewedJobId ? " active" : ""}" data-job-id="${job.jobId}"><span class="ai-prep-pulse" aria-hidden="true"></span><span dir="auto">${job.title}</span></button>`,
    )}`,
  );
  bar.querySelectorAll<HTMLButtonElement>("[data-job-id]").forEach((btn) => {
    btn.addEventListener("click", () => {
      const id = btn.dataset.jobId;
      if (!id || !activeJobs.has(id)) return;
      viewedJobId = id;
      renderProgressForJob(activeJobs.get(id)!);
      updateRunningHeaderPill();
    });
  });
}

function renderProgressForJob(job: ActivePrepJob): void {
  const status = job.lastStatus;
  const d = status.detail || {};
  const title = d.title || job.title || "שיר חדש";
  const artist = d.artist || job.artist;
  $("ai-prep-song-heading").textContent = artist ? `${title} — ${artist}` : title;
  const stageText = status.cancelling ? "עוצר את הסוכן..." : status.stage || "מעבד...";
  $("ai-prep-stage").textContent = stageText;

  const elapsed = Math.max(0, (Date.now() - job.startedAt) / 1000);
  const costText = formatPrepCost(d.cost_usd);
  const metaParts = [`זמן: ${formatClock(elapsed)}`];
  if (d.turn && d.turn > 0) metaParts.push(`צעד ${d.turn}/${d.max_turns || 20}`);
  if (costText) metaParts.push(`עלות ביניים: ${costText}`);
  $("ai-prep-meta").textContent = metaParts.join(" · ");

  setHtml($("ai-prep-log"), renderActionSteps(d.action_log || []));
  $("btn-ai-prep-cancel").disabled = !!status.cancelling;
  renderJobTabs();
}

function renderResult(result: AiPrepResult): void {
  viewedResult = result;
  viewedJobId = null;
  const isAttention = result.review_status === "needs_attention";
  const badgeLabel = isAttention ? "דורש טיפול ידני" : "מוכן לבדיקה באולפן";
  const badgeIcon = isAttention ? icon("alert") : icon("check-circle");
  const costText = formatPrepCost(result.cost_usd);
  const issues = result.issues_he ?? [];
  const actions = result.suggested_user_actions_he ?? [];
  const notes = result.notes_for_reviewer_he ?? [];

  setHtml(
    $("ai-prep-result"),
    html`
      <div class="ai-prep-outcome ${isAttention ? "is-attention" : "is-ready"}">
        <div class="ai-prep-outcome-head">
          ${badgeIcon}
          <strong>${badgeLabel}</strong>
          ${costText ? html`<span class="chip" dir="ltr">${costText}</span>` : ""}
        </div>
        <p class="ai-prep-outcome-summary">${result.summary_he}</p>
        ${
          issues.length
            ? html`<div class="ai-prep-outcome-list"><strong>בעיות שנותרו:</strong><ul>${issues.map((item) => html`<li>${item}</li>`)}</ul></div>`
            : ""
        }
        ${
          actions.length
            ? html`<div class="ai-prep-outcome-list"><strong>מה מומלץ לעשות:</strong><ul>${actions.map((item) => html`<li>${item}</li>`)}</ul></div>`
            : ""
        }
        ${
          notes.length
            ? html`<div class="ai-prep-outcome-list"><strong>הערות לבדיקה:</strong><ul>${notes.map((item) => html`<li>${item}</li>`)}</ul></div>`
            : ""
        }
      </div>
      <div class="modal-footer ai-prep-result-actions">
        <button type="button" class="btn btn-secondary" id="btn-ai-prep-another">${icon("plus")}<span>הכן שיר נוסף</span></button>
        <button type="button" class="btn btn-primary" id="btn-ai-prep-open-studio">${icon("wave")}<span>פתח לבדיקה בסטודיו</span></button>
      </div>
    `,
  );

  $("btn-ai-prep-another").addEventListener("click", () => {
    viewedResult = null;
    resetForm();
    showPane("start");
    $("ai-prep-title").focus();
  });
  $("btn-ai-prep-open-studio").addEventListener("click", () => {
    void openPreparedSongInStudio(result.song);
  });

  showPane("result");
}

function dismissPopup(el: HTMLElement): void {
  el.style.opacity = "0";
  setTimeout(() => el.remove(), 220);
}

/**
 * Spawns a persistent, stacked, clickable & dismissible notification popup in `#toast-container`
 * when a single-song background preparation completes (Phase 1 only; Phase 2 batch uses a central dashboard).
 */
function showBackgroundCompletionPopup(result: AiPrepResult): void {
  const isAttention = result.review_status === "needs_attention";
  const el = document.createElement("div");
  el.className = `toast toast-ai-done ${isAttention ? "is-attention" : "is-ready"}`;
  el.dataset.songId = result.song.id;

  const titleLine = isAttention ? `"${result.song.title}" דורש טיפול` : `"${result.song.title}" מוכן לבדיקה`;
  const subLine = isAttention ? "לחץ לצפייה בפירוט הבעיות ופתיחה באולפן" : "לחץ לפתיחת הסיכום וכניסה לבדיקה בסטודיו";

  setHtml(
    el,
    html`
      <button type="button" class="toast-ai-main" title="לחץ לפתיחת חלון התוצאה">
        <span class="toast-ai-icon">${icon(isAttention ? "alert" : "check-circle")}</span>
        <span class="toast-ai-copy">
          <strong class="toast-ai-title" dir="auto">${titleLine}</strong>
          <small class="toast-ai-sub">${subLine}</small>
        </span>
      </button>
      <button type="button" class="icon-btn icon-btn-sm icon-btn-ghost toast-ai-dismiss" aria-label="סגור התראה" title="סגור">
        ${icon("x")}
      </button>
    `,
  );

  el.querySelector(".toast-ai-main")?.addEventListener("click", () => {
    el.remove();
    $("ai-prepare-modal").classList.add("active");
    renderResult(result);
    updateRunningHeaderPill();
  });

  el.querySelector(".toast-ai-dismiss")?.addEventListener("click", (e) => {
    e.stopPropagation();
    dismissPopup(el);
  });

  $("toast-container").appendChild(el);
}

function showBackgroundErrorPopup(songTitle: string, errorMessage: string): void {
  const el = document.createElement("div");
  el.className = "toast toast-ai-done is-error";

  setHtml(
    el,
    html`
      <button type="button" class="toast-ai-main" title="לחץ לפרטים">
        <span class="toast-ai-icon">${icon("x-circle")}</span>
        <span class="toast-ai-copy">
          <strong class="toast-ai-title" dir="auto">הכנת "${songTitle}" נכשלה</strong>
          <small class="toast-ai-sub" dir="auto">${errorMessage}</small>
        </span>
      </button>
      <button type="button" class="icon-btn icon-btn-sm icon-btn-ghost toast-ai-dismiss" aria-label="סגור התראה" title="סגור">
        ${icon("x")}
      </button>
    `,
  );

  el.querySelector(".toast-ai-main")?.addEventListener("click", () => {
    el.remove();
    viewedJobId = null;
    viewedResult = null;
    $("ai-prepare-modal").classList.add("active");
    showPane("start");
    showError(errorMessage);
    updateRunningHeaderPill();
  });

  el.querySelector(".toast-ai-dismiss")?.addEventListener("click", (e) => {
    e.stopPropagation();
    dismissPopup(el);
  });

  $("toast-container").appendChild(el);
}

async function openPreparedSongInStudio(song: Song): Promise<void> {
  viewedResult = null;
  viewedJobId = null;
  $("ai-prepare-modal").classList.remove("active");
  updateRunningHeaderPill();
  await loadSongs();
  const latest = app.songs.find((s) => s.id === song.id) ?? song;
  await flushPendingPitch();
  await flushSongSave();
  loadSongIntoStudio(latest);
}

async function followJob(jobId: string, opts: { background: boolean; title?: string; artist?: string }): Promise<void> {
  if (activeJobs.has(jobId)) return;
  const job: ActivePrepJob = {
    jobId,
    title: opts.title || "שיר חדש",
    artist: opts.artist || "",
    startedAt: Date.now(),
    lastStatus: { stage: "מתחיל הכנה אוטומטית..." },
  };
  activeJobs.set(jobId, job);

  if (!opts.background) {
    viewedJobId = jobId;
    viewedResult = null;
    showError("");
    showPane("progress");
    renderProgressForJob(job);
  }
  updateRunningHeaderPill();

  try {
    for (;;) {
      const res = await fetch(`/api/jobs/${encodeURIComponent(jobId)}`);
      if (!res.ok) throw new Error("הכנת השיר נכשלה");
      const status: JobStatus = await res.json();
      job.startedAt = Date.now() - status.elapsed_seconds * 1000;
      job.lastStatus = status;
      if (status.detail?.title) job.title = status.detail.title;
      if (status.detail?.artist) job.artist = status.detail.artist;

      if (status.state === "failed") {
        throw new Error(status.error || "הכנת השיר נכשלה");
      }

      if (isModalOpen() && viewedJobId === jobId) {
        renderProgressForJob(job);
      }
      updateRunningHeaderPill();

      if (status.state === "done") {
        const resultRes = await fetch(`/api/jobs/${encodeURIComponent(jobId)}/result`);
        if (!resultRes.ok) throw new Error("לא ניתן לקרוא את תוצאת ההכנה");
        const result: AiPrepResult = await resultRes.json();
        activeJobs.delete(jobId);
        await loadSongs();

        if (isModalOpen() && viewedJobId === jobId) {
          renderResult(result);
        } else {
          showBackgroundCompletionPopup(result);
        }
        updateRunningHeaderPill();
        return;
      }
      await sleep(900);
    }
  } catch (err) {
    const message = err instanceof Error && err.message ? err.message : "הכנת השיר נכשלה";
    const songTitle = job.title;
    activeJobs.delete(jobId);

    if (isModalOpen() && viewedJobId === jobId) {
      viewedJobId = null;
      showPane("start");
      showError(message);
    } else {
      showBackgroundErrorPopup(songTitle, message);
    }
    updateRunningHeaderPill();
  }
}

async function startPrepare(): Promise<void> {
  const title = $("ai-prep-title").value.trim();
  const artist = $("ai-prep-artist").value.trim();
  if (!canStartAiPrepare(title, artist)) {
    showError("יש להזין גם שם שיר וגם שם אמן.");
    return;
  }
  showError("");
  const form = new FormData();
  form.append("title", title);
  form.append("artist", artist);
  form.append("audio_mode", hasPinnedKaraoke() ? "two_versions" : selectedAudioMode());

  const kFile = $("ai-prep-karaoke-file").files?.[0];
  const kUrl = $("ai-prep-karaoke-url").value.trim();
  if (kFile) form.append("karaoke_file", kFile, kFile.name);
  else if (kUrl) form.append("karaoke_url", kUrl);

  const sFile = $("ai-prep-singer-file").files?.[0];
  const sUrl = $("ai-prep-singer-url").value.trim();
  if (sFile) form.append("singer_file", sFile, sFile.name);
  else if (sUrl) form.append("singer_url", sUrl);

  const lyrics = $("ai-prep-lyrics").value.trim();
  if (lyrics) form.append("lyrics", lyrics);
  const guidance = $("ai-prep-guidance").value.trim();
  if (guidance) form.append("guidance", guidance);

  $("btn-ai-prep-start").disabled = true;
  try {
    const res = await fetch("/api/ai/prepare-song", { method: "POST", body: form });
    if (!res.ok) throw new Error(await errorDetail(res, "לא ניתן להתחיל הכנה אוטומטית"));
    const data: { job_id: string } = await res.json();
    void followJob(data.job_id, { background: false, title, artist });
  } catch (err) {
    showError(err instanceof Error && err.message ? err.message : "לא ניתן להתחיל הכנה אוטומטית");
    syncFormState();
  }
}

/** Opens the modal for starting a new song (always fresh so multiple songs can be timed in the background). */
export function openAiPrepareModal(): void {
  viewedJobId = null;
  viewedResult = null;
  resetForm();
  showPane("start");
  $("ai-prepare-modal").classList.add("active");
  updateRunningHeaderPill();
  $("ai-prep-title").focus();
}

/** Opens the modal focused on running background jobs (triggered by the top-header running pill). */
function openRunningProgressModal(): void {
  const first = activeJobs.values().next().value as ActivePrepJob | undefined;
  if (!first) {
    openAiPrepareModal();
    return;
  }
  viewedJobId = first.jobId;
  viewedResult = null;
  showPane("progress");
  renderProgressForJob(first);
  $("ai-prepare-modal").classList.add("active");
  updateRunningHeaderPill();
}

function closeOrMinimizeModal(): void {
  $("ai-prepare-modal").classList.remove("active");
  viewedJobId = null;
  viewedResult = null;
  updateRunningHeaderPill();
}

export function setupAiPrepareDialog(): void {
  $("btn-ai-prepare-song").addEventListener("click", () => openAiPrepareModal());
  $("header-ai-prep-pill").addEventListener("click", () => openRunningProgressModal());
  $("ai-prep-close").addEventListener("click", closeOrMinimizeModal);
  $("btn-ai-prep-minimize").addEventListener("click", closeOrMinimizeModal);
  $("ai-prepare-modal").addEventListener("click", (e) => {
    if (e.target === $("ai-prepare-modal")) closeOrMinimizeModal();
  });

  for (const id of ["ai-prep-title", "ai-prep-artist"] as const) {
    $(id).addEventListener("input", syncFormState);
  }

  for (const kind of ["karaoke", "singer"] as const) {
    const fileInput = $(kind === "karaoke" ? "ai-prep-karaoke-file" : "ai-prep-singer-file");
    const urlInput = $(kind === "karaoke" ? "ai-prep-karaoke-url" : "ai-prep-singer-url");
    const reqInput = $(kind === "karaoke" ? "ai-prep-karaoke-request" : "ai-prep-singer-request");
    const findBtn = $(kind === "karaoke" ? "btn-ai-prep-find-karaoke" : "btn-ai-prep-find-singer");
    const clearBtn = $(kind === "karaoke" ? "btn-ai-prep-karaoke-clear" : "btn-ai-prep-singer-clear");
    const searchTarget = kind === "karaoke" ? "ai-prep-karaoke" : "ai-prep-singer";

    fileInput.addEventListener("change", () => {
      if (fileInput.files?.[0]) {
        urlInput.value = "";
        delete urlInput.dataset.pickedTitle;
      }
      syncFormState();
    });
    urlInput.addEventListener("input", (e) => {
      if (e.isTrusted) delete urlInput.dataset.pickedTitle;
      if (urlInput.value.trim()) {
        fileInput.value = "";
        syncFilePicker(fileInput);
      }
      syncFormState();
    });
    clearBtn.addEventListener("click", () => clearSource(kind));
    findBtn.addEventListener("click", () => void findVersion(searchTarget));
    reqInput.addEventListener("keydown", (e) => {
      if (e.key === "Enter") {
        e.preventDefault();
        if (!findBtn.disabled) void findVersion(searchTarget);
      }
    });
  }

  document.addEventListener("keydown", (e) => {
    if (e.key === "Escape" && isModalOpen() && !$("ai-timing-modal").classList.contains("active")) {
      closeOrMinimizeModal();
    }
  });

  $("ai-prep-duplicate").addEventListener("click", (e) => {
    const btn = (e.target as Element).closest<HTMLElement>("[data-open-dup]");
    if (!btn) return;
    const dup = app.songs.find((s) => s.id === btn.dataset.openDup);
    if (!dup) return;
    $("ai-prepare-modal").classList.remove("active");
    void openPreparedSongInStudio(dup);
  });

  $("ai-prep-form").addEventListener("submit", (e) => {
    e.preventDefault();
    void startPrepare();
  });

  $("btn-ai-prep-cancel").addEventListener("click", async () => {
    if (!viewedJobId) return;
    $("btn-ai-prep-cancel").disabled = true;
    try {
      await fetch(`/api/jobs/${encodeURIComponent(viewedJobId)}/cancel`, { method: "POST" });
    } catch {
      // Poll loop handles state
    }
  });

  // On page load, reconnect any background single-song AI prepare jobs already running on the server
  void (async () => {
    try {
      const res = await fetch("/api/ai/prepare-song/active");
      if (!res.ok) return;
      const data: { jobs?: { job_id: string; mode?: string; title?: string; artist?: string }[] } = await res.json();
      for (const j of data.jobs ?? []) {
        if (j.mode !== "retry") {
          void followJob(j.job_id, { background: true, title: j.title, artist: j.artist });
        }
      }
    } catch {
      // Ignore
    }
  })();

  // Keep reference to viewedResult clean across lint checks
  void viewedResult;
}
