// Phase 2 AI Batch Song Preparation view: interactive multi-row setup table with bulk paste,
// per-row artist lookup, library duplicate flagging, live central batch dashboard, YouTube
// bot-check pause/resume banner, header batch pill, and Studio review queue navigation.
import { errorDetail } from "./api.ts";
import { DEFAULT_MAX_AGENT_TURNS, findDuplicateSong, formatPrepCost } from "./ai-prepare.ts";
import { LOOKUP_DEBOUNCE_MS, MIN_LOOKUP_TITLE_LEN, normalizeLookupKey, sameArtistName, shouldShowMatchedTitle } from "./artist-lookup.ts";
import {
  batchRowStatusMeta,
  findNextBatchReviewRow,
  formatBatchHeaderPill,
  formatOtherArtistWarning,
  parseBulkPasteLines,
  validateBatchDraft,
  type BatchDraftRow,
  type BatchRowValidation,
} from "./batch-prepare.ts";
import { $, icon } from "./dom.ts";
import { formatClock } from "./format.ts";
import { html, setHtml, type SafeHtml } from "./html.ts";
import { loadSongs } from "./library.ts";
import { switchTab } from "./navigation.ts";
import { app } from "./state.ts";
import { refreshStudioReviewBannerActions } from "./studio-review-banner.ts";
import { loadSongIntoStudio } from "./studio-song.ts";
import { showToast } from "./toast.ts";
import type { ArtistSuggestion, AudioMode, BatchItemInput, BatchRowSnapshot, BatchSnapshot, Song } from "./types.ts";

const BATCH_POLL_INTERVAL_MS = 1000;
const INITIAL_EMPTY_ROWS = 3;
const MAX_ARTIST_CACHE = 80;

let nextDraftRowNum = 1;
let defaultAudioMode: AudioMode = "singer_only";
let draftRows: BatchDraftRow[] = [];
let startingBatch = false;

let activeBatch: BatchSnapshot | null = null;
let viewMode: "setup" | "dashboard" = "setup";
let pollTimer: ReturnType<typeof setTimeout> | undefined;
let lastKnownSongUpdates = -1;
let ytSignInPending = false;

// Per-row debounced artist autocomplete state
const artistCache = new Map<string, ArtistSuggestion[]>();
let activeArtistRowId: string | null = null;
let artistLookupTimer: ReturnType<typeof setTimeout> | undefined;
let artistLookupAbort: AbortController | null = null;
let artistLookupSeq = 0;
let artistLookupState: "idle" | "loading" | "results" | "empty" = "idle";
let artistLookupTitle = "";
let artistLookupItems: ArtistSuggestion[] = [];

function createDraftRow(overrides?: Partial<BatchDraftRow>): BatchDraftRow {
  const row: BatchDraftRow = {
    id: `draft-${nextDraftRowNum++}`,
    title: "",
    artist: "",
    audio_mode: defaultAudioMode,
    karaoke_url: "",
    singer_url: "",
    guidance: "",
    skip: false,
    skipTouched: false,
    expanded: false,
    ...overrides,
  };
  if (row.karaoke_url.trim()) {
    row.audio_mode = "two_versions";
  }
  syncRowDuplicateDefault(row);
  return row;
}

function syncRowDuplicateDefault(row: BatchDraftRow): void {
  if (row.skipTouched) return;
  const dup = findDuplicateSong(app.songs, row.title, row.artist);
  row.skip = !!dup;
}

function isBatchLive(batch: BatchSnapshot | null): boolean {
  if (!batch) return false;
  return batch.state === "running" || batch.state === "paused" || batch.state === "paused_bot_check";
}

function hasPendingReviews(batch: BatchSnapshot | null): boolean {
  if (!batch) return false;
  return batch.counts.needs_review + batch.counts.needs_attention > 0;
}

function hasRowExtras(row: BatchDraftRow): boolean {
  return !!(row.karaoke_url.trim() || row.singer_url.trim() || row.guidance.trim());
}

function showSetupError(msg: string): void {
  const el = $("batch-setup-error");
  el.textContent = msg;
  el.hidden = !msg;
}

function setViewMode(mode: "setup" | "dashboard"): void {
  viewMode = mode;
  $("batch-setup-pane").hidden = mode !== "setup";
  $("batch-dashboard-pane").hidden = mode !== "dashboard";
  $("btn-batch-show-active").hidden = mode !== "setup" || !activeBatch;
  $("btn-batch-new-list").hidden = mode !== "dashboard";
  syncBatchHeaderPill();
}

export function getActiveBatchSnapshot(): BatchSnapshot | null {
  return activeBatch;
}

export function syncBatchHeaderPill(): void {
  const pill = $("header-ai-batch-pill");
  const textEl = $("header-ai-batch-text");
  const pulseEl = $("header-ai-batch-pulse");
  const label = formatBatchHeaderPill(activeBatch);
  const viewingDashboard = app.activeTab === "batch" && viewMode === "dashboard";
  if (!label || viewingDashboard) {
    pill.hidden = true;
    return;
  }
  textEl.textContent = label;
  pill.classList.toggle("is-warning", activeBatch?.state === "paused_bot_check");
  pill.classList.toggle("is-paused", activeBatch?.state === "paused");
  pulseEl.hidden = activeBatch?.state !== "running";
  pill.hidden = false;
}

