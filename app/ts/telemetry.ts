import { $ } from "./dom.ts";
import { studio } from "./state.ts";
import { StudioSessionTracker } from "./studio-telemetry.ts";
import { verseHasWords } from "./words.ts";

export type TimingFeedbackKind =
  "source_switched" | "fa_review_override" | "lyrics_audit_decision" | "transcript_review_applied" | "suggested_repeats_applied" | "manual_timing_edit";

export type FrontendEventType =
  "studio_session" | "singer_recording" | "stage_session" | "frontend_error" | "app_update" | "agent_review_approved" | "agent_review_retried";

export interface FrontendTelemetryPayload {
  event_type: FrontendEventType;
  attempt_id?: string;
  action?: string;
  status?: string;
  song_id?: string;
  title?: string;
  artist?: string;
  audio_mode?: string;
  theme?: string;
  has_word_timing?: boolean;
  singer_recorded?: boolean;
  duration_sec?: number;
  song_count?: number;
  changed_count?: number;
  manual_word_edits?: number;
  manual_verse_edits?: number;
  cleared_verses?: number;
  median_edit_delta_ms?: number;
  autosave_errors?: number;
  error_stage?: string;
  error_message?: string;
  detail?: Record<string, unknown>;
}

const studioSession = new StudioSessionTracker();

function postTelemetry(body: Record<string, unknown>, useBeacon = false): void {
  try {
    const serialized = JSON.stringify(body);
    if (useBeacon && typeof navigator !== "undefined" && typeof navigator.sendBeacon === "function") {
      const ok = navigator.sendBeacon("/api/telemetry/event", new Blob([serialized], { type: "application/json" }));
      if (ok) return;
    }
    void fetch("/api/telemetry/event", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: serialized,
      keepalive: useBeacon,
    }).catch(() => {});
  } catch {
    // Telemetry must never interfere with studio actions
  }
}

/** Fire-and-forget post-timing studio signal (FA↔Scribe switch, review swaps, audit decisions). Never throws. */
export function sendTimingFeedback(feedbackKind: TimingFeedbackKind, detail?: Record<string, unknown>): void {
  try {
    const title = $("song-title").value.trim() || studio.song?.title || undefined;
    const artist = $("song-artist").value.trim() || studio.song?.artist || undefined;
    const karaokeUrl = studio.youtubeUrl || studio.song?.youtube_url || undefined;
    const singerUrl = studio.singerUrl || studio.song?.singer_youtube_url || undefined;
    postTelemetry({
      attempt_id: studio.lastTimingAttemptId ?? undefined,
      feedback_kind: feedbackKind,
      song_id: studio.song?.id || undefined,
      title,
      artist,
      karaoke_youtube_url: karaokeUrl,
      singer_youtube_url: singerUrl,
      detail,
    });
  } catch {
    // Telemetry must never interfere with studio actions
  }
}

/** Fire-and-forget structured lifecycle/diagnostic event. Never throws. */
export function sendTelemetryEvent(payload: FrontendTelemetryPayload, useBeacon = false): void {
  postTelemetry(payload as unknown as Record<string, unknown>, useBeacon);
}

/** Mark the active studio editing session as modified (in-memory only; zero network traffic until exit). */
export function noteStudioDirty(): void {
  studioSession.markDirty();
}

export function noteManualWordEdit(deltaMs?: number): void {
  studioSession.recordWordEdit(deltaMs);
}

export function noteManualVerseEdit(deltaMs?: number): void {
  studioSession.recordVerseEdit(deltaMs);
}

export function noteVerseCleared(count = 1): void {
  studioSession.recordVerseClear(count);
}

export function noteAutosaveError(): void {
  studioSession.recordAutosaveError();
}

/** Emit one rolled-up `studio_session` summary if anything changed in the current studio song. */
export function flushStudioSessionTelemetry(useBeacon = false): void {
  try {
    if (!studioSession.isDirty()) return;
    const title = $("song-title").value.trim() || studio.song?.title || undefined;
    const artist = $("song-artist").value.trim() || studio.song?.artist || undefined;
    const summary = studioSession.consumeSummary({
      song_id: studio.song?.id || undefined,
      attempt_id: studio.lastTimingAttemptId ?? undefined,
      title,
      artist,
      audio_mode: studio.audioMode,
      theme: studio.theme,
      has_word_timing: studio.verses.some(verseHasWords),
      singer_recorded: studio.singerRecorded,
    });
    if (summary) sendTelemetryEvent(summary, useBeacon);
  } catch {
    // Telemetry must never interfere with studio actions
  }
}

/** Flush any pending summary for the song being left, then reset counters for the next song. */
export function resetStudioSessionTelemetry(): void {
  flushStudioSessionTelemetry(false);
  studioSession.reset();
}

/** Capture uncaught frontend errors & unhandled promise rejections (deduped and capped per page load). */
export function setupGlobalErrorTelemetry(): void {
  const seen = new Set<string>();
  const MAX_ERRORS = 10;

  const report = (action: "window_error" | "unhandled_rejection", stage: string, message: string): void => {
    if (seen.size >= MAX_ERRORS) return;
    const cleanMsg = message.trim().slice(0, 1000) || "unknown frontend error";
    const key = `${action}:${stage}:${cleanMsg.slice(0, 160)}`;
    if (seen.has(key)) return;
    seen.add(key);
    sendTelemetryEvent({
      event_type: "frontend_error",
      action,
      status: "error",
      error_stage: stage || action,
      error_message: cleanMsg,
    });
  };

  window.addEventListener("error", (ev) => {
    const loc = ev.filename ? `${ev.filename.split("/").pop() || ev.filename}:${ev.lineno || 0}` : "window";
    const msg = ev.error instanceof Error ? ev.error.stack || ev.error.message : ev.message || "ErrorEvent";
    report("window_error", loc, msg);
  });

  window.addEventListener("unhandledrejection", (ev) => {
    const r = ev.reason;
    const msg = r instanceof Error ? r.stack || r.message : typeof r === "string" ? r : String(r ?? "unhandled rejection");
    report("unhandled_rejection", "promise", msg);
  });
}
