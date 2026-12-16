# Payroll control review

In Studio, open **ERP delivery** and choose **Check report**. Use the [synthetic projection](../examples/delivery/payroll-audit.json) to test the same check as the native connector.

```sh
erp-migration-connect --check-report examples/delivery/payroll-audit.json
```

Keep projections private. Supply one company, a cutoff date, projected slips, their details and references. Each slip includes a source evidence object or its JSON encoding. Retain the complete original line, input and worked-day identity lists. Use exact decimal strings for money. The validator checks identity, scope, dates, duplicates, orphans and complete membership. When source headers include identifiers, company, state or end date, they must agree with the projection.

Only final slips in the done and paid states contribute candidates. The native audit groups lines by slip once. For each structure it retains a rule, code and sign only when the rule occurs exactly once per final slip and matches the corresponding gross, net or withheld header on **every** such slip. A missing header, a slip with no lines or an entirely zero control cannot justify a mapping. An optional checkpoint binds the input projection to the private audit result.

The GUI displays counts. The Rust library function `report::payroll_audit::audit` returns the candidate sets for private review. The check does not execute formulas, assign policy, recalculate payroll or post journal entries.