function renderStatusCellHtml(row: BatchDraftRow, val: BatchRowValidation | undefined): SafeHtml {
  if (!val || val.isBlank) {
    return html`<span class="batch-cell-muted">שורה ריקה</span>`;
  }
  const parts: SafeHtml[] = [];
  if (val.duplicate) {
    parts.push(html`
      <label class="batch-dup-skip" title="השיר &quot;${val.duplicate.title}&quot; כבר קיים בספרייה">
        <input type="checkbox" data-field="skip" ${row.skip ? "checked" : ""} />
        <span class="batch-mini-badge is-dup">${icon("alert")}<span>כבר בספרייה · דלג</span></span>
      </label>
    `);
  } else if (row.skip) {
    parts.push(html`
      <label class="batch-dup-skip">
        <input type="checkbox" data-field="skip" checked />
        <span class="batch-mini-badge is-skipped">ידולג</span>
      </label>
    `);
  } else if (val.missingTitle) {
    parts.push(html`<span class="batch-mini-badge is-error">${icon("alert")}<span>חסר שם שיר</span></span>`);
  } else if (val.missingArtist) {
    parts.push(html`<span class="batch-mini-badge is-warn">${icon("alert")}<span>חסר אמן</span></span>`);
    if (val.otherArtistMatches.length > 0) {
      parts.push(html`<span class="batch-mini-badge is-dup" title="קיים שיר בשם זהה בספרייה">${formatOtherArtistWarning(val.otherArtistMatches)}</span>`);
    }
  } else if (val.otherArtistMatches.length > 0) {
    const warnText = formatOtherArtistWarning(val.otherArtistMatches);
    parts.push(html`
      <label class="batch-dup-skip" title="${warnText} — סמן כדי לדלג או השאר ריק כדי להכין גרסה זו">
        <input type="checkbox" data-field="skip" ${row.skip ? "checked" : ""} />
        <span class="batch-mini-badge is-dup">${icon("alert")}<span>${warnText}</span></span>
      </label>
    `);
  } else {
    parts.push(html`<span class="batch-mini-badge is-ready">${icon("check")}<span>מוכן</span></span>`);
  }
  return html`<div class="batch-status-cell-inner">${parts}</div>`;
}

function renderArtistRowContent(row: BatchDraftRow): SafeHtml {
  if (activeArtistRowId !== row.id || artistLookupState === "idle") {
    return html``;
  }
  if (artistLookupState === "loading") {
    return html`
      <div class="batch-artist-inline">
        <span class="artist-suggestions-label">
          <span class="artist-spinner" aria-hidden="true"></span>
          <span>מחפש אמנים עבור "${artistLookupTitle}"...</span>
        </span>
      </div>
    `;
  }
  if (artistLookupState === "empty") {
    return html`
      <div class="batch-artist-inline">
        <span class="artist-suggestions-empty">לא נמצאו הצעות אמן עבור "${artistLookupTitle}" — ניתן להזין ידנית.</span>
        <button type="button" class="artist-suggestions-dismiss" data-dismiss-batch-artists="1" title="הסתר" aria-label="הסתר">
          ${icon("x")}
        </button>
      </div>
    `;
  }
  return html`
    <div class="batch-artist-inline">
      <div class="batch-artist-inline-head">
        <span class="artist-suggestions-label">${icon("search")}<span>אמנים אפשריים עבור "${artistLookupTitle}" (לחיצה למילוי):</span></span>
        <button type="button" class="artist-suggestions-dismiss" data-dismiss-batch-artists="1" title="הסתר הצעות" aria-label="הסתר הצעות">
          ${icon("x")}
        </button>
      </div>
      <div class="artist-chips" role="listbox" aria-label="אמנים מוצעים">
        ${artistLookupItems.map((item) => {
          const selected = sameArtistName(row.artist, item.artist);
          const showTitle = shouldShowMatchedTitle(artistLookupTitle, item.matched_title);
          return html`
            <button
              type="button"
              class="artist-chip ${selected ? "selected" : ""}"
              role="option"
              aria-selected="${String(selected)}"
              data-pick-artist="${item.artist}"
              data-row-id="${row.id}"
            >
              ${selected ? icon("check") : ""}
              <span class="artist-chip-name" dir="auto">${item.artist}</span>
              ${showTitle && item.matched_title ? html`<span class="artist-chip-title" dir="auto">${item.matched_title}</span>` : ""}
            </button>
          `;
        })}
      </div>
    </div>
  `;
}

function renderDraftTable(): void {
  const tbody = $("batch-draft-table-body");
  if (draftRows.length === 0) {
    draftRows = Array.from({ length: INITIAL_EMPTY_ROWS }, () => createDraftRow());
  }
  const summary = validateBatchDraft(draftRows, app.songs);

  setHtml(
    tbody,
    html`${draftRows.map((row, idx) => {
      const val = summary.validations.get(row.id);
      const isRowSkipped = !!val && !val.isBlank && row.skip;
      const isRowInvalid = !!val && !val.isBlank && !row.skip && (val.missingTitle || val.missingArtist);
      const hasExtras = hasRowExtras(row);
      const showArtistRow = activeArtistRowId === row.id && artistLookupState !== "idle";

      return html`
        <tr
          class="batch-draft-row ${isRowSkipped ? "is-skipped" : ""} ${isRowInvalid ? "is-invalid" : ""}"
          data-row-id="${row.id}"
        >
          <td class="col-num">${idx + 1}</td>
          <td class="col-title">
            <input
              type="text"
              class="batch-input ${val?.missingTitle && !row.skip ? "is-error" : ""}"
              data-field="title"
              dir="auto"
              value="${row.title}"
              placeholder="שם השיר"
              aria-label="שם השיר בשורה ${idx + 1}"
            />
          </td>
          <td class="col-artist">
            <input
              type="text"
              class="batch-input ${val?.missingArtist && !row.skip ? "is-warn" : ""}"
              data-field="artist"
              dir="auto"
              value="${row.artist}"
              placeholder="אמן / מבצע"
              aria-label="שם האמן בשורה ${idx + 1}"
            />
          </td>
          <td class="col-mode">
            <select
              class="batch-select"
              data-field="audio_mode"
              aria-label="סוג שמע בשורה ${idx + 1}"
              ${row.karaoke_url.trim() ? "disabled" : ""}
              title="${row.karaoke_url.trim() ? "נבחר קישור קריוקי — מצב שתי גרסאות" : "בחר מצב שמע לשיר זה"}"
            >
              <option value="singer_only" ${row.audio_mode === "singer_only" ? "selected" : ""}>הסרת שירה</option>
              <option value="two_versions" ${row.audio_mode === "two_versions" ? "selected" : ""}>2 גרסאות</option>
            </select>
          </td>
          <td class="col-status" data-status-cell="1">${renderStatusCellHtml(row, val)}</td>
          <td class="col-actions">
            <div class="batch-row-btns">
              <button
                type="button"
                class="icon-btn icon-btn-sm ${row.expanded || hasExtras ? "is-active-opts" : "icon-btn-ghost"}"
                data-action="toggle-options"
                title="אפשרויות נוספות: קישור יוטיוב והנחיה לסוכן"
                aria-expanded="${String(!!row.expanded)}"
              >
                ${icon("sliders")}
                ${hasExtras ? html`<span class="batch-opts-dot" aria-hidden="true"></span>` : ""}
              </button>
              <button
                type="button"
                class="icon-btn icon-btn-sm icon-btn-ghost icon-btn-danger"
                data-action="remove-row"
                title="הסר שורה"
                aria-label="הסר שורה"
              >
                ${icon("trash")}
              </button>
            </div>
          </td>
        </tr>
        <tr class="batch-artist-row" data-artist-row-for="${row.id}" ${showArtistRow ? "" : "hidden"}>
          <td colspan="6">${showArtistRow ? renderArtistRowContent(row) : ""}</td>
        </tr>
        ${
          row.expanded
            ? html`
              <tr class="batch-options-row" data-options-for="${row.id}">
                <td colspan="6">
                  <div class="batch-options-grid">
                    <label class="batch-opt-field">
                      <span>קישור יוטיוב לקריוקי (אופציונלי)</span>
                      <input
                        type="url"
                        class="batch-input"
                        data-field="karaoke_url"
                        dir="ltr"
                        value="${row.karaoke_url}"
                        placeholder="https://www.youtube.com/watch?v=..."
                      />
                    </label>
                    <label class="batch-opt-field">
                      <span>קישור יוטיוב לגרסת זמר (אופציונלי)</span>
                      <input
                        type="url"
                        class="batch-input"
                        data-field="singer_url"
                        dir="ltr"
                        value="${row.singer_url}"
                        placeholder="https://www.youtube.com/watch?v=..."
                      />
                    </label>
                    <label class="batch-opt-field">
                      <span>הנחיה לסוכן (אופציונלי)</span>
                      <input
                        type="text"
                        class="batch-input"
                        data-field="guidance"
                        dir="auto"
                        value="${row.guidance}"
                        placeholder="למשל: גרסה אקוסטית, לא הופעה חיה"
                      />
                    </label>
                  </div>
                </td>
              </tr>
            `
            : ""
        }
      `;
    })}`,
  );

  syncDraftFooter(summary);
}

