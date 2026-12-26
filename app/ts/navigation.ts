import { onBatchTabActivated, syncBatchHeaderPill } from "./batch-prepare-view.ts";
import { $ } from "./dom.ts";
import { loadSongs } from "./library.ts";
import { renderSetlistAvailableSongs, renderSetlistQueue } from "./setlist.ts";
import { app } from "./state.ts";
import type { TabId } from "./state.ts";
import { closeClipPopover, flushPendingPitch } from "./studio-pitch.ts";
import { refitStagePreview } from "./studio-preview.ts";
import { flushSongSave, resetStudio } from "./studio-song.ts";
import { renderVersesList } from "./studio-verses.ts";
import { drawWaveform } from "./studio-waveform.ts";
import { flushStudioSessionTelemetry } from "./telemetry.ts";

export function setupNavigation(): void {
  document.querySelectorAll<HTMLElement>(".nav-btn").forEach((btn) => {
    btn.addEventListener("click", () => {
      switchTab(btn.dataset.tab as TabId);
    });
  });

  $("btn-add-new-song").addEventListener("click", async () => {
    await flushPendingPitch();
    await flushSongSave();
    resetStudio();
    switchTab("studio");
  });
}

export function switchTab(tabId: TabId): void {
  const prevTab = app.activeTab;
  app.activeTab = tabId;
  document.querySelectorAll<HTMLElement>(".nav-btn").forEach((b) => {
    b.classList.toggle("active", b.dataset.tab === tabId);
  });
  document.querySelectorAll(".tab-pane").forEach((pane) => {
    pane.classList.toggle("active", pane.id === `tab-${tabId}`);
  });

  if (prevTab === "studio" && tabId !== "studio") {
    closeClipPopover();
    flushStudioSessionTelemetry(false);
  }
  if (tabId === "studio") {
    requestAnimationFrame(() => {
      refitStagePreview();
      renderVersesList();
      drawWaveform(true);
    });
  } else if (tabId === "library") {
    void flushPendingPitch()
      .then(() => flushSongSave())
      .then(() => loadSongs());
  } else if (tabId === "setlist") {
    void flushPendingPitch()
      .then(() => flushSongSave())
      .then(() => {
        renderSetlistAvailableSongs();
        renderSetlistQueue();
      });
  } else if (tabId === "batch") {
    void flushPendingPitch()
      .then(() => flushSongSave())
      .then(() => onBatchTabActivated());
  }
  syncBatchHeaderPill();
}
