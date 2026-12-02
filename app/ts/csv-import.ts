import { errorDetail, sleep } from "./api.ts";
import { csvProgress, csvStepText } from "./csv-progress.ts";
import { $, icon } from "./dom.ts";
import { formatClock } from "./format.ts";
import { SafeHtml, html, setHtml } from "./html.ts";
import { loadSongs } from "./library.ts";
import { showToast } from "./toast.ts";
import type { CsvResult, CsvRowReport, JobStatus } from "./types.ts";

// Importing a list of songs from a CSV file.
// The server imports the whole list in a background job (a karaoke video per song, found by search when the row has no link);
// this dialog starts it and shows how far it is. The job keeps running when the dialog is closed or the page is reloaded.

let csvFollowing = false;
let csvStartedAt = 0;
let csvJobId: string | null = null;
let csvLastImported = 0;

function showCsvPane(pane: "start" | "progress" | "result"): void {
  $("csv-start").hidden = pane !== "start";
  $("csv-progress").hidden = pane !== "progress";
  $("csv-result").hidden = pane !== "result";
}

function showCsvError(message: string): void {
  const el = $("csv-error");
  el.textContent = message;
  el.hidden = !message;
}

async function openCsvImport(): Promise<void> {
  $("csv-import-modal").classList.add("active");
  if (csvFollowing) return;
  showCsvError("");
  // The last import's summary stays until another one is started
  if (!$("csv-result").innerHTML) showCsvPane("start");
  // An import that is already running (the page was reloaded) is followed again
  try {
    const res = await fetch("/api/songs/import-csv/active");
    if (!res.ok) return;
    const active = await res.json();
    if (!csvFollowing && active.job_id) followCsvJob(active.job_id, active.count);
  } catch (err) {
    /* the start pane is shown */
  }
}

function renderCsvStatus(status: Partial<JobStatus>): void {
  const d = status.detail || {};
  const elapsed = (Date.now() - csvStartedAt) / 1000;
  const progress = csvProgress(d, elapsed);
  $("csv-position").textContent = progress.position;
  $("csv-bar").style.width = progress.bar;
  $("csv-current").textContent = d.current || "";
  $("csv-step").textContent = status.cancelling ? "עוצר אחרי השיר הנוכחי..." : csvStepText(status.stage);
  $("csv-imported").textContent = String(d.imported || 0);
  $("csv-skipped").textContent = String(d.skipped || 0);
  $("csv-failed").textContent = String(d.failed || 0);
  $("csv-elapsed").textContent = formatClock(elapsed);
  $("csv-eta").textContent = progress.eta;
  setHtml(
    $("csv-recent"),
    html`${(d.recent_failures || []).map((f) => html`<li dir="auto"><b>${icon("x-circle")}</b> ${f.title}${f.artist ? ` – ${f.artist}` : ""}: ${f.reason}</li>`)}`,
  );
  $("btn-csv-cancel").disabled = !!status.cancelling;
  // The library fills up as songs arrive
  if ((d.imported || 0) !== csvLastImported) {
    csvLastImported = d.imported || 0;
    loadSongs();
  }
}

