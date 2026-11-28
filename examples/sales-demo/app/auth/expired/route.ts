// Keelson no longer accepts the stored token: forget it and sign in again.
import { NextResponse, type NextRequest } from "next/server";
import { clearTokens } from "../tokens";

export async function GET(req: NextRequest) {
  const res = NextResponse.redirect(new URL("/signin", req.url));
  clearTokens(res);
  return res;
}
