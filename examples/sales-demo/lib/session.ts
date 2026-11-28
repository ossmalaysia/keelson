// The demo's session: the Keelson tokens of the person who signed in, kept in
// httpOnly cookies on this site. Sign-in itself happens on Keelson's own page
// (OAuth 2.1 with PKCE), so this app never sees a password.
import "server-only";
import { cookies } from "next/headers";
import { redirect } from "next/navigation";
import { keelsonAs, KeelsonError, KEELSON_URL } from "./keelson";

export const CLIENT_ID = process.env.KEELSON_CLIENT_ID ?? "";
export const COOKIE = { access: "kl_at", refresh: "kl_rt", expires: "kl_exp", verifier: "kl_pkce", state: "kl_state" } as const;
export const secure = (url: string) => url.startsWith("https://");

/** The signed-in person's access token, or null. */
export async function currentToken(): Promise<string | null> {
  const jar = await cookies();
  const token = jar.get(COOKIE.access)?.value;
  const expires = Number(jar.get(COOKIE.expires)?.value ?? 0);
  return token && expires > Date.now() / 1000 + 30 ? token : null;
}

/** A Keelson client acting as the signed-in person; sends visitors who are not signed in to /signin. */
export async function session() {
  const token = await currentToken();
  if (token) {
    const k = keelsonAs(token);
    // Keelson may no longer accept the token (revoked, or the account was removed).
    const ok = await k.whoami().then(() => true, (e) => !(e instanceof KeelsonError && e.status === 401));
    if (ok) return k;
    redirect("/auth/expired");
  }
  const jar = await cookies();
  if (jar.get(COOKIE.refresh)?.value) redirect("/auth/refresh");
  redirect("/signin");
}

/** The token response from Keelson, for the route handlers that store it. */
export type Tokens = { access_token: string; refresh_token?: string; expires_in: number };

export async function tokenRequest(fields: Record<string, string>): Promise<Tokens> {
  const res = await fetch(`${KEELSON_URL}/oauth/token`, {
    method: "POST",
    headers: { "Content-Type": "application/x-www-form-urlencoded" },
    body: new URLSearchParams({ client_id: CLIENT_ID, ...fields }),
    cache: "no-store",
  });
  if (!res.ok) throw new Error(`Keelson token endpoint answered ${res.status}`);
  return res.json();
}
