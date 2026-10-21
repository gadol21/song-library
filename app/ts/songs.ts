import type { Song, SongTheme } from "./types.ts";

/** A karaoke video imported as it is: played, put in decks and exported as the video it is */
export function isVideoSong(song: Song | null | undefined): boolean {
  return !!song && song.source === "video" && !!song.has_video;
}

const THEMES: readonly string[] = ["aurora", "spotlight", "ai"];

/** The song's theme; anything unknown or missing is blank */
export function songTheme(theme: string | undefined): SongTheme {
  return THEMES.includes(theme as string) ? (theme as SongTheme) : "blank";
}
