// The shapes of what the server sends and the page keeps.

export interface Word {
  text: string;
  start_time: number;
  end_time: number;
}

export interface Line {
  text: string;
  start_time: number;
  end_time: number;
  words: Word[];
}

export interface Verse {
  id: number;
  text: string;
  /** null (or missing): not timed yet */
  start_time: number | null;
  end_time: number | null;
  /** The lines with their words' times; only while they still match `text` */
  lines?: Line[];
}

export type SongTheme = "blank" | "aurora" | "spotlight" | "ai";
export type LyricsDisplay = "verse" | "scroll";
export type AudioMode = "singer_only" | "two_versions";
export type ColorKey = "bg_color" | "text_color" | "title_color" | "glow_color" | "light_color";
export type HidaDifficulty = "easy" | "hard";
export type HidaAnswerImageMode = "reuse" | "custom" | "none";
export type HidaLevel = "none" | "easy" | "hard";
export type SongHidaMode = "inherit" | "none" | "specific";
export type CustomSlideKind = "image" | "text" | "video";
export type SlideMediaEnd = "loop" | "advance";

/** One audience question ("hida") owned by a song */
export interface Hida {
  id: string;
  difficulty: HidaDifficulty;
  question: string;
  answer: string;
  question_image?: string;
  answer_image?: string;
  answer_image_mode?: HidaAnswerImageMode;
}

export type SlideAutoZone = "unpinned" | "pinned" | "other";

/** One reusable non-song slide in the Custom Slides library */
export interface CustomSlide {
  id: string;
  title: string;
  kind: CustomSlideKind;
  text: string;
  media_end: SlideMediaEnd;
  auto_include: boolean;
  auto_pin_end?: boolean;
  auto_order: number;
  mp4_duration?: number | null;
  duration?: number | null;
  has_image?: boolean;
  image_filename?: string;
  has_audio?: boolean;
  audio_filename?: string;
  has_video?: boolean;
  video_filename?: string;
  updated_at?: number;
}

/** One entry in a performance queue: either a song (with optional hida override) or a custom slide */
export type PerformanceItem =
  | {
      type: "song";
      song_id: string;
      hida_mode?: SongHidaMode;
      hida_id?: string;
      link_next?: boolean;
    }
  | {
      type: "slide";
      slide_id: string;
      link_next?: boolean;
    };

/** The song's own colors (#rrggbb); null = the default */
export type SongColors = Record<ColorKey, string | null>;

export interface Song {
  id: string;
  title: string;
  artist?: string;
  duration?: number;
  verses: Verse[];
  hidot?: Hida[];
  /** a number, null (none found) or missing (not detected yet) */
  bpm?: number | null;
  /** "video": a karaoke video imported as it is */
  source?: string;
  theme?: string;
  theme_prompt?: string;
  bg_color?: string;
  text_color?: string;
  title_color?: string;
  text_bg_color?: string;
  glow_color?: string;
  light_color?: string;
  highlight_color?: string;
  stage_brightness?: number;
  background_text_color?: string;
  /** "verse" (default, verse-by-verse) or "scroll" (step-up scrolling window) */
  lyrics_display?: LyricsDisplay;
  youtube_url?: string;
  singer_youtube_url?: string;
  audio_mode?: AudioMode;
  karaoke_from_singer?: boolean;
  /** the singer version was recorded while the karaoke version played, so both share one timeline */
  singer_recorded?: boolean;
  updated_at?: number;
  has_audio?: boolean;
  has_background?: boolean;
  has_singer?: boolean;
  /** the karaoke audio as it was before it was cut to the part the singer sang */
  has_full_audio?: boolean;
  /** seconds the saved karaoke audio lost at its start compared with the full-length one */
  audio_trim_start?: number;
  has_transcript?: boolean;
  has_video?: boolean;
  audio_filename?: string;
  /** karaoke pitch shift in semitones (-6..=6); absent or 0 = original key (used for uniform single-pitch songs) */
  pitch_semitones?: number;
  /** multi-part karaoke pitch sections (contiguous piecewise-constant pitch map); absent when uniform or unshifted */
  pitch_segments?: PitchSegment[];
  /** Temporary AI preparation review badge ("needs_review" | "needs_attention"); cleared on approval */
  ai_review_status?: AiReviewStatus;
  /** Short Hebrew summary from the AI preparation agent; cleared on approval */
  ai_review_summary?: string;
}

