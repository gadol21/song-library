import { errorDetail, sendJson } from "./api.ts";
import { VIDEO_FPS_MAX, VIDEO_FPS_MIN } from "./exports.ts";
import { app } from "./state.ts";
import { showToast } from "./toast.ts";
import type { UiSettings } from "./types.ts";

// Preferences (theme, video export options) are saved by the server in a file in the settings folder,
// not in localStorage: the desktop app gets a new port, and so a new empty localStorage, at every launch.

export async function loadUiSettings(): Promise<void> {
  try {
    const res = await fetch("/api/ui-settings");
    if (res.ok) app.uiSettings = await res.json();
  } catch (e) {
    /* the page works with defaults */
  }
  migrateLocalVideoOptions();
}

// Before the settings file, the video export choice lived in this browser's localStorage: move it over once
function migrateLocalVideoOptions(): void {
  const OLD_KEY = "videoExportOptions";
  try {
    const old = JSON.parse(localStorage.getItem(OLD_KEY) || "null");
    localStorage.removeItem(OLD_KEY);
    const valid = old && old.fps >= VIDEO_FPS_MIN && old.fps <= VIDEO_FPS_MAX;
    if (valid && !app.uiSettings.video_export) saveUiSettings({ video_export: { fps: old.fps } });
  } catch (e) {
    /* no localStorage or a corrupt value: nothing to move */
  }
}

// Apply changes now and save them; a failed save keeps them for this visit and says so
export async function saveUiSettings(changes: UiSettings): Promise<void> {
  app.uiSettings = { ...app.uiSettings, ...changes };
  try {
    const res = await sendJson("/api/ui-settings", "PUT", changes);
    if (!res.ok) throw new Error(await errorDetail(res, res.statusText));
  } catch (err) {
    showToast("לא ניתן לשמור את ההגדרה: " + (err as Error).message, "error");
  }
}
