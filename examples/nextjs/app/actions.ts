"use server";

import { revalidatePath } from "next/cache";
import { redirect } from "next/navigation";
import { keelson, KeelsonError } from "@/lib/keelson";

// The UI never decides whether a move is allowed. It asks Keelson, and shows
// the engine's own message when the answer is no.
export async function moveDeal(formData: FormData) {
  const id = String(formData.get("id"));
  const stage = String(formData.get("stage"));
  const lost_reason = String(formData.get("lost_reason") ?? "");
  try {
    await keelson.update("Deal", id, lost_reason ? { stage, lost_reason } : { stage });
  } catch (e) {
    if (e instanceof KeelsonError) redirect(`/?error=${encodeURIComponent(e.message)}`);
    throw e;
  }
  revalidatePath("/");
  redirect("/");
}