/** Updates a single draft row's validation cell and classes in-place without disturbing input focus. */
function syncDraftRowInPlace(rowId: string): void {
  const row = draftRows.find((r) => r.id === rowId);
  if (!row) return;
  const summary = validateBatchDraft(draftRows, app.songs);
  const val = summary.validations.get(rowId);
  const tr = document.querySelector<HTMLTableRowElement>(`tr.batch-draft-row[data-row-id="${rowId}"]`);
  if (tr) {
    const isRowSkipped = !!val && !val.isBlank && row.skip;
    const isRowInvalid = !!val && !val.isBlank && !row.skip && (val.missingTitle || val.missingArtist);
    tr.classList.toggle("is-skipped", isRowSkipped);
    tr.classList.toggle("is-invalid", isRowInvalid);

    const titleEl = tr.querySelector<HTMLInputElement>('input[data-field="title"]');
    const artistEl = tr.querySelector<HTMLInputElement>('input[data-field="artist"]');
    const modeEl = tr.querySelector<HTMLSelectElement>('select[data-field="audio_mode"]');
    titleEl?.classList.toggle("is-error", !!val?.missingTitle && !row.skip);
    artistEl?.classList.toggle("is-warn", !!val?.missingArtist && !row.skip);
    if (modeEl) {
      modeEl.value = row.audio_mode;
      modeEl.disabled = !!row.karaoke_url.trim();
    }

    const statusCell = tr.querySelector<HTMLElement>("[data-status-cell]");
    if (statusCell) setHtml(statusCell, renderStatusCellHtml(row, val));

    const optsBtn = tr.querySelector<HTMLButtonElement>('button[data-action="toggle-options"]');
    if (optsBtn) {
      const hasExtras = hasRowExtras(row);
      optsBtn.classList.toggle("is-active-opts", !!row.expanded || hasExtras);
      optsBtn.classList.toggle("icon-btn-ghost", !(row.expanded || hasExtras));
      setHtml(optsBtn, html`${icon("sliders")}${hasExtras ? html`<span class="batch-opts-dot" aria-hidden="true"></span>` : ""}`);
    }
  }
  syncDraftFooter(summary);
}

function syncDraftFooter(summary = validateBatchDraft(draftRows, app.songs)): void {
  const parts: string[] = [];
  if (summary.runnableCount > 0) {
    parts.push(`${summary.runnableCount} שירים מוכנים להרצה`);
  }
  if (summary.otherArtistCount > 0) {
    parts.push(`${summary.otherArtistCount} קיימים כבר עם אמן אחר`);
  }
  if (summary.skippedCount > 0) {
    parts.push(`${summary.skippedCount} ידולגו${summary.duplicateCount > 0 ? " (כבר בספרייה)" : ""}`);
  }
  if (summary.invalidCount > 0) {
    parts.push(`${summary.invalidCount} שורות חסרות שם שיר או אמן`);
  }
  const summaryEl = $("batch-draft-summary");
  summaryEl.textContent = parts.length > 0 ? parts.join(" · ") : "הוסף שירים לטבלה או הדבק רשימה למעלה.";
  summaryEl.classList.toggle("has-warning", summary.invalidCount > 0);

  const startBtn = $("btn-batch-start");
  startBtn.disabled = startingBatch || summary.runnableCount === 0 || summary.invalidCount > 0;
  const label = startingBatch ? "מתחיל הכנה..." : summary.runnableCount > 0 ? `התחל הכנה (${summary.runnableCount} שירים)` : "התחל הכנה";
  setHtml(startBtn, html`${icon("sparkles")}<span>${label}</span>`);
}

function updateArtistSuggestionRowDom(rowId: string | null): void {
  document.querySelectorAll<HTMLTableRowElement>("tr.batch-artist-row").forEach((tr) => {
    const forId = tr.dataset.artistRowFor;
    const active = !!rowId && forId === rowId && artistLookupState !== "idle";
    tr.hidden = !active;
    const td = tr.querySelector("td");
    if (!td) return;
    if (!active) {
      setHtml(td, html``);
      return;
    }
    const row = draftRows.find((r) => r.id === forId);
    if (row) setHtml(td, renderArtistRowContent(row));
  });
}

