import type { SongTheme } from "./types.ts";

// Pure rules for automatic AI background generation after finding lyrics.

export interface AutoBackgroundEligibility {
  title: string;
  lyrics: string;
  theme: SongTheme;
  hasBackground: boolean;
}

/**
 * Whether finding lyrics should kick off an automatic AI background generation in the background.
 * Runs when the song has a title and lyrics, has no background yet, and the user has not chosen
 * a non-AI procedural theme (aurora / spotlight).
 */
export function shouldAutoGenerateBackground(state: AutoBackgroundEligibility): boolean {
  if (!state.title.trim() || !state.lyrics.trim()) return false;
  if (state.hasBackground) return false;
  return state.theme === "blank" || state.theme === "ai";
}

/**
 * Whether a completed automatic background image should be applied to the studio song.
 * Avoids overriding a non-AI theme or an existing background chosen while the image was generating.
 */
export function shouldApplyAutoBackground(state: Pick<AutoBackgroundEligibility, "theme" | "hasBackground">): boolean {
  if (state.hasBackground) return false;
  return state.theme === "blank" || state.theme === "ai";
}
