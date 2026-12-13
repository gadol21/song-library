import { sendJson, sleep } from "./api.ts";
import { $, icon } from "./dom.ts";
import { html, setHtml } from "./html.ts";
import { collectPptxWarnings, collectUnapprovedWarnings } from "./song-readiness.ts";
import type { PptxSongWarning } from "./song-readiness.ts";
import { app } from "./state.ts";
import { showToast } from "./toast.ts";
import type { Song } from "./types.ts";
import { saveUiSettings } from "./ui-settings.ts";

// Exporting songs and performances: the PowerPoint and video dialogs, the requests, and handing the finished file over.

/** What an export request answers */
export interface ExportResult {
  download_url?: string;
  song_count?: number;
  detail?: string;
}

export interface PptxOptions {
  wait_for_click: boolean;
  word_animation: boolean;
}

export interface VideoOptions {
  frame_rate: number;
  hida_question_sec?: number;
  hida_answer_sec?: number;
  custom_slide_sec?: number;
}

// A finished export is a file on the server. In a browser it downloads; in the desktop app (window.pywebview)
// a native Save As dialog copies it instead, because the embedded browser does not download files.
export async function deliverDownload(data: ExportResult, successMessage: string): Promise<void> {
  const api = window.pywebview && window.pywebview.api;
  const url = data.download_url!;
  if (!api) {
    window.location.href = url;
    showToast(successMessage, "success");
    return;
  }
  const parts = url.split("/");
  const saved = await api.save_export(parts[parts.length - 2]!, decodeURIComponent(parts[parts.length - 1]!));
  if (saved) showToast(`${successMessage} נשמר ב: ${saved}`, "success");
}

/**
 * Shows a dialog and resolves with what `confirm` answers, or with null when the dialog is cancelled (Escape, the cancel
 * button, a click on the dark backdrop). `confirm` answers undefined to keep the dialog open (a value that is not valid).
 */
function askInDialog<T>(
  modal: HTMLElement,
  confirmButton: HTMLElement,
  cancelButton: HTMLElement,
  focusOn: HTMLElement,
  confirm: () => T | undefined,
): Promise<T | null> {
  return new Promise((resolve) => {
    const finish = (value: T | null) => {
      modal.classList.remove("active");
      modal.onclick = null;
      document.removeEventListener("keydown", onKey);
      resolve(value);
    };
    const tryConfirm = () => {
      const value = confirm();
      if (value !== undefined) finish(value);
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") finish(null);
      else if (e.key === "Enter") {
        e.preventDefault();
        tryConfirm();
      }
    };
    document.addEventListener("keydown", onKey);
    modal.onclick = (e) => {
      if (e.target === modal) finish(null);
    };
    confirmButton.onclick = tryConfirm;
    cancelButton.onclick = () => finish(null);
    modal.classList.add("active");
    focusOn.focus();
  });
}

function renderExportWarnings(box: HTMLElement, warnings: PptxSongWarning[], singleSong: boolean): void {
  if (warnings.length === 0) {
    box.hidden = true;
    box.innerHTML = "";
    return;
  }
  const hasError = warnings.some((w) => w.severity === "error");
  box.className = `pptx-warning-box ${hasError ? "is-error" : "is-warning"}`;
  if (singleSong && warnings.length === 1) {
    const w = warnings[0]!;
    setHtml(
      box,
      html`
        <div class="pptx-warning-head">${icon("alert")}<strong>שימו לב לפני הייצוא</strong></div>
        <p class="pptx-warning-body">${w.reason}</p>
      `,
    );
  } else {
    const heading = warnings.length === 1 ? "שימו לב לשיר אחד לפני הייצוא:" : `שימו לב ל-${warnings.length} שירים לפני הייצוא:`;
    setHtml(
      box,
      html`
        <div class="pptx-warning-head">${icon("alert")}<strong>${heading}</strong></div>
        <ul class="pptx-warning-list">
          ${warnings.map((w) => html`<li><strong>${w.title}:</strong> ${w.reason}</li>`)}
        </ul>
      `,
    );
  }
  box.hidden = false;
}

