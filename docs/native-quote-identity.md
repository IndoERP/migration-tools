# Verify a staged service quotation

Use **Check report** in [Migration Studio](native-delivery.md) to compare one expected quotation with saved evidence from the destination. Keep each JSON file private. This check works offline and returns counts. It cannot request an export, assign an external ID, create a quotation or authorize delivery.

## Example

This synthetic quotation has its original external ID. The line order and UTC timestamp formatting differ between snapshots.

```json
{
  "kind": "quote_identity",
  "company": 3,
  "order": 7,
  "scale": 2,
  "imported": "__import__.source7",
  "bindings": {"__import__.source7": 7},
  "expected": {
    "name": "Quote A",
    "company_id": 3,
    "partner_id": 4,
    "partner_invoice_id": 4,
    "currency_id": 5,
    "date_order": "2025-01-01 00:00:00",
    "amount_total": "8.00",
    "order_line": [9, 10],
    "state": "draft",
    "locked": false
  },
  "stored": {
    "id": 7,
    "name": "Quote A",
    "company_id": 3,
    "partner_id": 4,
    "partner_invoice_id": 4,
    "currency_id": 5,
    "date_order": "2025-01-01T00:00:00Z",
    "amount_total": 8,
    "order_line": [10, 9],
    "state": "draft",
    "locked": false
  }
}
```

Use destination IDs throughout. Supply exactly the ten fields shown in `expected`. Read those fields and the local order ID for `stored` in the selected company. The order must be an unlocked draft or a locked sale. Line membership must be nonempty, unique and identical. Individual line amounts and descriptions are outside this check.

Use positive integer IDs, UTC dates with seconds and a currency scale from 0 to 38. Totals must fit signed 128-bit minor units at that scale without rounding. Prefer decimal strings to preserve all digits.

## Evidence for the external ID

Save the complete resolution of the original `imported` identifier and any required fallback identifier in `bindings`, omitting unresolved names. Resolve each identifier independently for the same company and sales order model. Exactly one identifier must resolve to the specified order. An original identity bound to another order stops the check.

- If the original identifier resolves, omit `exports` and `export_data`.
- Otherwise, save the export identity search for this order as `exports`. Retain enough rows to detect ambiguity. For one result such as `[{"name":"quote7"}]`, provide `{"__export__.quote7":7}` in `bindings` and omit `export_data`.
- If that search returned no rows, provide `exports` as `[]`. For a previously authorized export, supply the saved response as `export_data`, for example `{"datas":[["__export__.quote7","7"]]}`. The row must match the independently resolved identifier and order ID.

Missing or ambiguous evidence stops the check. Refresh the destination data before any later action. The offline check cannot establish whether the saved lookups are complete or still current.
