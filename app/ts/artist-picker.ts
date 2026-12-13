// Automatic artist lookup for song title inputs (both the Studio and the Karaoke Video Import modal).
// As the user types a song title, queries /api/find-artists and presents clickable artist options
// right below the title/artist fields so they can pick an artist with one click.

import { LOOKUP_DEBOUNCE_MS, MIN_LOOKUP_TITLE_LEN, normalizeLookupKey, sameArtistName, shouldAutoLookup, shouldShowMatchedTitle } from "./artist-lookup.ts";
import { $, icon } from "./dom.ts";
import { html, setHtml } from "./html.ts";
import { studio } from "./state.ts";
import { updateLivePreview } from "./studio-preview.ts";
import type { ArtistSuggestion } from "./types.ts";

const MAX_CACHE_ENTRIES = 100;
const artistCache = new Map<string, ArtistSuggestion[]>();

function cacheSet(key: string, items: ArtistSuggestion[]): void {
  if (artistCache.size >= MAX_CACHE_ENTRIES) {
    const oldest = artistCache.keys().next().value;
    if (oldest !== undefined) artistCache.delete(oldest);
  }
  artistCache.set(key, items);
}

interface PickerConfig {
  titleId: "song-title" | "import-title" | "ai-prep-title";
  artistId: "song-artist" | "import-artist" | "ai-prep-artist";
  containerId: "song-artist-suggestions" | "import-artist-suggestions" | "ai-prep-artist-suggestions";
  isNewSong: () => boolean;
  popover?: boolean;
  onSelect?: () => void;
}

interface PickerHandle {
  reset: () => void;
}

