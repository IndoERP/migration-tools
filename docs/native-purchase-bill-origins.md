# Review an issued vendor bill and its purchase origins

In Migration Studio, choose **Check report** and open the [synthetic purchase allocation](../examples/delivery/purchase-bill-origins.json). The same example works from the command line.

```sh
erp-migration-connect --check-report examples/delivery/purchase-bill-origins.json
```

The example verifies three items on one bill. The goods and the original section have purchase links. Freight stays independent. The unrelated note remains on the bill. Removing the entire `after` snapshot shows a plan instead of a verified result. Both checks run offline.

## Prepare the private input

- Select one company, currency, database generation and bill. Independently resolve the bill, commercial items and purchase references on that destination. Record only the requested external IDs in each snapshot's `bindings`.
- Supply every product line in `items` with its original qualified external ID, verified target ID and exact quantity. Decimal fractions must be strings. A linked product needs a positive quantity, `purchase_ref` and `purchase_id`. Omit both purchase fields for independent items. Identify each purchase line only once and include at least one link. Include a section or note in the allocation only if it has an original purchase line and zero quantity.
- Capture all document lines, including taxes, payment terms and unrelated layout lines. Preserve both sets of line IDs and the total. On each allocated line, capture the purchase source ID or an explicit null or false. The checker rejects conflicting or partial links, a change in owner or currency, missing products and any difference in quantities.
- For an existing posted bill without an installment request, the plan proposes adoption only. For a draft, supply the original `due` and the complete [issued installment schedule](native-installments.md), including its settlement aliases in the same line bindings. The planner checks both together and proposes one atomic action. A posted read-back needs the purchase links, term amounts, maturities and installment receipt.

## Resume safely

Use `report::parse` to reject duplicate JSON keys and `report::purchase_bill_origins::plan` to obtain the scoped action and fingerprints. Keep all request and receipt data private. An unchanged posted allocation returns `Existing`. A new complete read-back returns `Verified`. An unattempted packet with no links returns `Planned`.

A checkpoint in state `attempted` must carry the matching `plan_sha256` and a complete read-back must be available before proceeding. State `verified` also requires the matching `receipt_sha256`. Any other state, inconsistent membership, changed generation or missing read-back stops the check.

The offline planner does not post, create purchase links or authorize a retry. Before separately approved delivery, check the destination's permissions, order, product, unit, billable quantity and inventory constraints. Reconcile received and billed quantities per purchase line separately.
