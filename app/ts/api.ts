// Calls to the server that several parts of the page make the same way.
import type { JobStatus } from "./types.ts";

/** The `detail` the server gives for a failed call, or `fallback` */
export async function errorDetail(res: Response, fallback: string): Promise<string> {
  const body: { detail?: string } = await res.json().catch(() => ({}));
  return body.detail || fallback;
}

/** A request with a JSON body */
export function sendJson(url: string, method: "POST" | "PUT", body: unknown, signal?: AbortSignal): Promise<Response> {
  return fetch(url, { method, headers: { "Content-Type": "application/json" }, body: JSON.stringify(body), signal });
}

/** Waits (the page's polling loops use it) */
export function sleep(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

export interface PollJobOptions {
  intervalMs?: number;
  errorFallback?: string;
  resultErrorFallback?: string;
  onStatus?: (status: JobStatus) => void;
}

/** Polls `/api/jobs/<jobId>` until `"done"` (returning the `/result` Response) or throws on `"failed"` / HTTP error. */
export async function pollJob(jobId: string, options: PollJobOptions = {}): Promise<Response> {
  const { intervalMs = 900, errorFallback = "המשימה נכשלה", resultErrorFallback = "לא ניתן לקרוא את התוצאה", onStatus } = options;
  const encoded = encodeURIComponent(jobId);
  for (;;) {
    const res = await fetch(`/api/jobs/${encoded}`);
    if (!res.ok) throw new Error(await errorDetail(res, errorFallback));
    const status: JobStatus = await res.json();
    if (status.state === "failed") throw new Error(status.error || errorFallback);
    onStatus?.(status);
    if (status.state === "done") {
      const resultRes = await fetch(`/api/jobs/${encoded}/result`);
      if (!resultRes.ok) throw new Error(await errorDetail(resultRes, resultErrorFallback));
      return resultRes;
    }
    await sleep(intervalMs);
  }
}

/** Requests best-effort cancellation of a running background job on the server. */
export async function cancelJob(jobId: string): Promise<void> {
  try {
    await fetch(`/api/jobs/${encodeURIComponent(jobId)}/cancel`, { method: "POST" });
  } catch {
    // Poll loop observes the final state
  }
}
