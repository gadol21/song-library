// Phase 2 AI Batch Song Preparation view: interactive multi-row setup table with bulk paste,
// per-row artist lookup, library duplicate flagging, live central batch dashboard, YouTube
// bot-check pause/resume banner, header batch pill, and Studio review queue navigation.
import { errorDetail } from "./api.ts";
import { canStartAiPrepare, DEFAULT_MAX_AGENT_TURNS, findDuplicateSong, formatPrepCost } from "./ai-prepare.ts";
import { LOOKUP_DEBOUNCE_MS, MIN_LOOKUP_TITLE_LEN, normalizeLookupKey, sameArtistName, shouldShowMatchedTitle } from "./artist-lookup.ts";
import {
  batchRowStatusMeta,
  computeDashTooltipPosition,
  findNextBatchReviewRow,
  formatBatchHeaderPill,
  formatOtherArtistWarning,
  formatSourceSelectionStatus,
  hasBatchRowExtras,
  hasPinnedKaraokeSource,
  isBatchRowBlank,
  parseBulkPasteLines,
  reconcileTrailingBlankRow,
  validateBatchDraft,
  type BatchDraftRow,
  type BatchRowValidation,
  type BatchSourcePane,
} from "./batch-prepare.ts";
import { $, icon } from "./dom.ts";
import { formatClock } from "./format.ts";
import { html, setHtml, type SafeHtml } from "./html.ts";
import { loadSongs } from "./library.ts";
import { switchTab } from "./navigation.ts";
import { app } from "./state.ts";
import { findVersionWithCallback } from "./studio-ai.ts";
import { refreshStudioReviewBannerActions } from "./studio-review-banner.ts";
import { loadSongIntoStudio } from "./studio-song.ts";
import { showToast } from "./toast.ts";
import type { ArtistSuggestion, AudioMode, BatchItemInput, BatchRowSnapshot, BatchSnapshot, Song } from "./types.ts";

const BATCH_POLL_INTERVAL_MS = 1000;
const MAX_ARTIST_CACHE = 80;
const DASH_TOOLTIP_SHOW_DELAY_MS = 160;
const DASH_TOOLTIP_HIDE_DELAY_MS = 140;

let nextDraftRowNum = 1;
let defaultAudioMode: AudioMode = "singer_only";
let draftRows: BatchDraftRow[] = [];
let startingBatch = false;

let activeBatch: BatchSnapshot | null = null;
let viewMode: "setup" | "dashboard" = "setup";
let pollTimer: ReturnType<typeof setTimeout> | undefined;
let lastKnownSongUpdates = -1;
let ytSignInPending = false;

