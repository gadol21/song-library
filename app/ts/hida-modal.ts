// Quick "New Hida" modal dialog used from the performance setlist so users can create a hida without leaving the tab.
import { errorDetail } from "./api.ts";
import { $ } from "./dom.ts";
import { ensurePngOrJpeg, hidaLabelAndBody, newHidaId } from "./hidot.ts";
import { renderSongCards } from "./library.ts";
import { app, studio } from "./state.ts";
import { renderStudioHidot } from "./studio-hidot.ts";
import { showToast } from "./toast.ts";
import type { Hida, HidaAnswerImageMode, HidaDifficulty, Song } from "./types.ts";

interface PendingImage {
  file: File;
  previewUrl: string;
}

let targetSong: Song | null = null;
let difficulty: HidaDifficulty = "easy";
let pendingQ: PendingImage | null = null;
let pendingA: PendingImage | null = null;
let saving = false;
let onCreatedCallback: ((savedSong: Song, newHida: Hida) => void) | null = null;

function showError(msg: string): void {
  const el = $("qh-error");
  el.textContent = msg;
  el.hidden = !msg;
}

function clearPendingImages(): void {
  if (pendingQ) {
    URL.revokeObjectURL(pendingQ.previewUrl);
    pendingQ = null;
  }
  if (pendingA) {
    URL.revokeObjectURL(pendingA.previewUrl);
    pendingA = null;
  }
}

function syncDifficultyButtons(): void {
  const easyBtn = $("qh-diff-easy");
  const hardBtn = $("qh-diff-hard");
  easyBtn.classList.toggle("active", difficulty === "easy");
  easyBtn.setAttribute("aria-pressed", String(difficulty === "easy"));
  hardBtn.classList.toggle("active", difficulty === "hard");
  hardBtn.setAttribute("aria-pressed", String(difficulty === "hard"));
}

function currentAnswerMode(): HidaAnswerImageMode {
  const val = $("qh-ans-mode").value;
  return val === "custom" || val === "none" ? val : "reuse";
}

function syncModalVisuals(): void {
  const ansMode = currentAnswerMode();

  // Question image dropzone
  $("qh-q-empty").hidden = !!pendingQ;
  $("qh-q-preview-wrap").hidden = !pendingQ;
  if (pendingQ) {
    $("qh-q-preview").src = pendingQ.previewUrl;
  } else {
    $("qh-q-preview").removeAttribute("src");
  }

  // Answer image dropzone
  $("qh-a-drop").hidden = ansMode !== "custom";
  $("qh-a-empty").hidden = !!pendingA;
  $("qh-a-preview-wrap").hidden = !pendingA;
  if (pendingA) {
    $("qh-a-preview").src = pendingA.previewUrl;
  } else {
    $("qh-a-preview").removeAttribute("src");
  }

  // Live mini-previews
  const { label: qLbl, body: qBody } = hidaLabelAndBody($("qh-question").value, false);
  const { label: aLbl, body: aBody } = hidaLabelAndBody($("qh-answer").value, true);
  const qUrl = pendingQ?.previewUrl || null;
  const aUrl = pendingA?.previewUrl || null;
  const effectiveAUrl = ansMode === "none" ? null : ansMode === "custom" ? aUrl || qUrl : qUrl;

  const hasPreview = !!(qBody || aBody || qUrl || effectiveAUrl);
  $("qh-mini-previews").hidden = !hasPreview;
  if (hasPreview) {
    $("qh-prev-q-lbl").textContent = qLbl;
    $("qh-prev-q-body").textContent = qBody || "…";
    const prevQImg = $("qh-prev-q-img");
    prevQImg.hidden = !qUrl;
    if (qUrl) prevQImg.src = qUrl;
    else prevQImg.removeAttribute("src");

    $("qh-prev-a-lbl").textContent = aLbl;
    $("qh-prev-a-body").textContent = aBody || "…";
    const prevAImg = $("qh-prev-a-img");
    prevAImg.hidden = !effectiveAUrl;
    if (effectiveAUrl) prevAImg.src = effectiveAUrl;
    else prevAImg.removeAttribute("src");
  }
}

