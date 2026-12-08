import { $, icon } from "./dom.ts";
import { formatIsoDateHe } from "./format.ts";
import { NO_HTML, SafeHtml, html } from "./html.ts";
import { formatQualitySummary } from "./timing-results.ts";
import type { ForcedAlignmentQuality } from "./timing-results.ts";
import type { AiCost, TranscriptionUsage } from "./types.ts";

// The dialog every AI feature shares: a progress view while the server works, then the result and what it cost.

const AI_MODALITY_LABELS: Record<string, string> = { video: "וידאו", audio: "שמע", text: "טקסט", image: "תמונה" };
let aiTimerInterval: ReturnType<typeof setInterval> | undefined;

// AI costs are computed in dollars by the server and shown in shekels. The rate comes from a free
// no-key API at startup; if it is unreachable the fixed fallback rate is used.
const FALLBACK_USD_ILS = 3.1;
let usdToIls = FALLBACK_USD_ILS;
let usdToIlsLive = false;

async function loadUsdRate(): Promise<void> {
  try {
    const res = await fetch("https://open.er-api.com/v6/latest/USD");
    const rate = (await res.json()).rates?.ILS;
    if (typeof rate === "number" && rate > 0.5 && rate < 20) {
      usdToIls = rate;
      usdToIlsLive = true;
    }
  } catch (_) {
    /* keep the fallback rate */
  }
}
loadUsdRate();

function formatUsd(amount: number): string {
  const ils = amount * usdToIls;
  return `₪${ils.toFixed(ils < 0.1 ? 4 : 3)}`;
}

/** The shared dialog's heading and the "usually takes" line, which differ per operation */
export interface AiDialogText {
  title: string;
  usual: string;
}
export const AI_DIALOG_TIMING: AiDialogText = { title: "תזמון מילים אוטומטי", usual: "זה לוקח בדרך כלל חצי דקה עד דקה." };
export const AI_DIALOG_REMATCH: AiDialogText = { title: "תזמון מילים אוטומטי", usual: "גרסת הזמר כבר תומללה — זה לוקח בדרך כלל שניות בודדות." };
export const AI_DIALOG_LYRICS: AiDialogText = { title: "חיפוש מילים", usual: "זה לוקח בדרך כלל כמה שניות." };
export const AI_DIALOG_BACKGROUND: AiDialogText = { title: "יצירת רקע", usual: "זה לוקח בדרך כלל חצי דקה." };
export const AI_DIALOG_KARAOKE: AiDialogText = { title: "חיפוש גרסת קריוקי", usual: "זה לוקח בדרך כלל כמה שניות." };
export const AI_DIALOG_SINGER: AiDialogText = { title: "חיפוש הקליפ המקורי", usual: "זה לוקח בדרך כלל כמה שניות." };

export function setAiDialogText({ title, usual }: AiDialogText): void {
  $("ai-modal-title").innerText = title;
  $("ai-modal-usual").innerText = usual;
}

export function showAiProgress(message: string): void {
  $("ai-modal-progress-text").innerText = message;
  $("ai-modal-progress").hidden = false;
  $("ai-modal-result").hidden = true;
  $("ai-modal-close").hidden = true;
  const elapsed = $("ai-modal-elapsed");
  const started = Date.now();
  elapsed.innerText = "0";
  clearInterval(aiTimerInterval);
  aiTimerInterval = setInterval(() => {
    elapsed.innerText = String(Math.floor((Date.now() - started) / 1000));
  }, 1000);
  $("ai-timing-modal").classList.add("active");
}

/** Updates the progress copy while an AI step transitions to a follow-up phase (keeps the elapsed timer running) */
export function updateAiProgress(message: string, usual?: string): void {
  $("ai-modal-progress-text").innerText = message;
  if (usual !== undefined) $("ai-modal-usual").innerText = usual;
}

