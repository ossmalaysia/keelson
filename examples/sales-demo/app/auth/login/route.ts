// Start sign-in: send the visitor to Keelson's sign-in page with a PKCE challenge.
import { NextResponse, type NextRequest } from "next/server";
import { CLIENT_ID, COOKIE, secure } from "@/lib/session";
import { KEELSON_URL } from "@/lib/keelson";

/** Base64url without padding, as PKCE wants it. */
const b64url = (b: ArrayBuffer | Uint8Array) => {
  let s = btoa(String.fromCodePoint(...new Uint8Array(b))).replaceAll("+", "-").replaceAll("/", "_");
  while (s.endsWith("=")) s = s.slice(0, -1);
  return s;
};

export async function GET(req: NextRequest) {
  const verifier = b64url(crypto.getRandomValues(new Uint8Array(32)));
  const state = b64url(crypto.getRandomValues(new Uint8Array(16)));
  const challenge = b64url(await crypto.subtle.digest("SHA-256", new TextEncoder().encode(verifier)));
  const url = new URL(`${KEELSON_URL}/oauth/authorize`);
  url.search = new URLSearchParams({
    response_type: "code",
    client_id: CLIENT_ID,
    redirect_uri: new URL("/auth/callback", req.url).toString(),
    state,
    code_challenge: challenge,
    code_challenge_method: "S256",
  }).toString();
  const res = NextResponse.redirect(url);
  const opts = { httpOnly: true, secure: secure(req.url), sameSite: "lax" as const, path: "/", maxAge: 600 };
  res.cookies.set(COOKIE.verifier, verifier, opts);
  res.cookies.set(COOKIE.state, state, opts);
  return res;
}
