// Playback speed options (1x, 1.5x, 2x) shared across the studio, preview modal, and live stage players.

export const PLAYBACK_SPEEDS = [1, 1.5, 2] as const;
export type PlaybackSpeed = (typeof PLAYBACK_SPEEDS)[number];

/** Returns a supported playback speed, falling back to 1x for anything else */
export function normalizePlaybackSpeed(value: unknown): PlaybackSpeed {
  const num = typeof value === "number" ? value : typeof value === "string" && value.trim() !== "" ? Number(value) : NaN;
  for (const speed of PLAYBACK_SPEEDS) {
    if (num === speed) return speed;
  }
  return 1;
}

/** Converts an audio-timeline duration in ms to wall-clock ms at the given playback rate */
export function scaledDurationMs(audioDurationMs: number, playbackRate: number): number {
  const rate = Number.isFinite(playbackRate) && playbackRate > 0 ? playbackRate : 1;
  return Math.max(0, Math.round(audioDurationMs / rate));
}

export interface SpeedController {
  getSpeed(): PlaybackSpeed;
  setSpeed(speed: PlaybackSpeed): void;
}

/**
 * Wires a `.playback-speed` button group to one or more HTMLMediaElements.
 * Keeps `defaultPlaybackRate` and `playbackRate` in sync so reloading `src` never silently resets the speed.
 */
export function setupPlaybackSpeed(container: HTMLElement, getMedia: () => HTMLMediaElement[], opts: { blurOnClick?: boolean } = {}): SpeedController {
  const buttons = Array.from(container.querySelectorAll<HTMLButtonElement>(".speed-btn[data-speed]"));
  let current: PlaybackSpeed = 1;

  const syncButtons = (rate: number) => {
    for (const btn of buttons) {
      const active = Number(btn.dataset.speed) === rate;
      btn.classList.toggle("active", active);
      btn.setAttribute("aria-pressed", String(active));
    }
  };

  const applyToMedia = (speed: PlaybackSpeed) => {
    for (const el of getMedia()) {
      el.defaultPlaybackRate = speed;
      el.playbackRate = speed;
    }
  };

  const setSpeed = (speed: PlaybackSpeed) => {
    current = normalizePlaybackSpeed(speed);
    applyToMedia(current);
    syncButtons(current);
  };

  for (const btn of buttons) {
    btn.addEventListener("click", () => {
      if (opts.blurOnClick) btn.blur();
      setSpeed(normalizePlaybackSpeed(btn.dataset.speed));
    });
  }

  for (const el of getMedia()) {
    el.addEventListener("ratechange", () => {
      // Ignore hidden inactive elements (e.g. hidden video when audio is playing)
      if (el.hidden || el.style.display === "none") return;
      const rate = el.playbackRate;
      const matched = PLAYBACK_SPEEDS.find((s) => s === rate);
      if (matched !== undefined) {
        current = matched;
        el.defaultPlaybackRate = matched;
      }
      syncButtons(rate);
    });
    el.addEventListener("loadedmetadata", () => {
      if (el.playbackRate !== current) {
        el.defaultPlaybackRate = current;
        el.playbackRate = current;
      }
    });
  }

  setSpeed(1);
  return {
    getSpeed: () => current,
    setSpeed,
  };
}
