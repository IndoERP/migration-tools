# Verify service orders, later receipts and timesheet deliveries

Choose **Check report** in Studio and open the [purchase example](../examples/delivery/service-history.json), or use the same file from a terminal.

```sh
erp-migration-connect --check-report examples/delivery/service-history.json
```

The example verifies one order, one line and one manual receipt. Removing the entire `after` property checks the initial plan. All checks run offline. They perform no ERP calls, stock movements, invoicing or posting.

## Prepare a private packet

Set `kind` to `service_history`, choose the operation below and include a positive destination `company` and stable `target_generation`. Change the generation after restoring or replacing the database. Resolve all external IDs independently on that destination, in the selected company. Capture a complete `before` snapshot and, to verify a delivery, an independent `after`. Each snapshot needs exactly the requested model and alias lookups in `bindings`.

Use UTC timestamps in `YYYY-MM-DD HH:MM:SS` format, optionally with fractional seconds. Preserve original JSON values, including the order of lists and the spelling of number tokens in archived source evidence. Digests use SHA-256 over compact UTF-8 JSON with sorted object keys. Prefer decimal strings for quantities. Service quantities and hours use checked 128-bit arithmetic with up to 18 fractional places.

### Restore an order

Use `restore_service_order` on one historical sale or purchase. Supply `header`, `lines`, source product types by ID and the mapped destination order, partner, currency and external ID as in the example. Source relations may be positive IDs or ID and label pairs. Every original line must belong to the order and appear once in the header. Include empty arrays for transfers and movements. Only service products and layout lines are supported.

- Sales in `sale` or `done` map to `sale`. Purchases in `purchase` or `done` map to `purchase`. Previously approved purchases now in `draft` or `cancel` retain that state. Only completed orders are locked after restoration. Every historical purchase needs its original approval timestamp.
- Include the target order and all line IDs in both snapshots. A staged order is unlocked, has no invoices or transfers and starts in draft except for a cancelled purchase. A missing receipt must be recorded explicitly as null.
- On purchases, include `qty_received` for every source and destination line. Map each positive original receipt to a distinct verified target line using `target_line_ids`. Its confirmed and manual quantities must agree. The staged order starts at zero. Capture the available receipt fields in `fields`. Manual quantities require `manual_received_count`. When `service_change_ids` is advertised, include all recorded `changes` for the order. The checker replays each line's digest and quantity chain in change ID order while keeping the first receipt's fingerprint stable.

### Advance an existing purchase receipt

Use `advance_service_receipt` with immutable `previous` and `current` source line snapshots. Include the line ID, order, product, unit, company, ordered quantity, display type, movement IDs, manual receipt method, received and manual quantities and `write_date`. Set `product_type` to `service`. Supply `order_ref`, `line_ref`, `order_id`, `line_id`, `receipt_id` and `previous_digest`. Preserve the same dimensions and increase the confirmed quantity at a later timestamp without exceeding the order.

Each snapshot includes the original order `receipt`, the resolved `purchase.order` and `purchase.order.line` bindings, the observed `line`, `fields` including `service_change_ids` and all `changes` for this line only. Each change carries its ID, company, original receipt ID, line ID, source digest in `name`, previous digest, source update time and both quantities. A matching earlier change remains valid after later receipts when the chain and current quantity agree.

### Adopt a timesheet delivery

Use `adopt_source_delivery`. Supply the original `evidence` object and map every `source_time_keys` value to a distinct verified history ID in `history_by_key`. An empty history requires `source_time_count` equal to zero. Include company, project, system, sale line alias and ID, source digest, hours, delivered and invoiced quantities, invoice item IDs and any time-level invoice references.

In each snapshot include the sale line binding, all corresponding `history` rows and the delivery `receipt` or explicit null. The checker compares dimensions, exact hours and original invoice references, then verifies the receipt's quantities and the complete time and invoice item sets. Independently verify posted invoice eligibility and the destination's unit conversion before delivery.

## Maintain checkpoints

Parse the input with `report::parse`, then call `report::service_history::plan`. The returned plan contains the scoped action and evidence body. Order and change actions belong to `trade.history.receipt`. Delivery belongs to `sale.timesheet.history.delivery`. Keep all arguments and fingerprints private. Studio displays aggregate counts only.

`Planned` means no matching receipt has been observed. `Verified` requires a complete read-back. `Existing` means the destination already has the matching receipt. A checkpoint in state `attempted` requires the same `plan_sha256` and a positive read-back. A `verified` checkpoint also needs a matching `receipt_sha256`. Stop on any mismatch or incomplete attempt. The planner cannot authorize writes or retries.
