// Sing-Along Studio: the page's entry point. Every tab and dialog sets itself up here, then the library and the
// performances are loaded.
import { setupAiPrepareDialog } from "./ai-prepare-dialog.ts";
import { setupArtistPickers } from "./artist-picker.ts";
import { setupBatchPrepareView } from "./batch-prepare-view.ts";
import { setupCsvImport } from "./csv-import.ts";
import { loadCustomSlides } from "./custom-slides.ts";
import { setupHidaModal } from "./hida-modal.ts";
import { loadSongs, setupLibrary } from "./library.ts";
import { setupLiveSync } from "./live-sync.ts";
import { setupNavigation } from "./navigation.ts";
import { setupPreviewModal } from "./preview-modal.ts";
import { loadPerformances, setupSetlist } from "./setlist.ts";
import { setupSettingsDialog } from "./settings-dialog.ts";
import { setupFullscreenStage } from "./stage.ts";
import { setupAiLyrics, setupAutoTiming } from "./studio-ai.ts";
import { setupSongTheme } from "./studio-theme.ts";
import { setupStudio } from "./studio.ts";
import { setupForcedAlignmentReview } from "./forced-alignment-review-dialog.ts";
import { setupGlobalErrorTelemetry } from "./telemetry.ts";
import { setupTranscriptReview } from "./transcript-review-dialog.ts";
import { setupThemeSelector } from "./theme-selector.ts";
import { loadUiSettings } from "./ui-settings.ts";
import { setupUpdateCheck } from "./update-check.ts";
import { setupVideoImport } from "./video-import.ts";
import { setupWindowChrome } from "./window-chrome.ts";

// Only one player at a time: the studio, library preview and live stage each have their own
// <audio> or <video>, and starting one must silence the rest (otherwise two songs play mixed together).
function setupSingleAudioPlayback(): void {
  // "play" doesn't bubble, so listen in the capture phase
  document.addEventListener(
    "play",
    (e) => {
      document.querySelectorAll<HTMLMediaElement>("audio, video").forEach((other) => {
        if (other !== e.target && !other.paused) other.pause();
      });
    },
    true,
  );
}

document.addEventListener("DOMContentLoaded", () => {
  setupGlobalErrorTelemetry();
  setupSingleAudioPlayback();
  loadUiSettings();
  setupThemeSelector();
  setupSettingsDialog();
  setupNavigation();
  setupLibrary();
  setupPreviewModal();
  setupVideoImport();
  setupCsvImport();
  setupAiPrepareDialog();
  setupBatchPrepareView();
  setupStudio();
  setupArtistPickers();
  setupAutoTiming();
  setupAiLyrics();
  setupTranscriptReview();
  setupForcedAlignmentReview();
  setupSongTheme();
  setupSetlist();
  setupHidaModal();
  setupFullscreenStage();
  setupUpdateCheck();
  setupWindowChrome();
  setupLiveSync();
  loadSongs();
  void loadCustomSlides().then(() => loadPerformances());
});
