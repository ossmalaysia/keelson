import { keelson, type KRecord } from "@/lib/keelson";
import { moveDeal } from "./actions";

type Deal = KRecord & { title: string; stage: string; company: string; amount: number; probability: number; weighted_amount: number };
type Company = KRecord & { name: string };

const rm = (n: number) => "RM " + Math.round(n).toLocaleString("en-MY");

export default async function Pipeline({ searchParams }: { searchParams: Promise<{ error?: string }> }) {
  const { error } = await searchParams;
  const [meta, deals, companies] = await Promise.all([keelson.meta(), keelson.list<Deal>("Deal"), keelson.list<Company>("Company")]);
  // Stages and allowed moves come from the contract, not from this file.
  const lifecycle = meta.entities.Deal.lifecycle;
  const stages: string[] = lifecycle.states;
  const nextStages = (from: string): string[] =>
    lifecycle.transitions.filter((t: { from: string[] }) => t.from.includes(from)).map((t: { to: string }) => t.to);
  const companyName = (id: string) => companies.find((c) => c.id === id)?.name ?? "";

  return (
    <main>
      <h1>{meta.app.title} pipeline</h1>
      {error && <p className="error" role="alert">{error}</p>}
      <div className="board">
        {stages.map((stage) => {
          const inStage = deals.filter((d) => d.stage === stage);
          return (
            <section key={stage} className="column">
              <h2>
                {stage} <span>{inStage.length}</span>
              </h2>
              <p className="total">{rm(inStage.reduce((sum, d) => sum + (d.weighted_amount ?? 0), 0))} weighted</p>
              {inStage.map((d) => (
                <article key={d.id} className="card">
                  <strong>{d.title}</strong>
                  <div className="muted">{companyName(d.company)}</div>
                  <div>
                    {rm(d.amount)} · {d.probability}%
                  </div>
                  <div className="moves">
                    {nextStages(stage).map((to) => (
                      <form key={to} action={moveDeal}>
                        <input type="hidden" name="id" value={d.id} />
                        <input type="hidden" name="stage" value={to} />
                        <button>{to}</button>
                      </form>
                    ))}
                  </div>
                </article>
              ))}
            </section>
          );
        })}
      </div>
    </main>
  );
}
