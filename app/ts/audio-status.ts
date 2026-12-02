// What the studio says about the song's audio: which versions it has, and what is still needed to time the words.
import type { AudioMode } from "./types.ts";

/** What is known about the song's audio */
export interface AudioFacts {
  mode: AudioMode;
  hasKaraoke: boolean;
  hasSinger: boolean;
  /** the karaoke audio of a saved song was made from its singer version, which that old song did not keep */
  karaokeFromUnkeptSinger: boolean;
  /** the karaoke version was made from the singer version in this session */
  derived: boolean;
  /** ...but the singer version was replaced since */
  stale: boolean;
  /** the singer version was recorded in the studio while the karaoke version played */
  recorded: boolean;
  /** ...but the karaoke version was replaced since */
  recordingStale: boolean;
  /** the lyrics box is not empty */
  hasLyrics: boolean;
  /** a transcript already exists for the current singer version, so timing can re-match lyrics without transcribing again */
  hasTranscript?: boolean;
}

export interface SourceStatus {
  text: string;
  kind: "ok" | "missing";
}

export interface FileFacts {
  /** The name of a file chosen in this session */
  fileName: string | null;
  /** The saved song already has this version */
  saved: boolean;
}

export function karaokeSourceStatus(facts: AudioFacts, file: FileFacts): SourceStatus {
  const text = file.fileName
    ? facts.derived
      ? "נוצר מגרסת הזמר"
      : file.fileName
    : facts.karaokeFromUnkeptSinger
      ? "נוצר מגרסת הזמר ונשמר בספרייה"
      : file.saved
        ? "שמור בספרייה"
        : "טרם נבחרה";
  return { text, kind: facts.hasKaraoke ? "ok" : "missing" };
}

export function singerSourceStatus(facts: AudioFacts, file: FileFacts): SourceStatus {
  if (facts.recorded && facts.hasSinger) {
    return facts.recordingStale
      ? { text: "הוקלטה על גרסת קריוקי אחרת", kind: "missing" }
      : { text: file.fileName ? "הוקלטה בסטודיו" : "הוקלטה בסטודיו ושמורה בספרייה", kind: "ok" };
  }
  const text = file.fileName
    ? file.fileName
    : file.saved
      ? "שמור בספרייה"
      : facts.karaokeFromUnkeptSinger
        ? "לא נשמרה (שיר ישן), הקריוקי כבר נוצר ממנה"
        : "טרם נבחרה";
  return { text, kind: facts.hasSinger || facts.karaokeFromUnkeptSinger ? "ok" : "missing" };
}

/** The line next to the button that makes the karaoke version from the singer version */
export function deriveStatus(facts: AudioFacts): { text: string; kind: "" | "warn" | "ok" } {
  if (facts.stale) return { text: "גרסת הקריוקי נוצרה מהקלטה קודמת. הסר שירה מחדש כדי שתתאים להקלטה החדשה.", kind: "warn" };
  if (!facts.hasSinger && facts.karaokeFromUnkeptSinger) {
    return {
      text: "גרסת הקריוקי כבר נוצרה מגרסת הזמר ושמורה בספרייה (גרסת הזמר עצמה לא נשמרה, כי השיר נשמר בגרסה ישנה). כדי לתזמן את המילים מחדש או ליצור קריוקי חדש, בחר שוב את גרסת הזמר.",
      kind: "",
    };
  }
  if (!facts.hasSinger) return { text: "בחר קודם גרסה עם זמר.", kind: "" };
  if (facts.hasKaraoke && facts.derived) return { text: "גרסת הקריוקי מוכנה. אפשר להשמיע אותה בנגן שבצד.", kind: "ok" };
  if (facts.hasKaraoke) return { text: "יש כבר גרסת קריוקי שנבחרה בנפרד. יצירה מחדש תחליף אותה.", kind: "" };
  return { text: "", kind: "" };
}

/** The line under the automatic-timing button: what it still needs, or that it is ready */
export function timingHint(facts: AudioFacts): { text: string; kind: "missing" | "ready" } {
  if (!facts.hasLyrics) return { text: "הוסף מילים כדי לתזמן", kind: "missing" };
  if (!facts.hasSinger && facts.karaokeFromUnkeptSinger) return { text: "לתזמון בחר שוב את גרסת הזמר (היא לא נשמרה עם השיר הישן)", kind: "missing" };
  if (!facts.hasSinger) return { text: "חסרה גרסה עם זמר", kind: "missing" };
  if (facts.recorded && facts.recordingStale) return { text: "ההקלטה נעשתה על גרסת קריוקי אחרת. הקלט מחדש", kind: "missing" };
  if (facts.mode === "two_versions" && !facts.hasKaraoke) return { text: "חסרה גרסת קריוקי", kind: "missing" };
  if (facts.hasTranscript) return { text: "מוכן: יש כבר תמלול לגרסת הזמר — תבוצע התאמת מילים בלבד", kind: "ready" };
  if (facts.recorded) return { text: "מוכן: תמלול ההקלטה ותזמון כל מילה", kind: "ready" };
  return {
    text: facts.mode === "singer_only" ? "מוכן: תמלול גרסת הזמר ותזמון כל מילה" : "מוכן: תמלול גרסת הזמר, התאמה לגרסת הקריוקי ותזמון כל מילה",
    kind: "ready",
  };
}
