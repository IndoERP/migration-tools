# Map category-based units in Studio

Select **Check report** and open a private JSON packet with `kind` set to `legacy_units`. The Rust planner reads the supplied catalog, delivery records and destination snapshot. Studio shows counts only. This check makes no network calls or writes.

## Example

The root already exists. The archived fraction still needs to be loaded. Both product references resolve against the proposed tree.

```json
{
  "kind": "legacy_units",
  "operation": "resume",
  "source_id": "example",
  "company": 1,
  "target_generation": "demo-1",
  "units": [
    {"id": 3, "category_id": [9, "Quantity"], "name": "Unit", "active": true, "uom_type": "reference", "factor_inv": "1"},
    {"id": 4, "category_id": 9, "name": "Fraction", "active": false, "uom_type": "smaller", "factor_inv": ".125"}
  ],
  "products": [
    {"id": 8, "uom_id": [4, "Fraction"]},
    {"id": 9, "uom_id": 3}
  ],
  "checkpoint": {
    "source_id": "example",
    "company": 1,
    "target_generation": "demo-1",
    "units": [
      {
        "entity": "units",
        "xid": "__import__.mig_7704adf305e2025615efd39905447a1635501175c98636f30ec448cd06f97c1c",
        "phase": "verified",
        "target_id": 20,
        "checksum": "299eb22afdfc83b143915752d06ac2f1cecf1a9a5f1128cab52b29cebe67bafe"
      }
    ]
  },
  "snapshot": {
    "source_id": "example",
    "company": 1,
    "target_generation": "demo-1",
    "units": [
      {
        "xid": "__import__.mig_7704adf305e2025615efd39905447a1635501175c98636f30ec448cd06f97c1c",
        "id": 20,
        "company_id": false,
        "name": "Unit",
        "active": true,
        "relative_uom_id": false,
        "relative_factor": "1"
      }
    ]
  }
}
```

## Evidence and decisions

Export the complete source unit set, including inactive units, and the product template IDs and unit links in scope. Use positive IDs or source relation pairs. Each category needs a reference with factor one. The lowest reference ID becomes its root. Other references remain distinct children with ratio one. The other accepted types are `bigger` and `smaller`. Use positive decimal strings to preserve the original scale. The exact decimal parser supports 29 integral and 28 fractional places within 100 input bytes.

The private Rust API `report::legacy_units::plan` returns parent-first unit rows with source IDs, target IDs, shared external IDs, staging payloads, checksums and decisions. `Plan::product_xid` supplies the mapped `uom_id/id` for each source template. Roots use the `units` alias. Children use `relative_units` and carry `relative_factor` and `relative_uom_id/id`. The checksum covers the compact, sorted UTF-8 JSON payload with lowercase boolean strings. This profile assumes no writable company column on the shared unit model.

Use the same source identifier, target company and verified database generation throughout. Include only the corresponding unit rows from the checkpoint and the independently resolved destination records. Use empty arrays for a confirmed empty scope. Omitting records can make existing work appear new. Supply null or false for shared ownership and absent root parents. Resolve child parent links to actual destination IDs. For a first pending or rejected delivery without a binding, supply a null target ID.

Operations `dry-run`, `apply` and `resume` simulate the same decision. Matching units are skipped. Missing units can be planned after checking any prior binding. Unconfirmed deliveries without a read-back remain pending and need inspection of the original delivery key. A changed payload or binding, missing loaded or verified record, duplicate identity, unexpected checkpoint row or conflicting destination value stops the check. Use `reconcile` to require every projected unit to match. Product links are projected from the source only. Verify product delivery separately.
