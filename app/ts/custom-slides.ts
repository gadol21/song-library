// Reusable Custom Slides library & editor modal (inside the Setlist tab).
import { errorDetail } from "./api.ts";
import { $, $one, icon } from "./dom.ts";
import { animateFlip, captureTops, rowVerticalCenters } from "./drag-reorder.ts";
import type { DragInsertLocalSession } from "./drag-reorder.ts";
import { formatTime, textDirection } from "./format.ts";
import { ensurePngOrJpeg } from "./hidot.ts";
import { html, setHtml } from "./html.ts";
import { applyAutoSlideDrop, dropIndexForY, isPointInRect, partitionAutoSlides } from "./performances.ts";
import { app } from "./state.ts";
import { showToast } from "./toast.ts";
import type { CustomSlide, CustomSlideKind, SlideAutoZone, SlideMediaEnd } from "./types.ts";

let editingSlide: CustomSlide | null = null;
let pendingImage: { file: File; previewUrl: string } | null = null;
let pendingAudio: File | null = null;
let pendingVideo: File | null = null;
let removeImageFlag = false;
let removeAudioFlag = false;
let removeVideoFlag = false;
let savingSlide = false;
let mediaEndTouched = false;
let autoOrderSaveSeq = 0;
let autoSectionCollapsed = true;
let onSlidesMutated: (() => void) | null = null;

export function defaultMediaEndForKind(kind: CustomSlideKind): SlideMediaEnd {
  return kind === "video" ? "advance" : "loop";
}

export function slideImageUrl(slide: Pick<CustomSlide, "id" | "updated_at">): string {
  return `/api/slides/${encodeURIComponent(slide.id)}/image?v=${Math.floor(slide.updated_at || 0)}`;
}

export function slideAudioUrl(slide: Pick<CustomSlide, "id" | "updated_at">): string {
  return `/api/slides/${encodeURIComponent(slide.id)}/audio?v=${Math.floor(slide.updated_at || 0)}`;
}

export function slideVideoUrl(slide: Pick<CustomSlide, "id" | "updated_at">): string {
  return `/api/slides/${encodeURIComponent(slide.id)}/video?v=${Math.floor(slide.updated_at || 0)}`;
}

export function slideThumbnailUrl(slide: Pick<CustomSlide, "id" | "updated_at">): string {
  return `/api/slides/${encodeURIComponent(slide.id)}/thumbnail?v=${Math.floor(slide.updated_at || 0)}`;
}

/** Thumbnail URL used for both inline row thumbs and enlarged hover popups (image slides and video slides). */
export function slidePreviewThumbUrl(slide: Pick<CustomSlide, "id" | "kind" | "has_image" | "has_video" | "updated_at">): string | null {
  if (slide.kind === "image" && slide.has_image) return slideImageUrl(slide);
  if (slide.kind === "video" && slide.has_video) return slideThumbnailUrl(slide);
  return null;
}

export function slideThumbInnerHtml(slide: CustomSlide | undefined) {
  if (slide?.kind === "image" && slide.has_image) {
    return html`<img src="${slideImageUrl(slide)}" alt="" draggable="false">`;
  }
  if (slide?.kind === "video" && slide.has_video) {
    return html`<img src="${slideThumbnailUrl(slide)}" alt="" draggable="false"><span class="slide-thumb-play" aria-hidden="true">${icon("play")}</span>`;
  }
  return icon(slide?.kind === "video" ? "video" : slide?.kind === "text" ? "text" : "image");
}

export async function loadCustomSlides(): Promise<void> {
  try {
    const res = await fetch("/api/slides");
    if (!res.ok) return;
    app.slides = await res.json();
    onSlidesMutated?.();
  } catch (err) {
    console.error("Error loading custom slides", err);
  }
}

function clearPendingMedia(): void {
  if (pendingImage) {
    URL.revokeObjectURL(pendingImage.previewUrl);
    pendingImage = null;
  }
  pendingAudio = null;
  pendingVideo = null;
  removeImageFlag = false;
  removeAudioFlag = false;
  removeVideoFlag = false;
}

function selectedKind(): CustomSlideKind {
  const checked = document.querySelector<HTMLInputElement>('input[name="cs-kind"]:checked');
  const val = checked?.value;
  return val === "text" || val === "video" ? val : "image";
}

function selectedMediaEnd(): SlideMediaEnd {
  const checked = document.querySelector<HTMLInputElement>('input[name="cs-media-end"]:checked');
  if (checked?.value === "advance" || checked?.value === "loop") return checked.value;
  return defaultMediaEndForKind(selectedKind());
}

function setRadio(name: string, value: string): void {
  document.querySelectorAll<HTMLInputElement>(`input[name="${name}"]`).forEach((r) => {
    r.checked = r.value === value;
  });
}

function hasAudioNow(): boolean {
  if (pendingAudio) return true;
  if (removeAudioFlag) return false;
  return !!editingSlide?.has_audio;
}

function hasVideoNow(): boolean {
  if (pendingVideo) return true;
  if (removeVideoFlag) return false;
  return !!editingSlide?.has_video;
}

function syncSaveButtonState(): void {
  $("cs-save").disabled = savingSlide || !$("cs-title").value.trim();
}

