"use server";
// The only "logic" in this front-end: pass the user's intent to Keelson and
// show its answer. Whether a move is allowed is decided by the contract.
import { revalidatePath } from "next/cache";
import { keelsonAs, KeelsonError } from "@/lib/keelson";
import { currentToken } from "@/lib/session";

const signedOut: Result = { ok: false, message: "Your sign-in has expired. Reload the page to sign in again." };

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
  const token = await currentToken();
  if (!token) return signedOut;
  try {
    await keelsonAs(token).update("Deal", id, data);
  } catch (e) {
    return refusal(e);
  }
  revalidatePath("/");
  return { ok: true };
}

export async function createDeal(_: Result, form: FormData): Promise<Result> {
  const amount = form.get("amount");
  const token = await currentToken();
  if (!token) return signedOut;
  try {
    await keelsonAs(token).create("Deal", {
      title: text(form.get("title")),
      company: text(form.get("company")),
      amount: amount === "" || amount === null ? undefined : Number(amount),
    });
  } catch (e) {
    return refusal(e);
  }
  revalidatePath("/");
  return { ok: true, message: "Deal added." };
}

/**
 * Create a record of any entity from a form built by <RecordForm>. Values are
 * converted by each field's type in the live contract; whether the record is
 * valid (required fields, email format, unique values, rules) is Keelson's call.
 */
export async function createRecord(_: Result, form: FormData): Promise<Result> {
  const entity = text(form.get("__entity"));
  const token = await currentToken();
  if (!token) return signedOut;
  const k = keelsonAs(token);
  try {
    const fields: Record<string, { type?: string }> = (await k.meta()).entities?.[entity]?.fields ?? {};
    const data: Record<string, unknown> = {};
    for (const [name, def] of Object.entries(fields)) {
      if (def.type === "bool") {
        if (form.has(`${name}__present`)) data[name] = form.get(name) === "on";
        continue;
      }
      const v = text(form.get(name)).trim();
      if (v === "") continue;
      data[name] = def.type === "number" || def.type === "money" ? Number(v) : v;
    }
    await k.create(entity, data);
  } catch (e) {
    return refusal(e);
  }
  revalidatePath("/", "layout");
  return { ok: true, message: `${entity} added.` };
}
