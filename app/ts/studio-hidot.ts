// Audience questions ("hidot") editor inside the Song Studio (works for both regular songs and imported video songs).
import { $, $one, icon } from "./dom.ts";
import { ensurePngOrJpeg, hidaImageUrl, hidaLabelAndBody, newHidaId } from "./hidot.ts";
import { html, setHtml } from "./html.ts";
import { studio } from "./state.ts";
import { updateStudioRailStatus } from "./studio-drawer.ts";
import { recordStudioChange } from "./studio-history.ts";
import { scheduleSongSave } from "./studio-song.ts";
import { showToast } from "./toast.ts";
import type { Hida, HidaAnswerImageMode, HidaDifficulty } from "./types.ts";

/** Clear any local Object URLs created for pending hida images when resetting or leaving a song. */
export function clearPendingHidaImages(): void {
  for (const entry of studio.pendingHidaImages.values()) {
    URL.revokeObjectURL(entry.previewUrl);
  }
  studio.pendingHidaImages.clear();
}

function pendingKey(hidaId: string, side: "q" | "a"): string {
  return `${hidaId}_${side}`;
}

function imagePreviewUrl(hida: Hida, side: "q" | "a"): string | null {
  const pending = studio.pendingHidaImages.get(pendingKey(hida.id, side));
  if (pending) return pending.previewUrl;
  const filename = side === "q" ? hida.question_image : hida.answer_image;
  if (filename && studio.song?.id) {
    return hidaImageUrl(studio.song.id, filename);
  }
  return null;
}

async function setHidaImage(hida: Hida, side: "q" | "a", rawFile: File): Promise<void> {
  try {
    const file = await ensurePngOrJpeg(rawFile);
    const key = pendingKey(hida.id, side);
    const prev = studio.pendingHidaImages.get(key);
    if (prev) URL.revokeObjectURL(prev.previewUrl);
    const previewUrl = URL.createObjectURL(file);
    studio.pendingHidaImages.set(key, { file, previewUrl });
    if (side === "a") {
      hida.answer_image_mode = "custom";
    }
    renderStudioHidot();
    recordStudioChange();
    scheduleSongSave(true);
  } catch (err) {
    showToast(err instanceof Error ? err.message : "שגיאה בטעינת התמונה", "error");
  }
}

function removeHidaImage(hida: Hida, side: "q" | "a"): void {
  const key = pendingKey(hida.id, side);
  const prev = studio.pendingHidaImages.get(key);
  if (prev) {
    URL.revokeObjectURL(prev.previewUrl);
    studio.pendingHidaImages.delete(key);
  }
  if (side === "q") {
    delete hida.question_image;
  } else {
    delete hida.answer_image;
    if (hida.answer_image_mode === "custom") {
      hida.answer_image_mode = "reuse";
    }
  }
  renderStudioHidot();
  recordStudioChange();
  scheduleSongSave();
}

function bindImageDropzone(zone: HTMLElement, hida: Hida, side: "q" | "a"): void {
  const fileInput = $one<HTMLInputElement>("input[type=file]", zone);
  const pick = () => fileInput.click();
  zone.addEventListener("click", (e) => {
    const target = e.target as HTMLElement;
    if (target.closest("button") || target === fileInput) return;
    pick();
  });
  fileInput.addEventListener("change", () => {
    const file = fileInput.files?.[0];
    if (file) void setHidaImage(hida, side, file);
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
      void setHidaImage(hida, side, file);
    }
  });
  zone.addEventListener("paste", (e) => {
    const item = Array.from(e.clipboardData?.items || []).find((it) => it.type.startsWith("image/"));
    const file = item?.getAsFile();
    if (file) {
      e.preventDefault();
      void setHidaImage(hida, side, file);
    }
  });
}

function updateHidotBadge(): void {
  const n = studio.hidot.length;
  $("hidot-count-badge").textContent = n === 1 ? "חידה אחת" : `${n} חידות`;
  updateStudioRailStatus();
}

