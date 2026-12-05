// Calls to the server that several parts of the page make the same way.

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
