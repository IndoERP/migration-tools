# Original tax items on issued documents

Open [the example](../examples/delivery/issued-tax.json) with **Check report** in [Migration Studio](native-delivery.md), or run the same offline check from the repository root.

```sh
erp-migration-connect --check-report examples/delivery/issued-tax.json
```

The expected result is **Read-back verified · Documents 1 · Tax items 2 · Receipts 1**. The example preserves a charge and a retention on different accounts. Removing the entire `after` property leaves a draft plan. The check never submits a request, contacts a server or writes a checkpoint.

## Capture one document

Use a private file for real records. Resolve all IDs in the destination generation being checked. Keep the company, company currency and document currency separate. Use decimal strings for fractional source amounts. Each original item needs a distinct external reference and a distinct resolved journal item ID. A packet must contain the complete set of 1 to 500 tax items.

Capture the following for `before` and, when available, an independent `after` snapshot.

- Resolve the document and every tax line again in `bindings`. Include only the requested bindings for each model.
- Keep the header identity, legal company, currency, state, commercial document type, complete line list and `issued_tax_items`. Use JSON null for a missing receipt on an untouched draft.
- Include every line once, with its ID, owning document, company and display type. For tax lines, also include the tax, repartition, posting account, currency, signed amounts and analytic fields shown in the example. Represent absent analytic values as null.
- Preserve the full native receipt. The verifier matches items by ID, checks both signed amounts exactly and compares the analytic account and distribution against the ledger.

The Rust planner prepares `action_adopt_issued_tax_items` only for a draft with no receipt and no previous attempt. It passes line references to the action. Destination line IDs serve only to validate identity. An existing receipt on a draft or posted document must match the original evidence. Adoption cannot change posting state, document type, membership or tax analytics. The server remains responsible for access rights, account eligibility and tax configuration.

## Interrupted runs

A private operator may supply a `checkpoint` with `state` set to `attempted` and the original `plan_sha256` from `report::issued_tax::plan`. Recovery requires a matching receipt. A `verified` checkpoint also requires the original `receipt_sha256`. A changed destination generation, mismatched digest or incomplete receipt stops the check. Retain the evidence for review and avoid replaying the write.
