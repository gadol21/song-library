// Non-disruptive live UI sync over Server-Sent Events (/api/events).
// Keeps the Library, Performances list, and active AI preparation indicators in sync when the local MCP
// server (or another external client) adds hidot, prepares songs/batches, or creates performances —
// without ever yanking focus away from the Studio or disrupting an open editor.

import { reconnectActivePrepJobs } from "./ai-prepare-dialog.ts";
import { reconnectActiveBatch } from "./batch-prepare-view.ts";
import { loadSongs } from "./library.ts";
import { refreshPerformancesList } from "./setlist.ts";
import { refreshColabStatus } from "./settings-dialog.ts";
import { showToast } from "./toast.ts";

type LiveEventPayload =
  | { type: "songs_changed"; song_id?: string; reason?: string }
  | { type: "performances_changed"; performance_id?: string; reason?: string }
  | { type: "batch_started"; batch_id: string; count: number }
  | { type: "job_started"; job_id: string; title: string; artist: string }
  | { type: "colab_status_changed" };

const REFRESH_DEBOUNCE_MS = 250;

let songsRefreshTimer: ReturnType<typeof setTimeout> | undefined;
let perfsRefreshTimer: ReturnType<typeof setTimeout> | undefined;
let eventSource: EventSource | null = null;

function scheduleSongsRefresh(): void {
  if (songsRefreshTimer !== undefined) clearTimeout(songsRefreshTimer);
  songsRefreshTimer = setTimeout(() => {
    songsRefreshTimer = undefined;
    void loadSongs();
  }, REFRESH_DEBOUNCE_MS);
}

function schedulePerformancesRefresh(): void {
  if (perfsRefreshTimer !== undefined) clearTimeout(perfsRefreshTimer);
  perfsRefreshTimer = setTimeout(() => {
    perfsRefreshTimer = undefined;
    void refreshPerformancesList();
  }, REFRESH_DEBOUNCE_MS);
}

function handleLiveEvent(ev: LiveEventPayload): void {
  switch (ev.type) {
    case "songs_changed":
      scheduleSongsRefresh();
      break;
    case "performances_changed":
      schedulePerformancesRefresh();
      break;
    case "batch_started":
      void reconnectActiveBatch();
      showToast(`הכנת ${ev.count} שירים עם AI התחילה ברקע`, "info");
      break;
    case "job_started": {
      void reconnectActivePrepJobs();
      const label = ev.title ? `"${ev.title}"` : "שיר חדש";
      showToast(`הכנת ${label} עם AI התחילה ברקע`, "info");
      break;
    }
    case "colab_status_changed":
      void refreshColabStatus();
      break;
  }
}

export function setupLiveSync(): void {
  if (typeof EventSource === "undefined" || eventSource) return;
  try {
    const src = new EventSource("/api/events");
    src.onmessage = (msg) => {
      try {
        const parsed = JSON.parse(msg.data) as LiveEventPayload;
        if (parsed && typeof parsed.type === "string") {
          handleLiveEvent(parsed);
        }
      } catch {
        // Ignore malformed/keepalive payloads
      }
    };
    eventSource = src;
  } catch {
    // Non-fatal: app works fine without live sync
  }
}
