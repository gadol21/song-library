// Generic bounded undo/redo history stack with optional burst coalescing for continuous edits
// (typing in inputs, dragging sliders or color pickers) and keyboard shortcut matching.

export interface HistoryOptions<T> {
  /** Maximum number of undo steps kept (default 100) */
  maxEntries?: number;
  /** Consecutive pushes with the same coalesceKey within this window replace the current snapshot (default 800 ms) */
  coalesceMs?: number;
  /** Produces an isolated copy of a snapshot so external mutations cannot corrupt stored history */
  clone?: (state: T) => T;
  /** Returns true when two snapshots represent the same state (no-op pushes are ignored) */
  equals?: (a: T, b: T) => boolean;
}

export interface PushOptions {
  /** Group consecutive rapid edits (e.g. typing in one field or dragging a slider) into a single undo step */
  coalesceKey?: string;
  /** Timestamp override in milliseconds (for deterministic unit tests) */
  now?: number;
}

export type HistoryShortcut = "undo" | "redo" | null;

export interface ShortcutKeyEvent {
  ctrlKey: boolean;
  metaKey: boolean;
  altKey: boolean;
  shiftKey: boolean;
  code: string;
  key: string;
}

const DEFAULT_MAX_ENTRIES = 100;
const DEFAULT_COALESCE_MS = 800;

function defaultClone<T>(value: T): T {
  return structuredClone(value);
}

function defaultEquals<T>(a: T, b: T): boolean {
  return JSON.stringify(a) === JSON.stringify(b);
}

/**
 * Matches Ctrl/Cmd+Z (undo), Ctrl/Cmd+Shift+Z (redo), and Ctrl/Cmd+Y (redo).
 * Checks physical key `code` first so shortcuts still work when the keyboard layout is Hebrew.
 */
export function matchHistoryShortcut(e: ShortcutKeyEvent): HistoryShortcut {
  if (!(e.ctrlKey || e.metaKey) || e.altKey) return null;
  if (e.code === "KeyZ") return e.shiftKey ? "redo" : "undo";
  if (e.code === "KeyY" && !e.shiftKey) return "redo";
  if (!e.code) {
    const k = e.key.toLowerCase();
    if (k === "z") return e.shiftKey ? "redo" : "undo";
    if (k === "y" && !e.shiftKey) return "redo";
  }
  return null;
}

export class UndoHistory<T> {
  private readonly maxEntries: number;
  private readonly coalesceMs: number;
  private readonly clone: (state: T) => T;
  private readonly equals: (a: T, b: T) => boolean;

  private past: T[] = [];
  private present: T | null = null;
  private future: T[] = [];
  private lastCoalesceKey: string | null = null;
  private lastCoalesceAt = 0;

  constructor(options: HistoryOptions<T> = {}) {
    this.maxEntries = options.maxEntries ?? DEFAULT_MAX_ENTRIES;
    this.coalesceMs = options.coalesceMs ?? DEFAULT_COALESCE_MS;
    this.clone = options.clone ?? defaultClone;
    this.equals = options.equals ?? defaultEquals;
  }

  /** Resets the stack to a fresh baseline snapshot (e.g. when opening or resetting a song or performance) */
  reset(initial: T): void {
    this.past = [];
    this.present = this.clone(initial);
    this.future = [];
    this.lastCoalesceKey = null;
    this.lastCoalesceAt = 0;
  }

  /**
   * Records a new snapshot if it differs from the current one.
   * Returns true when the recorded state changed.
   */
  push(next: T, options: PushOptions = {}): boolean {
    if (this.present === null) {
      this.reset(next);
      return false;
    }
    if (this.equals(this.present, next)) return false;

    const now = options.now ?? Date.now();
    const key = options.coalesceKey ?? null;
    if (key !== null && key === this.lastCoalesceKey && now - this.lastCoalesceAt <= this.coalesceMs && this.past.length > 0) {
      this.present = this.clone(next);
      this.future = [];
      this.lastCoalesceAt = now;
      return true;
    }

    this.past.push(this.present);
    if (this.past.length > this.maxEntries) {
      this.past.shift();
    }
    this.present = this.clone(next);
    this.future = [];
    this.lastCoalesceKey = key;
    this.lastCoalesceAt = key !== null ? now : 0;
    return true;
  }

  /** Updates the current snapshot in place without pushing an undo step (for derived state syncing after an edit) */
  updatePresent(next: T): void {
    if (this.present === null) {
      this.reset(next);
      return;
    }
    this.present = this.clone(next);
  }

  /** Steps back one snapshot and returns a copy of the restored state, or null when nothing can be undone */
  undo(): T | null {
    if (this.past.length === 0 || this.present === null) return null;
    this.future.push(this.present);
    this.present = this.past.pop()!;
    this.lastCoalesceKey = null;
    this.lastCoalesceAt = 0;
    return this.clone(this.present);
  }

  /** Steps forward one snapshot and returns a copy of the restored state, or null when nothing can be redone */
  redo(): T | null {
    if (this.future.length === 0 || this.present === null) return null;
    this.past.push(this.present);
    this.present = this.future.pop()!;
    this.lastCoalesceKey = null;
    this.lastCoalesceAt = 0;
    return this.clone(this.present);
  }

  canUndo(): boolean {
    return this.past.length > 0;
  }

  canRedo(): boolean {
    return this.future.length > 0;
  }

  undoCount(): number {
    return this.past.length;
  }

  redoCount(): number {
    return this.future.length;
  }

  current(): T | null {
    return this.present === null ? null : this.clone(this.present);
  }
}