function syncModalVisibility(): void {
  const kind = selectedKind();
  $("cs-text-group").hidden = kind === "video";
  $("cs-image-group").hidden = kind !== "image";
  $("cs-audio-group").hidden = kind === "video";
  $("cs-video-group").hidden = kind !== "video";
  $("cs-text-hint").textContent = kind === "text" ? "(יוצג במרכז השקופית על רקע בהיר נקי)" : "(אופציונלי — השאר ריק לתמונה על מסך מלא)";

  const showMediaEnd = (kind === "video" && hasVideoNow()) || (kind !== "video" && hasAudioNow());
  $("cs-media-end-group").hidden = !showMediaEnd;

  // Image preview
  const imgUrl = pendingImage ? pendingImage.previewUrl : !removeImageFlag && editingSlide?.has_image ? slideImageUrl(editingSlide) : null;
  $("cs-image-empty").hidden = !!imgUrl;
  $("cs-image-preview-wrap").hidden = !imgUrl;
  if (imgUrl) {
    $("cs-image-preview").src = imgUrl;
  }

  // Audio status
  const audioOn = hasAudioNow();
  $("cs-audio-remove").hidden = !audioOn;
  $("cs-audio-name").textContent = pendingAudio
    ? pendingAudio.name
    : audioOn && editingSlide?.audio_filename
      ? editingSlide.audio_filename
      : $("cs-audio-name").dataset.placeholder!;
  $("cs-audio-status").textContent = audioOn && !pendingAudio && editingSlide?.duration ? `שמע שמור (${formatTime(editingSlide.duration).split(".")[0]})` : "";

  // Video status & saved thumbnail preview
  const videoOn = hasVideoNow();
  $("cs-video-name").textContent = pendingVideo
    ? pendingVideo.name
    : videoOn && editingSlide?.video_filename
      ? editingSlide.video_filename
      : $("cs-video-name").dataset.placeholder!;
  $("cs-video-status").textContent =
    videoOn && !pendingVideo && editingSlide?.duration ? `סרטון שמור (${formatTime(editingSlide.duration).split(".")[0]})` : "";
  const savedVideoThumb =
    !pendingVideo && !removeVideoFlag && editingSlide?.kind === "video" && editingSlide.has_video ? slideThumbnailUrl(editingSlide) : null;
  const videoThumbWrap = $("cs-video-thumb-wrap");
  const videoThumb = $("cs-video-thumb");
  if (savedVideoThumb) {
    videoThumbWrap.hidden = false;
    if (videoThumb.getAttribute("src") !== savedVideoThumb) {
      videoThumb.src = savedVideoThumb;
    }
  } else {
    videoThumbWrap.hidden = true;
    videoThumb.removeAttribute("src");
  }

  const autoInclude = $("cs-auto-include").checked;
  $("cs-auto-pin-end-wrap").hidden = !autoInclude;
  if (!autoInclude) {
    $("cs-auto-pin-end").checked = false;
  }
  syncSaveButtonState();
}

function showSlideError(msg: string): void {
  const el = $("cs-error");
  el.textContent = msg;
  el.hidden = !msg;
}

export function openCustomSlideModal(slide: CustomSlide | null = null): void {
  clearPendingMedia();
  editingSlide = slide;
  showSlideError("");
  $("cs-modal-title").textContent = slide ? `עריכת שקופית: ${slide.title}` : "שקופית מותאמת חדשה";
  $("cs-title").value = slide?.title || "";
  $("cs-text").value = slide?.text || "";
  const kind = slide?.kind || "image";
  setRadio("cs-kind", kind);
  mediaEndTouched = !!(slide && (slide.has_audio || slide.kind === "video"));
  setRadio("cs-media-end", slide?.media_end || defaultMediaEndForKind(kind));
  $("cs-auto-include").checked = !!slide?.auto_include;
  $("cs-auto-pin-end").checked = !!(slide?.auto_include && slide?.auto_pin_end);
  $("cs-mp4-duration").value = slide?.mp4_duration ? String(slide.mp4_duration) : "";
  $("cs-image-file").value = "";
  $("cs-audio-file").value = "";
  $("cs-video-file").value = "";
  syncModalVisibility();
  $("custom-slide-modal").classList.add("active");
  $("cs-title").focus();
}

function closeCustomSlideModal(): void {
  if (savingSlide) return;
  $("custom-slide-modal").classList.remove("active");
  clearPendingMedia();
}

async function handleChosenImage(rawFile: File): Promise<void> {
  try {
    const file = await ensurePngOrJpeg(rawFile);
    if (pendingImage) URL.revokeObjectURL(pendingImage.previewUrl);
    pendingImage = { file, previewUrl: URL.createObjectURL(file) };
    removeImageFlag = false;
    syncModalVisibility();
  } catch (err) {
    showSlideError(err instanceof Error ? err.message : "שגיאה בקריאת התמונה");
  }
}

async function saveCustomSlideFromModal(): Promise<void> {
  if (savingSlide) return;
  const title = $("cs-title").value.trim();
  if (!title) {
    showSlideError("נא להזין שם לשקופית");
    $("cs-title").focus();
    return;
  }
  const kind = selectedKind();
  const text = $("cs-text").value.trim();
  const hasImg = !!pendingImage || (!removeImageFlag && !!editingSlide?.has_image);
  const hasVid = hasVideoNow();
  if (kind === "image" && !hasImg && !text) {
    showSlideError("נא לבחור תמונה או להזין טקסט לשקופית");
    return;
  }
  if (kind === "text" && !text) {
    showSlideError("נא להזין טקסט לשקופית");
    $("cs-text").focus();
    return;
  }
  if (kind === "video" && !hasVid) {
    showSlideError("נא לבחור קובץ וידאו MP4");
    return;
  }

  const rawMp4 = $("cs-mp4-duration").value.trim();
  let mp4Duration: number | null = null;
  if (rawMp4 !== "") {
    const num = Number(rawMp4);
    if (!Number.isFinite(num) || num < 1 || num > 3600) {
      showSlideError("משך MP4 חייב להיות מספר בין 1 ל-3600 שניות");
      return;
    }
    mp4Duration = num;
  }

  const autoInclude = $("cs-auto-include").checked;
  const payload = {
    id: editingSlide?.id || "",
    title,
    kind,
    text: kind === "video" ? "" : text,
    media_end: selectedMediaEnd(),
    auto_include: autoInclude,
    auto_pin_end: autoInclude && $("cs-auto-pin-end").checked,
    mp4_duration: mp4Duration,
  };

  const form = new FormData();
  form.append("slide_json", JSON.stringify(payload));
  if (pendingImage) form.append("image_file", pendingImage.file);
  if (pendingAudio) form.append("audio_file", pendingAudio);
  if (pendingVideo) form.append("video_file", pendingVideo);
  if (removeImageFlag) form.append("remove_image", "1");
  if (removeAudioFlag) form.append("remove_audio", "1");
  if (removeVideoFlag) form.append("remove_video", "1");

  savingSlide = true;
  syncSaveButtonState();
  showSlideError("");
  try {
    const res = await fetch("/api/slides", { method: "POST", body: form });
    if (!res.ok) throw new Error(await errorDetail(res, "שגיאה בשמירת השקופית"));
    const saved: CustomSlide = await res.json();
    const at = app.slides.findIndex((s) => s.id === saved.id);
    if (at >= 0) app.slides[at] = saved;
    else app.slides.push(saved);
    await loadCustomSlides();
    savingSlide = false;
    syncSaveButtonState();
    closeCustomSlideModal();
    showToast(`השקופית "${saved.title}" נשמרה`, "success");
  } catch (err) {
    savingSlide = false;
    syncSaveButtonState();
    showSlideError(err instanceof Error ? err.message : "שגיאה בשמירת השקופית");
  }
}