export function renderStudioHidot(): void {
  updateHidotBadge();
  const container = $("studio-hidot-list");
  container.innerHTML = "";

  if (studio.hidot.length === 0) {
    setHtml(container, html`<div class="hidot-empty">עדיין אין חידות לשיר זה. לחץ על <strong>הוסף חידה</strong> כדי ליצור שאלה ותשובה לקהל.</div>`);
    return;
  }

  studio.hidot.forEach((hida, idx) => {
    const card = document.createElement("div");
    card.className = "hida-card";
    const diff: HidaDifficulty = hida.difficulty === "hard" ? "hard" : "easy";
    const ansMode: HidaAnswerImageMode = hida.answer_image_mode || (hida.answer_image ? "custom" : "reuse");
    const qUrl = imagePreviewUrl(hida, "q");
    const aUrl = imagePreviewUrl(hida, "a");
    const { label: qLbl, body: qBody } = hidaLabelAndBody(hida.question, false);
    const { label: aLbl, body: aBody } = hidaLabelAndBody(hida.answer, true);
    const effectiveAUrl = ansMode === "none" ? null : ansMode === "custom" ? aUrl || qUrl : qUrl;

    setHtml(
      card,
      html`
      <div class="hida-card-head">
        <span class="hida-card-num">חידה ${idx + 1}</span>
        <div class="segmented-control segmented-sm" role="group" aria-label="רמת קושי">
          <button type="button" class="seg-btn btn-diff-easy${diff === "easy" ? " active" : ""}" aria-pressed="${String(diff === "easy")}">קל</button>
          <button type="button" class="seg-btn btn-diff-hard${diff === "hard" ? " active" : ""}" aria-pressed="${String(diff === "hard")}">קשה</button>
        </div>
        <span class="spacer"></span>
        <button type="button" class="icon-btn icon-btn-sm icon-btn-ghost icon-btn-danger btn-del-hida" title="מחק חידה">
          ${icon("trash")}
        </button>
      </div>

      <div class="hida-fields-grid">
        <div class="hida-side">
          <label class="form-label">שאלה (שקופית 1)</label>
          <textarea class="form-textarea hida-textarea hida-q-input" dir="auto" rows="3" placeholder="למשל: מי כתב את השיר ובאילו נסיבות?">${hida.question || ""}</textarea>
          <div class="image-dropzone image-dropzone-sm hida-q-drop" tabindex="0" title="העלה, גרור או הדבק תמונה לשאלה">
            <input type="file" accept="image/*" hidden>
            ${
              qUrl
                ? html`<div class="image-dropzone-preview">
                    <img src="${qUrl}" alt="">
                    <div class="image-dropzone-actions">
                      <button type="button" class="btn btn-secondary btn-sm btn-change-q">החלף</button>
                      <button type="button" class="btn btn-ghost btn-sm icon-btn-danger btn-remove-q">הסר</button>
                    </div>
                  </div>`
                : html`<div class="image-dropzone-empty">${icon("image")}<span>תמונה לשאלה (אופציונלי · גרור / Ctrl+V)</span></div>`
            }
          </div>
        </div>

        <div class="hida-side">
          <label class="form-label">תשובה (שקופית 2)</label>
          <textarea class="form-textarea hida-textarea hida-a-input" dir="auto" rows="3" placeholder="התשובה שתופיע בשקופית הבאה...">${hida.answer || ""}</textarea>
          <div class="hida-ans-img-row">
            <label class="hida-ans-mode-label">
              <span>תמונה בתשובה:</span>
              <select class="form-select form-select-sm hida-ans-mode">
                <option value="reuse"${ansMode === "reuse" ? " selected" : ""}>אותה תמונה כמו בחידה</option>
                <option value="custom"${ansMode === "custom" ? " selected" : ""}>תמונה נפרדת לתשובה</option>
                <option value="none"${ansMode === "none" ? " selected" : ""}>ללא תמונה</option>
              </select>
            </label>
          </div>
          ${
            ansMode === "custom"
              ? html`<div class="image-dropzone image-dropzone-sm hida-a-drop" tabindex="0" title="העלה, גרור או הדבק תמונה לתשובה">
                  <input type="file" accept="image/*" hidden>
                  ${
                    aUrl
                      ? html`<div class="image-dropzone-preview">
                          <img src="${aUrl}" alt="">
                          <div class="image-dropzone-actions">
                            <button type="button" class="btn btn-secondary btn-sm btn-change-a">החלף</button>
                            <button type="button" class="btn btn-ghost btn-sm icon-btn-danger btn-remove-a">הסר</button>
                          </div>
                        </div>`
                      : html`<div class="image-dropzone-empty">${icon("image")}<span>בחר / גרור / הדבק תמונה לתשובה</span></div>`
                  }
                </div>`
              : ""
          }
        </div>
      </div>

      ${
        qBody || aBody
          ? html`<div class="hida-mini-previews">
              <div class="hida-mini-slide">
                <div class="hida-mini-text"><strong class="hida-lbl-q">${qLbl}</strong> ${qBody || "…"}</div>
                ${qUrl ? html`<img class="hida-mini-img" src="${qUrl}" alt="">` : ""}
              </div>
              <div class="hida-mini-slide">
                <div class="hida-mini-text"><strong class="hida-lbl-a">${aLbl}</strong> ${aBody || "…"}</div>
                ${effectiveAUrl ? html`<img class="hida-mini-img" src="${effectiveAUrl}" alt="">` : ""}
              </div>
            </div>`
          : ""
      }
    `,
    );

    $one(".btn-diff-easy", card).addEventListener("click", () => {
      hida.difficulty = "easy";
      renderStudioHidot();
      recordStudioChange();
      scheduleSongSave();
    });
    $one(".btn-diff-hard", card).addEventListener("click", () => {
      hida.difficulty = "hard";
      renderStudioHidot();
      recordStudioChange();
      scheduleSongSave();
    });
    $one(".btn-del-hida", card).addEventListener("click", () => {
      studio.hidot.splice(idx, 1);
      renderStudioHidot();
      recordStudioChange();
      scheduleSongSave();
    });

    const qInput = $one<HTMLTextAreaElement>(".hida-q-input", card);
    const aInput = $one<HTMLTextAreaElement>(".hida-a-input", card);
    qInput.addEventListener("input", () => {
      hida.question = qInput.value;
      recordStudioChange(`hida-q-${hida.id}`);
      scheduleSongSave();
    });
    aInput.addEventListener("input", () => {
      hida.answer = aInput.value;
      recordStudioChange(`hida-a-${hida.id}`);
      scheduleSongSave();
    });

    const qDrop = $one(".hida-q-drop", card);
    bindImageDropzone(qDrop, hida, "q");
    card.querySelector(".btn-change-q")?.addEventListener("click", () => $one<HTMLInputElement>("input[type=file]", qDrop).click());
    card.querySelector(".btn-remove-q")?.addEventListener("click", () => removeHidaImage(hida, "q"));

    const modeSelect = $one<HTMLSelectElement>(".hida-ans-mode", card);
    modeSelect.addEventListener("change", () => {
      hida.answer_image_mode = modeSelect.value as HidaAnswerImageMode;
      if (hida.answer_image_mode !== "custom") {
        const key = pendingKey(hida.id, "a");
        const prev = studio.pendingHidaImages.get(key);
        if (prev) {
          URL.revokeObjectURL(prev.previewUrl);
          studio.pendingHidaImages.delete(key);
        }
        delete hida.answer_image;
      }
      renderStudioHidot();
      recordStudioChange();
      scheduleSongSave();
    });

    const aDrop = card.querySelector<HTMLElement>(".hida-a-drop");
    if (aDrop) {
      bindImageDropzone(aDrop, hida, "a");
      card.querySelector(".btn-change-a")?.addEventListener("click", () => $one<HTMLInputElement>("input[type=file]", aDrop).click());
      card.querySelector(".btn-remove-a")?.addEventListener("click", () => removeHidaImage(hida, "a"));
    }

    container.appendChild(card);
  });
}

export function setupStudioHidot(): void {
  $("btn-add-hida").addEventListener("click", () => {
    studio.hidot.push({
      id: newHidaId(),
      difficulty: "easy",
      question: "",
      answer: "",
      answer_image_mode: "reuse",
    });
    renderStudioHidot();
    recordStudioChange();
    scheduleSongSave();
    const list = $("studio-hidot-list");
    const lastInput = list.querySelector<HTMLTextAreaElement>(".hida-card:last-child .hida-q-input");
    lastInput?.focus();
    lastInput?.closest(".hida-card")?.scrollIntoView({ behavior: "smooth", block: "nearest" });
  });
}
