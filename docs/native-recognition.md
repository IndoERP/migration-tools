# Check original recognition schedules

Select **Check report** in Studio to review a deferred expense or revenue schedule. The planner maps the original amounts and dates to an adoption request and compares the saved ERP evidence. It never contacts the target, adopts a schedule, posts a journal or changes a checkpoint.

## Example

This synthetic schedule began with one posted period and one draft period. The original nominal count is independent of the number of issued journals. The second journal was posted later. The expected result is **Schedules 1 · Periods 2 · Plans 0 · Verified 0 · Existing 1**.

```json
{
  "kind": "issued_recognition",
  "target_company": 8,
  "target_generation": "demo-test-1",
  "schedule": {
    "schedule_ref": "example.schedule", "schedule_id": 3, "state": "open",
    "basis": "-100.00", "remaining": "-60", "nominal_periods": 7,
    "debit_account": 11, "credit_account": 12
  },
  "periods": [
    {"move_ref": "example.first", "move_id": 14, "date": "2024-01-15", "amount": "40", "posted": true},
    {"move_ref": "example.next", "move_id": 15, "date": "2024-04-30", "amount": "60", "posted": false}
  ],
  "origin_items": {"example.line": 16},
  "before": {
    "bindings": {
      "account.recurring.entry": {"example.schedule": 3},
      "account.move": {"example.first": 14, "example.next": 15},
      "account.move.line": {"example.line": 16}
    },
    "entry": {
      "id": 3, "company_id": 8, "currency_id": 4, "journal_id": 13, "state": "done",
      "posted_periods": 2, "last_move_id": 15, "next_date": null,
      "issued_period_ids": [51, 52], "issued_origin_ids": [16],
      "issued_schedule": {
        "schedule": "example.schedule", "original_state": "open", "original_posted": 1,
        "nominal_periods": 7, "signed_basis": "-100", "signed_remaining": "-60.00",
        "issued_debit": 11, "issued_credit": 12,
        "moves": ["example.first", "example.next"], "dates": ["2024-01-15", "2024-04-30"],
        "amounts": ["40.00", "60"], "origins": ["example.line"]
      }
    },
    "periods": [
      {"id": 51, "entry_id": 3, "sequence": 1, "move_id": 14, "date": "2024-01-15", "amount": "40", "original_posted": true},
      {"id": 52, "entry_id": 3, "sequence": 2, "move_id": 15, "date": "2024-04-30", "amount": "60", "original_posted": false}
    ],
    "moves": [
      {"id": 14, "company_id": 8, "currency_id": 4, "journal_id": 13, "date": "2024-01-15", "move_type": "entry", "state": "posted"},
      {"id": 15, "company_id": 8, "currency_id": 4, "journal_id": 13, "date": "2024-04-30", "move_type": "entry", "state": "posted"}
    ]
  }
}
```

## Evidence and checkpoints

- Keep the original company, schedule, periods and origin items together. Supply one to 1,000 strictly increasing dates and up to 1,000 distinct originating journal items. Each period amount must be positive. The total must equal the absolute signed basis. Only the initial consecutive periods may be marked posted. The remaining balance must cover all original drafts and retain the sign of the basis unless zero. Use exact decimal strings with up to 28 fractional digits.
- Capture the full destination entry, period membership and journal records in `before`. Resolve the three model-specific binding maps independently in the selected company and database generation. Keep record IDs positive. Period rows may arrive in any order, but their sequence numbers must be contiguous from one. A closed source schedule requires every period posted. Disabled schedules cannot advance. An open schedule may have since advanced, retaining the original evidence.
- To prepare an unattempted schedule, supply an explicitly empty `issued_schedule` such as null, empty `issued_origin_ids`, `issued_period_ids` and snapshot `periods`, and the original journal states. Include an optional complete `after` snapshot to verify adoption or later progress. Previously recorded periods must retain their original IDs.
- For a batch use the same top-level `kind`, `target_company` and `target_generation` plus a nonempty `schedules` array of complete packets, each with its own evidence and any associated checkpoint. The checker rejects repeated schedule IDs, schedule references or shared moves across schedules.
- Use `report::parse` and `report::recognition::plan` on a single private packet for the action proposal and fingerprints. The optional `checkpoint` uses `state`, `plan_sha256` and, for verified work, `receipt_sha256`. An attempted operation requires a complete read-back. The receipt covers retained evidence, origin IDs and period IDs in original sequence. The live posting cursor may advance independently. An unconfirmed or changed checkpoint stops the check.

Keep packet files and fingerprints outside Git. Confirm that the saved evidence is complete, current, belongs to the selected database generation and includes all prior attempts. This check cannot establish live permissions or verify the journal line content.
