import { errorDetail } from "./api.ts";
import { bpmBadgeHtml, scheduleBpmPoll, setupBpmBadge } from "./bpm.ts";
import { $, $one, icon } from "./dom.ts";
import { exportSongPptx, exportSongVideo } from "./exports.ts";
import { formatTime } from "./format.ts";
import { html, setHtml } from "./html.ts";
import { searchSongs } from "./performances.ts";
import { openPreviewModal } from "./preview-modal.ts";
import { renderSetlistAvailableSongs } from "./setlist.ts";
import { isVideoSong } from "./songs.ts";
import { app } from "./state.ts";
import { loadSongIntoStudio } from "./studio-song.ts";
import { showToast } from "./toast.ts";
import type { Song } from "./types.ts";
import { convertVideoSong, editVideoSongDetails } from "./video-import.ts";

/** The whole library is loaded once and searched here, so typing never waits for the server */
export async function loadSongs(): Promise<void> {
  try {
    const res = await fetch("/api/songs");
    if (!res.ok) throw new Error(await errorDetail(res, "שגיאה בטעינת ספריית השירים"));
    const songs = await res.json();
    if (!Array.isArray(songs)) throw new Error("תגובה לא תקינה מהשרת");
    app.songs = songs;
    renderSongCards(app.songs);
    renderSetlistAvailableSongs();
    scheduleBpmPoll();
  } catch (err) {
    showToast("שגיאה בטעינת ספריית השירים", "error");
    console.error(err);
  }
}

export function setupLibrary(): void {
  $("library-search").addEventListener("input", applySearch);
}

/** The cards on the page, in the order of the songs (they are built once and only hidden or shown by the search) */
let cards: { song: Song; el: HTMLElement }[] = [];
let noMatch: HTMLElement | null = null;

/** Show the cards of the songs that match the search box (title or artist); nothing is rebuilt */
function applySearch(): void {
  const matching = new Set(searchSongs(app.songs, $("library-search").value.trim()));
  let shown = 0;
  for (const { song, el } of cards) {
    const show = matching.has(song);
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

  if (songs.length === 0) {
    setHtml(
      container,
      html`
      <div class="empty-state">
        <div class="empty-icon">${icon("music")}</div>
        <h3>לא נמצאו שירים</h3>
        <p>לחץ על <strong>שיר חדש</strong> כדי להוסיף שיר לספרייה.</p>
      </div>
    `,
    );
    return;
  }

  songs.forEach((song) => {
    const card = document.createElement("div");
    card.className = "card";
    const verseCount = song.verses ? song.verses.length : 0;
    const durationStr = formatTime(song.duration || 0).split(".")[0];
    const videoSong = isVideoSong(song);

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
        ${videoSong ? html`<span class="card-badge" title="סרטון קריוקי שיובא כמו שהוא">${icon("video")} סרטון קריוקי</span>` : ""}
      </div>

      <div class="card-meta">
        ${
          videoSong
            ? html`<span class="chip">${icon("video")} מוצג כמו שהוא</span><span class="chip">${icon("clock")} <span dir="ltr">${durationStr}</span></span>`
            : html`<span class="chip">${icon("text")} ${verseCount} בתים</span><span class="chip">${icon("clock")} <span dir="ltr">${durationStr}</span></span>${song.has_audio ? "" : html`<span class="chip chip-muted">${icon("mute")} ללא שמע</span>`}`
        }
        ${bpmBadgeHtml(song)}
      </div>

      <div class="card-actions">
        ${
          videoSong
            ? html`<button class="btn btn-secondary btn-sm btn-convert" title="הפוך לגרסה של האפליקציה: מילים, תזמון ורקע משלנו">
              ${icon("sync")} המר
            </button>
            <button class="icon-btn icon-btn-sm btn-rename" title="ערוך שם שיר ואמן">
              ${icon("edit")}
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
    if (videoSong) {
      $one(".btn-convert", card).addEventListener("click", () => convertVideoSong(song));
      $one(".btn-rename", card).addEventListener("click", () => editVideoSongDetails(song));
    } else {
      $one(".btn-edit", card).addEventListener("click", () => loadSongIntoStudio(song));
    }
    $one(".btn-delete", card).addEventListener("click", () => deleteSong(song.id, song.title));

    container.appendChild(card);
    cards.push({ song, el: card });
  });

  noMatch = document.createElement("div");
  noMatch.className = "empty-state";
  noMatch.hidden = true;
  setHtml(noMatch, html`<h3>לא נמצאו שירים</h3><p>אין שיר שהשם או האמן שלו מכילים את החיפוש.</p>`);
  container.appendChild(noMatch);
  applySearch();
}

async function deleteSong(songId: string, songTitle: string): Promise<void> {
  if (!confirm(`האם אתה בטוח שברצונך למחוק את השיר "${songTitle}"?`)) return;
  try {
    const res = await fetch(`/api/songs/${encodeURIComponent(songId)}`, { method: "DELETE" });
    if (!res.ok) throw new Error(await errorDetail(res, "שגיאה במחיקת השיר"));
    showToast("השיר נמחק בהצלחה", "success");
    loadSongs();
  } catch (err) {
    showToast((err as Error).message || "שגיאה במחיקת השיר", "error");
  }
}