export async function deleteCustomSlide(slide: CustomSlide): Promise<void> {
  if (!confirm(`למחוק את השקופית "${slide.title}" מהמאגר?`)) return;
  try {
    const res = await fetch(`/api/slides/${encodeURIComponent(slide.id)}`, { method: "DELETE" });
    if (!res.ok) throw new Error();
    app.slides = app.slides.filter((s) => s.id !== slide.id);
    onSlidesMutated?.();
    showToast("השקופית נמחקה", "success");
  } catch {
    showToast("שגיאה במחיקת השקופית", "error");
  }
}

let hoverPreviewAnchor: HTMLElement | null = null;

function positionHoverPreview(anchor: HTMLElement): void {
  const popup = $("slide-hover-preview");
  const rect = anchor.getBoundingClientRect();
  const gap = 10;
  const margin = 12;
  const popW = popup.offsetWidth || 280;
  const popH = popup.offsetHeight || 190;

  // Prefer placing above the thumbnail; fall back below if near the top edge.
  let top = rect.top - popH - gap;
  if (top < margin) {
    top = rect.bottom + gap;
  }
  top = Math.max(margin, Math.min(window.innerHeight - popH - margin, top));

  let left = rect.left + rect.width / 2 - popW / 2;
  left = Math.max(margin, Math.min(window.innerWidth - popW - margin, left));

  popup.style.top = `${Math.round(top)}px`;
  popup.style.left = `${Math.round(left)}px`;
}

export function hideSlideHoverPreview(): void {
  hoverPreviewAnchor = null;
  const popup = $("slide-hover-preview");
  popup.hidden = true;
}

export function attachSlideHoverPreview(thumbEl: HTMLElement, slide: CustomSlide): void {
  const url = slidePreviewThumbUrl(slide);
  if (!url) return;
  const thumbImg = thumbEl.querySelector("img");
  if (thumbImg && slide.kind === "video") {
    thumbImg.addEventListener("error", () => {
      thumbEl.dataset.thumbFailed = "1";
      setHtml(thumbEl, icon("video"));
      if (hoverPreviewAnchor === thumbEl) hideSlideHoverPreview();
    });
  }
  thumbEl.addEventListener("pointerenter", (e) => {
    if (e.pointerType === "touch") return;
    if (thumbEl.dataset.thumbFailed === "1") return;
    if (document.body.classList.contains("is-dragging-setlist")) return;
    if (document.querySelector(".modal-overlay.active")) return;
    const popup = $("slide-hover-preview");
    const img = $("slide-hover-preview-img");
    const badge = $("slide-hover-preview-badge");
    const durationEl = $("slide-hover-preview-duration");
    hoverPreviewAnchor = thumbEl;
    const reposition = () => {
      if (hoverPreviewAnchor === thumbEl && !popup.hidden) positionHoverPreview(thumbEl);
    };
    img.onload = reposition;
    img.onerror = () => {
      if (hoverPreviewAnchor === thumbEl) hideSlideHoverPreview();
    };
    if (img.getAttribute("src") !== url) {
      img.src = url;
    }
    const isVideo = slide.kind === "video";
    popup.classList.toggle("is-video", isVideo);
    badge.hidden = !isVideo;
    if (isVideo) {
      const dur = slide.duration ? formatTime(slide.duration).split(".")[0] : "";
      durationEl.textContent = dur;
      durationEl.hidden = !dur;
    } else {
      durationEl.hidden = true;
    }
    popup.hidden = false;
    positionHoverPreview(thumbEl);
  });
  thumbEl.addEventListener("pointerleave", () => {
    if (hoverPreviewAnchor === thumbEl) hideSlideHoverPreview();
  });
  thumbEl.addEventListener("pointerdown", () => {
    if (hoverPreviewAnchor === thumbEl) hideSlideHoverPreview();
  });
}

export function bindSlidePreviewTrigger(el: HTMLElement, slide: CustomSlide): void {
  el.classList.add("is-clickable");
  el.setAttribute("role", "button");
  el.setAttribute("tabindex", "0");
  if (!el.getAttribute("title")) {
    el.setAttribute("title", slide.kind === "video" ? "לחץ לצפייה בסרטון" : "לחץ לתצוגה מקדימה");
  }
  el.addEventListener("click", () => openSlidePreviewModal(slide));
  el.addEventListener("keydown", (e) => {
    if (e.key === "Enter" || e.key === " ") {
      e.preventDefault();
      openSlidePreviewModal(slide);
    }
  });
}

