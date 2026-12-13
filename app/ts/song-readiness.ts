import { isVideoSong } from "./songs.ts";
import type { Song, Verse } from "./types.ts";
import { isVerseTimed } from "./verses.ts";
import { verseHasWords } from "./words.ts";

// Readiness checks mirroring src/pptx.rs (`slide_durations` and `verse_timed_lines`) so the UI warns before export
// instead of silently falling back to static slides without word coloring.

export interface SongTimingStatus {
  isVideo: boolean;
  hasAudio: boolean;
  verseCount: number;
  /** 1-based indices of verses with no start_time */
  untimedVerses: number[];
  /** 1-based indices of timed verses whose start_time is earlier than the preceding timed verse */
  outOfOrderVerses: number[];
  /** 1-based indices of timed verses that have no valid monotonic word timing */
  noWordTimingVerses: number[];
  /** True when PowerPoint's `slide_durations` will succeed (audio + all verses timed in order) */
  pptxSlidePlanOk: boolean;
  /** True when the song cannot be used as-is for timed playback / PowerPoint */
  hasBlockingError: boolean;
  /** True when the song is partially timed or out of order (shown as a big error banner inside the studio) */
  isPartiallyBrokenInStudio: boolean;
  /** Prominent error message for library cards and setlist tooltips, or null if ready */
  cardErrorText: string | null;
  /** Detailed error message for the studio banner, or null */
  studioErrorText: string | null;
}

export interface PptxSongWarning {
  title: string;
  reason: string;
  severity: "error" | "warning";
}

/** Format 1-based verse numbers in Hebrew ("בית 13", "בתים 5, 13", "בתים 1, 2, 3, 4 ועוד 2"). */
export function formatVerseNumbers(nums: number[], maxListed = 4): string {
  if (nums.length === 0) return "";
  if (nums.length === 1) return `בית ${nums[0]}`;
  if (nums.length <= maxListed) return `בתים ${nums.join(", ")}`;
  const shown = nums.slice(0, maxListed).join(", ");
  return `בתים ${shown} ועוד ${nums.length - maxListed}`;
}

/** Mirrors `verse_timed_lines` in src/pptx.rs: words match text and their start_times are non-decreasing. */
export function verseHasValidWordTiming(verse: Verse): boolean {
  if (!verseHasWords(verse)) return false;
  let prev = -Infinity;
  for (const line of verse.lines) {
    for (const w of line.words) {
      if (w.start_time < prev) return false;
      prev = w.start_time;
    }
  }
  return true;
}

export function analyzeSongTiming(song: Pick<Song, "verses" | "has_audio" | "source" | "has_video">): SongTimingStatus {
  const isVideo = isVideoSong(song as Song);
  const hasAudio = !!song.has_audio;
  const verses = song.verses ?? [];
  const verseCount = verses.length;

  if (isVideo) {
    return {
      isVideo: true,
      hasAudio,
      verseCount,
      untimedVerses: [],
      outOfOrderVerses: [],
      noWordTimingVerses: [],
      pptxSlidePlanOk: true,
      hasBlockingError: false,
      isPartiallyBrokenInStudio: false,
      cardErrorText: null,
      studioErrorText: null,
    };
  }

  const untimedVerses: number[] = [];
  const outOfOrderVerses: number[] = [];
  const noWordTimingVerses: number[] = [];

  let prevStart = -Infinity;
  for (let i = 0; i < verses.length; i++) {
    const v = verses[i]!;
    const num = i + 1;
    if (!isVerseTimed(v)) {
      untimedVerses.push(num);
      continue;
    }
    if (v.start_time! < prevStart) {
      outOfOrderVerses.push(num);
    }
    prevStart = v.start_time!;
    if (!verseHasValidWordTiming(v)) {
      noWordTimingVerses.push(num);
    }
  }

  const pptxSlidePlanOk = hasAudio && verseCount > 0 && untimedVerses.length === 0 && outOfOrderVerses.length === 0;
  const hasBlockingError = verseCount === 0 || untimedVerses.length > 0 || outOfOrderVerses.length > 0;
  const isPartiallyBrokenInStudio = verseCount > 0 && ((untimedVerses.length > 0 && untimedVerses.length < verseCount) || outOfOrderVerses.length > 0);

  let cardErrorText: string | null = null;
  let studioErrorText: string | null = null;

  if (verseCount === 0) {
    cardErrorText = "לא ניתן להשתמש בשיר כפי שהוא — אין בתים לשיר";
  } else if (untimedVerses.length === verseCount) {
    cardErrorText = "לא ניתן להשתמש בשיר כפי שהוא — אין תזמון לבתים";
  } else if (untimedVerses.length > 0) {
    const who = formatVerseNumbers(untimedVerses);
    cardErrorText = `לא ניתן להשתמש בשיר כפי שהוא — ${who} ללא תזמון`;
    studioErrorText = `לא ניתן להשתמש בשיר כפי שהוא: ${who} ללא תזמון. בייצוא PowerPoint המילים לא ייצבעו והשקופיות לא יתחלפו אוטומטית עד שיתוקן.`;
  } else if (outOfOrderVerses.length > 0) {
    const who = formatVerseNumbers(outOfOrderVerses);
    cardErrorText = `לא ניתן להשתמש בשיר כפי שהוא — תזמון ${who} אינו בסדר כרונולוגי`;
    studioErrorText = `לא ניתן להשתמש בשיר כפי שהוא: תזמון ${who} מוקדם מהבית שלפניו. בייצוא PowerPoint המילים לא ייצבעו והשקופיות לא יתחלפו אוטומטית עד שיתוקן.`;
  }

  return {
    isVideo: false,
    hasAudio,
    verseCount,
    untimedVerses,
    outOfOrderVerses,
    noWordTimingVerses,
    pptxSlidePlanOk,
    hasBlockingError,
    isPartiallyBrokenInStudio,
    cardErrorText,
    studioErrorText,
  };
}