function renderPptxWarnings(songs: Song[], wordAnimation: boolean): void {
  renderExportWarnings($("pptx-export-warning"), collectPptxWarnings(songs, wordAnimation), songs.length === 1);
}

// Ask how the PowerPoint should behave. Resolves to the options, or to null if the user cancels.
// Both options are selected every time the dialog opens.
export async function askPptxOptions(songs: Song[] = []): Promise<PptxOptions | null> {
  const waitBox = $("pptx-wait-click");
  const wordBox = $("pptx-word-anim");
  waitBox.checked = true;
  wordBox.checked = true;
  const updateWarnings = () => renderPptxWarnings(songs, wordBox.checked);
  updateWarnings();
  wordBox.addEventListener("change", updateWarnings);
  const confirmButton = $("pptx-options-confirm");
  try {
    return await askInDialog($("pptx-options-modal"), confirmButton, $("pptx-options-cancel"), confirmButton, () => ({
      wait_for_click: waitBox.checked,
      word_animation: wordBox.checked,
    }));
  } finally {
    wordBox.removeEventListener("change", updateWarnings);
  }
}

export async function exportSongPptx(songId: string): Promise<void> {
  const song = app.songs.find((s) => s.id === songId);
  const options = await askPptxOptions(song ? [song] : []);
  if (!options) return;
  showToast("מייצר מצגת PowerPoint...", "info");
  try {
    const res = await sendJson("/api/export/pptx", "POST", { song_id: songId, ...options });
    const data: ExportResult = await res.json();
    if (data.download_url) {
      await deliverDownload(data, "המצגת נוצרה והורדה בהצלחה!");
    }
  } catch (err) {
    showToast("שגיאה ביצירת המצגת", "error");
  }
}

// ==================== VIDEO EXPORT OPTIONS ====================
const VIDEO_FPS_DEFAULT = 20;
export const VIDEO_FPS_MIN = 1;
export const VIDEO_FPS_MAX = 30;
const HIDA_Q_DEFAULT_SEC = 10;
const HIDA_A_DEFAULT_SEC = 6;
const CUSTOM_SLIDE_DEFAULT_SEC = 5;
const SLIDE_SEC_MIN = 1;
const SLIDE_SEC_MAX = 300;

// Ask how the video should be built. Resolves to { frame_rate, ... }, or to null if the user
// cancels. The last choice is remembered.
export function askVideoOptions(includeSlideDurations = false, songs: Song[] = []): Promise<VideoOptions | null> {
  const fpsInput = $("video-fps");
  const saved = app.uiSettings.video_export;
  const savedFps = saved?.fps;
  fpsInput.value = String(savedFps !== undefined && savedFps >= VIDEO_FPS_MIN && savedFps <= VIDEO_FPS_MAX ? savedFps : VIDEO_FPS_DEFAULT);

  const durSection = $("video-slide-durations");
  durSection.hidden = !includeSlideDurations;
  const qInput = $("video-hida-q-sec");
  const aInput = $("video-hida-a-sec");
  const cInput = $("video-custom-slide-sec");
  qInput.value = String(saved?.hida_question_sec ?? HIDA_Q_DEFAULT_SEC);
  aInput.value = String(saved?.hida_answer_sec ?? HIDA_A_DEFAULT_SEC);
  cInput.value = String(saved?.custom_slide_sec ?? CUSTOM_SLIDE_DEFAULT_SEC);

  renderExportWarnings($("video-export-warning"), collectUnapprovedWarnings(songs), songs.length === 1);

  return askInDialog($("video-options-modal"), $("video-options-confirm"), $("video-options-cancel"), fpsInput, () => {
    const fps = Number(fpsInput.value);
    if (fpsInput.value === "" || !(fps >= VIDEO_FPS_MIN && fps <= VIDEO_FPS_MAX)) {
      showToast(`קצב הפריימים חייב להיות מספר בין ${VIDEO_FPS_MIN} ל-${VIDEO_FPS_MAX}`, "error");
      fpsInput.focus();
      return undefined;
    }
    if (!includeSlideDurations) {
      saveUiSettings({ video_export: { ...saved, fps } });
      return { frame_rate: fps };
    }
    const readDur = (input: HTMLInputElement, label: string): number | undefined => {
      const n = Number(input.value);
      if (input.value === "" || !(n >= SLIDE_SEC_MIN && n <= SLIDE_SEC_MAX)) {
        showToast(`${label} חייב להיות בין ${SLIDE_SEC_MIN} ל-${SLIDE_SEC_MAX} שניות`, "error");
        input.focus();
        return undefined;
      }
      return n;
    };
    const hida_question_sec = readDur(qInput, "משך שאלת חידה");
    if (hida_question_sec === undefined) return undefined;
    const hida_answer_sec = readDur(aInput, "משך תשובת חידה");
    if (hida_answer_sec === undefined) return undefined;
    const custom_slide_sec = readDur(cInput, "משך שקופית מותאמת");
    if (custom_slide_sec === undefined) return undefined;
    saveUiSettings({ video_export: { fps, hida_question_sec, hida_answer_sec, custom_slide_sec } });
    return { frame_rate: fps, hida_question_sec, hida_answer_sec, custom_slide_sec };
  });
}