function slideBadgesHtml(slide: CustomSlide) {
  return [
    slide.auto_include ? html`<span class="mini-badge mini-badge-auto">${slide.auto_pin_end ? "פתיחה אוטומטית · נעוץ בסוף" : "פתיחה אוטומטית"}</span>` : "",
    slide.kind === "video" ? html`<span class="mini-badge">${icon("video")} סרטון</span>` : "",
    slide.kind === "text" ? html`<span class="mini-badge">${icon("text")} טקסט</span>` : "",
    slide.has_audio ? html`<span class="mini-badge">${icon("music")} שמע</span>` : "",
    (slide.has_audio || slide.kind === "video") && slide.media_end === "loop"
      ? html`<span class="mini-badge">${icon("repeat")} לולאה</span>`
      : slide.has_audio || slide.kind === "video"
        ? html`<span class="mini-badge">${icon("next")} מעבר אוטומטי</span>`
        : "",
  ];
}

export function openSlidePreviewModal(slide: CustomSlide): void {
  hideSlideHoverPreview();
  const modal = $("slide-preview-modal");
  const stage = $("sp-stage");
  const video = $("sp-video");
  const audioWrap = $("sp-audio-wrap");
  const audio = $("sp-audio");

  $("sp-modal-title").textContent = slide.title;
  setHtml($("sp-modal-badges"), html`${slideBadgesHtml(slide)}`);

  // Reset any previous media
  video.pause();
  video.removeAttribute("src");
  video.removeAttribute("poster");
  video.load();
  video.hidden = true;
  audio.pause();
  audio.removeAttribute("src");
  audio.load();
  audioWrap.hidden = true;

  if (slide.kind === "video" && slide.has_video) {
    stage.hidden = true;
    stage.innerHTML = "";
    video.hidden = false;
    video.loop = slide.media_end === "loop";
    video.poster = slideThumbnailUrl(slide);
    video.src = slideVideoUrl(slide);
    modal.classList.add("active");
    video.play().catch(() => {});
    return;
  }

  stage.hidden = false;
  const text = (slide.text || "").trim();
  const imgUrl = slide.has_image && slide.kind === "image" ? slideImageUrl(slide) : null;
  if (imgUrl && !text) {
    setHtml(
      stage,
      html`
      <div class="sp-image-only">
        <img class="sp-image" src="${imgUrl}" alt="${slide.title}">
      </div>
    `,
    );
  } else {
    const dir = textDirection(text || slide.title);
    setHtml(
      stage,
      html`
      <div class="sp-card${imgUrl ? " has-image" : ""}" dir="${dir}">
        <div class="sp-card-text">${text || slide.title}</div>
        ${imgUrl ? html`<div class="sp-card-img-wrap"><img class="sp-image" src="${imgUrl}" alt="${slide.title}"></div>` : ""}
      </div>
    `,
    );
  }
  if (slide.has_audio) {
    audioWrap.hidden = false;
    audio.loop = slide.media_end === "loop";
    audio.src = slideAudioUrl(slide);
  }

  modal.classList.add("active");
}

export function closeSlidePreviewModal(): void {
  const modal = $("slide-preview-modal");
  if (!modal.classList.contains("active")) return;
  modal.classList.remove("active");
  const video = $("sp-video");
  video.pause();
  video.removeAttribute("src");
  video.removeAttribute("poster");
  video.load();
  const audio = $("sp-audio");
  audio.pause();
  audio.removeAttribute("src");
  audio.load();
}

export function setupCustomSlides(onChanged: () => void): void {
  onSlidesMutated = onChanged;
  const modal = $("custom-slide-modal");
  const previewModal = $("slide-preview-modal");
  $("btn-new-slide").addEventListener("click", () => openCustomSlideModal(null));
  $("cs-cancel").addEventListener("click", closeCustomSlideModal);
  $("cs-close-x").addEventListener("click", closeCustomSlideModal);
  $("cs-save").addEventListener("click", () => void saveCustomSlideFromModal());
  modal.addEventListener("click", (e) => {
    if (e.target === modal) closeCustomSlideModal();
  });
  $("sp-close-x").addEventListener("click", closeSlidePreviewModal);
  previewModal.addEventListener("click", (e) => {
    if (e.target === previewModal) closeSlidePreviewModal();
  });
  window.addEventListener("keydown", (e) => {
    if (e.key === "Escape") {
      if (previewModal.classList.contains("active")) {
        closeSlidePreviewModal();
        return;
      }
      if (modal.classList.contains("active")) closeCustomSlideModal();
    }
  });
  window.addEventListener("scroll", hideSlideHoverPreview, { capture: true, passive: true });
  window.addEventListener("blur", hideSlideHoverPreview);

  $("cs-title").addEventListener("input", syncSaveButtonState);
  document.querySelectorAll<HTMLInputElement>('input[name="cs-kind"]').forEach((r) => {
    r.addEventListener("change", () => {
      if (!mediaEndTouched) {
        setRadio("cs-media-end", defaultMediaEndForKind(selectedKind()));
      }
      syncModalVisibility();
    });
  });
  document.querySelectorAll<HTMLInputElement>('input[name="cs-media-end"]').forEach((r) => {
    r.addEventListener("change", () => {
      mediaEndTouched = true;
    });
  });
  $("cs-auto-include").addEventListener("change", syncModalVisibility);

  // Image dropzone + paste
  const drop = $("cs-image-drop");
  const imgInput = $("cs-image-file");
  drop.addEventListener("click", (e) => {
    if ((e.target as HTMLElement).closest("button")) return;
    imgInput.click();
  });
  $("cs-image-change").addEventListener("click", () => imgInput.click());
  $("cs-image-remove").addEventListener("click", () => {
    if (pendingImage) {
      URL.revokeObjectURL(pendingImage.previewUrl);
      pendingImage = null;
    }
    removeImageFlag = true;
    imgInput.value = "";
    syncModalVisibility();
  });
  imgInput.addEventListener("change", () => {
    const f = imgInput.files?.[0];
    if (f) void handleChosenImage(f);
    imgInput.value = "";
  });
  drop.addEventListener("dragover", (e) => {
    e.preventDefault();
    drop.classList.add("is-dragover");
  });
  drop.addEventListener("dragleave", () => drop.classList.remove("is-dragover"));
  drop.addEventListener("drop", (e) => {
    e.preventDefault();
    drop.classList.remove("is-dragover");
    const f = e.dataTransfer?.files?.[0];
    if (f && f.type.startsWith("image/")) void handleChosenImage(f);
  });
  modal.addEventListener("paste", (e) => {
    if (!modal.classList.contains("active") || selectedKind() !== "image") return;
    const item = Array.from(e.clipboardData?.items || []).find((it) => it.type.startsWith("image/"));
    const f = item?.getAsFile();
    if (f) {
      e.preventDefault();
      void handleChosenImage(f);
    }
  });

  // Audio picker
  $("cs-audio-file").addEventListener("change", () => {
    const f = $("cs-audio-file").files?.[0];
    if (f) {
      pendingAudio = f;
      removeAudioFlag = false;
      syncModalVisibility();
    }
  });
  $("cs-audio-remove").addEventListener("click", () => {
    pendingAudio = null;
    removeAudioFlag = true;
    $("cs-audio-file").value = "";
    syncModalVisibility();
  });

  // Video picker & saved thumbnail preview
  $("cs-video-file").addEventListener("change", () => {
    const f = $("cs-video-file").files?.[0];
    if (f) {
      pendingVideo = f;
      removeVideoFlag = false;
      syncModalVisibility();
    }
  });
  $("cs-video-thumb").addEventListener("error", () => {
    $("cs-video-thumb-wrap").hidden = true;
  });
  $("cs-video-thumb-wrap").addEventListener("click", () => {
    if (editingSlide && editingSlide.kind === "video" && editingSlide.has_video) {
      openSlidePreviewModal(editingSlide);
    }
  });
}

