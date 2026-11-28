"use client";
import { useActionState } from "react";
import { createDeal, type Result } from "./actions";

export function NewDeal({ companies }: Readonly<{ companies: { id: string; name: string }[] }>) {
  const [state, action, pending] = useActionState<Result, FormData>(createDeal, { ok: true });
  return (
    <form action={action} className="panel">
      <div className="form-row">
        <label>Deal name<input name="title" placeholder="e.g. Warehouse rollout" /></label>
        <label>Company<select name="company" defaultValue="">
          <option value="">Choose a company</option>
          {companies.map((c) => <option key={c.id} value={c.id}>{c.name}</option>)}
        </select></label>
        <label>Amount (MYR)<input name="amount" type="number" step="any" placeholder="Try -100" /></label>
        <button type="submit" className="primary" disabled={pending}>Add deal</button>
      </div>
      {!state.ok && state.message && <div className="refusal" role="alert"><b>Refused by Keelson</b>{state.message}</div>}
      {state.ok && state.message && <p className="sub" style={{ margin: "8px 0 0" }}>{state.message}</p>}
    </form>
  );
}