// Dashboard truncated-text tooltip state & per-row diff cache
const dashRowHtmlCache = new WeakMap<HTMLTableRowElement, string>();
let dashTooltipOpen = false;
let dashTooltipRowId: string | null = null;
let dashTooltipField: string | null = null;
let dashTooltipAnchor: HTMLElement | null = null;
let dashTooltipShowTimer: ReturnType<typeof setTimeout> | undefined;
let dashTooltipHideTimer: ReturnType<typeof setTimeout> | undefined;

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
    karaoke_file: null,
    karaoke_url: "",
    karaoke_picked_title: "",
    karaoke_request: "",
    karaoke_tab: overrides?.karaoke_url ? "link" : "file",
    singer_file: null,
    singer_url: "",
    singer_picked_title: "",
    singer_request: "",
    singer_tab: overrides?.singer_url ? "link" : "file",
    lyrics: "",
    guidance: "",
    skip: false,
    skipTouched: false,
    expanded: false,
    ...overrides,
  };
  if (hasPinnedKaraokeSource(row)) {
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
  if (mode !== "dashboard") {
    hideDashTooltip();
  } else {
    requestAnimationFrame(() => syncDashRowTruncation($("batch-dash-table-body")));
  }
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
  if (!viewingDashboard) {
    hideDashTooltip();
  }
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

function renderRowSourceBox(row: BatchDraftRow, kind: "karaoke" | "singer"): SafeHtml {
  const isKaraoke = kind === "karaoke";
  const file = isKaraoke ? (row.karaoke_file ?? null) : (row.singer_file ?? null);
  const url = isKaraoke ? row.karaoke_url : row.singer_url;
  const pickedTitle = isKaraoke ? row.karaoke_picked_title : row.singer_picked_title;
  const request = isKaraoke ? (row.karaoke_request ?? "") : (row.singer_request ?? "");
  const activeTab: BatchSourcePane = (isKaraoke ? row.karaoke_tab : row.singer_tab) ?? (url.trim() ? "link" : "file");
  const statusText = formatSourceSelectionStatus(file, url, pickedTitle);
  const canSearch = canStartAiPrepare(row.title, row.artist);

  return html`
    <div class="source-box" data-source-box="${kind}">
      <div class="source-head">
        <span class="source-title" title="${isKaraoke ? "אופציונלי · נעולה — הסוכן לא יחליף אותה" : "אופציונלי · נעולה — הסוכן יתקן מילים ותזמון בלבד"}">
          ${icon(isKaraoke ? "music" : "mic")}
          <span class="batch-source-label">${isKaraoke ? "גרסת קריוקי" : "גרסה עם זמר"}</span>
          <small>(אופציונלי · נעולה)</small>
        </span>
        <div class="source-head-actions">
          <span class="source-status${statusText ? " ok" : ""}" data-source-status="${kind}" title="${statusText}">${statusText}</span>
          <button
            type="button"
            class="icon-btn icon-btn-sm icon-btn-ghost ai-prep-source-clear"
            data-source-clear="${kind}"
            title="${isKaraoke ? "נקה בחירת קריוקי" : "נקה בחירת זמר"}"
            ${statusText ? "" : "hidden"}
          >
            ${icon("x")}
          </button>
        </div>
      </div>
      <div class="source-tabs" role="tablist">
        <button type="button" class="source-tab${activeTab === "file" ? " active" : ""}" role="tab" data-source-tab="${kind}" data-pane="file">
          ${icon("upload")}<span>קובץ</span>
        </button>
        <button type="button" class="source-tab${activeTab === "link" ? " active" : ""}" role="tab" data-source-tab="${kind}" data-pane="link">
          ${icon("youtube")}<span>קישור ליוטיוב</span>
        </button>
        <button type="button" class="source-tab${activeTab === "search" ? " active" : ""}" role="tab" data-source-tab="${kind}" data-pane="search">
          ${icon("search")}<span>חיפוש</span>
        </button>
      </div>
      <div class="source-pane" data-pane="file" ${activeTab === "file" ? "" : "hidden"}>
        <label class="file-picker${file ? " has-file" : ""}" data-source-picker="${kind}">
          <input type="file" accept="audio/*" data-source-file="${kind}" />
          ${icon("upload")}
          <span class="file-picker-name" data-placeholder="בחר קובץ שמע…">${file ? file.name : "בחר קובץ שמע…"}</span>
        </label>
      </div>
      <div class="source-pane" data-pane="link" ${activeTab === "link" ? "" : "hidden"}>
        <div class="input-with-icon">
          ${icon("link")}
          <input
            type="url"
            class="form-input"
            data-field="${kind}_url"
            dir="ltr"
            value="${url}"
            placeholder="https://www.youtube.com/watch?v=..."
          />
        </div>
      </div>
      <div class="source-pane" data-pane="search" ${activeTab === "search" ? "" : "hidden"}>
        <div class="input-group">
          <input
            type="text"
            class="form-input"
            data-field="${kind}_request"
            dir="auto"
            value="${request}"
            placeholder="בקשה מיוחדת (לא חובה)"
          />
          <button
            type="button"
            class="btn btn-ai"
            data-source-search="${kind}"
            ${canSearch ? "" : "disabled"}
            title="${isKaraoke ? "חיפוש גרסת קריוקי ביוטיוב" : "חיפוש הקליפ של הזמר המקורי ביוטיוב"}"
          >
            ${icon("search")}
            <span>${isKaraoke ? "מצא גרסת קריוקי" : "מצא את הקליפ המקורי"}</span>
          </button>
        </div>
        <small class="audio-option-help" data-source-hint="${kind}" ${canSearch ? "hidden" : ""}>יש למלא שם שיר ושם אמן</small>
      </div>
    </div>
  `;
}

function renderRowOptionsPanel(row: BatchDraftRow): SafeHtml {
  const pinnedK = hasPinnedKaraokeSource(row);
  return html`
    <div class="batch-options-panel">
      <div class="batch-sources-grid">
        ${renderRowSourceBox(row, "karaoke")}
        ${renderRowSourceBox(row, "singer")}
      </div>
      <small class="audio-option-help batch-mode-lock-note" data-mode-lock-note="1" ${pinnedK ? "" : "hidden"}>
        נבחרה גרסת קריוקי ידנית — הסוכן ישמור עליה נעולה ויחפש גרסת זמר שתתאים לה.
      </small>
      <div class="batch-options-text-grid">
        <label class="batch-opt-field">
          <span>הנחיה לסוכן (אופציונלי)</span>
          <input
            type="text"
            class="form-input"
            data-field="guidance"
            dir="auto"
            value="${row.guidance}"
            placeholder="למשל: גרסה אקוסטית, בלי הדקלום בהתחלה, מתוך ההופעה..."
          />
        </label>
        <label class="batch-opt-field">
          <span>מילים התחלתיות (אופציונלי)</span>
          <textarea
            class="form-input batch-lyrics-input"
            rows="2"
            data-field="lyrics"
            dir="auto"
            placeholder="הדבק מילים כאן אם יש לך, או השאר ריק כדי שהסוכן יחפש אוטומטית..."
          >${row.lyrics ?? ""}</textarea>
        </label>
      </div>
    </div>
  `;
}

function renderDraftRowHtml(row: BatchDraftRow, idx: number, val: BatchRowValidation | undefined): SafeHtml {
  const isBlank = !!val?.isBlank;
  const isRowSkipped = !!val && !isBlank && row.skip;
  const isRowInvalid = !!val && !isBlank && !row.skip && (val.missingTitle || val.missingArtist);
  const hasExtras = hasBatchRowExtras(row);
  const pinnedK = hasPinnedKaraokeSource(row);
  const showArtistRow = activeArtistRowId === row.id && artistLookupState !== "idle";
  const isTrailingBlank = idx === draftRows.length - 1 && isBlank;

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
          ${pinnedK ? "disabled" : ""}
          title="${pinnedK ? "נבחרה גרסת קריוקי ידנית — מצב שתי גרסאות" : "בחר מצב שמע לשיר זה"}"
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
            title="אפשרויות מתקדמות: קובץ שמע, קישור או חיפוש ביוטיוב, מילים והנחיה לסוכן"
            aria-expanded="${String(!!row.expanded)}"
          >
            ${icon("sliders")}
            ${hasExtras ? html`<span class="batch-opts-dot" aria-hidden="true"></span>` : ""}
          </button>
          <button
            type="button"
            class="icon-btn icon-btn-sm icon-btn-ghost icon-btn-danger"
            data-action="remove-row"
            title="${isTrailingBlank ? "שורה ריקה להוספת שיר חדש" : "הסר שורה"}"
            aria-label="הסר שורה"
            ${isTrailingBlank ? "disabled" : ""}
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
            <td colspan="6">${renderRowOptionsPanel(row)}</td>
          </tr>
        `
        : ""
    }
  `;
}

function renderDraftTable(): void {
  const tbody = $("batch-draft-table-body");
  reconcileTrailingBlankRow(draftRows, () => createDraftRow());
  const summary = validateBatchDraft(draftRows, app.songs);

  setHtml(tbody, html`${draftRows.map((row, idx) => renderDraftRowHtml(row, idx, summary.validations.get(row.id)))}`);

  syncDraftFooter(summary);
}

/** Updates a single draft row's validation cell, mode lock, expanded source indicators, and trailing blank row in-place without disturbing focus. */
function syncDraftRowInPlace(rowId: string): void {
  const row = draftRows.find((r) => r.id === rowId);
  if (!row) return;

  const { appended, removedIds } = reconcileTrailingBlankRow(draftRows, () => createDraftRow());
  const summary = validateBatchDraft(draftRows, app.songs);
  const tbody = $("batch-draft-table-body");

  for (const id of removedIds) {
    tbody.querySelector(`tr.batch-draft-row[data-row-id="${id}"]`)?.remove();
    tbody.querySelector(`tr.batch-artist-row[data-artist-row-for="${id}"]`)?.remove();
    tbody.querySelector(`tr.batch-options-row[data-options-for="${id}"]`)?.remove();
  }

  if (appended) {
    const temp = document.createElement("tbody");
    setHtml(temp, renderDraftRowHtml(appended, draftRows.length - 1, summary.validations.get(appended.id)));
    tbody.append(...Array.from(temp.children));
  }

  const val = summary.validations.get(rowId);
  const pinnedK = hasPinnedKaraokeSource(row);
  const isTrailingBlank = draftRows[draftRows.length - 1]?.id === rowId && isBatchRowBlank(row);
  const tr = tbody.querySelector<HTMLTableRowElement>(`tr.batch-draft-row[data-row-id="${rowId}"]`);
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
      modeEl.disabled = pinnedK;
      modeEl.title = pinnedK ? "נבחרה גרסת קריוקי ידנית — מצב שתי גרסאות" : "בחר מצב שמע לשיר זה";
    }

    const statusCell = tr.querySelector<HTMLElement>("[data-status-cell]");
    if (statusCell) setHtml(statusCell, renderStatusCellHtml(row, val));

    const optsBtn = tr.querySelector<HTMLButtonElement>('button[data-action="toggle-options"]');
    if (optsBtn) {
      const hasExtras = hasBatchRowExtras(row);
      optsBtn.classList.toggle("is-active-opts", !!row.expanded || hasExtras);
      optsBtn.classList.toggle("icon-btn-ghost", !(row.expanded || hasExtras));
      setHtml(optsBtn, html`${icon("sliders")}${hasExtras ? html`<span class="batch-opts-dot" aria-hidden="true"></span>` : ""}`);
    }

    const removeBtn = tr.querySelector<HTMLButtonElement>('button[data-action="remove-row"]');
    if (removeBtn) {
      removeBtn.disabled = isTrailingBlank;
      removeBtn.title = isTrailingBlank ? "שורה ריקה להוספת שיר חדש" : "הסר שורה";
    }
  }

  const optsTr = tbody.querySelector<HTMLTableRowElement>(`tr.batch-options-row[data-options-for="${rowId}"]`);
  if (optsTr) {
    const canSearch = canStartAiPrepare(row.title, row.artist);
    for (const kind of ["karaoke", "singer"] as const) {
      const isKaraoke = kind === "karaoke";
      const file = isKaraoke ? (row.karaoke_file ?? null) : (row.singer_file ?? null);
      const url = isKaraoke ? row.karaoke_url : row.singer_url;
      const pickedTitle = isKaraoke ? row.karaoke_picked_title : row.singer_picked_title;
      const statusText = formatSourceSelectionStatus(file, url, pickedTitle);

      const statusEl = optsTr.querySelector<HTMLElement>(`[data-source-status="${kind}"]`);
      if (statusEl) {
        statusEl.textContent = statusText;
        statusEl.title = statusText;
        statusEl.className = `source-status${statusText ? " ok" : ""}`;
      }
      const clearBtn = optsTr.querySelector<HTMLButtonElement>(`[data-source-clear="${kind}"]`);
      if (clearBtn) clearBtn.hidden = !statusText;

      const picker = optsTr.querySelector<HTMLElement>(`[data-source-picker="${kind}"]`);
      if (picker) {
        picker.classList.toggle("has-file", !!file);
        const nameEl = picker.querySelector<HTMLElement>(".file-picker-name");
        if (nameEl) nameEl.textContent = file ? file.name : nameEl.dataset.placeholder || "בחר קובץ שמע…";
      }

      const searchBtn = optsTr.querySelector<HTMLButtonElement>(`[data-source-search="${kind}"]`);
      if (searchBtn) searchBtn.disabled = !canSearch;
      const hintEl = optsTr.querySelector<HTMLElement>(`[data-source-hint="${kind}"]`);
      if (hintEl) hintEl.hidden = canSearch;
    }

    const lockNote = optsTr.querySelector<HTMLElement>("[data-mode-lock-note]");
    if (lockNote) lockNote.hidden = !pinnedK;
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

  // Drop blank placeholder rows before appending parsed items (renderDraftTable adds 1 trailing blank row)
  const nonEmpty = draftRows.filter((r) => !isBatchRowBlank(r));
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
  const activeRows = draftRows.filter((r) => !summary.validations.get(r.id)?.isBlank);
  const items: BatchItemInput[] = activeRows.map((r) => ({
    title: r.title.trim(),
    artist: r.artist.trim(),
    audio_mode: hasPinnedKaraokeSource(r) ? "two_versions" : r.audio_mode,
    ...(!r.karaoke_file && r.karaoke_url.trim() ? { karaoke_url: r.karaoke_url.trim() } : {}),
    ...(!r.singer_file && r.singer_url.trim() ? { singer_url: r.singer_url.trim() } : {}),
    ...((r.lyrics ?? "").trim() ? { lyrics: (r.lyrics ?? "").trim() } : {}),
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
    const hasFiles = activeRows.some((r) => !r.skip && (r.karaoke_file || r.singer_file));
    let res: Response;
    if (hasFiles) {
      const form = new FormData();
      form.append("items", JSON.stringify(items));
      activeRows.forEach((r, idx) => {
        if (r.skip) return;
        if (r.karaoke_file) form.append(`karaoke_file_${idx}`, r.karaoke_file, r.karaoke_file.name);
        if (r.singer_file) form.append(`singer_file_${idx}`, r.singer_file, r.singer_file.name);
      });
      res = await fetch("/api/ai/prepare-batch", { method: "POST", body: form });
    } else {
      res = await fetch("/api/ai/prepare-batch", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ items }),
      });
    }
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

function isDashTooltipTargetTruncated(el: HTMLElement): boolean {
  if (el.scrollWidth > el.clientWidth + 1) return true;
  if (el.classList.contains("batch-song-cell")) {
    const strong = el.querySelector<HTMLElement>("strong");
    if (strong && strong.scrollWidth > strong.clientWidth + 1) return true;
    const artist = el.querySelector<HTMLElement>(".batch-song-artist");
    if (artist && artist.scrollWidth > artist.clientWidth + 1) return true;
  }
  return false;
}

function syncDashRowTruncation(root: ParentNode): void {
  root.querySelectorAll<HTMLElement>("[data-dash-tooltip]").forEach((el) => {
    const truncated = isDashTooltipTargetTruncated(el);
    el.classList.toggle("is-truncated", truncated);
    if (truncated) {
      if (!el.hasAttribute("tabindex")) el.setAttribute("tabindex", "0");
    } else if (el.hasAttribute("tabindex")) {
      el.removeAttribute("tabindex");
    }
  });
}

function positionDashTooltip(anchor: HTMLElement, pop: HTMLElement): void {
  const rect = anchor.getBoundingClientRect();
  if (rect.width <= 0 || rect.height <= 0) {
    hideDashTooltip();
    return;
  }
  const rtl = getComputedStyle(anchor).direction === "rtl";
  const pos = computeDashTooltipPosition({
    trigger: rect,
    tooltipWidth: pop.offsetWidth || 320,
    tooltipHeight: pop.offsetHeight || 48,
    viewportWidth: window.innerWidth,
    viewportHeight: window.innerHeight,
    rtl,
  });
  pop.classList.toggle("is-below", pos.below);
  pop.style.left = `${pos.left}px`;
  pop.style.top = `${pos.top}px`;
}

function hideDashTooltip(): void {
  clearTimeout(dashTooltipShowTimer);
  clearTimeout(dashTooltipHideTimer);
  dashTooltipShowTimer = undefined;
  dashTooltipHideTimer = undefined;
  dashTooltipOpen = false;
  dashTooltipRowId = null;
  dashTooltipField = null;
  dashTooltipAnchor = null;

  const pop = $("batch-dash-tooltip");
  if ("hidePopover" in pop && typeof pop.hidePopover === "function") {
    try {
      if (pop.matches(":popover-open")) {
        pop.hidePopover();
      }
    } catch {
      // ignore if already closed
    }
  }
  pop.classList.remove("is-open", "is-below");
}

function showDashTooltip(anchor: HTMLElement): void {
  clearTimeout(dashTooltipShowTimer);
  clearTimeout(dashTooltipHideTimer);
  dashTooltipShowTimer = undefined;
  dashTooltipHideTimer = undefined;

  const text = anchor.dataset.dashTooltip?.trim() ?? "";
  if (!text || !anchor.isConnected || !isDashTooltipTargetTruncated(anchor)) {
    hideDashTooltip();
    return;
  }

  const pop = $("batch-dash-tooltip");
  dashTooltipAnchor = anchor;
  dashTooltipRowId = anchor.closest<HTMLTableRowElement>("tr[data-dash-row-id]")?.dataset.dashRowId ?? null;
  dashTooltipField = anchor.dataset.dashTooltipField ?? null;
  pop.textContent = text;

  if ("showPopover" in pop && typeof pop.showPopover === "function") {
    try {
      if (!pop.matches(":popover-open")) {
        pop.showPopover();
      }
    } catch {
      pop.classList.add("is-open");
    }
  }
  pop.classList.add("is-open");
  dashTooltipOpen = true;
  positionDashTooltip(anchor, pop);
}

function scheduleShowDashTooltip(anchor: HTMLElement, immediate: boolean): void {
  clearTimeout(dashTooltipHideTimer);
  clearTimeout(dashTooltipShowTimer);
  dashTooltipHideTimer = undefined;
  if (immediate || dashTooltipOpen) {
    showDashTooltip(anchor);
    return;
  }
  dashTooltipShowTimer = setTimeout(() => {
    dashTooltipShowTimer = undefined;
    showDashTooltip(anchor);
  }, DASH_TOOLTIP_SHOW_DELAY_MS);
}

function scheduleHideDashTooltip(): void {
  clearTimeout(dashTooltipShowTimer);
  clearTimeout(dashTooltipHideTimer);
  dashTooltipShowTimer = undefined;
  dashTooltipHideTimer = setTimeout(() => {
    dashTooltipHideTimer = undefined;
    hideDashTooltip();
  }, DASH_TOOLTIP_HIDE_DELAY_MS);
}

function refreshActiveDashTooltip(): void {
  if (!dashTooltipOpen) return;
  let anchor = dashTooltipAnchor;
  if ((!anchor || !anchor.isConnected) && dashTooltipRowId && dashTooltipField) {
    const tbody = $("batch-dash-table-body");
    const rowEl = Array.from(tbody.children).find(
      (el): el is HTMLTableRowElement => el instanceof HTMLTableRowElement && el.dataset.dashRowId === dashTooltipRowId,
    );
    anchor = rowEl?.querySelector<HTMLElement>(`[data-dash-tooltip-field="${dashTooltipField}"]`) ?? null;
  }
  if (!anchor || !anchor.isConnected || !isDashTooltipTargetTruncated(anchor)) {
    hideDashTooltip();
    return;
  }
  const text = anchor.dataset.dashTooltip?.trim() ?? "";
  if (!text) {
    hideDashTooltip();
    return;
  }
  dashTooltipAnchor = anchor;
  const pop = $("batch-dash-tooltip");
  if (pop.textContent !== text) {
    pop.textContent = text;
  }
  positionDashTooltip(anchor, pop);
}

function renderRowStageCell(row: BatchRowSnapshot): SafeHtml {
  const meta = batchRowStatusMeta(row.status);
  const pct = typeof row.progress === "number" && Number.isFinite(row.progress) ? Math.max(0, Math.min(100, Math.round(row.progress * 100))) : null;
  const showTurn = row.status === "in_progress" && row.turn > 0;
  const subText =
    row.status === "failed"
      ? row.error || row.stage
      : row.status === "needs_review" || row.status === "needs_attention" || row.status === "approved"
        ? row.error || row.summary_he || row.stage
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
        ${subText ? html`<span class="batch-stage-sub" dir="auto" data-dash-tooltip="${subText}" data-dash-tooltip-field="stage">${subText}</span>` : ""}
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

function renderDashRowCells(row: BatchRowSnapshot): SafeHtml {
  const costText = row.cost_usd > 0 ? formatPrepCost(row.cost_usd) : "—";
  const elapsedText = row.elapsed_seconds > 0 ? formatClock(row.elapsed_seconds) : "—";
  const modeLabel = row.audio_mode === "two_versions" ? "שתי גרסאות" : "הסרת שירה";
  const songTooltip = `${row.title} — ${row.artist} (${modeLabel})`;
  return html`
    <td class="col-num">${row.row_index + 1}</td>
    <td class="col-song">
      <div class="batch-song-cell" data-dash-tooltip="${songTooltip}" data-dash-tooltip-field="song">
        <strong dir="auto">${row.title}</strong>
        <span class="batch-song-sep" aria-hidden="true">—</span>
        <span class="batch-song-artist" dir="auto">${row.artist}</span>
      </div>
    </td>
    <td class="col-stage">${renderRowStageCell(row)}</td>
    <td class="col-elapsed"><bdi dir="ltr">${elapsedText}</bdi></td>
    <td class="col-cost"><bdi dir="ltr">${costText}</bdi></td>
    <td class="col-row-action">${renderRowActionCell(row)}</td>
  `;
}

function renderDashboardRows(rows: BatchRowSnapshot[]): void {
  const tbody = $("batch-dash-table-body");
  const existingById = new Map<string, HTMLTableRowElement>();
  for (const child of Array.from(tbody.children)) {
    if (child instanceof HTMLTableRowElement && child.dataset.dashRowId) {
      existingById.set(child.dataset.dashRowId, child);
    }
  }

  const keepRows: HTMLTableRowElement[] = [];
  const dirtyRows: HTMLTableRowElement[] = [];
  for (const row of rows) {
    const cellsHtml = renderDashRowCells(row);
    const rowClass = `batch-dash-row is-${row.status}`;
    const renderKey = `${rowClass}\0${cellsHtml.value}`;
    let tr = existingById.get(row.row_id);
    if (!tr) {
      tr = document.createElement("tr");
      tr.dataset.dashRowId = row.row_id;
    }
    if (dashRowHtmlCache.get(tr) !== renderKey) {
      tr.className = rowClass;
      setHtml(tr, cellsHtml);
      dashRowHtmlCache.set(tr, renderKey);
      dirtyRows.push(tr);
    }
    keepRows.push(tr);
  }

  const keepSet = new Set(keepRows);
  for (const child of Array.from(tbody.children)) {
    if (!(child instanceof HTMLTableRowElement) || !keepSet.has(child)) {
      child.remove();
    }
  }
  keepRows.forEach((tr, idx) => {
    const current = tbody.children[idx];
    if (current !== tr) {
      tbody.insertBefore(tr, current ?? null);
    }
  });

  for (const tr of dirtyRows) {
    syncDashRowTruncation(tr);
  }
  refreshActiveDashTooltip();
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

  // Dashboard table rows (compact single-line layout, patched in place to keep hover/focus stable)
  renderDashboardRows(batch.rows);
}

export async function openBatchSongInStudio(songId: string, options?: { silent?: boolean }): Promise<void> {
  let song: Song | undefined;
  try {
    const res = await fetch(`/api/songs/${encodeURIComponent(songId)}`);
    if (res.ok) {
      song = (await res.json()) as Song;
      const idx = app.songs.findIndex((s) => s.id === song!.id);
      if (idx >= 0) app.songs[idx] = song;
    }
  } catch {
    // fall back to cached song list
  }
  if (!song) {
    song = app.songs.find((s) => s.id === songId);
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

export async function reconnectActiveBatch(): Promise<void> {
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
    draftRows = [createDraftRow()];
  } else {
    for (const row of draftRows) syncRowDuplicateDefault(row);
  }
  setViewMode("setup");
  renderDraftTable();
}

export function openBatchPreparationTab(preferDashboard = false): void {
  const showDash = preferDashboard && !!activeBatch ? true : isBatchLive(activeBatch) || hasPendingReviews(activeBatch);
  setViewMode(showDash && activeBatch ? "dashboard" : "setup");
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
      draftRows = [createDraftRow()];
    }
    showSetupError("");
    setViewMode("setup");
    renderDraftTable();
  };
  $("btn-batch-new-list").addEventListener("click", () => {
    if (!isBatchLive(activeBatch)) {
      draftRows = [createDraftRow()];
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
      if (!hasPinnedKaraokeSource(row)) row.audio_mode = mode;
    }
    renderDraftTable();
  });

  // Row toolbar actions
  $("btn-batch-clear-rows").addEventListener("click", () => {
    draftRows = [createDraftRow()];
    $("batch-paste-feedback").textContent = "";
    showSetupError("");
    clearArtistLookup();
    renderDraftTable();
  });

  // Draft table delegated interactions
  const draftBody = $("batch-draft-table-body");

  const setRowSourceTabDom = (rowId: string, kind: "karaoke" | "singer", pane: BatchSourcePane) => {
    const row = draftRows.find((r) => r.id === rowId);
    if (!row) return;
    if (kind === "karaoke") row.karaoke_tab = pane;
    else row.singer_tab = pane;
    const box = draftBody.querySelector<HTMLElement>(`tr.batch-options-row[data-options-for="${rowId}"] [data-source-box="${kind}"]`);
    if (!box) return;
    box.querySelectorAll<HTMLElement>(".source-tab").forEach((t) => t.classList.toggle("active", t.dataset.pane === pane));
    box.querySelectorAll<HTMLElement>(".source-pane").forEach((p) => {
      p.hidden = p.dataset.pane !== pane;
    });
  };

  const triggerRowSourceSearch = (rowId: string, kind: "karaoke" | "singer") => {
    const row = draftRows.find((r) => r.id === rowId);
    if (!row || !canStartAiPrepare(row.title, row.artist)) return;
    const request = kind === "karaoke" ? (row.karaoke_request ?? "") : (row.singer_request ?? "");
    void findVersionWithCallback({
      kind,
      title: row.title,
      artist: row.artist,
      request,
      onPick: ({ url, title: pickedTitle }) => {
        const liveRow = draftRows.find((r) => r.id === rowId);
        if (!liveRow) return;
        if (kind === "karaoke") {
          liveRow.karaoke_file = null;
          liveRow.karaoke_url = url;
          liveRow.karaoke_picked_title = pickedTitle;
          liveRow.karaoke_tab = "link";
          liveRow.audio_mode = "two_versions";
        } else {
          liveRow.singer_file = null;
          liveRow.singer_url = url;
          liveRow.singer_picked_title = pickedTitle;
          liveRow.singer_tab = "link";
        }
        const box = draftBody.querySelector<HTMLElement>(`tr.batch-options-row[data-options-for="${rowId}"] [data-source-box="${kind}"]`);
        if (box) {
          const urlInput = box.querySelector<HTMLInputElement>(`input[data-field="${kind}_url"]`);
          if (urlInput) urlInput.value = url;
          const fileInput = box.querySelector<HTMLInputElement>(`input[data-source-file="${kind}"]`);
          if (fileInput) fileInput.value = "";
        }
        setRowSourceTabDom(rowId, kind, "link");
        syncDraftRowInPlace(rowId);
      },
    });
  };

  draftBody.addEventListener("input", (e) => {
    const target = e.target as HTMLInputElement | HTMLTextAreaElement;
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
      if (e.isTrusted) row.karaoke_picked_title = "";
      if (row.karaoke_url.trim()) {
        row.karaoke_file = null;
        row.audio_mode = "two_versions";
        const fileEl = tr?.querySelector<HTMLInputElement>('input[data-source-file="karaoke"]');
        if (fileEl) fileEl.value = "";
      }
      syncDraftRowInPlace(rowId);
    } else if (field === "singer_url") {
      row.singer_url = target.value;
      if (e.isTrusted) row.singer_picked_title = "";
      if (row.singer_url.trim()) {
        row.singer_file = null;
        const fileEl = tr?.querySelector<HTMLInputElement>('input[data-source-file="singer"]');
        if (fileEl) fileEl.value = "";
      }
      syncDraftRowInPlace(rowId);
    } else if (field === "karaoke_request") {
      row.karaoke_request = target.value;
    } else if (field === "singer_request") {
      row.singer_request = target.value;
    } else if (field === "lyrics") {
      row.lyrics = target.value;
      syncDraftRowInPlace(rowId);
    } else if (field === "guidance") {
      row.guidance = target.value;
      syncDraftRowInPlace(rowId);
    }
  });

  draftBody.addEventListener("change", (e) => {
    const target = e.target as HTMLInputElement | HTMLSelectElement;
    const tr = target.closest<HTMLTableRowElement>("tr[data-row-id], tr[data-options-for]");
    const rowId = tr?.dataset.rowId ?? tr?.dataset.optionsFor;
    if (!rowId) return;
    const row = draftRows.find((r) => r.id === rowId);
    if (!row) return;

    const sourceFileKind = target instanceof HTMLInputElement ? target.dataset.sourceFile : undefined;
    if (sourceFileKind === "karaoke" || sourceFileKind === "singer") {
      const picked = target instanceof HTMLInputElement ? (target.files?.[0] ?? null) : null;
      if (sourceFileKind === "karaoke") {
        row.karaoke_file = picked;
        if (picked) {
          row.karaoke_url = "";
          row.karaoke_picked_title = "";
          row.audio_mode = "two_versions";
          const urlEl = tr?.querySelector<HTMLInputElement>('input[data-field="karaoke_url"]');
          if (urlEl) urlEl.value = "";
        }
      } else {
        row.singer_file = picked;
        if (picked) {
          row.singer_url = "";
          row.singer_picked_title = "";
          const urlEl = tr?.querySelector<HTMLInputElement>('input[data-field="singer_url"]');
          if (urlEl) urlEl.value = "";
        }
      }
      syncDraftRowInPlace(rowId);
      return;
    }

    const field = target.dataset.field;
    if (!field) return;
    if (field === "audio_mode") {
      row.audio_mode = target.value === "two_versions" ? "two_versions" : "singer_only";
      syncDraftRowInPlace(rowId);
    } else if (field === "skip" && target instanceof HTMLInputElement) {
      row.skip = target.checked;
      row.skipTouched = true;
      syncDraftRowInPlace(rowId);
    }
  });

  draftBody.addEventListener("keydown", (e) => {
    if (e.key !== "Enter") return;
    const target = e.target as HTMLInputElement;
    const field = target.dataset.field;
    if (field !== "karaoke_request" && field !== "singer_request") return;
    e.preventDefault();
    const tr = target.closest<HTMLTableRowElement>("tr[data-options-for]");
    const rowId = tr?.dataset.optionsFor;
    if (rowId) triggerRowSourceSearch(rowId, field === "karaoke_request" ? "karaoke" : "singer");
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

    const tabBtn = target.closest<HTMLButtonElement>("[data-source-tab]");
    if (tabBtn) {
      const tr = tabBtn.closest<HTMLTableRowElement>("tr[data-options-for]");
      const rowId = tr?.dataset.optionsFor;
      const kind = tabBtn.dataset.sourceTab as "karaoke" | "singer" | undefined;
      const pane = tabBtn.dataset.pane as BatchSourcePane | undefined;
      if (rowId && (kind === "karaoke" || kind === "singer") && (pane === "file" || pane === "link" || pane === "search")) {
        setRowSourceTabDom(rowId, kind, pane);
      }
      return;
    }

    const clearBtn = target.closest<HTMLButtonElement>("[data-source-clear]");
    if (clearBtn) {
      const tr = clearBtn.closest<HTMLTableRowElement>("tr[data-options-for]");
      const rowId = tr?.dataset.optionsFor;
      const kind = clearBtn.dataset.sourceClear as "karaoke" | "singer" | undefined;
      const row = rowId ? draftRows.find((r) => r.id === rowId) : undefined;
      if (row && (kind === "karaoke" || kind === "singer")) {
        if (kind === "karaoke") {
          row.karaoke_file = null;
          row.karaoke_url = "";
          row.karaoke_picked_title = "";
          row.karaoke_request = "";
        } else {
          row.singer_file = null;
          row.singer_url = "";
          row.singer_picked_title = "";
          row.singer_request = "";
        }
        const box = tr?.querySelector<HTMLElement>(`[data-source-box="${kind}"]`);
        if (box) {
          const fileEl = box.querySelector<HTMLInputElement>(`input[data-source-file="${kind}"]`);
          if (fileEl) fileEl.value = "";
          const urlEl = box.querySelector<HTMLInputElement>(`input[data-field="${kind}_url"]`);
          if (urlEl) urlEl.value = "";
          const reqEl = box.querySelector<HTMLInputElement>(`input[data-field="${kind}_request"]`);
          if (reqEl) reqEl.value = "";
        }
        syncDraftRowInPlace(row.id);
      }
      return;
    }

    const searchBtn = target.closest<HTMLButtonElement>("[data-source-search]");
    if (searchBtn) {
      const tr = searchBtn.closest<HTMLTableRowElement>("tr[data-options-for]");
      const rowId = tr?.dataset.optionsFor;
      const kind = searchBtn.dataset.sourceSearch as "karaoke" | "singer" | undefined;
      if (rowId && (kind === "karaoke" || kind === "singer")) {
        triggerRowSourceSearch(rowId, kind);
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

  // Dashboard row actions & truncated-text hover/focus popover tooltip
  const dashBody = $("batch-dash-table-body");
  const dashTooltip = $("batch-dash-tooltip");

  dashBody.addEventListener("click", (e) => {
    const target = e.target as HTMLElement;
    const openBtn = target.closest<HTMLButtonElement>("[data-open-song]");
    if (openBtn?.dataset.openSong) {
      hideDashTooltip();
      void openBatchSongInStudio(openBtn.dataset.openSong);
      return;
    }
    const retryBtn = target.closest<HTMLButtonElement>("[data-retry-row]");
    if (retryBtn?.dataset.retryRow && activeBatch) {
      hideDashTooltip();
      retryBtn.disabled = true;
      void postBatchAction(
        `/api/ai/prepare-batch/${encodeURIComponent(activeBatch.batch_id)}/rows/${encodeURIComponent(retryBtn.dataset.retryRow)}/retry`,
        "הפעלת ניסיון חוזר לשיר נכשלה",
      );
    }
  });

  dashBody.addEventListener("pointerover", (e) => {
    const trigger = (e.target as HTMLElement).closest<HTMLElement>("[data-dash-tooltip]");
    if (!trigger || !isDashTooltipTargetTruncated(trigger)) return;
    if (trigger === dashTooltipAnchor && dashTooltipOpen) {
      clearTimeout(dashTooltipHideTimer);
      dashTooltipHideTimer = undefined;
      return;
    }
    scheduleShowDashTooltip(trigger, false);
  });

  dashBody.addEventListener("pointerout", (e) => {
    const trigger = (e.target as HTMLElement).closest<HTMLElement>("[data-dash-tooltip]");
    if (!trigger) return;
    const related = e.relatedTarget as Node | null;
    if (related && (trigger.contains(related) || dashTooltip.contains(related))) return;
    scheduleHideDashTooltip();
  });

  dashTooltip.addEventListener("pointerenter", () => {
    clearTimeout(dashTooltipHideTimer);
    dashTooltipHideTimer = undefined;
  });

  dashTooltip.addEventListener("pointerleave", (e) => {
    const related = e.relatedTarget as Node | null;
    if (related && dashTooltipAnchor?.contains(related)) return;
    scheduleHideDashTooltip();
  });

  dashBody.addEventListener("focusin", (e) => {
    const trigger = (e.target as HTMLElement).closest<HTMLElement>("[data-dash-tooltip]");
    if (trigger && isDashTooltipTargetTruncated(trigger)) {
      scheduleShowDashTooltip(trigger, true);
    }
  });

  dashBody.addEventListener("focusout", (e) => {
    const related = e.relatedTarget as Node | null;
    if (related && dashTooltip.contains(related)) return;
    hideDashTooltip();
  });

  document.addEventListener("keydown", (e) => {
    if (e.key === "Escape" && dashTooltipOpen) {
      hideDashTooltip();
    }
  });

  window.addEventListener(
    "scroll",
    () => {
      if (dashTooltipOpen) hideDashTooltip();
    },
    { passive: true, capture: true },
  );

  window.addEventListener("resize", () => {
    if (dashTooltipOpen) hideDashTooltip();
  });

  if (typeof ResizeObserver !== "undefined") {
    const dashTable = dashBody.closest("table") ?? dashBody;
    const ro = new ResizeObserver(() => {
      syncDashRowTruncation(dashBody);
      refreshActiveDashTooltip();
    });
    ro.observe(dashTable);
  }

  // Reconnect if a batch was already running before page refresh
  void reconnectActiveBatch();
}
