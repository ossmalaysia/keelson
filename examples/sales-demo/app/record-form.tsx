"use client";
// A form built from the Keelson contract: one input per field, chosen by the
// field's type. Add a field to the contract and it appears here, with no
// change to this app.
import { useActionState } from "react";
import { createRecord, type Result } from "./actions";

export type FormField = {
  name: string;
  label: string;
  type: string;
  required: boolean;
  values?: string[];
  options?: { id: string; name: string }[];
  defaultValue?: unknown;
};

const INPUT_TYPE: Record<string, string> = { email: "email", phone: "tel", url: "url", date: "date", number: "number", money: "number" };
const PLACEHOLDER: Record<string, string> = { email: "name@example.com", phone: "+60 12-345 6789", url: "https://" };

export function RecordForm({ entity, fields }: Readonly<{ entity: string; fields: FormField[] }>) {
  const [state, action, pending] = useActionState<Result, FormData>(createRecord, { ok: true });
  return (
    <form action={action} className="panel record-form" key={state.ok && state.message ? state.message + Date.now() : "form"}>
      <input type="hidden" name="__entity" value={entity} />
      <div className="fields">
        {fields.map((f) => {
          const label = f.label + (f.required ? " *" : "");
          if (f.type === "enum")
            return (
              <label key={f.name}>{label}
                <select name={f.name} defaultValue={String(f.defaultValue ?? "")}>
                  {!f.defaultValue && <option value="">Choose</option>}
                  {(f.values ?? []).map((v) => <option key={v} value={v}>{v}</option>)}
                </select>
              </label>
            );
          if (f.type === "ref")
            return (
              <label key={f.name}>{label}
                <select name={f.name} defaultValue="">
                  <option value="">Choose</option>
                  {(f.options ?? []).map((o) => <option key={o.id} value={o.id}>{o.name}</option>)}
                </select>
              </label>
            );
          if (f.type === "bool")
            return (
              <label key={f.name} className="check">
                <input type="hidden" name={`${f.name}__present`} value="1" />
                <input type="checkbox" name={f.name} defaultChecked={Boolean(f.defaultValue)} /> {f.label}
              </label>
            );
          return (
            <label key={f.name}>{label}
              <input name={f.name} type={INPUT_TYPE[f.type] ?? "text"} step={f.type === "money" || f.type === "number" ? "any" : undefined}
                placeholder={PLACEHOLDER[f.type] ?? ""} />
            </label>
          );
        })}
      </div>
      <div className="form-foot">
        <button type="submit" className="primary" disabled={pending} formNoValidate>Add {entity.toLowerCase()}</button>
        {state.ok && state.message && <span className="sub" style={{ margin: 0 }}>{state.message}</span>}
      </div>
      {!state.ok && state.message && <div className="refusal" role="alert"><b>Refused by Keelson</b>{state.message}</div>}
    </form>
  );
}