async function saveSlideAutoOrder(unpinnedIds: string[], pinnedIds: string[]): Promise<void> {
  const seq = ++autoOrderSaveSeq;
  try {
    const res = await fetch("/api/slides/auto-order", {
      method: "PUT",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ unpinned_ids: unpinnedIds, pinned_ids: pinnedIds }),
    });
    if (!res.ok) throw new Error(await errorDetail(res, "שגיאה בשמירת סדר הפתיחה האוטומטית"));
    const saved: CustomSlide[] = await res.json();
    if (seq !== autoOrderSaveSeq) return;
    app.slides = saved;
    onSlidesMutated?.();
  } catch (err) {
    if (seq !== autoOrderSaveSeq) return;
    showToast(err instanceof Error ? err.message : "שגיאה בשמירת סדר הפתיחה האוטומטית", "error");
    await loadCustomSlides();
  }
}

export function handleSlideAutoDrop(slideId: string, zone: SlideAutoZone, targetIndex: number): void {
  const result = applyAutoSlideDrop(app.slides, slideId, zone, targetIndex);
  if (!result.changed) return;
  app.slides = result.slides;
  onSlidesMutated?.();
  void saveSlideAutoOrder(result.unpinnedIds, result.pinnedIds);
}

function buildSlideRow(slide: CustomSlide, isAdded: boolean, isSearchActive: boolean, onAdd: (slide: CustomSlide) => void): HTMLElement {
  const item = document.createElement("div");
  item.className = isAdded ? "row-item row-slide-avail is-draggable is-added" : "row-item row-slide-avail is-draggable";
  item.dataset.dragType = "slide";
  item.dataset.slideId = slide.id;

  const badges = [
    slide.kind === "video" ? html`<span class="mini-badge">${icon("video")} סרטון</span>` : "",
    slide.has_audio ? html`<span class="mini-badge">${icon("music")} שמע</span>` : "",
    (slide.has_audio || slide.kind === "video") && slide.media_end === "loop"
      ? html`<span class="mini-badge">${icon("repeat")} לולאה</span>`
      : slide.has_audio || slide.kind === "video"
        ? html`<span class="mini-badge">${icon("next")} מעבר אוטומטי</span>`
        : "",
  ].filter(Boolean);

  const dragTitle = isSearchActive ? "גרור להופעה" : "גרור להופעה או לשינוי סדר פתיחה";

  setHtml(
    item,
    html`
      <span class="drag-handle picker-drag-handle" aria-hidden="true" title="${dragTitle}">${icon("grip")}</span>
      <div class="slide-thumb">
        ${slideThumbInnerHtml(slide)}
      </div>
      <div class="row-main">
        <div class="row-title" title="${slide.title}">${slide.title}</div>
        ${badges.length > 0 ? html`<div class="slide-badges-row">${badges}</div>` : ""}
      </div>
      <div class="row-actions">
        <button type="button" class="icon-btn icon-btn-sm icon-btn-ghost btn-edit-slide" title="ערוך שקופית">${icon("edit")}</button>
        <button type="button" class="icon-btn icon-btn-sm icon-btn-ghost icon-btn-danger btn-del-slide" title="מחק שקופית">${icon("trash")}</button>
        <button type="button" class="btn btn-secondary btn-sm btn-add-slide" title="הוסף להופעה">
          ${icon("plus")}<span>${isAdded ? "שוב" : "הוסף"}</span>
        </button>
      </div>
    `,
  );

  const thumbEl = $one(".slide-thumb", item);
  const mainEl = $one(".row-main", item);
  bindSlidePreviewTrigger(thumbEl, slide);
  bindSlidePreviewTrigger(mainEl, slide);
  attachSlideHoverPreview(thumbEl, slide);
  $one(".btn-edit-slide", item).addEventListener("click", () => openCustomSlideModal(slide));
  $one(".btn-del-slide", item).addEventListener("click", () => void deleteCustomSlide(slide));
  $one(".btn-add-slide", item).addEventListener("click", () => onAdd(slide));
  return item;
}

