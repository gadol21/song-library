import { errorDetail, sendJson } from "./api.ts";
import { icon } from "./dom.ts";
import { formatBpm } from "./format.ts";
import { SafeHtml, html } from "./html.ts";
import { renderSongCards } from "./library.ts";
import { renderSetlistAvailableSongs, renderSetlistQueue } from "./setlist.ts";
import { app } from "./state.ts";
import { showToast } from "./toast.ts";
import type { Song } from "./types.ts";

// Tempo (BPM). The server keeps it in the song: it is detected in the background after a song is saved, for songs of
// earlier versions at startup, and the user can correct it by clicking the badge. `bpm` is a number, null (no tempo) or
// missing (not detected yet).

function songBpmPending(song: Song): boolean {
  return song.bpm === undefined && !!(song.has_audio || song.has_video);
}

export function bpmBadgeHtml(song: Song): SafeHtml {
  const text = typeof song.bpm === "number" ? `${formatBpm(song.bpm)} BPM` : songBpmPending(song) ? "מחשב…" : "BPM —";
  return html`<button type="button" class="bpm-badge${songBpmPending(song) ? " pending" : ""}" title="קצב השיר (BPM). לחץ כדי לתקן">${icon("activity")}<span dir="auto">${text}</span></button>`;
}

export function setupBpmBadge(root: ParentNode, song: Song): void {
  root.querySelector(".bpm-badge")!.addEventListener("click", () => editSongBpm(song));
}

function renderBpmEverywhere(): void {
  renderSongCards(app.songs);
  renderSetlistAvailableSongs();
  renderSetlistQueue();
}

async function editSongBpm(song: Song): Promise<void> {
  const current = typeof song.bpm === "number" ? formatBpm(song.bpm) : "";
  const answer = prompt(`קצב (BPM) של "${song.title}":\n(השאר ריק כדי למחוק את הקצב)`, current);
  if (answer === null) return;
  const text = answer.trim().replace(",", ".");
  const bpm = text === "" ? null : Number(text);
  if (bpm !== null && !(bpm >= 30 && bpm <= 300)) {
    showToast("הקצב צריך להיות מספר בין 30 ל-300", "error");
    return;
  }
  try {
    const res = await sendJson(`/api/songs/${encodeURIComponent(song.id)}/bpm`, "PUT", { bpm });
    if (!res.ok) throw new Error(await errorDetail(res, "השמירה נכשלה"));
    song.bpm = (await res.json()).bpm;
    renderBpmEverywhere();
  } catch (err) {
    showToast(`שגיאה בשמירת הקצב: ${(err as Error).message}`, "error");
  }
}

// While songs are waiting for their tempo, look for it every few seconds (without redrawing anything else).
let bpmPollTimer: ReturnType<typeof setTimeout> | undefined;
export function scheduleBpmPoll(): void {
  clearTimeout(bpmPollTimer);
  if (!app.songs.some(songBpmPending)) return;
  bpmPollTimer = setTimeout(pollPendingBpm, 5000);
}

async function pollPendingBpm(): Promise<void> {
  try {
    if (!document.hidden) {
      const fresh: Song[] = await (await fetch("/api/songs")).json();
      let changed = false;
      for (const s of fresh) {
        const song = app.songs.find((o) => o.id === s.id);
        if (song && song.bpm === undefined && s.bpm !== undefined) {
          song.bpm = s.bpm;
          changed = true;
        }
      }
      if (changed) renderBpmEverywhere();
    }
  } catch (err) {
    console.error(err);
  }
  scheduleBpmPoll();
}