function clearArtistLookup(): void {
  clearTimeout(artistLookupTimer);
  artistLookupTimer = undefined;
  if (artistLookupAbort) {
    artistLookupAbort.abort();
    artistLookupAbort = null;
  }
  activeArtistRowId = null;
  artistLookupState = "idle";
  artistLookupTitle = "";
  artistLookupItems = [];
  updateArtistSuggestionRowDom(null);
}

function scheduleRowArtistLookup(row: BatchDraftRow, immediate = false): void {
  const title = row.title.trim();
  clearTimeout(artistLookupTimer);
  artistLookupTimer = undefined;
  if (artistLookupAbort) {
    artistLookupAbort.abort();
    artistLookupAbort = null;
  }

  if (title.length < MIN_LOOKUP_TITLE_LEN) {
    if (activeArtistRowId === row.id) clearArtistLookup();
    return;
  }

  activeArtistRowId = row.id;
  artistLookupTitle = title;
  const key = normalizeLookupKey(title);
  const cached = artistCache.get(key);
  if (cached) {
    artistLookupItems = cached;
    artistLookupState = cached.length > 0 ? "results" : "empty";
    updateArtistSuggestionRowDom(row.id);
    return;
  }

  const runFetch = async () => {
    const seq = ++artistLookupSeq;
    const ctrl = new AbortController();
    artistLookupAbort = ctrl;
    artistLookupState = "loading";
    updateArtistSuggestionRowDom(row.id);
    try {
      const res = await fetch(`/api/find-artists?title=${encodeURIComponent(title)}`, { signal: ctrl.signal });
      if (!res.ok) throw new Error(`HTTP ${res.status}`);
      const data = (await res.json()) as { artists?: ArtistSuggestion[] };
      if (seq !== artistLookupSeq || activeArtistRowId !== row.id) return;
      const items = Array.isArray(data.artists) ? data.artists : [];
      if (artistCache.size >= MAX_ARTIST_CACHE) {
        const oldest = artistCache.keys().next().value;
        if (oldest !== undefined) artistCache.delete(oldest);
      }
      artistCache.set(key, items);
      artistLookupItems = items;
      artistLookupState = items.length > 0 ? "results" : "empty";
      updateArtistSuggestionRowDom(row.id);
    } catch (err) {
      if (err instanceof DOMException && err.name === "AbortError") return;
      if (seq !== artistLookupSeq || activeArtistRowId !== row.id) return;
      artistLookupState = "idle";
      updateArtistSuggestionRowDom(null);
    }
  };

  if (immediate) {
    void runFetch();
  } else {
    artistLookupTimer = setTimeout(() => void runFetch(), LOOKUP_DEBOUNCE_MS);
  }
}

function handleBulkPaste(): void {
  const input = $("batch-paste-input");
  const raw = input.value;
  const parsed = parseBulkPasteLines(raw);
  const feedback = $("batch-paste-feedback");
  if (parsed.length === 0) {
    feedback.textContent = "לא נמצאו שורות להוספה.";
    return;
  }

  // Drop trailing blank placeholder rows before appending parsed items
  const nonEmpty = draftRows.filter((r) => r.title.trim() || r.artist.trim() || r.karaoke_url.trim() || r.singer_url.trim() || r.guidance.trim());
  const added = parsed.map((item) =>
    createDraftRow({
      title: item.title,
      artist: item.artist,
      karaoke_url: item.karaoke_url ?? "",
      singer_url: item.singer_url ?? "",
      guidance: item.guidance ?? "",
      expanded: !!(item.karaoke_url || item.singer_url || item.guidance),
    }),
  );
  draftRows = [...nonEmpty, ...added];
  input.value = "";
  showSetupError("");

  const missingArtistRow = added.find((r) => r.title.trim() && !r.artist.trim() && !r.skip);
  const dupCount = added.filter((r) => r.skip).length;
  const notes: string[] = [`נוספו ${added.length} שירים לטבלה`];
  if (dupCount > 0) notes.push(`${dupCount} כבר בספרייה וסומנו לדילוג`);
  if (missingArtistRow) notes.push("יש שורות שחסר בהן שם אמן — בחר מההצעות או השלם ידנית");
  feedback.textContent = notes.join(" · ");

  renderDraftTable();
  if (missingArtistRow) {
    scheduleRowArtistLookup(missingArtistRow, true);
  }
}

async function startBatchSubmission(): Promise<void> {
  if (startingBatch) return;
  showSetupError("");
  const summary = validateBatchDraft(draftRows, app.songs);
  if (summary.invalidCount > 0) {
    showSetupError("יש למלא שם שיר ואמן לכל שורה שאינה מסומנת לדילוג.");
    return;
  }
  const items: BatchItemInput[] = draftRows
    .filter((r) => !summary.validations.get(r.id)?.isBlank)
    .map((r) => ({
      title: r.title.trim(),
      artist: r.artist.trim(),
      audio_mode: r.karaoke_url.trim() ? "two_versions" : r.audio_mode,
      ...(r.karaoke_url.trim() ? { karaoke_url: r.karaoke_url.trim() } : {}),
      ...(r.singer_url.trim() ? { singer_url: r.singer_url.trim() } : {}),
      ...(r.guidance.trim() ? { guidance: r.guidance.trim() } : {}),
      skip: r.skip,
    }));

  if (!items.some((it) => !it.skip)) {
    showSetupError("אין שירים פעילים להרצה.");
    return;
  }

  startingBatch = true;
  syncDraftFooter(summary);
  try {
    const res = await fetch("/api/ai/prepare-batch", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ items }),
    });
    if (!res.ok) throw new Error(await errorDetail(res, "לא ניתן להתחיל הכנה מרובה"));
    const data = (await res.json()) as { batch_id: string; batch: BatchSnapshot };
    activeBatch = data.batch;
    lastKnownSongUpdates = data.batch.counts.needs_review + data.batch.counts.needs_attention + data.batch.counts.approved;
    clearArtistLookup();
    setViewMode("dashboard");
    renderDashboard();
    scheduleBatchPoll();
  } catch (err) {
    showSetupError(err instanceof Error && err.message ? err.message : "שגיאה בהתחלת ההכנה המרובה");
  } finally {
    startingBatch = false;
    syncDraftFooter();
  }
}

