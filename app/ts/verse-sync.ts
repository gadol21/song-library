// The lyrics box keeps the studio's verses in step: every edit splits it into verses again (see verses.ts), after a short
// pause so typing does not redraw the list on every key.
import { renderVersesList } from "./studio-verses.ts";
import { updateLivePreview } from "./studio-preview.ts";
import { updateStudioRailStatus } from "./studio-drawer.ts";
import { $ } from "./dom.ts";
import { studio } from "./state.ts";
import type { Verse } from "./types.ts";
import { firstUntimedVerseIndex, reconcileVerses, splitLyricsIntoVerses } from "./verses.ts";

const VERSE_SYNC_DELAY_MS = 150;
let verseSyncTimer: ReturnType<typeof setTimeout> | undefined;
let pendingOnSynced: (() => void) | undefined;
// Recently removed timed verses; restored if their text comes back (undo, or cut and paste elsewhere)
let removedTimedVerses: Verse[] = [];

export function forgetRemovedVerses(): void {
  removedTimedVerses = [];
}

export function cancelPendingVerseSync(): void {
  clearTimeout(verseSyncTimer);
  verseSyncTimer = undefined;
  pendingOnSynced = undefined;
}

export function flushPendingVerseSync(): void {
  if (verseSyncTimer !== undefined) {
    syncVersesFromLyrics();
  }
}

export function syncVersesFromLyrics(): void {
  const onSynced = verseSyncTimer !== undefined ? pendingOnSynced : undefined;
  clearTimeout(verseSyncTimer);
  verseSyncTimer = undefined;
  pendingOnSynced = undefined;
  const newTexts = splitLyricsIntoVerses($("song-raw-lyrics").value);
  const { verses, removed, unchanged } = reconcileVerses(studio.verses, newTexts, removedTimedVerses);
  removedTimedVerses = removed;
  if (!unchanged) {
    studio.verses = verses;
    studio.nextUntimedIndex = firstUntimedVerseIndex(verses);
    $("verse-count-badge").innerText = `זוהו ${verses.length} בתים`;
    renderVersesList();
    updateLivePreview($("studio-audio").currentTime);
    updateStudioRailStatus();
  }
  onSynced?.();
}

export function scheduleVerseSync(onSynced?: () => void): void {
  clearTimeout(verseSyncTimer);
  pendingOnSynced = onSynced;
  verseSyncTimer = setTimeout(syncVersesFromLyrics, VERSE_SYNC_DELAY_MS);
}
