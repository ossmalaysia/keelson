# Kept totals: rollups as a running balance

Status: built (`store: true` on a rollup). This note is the design and the
measurements behind it.

## The problem

A rollup is worked out from every child record each time its parent is read,
written, or checked as the parent of a `part_of` line. That is exact and needs
no upkeep. But its cost grows with the number of children, and some apps have
parents with very many children: a stock ledger (one movement per receipt,
putaway, pick, count or adjustment line), an account's postings, or an
employee's leave over many years.

We measured this with a warehouse contract: one `BinStock` record per product
and bin, with `on_hand` = sum of its `StockMovement.qty`. The run had 31,680
movements, with 11,880 of them on one bin, on the native server with SQLite on
4 cores.

| | Worked out on read | `store: true` |
|---|---|---|
| Open the busy bin | 781 ms | 2 ms |
| List 50 bins | 1,288 ms | 48 ms |
| List 50 products (a total of bin totals) | 1,600 ms | 56 ms |
| Summary: stock by product | 2,494 ms | 60 ms |
| Move 1 unit out of the busy bin (3 writes in one batch) | 828 ms | 48 ms |
| A batch of 198 movements into the busy bin | 0.52 s median, rising to 1.01 s | 0.13 s, flat |

The left column keeps rising as movements are added. The right column stays
flat.

There is a second problem. Stock must never go below zero. An invariant on the
parent (`on_hand >= 0`) works on one server, because writes are made one at a
time there. But the check runs before the write's transaction. So two servers
writing to one PostgreSQL database can both see the last unit and both take
it.

## The design

```yaml
on_hand: { type: number, rollup: { entity: StockMovement, via: bin_stock, op: sum, field: qty, store: true, min: 0, message: "Not enough stock in this bin" } }
```

- **What can be kept.** `op: sum` of a stored `number` or `money` field, and
  `op: count`. A `where` may read only the child's own stored fields, with no
  `today()`/`now()`, links or computed values. Then what a child adds depends
  on that child alone, and only a write to that child can change it. So a
  difference is exact. `min`, `max`, `avg`, `latest` and `earliest` cannot be
  kept by differences (deleting the current maximum needs the others), so the
  contract check refuses them.
- **Storage.** The table is `_rollup_values(entity, id, name, value)`. The
  value is an integer scaled by 10^6, so adding and taking away the same
  amounts always returns to exactly the same total. Floating-point drift
  can't build up.
- **Upkeep.** On every create, update and delete of a child (`write_record`,
  the delete path, batches and automations all go through these), the old and
  new contribution give a delta per parent, applied inside the write's
  transaction. A child that moves to another parent changes both totals.
- **The floor.** Every floor is first checked against the stored value, so on
  the Cloudflare Worker, where a write can't be undone, nothing is written
  when a floor would be crossed. Then each total is changed with
  `INSERT ... ON CONFLICT DO UPDATE SET value = value + delta WHERE value + delta >= min`.
  On PostgreSQL that statement locks the row and re-checks after a concurrent
  commit, so two servers can't both take the last unit. A refusal is
  `422 invariant_failed` with `message`.
- **Reading.** `rollups_at` reads the kept value through the `Loader`, a page
  at a time for lists. A loader that sees a pending write (the `part_of`
  check of the parent's invariants) adds that write's delta. So the parent's
  own rules (`on_hand <= capacity`) still see the total as the write would
  leave it.
- **Building.** When the contract loads, each kept rollup whose definition
  (entity, via, op, field, where) is new or changed is built from the stored
  children, once, and remembered in `_rollup_defs`. A rollup that is no longer
  kept has its values removed. `keelson import` and contract-test `given`
  rows, which load records around the rules, rebuild the kept totals over the
  entities they loaded.

## What stays the same

- Ordinary rollups. `store` is opt-in. Small groups of lines (a quotation's
  lines) should keep the walked rollup, which can use links and computed
  values.
- The parent's invariants. They still run, and read the kept value.
- Surfaces. REST, MCP, views, documents and explain see a kept total exactly
  like any rollup. Nothing new to learn for a front-end or an AI agent.

## Agents

An AI agent posting stock through MCP `batch_records` gets the same refusal a
person gets, with the contract's message. Two agents racing for the last unit
can't both succeed. `describe_app` shows the rollup with `store: true`, so an
agent can tell a balance from a total.

## Not done

- A batch checks the floor at each write, not once at the end as it does for
  invariants. Put the write that adds before the one that takes away.
- An admin "rebuild" button. Today a rebuild happens when the definition
  changes or after an import.
