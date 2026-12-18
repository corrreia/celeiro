// Cloudflare's API envelope: { success, errors, messages, result }, and
// result_info on lists.

export class ApiError extends Error {
  status: number;
  code: number;
  constructor(status: number, code: number, message: string) {
    super(message);
    this.status = status;
    this.code = code;
  }
}

/** Cloudflare's codes where it has one for the case. */
export const CODE = { auth: 10000, not_found: 10007, bad_request: 10021, conflict: 10040, no_route: 7003, internal: 10013 };

const headers = { "cache-control": "no-store" };

export function ok(result: unknown, status = 200): Response {
  const body: Record<string, unknown> = { success: true, errors: [], messages: [], result };
  if (Array.isArray(result)) body.result_info = { page: 1, per_page: result.length, count: result.length, total_count: result.length };
  return Response.json(body, { status, headers });
}

export function fail(status: number, code: number, message: string): Response {
  return Response.json({ success: false, errors: [{ code, message }], messages: [], result: null }, { status, headers });
}

/** An error from SYS (`SysError`: status and message) or anything else, as a response. */
export function failure(e: unknown): Response {
  if (e instanceof ApiError) return fail(e.status, e.code, e.message);
  // SYS's errors carry `status`, Better Auth's `statusCode`.
  const err = e as { status?: unknown; statusCode?: unknown; message?: unknown };
  const given = typeof err.status === "number" ? err.status : err.statusCode;
  const status = typeof given === "number" && given >= 400 && given < 600 ? given : 500;
  const code = status === 404 ? CODE.not_found : status === 409 ? CODE.conflict : status === 401 || status === 403 ? CODE.auth : status < 500 ? CODE.bad_request : CODE.internal;
  // SYS names its own route in front of the message: not the caller's business.
  const message = (typeof err.message === "string" ? err.message : String(e)).replace(/^SYS [A-Z]+ \S+: /, "");
  return fail(status, code, message);
}

export async function json<T>(req: Request): Promise<T> {
  try {
    return (await req.json()) as T;
  } catch {
    throw new ApiError(400, CODE.bad_request, "expected a JSON body");
  }
}

export const iso = (ms: number) => new Date(ms).toISOString();

/** When a UUIDv7 was made: celeiro's version ids are UUIDv7. */
export function uuidTime(id: string): string | undefined {
  const ms = parseInt(id.replaceAll("-", "").slice(0, 12), 16);
  return /^[0-9a-f]{8}-[0-9a-f]{4}-7/.test(id) && Number.isFinite(ms) ? iso(ms) : undefined;
}