export function renderAvailableSlides(search: string, addedIds: ReadonlySet<string>, onAdd: (slide: CustomSlide) => void): void {
  hideSlideHoverPreview();
  const container = $("setlist-available-slides");
  const prevScrollTop = container.scrollTop;
  const needle = search.trim().toLowerCase();
  const isSearchActive = needle.length > 0;
  container.dataset.searchActive = isSearchActive ? "true" : "false";

  const filtered = app.slides.filter((s) => !needle || s.title.toLowerCase().includes(needle) || (s.text || "").toLowerCase().includes(needle));
  container.innerHTML = "";
  if (filtered.length === 0) {
    setHtml(
      container,
      html`<div class="list-empty">
        ${app.slides.length === 0 ? 'עדיין אין שקופיות מותאמות. לחץ על "שקופית חדשה" כדי ליצור שקופית פתיחה, תמונה, שמע או סרטון.' : "לא נמצאו שקופיות שמתאימות לחיפוש."}
      </div>`,
    );
    return;
  }

  const { unpinned, pinned, other } = partitionAutoSlides(filtered);
  const showAutoSection = !isSearchActive || unpinned.length > 0 || pinned.length > 0;
  const showOtherSection = !isSearchActive || other.length > 0;

  if (showAutoSection) {
    const isAutoCollapsed = !isSearchActive && autoSectionCollapsed;
    const autoCount = unpinned.length + pinned.length;
    const autoSec = document.createElement("div");
    autoSec.className = isAutoCollapsed ? "slides-section slides-section-auto is-collapsed" : "slides-section slides-section-auto";
    autoSec.dataset.slideSection = "auto";
    autoSec.dataset.collapsed = isAutoCollapsed ? "true" : "false";

    const headerHtml = isSearchActive
      ? html`
          <div class="slides-section-header">
            <span class="slides-section-title">פתיחה אוטומטית</span>
          </div>
        `
      : html`
          <button type="button" class="slides-section-toggle" aria-expanded="${isAutoCollapsed ? "false" : "true"}">
            <span class="slides-section-toggle-main">
              <span class="slides-section-chevron" aria-hidden="true">${icon("down")}</span>
              <span class="slides-section-title">פתיחה אוטומטית</span>
              <span class="slides-section-count">${autoCount}</span>
            </span>
            <span class="slides-section-hint">${isAutoCollapsed ? "לחץ להרחבה וסידור" : "יתווספו בסדר זה לכל הופעה חדשה"}</span>
            <span class="slides-collapsed-drop-hint">שחרר כאן לפתיחה אוטומטית</span>
          </button>
        `;

    setHtml(
      autoSec,
      html`
        ${headerHtml}
        <div class="slides-auto-body" ${isAutoCollapsed ? "hidden" : ""}>
          <div class="slides-drop-zone slides-drop-zone-unpinned" data-slide-zone="unpinned">
            ${!isSearchActive ? html`<div class="slides-zone-empty" ${unpinned.length > 0 ? "hidden" : ""}>גרור שקופיות לכאן לפתיחה אוטומטית</div>` : ""}
          </div>
          ${
            !isSearchActive || pinned.length > 0
              ? html`
                <div class="slides-pin-divider" data-slide-pin-divider="true">
                  <span class="slides-pin-divider-label">נעוץ בסוף הפתיחה</span>
                </div>
                <div class="slides-drop-zone slides-drop-zone-pinned" data-slide-zone="pinned">
                  ${!isSearchActive ? html`<div class="slides-zone-empty slides-zone-empty-pinned" ${pinned.length > 0 ? "hidden" : ""}>גרור לכאן כדי שיישארו בסוף הפתיחה</div>` : ""}
                </div>
              `
              : ""
          }
        </div>
      `,
    );

    if (!isSearchActive) {
      const toggleBtn = $one<HTMLButtonElement>(".slides-section-toggle", autoSec);
      const autoBody = $one<HTMLElement>(".slides-auto-body", autoSec);
      const hintEl = $one<HTMLElement>(".slides-section-hint", toggleBtn);
      toggleBtn.addEventListener("click", () => {
        autoSectionCollapsed = !autoSectionCollapsed;
        autoSec.classList.toggle("is-collapsed", autoSectionCollapsed);
        autoSec.dataset.collapsed = autoSectionCollapsed ? "true" : "false";
        toggleBtn.setAttribute("aria-expanded", String(!autoSectionCollapsed));
        autoBody.hidden = autoSectionCollapsed;
        hintEl.textContent = autoSectionCollapsed ? "לחץ להרחבה וסידור" : "יתווספו בסדר זה לכל הופעה חדשה";
      });
    }

    const unpinnedZone = $one<HTMLElement>('[data-slide-zone="unpinned"]', autoSec);
    for (const slide of unpinned) {
      unpinnedZone.appendChild(buildSlideRow(slide, addedIds.has(slide.id), isSearchActive, onAdd));
    }

    const pinnedZone = autoSec.querySelector<HTMLElement>('[data-slide-zone="pinned"]');
    if (pinnedZone) {
      for (const slide of pinned) {
        pinnedZone.appendChild(buildSlideRow(slide, addedIds.has(slide.id), isSearchActive, onAdd));
      }
    }

    container.appendChild(autoSec);
  }

  if (showOtherSection) {
    const otherSec = document.createElement("div");
    otherSec.className = "slides-section slides-section-other";
    otherSec.dataset.slideSection = "other";

    setHtml(
      otherSec,
      html`
        <div class="slides-section-header">
          <span class="slides-section-title">שאר השקופיות</span>
          ${!isSearchActive ? html`<span class="slides-remove-hint">שחרר כאן להסרה מפתיחה אוטומטית</span>` : ""}
        </div>
        <div class="slides-drop-zone slides-drop-zone-other" data-slide-zone="other">
          ${!isSearchActive ? html`<div class="slides-zone-empty" ${other.length > 0 ? "hidden" : ""}>גרור שקופית לכאן להסרה מפתיחה אוטומטית</div>` : ""}
        </div>
      `,
    );

    const otherZone = $one<HTMLElement>('[data-slide-zone="other"]', otherSec);
    for (const slide of other) {
      otherZone.appendChild(buildSlideRow(slide, addedIds.has(slide.id), isSearchActive, onAdd));
    }

    container.appendChild(otherSec);
  }

  container.scrollTop = prevScrollTop;
}

