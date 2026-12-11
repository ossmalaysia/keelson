# Warehouse (WMS) template

A starting point for a mid-size warehouse: one or more warehouses, zones and
bins, stock by bin, receiving, putaway, picking, shipping, cycle counts and
stock adjustments. Pick it in the gallery ("Warehouse") or run
`keelson init --template wms`.

## Screenshots

Taken on this template with sample data (receiver, picker, supervisor and manager users), for review and demos. Retake them when the template or the screens change.

| | |
|---|---|
| ![Create the admin](screenshots/01-admin-sign-up.png) First sign-in creates the admin | ![Choose the template](screenshots/02-choose-template.png) The gallery offers Warehouse |
| ![Goods receipts](screenshots/03-goods-receipts.png) Goods receipts | ![Goods receipt](screenshots/06-goods-receipt.png) A received GRN with a short line |
| ![GRN PDF](screenshots/07-goods-receipt-pdf.png) The GRN document | ![Stock by bin](screenshots/04-stock-by-bin.png) Stock by bin: on hand, reserved, available |
| ![Product](screenshots/05-product-stock.png) A product with its stock by bin | ![Outbound order](screenshots/08-outbound-order.png) A released order and its pick task |
| ![Pick list on a phone](screenshots/09-phone-pick-list.png) A picker's list on a phone | ![Scan and confirm](screenshots/10-phone-scan-confirm.png) Scan the bin and item, give the quantity |
| ![Approvals](screenshots/11-approvals-inbox.png) A supervisor's approvals inbox | ![Ledger](screenshots/12-stock-ledger.png) The stock movement ledger |
| ![Summaries](screenshots/13-summaries.png) Summaries: stock by product, movements by day | |
| ![Stock by lot, FEFO](screenshots/14-product-lots-fefo.png) A FEFO product: stock by lot and expiry, the next lot to pick | ![Pick list with lots](screenshots/15-pick-list-lots.png) The pick list shows each pick's lot and expiry |

Two things in them change once the engine changes below merge: the location name drops its trailing number (labels through a link), and empty totals show `0`, not `-0`.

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

- **The ledger is the truth.** Floor roles can read movements and post
  receipts, transfers and picks. `BinStock.on_hand` is the sum of its
  movements, `reserved` the open picks, `available` the difference.
- **Stock cannot go negative or be over-allocated**: invariants on BinStock,
  re-checked on every movement.
- **Postings are a single step.** Clients batch receipt, transfer and pick
  movements with their document move. The ledger checks the source document,
  product, bin and quantity that apply to each movement. A supervisor approves
  counts and adjustments with one move from the record or approval inbox.
  The move posts the adjustment or one movement per count line with a
  variance. Clients cannot post either kind directly. Once the document is
  final, its movements are locked.
- **Scans are guards.** A pick needs the scanned bin and barcode to match; a
  putaway needs the destination bin. A scanner that types into the field works.
- **Pick rules by lot.** Each product has a *pick rule*. `ANY` (the default)
  picks from any bin. `FEFO` keeps stock by lot with an expiry date and makes
  picks take the earliest expiry that is still free (food, pharma,
  cosmetics). `FIFO` keeps stock by lot with its received date and picks the
  oldest first (stock that ages without expiring). Receiving must give the
  lot and its date. Picking a later lot while an older one is free needs a
  *reason to skip an older lot*, kept on the pick. Pick lists show the lot
  and expiry, transfers keep lots apart, and lot numbers are searchable for
  recalls.
- **Approvals.** The submit move records who submitted the count or adjustment.
  Someone else approves. More than 10 units of count variance or an adjustment
  worth more than RM 500 needs a manager. Count each stock location once per
  count. Posted adjustments are visible to ledger readers. A floor worker's
  draft or pending adjustments are visible to that worker and supervisors.
- An approved count stamps the zone's `last_counted` (automation).

## Known limits and the engine changes that lift them

Building this template surfaced these gaps in the engine. Each has its own PR;
the template works today without them.

| Gap | Effect today | Engine change |
|---|---|---|
| Totals are worked out from every movement on each read | A bin with ~12k movements takes ~0.8 s to read | Kept totals: `store: true` on a rollup (PR 78) |
| The built-in screen and inbox make a move as one save | Pick and transfer confirmation still needs a client that sends a batch | `creates:` on a transition (PR 80) |
| An empty sum showed `-0` | Cosmetic | PR 79 |
| Move dialog spacing | Cosmetic | PR 77 |
| A label or sort can't use a link's value | BinStock's label is a number pattern; a pick list can't sort by bin code | Sort by a computed value (PR 82), `{link.field}` in labels (PR 83) |
| An automation `for_each` can't create lines | Count lines are added by hand or by an agent | Lines from a `for_each` (PR 84) |
| Scanning on the built-in screen | A scanner's Enter sends the dialog early | `input: barcode` fields (PR 85) |
| Documents can't print codes | Bin labels and pick lists show codes as text | Barcode and QR blocks (PR 86) |
| A date-time field can't default to now | `StockMovement.posted_at` is empty unless the client sends it | `default: now` (PR 87) |
| An automation can't choose which bin to pick from | A supervisor or an agent creates each pick; the FEFO/FIFO rule checks it | `first()` in automations (PR 88) |

### Upgrading once they merge

- On `BinStock.on_hand` and `ReceiptLine.received_qty`, add `store: true`.
- To make `StockTransfer.confirm` or `PickTask.confirm` post from the built-in
  screen, use `creates:` as the two approval moves already do, and move the
  posting check to the created records. For example, a pick can post with

  ```yaml
  creates:
    - entity: StockMovement
      data: { bin_stock: "bin_stock", qty: "-picked_qty", kind: "'PICK'", pick_task: "id", posted_at: "now()" }
  ```

- On `StockMovement.posted_at`, add `default: now` (and drop `posted_at` from
  the `creates:` data above).
- To allocate picks when an order is released, give `BinStock.product` nothing
  new (a `ref` is indexed) and add an automation, e.g. one pick per line from
  the lot to pick first:

  ```yaml
  allocate_line:
    run_as: ops_bot
    when: { entity: OrderLine, created: true }
    if: "first(BinStock, product, product, pick_date, 'available > 0') != null"
    do:
      - create:
          entity: PickTask
          data:
            order: "order"
            order_line: "id"
            bin_stock: "first(BinStock, product, product, pick_date, 'available > 0')"
            qty: "min(qty, first(BinStock, product, product, pick_date, 'available > 0').available)"
  ```

  The automation's role must read every pick (the rollup `reserved` counts
  them all) and the order lines: give `ops_bot` `read, create` on `PickTask`
  and `read` on `OrderLine` and `OutboundOrder`, and split the picker's
  PickTask rule into `read` for all and `update` with its `where`. The
  contract check flags the missing reads.
  For `ANY` products `pick_date` is empty, so any bin with free stock is used.
  A line larger than one lot's free stock gets the rest from a supervisor or
  an agent (or a second automation on the pick).