function stopBatchPoll(): void {
  clearTimeout(pollTimer);
  pollTimer = undefined;
}

function scheduleBatchPoll(): void {
  stopBatchPoll();
  if (!activeBatch || !isBatchLive(activeBatch)) return;
  pollTimer = setTimeout(() => void pollActiveBatchTick(), BATCH_POLL_INTERVAL_MS);
}

async function pollActiveBatchTick(): Promise<void> {
  if (!activeBatch) return;
  const id = activeBatch.batch_id;
  try {
    const res = await fetch(`/api/ai/prepare-batch/${encodeURIComponent(id)}`);
    if (!res.ok) {
      if (res.status === 404) {
        stopBatchPoll();
        return;
      }
      scheduleBatchPoll();
      return;
    }
    const snap = (await res.json()) as BatchSnapshot;
    applyBatchSnapshot(snap);
  } catch {
    // Transient network error: retry on next tick
  } finally {
    if (isBatchLive(activeBatch)) {
      scheduleBatchPoll();
    }
  }
}

function applyBatchSnapshot(snap: BatchSnapshot): void {
  activeBatch = snap;
  const finishedCount = snap.counts.needs_review + snap.counts.needs_attention + snap.counts.approved;
  if (lastKnownSongUpdates >= 0 && finishedCount > lastKnownSongUpdates) {
    void loadSongs();
  }
  lastKnownSongUpdates = finishedCount;
  renderDashboard();
  syncBatchHeaderPill();
  refreshStudioReviewBannerActions();
}

export async function refreshActiveBatchNow(): Promise<BatchSnapshot | null> {
  if (!activeBatch) return null;
  try {
    const res = await fetch(`/api/ai/prepare-batch/${encodeURIComponent(activeBatch.batch_id)}`);
    if (res.ok) {
      const snap = (await res.json()) as BatchSnapshot;
      applyBatchSnapshot(snap);
      if (isBatchLive(snap)) scheduleBatchPoll();
      return snap;
    }
  } catch {
    // keep previous snapshot
  }
  return activeBatch;
}

function batchStateMeta(state: BatchSnapshot["state"]): { label: string; cssClass: string } {
  switch (state) {
    case "running":
      return { label: "מכין שירים במקביל", cssClass: "is-running" };
    case "paused":
      return { label: "מושהה", cssClass: "is-paused" };
    case "paused_bot_check":
      return { label: "מושהה — נדרש אימות יוטיוב", cssClass: "is-warning" };
    case "done":
      return { label: "ההכנה הסתיימה", cssClass: "is-done" };
    case "cancelled":
      return { label: "הרשימה בוטלה", cssClass: "is-cancelled" };
  }
}

function renderRowStageCell(row: BatchRowSnapshot): SafeHtml {
  const meta = batchRowStatusMeta(row.status);
  const pct = typeof row.progress === "number" && Number.isFinite(row.progress) ? Math.max(0, Math.min(100, Math.round(row.progress * 100))) : null;
  const showTurn = row.status === "in_progress" && row.turn > 0;
  const subText =
    row.status === "failed"
      ? row.error || row.stage
      : row.status === "needs_review" || row.status === "needs_attention" || row.status === "approved"
        ? row.summary_he || row.stage
        : row.stage;

  return html`
    <div class="batch-stage-cell">
      <div class="batch-stage-inline">
        <span class="batch-status-badge ${meta.cssClass}">
          ${icon(meta.iconName)}
          <span>${meta.label}</span>
        </span>
        ${showTurn ? html`<span class="batch-turn-chip">צעד ${row.turn}/${row.max_turns || DEFAULT_MAX_AGENT_TURNS}</span>` : ""}
        ${row.bot_check_blocked ? html`<span class="batch-mini-badge is-warn">הוחזר לתור (אימות יוטיוב)</span>` : ""}
        ${subText ? html`<span class="batch-stage-sub" dir="auto" title="${subText}">${subText}</span>` : ""}
      </div>
      ${
        row.status === "in_progress" && pct !== null
          ? html`<div class="batch-mini-progress"><div class="batch-mini-progress-fill" style="width: ${pct}%"></div></div>`
          : ""
      }
    </div>
  `;
}

function renderRowActionCell(row: BatchRowSnapshot): SafeHtml {
  if (row.status === "needs_review" && row.song_id) {
    return html`
      <button type="button" class="btn btn-primary btn-sm batch-row-cta" data-open-song="${row.song_id}">
        ${icon("wave")}<span>בדוק בסטודיו</span>
      </button>
    `;
  }
  if (row.status === "needs_attention" && row.song_id) {
    return html`
      <button type="button" class="btn btn-sm btn-ai-attention-trigger batch-row-cta" data-open-song="${row.song_id}">
        ${icon("alert")}<span>טפל בסטודיו</span>
      </button>
    `;
  }
  if (row.status === "approved" && row.song_id) {
    return html`
      <button type="button" class="btn btn-ghost btn-sm batch-row-cta" data-open-song="${row.song_id}">
        ${icon("check-circle")}<span>פתח</span>
      </button>
    `;
  }
  if (row.status === "failed" || row.status === "cancelled") {
    return html`
      <button type="button" class="btn btn-secondary btn-sm batch-row-cta" data-retry-row="${row.row_id}">
        ${icon("sync")}<span>נסה שוב</span>
      </button>
    `;
  }
  if (row.status === "in_progress") {
    return html`<span class="batch-action-muted">בעבודה...</span>`;
  }
  if (row.status === "queued") {
    return html`<span class="batch-action-muted">ממתין בתור</span>`;
  }
  return html`<span class="batch-action-muted">דולג</span>`;
}

