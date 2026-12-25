import { aiReviewBadgeMeta, countReviewStatuses, matchesReviewFilter } from "./ai-prepare.ts";
import type { ReviewFilter } from "./ai-prepare.ts";
import { bpmBadgeHtml, scheduleBpmPoll, setupBpmBadge } from "./bpm.ts";
import { $, $one, icon } from "./dom.ts";
import { exportSongPptx, exportSongVideo } from "./exports.ts";
import { formatTime } from "./format.ts";
import { html, setHtml } from "./html.ts";
import { searchSongs } from "./performances.ts";
import { pitchBadgeMeta } from "./pitch.ts";
import { openPreviewModal } from "./preview-modal.ts";
import { renderSetlistAvailableSongs, renderSetlistQueue } from "./setlist.ts";
import { analyzeSongTiming } from "./song-readiness.ts";
import { isVideoSong } from "./songs.ts";
import { app, studio } from "./state.ts";
import { flushPendingPitch } from "./studio-pitch.ts";
import { flushSongSave, loadSongIntoStudio, resetStudio } from "./studio-song.ts";
import { showToast } from "./toast.ts";
import type { Song } from "./types.ts";
import { convertVideoSong } from "./video-import.ts";

/** The whole library is loaded once and searched here, so typing never waits for the server */
export async function loadSongs(): Promise<void> {
  try {
    const res = await fetch("/api/songs");
    app.songs = await res.json();
    renderSongCards(app.songs);
    renderSetlistAvailableSongs();
    renderSetlistQueue();
    scheduleBpmPoll();
  } catch (err) {
    showToast("שגיאה בטעינת ספריית השירים", "error");
    console.error(err);
  }
}

function setupLibraryAddMenu(): void {
  const wrap = $("library-add-menu-wrap");
  const trigger = $("btn-library-add-menu");
  const menu = $("library-add-menu");

  const setOpen = (open: boolean) => {
    menu.hidden = !open;
    trigger.setAttribute("aria-expanded", String(open));
  };

  trigger.addEventListener("click", (e) => {
    e.stopPropagation();
    setOpen(Boolean(menu.hidden));
  });

  menu.addEventListener("click", (e) => {
    if ((e.target as HTMLElement).closest(".menu-item")) {
      setOpen(false);
    }
  });

  document.addEventListener("click", (e) => {
    if (!menu.hidden && !wrap.contains(e.target as Node)) {
      setOpen(false);
    }
  });

  document.addEventListener("keydown", (e) => {
    if (e.key === "Escape" && !menu.hidden) {
      setOpen(false);
      trigger.focus();
    }
  });
}

export function setupLibrary(): void {
  $("library-search").addEventListener("input", applySearch);
  setupLibraryAddMenu();
}

/** The cards on the page, in the order of the songs (they are built once and only hidden or shown by the search) */
let cards: { song: Song; el: HTMLElement }[] = [];
let noMatch: HTMLElement | null = null;
let activeReviewFilter: ReviewFilter = "all";

function renderLibraryReviewFilters(songs: Song[]): void {
  const bar = $("library-review-filters");
  const counts = countReviewStatuses(songs);
  if (counts.totalUnapproved === 0) {
    activeReviewFilter = "all";
    bar.hidden = true;
    setHtml(bar, html``);
    return;
  }
  if (activeReviewFilter === "needs_review" && counts.needsReview === 0) activeReviewFilter = "all";
  if (activeReviewFilter === "needs_attention" && counts.needsAttention === 0) activeReviewFilter = "all";

  bar.hidden = false;
  setHtml(
    bar,
    html`
      <button type="button" class="review-filter-chip${activeReviewFilter === "all" ? " active" : ""}" data-review-filter="all">הכל (${songs.length})</button>
      ${
        counts.needsReview > 0
          ? html`<button type="button" class="review-filter-chip is-pending${activeReviewFilter === "needs_review" ? " active" : ""}" data-review-filter="needs_review">${icon("sparkles")}<span>ממתינים לבדיקה (${counts.needsReview})</span></button>`
          : ""
      }
      ${
        counts.needsAttention > 0
          ? html`<button type="button" class="review-filter-chip is-attention${activeReviewFilter === "needs_attention" ? " active" : ""}" data-review-filter="needs_attention">${icon("alert")}<span>דורשים טיפול (${counts.needsAttention})</span></button>`
          : ""
      }
    `,
  );
  bar.querySelectorAll<HTMLButtonElement>("[data-review-filter]").forEach((btn) => {
    btn.addEventListener("click", () => {
      activeReviewFilter = (btn.dataset.reviewFilter as ReviewFilter) || "all";
      renderLibraryReviewFilters(app.songs);
      applySearch();
    });
  });
}

/** Show the cards of the songs that match the search box and active AI review filter; nothing is rebuilt */
function applySearch(): void {
  const matching = new Set(searchSongs(app.songs, $("library-search").value.trim()));
  let shown = 0;
  for (const { song, el } of cards) {
    const show = matching.has(song) && matchesReviewFilter(song, activeReviewFilter);
    el.style.display = show ? "" : "none";
    if (show) shown++;
  }
  if (noMatch) noMatch.hidden = shown > 0 || cards.length === 0;
}