/** One contiguous section of a song's karaoke pitch map starting at `start_time` seconds */
export interface PitchSegment {
  start_time: number;
  semitones: number;
}

/** Payload sent as `song_json` to POST /api/songs (includes optional id for new songs and transient save flags) */
export type SongSavePayload = Omit<Song, "id"> & {
  id?: string;
  /** Transient flag when converting an imported karaoke video into a regular song; stripped on save */
  convert_from_video?: boolean;
};

export type AiReviewStatus = "needs_review" | "needs_attention";

export interface AgentStepEntry {
  round: number;
  turn: number;
  tool: string;
  summary_he: string;
  status: "ok" | "rejected" | "error" | "info";
}

export interface AgentTriedVideo {
  target: "singer" | "karaoke";
  video_id: string;
  title: string;
  url: string;
  reason_he: string;
}

export interface AgentCostSummary {
  lyrics_usd: number;
  elevenlabs_usd: number;
  gemini_agent_usd: number;
  background_usd: number;
  total_usd: number;
}

export interface AgentSessionPayload {
  song_id: string;
  last_run_id: string | null;
  round_number: number;
  has_history: boolean;
  review_status: AiReviewStatus;
  summary_he: string;
  issues_he: string[];
  suggested_user_actions_he: string[];
  notes_for_reviewer_he: string[];
  initial_lyrics: string | null;
  latest_lyrics: string | null;
  action_log: AgentStepEntry[];
  tried_videos: AgentTriedVideo[];
  pinning?: {
    karaoke_pinned: boolean;
    singer_pinned: boolean;
    preferred_audio_mode: AudioMode;
  };
  cost: AgentCostSummary | null;
}

export interface AiPrepJobDetail {
  title?: string;
  artist?: string;
  song_id?: string | null;
  mode?: string;
  audio_mode?: AudioMode;
  round?: number;
  turn?: number;
  max_turns?: number;
  cost_usd?: number;
  action_log?: AgentStepEntry[];
}

export interface AiPrepResult {
  song_id: string;
  song: Song;
  review_status: AiReviewStatus;
  summary_he: string;
  issues_he?: string[];
  suggested_user_actions_he?: string[];
  notes_for_reviewer_he?: string[];
  cost_usd?: number;
}

export interface Performance {
  id: string | null;
  title: string;
  date: string;
  song_ids: string[];
  hida_level?: HidaLevel;
  items?: PerformanceItem[];
  // Older performances carry the show's colors (see performanceColors)
  bg_color?: string;
  text_color?: string;
  title_color?: string;
}

export interface UiSettings {
  theme?: string;
  video_export?: {
    fps: number;
    hida_question_sec?: number;
    hida_answer_sec?: number;
    custom_slide_sec?: number;
  };
}

/** The progress of a background job on the server (/api/jobs/<id>) */
export interface JobStatus {
  state: "running" | "done" | "failed";
  stage?: string;
  progress: number | null;
  elapsed_seconds: number;
  error?: string;
  cancelling?: boolean;
  detail?: CsvJobDetail & AiPrepJobDetail;
}

export interface CsvJobDetail {
  total?: number;
  index?: number;
  current?: string;
  imported?: number;
  skipped?: number;
  failed?: number;
  recent_failures?: { title: string; artist?: string; reason: string }[];
}

export interface CsvRowReport {
  title: string;
  artist?: string;
  line?: number;
  reason?: string;
}

export interface CsvResult {
  imported: CsvRowReport[];
  skipped: CsvRowReport[];
  failed: CsvRowReport[];
  not_processed: number;
  cancelled: boolean;
  stopped: string;
}

