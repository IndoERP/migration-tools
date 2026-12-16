# Inspect saved migration checkpoints

In a Studio project, choose **ERP delivery → Inspect checkpoint**. Use a trusted, frozen copy of the operator's files. Keep the ledger and the original evidence private. Studio reads committed SQLite data in one read transaction and shows aggregate counts. It never submits records, clears pending work or changes a checkpoint during inspection.

## Choose a SQLite file

- **Receipt ledger**. An incomplete run, missing evidence, pending or rejected receipt, unfinished delivery or mismatched population stops the review. For complete runs Studio recalculates the ordered run digest, checks the values against their checksums, verifies company ownership where recorded and streams referenced archive attachments through SHA-256. A bare ledger does not contain the source identifier needed to regenerate external IDs.
- **Identity maps**. Studio recognizes `links`, `scoped_links`, `history_links`, `scoped_people` and `identity`. Source keys must be unique within the table's model and scope. Scoped links must use a mapped source company. A shared master can have multiple older keys. The signed source keys used for generated records in `links` appear separately in the counts. A mapping count establishes only local consistency.
- **Write audit**. The supported `audit` table records a model, source, stage, company, signature and target. A created record still needs read-back. Held, rejected, pending and created entries keep the review blocked. Studio checks the format of saved signatures. To validate the original inputs, run the corresponding source comparison.
- **Employee directory**. If the ledger contains `employee_link_receipts`, Studio checks the stored links against verified records in the same company and namespace. Each parent chain must end at a root in the same entity. Department managers must have an employee parent receipt. Repeated links, missing endpoints and a manager on a shared department block inspection. A receipt can have a null target when the original relationship was empty.
- **Physical stock returns**. The `physical_return` table binds generated return transfers to target IDs outside the regular run digest. A bare SQLite file lacks the source identifier and independent destination evidence. For a ledger with returns, select the JSON controls described below.

An invoice can have both a verified write receipt and an archive. The two counters show both kinds of evidence. Counts and control sums use each source identity once, after checking that both copies agree. Inspect the project and the original destination separately before any recovery. A verified receipt records an earlier outcome. Destination values may have changed since then.

## Verify population and grouped totals

Save a JSON control file beside the original receipt ledger. Use the original source identifier, non-secret target identity, checkpoint labels and company settings. Copy the `acceptance` object from the saved reconciliation result for those companies. The example uses synthetic values.

```json
{
  "version": 1,
  "ledger": "state.sqlite3",
  "source_id": "pilot",
  "target": {"database": "demo", "url": "http://127.0.0.1:8070"},
  "checkpoint": {"source_snapshot": "snap", "target_generation": "gen"},
  "companies": [
    {"source": 1, "target": 2, "mode": "native", "cutoff": "2024-01-01"}
  ],
  "scale": 2,
  "acceptance": {
    "2/contacts": {"expected": 1, "source": 1, "destination": 1, "groups": []},
    "2/invoices": {
      "expected": 2, "source": 2, "destination": 2,
      "groups": [{
        "by": ["currency"],
        "sum": ["amount"],
        "totals": [{
          "key": ["IDR"], "count": 2,
          "source": {"amount": "45000.00"},
          "destination": {"amount": "45000.00"}
        }]
      }]
    }
  }
}
```

Select the JSON file with **Inspect checkpoint**. Studio resolves only a sibling ledger filename. Include `target.id` when present in the original namespace. Do not include credentials, service headers or a token variable. The file limit is 64 MiB. Duplicate JSON keys and unknown fields stop processing.

The check verifies the source and target binding, cutoff, mode, snapshot and generation for each listed company. It regenerates external identities from source keys, including shared records. For each declared `company/entity`, the expected count, saved source count, saved destination count and number of ledger rows must agree. Use an explicit zero for an expected empty population.

