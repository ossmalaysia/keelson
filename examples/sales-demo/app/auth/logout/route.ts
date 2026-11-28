import { NextResponse, type NextRequest } from "next/server";
import { clearTokens } from "../tokens";

export async function POST(req: NextRequest) {
  const res = NextResponse.redirect(new URL("/signin", req.url), 303);
  clearTokens(res);
  return res;
}