async function setPendingImage(side: "q" | "a", rawFile: File): Promise<void> {
  try {
    const file = await ensurePngOrJpeg(rawFile);
    const previewUrl = URL.createObjectURL(file);
    if (side === "q") {
      if (pendingQ) URL.revokeObjectURL(pendingQ.previewUrl);
      pendingQ = { file, previewUrl };
    } else {
      if (pendingA) URL.revokeObjectURL(pendingA.previewUrl);
      pendingA = { file, previewUrl };
      $("qh-ans-mode").value = "custom";
    }
    showError("");
    syncModalVisuals();
  } catch (err) {
    showError(err instanceof Error ? err.message : "שגיאה בטעינת התמונה");
  }
}

function removePendingImage(side: "q" | "a"): void {
  if (side === "q") {
    if (pendingQ) URL.revokeObjectURL(pendingQ.previewUrl);
    pendingQ = null;
  } else {
    if (pendingA) URL.revokeObjectURL(pendingA.previewUrl);
    pendingA = null;
  }
  syncModalVisuals();
}

function bindDropzone(zone: HTMLElement, fileInput: HTMLInputElement, side: "q" | "a"): void {
  zone.addEventListener("click", (e) => {
    const target = e.target as HTMLElement;
    if (target.closest("button") || target === fileInput) return;
    fileInput.click();
  });
  fileInput.addEventListener("change", () => {
    const file = fileInput.files?.[0];
    if (file) void setPendingImage(side, file);
    fileInput.value = "";
  });
  zone.addEventListener("dragover", (e) => {
    e.preventDefault();
    zone.classList.add("is-dragover");
  });
  zone.addEventListener("dragleave", () => zone.classList.remove("is-dragover"));
  zone.addEventListener("drop", (e) => {
    e.preventDefault();
    zone.classList.remove("is-dragover");
    const file = e.dataTransfer?.files?.[0];
    if (file && file.type.startsWith("image/")) {
      void setPendingImage(side, file);
    }
  });
  zone.addEventListener("paste", (e) => {
    const item = Array.from(e.clipboardData?.items || []).find((it) => it.type.startsWith("image/"));
    const file = item?.getAsFile();
    if (file) {
      e.preventDefault();
      void setPendingImage(side, file);
    }
  });
}

export function openNewHidaModal(song: Song, defaultDifficulty: HidaDifficulty, onCreated: (savedSong: Song, newHida: Hida) => void): void {
  targetSong = song;
  difficulty = defaultDifficulty;
  onCreatedCallback = onCreated;
  clearPendingImages();
  showError("");

  $("qh-modal-subtitle").textContent = song.artist ? `${song.title} · ${song.artist}` : song.title;
  $("qh-question").value = "";
  $("qh-answer").value = "";
  $("qh-ans-mode").value = "reuse";
  $("qh-q-file").value = "";
  $("qh-a-file").value = "";
  syncDifficultyButtons();
  syncModalVisuals();

  $("quick-hida-modal").classList.add("active");
  $("qh-question").focus();
}

function closeHidaModal(): void {
  if (saving) return;
  $("quick-hida-modal").classList.remove("active");
  clearPendingImages();
  targetSong = null;
  onCreatedCallback = null;
}

