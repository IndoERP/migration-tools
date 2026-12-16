# Check stock completion dates

In Studio, open **Check report** with a private JSON snapshot for one destination company. Use `kind` set to `stock_dates`. Capture all pages for the same selection and compare them with independently collected row counts. Use positive integer IDs throughout.

`expected` holds the source effective value keyed by the mapped destination picking ID. Provide every completed picking, its moves and its executed move lines. Each move and line belongs to exactly one picking. Include every pending transfer's source date in `pending`. Only the current UTC day at day precision passes the pending check.

The following synthetic transfer has no active valuation books or cost distributions.

```json
{
  "kind": "stock_dates",
  "company_id": 2,
  "stock_books": 0,
  "valuation": false,
  "pending": [],
  "counts": {"expected": 1, "pickings": 1, "moves": 1, "move_lines": 1},
  "expected": [{"company_id": 2, "id": 1, "effective": "2025-02-01"}],
  "pickings": [{"company_id": 2, "id": 1, "date_done": "2025-02-01T03:30:00Z", "move_ids": [2], "move_line_ids": [3]}],
  "moves": [{"company_id": 2, "id": 2, "date": "2025-02-01T03:30:00Z", "done_at": "2025-02-01T03:30:00Z"}],
  "move_lines": [{"company_id": 2, "id": 3, "done_at": "2025-02-01T03:30:00Z"}]
}
```

Use an ISO day or a timestamp with seconds, optionally followed by up to six fractional digits and a UTC offset such as `+07:00`. Times without an offset use UTC. A source day requires a matching UTC day. A source timestamp requires the same instant. Every destination completion must include the time.

## Include valuation evidence

Every additional array requires a matching entry in `counts`, even when empty. Each row needs `company_id` and a unique `id` within the array.

- Set `stock_books` to the number of configured stock accounting books for the company, or zero when stock accounting is absent. With any books, supply `allocations` with `move_line_id`, `source_id` and `correction_id`. Original allocations use null or false for `correction_id`. A later correction has its own date and stays outside the comparison.
- For those original allocations, include `sources` with `effective_time`, plus `layers` and `journals` with `source_id` and `effective_time`. A single source must have consistent completion evidence across all its allocations.
- When the valuation module is installed, set `valuation` to true and supply the company's IANA `timezone` and `distributions` with `move_line_id` and `recognition_date`. Convert timestamp evidence to the company calendar day. Day-only evidence retains its original date.

Omit arrays and counts for inactive scopes. The check reads only the snapshot and reports aggregates. Verify permissions, module state, coverage and clock on the live system separately. This check never validates a transfer in the ERP or posts a valuation entry.