export function renderSongCards(songs: Song[]): void {
  const container = $("songs-container");
  container.innerHTML = "";
  cards = [];
  noMatch = null;
  renderLibraryReviewFilters(songs);

  if (songs.length === 0) {
    setHtml(
      container,
      html`
      <div class="empty-state">
        <div class="empty-icon">${icon("music")}</div>
        <h3>לא נמצאו שירים</h3>
        <p>לחץ על <strong>הוספת שירים</strong> כדי להוסיף שיר לספרייה.</p>
      </div>
    `,
    );
    return;
  }

  songs.forEach((song) => {
    const card = document.createElement("div");
    const timing = analyzeSongTiming(song);
    const reviewBadge = aiReviewBadgeMeta(song);
    const reviewCardCls = reviewBadge ? (reviewBadge.status === "needs_attention" ? " card-ai-attention" : " card-ai-pending") : "";
    card.className = (timing.hasBlockingError ? "card card-has-error" : "card") + reviewCardCls;
    const verseCount = song.verses ? song.verses.length : 0;
    const hidaCount = song.hidot ? song.hidot.length : 0;
    const durationStr = formatTime(song.duration || 0).split(".")[0];
    const videoSong = isVideoSong(song);
    const pitchBadge = pitchBadgeMeta(song);

    setHtml(
      card,
      html`
      <div class="card-header">
        <button class="card-cover btn-preview" title="נגן ותצוגה מקדימה">
          <span class="icon-rest">${icon(videoSong ? "video" : "music")}</span>
          <span class="icon-hover">${icon("play")}</span>
        </button>
        <div class="card-heading">
          <div class="card-title" title="${song.title}">${song.title}</div>
          <div class="card-artist">${song.artist || "אמן לא צוין"}</div>
        </div>
        ${reviewBadge ? html`<span class="review-badge ${reviewBadge.cssClass}" title="${reviewBadge.tooltip}">${icon(reviewBadge.iconName)}<span>${reviewBadge.label}</span></span>` : ""}
        ${videoSong ? html`<span class="card-badge" title="סרטון קריוקי שיובא כמו שהוא">${icon("video")} סרטון קריוקי</span>` : ""}
      </div>

      ${timing.cardErrorText ? html`<div class="card-error-banner" role="alert">${icon("alert")}<span>${timing.cardErrorText}</span></div>` : ""}

      <div class="card-meta">
        ${
          videoSong
            ? html`<span class="chip">${icon("video")} מוצג כמו שהוא</span><span class="chip">${icon("clock")} <span dir="ltr">${durationStr}</span></span>`
            : html`<span class="chip">${icon("text")} ${verseCount} בתים</span><span class="chip">${icon("clock")} <span dir="ltr">${durationStr}</span></span>${song.has_audio ? "" : html`<span class="chip chip-muted">${icon("mute")} ללא שמע</span>`}`
        }
        ${pitchBadge ? html`<span class="chip chip-pitch${pitchBadge.isVariable ? " is-variable" : ""}" title="${pitchBadge.title}">${icon("music")}<span>${pitchBadge.text}</span>${pitchBadge.delta ? html`<span dir="ltr">${pitchBadge.delta}</span>` : ""}</span>` : ""}
        ${hidaCount > 0 ? html`<span class="chip chip-hida" title="חידות לקהל">${icon("help")} ${hidaCount === 1 ? "חידה 1" : `${hidaCount} חידות`}</span>` : ""}
        ${bpmBadgeHtml(song)}
      </div>

      <div class="card-actions">
        ${
          videoSong
            ? html`<button class="btn btn-secondary btn-sm btn-edit" title="ערוך פרטים וחידות באולפן">
              ${icon("edit")} ערוך
            </button>
            <button class="btn btn-ghost btn-sm btn-convert" title="הפוך לגרסה של האפליקציה: מילים, תזמון ורקע משלנו">
              ${icon("sync")} המר
            </button>`
            : html`<button class="btn btn-secondary btn-sm btn-edit" title="ערוך באולפן">
              ${icon("edit")} ערוך
            </button>`
        }
        <button class="btn btn-ghost btn-sm btn-pptx" title="הורד מצגת PowerPoint">
          ${icon("slides")} מצגת
        </button>
        <button class="btn btn-ghost btn-sm btn-video" title="צור סרטון קריוקי MP4">
          ${icon("video")} וידאו
        </button>
        <span class="spacer"></span>
        <button class="icon-btn icon-btn-sm icon-btn-ghost icon-btn-danger btn-delete" title="מחק מהספרייה">
          ${icon("trash")}
        </button>
      </div>
    `,
    );

    // Handlers
    setupBpmBadge(card, song);
    $one(".btn-preview", card).addEventListener("click", () => openPreviewModal(song));
    $one(".btn-pptx", card).addEventListener("click", () => exportSongPptx(song.id));
    $one(".btn-video", card).addEventListener("click", () => exportSongVideo(song.id));
    $one(".btn-edit", card).addEventListener("click", async () => {
      await flushPendingPitch();
      await flushSongSave();
      loadSongIntoStudio(song);
    });
    if (videoSong) {
      $one(".btn-convert", card).addEventListener("click", () => convertVideoSong(song));
    }
    $one(".btn-delete", card).addEventListener("click", () => deleteSong(song.id, song.title));

    container.appendChild(card);
    cards.push({ song, el: card });
  });

  noMatch = document.createElement("div");
  noMatch.className = "empty-state";
  noMatch.hidden = true;
  setHtml(noMatch, html`<h3>לא נמצאו שירים</h3><p>אין שירים שתואמים את החיפוש והסינון הנוכחי.</p>`);
  container.appendChild(noMatch);
  applySearch();
}

async function deleteSong(songId: string, songTitle: string): Promise<void> {
  if (!confirm(`האם אתה בטוח שברצונך למחוק את השיר "${songTitle}"?`)) return;
  try {
    const res = await fetch(`/api/songs/${encodeURIComponent(songId)}`, { method: "DELETE" });
    if (!res.ok) throw new Error(`HTTP ${res.status}`);
    if (studio.song?.id === songId) {
      resetStudio();
    }
    showToast("השיר נמחק בהצלחה", "success");
    await loadSongs();
  } catch (err) {
    showToast("שגיאה במחיקת השיר", "error");
  }
}
