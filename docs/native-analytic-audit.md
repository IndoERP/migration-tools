# Verify issued analytic facts in Studio

Use **Check report** in [Migration Studio](native-delivery.md) with the [synthetic packet](../examples/delivery/analytic-audit.json). The connector accepts the same file.

```sh
erp-migration-connect --check-report examples/delivery/analytic-audit.json
```

The example reports **Journal items 1 · Analytic observations verified 2**. A single economic amount contributes to two analytic dimensions. The verifier counts that amount once against the journal item, then once for each corresponding dimension. A repeated claim against the same dimension remains ambiguous.

## Prepare a frozen packet

Capture one source company and its reviewed destination company. Keep actual evidence private. Supply these arrays and mappings in the packet.

| Field | Expected content |
| --- | --- |
| `crosswalk.accounts` | Scoped account and root plan mapping shared with analytic projection |
| `crosswalk.journal_items`, `general_accounts`, `partners` | One-to-one pairs of positive numeric source and destination IDs, including historical accounts that differ from the journal account |
| `source` | Posted journal controls and all original observations under each item's `facts` |
| `journals` | Complete set of selected posted destination journal items |
| `facts` | Active, sealed destination economic facts, sorted by increasing ID across the entire capture |
| `dimensions` | All destination dimension memberships for those facts, with the owning fact, company and mapped account |

Use canonical ISO dates and exact signed decimal strings. The accepted range is 28 significant digits with adjusted exponents from −28 through 28. Use null for an absent source partner. Each source observation requires its own positive ID across the packet.

The verifier checks the journal account, posting status, date and balance. Each observation must match exactly one destination membership by axis, amount, quantity, date, description, general account and partner. Mismatched totals, unpaired dimensions, unmatched observations and ambiguous matches fail the check even when another control balances.

## Evidence and limits

Studio and the connector show counts only. The Rust function `report::analytic_audit::audit` returns the private observation pairs, unpaired dimension IDs, signed economic amounts and per-axis differences, along with aggregate counts and a `matched` flag. Reject invalid captures before publishing any result. Retain previous evidence until the complete replacement has passed review.

This offline verifier reads only the supplied capture. It cannot establish that the exporter fetched every page of a live ERP. It never modifies the source, destination or local evidence. The [existing live audit](analytic-audit.md) documents separate project-based collection.