function renderDashboard(): void {
  const batch = activeBatch;
  if (!batch) return;

  const c = batch.counts;
  const runnable = Math.max(1, c.total - c.skipped);
  const completed = c.needs_review + c.needs_attention + c.approved + c.failed + c.cancelled;
  const pct = Math.min(100, Math.round((completed / runnable) * 100));

  // Bot-check banner
  const botBanner = $("batch-bot-check-banner");
  botBanner.hidden = !batch.paused_bot_check;
  if (batch.paused_bot_check) {
    const detailEl = $("batch-bot-check-detail");
    detailEl.textContent = 'השיר שנעצר הוחזר לתור כך ששום דבר לא אבד. לחץ על "התחבר ליוטיוב והמשך" כדי להתחבר פעם אחת — שאר הרשימה תמשיך אוטומטית.';
    detailEl.title = batch.bot_check_detail || "";
    const signInBtn = $("btn-batch-yt-signin");
    const loginBusy = ytSignInPending || batch.youtube_login_busy;
    signInBtn.disabled = loginBusy;
    setHtml(
      signInBtn,
      loginBusy
        ? html`<span class="ai-spinner-inline" aria-hidden="true"></span><span>ממתין להתחברות ליוטיוב...</span>`
        : html`${icon("youtube")}<span>התחבר ליוטיוב והמשך</span>`,
    );
  }

  // State pill, elapsed, cost
  const stateMeta = batchStateMeta(batch.state);
  const statePill = $("batch-dash-state-pill");
  statePill.className = `batch-state-pill ${stateMeta.cssClass}`;
  statePill.textContent = stateMeta.label;
  $("batch-dash-elapsed").textContent = formatClock(batch.elapsed_seconds);
  $("batch-dash-cost").textContent = formatPrepCost(batch.total_cost_usd) || "$0.00";
  $("batch-progress-fill").style.width = `${pct}%`;

  // Controls
  const reviewCount = c.needs_review + c.needs_attention;
  const reviewBtn = $("btn-batch-review-first");
  reviewBtn.hidden = reviewCount === 0;
  if (reviewCount > 0) {
    setHtml(reviewBtn, html`${icon("wave")}<span>התחל בדיקה בסטודיו (${reviewCount})</span>`);
  }

  const pauseBtn = $("btn-batch-pause-resume");
  if (batch.state === "running") {
    pauseBtn.hidden = false;
    setHtml(pauseBtn, html`${icon("pause")}<span>השהה</span>`);
  } else if (batch.state === "paused") {
    pauseBtn.hidden = false;
    setHtml(pauseBtn, html`${icon("play")}<span>המשך</span>`);
  } else {
    pauseBtn.hidden = true;
  }

  $("btn-batch-cancel").hidden = !isBatchLive(batch);

  // Status chips
  const chips: SafeHtml[] = [html`<span class="batch-stat-chip">סה"כ: <strong>${c.total}</strong></span>`];
  if (c.in_progress > 0) chips.push(html`<span class="batch-stat-chip is-running">בעבודה: <strong>${c.in_progress}</strong></span>`);
  if (c.queued > 0) chips.push(html`<span class="batch-stat-chip">בתור: <strong>${c.queued}</strong></span>`);
  if (c.needs_review > 0) chips.push(html`<span class="batch-stat-chip is-review">ממתינים לבדיקה: <strong>${c.needs_review}</strong></span>`);
  if (c.needs_attention > 0) chips.push(html`<span class="batch-stat-chip is-attention">דורשים טיפול: <strong>${c.needs_attention}</strong></span>`);
  if (c.approved > 0) chips.push(html`<span class="batch-stat-chip is-approved">אושרו: <strong>${c.approved}</strong></span>`);
  if (c.skipped > 0) chips.push(html`<span class="batch-stat-chip">דולגו: <strong>${c.skipped}</strong></span>`);
  if (c.failed > 0) chips.push(html`<span class="batch-stat-chip is-failed">שגיאות: <strong>${c.failed}</strong></span>`);
  setHtml($("batch-dash-chips"), html`${chips}`);

  // Queue visibility chip
  const vqEl = $("batch-vocal-queue-chip");
  vqEl.classList.toggle("is-busy", batch.vocal_queue_busy);
  setHtml(
    vqEl,
    batch.vocal_queue_busy
      ? html`${icon("scissors")}<span>הסרת שירה פעילה כעת (שיר אחד בכל פעם למניעת עומס CPU)</span>`
      : html`${icon("activity")}<span>AI רץ במקביל לכל השירים · הורדות יוטיוב והסרת שירה בתור (1 בכל פעם)</span>`,
  );

  // Dashboard table rows (compact single-line layout)
  setHtml(
    $("batch-dash-table-body"),
    html`${batch.rows.map((row) => {
      const costText = row.cost_usd > 0 ? formatPrepCost(row.cost_usd) : "—";
      const elapsedText = row.elapsed_seconds > 0 ? formatClock(row.elapsed_seconds) : "—";
      const modeLabel = row.audio_mode === "two_versions" ? "שתי גרסאות" : "הסרת שירה";
      const songTooltip = `${row.title} — ${row.artist} (${modeLabel})`;
      return html`
        <tr class="batch-dash-row is-${row.status}">
          <td class="col-num">${row.row_index + 1}</td>
          <td class="col-song">
            <div class="batch-song-cell" title="${songTooltip}">
              <strong dir="auto">${row.title}</strong>
              <span class="batch-song-sep" aria-hidden="true">—</span>
              <span class="batch-song-artist" dir="auto">${row.artist}</span>
            </div>
          </td>
          <td class="col-stage">${renderRowStageCell(row)}</td>
          <td class="col-elapsed"><bdi dir="ltr">${elapsedText}</bdi></td>
          <td class="col-cost"><bdi dir="ltr">${costText}</bdi></td>
          <td class="col-row-action">${renderRowActionCell(row)}</td>
        </tr>
      `;
    })}`,
  );
}

export async function openBatchSongInStudio(songId: string, options?: { silent?: boolean }): Promise<void> {
  let song: Song | undefined = app.songs.find((s) => s.id === songId);
  if (!song) {
    try {
      const res = await fetch(`/api/songs/${encodeURIComponent(songId)}`);
      if (res.ok) {
        song = (await res.json()) as Song;
        void loadSongs();
      }
    } catch {
      // fall through
    }
  }
  if (!song) {
    showToast("לא ניתן לטעון את השיר לסטודיו", "error");
    return;
  }
  loadSongIntoStudio(song, { returnTab: "batch", silent: options?.silent });
}

