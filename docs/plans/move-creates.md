# Moves that make records (`creates:`)

## The gap

Building a warehouse app on Keelson (receiving, putaway, picking, cycle counts,
adjustments) showed one pattern everywhere: a move must leave a record behind.

- A picker confirms a pick: a stock movement of `-picked_qty` must be posted.
- A putaway is done: two movements (out of the dock, into the shelf).
- A supervisor approves a count: one movement per line with a variance.
- A manager approves an adjustment: one movement.

Until now the only way was a batch: the client posts the movement(s) and makes
the move in one `POST /api/v1/batch`, with a guard checking the posted total.
That works for an agent or a custom client, but **the built-in screen and the
approval inbox make a move as one save**. A picker on the stock screen, or a
supervisor approving from the inbox, simply could not make the move: the guard
refused it because nothing was posted. Every client also had to know the
posting recipe, so the rule lived outside the contract.

## The change

A transition can declare the records it makes:

```yaml
- name: confirm
  from: [OPEN]
  to: PICKED
  inputs: [scanned_bin, scanned_item, picked_qty]
  guard: "scanned_bin == bin_stock.bin.code && picked_qty > 0"
  creates:
    - entity: StockMovement
      data: { bin_stock: "bin_stock", qty: "-picked_qty", kind: "'PICK'", pick_task: "id", posted_at: "now()" }

- name: post                      # on CycleCount
  from: [SUBMITTED]
  to: POSTED
  approval: { ... }
  creates:
    - entity: StockMovement
      for_each: { entity: CountLine, via: count, where: "variance != 0" }
      data: { bin_stock: "bin_stock", qty: "variance", kind: "'COUNT'", count_line: "id" }
```

Rules:

- **One save, all or nothing.** The records are made in the move's transaction,
  after the moving record is stored in its new state, so their rules see it as
  moved (a confirmed pick no longer reserves stock). A refused record refuses the
  move, with that record's message: "the move confirm could not make its
  StockMovement: … Not enough stock in this bin".
- **Ordinary creates.** Each goes through the normal create pipeline as the person
  making the move: access, defaults, numbering, invariants of the record and its
  `part_of` parents, kept totals and their floors, automations. Nothing new to trust.
- **Locks.** The moving record's own lock does not stop the records its move makes,
  so a movement can be `part_of` the count or pick and be locked once it is final
  (a second, manual posting is refused). Every other lock still applies.
- **No leaks.** An expression that reads a value the person may not see (a hidden
  field, or one through a link they cannot follow) is refused with `403`.
- **Bounded.** `for_each` makes at most 200 records per entry.
- **Where.** Moves from an existing record only. On the Cloudflare Worker, where a
  save cannot be undone part way, the move is refused (`409 creates_unavailable`);
  a batch still works there.
- The contract check reports a wrong entity, an unknown field, an expression that
  does not parse or names an unknown field, and a `via` that does not point back.

## Agent operability

This makes the contract, not the client, own the posting rule:

- An agent makes the same one-call move a person makes on the screen
  (`PATCH status: PICKED` with the inputs, or MCP `update_record`), with no
  recipe to learn and no way to post the wrong amount.
- The inbox and approval tools work for approvals that post (cycle counts,
  adjustments) with no special client code.
- `/api/v1/meta` already lists each move's inputs, so a form or agent knows what
  to ask for; the records it makes follow from the contract.
- Batches still work for anything bespoke.

## Results on the warehouse template

Run end to end on the native server, every move by one PATCH:

| Move | Result |
|---|---|
| Putaway of more than the dock holds | refused, nothing kept, transfer still OPEN |
| Putaway of 40 | dock 10, shelf 40 |
| Pick with a wrong bin scan | refused by the guard |
| Pick confirmed (as the screen does) | movement `-30` posted, by the picker |
| Extra movement on a picked task | `409`, locked |
| Count approved from the inbox | one movement per line with a variance |
| Adjustment approved | movement posted; extra movement refused |

## Not in this change

- Updating other records on a move (`creates` only makes new ones); automations
  cover follow-ups such as stamping `last_counted`.
- Making records on create (a record's first save); a move on the new record does it.
