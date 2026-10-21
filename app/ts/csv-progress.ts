// How far a CSV import has got, as the dialog shows it.
import { formatClock } from "./format.ts";
import type { CsvJobDetail } from "./types.ts";

/** The job's stage reads "3 מתוך 10: <song> · <what it is doing>"; this is the last part */
export function csvStepText(stage: string | undefined): string {
  const at = (stage || "").lastIndexOf(" · ");
  return at >= 0 ? stage!.slice(at + 3) : "";
}

export interface CsvProgress {
  position: string;
  /** CSS width of the bar: it counts the songs finished before the current one */
  bar: string;
  /** An estimate once a few songs are done (skipped ones are quick, so it is rough) */
  eta: string;
}

export function csvProgress(detail: CsvJobDetail, elapsedSeconds: number): CsvProgress {
  const total = detail.total || 0;
  const index = detail.index || 0;
  const done = Math.max(0, index - 1);
  return {
    position: total ? `שיר ${index} מתוך ${total}` : "מתחיל...",
    bar: total ? `${Math.round((done / total) * 100)}%` : "0",
    eta: done >= 3 ? `נשארו בערך ${formatClock((elapsedSeconds / done) * (total - done))}` : "",
  };
}