async function postBatchAction(endpoint: string, fallbackError: string): Promise<BatchSnapshot | null> {
  try {
    const res = await fetch(endpoint, { method: "POST" });
    if (!res.ok) throw new Error(await errorDetail(res, fallbackError));
    const snap = (await res.json()) as BatchSnapshot;
    applyBatchSnapshot(snap);
    if (isBatchLive(snap)) scheduleBatchPoll();
    return snap;
  } catch (err) {
    showToast(err instanceof Error && err.message ? err.message : fallbackError, "error");
    return null;
  }
}

async function handleYoutubeSignIn(): Promise<void> {
  if (!activeBatch || ytSignInPending) return;
  ytSignInPending = true;
  renderDashboard();
  try {
    const res = await fetch(`/api/ai/prepare-batch/${encodeURIComponent(activeBatch.batch_id)}/youtube-signin`, {
      method: "POST",
    });
    if (!res.ok) throw new Error(await errorDetail(res, "התחברות ליוטיוב נכשלה"));
    const snap = (await res.json()) as BatchSnapshot;
    applyBatchSnapshot(snap);
    scheduleBatchPoll();
    showToast("ההתחברות ליוטיוב הושלמה — ממשיכים בהכנת הרשימה!", "success");
  } catch (err) {
    showToast(err instanceof Error && err.message ? err.message : "התחברות ליוטיוב נכשלה", "error");
  } finally {
    ytSignInPending = false;
    renderDashboard();
  }
}

async function reconnectActiveBatch(): Promise<void> {
  try {
    const res = await fetch("/api/ai/prepare-batch/active");
    if (!res.ok) return;
    const data = (await res.json()) as { batches?: BatchSnapshot[] };
    const latest = Array.isArray(data.batches) && data.batches.length > 0 ? data.batches[0]! : null;
    if (!latest) return;
    activeBatch = latest;
    lastKnownSongUpdates = latest.counts.needs_review + latest.counts.needs_attention + latest.counts.approved;
    syncBatchHeaderPill();
    if (isBatchLive(latest)) scheduleBatchPoll();
    if (app.activeTab === "batch" && viewMode === "dashboard") {
      renderDashboard();
    }
  } catch {
    // Non-fatal
  }
}

export function onBatchTabActivated(): void {
  if (activeBatch && viewMode === "dashboard") {
    setViewMode("dashboard");
    renderDashboard();
    void refreshActiveBatchNow();
    return;
  }
  if (draftRows.length === 0) {
    draftRows = Array.from({ length: INITIAL_EMPTY_ROWS }, () => createDraftRow());
  } else {
    for (const row of draftRows) syncRowDuplicateDefault(row);
  }
  setViewMode("setup");
  renderDraftTable();
}

export function openBatchPreparationTab(preferDashboard = false): void {
  const showDash = preferDashboard && !!activeBatch ? true : isBatchLive(activeBatch) || hasPendingReviews(activeBatch);
  viewMode = showDash && activeBatch ? "dashboard" : "setup";
  switchTab("batch");
}