const SPRING_EXPAND_DELAY_MS = 350;

export function createSlideAutoReorderSession(
  slideId: string,
  slideTitle: string,
  sourceRow: HTMLElement,
  slidesContainer: HTMLElement,
): DragInsertLocalSession | null {
  if (slidesContainer.dataset.searchActive === "true") return null;

  const autoSection = slidesContainer.querySelector<HTMLElement>('[data-slide-section="auto"]');
  const autoBody = autoSection?.querySelector<HTMLElement>(".slides-auto-body") ?? null;
  const toggleBtn = autoSection?.querySelector<HTMLButtonElement>(".slides-section-toggle") ?? null;
  const unpinnedZone = slidesContainer.querySelector<HTMLElement>('[data-slide-zone="unpinned"]');
  const pinnedZone = slidesContainer.querySelector<HTMLElement>('[data-slide-zone="pinned"]');
  const otherZone = slidesContainer.querySelector<HTMLElement>('[data-slide-zone="other"]');
  const pinDivider = slidesContainer.querySelector<HTMLElement>('[data-slide-pin-divider="true"]');
  const otherSection = slidesContainer.querySelector<HTMLElement>('[data-slide-section="other"]');
  if (!autoSection || !autoBody || !unpinnedZone || !pinnedZone || !otherZone || !pinDivider || !otherSection) return null;

  const originZone = (sourceRow.closest<HTMLElement>("[data-slide-zone]")?.dataset.slideZone || "other") as SlideAutoZone;
  const isFromAuto = originZone === "unpinned" || originZone === "pinned";
  const originalParent = sourceRow.parentElement;
  const originalNextSibling = sourceRow.nextSibling;

  let insertPlaceholder: HTMLElement | null = null;
  let currentZone: SlideAutoZone | null = null;
  let currentIndex = 0;
  let springExpandTimer: ReturnType<typeof setTimeout> | null = null;
  let lastPointerX = 0;
  let lastPointerY = 0;

  slidesContainer.classList.add("is-reordering-slides");

  const clearSpringTimer = (): void => {
    if (springExpandTimer !== null) {
      clearTimeout(springExpandTimer);
      springExpandTimer = null;
    }
  };

  const expandAutoSectionForDrag = (): void => {
    autoSectionCollapsed = false;
    autoSection.classList.remove("is-collapsed", "is-collapsed-drop-active");
    autoSection.dataset.collapsed = "false";
    autoBody.hidden = false;
    if (toggleBtn) {
      toggleBtn.setAttribute("aria-expanded", "true");
      const hintEl = toggleBtn.querySelector<HTMLElement>(".slides-section-hint");
      if (hintEl) hintEl.textContent = "יתווספו בסדר זה לכל הופעה חדשה";
    }
  };

  const getZoneRows = (zoneEl: HTMLElement): HTMLElement[] =>
    Array.from(zoneEl.children).filter(
      (child): child is HTMLElement =>
        child instanceof HTMLElement && child !== sourceRow && child !== insertPlaceholder && child.matches(".row-item.row-slide-avail"),
    );

  const syncZoneEmpty = (zoneEl: HTMLElement): void => {
    const emptyEl = zoneEl.querySelector<HTMLElement>(":scope > .slides-zone-empty");
    if (!emptyEl) return;
    const hasContent = Array.from(zoneEl.children).some(
      (child) => child instanceof HTMLElement && (child.matches(".row-item.row-slide-avail") || child.matches(".slide-reorder-placeholder")),
    );
    emptyEl.hidden = hasContent;
  };

  const syncAllEmptyStates = (): void => {
    syncZoneEmpty(unpinnedZone);
    syncZoneEmpty(pinnedZone);
    syncZoneEmpty(otherZone);
  };

  const ensureInsertPlaceholder = (zone: "unpinned" | "pinned"): HTMLElement => {
    if (!insertPlaceholder) {
      const el = document.createElement("div");
      el.className = "row-item row-slide-avail slide-reorder-placeholder";
      el.setAttribute("aria-hidden", "true");
      setHtml(
        el,
        html`
          <div class="row-main">
            <div class="row-title">${slideTitle}</div>
          </div>
          <span class="insert-placeholder-hint"></span>
        `,
      );
      insertPlaceholder = el;
    }
    const hint = insertPlaceholder.querySelector<HTMLElement>(".insert-placeholder-hint");
    if (hint) {
      hint.textContent = zone === "pinned" ? "נעוץ בסוף" : "פתיחה אוטומטית";
    }
    return insertPlaceholder;
  };

  const resetDropState = (animate: boolean): void => {
    clearSpringTimer();
    const movingRows = animate ? [...getZoneRows(unpinnedZone), ...getZoneRows(pinnedZone)] : [];
    const beforeTop = animate ? captureTops(movingRows) : null;
    const scrollTop = slidesContainer.scrollTop;

    insertPlaceholder?.remove();

    if (isFromAuto && originalParent) {
      if (sourceRow.parentElement !== originalParent || sourceRow.nextSibling !== originalNextSibling) {
        originalParent.insertBefore(sourceRow, originalNextSibling);
      }
      sourceRow.classList.remove("is-drag-placeholder");
      sourceRow.classList.add("is-drag-source");
    }

    autoSection.classList.remove("is-collapsed-drop-active");
    unpinnedZone.classList.remove("is-drop-active");
    pinnedZone.classList.remove("is-drop-active");
    otherSection.classList.remove("is-drop-remove-active");
    otherZone.classList.remove("is-drop-remove-active");
    currentZone = null;
    currentIndex = 0;
    syncAllEmptyStates();
    slidesContainer.scrollTop = scrollTop;

    if (animate && beforeTop) {
      animateFlip(slidesContainer, movingRows, beforeTop);
    } else {
      for (const r of [...getZoneRows(unpinnedZone), ...getZoneRows(pinnedZone)]) {
        r.style.transition = "";
        r.style.transform = "";
      }
    }
  };

  const update = (pointerX: number, pointerY: number): boolean => {
    lastPointerX = pointerX;
    lastPointerY = pointerY;

    const panelRect = slidesContainer.getBoundingClientRect();
    if (!isPointInRect(pointerX, pointerY, panelRect)) {
      if (currentZone !== null || autoSection.classList.contains("is-collapsed-drop-active")) {
        resetDropState(true);
      } else {
        clearSpringTimer();
      }
      return false;
    }

    const otherSecRect = otherSection.getBoundingClientRect();

    // When Auto-add is collapsed, dragging an Other slide over the collapsed header highlights it
    // for quick append, and spring-expands after a brief hold for exact slot/pin placement.
    if (autoBody.hidden) {
      if (pointerY < otherSecRect.top) {
        autoSection.classList.add("is-collapsed-drop-active");
        currentZone = "unpinned";
        currentIndex = getZoneRows(unpinnedZone).length;
        if (springExpandTimer === null) {
          springExpandTimer = setTimeout(() => {
            springExpandTimer = null;
            if (!slidesContainer.classList.contains("is-reordering-slides") || !autoBody.hidden) return;
            expandAutoSectionForDrag();
            update(lastPointerX, lastPointerY);
          }, SPRING_EXPAND_DELAY_MS);
        }
        return true;
      }
      clearSpringTimer();
      if (currentZone !== null || autoSection.classList.contains("is-collapsed-drop-active")) {
        resetDropState(false);
      }
      return false;
    }

    clearSpringTimer();
    autoSection.classList.remove("is-collapsed-drop-active");

    const pinRect = pinDivider.getBoundingClientRect();
    const pinMidY = pinRect.top + pinRect.height / 2;

    let zone: SlideAutoZone;
    if (pointerY < pinMidY) {
      zone = "unpinned";
    } else if (pointerY < otherSecRect.top) {
      zone = "pinned";
    } else {
      zone = "other";
    }

    if (zone === "other") {
      if (!isFromAuto) {
        if (currentZone !== null) resetDropState(true);
        return false;
      }
      if (currentZone !== "other") {
        resetDropState(true);
        otherSection.classList.add("is-drop-remove-active");
        otherZone.classList.add("is-drop-remove-active");
        currentZone = "other";
        currentIndex = 0;
      }
      return true;
    }

    otherSection.classList.remove("is-drop-remove-active");
    otherZone.classList.remove("is-drop-remove-active");

    const targetZoneEl = zone === "unpinned" ? unpinnedZone : pinnedZone;
    const siblingZoneEl = zone === "unpinned" ? pinnedZone : unpinnedZone;
    targetZoneEl.classList.add("is-drop-active");
    siblingZoneEl.classList.remove("is-drop-active");

    const otherRows = getZoneRows(targetZoneEl);
    const otherCenters = rowVerticalCenters(targetZoneEl, otherRows, targetZoneEl.getBoundingClientRect());
    const nextIndex = dropIndexForY(pointerY, otherCenters);

    if (currentZone !== zone || currentIndex !== nextIndex) {
      const movingRows = [...getZoneRows(unpinnedZone), ...getZoneRows(pinnedZone)];
      const beforeTop = captureTops(movingRows);
      const scrollTop = slidesContainer.scrollTop;
      const refNode = otherRows[nextIndex] ?? null;

      if (isFromAuto) {
        sourceRow.classList.remove("is-drag-source");
        sourceRow.classList.add("is-drag-placeholder");
        targetZoneEl.insertBefore(sourceRow, refNode);
      } else {
        const placeholder = ensureInsertPlaceholder(zone);
        targetZoneEl.insertBefore(placeholder, refNode);
      }

      slidesContainer.scrollTop = scrollTop;
      currentZone = zone;
      currentIndex = nextIndex;
      syncAllEmptyStates();
      animateFlip(slidesContainer, movingRows, beforeTop);
    } else if (!isFromAuto) {
      ensureInsertPlaceholder(zone);
    }

    return true;
  };

  const cancel = (): void => {
    resetDropState(false);
    sourceRow.classList.remove("is-drag-placeholder", "is-drag-source");
    slidesContainer.classList.remove("is-reordering-slides");
  };

  const commit = (): void => {
    const zone = currentZone;
    const index = currentIndex;
    cancel();
    if (zone !== null) {
      handleSlideAutoDrop(slideId, zone, index);
    }
  };

  return {
    update,
    scrollContainer: slidesContainer,
    clear: () => {
      clearSpringTimer();
      if (currentZone !== null || autoSection.classList.contains("is-collapsed-drop-active")) {
        resetDropState(true);
      }
    },
    commit,
    cancel,
  };
}
