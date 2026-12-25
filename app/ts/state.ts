import { DEFAULT_PERF_COLORS, DEFAULT_TEXT_BG_COLOR, defaultSongColors } from "./colors.ts";
import type { ForcedAlignmentQuality, TimingSource, TimingVersions } from "./timing-results.ts";
import type {
  AudioMode,
  CustomSlide,
  Hida,
  LyricsDisplay,
  LyricsAudit,
  Performance,
  PitchSegment,
  Song,
  SongTheme,
  UiSettings,
  Verse,
  WordRef,
} from "./types.ts";

// What the page keeps while it runs. State that only one module needs lives in that module; what several need is here.

export type TabId = "library" | "studio" | "setlist" | "batch";

export const app = {
  songs: [] as Song[],
  slides: [] as CustomSlide[],
  activeTab: "library" as TabId,
  uiSettings: {} as UiSettings,
};

/** The AI picture of the song being edited: base64 is set only for a picture not saved yet */
export interface StudioBackground {
  url: string;
  base64?: string;
  mimeType?: string;
  textColor: string | null;
}

/** The song in the studio */
export const studio = {
  /** The song being edited (null: a new one) */
  song: null as Song | null,
  /** Which tab to return to after saving or clicking back (e.g. "setlist" when opened from a performance) */
  returnTab: "library" as TabId,
  verses: [] as Verse[],
  nextUntimedIndex: 0,
  /** Tapping words: the verse being tapped and the index of the word the next tap sets (null: the next tap starts a verse) */
  tapProgress: null as { verseId: number; next: number } | null,
  /** the karaoke version (or the one made from the singer version) */
  karaokeFile: null as File | null,
  /** the version with the singer */
  singerFile: null as File | null,
  /** "singer_only" (karaoke made from the singer version, the default) or "two_versions" (karaoke + singer) */
  audioMode: "singer_only" as AudioMode,
  /** the karaoke audio was made from the singer version, so both share one timeline */
  karaokeDerived: false,
  /** ...but the singer version was replaced since */
  karaokeStale: false,
  /** the singer version was recorded in the studio while the karaoke version played, so both share one timeline */
  singerRecorded: false,
  /** ...but the karaoke version was replaced since, so the recording does not fit it any more */
  recordingStale: false,
  /** the audio changed (or the song is new) and the words were not timed automatically since: the timing panel stays locked */
  timingNeeded: true,
  /** the cut asked for by hand: the song will start at `from` and end at `to` (null: its end), applied when it is saved */
  cut: { from: 0, to: null } as { from: number; to: number | null },
  /** karaoke pitch profile sections (always >= 1 entry starting at 0; single entry = whole-song uniform pitch) */
  pitchSegments: [{ start_time: 0, semitones: 0 }] as PitchSegment[],
  /** currently focused pitch section index in the studio UI */
  selectedPitchIndex: 0,
  /** where the song would be cut after the last recording (it stopped much earlier than the song); null: nothing to offer */
  recordingTrimSeconds: null as number | null,
  /** trim length already applied on the server in this session (null when full audio is stored) */
  recordingTrimApplied: null as number | null,
  /** link the singer version came from */
  singerUrl: null as string | null,
  /** the karaoke version is being made from the singer version */
  deriveBusy: false,
  /** the song's background: blank, aurora, spotlight or ai */
  theme: "blank" as SongTheme,
  /** how lyrics advance: "verse" (verse-by-verse) or "scroll" (step-up scrolling window) */
  lyricsDisplay: "scroll" as LyricsDisplay,
  /** Spotlight Stage: how bright the stage is, 0-200 (% of the background color); null = the default */
  brightness: null as number | null,
  /** the song's own colors (#rrggbb); null = the default (new songs start with a randomized dark text color) */
  colors: defaultSongColors(),
  /** color of a box behind the text (#rrggbb); null = transparent (new songs start with a white text background) */
  textBg: DEFAULT_TEXT_BG_COLOR as string | null,
  /** the raw speech-to-text response of the last automatic timing, sent with the next save */
  transcript: null as unknown,
  /** true while the latest transcript came from automatic timing in this session and has not been reviewed yet */
  transcriptFresh: false,
  /** both Forced Alignment and Scribe timing versions from the last automatic timing run, for instant A/B switching */
  timingVersions: null as TimingVersions | null,
  /** which timing version is currently applied in the studio */
  activeTimingSource: null as TimingSource | null,
  /** which timing version the server's quality gate recommended */
  recommendedTimingSource: null as TimingSource | null,
  /** AI lyrics mismatch audit from the latest timing run, kept so the user can review/reopen without re-calling Gemini */
  pendingLyricsAudit: null as { sentTexts: string[]; audit: LyricsAudit } | null,
  /** fit quality diagnostics from the last Forced Alignment run (per-verse and per-line issues) */
  forcedAlignmentQuality: null as ForcedAlignmentQuality | null,
  /** server-generated telemetry attempt_id of the most recent automatic timing run */
  lastTimingAttemptId: null as string | null,
  background: null as StudioBackground | null,
  /** set when the song's audio came from a YouTube link (enables AI timing) */
  youtubeUrl: null as string | null,
  /** the studio is turning an imported karaoke video into a song of this app */
  convertingVideoSong: false,
  /** the studio is editing an imported karaoke video in simplified mode (title, artist, hidot) */
  videoSongMode: false,
  /** audience questions ("hidot") attached to the song in the studio */
  hidot: [] as Hida[],
  /** newly chosen/pasted hida images awaiting upload on next save; keyed by `${hidaId}_q` or `${hidaId}_a` */
  pendingHidaImages: new Map<string, { file: File; previewUrl: string }>(),
  /** the verse whose words are open for editing (one at a time) */
  expandedVerseId: null as number | null,
  /** the word being edited: { verseId, li, wi } */
  selectedWord: null as { verseId: number; li: number; wi: number } | null,
};

export type SelectedWord = NonNullable<typeof studio.selectedWord>;
export type { WordRef };

/** The setlist tab: saved performances and the one being edited */
export const perfState = {
  all: [] as Performance[],
  current: {
    id: null,
    title: "ערב שירה בציבור",
    date: new Date().toISOString().split("T")[0]!,
    song_ids: [],
    hida_level: "easy",
    items: [],
    ...DEFAULT_PERF_COLORS,
  } as Performance,
};