// Posts a video export and shows a toast with a progress bar for as long as the server is rendering.
export async function postVideoExport(payload: Record<string, unknown>, label: string): Promise<ExportResult> {
  const progressId = (crypto.randomUUID ? crypto.randomUUID() : String(Date.now()) + Math.random()).replace(/[^\w-]/g, "");
  const toast = document.createElement("div");
  toast.className = "toast toast-info";
  setHtml(toast, html`<div class="toast-label"></div><div class="progress-bar"><div class="progress-bar-fill"></div></div>`);
  const labelEl = toast.querySelector<HTMLElement>(".toast-label")!;
  const fill = toast.querySelector<HTMLElement>(".progress-bar-fill")!;
  const startedAt = Date.now();
  const setProgress = (fraction: number) => {
    const pct = Math.round(fraction * 100);
    // Remaining time at the pace so far; only shown once there is enough to go on
    const elapsed = (Date.now() - startedAt) / 1000;
    let eta = "";
    if (fraction >= 0.03 && fraction < 1 && elapsed >= 3) {
      const left = Math.max(1, Math.round((elapsed * (1 - fraction)) / fraction));
      eta = ` · נותרו כ-‎${Math.floor(left / 60)}:${String(left % 60).padStart(2, "0")}‎`;
    }
    labelEl.innerText = `${label} ‎${pct}%‎${eta}`;
    fill.style.width = pct + "%";
  };
  setProgress(0);
  $("toast-container").appendChild(toast);
  let polling = true;
  const poll = async () => {
    while (polling) {
      await sleep(1000);
      if (!polling) break;
      try {
        const p = (await (await fetch(`/api/export/video/progress/${progressId}`)).json()).progress;
        if (typeof p === "number" && polling) setProgress(p);
      } catch (e) {
        /* the next poll tries again */
      }
    }
  };
  poll();
  try {
    const res = await sendJson("/api/export/video", "POST", { ...payload, progress_id: progressId });
    return await res.json();
  } finally {
    polling = false;
    toast.remove();
  }
}

// options: what askVideoOptions resolved to; asked for here when the caller has not already done so
export async function exportSongVideo(songId: string, options?: VideoOptions | null): Promise<void> {
  if (options === undefined) {
    const song = app.songs.find((s) => s.id === songId);
    options = await askVideoOptions(false, song ? [song] : []);
  }
  if (!options) return;
  try {
    const data = await postVideoExport({ song_id: songId, frame_rate: options.frame_rate }, "מרנדר סרטון קריוקי");
    if (data.download_url) {
      await deliverDownload(data, "סרטון הקריוקי נוצר בהצלחה!");
    } else {
      showToast("שגיאה ביצירת הסרטון: " + (data.detail || "שגיאה"), "error");
    }
  } catch (err) {
    showToast("שגיאה ברינדור הווידאו", "error");
  }
}
