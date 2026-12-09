# Warehouse (WMS) template

A starting point for a mid-size warehouse: one or more warehouses, zones and
bins, stock by bin, receiving, putaway, picking, shipping, cycle counts and
stock adjustments. Pick it in the gallery ("Warehouse") or run
`keelson init --template wms`.

## What is in it

| Area | Entities |
|---|---|
| Layout | Warehouse, Zone, Bin |
| Master data | Product (SKU, barcode, unit cost), Supplier, Customer |
| Stock | BinStock (one per product and bin), StockMovement (the ledger), StockTransfer |
| Inbound | Receipt, ReceiptLine (expected vs received, discrepancies) |
| Outbound | OutboundOrder, OrderLine, PickTask (scan the bin and item to confirm) |
| Control | CycleCount, CountLine (variance), Adjustment (with reason) |

Roles: `receiver`, `picker`, `supervisor`, `manager`, and `ops_bot` for automations.

### How stock works

- **The ledger is the truth.** `StockMovement` is append-only (people can read
  and create, never edit or delete). `BinStock.on_hand` is the sum of its
  movements, `reserved` the open picks, `available` the difference.
- **Stock cannot go negative or be over-allocated**: invariants on BinStock,
  re-checked on every movement.
- **Postings are a single step.** A receipt, putaway, pick, count or adjustment
  posts its movements and makes its move in one `POST /api/v1/batch`; each
  move's guard checks that what was posted matches (e.g. a pick posts exactly
  `-picked_qty`). Once the document is final, its movements are locked.
- **Scans are guards.** A pick needs the scanned bin and barcode to match; a
  putaway needs the destination bin. A scanner that types into the field works.
- **Approvals.** A count is approved by someone other than the counter;
  more than 10 units of variance needs a manager. An adjustment worth more than
  RM 500 needs a manager.
- An approved count stamps the zone's `last_counted` (automation).

## Known limits and the engine changes that lift them

Building this template surfaced these gaps in the engine. Each has its own PR;
the template works today without them.

| Gap | Effect today | Engine change |
|---|---|---|
| Totals are worked out from every movement on each read | A bin with ~12k movements takes ~0.8 s to read | Kept totals: `store: true` on a rollup (PR 78) |
| The built-in screen and inbox make a move as one save | A picker can't confirm a pick, and a supervisor can't approve a count or adjustment, from the built-in screen; it needs a client that sends a batch | `creates:` on a transition (PR 80) |
| An empty sum showed `-0` | Cosmetic | PR 79 |
| Move dialog spacing | Cosmetic | PR 77 |
| A label or sort can't use a link's value | BinStock's label is a number pattern; a pick list can't sort by bin code | Not yet proposed |
| An automation `for_each` can't create lines | Count lines are added by hand or by an agent | Not yet proposed |

### Upgrading once they merge

- On `BinStock.on_hand` and `ReceiptLine.received_qty`, add `store: true`.
- On `StockTransfer.confirm`, `PickTask.confirm`, `CycleCount.post` and
  `Adjustment.post`, replace the "posted matches" guard with `creates:`, e.g.

  ```yaml
  creates:
    - entity: StockMovement
      data: { bin_stock: "bin_stock", qty: "-picked_qty", kind: "'PICK'", pick_task: "id", posted_at: "now()" }
  ```

  and for a count, one movement per line with a variance:

  ```yaml
  creates:
    - entity: StockMovement
      for_each: { entity: CountLine, via: count, where: "variance != 0" }
      data: { bin_stock: "bin_stock", qty: "variance", kind: "'COUNT'", count_line: "id", posted_at: "now()" }
  ```

  Then make `StockMovement.count_line` and `adjustment` `part_of: true` (so they
  lock with their document) and drop the `*_while_submitted` rules.
