// Pure line-level lyrics diff for displaying what the AI preparation agent changed during review.

export interface LyricsDiffLine {
  kind: "same" | "add" | "del";
  text: string;
}

export interface LyricsDiffResult {
  changed: boolean;
  addedLines: number;
  removedLines: number;
  lines: LyricsDiffLine[];
}

function normalizeLines(text: string): string[] {
  const cleaned = text.replace(/\r\n/g, "\n").trim();
  if (!cleaned) return [];
  return cleaned.split("\n");
}

/**
 * Computes a clean line-by-line LCS diff between the initial lyrics and the final lyrics.
 * Falls back to a simple block diff on extremely large inputs (>400 lines) to keep UI rendering instant.
 */
export function computeLyricsDiff(initialText: string | null | undefined, currentText: string | null | undefined): LyricsDiffResult {
  const a = normalizeLines(initialText ?? "");
  const b = normalizeLines(currentText ?? "");

  if (a.length === b.length && a.every((line, i) => line === b[i])) {
    return {
      changed: false,
      addedLines: 0,
      removedLines: 0,
      lines: a.map((text) => ({ kind: "same", text })),
    };
  }

  if (a.length * b.length > 160_000) {
    const lines: LyricsDiffLine[] = [...a.map((text): LyricsDiffLine => ({ kind: "del", text })), ...b.map((text): LyricsDiffLine => ({ kind: "add", text }))];
    return { changed: true, addedLines: b.length, removedLines: a.length, lines };
  }

  const m = a.length;
  const n = b.length;
  const dp: number[][] = Array.from({ length: m + 1 }, () => new Array<number>(n + 1).fill(0));
  for (let i = m - 1; i >= 0; i--) {
    for (let j = n - 1; j >= 0; j--) {
      dp[i]![j] = a[i] === b[j] ? dp[i + 1]![j + 1]! + 1 : Math.max(dp[i + 1]![j]!, dp[i]![j + 1]!);
    }
  }

  const lines: LyricsDiffLine[] = [];
  let i = 0;
  let j = 0;
  let addedLines = 0;
  let removedLines = 0;
  while (i < m && j < n) {
    if (a[i] === b[j]) {
      lines.push({ kind: "same", text: a[i]! });
      i++;
      j++;
    } else if (dp[i + 1]![j]! >= dp[i]![j + 1]!) {
      lines.push({ kind: "del", text: a[i]! });
      removedLines++;
      i++;
    } else {
      lines.push({ kind: "add", text: b[j]! });
      addedLines++;
      j++;
    }
  }
  while (i < m) {
    lines.push({ kind: "del", text: a[i]! });
    removedLines++;
    i++;
  }
  while (j < n) {
    lines.push({ kind: "add", text: b[j]! });
    addedLines++;
    j++;
  }

  return { changed: true, addedLines, removedLines, lines };
}
