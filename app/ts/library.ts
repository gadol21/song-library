import { bpmBadgeHtml, scheduleBpmPoll, setupBpmBadge } from "./bpm.ts";
import { $, $one, icon } from "./dom.ts";
import { exportSongPptx, exportSongVideo } from "./exports.ts";
import { formatTime } from "./format.ts";
import { html, setHtml } from "./html.ts";
import { openPreviewModal } from "./preview-modal.ts";
import { renderSetlistAvailableSongs } from "./setlist.ts";
import { isVideoSong } from "./songs.ts";
import { app } from "./state.ts";
import { loadSongIntoStudio } from "./studio-song.ts";
import { showToast } from "./toast.ts";
import type { Song } from "./types.ts";
import { convertVideoSong, editVideoSongDetails } from "./video-import.ts";

export async function loadSongs(): Promise<void> {
  try {
    const search = $("library-search").value;
    const res = await fetch(`/api/songs?search=${encodeURIComponent(search)}`);
    app.songs = await res.json();
    renderSongCards(app.songs);
    renderSetlistAvailableSongs();
    scheduleBpmPoll();
  } catch (err) {
    showToast("שגיאה בטעינת ספריית השירים", "error");
    console.error(err);
  }
}

export function setupLibrary(): void {
  $("library-search").addEventListener("input", () => loadSongs());
}

export function renderSongCards(songs: Song[]): void {
  const container = $("songs-container");
  container.innerHTML = "";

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
  });
}

async function deleteSong(songId: string, songTitle: string): Promise<void> {
  if (!confirm(`האם אתה בטוח שברצונך למחוק את השיר "${songTitle}"?`)) return;
  try {
    await fetch(`/api/songs/${songId}`, { method: "DELETE" });
    showToast("השיר נמחק בהצלחה", "success");
    loadSongs();
  } catch (err) {
    showToast("שגיאה במחיקת השיר", "error");
  }
}
