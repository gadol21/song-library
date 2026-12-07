import { $ } from "./dom.ts";
import { studio } from "./state.ts";

export type TimingFeedbackKind =
  "source_switched" | "fa_review_override" | "lyrics_audit_decision" | "transcript_review_applied" | "suggested_repeats_applied" | "manual_timing_edit";

/** Fire-and-forget post-timing studio signal (FA↔Scribe switch, review swaps, audit decisions). Never throws. */
export function sendTimingFeedback(feedbackKind: TimingFeedbackKind, detail?: Record<string, unknown>): void {
  try {
    const title = $("song-title").value.trim() || studio.song?.title || undefined;
    const artist = $("song-artist").value.trim() || studio.song?.artist || undefined;
    const karaokeUrl = studio.youtubeUrl || studio.song?.youtube_url || undefined;
    const singerUrl = studio.singerUrl || studio.song?.singer_youtube_url || undefined;
    void fetch("/api/telemetry/event", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({
        attempt_id: studio.lastTimingAttemptId ?? undefined,
        feedback_kind: feedbackKind,
        title,
        artist,
        karaoke_youtube_url: karaokeUrl,
        singer_youtube_url: singerUrl,
        detail,
      }),
    }).catch(() => {});
  } catch {
    // Telemetry must never interfere with studio actions
  }
}
