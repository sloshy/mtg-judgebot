// One read of a JSON endpoint, for the public and the admin clients: the
// value, or a thrown `LoadError` that the nearest boundary shows
// (LoadBoundary.tsx).

/** A read that failed. It carries what the failure is and not its words, so
 * what is shown follows the page's language. */
export class LoadError extends Error {
  override readonly name = "LoadError";
  constructor(
    /** The HTTP status; 0 when the server did not answer at all. */
    readonly status: number,
    /** What the server said about it, in the language it was asked in. */
    readonly said: string | null,
  ) {
    super(said ?? (status === 0 ? "no answer" : `HTTP ${status}`));
  }
}

/** What `body` says as a refusal: its `message`, when it has one. */
export function saidBy(body: unknown): string | null {
  return typeof body === "object" &&
    body !== null &&
    typeof (body as { message?: unknown }).message === "string"
    ? (body as { message: string }).message
    : null;
}

/** GET `path`, checked by `valid`. */
export async function readJson<T>(
  path: string,
  valid: (v: unknown) => v is T,
  init?: RequestInit,
): Promise<T> {
  let res: Response;
  try {
    res = await fetch(path, init);
  } catch {
    throw new LoadError(0, null);
  }
  const body: unknown = await res.json().catch(() => null);
  if (res.ok && valid(body)) return body;
  throw new LoadError(res.status, saidBy(body));
}
