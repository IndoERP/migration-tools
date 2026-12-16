# Original partial allocations

Use one company and one domestic ledger account per packet. The [example](../examples/delivery/original-allocations.json) includes an independent destination read-back. Remove `after` only when preparing a **new** plan. Keep the originals, alias map, target generation and order fixed throughout a run. Never remove evidence of an earlier attempt.

**Check report** and `erp-migration-connect --check-report FILE` validate the packet offline. Each row needs a distinct reference, distinct journal items, a unique debit and credit pair, a source SHA-256, a date, and an explicit null or false `full_reference`. Use decimal strings for fractional amounts. The three amounts must agree exactly and be positive. The expected `endpoints` and captured `bindings` must match, with one unique positive destination ID per item alias.

The Rust connector accepts two operations on `account.partial.reconcile`. Put the packet in the request body and specify the same company on the request.

- `verify-open-allocations` requires a complete read-back. It resolves current aliases and reads each native partial match again.
- `restore-open-allocations` requires a fresh reviewed plan, separate write authorization and the connector's `--allow-write` flag. It sends up to 200 rows at a time and verifies each returned row before the next batch. Each request key binds the plan digest and batch number. An uncertain reply, duplicate ID or read-back mismatch stops the operation. Preserve the attempt and inspect the destination before making any further decision.

Keep the connector response (a private reference-to-ID map) with the operator. Supply the returned IDs in original order plus the independent records for offline verification. An optional `checkpoint` pins the `plan_sha256` and state. An attempted checkpoint can only be resolved with a complete receipt, and a verified checkpoint also needs the same `receipt_sha256`. The destination retains the permanent allocation bindings. The offline checker does not authorize writes.
