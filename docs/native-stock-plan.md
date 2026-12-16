# Plan stock work from a saved checkpoint

Select **Check report** in Studio and load a private JSON packet with `kind` set to `stock_plan`. The planner reads one resolved [cutover profile](native-checkpoints.md) with one company, mapped source rows, the relevant checkpoint records and a destination snapshot. It reports counts only. It never contacts an ERP, creates a wizard, reserves inventory, updates a checkpoint or posts a journal.

Use `dry-run`, `apply` or `resume` in `operation` to simulate the remaining work. Use `reconcile` to require that it is complete. Capture the inputs together, after checking live access, company selection, database generation and the checkpoint namespace. Supply all records in the selected scope. A manually omitted record can look like new work.

## Opening count example

This synthetic packet plans one new count. Change `operation` to `reconcile` to see it stop on the outstanding quantity.

```json
{
  "kind": "stock_plan",
  "operation": "resume",
  "source_id": "demo",
  "companies": [{"source": "7", "target": 1, "mode": "opening", "cutoff": "2025-01-01"}],
  "opening_stock": {"entity": "counts", "valuation": "ledger"},
  "entities": {"counts": {"modes": ["opening"], "disposition": "archive"}},
  "cutover": {
    "staged": {
      "1": {
        "scale": 2,
        "rows": {
          "counts": [{"id": "C", "product": 4, "location": 2, "unit": 5, "lot": 6, "tracking": "lot", "quantity": "2.50", "value": "0"}]
        }
      }
    }
  },
  "snapshot": {
    "company_id": 1,
    "published_primary_books": 0,
    "products": [{"id": 4, "company_id": 1, "uom_id": 5, "tracking": "lot", "is_storable": true}],
    "locations": [{"id": 2, "company_id": 1, "usage": "internal"}],
    "lots": [{"id": 6, "company_id": 1, "product_id": 4}],
    "quants": [],
    "counts": []
  }
}
```

Use positive destination IDs in the mapped dimensions. Shared products, locations and lots use `company_id` set to null or false. Provide the product's inventory unit, tracking and storage flag. A scope with a published primary posting book stops. For each existing quant include `company_id`, `product_id`, `location_id`, `lot_id`, `quantity` and `reserved_quantity`. Only unreserved, unpackaged, ownerless quantities are supported. Missing quants represent zero. Use decimal strings with up to 18 fractional digits and the configured cutover scale for staged opening amounts.

In `snapshot.counts`, export the checkpoint fields `company`, `entity`, `xid`, `checksum` and `phase` for this opening entity. Use the original scalar payload in the staged row, adding only the single source key as `id`. The checksum covers the original payload as compact UTF-8 JSON with sorted keys. A matching `counting` record can resume from zero. If its quantity has already arrived, the planner recognizes the completed work. A changed checksum, lost `counted` quantity or unexplained nonzero balance stops the plan. The shared cutover checker verifies serial uniqueness, dedicated ledger accounts and open trade controls when configured.

For the optional singleton catalog, include `simple_catalog` and `simple_catalog_variants` with staged coverage and variant rows. Keep `id`, `template`, `sku`, `barcode` and `active` for each source variant. Map each parent through `snapshot.templates` with `source_id`, `id` and `company_id`. Include archived products, their `product_tmpl_id`, `default_code`, `barcode` and `active` in the product snapshot. Supply checkpoint records in `snapshot.variant_links` with phase `variant_linked` and `target_id`. Changed activation may be planned only for a previously unbound variant. The planner handles company-scoped bindings with one source key.

## Physical movement history

For native mode, replace `opening_stock` with [native_stock](../src/erp_migrate/profiles/native-physical-stock.yaml). Use both archived entities' mapped fields as shown in the profile. Supply opening and closing quantities by product, internal location and lot. Include the shared product, location, lot and quant snapshot from the example. Add the following snapshot fields.

| Field | Required evidence |
| --- | --- |
| `operations` | Each picking type's `id`, `company_id` and `code`. |
| `dates` | A complete [stock date packet](native-stock-dates.md) with all completed records. Keep original date strings in `expected` and supply one date per outstanding transfer in sequence order in `pending`. Include `account_move_id` on distributions. Physical replay stops on linked journal entries. |
| `partial` | Three arrays named `pickings`, `moves` and `move_lines` with any partially created destination records. Supply empty arrays when absent. |
| `physical_returns` | Each generated return's checkpoint `company`, `xid` and `target`. |

For both completed and partial rows include record and company IDs, `location_id` and `location_dest_id`. Report each picking's `state`, `picking_type_id`, `move_ids`, `move_line_ids` and `backorder_ids`. Normal pickings carry `origin` and `xid`. A return carries `return_id` referencing its original picking. Moves and move lines carry `picking_id`, `product_id` and `uom_id`. Include each move's `product_uom_qty` and either its `xid` or generated `origin_returned_move_id`. Include each line's `xid`, `move_id`, `lot_id`, `picked` and `quantity`.

External IDs use the original import convention. Prefix the SHA-256 hex digest of the compact JSON array `[source_id, source_company, alias, [source_key]]` with `__import__.mig_`. The four inputs are strings. Physical aliases are `native_physical_transfer`, `native_physical_move` and `native_physical_line`.

The planner orders transfers by sequence, checks dates and routes, and tracks each return against the remaining quantity of its original move and lot. Completed transfers must form a contiguous prefix. Its computed inventory must equal the target snapshot before planning any outstanding transfer. Pending work is restricted to the current UTC day. A new return requires a generated transfer, while a saved partial return can still need demand or missing details. The complete simulated history must match the independent closing quantities without negative inventory or duplicate serials. Recheck live identities and balances before taking any action.
