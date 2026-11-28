import type { KRecord } from "@/lib/keelson";
import { session } from "@/lib/session";
import { DealCard, type Move } from "./deal-card";
import { NewDeal } from "./new-deal";

export const dynamic = "force-dynamic";

type Deal = KRecord & { title: string; stage: string; company: string; amount: number; weighted_amount?: number; margin?: number | null; owner?: string };
type Company = KRecord & { name: string };

const rm = (n: number | undefined) => (n == null ? "-" : "RM " + n.toLocaleString("en-MY", { maximumFractionDigits: 0 }));

export default async function Pipeline() {
  const keelson = await session();
  const [meta, deals, companies] = await Promise.all([keelson.meta(), keelson.list<Deal>("Deal"), keelson.list<Company>("Company")]);
  const life = meta.entities.Deal.lifecycle;
  const names = new Map(companies.map((c) => [c.id, c.name]));
  const movesFrom = (stage: string): Move[] =>
    life.transitions.filter((t: any) => t.from.includes(stage)).map((t: any) => ({ name: t.name, to: t.to, needsReason: Boolean(t.guard) }));
  const open = deals.filter((d) => !life.terminal.includes(d.stage));
  const sum = (xs: Deal[], k: "amount" | "weighted_amount") => xs.reduce((s, d) => s + (d[k] ?? 0), 0);

  return (
    <>
      <h1>Pipeline</h1>
      <p className="sub">Stages, allowed moves and the weighted amount all come from the Keelson contract, and you see only what your role allows. This page holds no business rules.</p>
      <div className="stats">
        <div className="stat"><b>{open.length}</b><span>Open deals</span></div>
        <div className="stat"><b>{rm(sum(open, "amount"))}</b><span>Open pipeline</span></div>
        <div className="stat"><b>{rm(sum(open, "weighted_amount"))}</b><span>Weighted forecast</span></div>
        <div className="stat"><b>{rm(sum(deals.filter((d) => d.stage === "Won"), "amount"))}</b><span>Won</span></div>
      </div>
      <NewDeal companies={companies.map((c) => ({ id: c.id, name: c.name }))} />
      <div className="board">
        {life.states.map((s: string) => {
          const here = deals.filter((d) => d.stage === s);
          return (
            <section className="col" key={s}>
              <h2>{s}<small>{here.length} · {rm(sum(here, "amount"))}</small></h2>
              {here.map((d) => (
                <DealCard key={d.id} id={d.id} version={d.version} title={d.title} company={names.get(d.company) ?? "-"}
                  amount={rm(d.amount)} weighted={rm(d.weighted_amount)} moves={movesFrom(d.stage)}
                  owner={d.owner} margin={"margin" in d && d.margin != null ? rm(d.margin) : undefined} />
              ))}
            </section>
          );
        })}
      </div>
    </>
  );
}