export function setupBatchPrepareView(): void {
  // Entry buttons
  $("btn-ai-prepare-batch").addEventListener("click", () => openBatchPreparationTab(false));
  $("header-ai-batch-pill").addEventListener("click", () => openBatchPreparationTab(true));
  $("btn-batch-back-library").addEventListener("click", () => switchTab("library"));

  $("btn-batch-show-active").addEventListener("click", () => {
    if (!activeBatch) return;
    setViewMode("dashboard");
    renderDashboard();
    void refreshActiveBatchNow();
  });

  const openNewSetupList = () => {
    if (draftRows.length === 0) {
      draftRows = Array.from({ length: INITIAL_EMPTY_ROWS }, () => createDraftRow());
    }
    showSetupError("");
    setViewMode("setup");
    renderDraftTable();
  };
  $("btn-batch-new-list").addEventListener("click", () => {
    if (!isBatchLive(activeBatch)) {
      draftRows = Array.from({ length: INITIAL_EMPTY_ROWS }, () => createDraftRow());
      $("batch-paste-feedback").textContent = "";
    }
    openNewSetupList();
  });

  // Bulk paste
  $("btn-batch-paste-add").addEventListener("click", handleBulkPaste);

  // Default audio mode segmented control
  $("batch-default-mode").addEventListener("click", (e) => {
    const btn = (e.target as HTMLElement).closest<HTMLButtonElement>("[data-batch-mode]");
    if (!btn) return;
    const mode: AudioMode = btn.dataset.batchMode === "two_versions" ? "two_versions" : "singer_only";
    defaultAudioMode = mode;
    $("batch-default-mode")
      .querySelectorAll<HTMLButtonElement>("[data-batch-mode]")
      .forEach((b) => {
        const active = b.dataset.batchMode === mode;
        b.classList.toggle("active", active);
        b.setAttribute("aria-pressed", String(active));
      });
    for (const row of draftRows) {
      if (!row.karaoke_url.trim()) row.audio_mode = mode;
    }
    renderDraftTable();
  });

  // Row toolbar actions
  $("btn-batch-add-row").addEventListener("click", () => {
    const row = createDraftRow();
    draftRows.push(row);
    renderDraftTable();
    const input = document.querySelector<HTMLInputElement>(`tr.batch-draft-row[data-row-id="${row.id}"] input[data-field="title"]`);
    input?.focus();
  });

  $("btn-batch-clear-rows").addEventListener("click", () => {
    draftRows = Array.from({ length: INITIAL_EMPTY_ROWS }, () => createDraftRow());
    $("batch-paste-feedback").textContent = "";
    showSetupError("");
    clearArtistLookup();
    renderDraftTable();
  });

  // Draft table delegated interactions
  const draftBody = $("batch-draft-table-body");

  draftBody.addEventListener("input", (e) => {
    const target = e.target as HTMLInputElement;
    const field = target.dataset.field;
    if (!field) return;
    const tr = target.closest<HTMLTableRowElement>("tr[data-row-id], tr[data-options-for]");
    const rowId = tr?.dataset.rowId ?? tr?.dataset.optionsFor;
    if (!rowId) return;
    const row = draftRows.find((r) => r.id === rowId);
    if (!row) return;

    if (field === "title") {
      row.title = target.value;
      syncRowDuplicateDefault(row);
      syncDraftRowInPlace(rowId);
      if (!row.artist.trim() || activeArtistRowId === rowId) {
        scheduleRowArtistLookup(row, false);
      }
    } else if (field === "artist") {
      row.artist = target.value;
      syncRowDuplicateDefault(row);
      syncDraftRowInPlace(rowId);
      if (activeArtistRowId === rowId && artistLookupState === "results") {
        updateArtistSuggestionRowDom(rowId);
      }
    } else if (field === "karaoke_url") {
      row.karaoke_url = target.value;
      if (row.karaoke_url.trim()) row.audio_mode = "two_versions";
      syncDraftRowInPlace(rowId);
    } else if (field === "singer_url") {
      row.singer_url = target.value;
      syncDraftRowInPlace(rowId);
    } else if (field === "guidance") {
      row.guidance = target.value;
      syncDraftRowInPlace(rowId);
    }
  });

  draftBody.addEventListener("change", (e) => {
    const target = e.target as HTMLInputElement | HTMLSelectElement;
    const field = target.dataset.field;
    if (!field) return;
    const tr = target.closest<HTMLTableRowElement>("tr[data-row-id]");
    const rowId = tr?.dataset.rowId;
    if (!rowId) return;
    const row = draftRows.find((r) => r.id === rowId);
    if (!row) return;

    if (field === "audio_mode") {
      row.audio_mode = target.value === "two_versions" ? "two_versions" : "singer_only";
      syncDraftRowInPlace(rowId);
    } else if (field === "skip" && target instanceof HTMLInputElement) {
      row.skip = target.checked;
      row.skipTouched = true;
      syncDraftRowInPlace(rowId);
    }
  });

  draftBody.addEventListener("focusin", (e) => {
    const target = e.target as HTMLElement;
    const field = target.dataset.field;
    if (field !== "title" && field !== "artist") return;
    const tr = target.closest<HTMLTableRowElement>("tr[data-row-id]");
    const rowId = tr?.dataset.rowId;
    if (!rowId) return;
    const row = draftRows.find((r) => r.id === rowId);
    if (row && row.title.trim().length >= MIN_LOOKUP_TITLE_LEN && !row.artist.trim()) {
      scheduleRowArtistLookup(row, false);
    }
  });

  draftBody.addEventListener("click", (e) => {
    const target = e.target as HTMLElement;

    const dismissBtn = target.closest<HTMLElement>("[data-dismiss-batch-artists]");
    if (dismissBtn) {
      clearArtistLookup();
      return;
    }

    const chip = target.closest<HTMLButtonElement>("[data-pick-artist]");
    if (chip) {
      const rowId = chip.dataset.rowId;
      const artist = chip.dataset.pickArtist ?? "";
      const row = draftRows.find((r) => r.id === rowId);
      if (row && artist) {
        row.artist = artist;
        syncRowDuplicateDefault(row);
        clearArtistLookup();
        renderDraftTable();
      }
      return;
    }

    const actionBtn = target.closest<HTMLButtonElement>("[data-action]");
    if (!actionBtn) return;
    const tr = actionBtn.closest<HTMLTableRowElement>("tr[data-row-id]");
    const rowId = tr?.dataset.rowId;
    if (!rowId) return;

    if (actionBtn.dataset.action === "toggle-options") {
      const row = draftRows.find((r) => r.id === rowId);
      if (row) {
        row.expanded = !row.expanded;
        renderDraftTable();
      }
    } else if (actionBtn.dataset.action === "remove-row") {
      if (activeArtistRowId === rowId) clearArtistLookup();
      draftRows = draftRows.filter((r) => r.id !== rowId);
      renderDraftTable();
    }
  });

  $("btn-batch-start").addEventListener("click", () => void startBatchSubmission());

  // Dashboard controls
  $("btn-batch-review-first").addEventListener("click", () => {
    const next = findNextBatchReviewRow(activeBatch, null);
    if (next?.song_id) void openBatchSongInStudio(next.song_id);
  });

  $("btn-batch-pause-resume").addEventListener("click", () => {
    if (!activeBatch) return;
    const action = activeBatch.state === "running" ? "pause" : "resume";
    void postBatchAction(`/api/ai/prepare-batch/${encodeURIComponent(activeBatch.batch_id)}/${action}`, "עדכון סטטוס הרשימה נכשל");
  });

  $("btn-batch-cancel").addEventListener("click", () => {
    if (!activeBatch) return;
    const pending = activeBatch.counts.queued + activeBatch.counts.in_progress;
    if (pending > 0 && !confirm(`לבטל את שאר ${pending} השירים ברשימה? שירים שכבר הסתיימו יישארו בספרייה.`)) {
      return;
    }
    void postBatchAction(`/api/ai/prepare-batch/${encodeURIComponent(activeBatch.batch_id)}/cancel`, "ביטול הרשימה נכשל");
  });

  $("btn-batch-yt-signin").addEventListener("click", () => void handleYoutubeSignIn());
  $("btn-batch-resume-anyway").addEventListener("click", () => {
    if (!activeBatch) return;
    void postBatchAction(`/api/ai/prepare-batch/${encodeURIComponent(activeBatch.batch_id)}/resume`, "חידוש הרשימה נכשל");
  });

  // Dashboard row actions
  $("batch-dash-table-body").addEventListener("click", (e) => {
    const target = e.target as HTMLElement;
    const openBtn = target.closest<HTMLButtonElement>("[data-open-song]");
    if (openBtn?.dataset.openSong) {
      void openBatchSongInStudio(openBtn.dataset.openSong);
      return;
    }
    const retryBtn = target.closest<HTMLButtonElement>("[data-retry-row]");
    if (retryBtn?.dataset.retryRow && activeBatch) {
      retryBtn.disabled = true;
      void postBatchAction(
        `/api/ai/prepare-batch/${encodeURIComponent(activeBatch.batch_id)}/rows/${encodeURIComponent(retryBtn.dataset.retryRow)}/retry`,
        "הפעלת ניסיון חוזר לשיר נכשלה",
      );
    }
  });

  // Reconnect if a batch was already running before page refresh
  void reconnectActiveBatch();
}
