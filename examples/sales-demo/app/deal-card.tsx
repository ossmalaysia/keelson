"use client";
import { useActionState, useState } from "react";
import { moveDeal, type Result } from "./actions";

export type Move = { name: string; to: string; needsReason: boolean };

export function DealCard(props: Readonly<{ id: string; version: number; title: string; company: string; amount: string; weighted: string; moves: Move[]; owner?: string; margin?: string }>) {
  const [state, action, pending] = useActionState<Result, FormData>(moveDeal, { ok: true });
  const [losing, setLosing] = useState(false);
  return (
    <div className="card">
      <h3>{props.title}</h3>
      <div className="meta">{props.company}</div>
      <div className="amt">{props.amount}</div>
      <div className="meta">Weighted {props.weighted}{props.margin && <> · Margin {props.margin}</>}</div>
      {props.owner && <div className="meta">Owner {props.owner}</div>}
      <div className="moves">
        {props.moves.filter((m) => !m.needsReason).map((m) => (
          <form action={action} key={m.name}>
            <input type="hidden" name="id" value={props.id} />
            <input type="hidden" name="version" value={props.version} />
            <input type="hidden" name="to" value={m.to} />
            <button type="submit" disabled={pending}>Move to {m.to}</button>
          </form>
        ))}
        {props.moves.some((m) => m.needsReason) && !losing && (
          <button type="button" className="danger" onClick={() => setLosing(true)}>Mark lost</button>
        )}
      </div>
      {losing && (
        <form action={action} className="moves">
          <input type="hidden" name="id" value={props.id} />
          <input type="hidden" name="version" value={props.version} />
          <input type="hidden" name="to" value="Lost" />
          <input name="lost_reason" placeholder="Lost reason (try leaving it empty)" aria-label="Lost reason" />
          <button type="submit" className="danger" disabled={pending}>Confirm lost</button>
          <button type="button" onClick={() => setLosing(false)}>Cancel</button>
        </form>
      )}
      {!state.ok && state.message && (
        <div className="refusal" role="alert"><b>Refused by Keelson</b>{state.message}</div>
      )}
    </div>
  );
}