function createArtistPicker(config: PickerConfig): PickerHandle {
  const titleInput = $(config.titleId);
  const artistInput = $(config.artistId);
  const container = $(config.containerId);

  let debounceTimer: ReturnType<typeof setTimeout> | undefined;
  let abortController: AbortController | null = null;
  let requestSeq = 0;
  let currentKey = "";
  let currentTitle = "";
  let dismissedKey = "";
  let suggestions: ArtistSuggestion[] = [];
  let state: "idle" | "loading" | "results" | "empty" = "idle";

  function cancelPending(): void {
    clearTimeout(debounceTimer);
    debounceTimer = undefined;
    if (abortController) {
      abortController.abort();
      abortController = null;
    }
  }

  function render(): void {
    if (state === "idle") {
      container.hidden = true;
      setHtml(container, html``);
      return;
    }

    container.hidden = false;

    if (state === "loading") {
      setHtml(
        container,
        html`
          <div class="artist-suggestions-header">
            <span class="artist-suggestions-label">
              <span class="artist-spinner" aria-hidden="true"></span>
              <span>מחפש אמנים מתאימים...</span>
            </span>
          </div>
        `,
      );
      return;
    }

    if (state === "empty") {
      setHtml(
        container,
        html`
          <div class="artist-suggestions-header">
            <span class="artist-suggestions-empty">לא נמצאו הצעות אמן לשם הזה — אפשר להזין ידנית.</span>
            <button type="button" class="artist-suggestions-dismiss" data-dismiss-artists="1" title="הסתר" aria-label="הסתר">
              ${icon("x")}
            </button>
          </div>
        `,
      );
      return;
    }

    const currentArtist = artistInput.value;
    setHtml(
      container,
      html`
        <div class="artist-suggestions-header">
          <span class="artist-suggestions-label">
            ${icon("search")}
            <span>אמנים אפשריים (לחיצה לבחירה):</span>
          </span>
          <button type="button" class="artist-suggestions-dismiss" data-dismiss-artists="1" title="הסתר הצעות" aria-label="הסתר הצעות">
            ${icon("x")}
          </button>
        </div>
        <div class="artist-chips" role="listbox" aria-label="אמנים מוצעים">
          ${suggestions.map((item) => {
            const selected = sameArtistName(currentArtist, item.artist);
            const showTitle = shouldShowMatchedTitle(currentTitle, item.matched_title);
            const tooltip = [item.matched_title, item.source].filter(Boolean).join(" · ");
            return html`
              <button
                type="button"
                class="artist-chip ${selected ? "selected" : ""}"
                role="option"
                aria-selected="${String(selected)}"
                data-artist="${item.artist}"
                title="${tooltip}"
              >
                ${selected ? icon("check") : ""}
                <span class="artist-chip-name" dir="auto">${item.artist}</span>
                ${showTitle && item.matched_title ? html`<span class="artist-chip-title" dir="auto">${item.matched_title}</span>` : ""}
              </button>
            `;
          })}
        </div>
      `,
    );
  }

  function isPopoverActiveFocus(): boolean {
    const active = document.activeElement;
    return active === titleInput || active === artistInput || (active !== null && container.contains(active));
  }

  async function runLookup(title: string): Promise<void> {
    const trimmed = title.trim();
    const key = normalizeLookupKey(trimmed);
    if (trimmed.length < MIN_LOOKUP_TITLE_LEN) {
      reset();
      return;
    }
    if (dismissedKey && dismissedKey === key) return;
    if (config.popover && !isPopoverActiveFocus()) return;

    currentKey = key;
    currentTitle = trimmed;

    const cached = artistCache.get(key);
    if (cached) {
      cancelPending();
      suggestions = cached;
      state = cached.length > 0 ? "results" : "empty";
      render();
      return;
    }

    cancelPending();
    const seq = ++requestSeq;
    const controller = new AbortController();
    abortController = controller;
    state = "loading";
    suggestions = [];
    render();

    try {
      const res = await fetch(`/api/find-artists?title=${encodeURIComponent(trimmed)}`, {
        signal: controller.signal,
      });
      if (seq !== requestSeq) return;
      if (!res.ok) {
        state = "idle";
        render();
        return;
      }
      const data: { artists?: ArtistSuggestion[] } = await res.json();
      if (seq !== requestSeq) return;
      const list = Array.isArray(data.artists) ? data.artists.filter((a) => a && typeof a.artist === "string" && a.artist.trim()) : [];
      cacheSet(key, list);
      if (config.popover && !isPopoverActiveFocus()) {
        state = "idle";
        render();
        return;
      }
      suggestions = list;
      state = list.length > 0 ? "results" : "empty";
      render();
    } catch (err) {
      if (seq !== requestSeq) return;
      if (err instanceof DOMException && err.name === "AbortError") return;
      state = "idle";
      render();
    } finally {
      if (abortController === controller) {
        abortController = null;
      }
    }
  }

  function scheduleLookup(): void {
    const title = titleInput.value;
    const trimmed = title.trim();
    const key = normalizeLookupKey(trimmed);

    if (key !== dismissedKey) dismissedKey = "";

    if (!shouldAutoLookup(title, artistInput.value, config.isNewSong())) {
      if (trimmed.length < MIN_LOOKUP_TITLE_LEN) reset();
      return;
    }

    if (key === currentKey && (state === "results" || state === "empty" || state === "loading")) {
      return;
    }

    const cached = artistCache.get(key);
    if (cached) {
      void runLookup(trimmed);
      return;
    }

    cancelPending();
    debounceTimer = setTimeout(() => {
      debounceTimer = undefined;
      void runLookup(titleInput.value);
    }, LOOKUP_DEBOUNCE_MS);
  }

  function reset(): void {
    requestSeq++;
    cancelPending();
    currentKey = "";
    currentTitle = "";
    dismissedKey = "";
    suggestions = [];
    state = "idle";
    render();
  }

  titleInput.addEventListener("input", scheduleLookup);

  artistInput.addEventListener("focus", () => {
    const trimmed = titleInput.value.trim();
    if (trimmed.length < MIN_LOOKUP_TITLE_LEN) return;
    if (debounceTimer) {
      clearTimeout(debounceTimer);
      debounceTimer = undefined;
      void runLookup(trimmed);
      return;
    }
    if (!artistInput.value.trim() && (state === "idle" || currentKey !== normalizeLookupKey(trimmed))) {
      dismissedKey = "";
      void runLookup(trimmed);
    }
  });

  artistInput.addEventListener("input", () => {
    if (state === "results") {
      render();
    } else if (!artistInput.value.trim() && titleInput.value.trim().length >= MIN_LOOKUP_TITLE_LEN) {
      dismissedKey = "";
      scheduleLookup();
    }
  });

  container.addEventListener("click", (e) => {
    const target = e.target as Element;
    if (target.closest("[data-dismiss-artists]")) {
      dismissedKey = currentKey;
      cancelPending();
      state = "idle";
      render();
      return;
    }
    const chip = target.closest<HTMLElement>("[data-artist]");
    if (!chip) return;
    const chosen = chip.dataset.artist;
    if (!chosen) return;
    artistInput.value = chosen;
    artistInput.dispatchEvent(new Event("input", { bubbles: true }));
    if (config.onSelect) config.onSelect();
    if (config.popover) {
      state = "idle";
    }
    render();
  });

  if (config.popover) {
    const hidePopover = () => {
      cancelPending();
      if (state === "idle") return;
      state = "idle";
      render();
    };
    document.addEventListener("pointerdown", (e) => {
      const target = e.target as Node | null;
      if (target && (container.contains(target) || target === titleInput || target === artistInput)) return;
      hidePopover();
    });
    for (const input of [titleInput, artistInput]) {
      input.addEventListener("keydown", (e) => {
        if (e.key === "Escape" && state !== "idle") {
          e.stopPropagation();
          hidePopover();
        }
      });
    }
  }

  return { reset };
}

let studioPicker: PickerHandle | null = null;
let importPicker: PickerHandle | null = null;
let aiPrepPicker: PickerHandle | null = null;

export function setupArtistPickers(): void {
  studioPicker = createArtistPicker({
    titleId: "song-title",
    artistId: "song-artist",
    containerId: "song-artist-suggestions",
    isNewSong: () => !studio.song,
    popover: true,
    onSelect: () => updateLivePreview($("studio-audio").currentTime),
  });
  importPicker = createArtistPicker({
    titleId: "import-title",
    artistId: "import-artist",
    containerId: "import-artist-suggestions",
    isNewSong: () => true,
  });
  aiPrepPicker = createArtistPicker({
    titleId: "ai-prep-title",
    artistId: "ai-prep-artist",
    containerId: "ai-prep-artist-suggestions",
    isNewSong: () => true,
  });
}

export function clearStudioArtistSuggestions(): void {
  studioPicker?.reset();
}

export function clearImportArtistSuggestions(): void {
  importPicker?.reset();
}

export function clearAiPrepArtistSuggestions(): void {
  aiPrepPicker?.reset();
}
