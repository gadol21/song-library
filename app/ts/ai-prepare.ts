// Pure helpers for AI song preparation, review badges, filters, and cost display.
import type { AiReviewStatus, Song } from "./types.ts";

export const DEFAULT_MAX_AGENT_TURNS = 30;

export type ReviewFilter = "all" | "unapproved" | "needs_review" | "needs_attention";

export interface ReviewBadgeMeta {
  status: AiReviewStatus;
  label: string;
  shortLabel: string;
  iconName: "sparkles" | "alert";
  cssClass: string;
  tooltip: string;
}

export function aiReviewBadgeMeta(song: Pick<Song, "ai_review_status" | "ai_review_summary">): ReviewBadgeMeta | null {
  if (song.ai_review_status === "needs_review") {
    return {
      status: "needs_review",
      label: "ממתין לבדיקה",
      shortLabel: "לבדיקה",
      iconName: "sparkles",
      cssClass: "review-badge-pending",
      tooltip: song.ai_review_summary || 'הוכן ע"י AI וממתין לבדיקה ואישור באולפן',
    };
  }
  if (song.ai_review_status === "needs_attention") {
    return {
      status: "needs_attention",
      label: "דורש טיפול",
      shortLabel: "דורש טיפול",
      iconName: "alert",
      cssClass: "review-badge-attention",
      tooltip: song.ai_review_summary || "הסוכן זיהה בעיה שדורשת בדיקה או תיקון ידני",
    };
  }
  return null;
}

export function isSongUnapproved(song: Pick<Song, "ai_review_status">): boolean {
  return song.ai_review_status === "needs_review" || song.ai_review_status === "needs_attention";
}

export function matchesReviewFilter(song: Pick<Song, "ai_review_status">, filter: ReviewFilter): boolean {
  if (filter === "all") return true;
  if (filter === "unapproved") return isSongUnapproved(song);
  return song.ai_review_status === filter;
}

export function countReviewStatuses(songs: readonly Pick<Song, "ai_review_status">[]): {
  needsReview: number;
  needsAttention: number;
  totalUnapproved: number;
} {
  let needsReview = 0;
  let needsAttention = 0;
  for (const s of songs) {
    if (s.ai_review_status === "needs_review") needsReview++;
    else if (s.ai_review_status === "needs_attention") needsAttention++;
  }
  return { needsReview, needsAttention, totalUnapproved: needsReview + needsAttention };
}

function norm(s: string | undefined): string {
  return (s ?? "").trim().toLowerCase().replace(/\s+/g, " ");
}

/** Finds an existing library song matching both title and artist (case-insensitive). */
export function findDuplicateSong(songs: readonly Song[], title: string, artist: string): Song | null {
  const t = norm(title);
  const a = norm(artist);
  if (!t || !a) return null;
  return songs.find((s) => norm(s.title) === t && norm(s.artist) === a) ?? null;
}

/** Finds existing library songs with the same title under a different artist (or when artist is not yet entered). */
export function findSameTitleOtherArtistSongs(songs: readonly Song[], title: string, artist: string): Song[] {
  const t = norm(title);
  if (!t) return [];
  const a = norm(artist);
  return songs.filter((s) => norm(s.title) === t && (!a || norm(s.artist) !== a));
}

export function canStartAiPrepare(title: string, artist: string): boolean {
  return title.trim().length > 0 && artist.trim().length > 0;
}

export function formatPrepCost(usd: number | undefined | null): string {
  if (typeof usd !== "number" || !Number.isFinite(usd) || usd <= 0) return "";
  if (usd < 0.01) return "<$0.01";
  return `$${usd.toFixed(2)}`;
}

export function formatRunningBackgroundPill(jobs: readonly { title: string; stage: string }[]): string {
  if (jobs.length === 0) return "";
  if (jobs.length === 1) {
    const first = jobs[0]!;
    return `מכין: ${first.title} · ${first.stage}`;
  }
  return `מכין ${jobs.length} שירים ברקע...`;
}

export function agentStepStatusClass(status: string): "is-ok" | "is-error" | "is-warn" | "is-info" {
  if (status === "ok") return "is-ok";
  if (status === "error") return "is-error";
  if (status === "rejected") return "is-warn";
  return "is-info";
}