/** What an AI call costs, as the server computed it (dollars) */
export interface AiCost {
  model: string;
  input_tokens: number;
  output_tokens: number;
  thinking_tokens?: number;
  input_tokens_by_modality?: Record<string, number>;
  input_price_per_million: number;
  output_price_per_million: number;
  thinking_price_per_million?: number;
  input_cost_usd: number;
  thinking_cost_usd?: number;
  output_cost_usd: number;
  total_cost_usd: number;
  price_valid_through?: string;
  search_query_count?: number;
  search_price_per_1000?: number;
  search_free_per_month?: number;
  search_cost_usd?: number;
}

export interface TranscriptionUsage {
  audio_seconds: number;
  price_per_hour?: number;
  cost_usd: number;
  reused_scribe?: boolean;
  forced_alignment_price_per_hour?: number;
  forced_alignment_cost_usd?: number;
}

export interface FoundVideo {
  url: string;
  title: string;
  channel?: string;
  duration?: number;
  views?: number;
}

/** Layer 1 Scribe-free diagnostics computed from Forced Alignment's own word timings and acoustic losses */
export interface ForcedAlignmentHealth {
  mismatch_detected: boolean;
  overall_loss: number;
  properly_timed: number;
  total_words: number;
  properly_timed_share: number;
  /** 0-based indices of written verses that diverged from the recording */
  flagged_verses: number[];
  verse_median_losses: number[];
}

export interface LyricsAuditChange {
  title_he: string;
  kind: "replace" | "delete" | "insert";
  /** 1-based inclusive start/end verses for replace/delete */
  from_verse: number | null;
  to_verse: number | null;
  /** 1-based verse to insert after (0 = before verse 1) for insert */
  after_verse: number | null;
  /** Approximate seconds in the singer recording for snippet playback */
  approx_start: number | null;
  approx_end: number | null;
  proposed_verses: string[];
  notes_he: string;
}

/** Layer 2 Gemini audio-vs-lyrics audit result */
export interface LyricsAudit {
  overall_match: "exact" | "minor_differences" | "major_mismatch" | "wrong_song";
  summary_he: string;
  /** 1-based verse numbers that match the recording accurately */
  matching_verses: number[];
  changes: LyricsAuditChange[];
}

export interface ArtistSuggestion {
  artist: string;
  matched_title?: string;
  source?: string;
}

/** A word of a verse being edited: its place (line, word in the line) and the word itself */
export interface WordRef {
  li: number;
  wi: number;
  word: Word;
}

export type BatchRowStatus = "queued" | "in_progress" | "needs_review" | "needs_attention" | "approved" | "skipped" | "failed" | "cancelled";

export type BatchStatus = "running" | "paused" | "paused_bot_check" | "done" | "cancelled";

export interface BatchItemInput {
  title: string;
  artist: string;
  audio_mode: AudioMode;
  karaoke_url?: string;
  singer_url?: string;
  lyrics?: string;
  guidance?: string;
  skip?: boolean;
}

export interface BatchRowSnapshot {
  row_index: number;
  row_id: string;
  title: string;
  artist: string;
  audio_mode: AudioMode;
  has_karaoke_file?: boolean;
  karaoke_url?: string | null;
  has_singer_file?: boolean;
  singer_url?: string | null;
  guidance?: string | null;
  status: BatchRowStatus;
  job_id?: string | null;
  song_id?: string | null;
  stage: string;
  progress?: number | null;
  turn: number;
  max_turns: number;
  summary_he?: string | null;
  issues_he?: string[];
  error?: string | null;
  cost_usd: number;
  elapsed_seconds: number;
  bot_check_blocked?: boolean;
}

export interface BatchCounts {
  total: number;
  queued: number;
  in_progress: number;
  needs_review: number;
  needs_attention: number;
  approved: number;
  skipped: number;
  failed: number;
  cancelled: number;
}

export interface BatchSnapshot {
  batch_id: string;
  state: BatchStatus;
  paused: boolean;
  paused_bot_check: boolean;
  pause_reason?: string | null;
  bot_check_detail?: string | null;
  youtube_login_busy: boolean;
  vocal_queue_busy: boolean;
  elapsed_seconds: number;
  total_cost_usd: number;
  counts: BatchCounts;
  rows: BatchRowSnapshot[];
}
