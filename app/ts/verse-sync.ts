// The lyrics box keeps the studio's verses in step: every edit splits it into verses again (see verses.ts), after a short
// pause so typing does not redraw the list on every key.
import { renderVersesList } from "./studio-verses.ts";
import { updateLivePreview } from "./studio-preview.ts";
import { $ } from "./dom.ts";
import { studio } from "./state.ts";
import type { Verse } from "./types.ts";
import { remapVerseWords } from "./words.ts";
import { firstUntimedVerseIndex, reconcileVerses, splitLyricsIntoVerses } from "./verses.ts";

const VERSE_SYNC_DELAY_MS = 150;
let verseSyncTimer: ReturnType<typeof setTimeout> | undefined;
// Recently removed timed verses; restored if their text comes back (undo, or cut and paste elsewhere)
let removedTimedVerses: Verse[] = [];

export function forgetRemovedVerses(): void {
  removedTimedVerses = [];
}

export function syncVersesFromLyrics(): void {
  clearTimeout(verseSyncTimer);
  const newTexts = splitLyricsIntoVerses($("song-raw-lyrics").value);
  const before = new Map(studio.verses.map((v) => [v, v.text]));
  const { verses, removed, unchanged } = reconcileVerses(studio.verses, newTexts, removedTimedVerses);
  removedTimedVerses = removed;
  if (unchanged) return;
  // A verse whose words were edited keeps the times of the words that are still there
  verses.forEach((v) => {
    if (before.has(v) && before.get(v) !== v.text && v.lines) remapVerseWords(v);
  });

  studio.verses = verses;
  studio.nextUntimedIndex = firstUntimedVerseIndex(verses);
  $("verse-count-badge").innerText = `זוהו ${verses.length} בתים`;
  renderVersesList();
  updateLivePreview($("studio-audio").currentTime);
}

export function scheduleVerseSync(): void {
  clearTimeout(verseSyncTimer);
  verseSyncTimer = setTimeout(syncVersesFromLyrics, VERSE_SYNC_DELAY_MS);
}
