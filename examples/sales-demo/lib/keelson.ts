// Server-side client for a Keelson backend. Import only from server components,
// server actions and route handlers: the API key must never reach the browser,
// and Keelson refuses browser requests from other origins anyway.
import "server-only";

const URL = process.env.KEELSON_URL ?? "http://localhost:8080";
const KEY = process.env.KEELSON_API_KEY; // not needed against `keelson dev`

/** An error the Keelson engine returned: a rule, lifecycle or validation refusal. */
export class KeelsonError extends Error {
  constructor(
    public status: number,
    public code: string,
    message: string,
    public field: string | null,
  ) {
    super(message);
  }
}

async function call<T>(method: string, path: string, body?: unknown): Promise<T> {
  const res = await fetch(`${URL}/api/v1${path}`, {
    method,
    cache: "no-store",
    headers: {
      "Content-Type": "application/json",
      ...(KEY ? { Authorization: `Bearer ${KEY}` } : {}),
    },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  const json = await res.json().catch(() => null);
  if (!res.ok) {
    const e = json?.error ?? {};
    throw new KeelsonError(res.status, e.code ?? "error", e.message ?? res.statusText, e.field ?? null);
  }
  return json as T;
}

export type KRecord = { id: string; version: number; created_at: string; updated_at: string };

export const keelson = {
  list: <T extends KRecord>(entity: string) => call<{ items: T[] }>("GET", `/records/${entity}`).then((r) => r.items),
  get: <T extends KRecord>(entity: string, id: string) => call<T>("GET", `/records/${entity}/${id}`),
  create: <T extends KRecord>(entity: string, data: object) => call<T>("POST", `/records/${entity}`, data),
  update: <T extends KRecord>(entity: string, id: string, data: object) => call<T>("PATCH", `/records/${entity}/${id}`, data),
  remove: (entity: string, id: string) => call<unknown>("DELETE", `/records/${entity}/${id}`),
  explain: (entity: string, id: string) => call<unknown>("GET", `/explain/${entity}/${id}`),
  /** The live contract: entities, fields, enum values, lifecycle. */
  meta: () => call<any>("GET", "/meta"),
};