/** Non-blocking warning when a song was prepared by the AI agent and has not yet been approved in the Studio. */
export function unapprovedSongWarning(song: Pick<Song, "title" | "ai_review_status">): PptxSongWarning | null {
  if (song.ai_review_status === "needs_attention") {
    return {
      title: song.title,
      reason: 'השיר הוכן ע"י AI ודורש טיפול ידני באולפן לפני השימוש',
      severity: "warning",
    };
  }
  if (song.ai_review_status === "needs_review") {
    return {
      title: song.title,
      reason: 'השיר הוכן ע"י AI ועדיין ממתין לבדיקה ואישור באולפן',
      severity: "warning",
    };
  }
  return null;
}

export function collectUnapprovedWarnings(songs: Song[]): PptxSongWarning[] {
  const out: PptxSongWarning[] = [];
  for (const song of songs) {
    const w = unapprovedSongWarning(song);
    if (w) out.push(w);
  }
  return out;
}

/** Warning to display in the PowerPoint export dialog for one song, or null if export will work as expected. */
export function pptxSongWarning(song: Song, wordAnimation: boolean): PptxSongWarning | null {
  const status = analyzeSongTiming(song);
  if (status.isVideo) return unapprovedSongWarning(song);

  if (!status.hasAudio) {
    if (!wordAnimation) return unapprovedSongWarning(song);
    return {
      title: song.title,
      reason: "לשיר אין קובץ שמע — המילים לא ייצבעו והשקופיות לא יתחלפו אוטומטית",
      severity: "warning",
    };
  }

  if (status.verseCount === 0) {
    return {
      title: song.title,
      reason: "אין בתים לשיר — המילים לא ייצבעו",
      severity: "error",
    };
  }

  if (status.untimedVerses.length > 0) {
    const who = status.untimedVerses.length === status.verseCount ? "אין תזמון לבתים" : `${formatVerseNumbers(status.untimedVerses)} ללא תזמון`;
    const effect = wordAnimation ? "המילים לא ייצבעו והשקופיות לא יתחלפו אוטומטית" : "השקופיות לא יתחלפו אוטומטית";
    return {
      title: song.title,
      reason: `${who} — ${effect}`,
      severity: "error",
    };
  }

  if (status.outOfOrderVerses.length > 0) {
    const who = `תזמון ${formatVerseNumbers(status.outOfOrderVerses)} אינו בסדר כרונולוגי`;
    const effect = wordAnimation ? "המילים לא ייצבעו והשקופיות לא יתחלפו אוטומטית" : "השקופיות לא יתחלפו אוטומטית";
    return {
      title: song.title,
      reason: `${who} — ${effect}`,
      severity: "error",
    };
  }

  if (wordAnimation && status.noWordTimingVerses.length > 0) {
    if (status.noWordTimingVerses.length === status.verseCount) {
      return {
        title: song.title,
        reason: "אין תזמון ברמת מילה — המילים לא ייצבעו (השקופיות כן יתחלפו אוטומטית)",
        severity: "warning",
      };
    }
    return {
      title: song.title,
      reason: `${formatVerseNumbers(status.noWordTimingVerses)} ללא תזמון מילים — המילים בהם לא ייצבעו`,
      severity: "warning",
    };
  }

  return unapprovedSongWarning(song);
}

export function collectPptxWarnings(songs: Song[], wordAnimation: boolean): PptxSongWarning[] {
  const out: PptxSongWarning[] = [];
  for (const song of songs) {
    const w = pptxSongWarning(song, wordAnimation);
    if (w) out.push(w);
  }
  return out;
}
