import type { NextResponse } from "next/server";
import { COOKIE, type Tokens } from "@/lib/session";

/** Store Keelson's tokens in httpOnly cookies; scripts in the browser cannot read them. */
export function setTokens(res: NextResponse, t: Tokens, secure: boolean) {
  const opts = { httpOnly: true, secure, sameSite: "lax" as const, path: "/" };
  const exp = Math.floor(Date.now() / 1000) + t.expires_in;
  res.cookies.set(COOKIE.access, t.access_token, { ...opts, maxAge: t.expires_in });
  res.cookies.set(COOKIE.expires, String(exp), { ...opts, maxAge: t.expires_in });
  if (t.refresh_token) res.cookies.set(COOKIE.refresh, t.refresh_token, { ...opts, maxAge: 30 * 24 * 3600 });
}

export function clearTokens(res: NextResponse) {
  for (const c of [COOKIE.access, COOKIE.expires, COOKIE.refresh]) res.cookies.delete(c);
}
