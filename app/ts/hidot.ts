// Pure helpers for audience questions ("hidot"): resolution, fallback, label formatting, and image helpers.
import type { Hida, HidaDifficulty, HidaLevel, Song, SongHidaMode } from "./types.ts";

/** Default difficulty for a newly created hida inside a performance: matches hard when performance is hard, otherwise easy. */
export function defaultHidaDifficultyForPerf(perfLevel: HidaLevel | undefined): HidaDifficulty {
  return perfLevel === "hard" ? "hard" : "easy";
}

/**
 * Pick which hida (if any) to show before a song given the performance's global level and this item's override.
 * Symmetric fallback: easy -> hard when only hard exists, and hard -> easy when only easy exists.
 */
export function resolveHida(
  song: Pick<Song, "hidot"> | null | undefined,
  perfLevel: HidaLevel | undefined,
  itemMode?: SongHidaMode,
  itemHidaId?: string,
): Hida | null {
  const hidot = song?.hidot;
  if (!hidot || hidot.length === 0) return null;
  const mode = itemMode || "inherit";
  if (mode === "none") return null;
  if (mode === "specific") {
    if (!itemHidaId) return null;
    return hidot.find((h) => h.id === itemHidaId) || null;
  }
  const level = perfLevel || "none";
  if (level === "none") return null;
  if (level === "easy") {
    return hidot.find((h) => h.difficulty !== "hard") || hidot[0] || null;
  }
  return hidot.find((h) => h.difficulty === "hard") || hidot[0] || null;
}

/** Image filename to show on the answer slide (reuses question_image by default unless mode is "none"). */
export function effectiveAnswerImage(hida: Pick<Hida, "question_image" | "answer_image" | "answer_image_mode">): string | null {
  if (hida.answer_image_mode === "none") return null;
  if (hida.answer_image) return hida.answer_image;
  return hida.question_image || null;
}

/** Strip any already-typed Hebrew prefix so the slide displays one clean bold label without duplicating it. */
export function hidaLabelAndBody(text: string, isAnswer: boolean): { label: string; body: string } {
  const trimmed = (text || "").trim();
  const label = isAnswer ? "תשובה:" : "חידה:";
  const prefixes = isAnswer ? ["תשובה:", "התשובה:", "תשובה :", "התשובה :"] : ["חידה:", "החידה:", "חידה :", "החידה :"];
  for (const p of prefixes) {
    if (trimmed.startsWith(p)) {
      return { label, body: trimmed.slice(p.length).trimStart() };
    }
  }
  return { label, body: trimmed };
}

/** Short one-line summary of a hida for dropdown menus and badges. */
export function hidaSummaryText(hida: Pick<Hida, "difficulty" | "question">, maxLen = 42): string {
  const diff = hida.difficulty === "hard" ? "קשה" : "קל";
  const { body } = hidaLabelAndBody(hida.question, false);
  const flat = body.replace(/\s+/g, " ").trim();
  const snippet = flat.length > maxLen ? `${flat.slice(0, maxLen - 1)}…` : flat || "(ללא טקסט)";
  return `[${diff}] ${snippet}`;
}

export function hidaImageUrl(songId: string, filename: string): string {
  return `/api/songs/${encodeURIComponent(songId)}/hida-image/${encodeURIComponent(filename)}`;
}

export function newHidaId(): string {
  return `h-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 6)}`;
}

/**
 * Ensures any browser-supported image file (including WebP, GIF, BMP) is PNG or JPEG so the Rust backend can
 * decode it without extra crates. PNG and JPEG files pass through untouched.
 */
export async function ensurePngOrJpeg(file: File): Promise<File> {
  if (file.type === "image/png" || file.type === "image/jpeg") {
    return file;
  }
  const url = URL.createObjectURL(file);
  try {
    const img = await new Promise<HTMLImageElement>((resolve, reject) => {
      const el = new Image();
      el.onload = () => resolve(el);
      el.onerror = () => reject(new Error("לא ניתן לקרוא את קובץ התמונה"));
      el.src = url;
    });
    const canvas = document.createElement("canvas");
    canvas.width = img.naturalWidth || img.width;
    canvas.height = img.naturalHeight || img.height;
    const ctx = canvas.getContext("2d");
    if (!ctx) throw new Error("Canvas unavailable");
    ctx.drawImage(img, 0, 0);
    const blob = await new Promise<Blob>((resolve, reject) => {
      canvas.toBlob((b) => (b ? resolve(b) : reject(new Error("המרת התמונה נכשלה"))), "image/png");
    });
    const baseName = file.name.replace(/\.[^.]+$/, "") || "image";
    return new File([blob], `${baseName}.png`, { type: "image/png" });
  } finally {
    URL.revokeObjectURL(url);
  }
}