function renderCsvResult(r: CsvResult): void {
  const list = (title: string, items: CsvRowReport[], open = false): SafeHtml | "" =>
    items.length
      ? html`
    <details class="csv-result-list"${open ? " open" : ""}>
      <summary>${title} (${items.length})</summary>
      <ul>${items.map((i) => html`<li dir="auto">${i.title}${i.artist ? ` – ${i.artist}` : ""}${i.reason ? html` <span>(שורה ${i.line}: ${i.reason})</span>` : ""}</li>`)}</ul>
    </details>`
      : "";
  const headline = r.cancelled
    ? html`${icon("square")} הייבוא נעצר`
    : r.stopped
      ? html`${icon("alert")} הייבוא נעצר באמצע`
      : html`${icon("check-circle")} הייבוא הסתיים`;
  setHtml(
    $("csv-result"),
    html`
    <p class="csv-summary">${headline}</p>
    <p>${r.imported.length} שירים יובאו, ${r.skipped.length} דולגו (כבר בספרייה), ${r.failed.length} נכשלו${r.not_processed ? `, ${r.not_processed} לא נבדקו` : ""}.</p>
    ${r.stopped ? html`<p class="import-error">${r.stopped}</p>` : ""}
    ${r.cancelled && r.not_processed ? html`<p class="ai-note">אפשר להעלות את אותו הקובץ שוב כדי להמשיך: שירים שכבר יובאו ידולגו.</p>` : ""}
    ${list("נכשלו", r.failed, true)}
    ${list("דולגו", r.skipped)}
    ${list("יובאו", r.imported)}
    <div class="modal-footer"><button type="button" class="btn btn-secondary btn-sm" id="csv-again">ייבוא קובץ נוסף</button></div>`,
  );
  $("csv-again").addEventListener("click", () => showCsvPane("start"));
  showCsvPane("result");
}

// Follows the import job until it ends, whether or not the dialog is open
async function followCsvJob(jobId: string, count: number): Promise<void> {
  csvFollowing = true;
  csvJobId = jobId;
  csvStartedAt = Date.now();
  csvLastImported = 0;
  showCsvError("");
  showCsvPane("progress");
  renderCsvStatus({ detail: { total: count, index: 0 } });
  $("btn-csv-cancel").disabled = false;
  try {
    for (;;) {
      const res = await fetch(`/api/jobs/${jobId}`);
      if (!res.ok) throw new Error("הייבוא נכשל");
      const status: JobStatus = await res.json();
      if (status.state === "failed") throw new Error(status.error || "הייבוא נכשל");
      // The elapsed time is the job's own, so a reopened dialog shows the right one
      csvStartedAt = Date.now() - status.elapsed_seconds * 1000;
      renderCsvStatus(status);
      if (status.state === "done") {
        const resultRes = await fetch(`/api/jobs/${jobId}/result`);
        if (!resultRes.ok) throw new Error(await errorDetail(resultRes, "הייבוא נכשל"));
        const result: CsvResult = await resultRes.json();
        renderCsvResult(result);
        loadSongs();
        showToast(`ייבוא הרשימה הסתיים: ${result.imported.length} שירים יובאו`, "success");
        return;
      }
      await sleep(1000);
    }
  } catch (err) {
    showCsvPane("start");
    showCsvError((err as Error).message);
  } finally {
    csvFollowing = false;
    csvJobId = null;
  }
}

async function startCsvImport(): Promise<void> {
  const file = $("csv-file").files![0];
  if (!file) {
    showToast("נא לבחור קובץ CSV", "error");
    return;
  }
  showCsvError("");
  const form = new FormData();
  form.append("csv_file", file);
  const button = $("btn-csv-start");
  button.disabled = true;
  try {
    const res = await fetch("/api/songs/import-csv", { method: "POST", body: form });
    if (!res.ok) throw new Error(await errorDetail(res, "הייבוא נכשל"));
    const data: { job_id: string; count: number } = await res.json();
    followCsvJob(data.job_id, data.count);
  } catch (err) {
    showCsvError((err as Error).message);
  } finally {
    button.disabled = false;
  }
}

export function setupCsvImport(): void {
  $("btn-import-csv").addEventListener("click", openCsvImport);
  const modal = $("csv-import-modal");
  const close = () => modal.classList.remove("active");
  $("csv-close").addEventListener("click", close);
  modal.addEventListener("click", (e) => {
    if (e.target === modal) close();
  });
  $("btn-csv-start").addEventListener("click", startCsvImport);
  $("btn-csv-cancel").addEventListener("click", async () => {
    if (!csvJobId) return;
    $("btn-csv-cancel").disabled = true;
    await fetch(`/api/jobs/${csvJobId}/cancel`, { method: "POST" }).catch(() => {});
  });
}
