import "server-only";
import type { FormField } from "@/app/record-form";

/**
 * The fields a person fills in to create a record, read from the live
 * contract: everything except fields Keelson fills in itself (computed values
 * and `default: current_user`). `refOptions` gives the choices for links to
 * other records, by entity name.
 */
export function formFields(meta: any, entity: string, refOptions: Record<string, { id: string; name: string }[]> = {}): FormField[] {
  const fields: Record<string, any> = meta?.entities?.[entity]?.fields ?? {};
  return Object.entries(fields)
    .filter(([, f]) => f.default !== "current_user" && f.type !== "user")
    .map(([name, f]) => ({
      name,
      label: f.label ?? name.replaceAll("_", " ").replace(/^./, (c: string) => c.toUpperCase()),
      type: f.type ?? "text",
      required: Boolean(f.required),
      values: f.values,
      options: f.type === "ref" ? refOptions[f.entity] ?? [] : undefined,
      defaultValue: f.default,
    }));
}
