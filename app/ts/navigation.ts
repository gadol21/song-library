import { $ } from "./dom.ts";
import { loadSongs } from "./library.ts";
import { renderSetlistAvailableSongs } from "./setlist.ts";
import { app } from "./state.ts";
import type { TabId } from "./state.ts";
import { flushSongSave, resetStudio } from "./studio-song.ts";

export function setupNavigation(): void {
  document.querySelectorAll<HTMLElement>(".nav-btn").forEach((btn) => {
    btn.addEventListener("click", () => {
      switchTab(btn.dataset.tab as TabId);
    });
  });

  $("btn-add-new-song").addEventListener("click", async () => {
    await flushSongSave();
    resetStudio();
    switchTab("studio");
  });
}

export function switchTab(tabId: TabId): void {
  app.activeTab = tabId;
  document.querySelectorAll<HTMLElement>(".nav-btn").forEach((b) => {
    b.classList.toggle("active", b.dataset.tab === tabId);
  });
  document.querySelectorAll(".tab-pane").forEach((pane) => {
    pane.classList.toggle("active", pane.id === `tab-${tabId}`);
  });

  if (tabId === "library") {
    void flushSongSave().then(() => loadSongs());
  } else if (tabId === "setlist") {
    void flushSongSave().then(() => renderSetlistAvailableSongs());
  }
}