export function showAiResult(content: SafeHtml): void {
  clearInterval(aiTimerInterval);
  $("ai-modal-progress").hidden = true;
  const result = $("ai-modal-result");
  result.innerHTML = content.value;
  result.hidden = false;
  $("ai-modal-close").hidden = false;
}

/** Closes the AI modal cleanly (used when auto-dismissing a clean timing run or handing off to the lyrics audit modal) */
export function hideAiModal(): void {
  clearInterval(aiTimerInterval);
  $("ai-timing-modal").classList.remove("active");
}

/** The result of an AI call that failed */
export function showAiError(error: unknown): void {
  showAiResult(html`<p class="result-status error">${icon("x-circle")} ${(error as Error).message}</p>`);
}

/** A list of things the user should know about (empty: nothing) */
export function renderAiWarnings(notes: readonly string[]): SafeHtml {
  if (!notes.length) return NO_HTML;
  return html`<div class="ai-warnings">${notes.map((n) => html`<div>${icon("alert")}<span>${n}</span></div>`)}</div>`;
}

export function renderAiCost(cost: AiCost): SafeHtml {
  const modalities = Object.entries(cost.input_tokens_by_modality || {})
    .map(([name, n]) => `${AI_MODALITY_LABELS[name] || name} ${n.toLocaleString("en-US")}`)
    .join(" · ");
  const splitThinking = cost.thinking_price_per_million !== undefined && cost.thinking_cost_usd !== undefined;
  const thinking = !splitThinking && cost.thinking_tokens ? ` + ${cost.thinking_tokens.toLocaleString("en-US")} חשיבה` : "";
  const thinkingRow =
    splitThinking && cost.thinking_tokens
      ? html`
      <tr>
        <td>חשיבה: ${cost.thinking_tokens.toLocaleString("en-US")} טוקנים<br>
            <small>$${cost.thinking_price_per_million} למיליון טוקנים</small></td>
        <td>${formatUsd(cost.thinking_cost_usd!)}</td>
      </tr>`
      : "";
  const outputCostUsd = splitThinking ? Math.max(0, cost.output_cost_usd - cost.thinking_cost_usd!) : cost.output_cost_usd;
  const promo = cost.price_valid_through ? ` מחיר המבצע בתוקף עד ${formatIsoDateHe(cost.price_valid_through)}, ואז התעריף מוכפל.` : "";
  // Only requests with Google Search grounding carry a search part
  const search =
    cost.search_query_count === undefined
      ? ""
      : html`
      <tr>
        <td>חיפושי Google: ${cost.search_query_count}<br>
            <small>$${cost.search_price_per_1000} לאלף חיפושים. ${cost.search_free_per_month!.toLocaleString("en-US")} הראשונים בכל חודש חינם, ולכן לא נכלל בסכום</small></td>
        <td><s class="cost-struck">${formatUsd(cost.search_cost_usd!)}</s></td>
      </tr>`;
  return html`
    <div class="ai-result-cost">${formatUsd(cost.total_cost_usd)}</div>
    <table class="ai-cost-table">
      <tr>
        <td>קלט: ${cost.input_tokens.toLocaleString("en-US")} טוקנים${modalities ? ` (${modalities})` : ""}<br>
            <small>$${cost.input_price_per_million} למיליון טוקנים</small></td>
        <td>${formatUsd(cost.input_cost_usd)}</td>
      </tr>${thinkingRow}
      <tr>
        <td>פלט: ${cost.output_tokens.toLocaleString("en-US")} טוקנים${thinking}<br>
            <small>$${cost.output_price_per_million} למיליון טוקנים</small></td>
        <td>${formatUsd(outputCostUsd)}</td>
      </tr>${search}
    </table>
    <p class="ai-note">
      זה המחיר לפי התעריף בתשלום של ${cost.model}.${promo}
      הסכומים בשקלים לפי $1 = ₪${usdToIls.toFixed(2)}${usdToIlsLive ? "" : " (שער קבוע, השער העדכני לא זמין)"}; התעריפים ליחידה מוצגים בדולרים.
      אם המפתח שלך בתוכנית החינמית של Google AI Studio, לא תחויב בפועל.
    </p>`;
}