Group keys follow the order of `by` in the original report. Use scalar values in their saved ledger representation, including a single external ID for a relation. An empty `by` checks one grand total. Each group must appear exactly once with its count and both totals for every declared measure. Studio subtracts ledger amounts from expected totals using checked integer arithmetic at the specified scale (0–38 decimal places). Missing measures, nonzero digits beyond the scale and overflow stop the check. Only declared controls are compared. Use [Reconcile](native-delivery.md#operator-sequence) for a fresh target read-back on a native delivery packet.

### Verify generated stock returns

For each company using the [native physical stock profile](../src/erp_migrate/profiles/native-physical-stock.yaml), capture the target picking IDs from an independent reconciliation. Keep these IDs private. Never use destination IDs from another installation or copy unchecked values from the ledger under review.

Add `"physical_returns": {"RET-1": 77, "RET-2": 82}` to the matching object in `companies` when the run includes stock returns. Each key is the original **return transfer** name. Its value is that return's positive picking ID in the original target. Include one entry per transfer, even when it contains several lines or reverses part of a shipment. When using the checkpoint as a prior-delivery guard, include the same map in the bound `legacy` object. Omit this field for runs without returns.

Studio recalculates each return transfer's external ID from the source identity and company. It checks the archived movement lines against the receipts and the reviewed map. A reversal must name an earlier source move with the opposite route, the same product and unit, and enough original quantity per lot to cover all returns. Quantities use checked integers with 18 decimal places. Excess precision and overflow stop the review. A second pass reads the relevant event archive within the same SQLite transaction so line order does not affect the result.

The check validates local bindings and movement evidence. Verify current picking ownership, completion timestamps, links to original moves, backorders, quantities on hand and valuation directly on the destination before resuming physical operations.

## Check a cutover before delivery

Choose **ERP delivery → Check cutover** to check a resolved JSON profile offline. For each selected company, an opening or native ledger must declare one header and one line mapping. The line mapping needs a balance and a reference to that header. Studio also validates the profile's `acceptance.companies` contract. Each company must be selected, each alias active in that mode, and each grouping or sum field mapped exactly once within a control. Relation fields can group values. Only scalar measures can be summed.

Include `cutover.staged` to check actual mapped rows. Use the target company number as the key. Supply every selected company once, with a common decimal scale from 0 through 18 for its rows. Choose enough places for quantities, rates and unit prices. The example keeps the source ledger identifiers separate from reviewed target account numbers.

Studio reads one file up to 64 MiB per check. Preserve complete documents and company controls in the file. A partial selection cannot establish that the full migration balances.

```json
{
  "companies": [{"source": 1, "target": 2, "mode": "opening", "cutoff": "2025-12-31"}],
  "entities": {
    "entries": {"model": "account.move", "modes": ["opening"]},
    "lines": {
      "model": "account.move.line",
      "modes": ["opening"],
      "fields": {
        "move_id/id": {"source": "entry", "ref": "entries"},
        "account_id/.id": "account",
        "balance": "balance"
      }
    }
  },
  "cutover": {
    "roles": {"entries": "opening-ledger", "lines": "opening-ledger"},
    "staged": {
      "2": {
        "scale": 2,
        "rows": {
          "entries": [{"id": "demo.move1", "date": "2025-12-31"}],
          "lines": [
            {"id": "demo.line1", "move_id/id": "demo.move1", "account_id/.id": 4, "balance": "125.00"},
            {"id": "demo.line2", "move_id/id": "demo.move1", "account_id/.id": 8, "balance": "-125.00"}
          ]
        }
      }
    }
  },
  "acceptance": {
    "companies": {
      "2": {"lines": {"count": 2, "groups": [{"by": ["account_id/.id"], "sum": ["balance"]}]}}
    }
  }
}
```

With staged rows the check also verifies declared populations and the presence and type of the controlled fields. Each journal must balance independently with 1–10,000 uniquely identified lines. Unmatched lines, repeated headers and conflicting company assignments stop the check.

For other mapped data, follow the field names in the corresponding built-in profile.

| Profile | Additional evidence | Checks |
| --- | --- | --- |
| [Domestic invoices](../src/erp_migrate/profiles/native-invoices.yaml) | Supply the three mapped arrays, including an empty payment array for unpaid invoices. Preserve each commercial line's unique `id`. Alongside `rows`, provide the target `currency` ID, positive `rounding` step and `taxes` keyed by target tax ID. | Posted invoices, bills and receipts, immediate terms, cutoff, per-line discounted subtotal, percentage VAT, unique single-document payments and outstanding amounts. Each document allows at most 10,000 lines and 10,000 allocations. |
| [Opening stock](../src/erp_migrate/profiles/opening-stock.yaml) | Use reviewed product, unit, location and lot IDs. Map `opening_stock.value_accounts` by target company for inventory value. | Nonnegative counts, unique dimensions, consistent product tracking and units, serial uniqueness across locations and agreement with the opening ledger. |
| [Opening trade](../src/erp_migrate/profiles/opening-trade.yaml) | Include the order evidence alias and target `currency` ID alongside `rows`. | Quantities to fulfil and bill must agree. Open sales must use the company's currency. |
| [Simple catalog](../src/erp_migrate/profiles/odoo-catalog.yaml) | Retain each template's source `id` and include variant evidence when configured. | Each template needs one variant. An archived child may be hidden from the visible variant count. |
| [Employee directory](../src/erp_migrate/profiles/odoo-employees.yaml) | For employees and departments, retain `id` and `parent_id`. Include `manager_id` for departments and `work_email` when available for employees. Use null for an empty relationship. | Company membership, unique source keys, parent cycles, department managers and duplicate work addresses. |
| [Indonesian contracts](native-contracts.md) | Keep the source contract fields and reviewed settings by source company alongside staged contracts. | Compare 16 settings, including eligibility flags, dates, identifiers and exact amounts. |

Each referenced tax entry needs `company_id`, `amount_type` set to `percent`, `amount`, `type_tax_use` set to `sale` or `purchase`, and both `price_include` and `include_base_amount` set to false. Studio rounds the discounted amount and VAT separately at the provided currency step, with ties rounded up.

Only the supplied evidence is checked. Use fresh target reads for record accessibility, tax configuration, location ownership, journal state, payment matching and posted totals. The offline checks do not invoke workflows, issue payments or change stock.

### Directory checks

Resolve `employee_directory` to three aliases for departments, jobs and employees. Each model needs one source key and an explicit company field. Keep parent and department manager columns out of direct field mappings. The original importer links them after creating both endpoints.

Place the deferred relationship values alongside the mapped rows in `cutover.staged`. Reference the retained source keys within the selected company. A relation may use an ID or a pair of ID and label. For mixed departments use `company_id/.id` set to the target company or an empty string for a shared department. Only a company-specific department may identify an employee as its manager.

Studio trims and lowercases work addresses before comparing them within each company. Set `employee_directory.allow_shared_work_emails` to true only if employees intentionally share an address. Even then, check current destination records against their mapped external identities before writing. A local hierarchy check cannot establish whether those identities or live links have changed.

## Record workflow coverage

Track each active business workflow separately. For each company and profile, record the source snapshot, mapping version, QA result, reviewed delivery receipt, recovery or repeat-run result, and independent destination comparison. Keep evidence private. A reference to an archived operator file or a successful offline check alone cannot demonstrate end-to-end coverage.

| Studio action | Evidence it checks | Separate verification |
| --- | --- | --- |
| Inspect checkpoint | Existing ledger integrity, supported identity maps, return bindings and optional saved controls | Current source and destination identities, pending work and completed stock transfers |
| Check cutover | Profile rules and optional mapped rows | Live permissions, current configuration and the results of posting, stock or directory operations |
| [Native delivery](native-delivery.md) | One company's reviewed packet for one supported model | Cross-model business effects, including payment matching, stock movements, payroll and approvals |
| [Check report](native-delivery.md#offline-report-checks) | The supplied financial snapshots | Completeness, identical periods and company scope, and changes since extraction |
