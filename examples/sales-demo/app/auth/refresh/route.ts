// The access token lasts an hour; swap the refresh token for a new one.
import { NextResponse, type NextRequest } from "next/server";
import { COOKIE, secure, tokenRequest } from "@/lib/session";
import { clearTokens, setTokens } from "../tokens";

export async function GET(req: NextRequest) {
  const refresh = req.cookies.get(COOKIE.refresh)?.value;
  try {
    if (!refresh) throw new Error("no refresh token");
    const t = await tokenRequest({ grant_type: "refresh_token", refresh_token: refresh });
    const res = NextResponse.redirect(new URL("/", req.url));
    setTokens(res, t, secure(req.url));
    return res;
  } catch {
    const res = NextResponse.redirect(new URL("/signin", req.url));
    clearTokens(res);
    return res;
  }
}
