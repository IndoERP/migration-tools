# Check historical payments and bank lines

Use **Check report** in Studio with [bank-history.json](../examples/delivery/bank-history.json) or [payment-history.json](../examples/delivery/payment-history.json). These examples use synthetic data. The same offline checks run in the native connector.

```sh
erp-migration-connect --check-report examples/delivery/bank-history.json
erp-migration-connect --check-report examples/delivery/payment-history.json
```

Build a private packet for one company and one destination generation. Provide 1–200 mapped `originals`, a `before` snapshot and, when available, an independent `after` snapshot. Keep the original order across attempts. Each snapshot must include the exact external identifier bindings for the batch, grouped by model, and the selected destination rows. Include `history_adoption` even when empty. The checks reject duplicate claims, mismatched companies, missing rows, unrelated records and changed receipts.

- `bank_history` checks a signed, nonzero decimal amount, date, currency, partner and explicit reconciliation state for each statement line. Use a string for decimal amounts and null for an absent original partner. An open item requires both liquidity and suspense identities. A cleared item must omit the suspense claim. Existing receipts must still match the requested state.
- `payment_history` checks payment and posted journal identities, the original issued number and any adjustment item. Supply both `payments` and `moves` in each snapshot. A staged payment must be an unlinked draft. A completed one must be paid or reconciled, with the payment and posted journal pointing to each other. Omit the `account.move.line` binding group if there are no adjustments.

For a staged bank line or payment, include an explicit null or false `move_id`. Also supply an explicit null or false `origin_payment_id` on each unclaimed payment journal. An omitted field cannot establish that a link is empty.

## Reading the result

**Plan only** means there are pending items and no final read-back. **Read-back verified** means each selected record now carries the expected receipt. **Existing receipts verified** means the initial snapshot already contained the receipts. A prior receipt must remain identical, including its author and adoption time. Reports return counts only. They never submit a request, retry a write or change a checkpoint.

The Rust functions `report::bank_history::plan` and `report::payment_history::plan` return the private action body and fingerprints for an operator. Store these values outside the repository. An optional `checkpoint` with `state` set to `attempted` must match `plan_sha256` and omit `receipt_sha256`. A `verified` checkpoint must match both hashes. In either case incomplete receipts stop the check. Changing the destination generation, company, original rows, action or bindings invalidates the old plan. Only a separately authorized operator can perform a live adoption.