async function saveNewHidaFromModal(): Promise<void> {
  if (saving || !targetSong) return;

  const question = $("qh-question").value.trim();
  const answer = $("qh-answer").value.trim();
  const ansMode = currentAnswerMode();

  if (!question && !answer && !pendingQ && !pendingA) {
    showError("נא להזין שאלה או תשובה לחידה");
    $("qh-question").focus();
    return;
  }

  saving = true;
  $("qh-save").disabled = true;
  showError("");

  try {
    // Fetch the latest song from the server before appending so we never overwrite concurrent edits
    const getRes = await fetch(`/api/songs/${encodeURIComponent(targetSong.id)}`);
    if (!getRes.ok) throw new Error(await errorDetail(getRes, "שגיאה בטעינת פרטי השיר"));
    const latestSong: Song = await getRes.json();

    const newHida: Hida = {
      id: newHidaId(),
      difficulty,
      question,
      answer,
      answer_image_mode: ansMode,
    };

    const updatedSong: Song = {
      ...latestSong,
      hidot: [...(latestSong.hidot || []), newHida],
    };

    const formData = new FormData();
    formData.append("song_json", JSON.stringify(updatedSong));
    if (pendingQ) {
      formData.append(`hida_img_${newHida.id}_q`, pendingQ.file);
    }
    if (ansMode === "custom" && pendingA) {
      formData.append(`hida_img_${newHida.id}_a`, pendingA.file);
    }

    const saveRes = await fetch("/api/songs", { method: "POST", body: formData });
    if (!saveRes.ok) throw new Error(await errorDetail(saveRes, "שגיאה בשמירת החידה"));
    const saved: Song = await saveRes.json();

    // Sync in-memory song list and Studio if this song is currently open there
    const at = app.songs.findIndex((s) => s.id === saved.id);
    if (at >= 0) app.songs[at] = saved;
    else app.songs.push(saved);
    renderSongCards(app.songs);

    if (studio.song?.id === saved.id) {
      studio.song = saved;
      studio.hidot = structuredClone(saved.hidot || []);
      renderStudioHidot();
    }

    const createdHida = saved.hidot?.find((h) => h.id === newHida.id) || newHida;
    const cb = onCreatedCallback;

    saving = false;
    $("qh-save").disabled = false;
    closeHidaModal();
    showToast(`החידה נוספה לשיר "${saved.title}"`, "success");
    cb?.(saved, createdHida);
  } catch (err) {
    saving = false;
    $("qh-save").disabled = false;
    showError(err instanceof Error ? err.message : "שגיאה בשמירת החידה");
  }
}

export function setupHidaModal(): void {
  const modal = $("quick-hida-modal");
  $("qh-close-x").addEventListener("click", closeHidaModal);
  $("qh-cancel").addEventListener("click", closeHidaModal);
  $("qh-save").addEventListener("click", () => void saveNewHidaFromModal());

  modal.addEventListener("click", (e) => {
    if (e.target === modal) closeHidaModal();
  });
  document.addEventListener("keydown", (e) => {
    if (!modal.classList.contains("active")) return;
    if (e.key === "Escape") {
      closeHidaModal();
    } else if (e.key === "Enter" && (e.ctrlKey || e.metaKey)) {
      e.preventDefault();
      void saveNewHidaFromModal();
    }
  });

  $("qh-diff-easy").addEventListener("click", () => {
    difficulty = "easy";
    syncDifficultyButtons();
  });
  $("qh-diff-hard").addEventListener("click", () => {
    difficulty = "hard";
    syncDifficultyButtons();
  });

  $("qh-question").addEventListener("input", () => {
    showError("");
    syncModalVisuals();
  });
  $("qh-answer").addEventListener("input", () => {
    showError("");
    syncModalVisuals();
  });
  $("qh-ans-mode").addEventListener("change", () => {
    if (currentAnswerMode() !== "custom" && pendingA) {
      URL.revokeObjectURL(pendingA.previewUrl);
      pendingA = null;
    }
    syncModalVisuals();
  });

  bindDropzone($("qh-q-drop"), $("qh-q-file"), "q");
  $("qh-q-change").addEventListener("click", () => $("qh-q-file").click());
  $("qh-q-remove").addEventListener("click", () => removePendingImage("q"));

  bindDropzone($("qh-a-drop"), $("qh-a-file"), "a");
  $("qh-a-change").addEventListener("click", () => $("qh-a-file").click());
  $("qh-a-remove").addEventListener("click", () => removePendingImage("a"));
}
