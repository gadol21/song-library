// Pure helpers for studio background undo/redo: caches server-backed background bytes in base64 so
// undoing across newly generated images can restore both the preview and the file on disk.

import type { StudioBackground } from "./state.ts";

export interface CachedBackgroundImage {
  base64: string;
  mimeType: string;
}

const DEFAULT_MIME = "image/png";
const B64_CHUNK_BYTES = 8192;

/** Encodes raw image bytes to base64 in small chunks so multi-megabyte 2K images never overflow the call stack */
export function bytesToBase64(bytes: Uint8Array): string {
  const chunks: string[] = [];
  for (let i = 0; i < bytes.length; i += B64_CHUNK_BYTES) {
    chunks.push(String.fromCharCode(...bytes.subarray(i, i + B64_CHUNK_BYTES)));
  }
  return btoa(chunks.join(""));
}

/** Extracts the bare MIME type from a Content-Type header (e.g. "image/jpeg; charset=..." -> "image/jpeg") */
export function normalizeImageMime(contentType: string | null | undefined): string {
  const bare = contentType?.split(";")[0]?.trim().toLowerCase();
  return bare && bare.startsWith("image/") ? bare : DEFAULT_MIME;
}

/**
 * In-session cache mapping server background URLs (`/api/songs/<id>/background?v=...`) to their image bytes.
 * Allows snapshots taken before an existing background was replaced to restore the previous image cleanly.
 */
export class BackgroundHistoryCache {
  private readonly byUrl = new Map<string, CachedBackgroundImage>();

  remember(url: string, base64: string, mimeType = DEFAULT_MIME): void {
    this.byUrl.set(url, { base64, mimeType: normalizeImageMime(mimeType) });
  }

  has(url: string): boolean {
    return this.byUrl.has(url);
  }

  clear(): void {
    this.byUrl.clear();
  }

  /** Attaches cached base64/mimeType to a server-URL background when available */
  resolve(bg: StudioBackground | null): StudioBackground | null {
    if (!bg) return null;
    if (bg.base64) {
      return {
        url: bg.url,
        base64: bg.base64,
        mimeType: normalizeImageMime(bg.mimeType),
        textColor: bg.textColor,
      };
    }
    const cached = this.byUrl.get(bg.url);
    if (cached) {
      return {
        url: bg.url,
        base64: cached.base64,
        mimeType: cached.mimeType,
        textColor: bg.textColor,
      };
    }
    return { url: bg.url, mimeType: bg.mimeType, textColor: bg.textColor };
  }

  /** Stable comparison key so snapshots taken before and after caching the same URL compare equal */
  key(bg: StudioBackground | null): string | null {
    const resolved = this.resolve(bg);
    if (!resolved) return null;
    return resolved.base64 ? `b64:${resolved.base64}` : `url:${resolved.url}`;
  }

  equal(a: StudioBackground | null, b: StudioBackground | null): boolean {
    return this.key(a) === this.key(b) && (a?.textColor ?? null) === (b?.textColor ?? null);
  }

  /** Builds the live StudioBackground to install on undo/redo (as a data URL with base64 so autosave re-writes disk) */
  toRestored(bg: StudioBackground | null): StudioBackground | null {
    const resolved = this.resolve(bg);
    if (!resolved) return null;
    if (resolved.base64) {
      const mimeType = normalizeImageMime(resolved.mimeType);
      return {
        url: `data:${mimeType};base64,${resolved.base64}`,
        base64: resolved.base64,
        mimeType,
        textColor: resolved.textColor,
      };
    }
    return { url: resolved.url, mimeType: resolved.mimeType, textColor: resolved.textColor };
  }
}
