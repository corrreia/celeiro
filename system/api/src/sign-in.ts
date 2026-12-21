// Sign-ins with an email and a password, limited in the API's D1 database so
// that every node counts the same: an email may have PER_CLIENT attempts from
// one client in a window, and PER_EMAIL from all of them, so that one client
// alone can neither guess on for long nor lock the email's owner out.

import { getIPFromHeader } from "@better-auth/core/utils/ip";
import { type Auth, CLIENT_IP_HEADER } from "./auth.ts";
import type { Env } from "./env.ts";

export const SIGN_IN_PATH = "/api/auth/sign-in/email";
export const PER_CLIENT = 10;
export const PER_EMAIL = 50;
export const WINDOW_MS = 15 * 60 * 1000;

/** What Better Auth reads a sign-in from: its endpoint's allowedMediaTypes. */
const JSON_TYPE = "application/json";
const FORM_TYPE = "application/x-www-form-urlencoded";

/**
 * Who a sign-in comes from: the client's address, an IPv6 one by its /64,
 * as Better Auth's own limit counts it. The router always sets it; a call
 * without a valid one came by a service binding, and all such are one
 * client. A Worker calling by a binding can name any address: nothing it
 * sends tells it from the router, so PER_EMAIL is what holds it.
 */
function client(req: Request): string {
  const ip = req.headers.get(CLIENT_IP_HEADER);
  return (ip && getIPFromHeader(ip)) || "binding";
}

/** The email a sign-in is for, read as Better Auth reads it (better-call's getBody): a repeated form field's last value wins. */
async function emailOf(req: Request, type: string): Promise<string | undefined> {
  const body = (type === JSON_TYPE ? await req.json().catch(() => null) : Object.fromEntries(await req.formData())) as { email?: unknown } | null;
  // Better Auth looks the user up by the lowercased email.
  return typeof body?.email === "string" ? body.email.toLowerCase() : undefined;
}

/**
 * Counts an attempt at `email` from `client`, unless a limit refuses it, in
 * one transaction: attempts older than the window go first. Returns null, or
 * the seconds until the limit lets the client in again.
 */
async function attempt(db: D1Database, email: string, client: string, now: number): Promise<number | null> {
  const [, counted, rows] = await db.batch<{ client: string; count: number; since: number }>([
    db.prepare("DELETE FROM celeiro_sign_ins WHERE since <= ?").bind(now - WINDOW_MS),
    db
      .prepare(
        `INSERT INTO celeiro_sign_ins (email, client, count, since)
         SELECT ?1, ?2, 1, ?3
         WHERE coalesce((SELECT count FROM celeiro_sign_ins WHERE email = ?1 AND client = ?2), 0) < ?4
           AND coalesce((SELECT sum(count) FROM celeiro_sign_ins WHERE email = ?1), 0) < ?5
         ON CONFLICT (email, client) DO UPDATE SET count = count + 1
         RETURNING count`,
      )
      .bind(email, client, now, PER_CLIENT, PER_EMAIL),
    db.prepare("SELECT client, count, since FROM celeiro_sign_ins WHERE email = ?").bind(email),
  ]);
  if (counted.results.length) return null;
  const own = rows.results.find((r) => r.client === client);
  // The client's own window, or the email's oldest, whichever is full.
  const since = own && own.count >= PER_CLIENT ? own.since : Math.min(...rows.results.map((r) => r.since));
  return Math.max(1, Math.ceil((since + WINDOW_MS - now) / 1000));
}

/** Better Auth's sign-in, once the limits let it through. One that succeeds forgives its client's attempts. */
export async function signIn(env: Env, auth: Auth, req: Request, now = Date.now()): Promise<Response> {
  const type = (req.headers.get("content-type") ?? "").toLowerCase().split(";")[0].trim();
  if (type !== JSON_TYPE && type !== FORM_TYPE) {
    return Response.json({ code: "UNSUPPORTED_MEDIA_TYPE", message: `send the sign-in as ${JSON_TYPE} or ${FORM_TYPE}` }, { status: 415 });
  }
  const email = await emailOf(req.clone(), type);
  // Without an email Better Auth refuses the body, and checks no password.
  if (email === undefined) return await auth.handler(req);
  const from = client(req);
  const wait = await attempt(env.DB, email, from, now);
  if (wait !== null) {
    return Response.json(
      { code: "TOO_MANY_ATTEMPTS", message: "too many sign-ins for this email: try again later" },
      { status: 429, headers: { "retry-after": String(wait), "x-retry-after": String(wait) } },
    );
  }
  const res = await auth.handler(req);
  if (res.ok) await env.DB.prepare("DELETE FROM celeiro_sign_ins WHERE email = ? AND client = ?").bind(email, from).run();
  return res;
}
