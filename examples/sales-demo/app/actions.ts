"use server";
// The only "logic" in this front-end: pass the user's intent to Keelson and
// show its answer. Whether a move is allowed is decided by the contract.
import { revalidatePath } from "next/cache";
import { keelson, KeelsonError } from "@/lib/keelson";

export type Result = { ok: boolean; message?: string };

/** A form value as text; a file upload (not used here) counts as empty. */
const text = (v: FormDataEntryValue | null) => (typeof v === "string" ? v : "");

const refusal = (e: unknown): Result =>
  e instanceof KeelsonError ? { ok: false, message: e.message } : { ok: false, message: "Keelson could not be reached. Try again." };

export async function moveDeal(_: Result, form: FormData): Promise<Result> {
  const id = text(form.get("id"));
  const data: Record<string, unknown> = { stage: text(form.get("to")) };
  const reason = form.get("lost_reason");
  if (reason !== null) data.lost_reason = text(reason);
  if (form.get("version")) data.version = Number(form.get("version"));
  try {
    await keelson.update("Deal", id, data);
  } catch (e) {
    return refusal(e);
  }
  revalidatePath("/");
  return { ok: true };
}

export async function createDeal(_: Result, form: FormData): Promise<Result> {
  const amount = form.get("amount");
  try {
    await keelson.create("Deal", {
      title: text(form.get("title")),
      company: text(form.get("company")),
      amount: amount === "" || amount === null ? undefined : Number(amount),
      // An API key is not a person, so a contract whose owner defaults to the
      // current user needs one named here (the demo backend's "demo" account).
      ...(process.env.DEMO_OWNER ? { owner: process.env.DEMO_OWNER } : {}),
    });
  } catch (e) {
    return refusal(e);
  }
  revalidatePath("/");
  return { ok: true, message: "Deal added." };
}
