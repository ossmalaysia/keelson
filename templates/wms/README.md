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

- **The ledger is the truth.** Floor roles can read movements. `BinStock.on_hand`
  is the kept sum of its movements, `reserved` counts units on open picks,
  and `available` is the difference. The kept balance has a floor of zero,
  and BinStock checks that enough stock remains for open picks.
- **Transfers and picks post on confirmation.** Confirm a transfer with a
  single status change to `DONE` and the destination scan. That save posts
  both legs together. Confirm a pick with a single status change to `PICKED`,
  the scans, the picked quantity and a reason if short. That save posts the
  actual picked quantity and releases the reservation. The built-in screen
  and REST use the same moves. Only confirmation can post these movements.
- **Receiving is line by line.** Add the expected lines, then select **Start
  receiving**. While the receipt is `RECEIVING`, post a positive `RECEIPT`
  movement for each quantity received against its line. The line allows up
  to 10% over the expected quantity. Select **Complete receipt** once done
  and give a reason for any shortage. Only an untouched expected receipt can
  be cancelled.
- **Approval moves post counts and adjustments.** A supervisor approves
  with one move from the record or approval inbox. The move posts the
  adjustment or one movement per count line with a variance. Movements are
  locked when their source document is final.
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

## Known limits and available engine features

These limits apply to the template as shipped. The engine features in the last
column are available for further customization.

| Limit | Effect | Engine feature |
|---|---|---|
| Receipt-line totals are calculated on read | Reading a line sums its receipt movements | `store: true` on a rollup (PR 78) |
| Confirmation and approval require a native server | These moves need a database transaction to save the document and its movements together | `creates:` on a transition (PR 80) |
| BinStock uses a numbered label and picks sort by number | The bin code appears separately | Sort by a computed value (PR 82), `{link.field}` in labels (PR 83) |
| Count lines are added by hand or by an agent | Planning a count creates its header | Lines from a `for_each` (PR 84) |
| Scan fields use ordinary text inputs | A scanner configured to send Enter can submit a dialog early | `input: barcode` fields (PR 85) |
| Documents show codes as text | Bin labels and pick lists need a layout change to print scannable codes | Barcode and QR blocks (PR 86) |
| Receipt movement timestamps are client-supplied | `posted_at` is empty if the receiving client omits it | `default: now` (PR 87) |
| Picks are allocated by a supervisor or an agent | The FEFO/FIFO rule checks the chosen lot | `first()` in automations (PR 88) |

### Upgrading an existing WMS workspace

- Replace client batches that hand-post transfer or pick movements with the
  confirmation status change and its inputs. The server creates the movements.
- Review open transfers and picks with existing movements before upgrading.
  With this contract, both confirmation and cancellation refuse those records.
  A previously posted expected receipt can move to `RECEIVING` and complete
  through the usual workflow.
- The kept `BinStock.on_hand` balance is initialized from the existing ledger
  when the contract is loaded. Existing final documents and ledger entries
  retain their history.

### Optional customizations

- On `ReceiptLine.received_qty`, add `store: true` to keep the line total.
- On `StockMovement.posted_at`, add `default: now` to timestamp receipt
  movements when the client omits it.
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
