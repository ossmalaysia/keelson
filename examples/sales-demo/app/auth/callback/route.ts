// Keelson sends the visitor back here with a one-time code; trade it for tokens.
import { NextResponse, type NextRequest } from "next/server";
import { COOKIE, secure, tokenRequest } from "@/lib/session";
import { setTokens } from "../tokens";

export async function GET(req: NextRequest) {
  const code = req.nextUrl.searchParams.get("code");
  const state = req.nextUrl.searchParams.get("state");
  const verifier = req.cookies.get(COOKIE.verifier)?.value;
  if (!code || !verifier || state !== req.cookies.get(COOKIE.state)?.value) {
    return NextResponse.redirect(new URL("/signin?error=1", req.url));
  }
  try {
    const t = await tokenRequest({
      grant_type: "authorization_code",
      code,
      code_verifier: verifier,
      redirect_uri: new URL("/auth/callback", req.url).toString(),
    });
    const res = NextResponse.redirect(new URL("/", req.url));
    setTokens(res, t, secure(req.url));
    res.cookies.delete(COOKIE.verifier);
    res.cookies.delete(COOKIE.state);
    return res;
  } catch {
    return NextResponse.redirect(new URL("/signin?error=1", req.url));
  }
}