/** Summary of Forced Alignment fit quality, including any verses or lines that were not cleanly fitted */
export function renderForcedAlignmentQuality(q: ForcedAlignmentQuality | undefined): SafeHtml {
  if (!q) return NO_HTML;
  const summary = formatQualitySummary(q);
  const issues: SafeHtml[] = [];
  if (q.unfitted_verses.length > 0) {
    const nums = q.unfitted_verses.map((i) => i + 1).join(", ");
    issues.push(html`<div><strong>בתים שלא הותאמו:</strong> ${q.unfitted_verses.length === 1 ? `בית ${nums}` : `בתים ${nums}`}</div>`);
  }
  if (q.unfitted_lines.length > 0) {
    const items = q.unfitted_lines
      .slice(0, 5)
      .map((l) => `בית ${(l.verse ?? 0) + 1} שורה ${l.line + 1}`)
      .join(" · ");
    const more = q.unfitted_lines.length > 5 ? ` (+${q.unfitted_lines.length - 5})` : "";
    issues.push(html`<div><strong>שורות שלא הותאמו:</strong> ${items}${more}</div>`);
  }
  return html`
    <div class="fa-quality-box ${summary.level}">
      <div class="fa-quality-head">
        <strong>איכות התאמה ישירה (Forced Alignment):</strong>
        <span class="fa-quality-label">${summary.label}</span>
      </div>
      <div class="fa-quality-detail">${summary.detail}</div>
      ${issues}
      <div class="fa-quality-actions">
        <button type="button" class="btn btn-sm btn-secondary" data-open-fa-review="1">${icon("check")}<span>בדיקת התאמה אוטומטית</span></button>
      </div>
    </div>`;
}

/** What a transcription cost (the automatic word timing) */
export function renderTranscriptionUsage(usage: TranscriptionUsage | undefined): SafeHtml {
  if (!usage) return NO_HTML;
  const minutes = (usage.audio_seconds / 60).toFixed(1);
  const faCost = usage.forced_alignment_cost_usd;
  const reusedScribe = !!usage.reused_scribe;
  const scribeCost = reusedScribe ? 0 : faCost !== undefined ? Math.max(0, usage.cost_usd - faCost) : usage.cost_usd;
  const scribeRow = reusedScribe
    ? NO_HTML
    : html`
      <tr>
        <td>תמלול: ${minutes} דקות שמע (ElevenLabs Scribe v2)<br>
            <small>$${usage.price_per_hour} לשעת שמע</small></td>
        <td>${formatUsd(scribeCost)}</td>
      </tr>`;
  const forcedRow =
    faCost !== undefined
      ? html`
      <tr>
        <td>התאמה ישירה למילים: ${minutes} דקות שמע (ElevenLabs Forced Alignment)<br>
            <small>$${usage.forced_alignment_price_per_hour} לשעת שמע</small></td>
        <td>${formatUsd(faCost)}</td>
      </tr>`
      : NO_HTML;
  const reusedNote = reusedScribe
    ? html`<p class="ai-note">גרסת הזמר לא השתנתה — התמלול (Scribe) נטען מהמטמון ללא עלות, ורק ההתאמה הישירה (Forced Alignment) רצה מחדש עבור המילים המעודכנות.</p>`
    : NO_HTML;
  return html`
    ${reusedNote}
    <div class="ai-result-cost">${formatUsd(usage.cost_usd)}</div>
    <table class="ai-cost-table">${scribeRow}${forcedRow}</table>
    <p class="ai-note">
      זה המחיר לפי התעריף בתשלום.
      הסכום בשקלים לפי $1 = ₪${usdToIls.toFixed(2)}${usdToIlsLive ? "" : " (שער קבוע, השער העדכני לא זמין)"}; התעריף ליחידה מוצג בדולרים.
      בתוכנית החינמית של ElevenLabs הדקות נספרות מול המכסה בלבד.
    </p>`;
}
