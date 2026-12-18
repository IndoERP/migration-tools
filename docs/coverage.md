# Release verification

These checks used synthetic source data and a real PostgreSQL-backed ERPForAll server at revision `24aa919d`. Every domain has a reproducible integration entry point. Each result applies to the stated inputs, company setup and workflows.

| Domain | Observed target outcome | Reproduce |
| --- | --- | --- |
| Sales | Confirmed sales order, 4 operative lines, total 162, one delivery and zero historical invoices regenerated. Outstanding physical and billing obligations reconciled by source line. | [Trade integration](../tests/test_trade_live.py) |
| Purchase | Confirmed purchase order, 4 operative lines, total 162, one receipt and zero historical bills regenerated. Remaining quantities checked after resume. | [Trade integration](../tests/test_trade_live.py) |
| Inventory | Two single-variant Odoo 16-shaped templates remained stockable with SKU, barcode, unit and their respective lot/serial tracking. Opening stock produced 3 lot-tracked units and 1 serialized unit, total opening stock value 30. Two stock moves remained after resume. A current-day receipt of 8, shipment of 5 and partial return of 2 leave 5 in the tracked location. Its return links to the original. A synthetic transfer in January and shipment in February are refused before stock changes because the normal validation clock cannot backdate completion. | [Opening stock and product integration](../scripts/verify_finance_inventory.py) · [Native physical stock integration](../tests/test_trade_native_stock_live.py) |
| Accounting | A 100 invoice less 40 payment and an 80 bill less 20 payment produced one opening receivable 60 and one opening payable 60. Both Aged Receivable and Aged Payable **report providers** returned 60 for the test partner. A different company replayed one native journal with a different cutoff. Exactly two journal entries remained after resume. | [Two-company finance integration](../scripts/verify_finance_inventory.py) |
| Accounting, native VAT and payments | A taxable invoice of 100 plus 11 VAT, partially paid 40, retained open AR 71. A vendor bill of 80 plus 8.80 VAT, partially paid 20, retained open AP 68.80. The two documents and the two payment journal entries remained balanced and each allocation was traced to the originating document. Dropping the successful first payment reply and resuming produced exactly the same two payments. | [Native document and payment integration](../scripts/verify_native_invoices.py) |
| Employee | Four employees across two companies, including one archived employee, three departments, three jobs and six organization links. The repeated run loaded zero additional records. | [Employee integration](../tests/test_hr_live.py) · [Employee guide](employee.md) |

## Source evidence

The offline checkpoint brief, frozen-scope refusal, original-file verify-only path and recovery after a lost bind response are covered by synthetic CLI/engine and transport tests in `tests/test_engine.py` and `tests/test_original_files.py`. These checks do not certify a new source edition or target release.

- The closed sale origin adapter (`erp_migrate.closed_sale_origins`) is covered by synthetic tests with a simulated `trade.history.receipt` target. The synthetic scenario matches the native contract test `closed_sale_history` in `crates/erp-suite-sale/tests/invoice_salesperson/closed_sale_history.rs` (sibling native tree, commits `bcc836d1` and `259e8b63`): two lines, a partial delivery, and two invoices in different periods, using the same `__import__` identities and the same identity, quantity, single-move and future-date rules. The Python tests do not run the native route, so this shows wire agreement, not a live run. These tests cover the restore call, the replay, and the receipt read-back, plus rejection of ambiguous, unsupported and tampered evidence. They do not run against a live ERPForAll target. Restoring a closed sale requires a native ERPForAll release that provides `trade.history.receipt.restore_invoiced_sale` for this evidence. Until a live run against that release is recorded here, treat the route as unverified.
- The existing Odoo Rust MCP returned model metadata from an Odoo 16 installation. No customer transaction data was needed. The employee profile's fields were checked against that installation.
- A synthetic Odoo 20-shaped restored PostgreSQL source, including a contact with an XML ID, completed an ERPForAll round trip. Backup metadata and filestore checks have standalone tests.
- SAP, Oracle and Dynamics source API adapters have protocol fixture tests. The three synthetic vendor file examples completed dry-run, apply, resume and reconciliation against real ERPForAll. Vendor tenant API verification remains deployment-specific.
- The Odoo 16 simple-catalog test used Odoo-shaped synthetic CSV. Use the modern catalog profile for versions exposing is_storable and relative UoMs. Its version-specific source metadata must be rehearsed on the customer's export.

- The payroll source projection was exercised read-only across three companies of a customized Odoo 16 installation. The rehearsal validated payslip-to-child membership, archived rules, transferred employees and shared accounting entries. Each company still needs signed-off earnings, withholding and control-total mappings. [Payroll guide](payroll.md)

## Payroll verification

A separately provisioned PostgreSQL-backed ERPForAll target accepted a complete Odoo 16 payroll history from three companies. The second pass loaded zero new records. Final reconciliation checked every imported record and every configured monetary control. A fresh source extraction also matched the original header, salary line, manual input and working-time snapshots. The staging run preserved historical accounting references and used the archive mode for unapproved tax carry-forward.

The synthetic JSON-2 integration separately exercised executable salary structures, Luau rules, category and contract parameters, Indonesian PTKP and BPJS settings, and retained reporting IDs. Direct requests to modify or delete a frozen slip were rejected. [Payroll integration](../tests/test_payroll_live.py) · [Payroll guide](payroll.md)

## Reproduce the live checks

Provision disposable ERPForAll with demo base, contacts, product, stock, account, account_reporting, sale, purchase, sale_stock, purchase_stock and hr. Create two authorized companies with currencies, a warehouse in the opening company and demo chart/taxes/payment method lines. Give the test principal the accounting, HR, sales, purchase and inventory roles needed for these workflows. Enable multiple locations and lot/serial tracking. Use a company without a published primary stock posting book for the ledger-owned opening-stock scenario.

Set `ERP_TOKEN` to the disposable target credential. The finance runners create synthetic masters and documents.

```sh
python scripts/verify_finance_inventory.py --url http://127.0.0.1:8069 --database migration_test --opening 1 --native 2 --aged
python scripts/verify_native_invoices.py --url http://127.0.0.1:8069 --database migration_test --company 1 --interrupt
```

The native-invoice runner expects a domestic demo chart with ordinary 11% sale and purchase VAT, a configured bank journal and receivable/payable defaults. The `--interrupt` scenario discards the first confirmed payment reply and resumes from persisted evidence.

```sh
export MIGRATION_TRADE_TEST_URL=http://127.0.0.1:8069
export MIGRATION_TRADE_TEST_DB=migration_test
export MIGRATION_TRADE_TEST_TOKEN="$ERP_TOKEN"
export ERP_MIGRATE_HR_TEST_URL="$MIGRATION_TRADE_TEST_URL"
export ERP_MIGRATE_HR_TEST_DB="$MIGRATION_TRADE_TEST_DB"
export ERP_MIGRATE_HR_TEST_TOKEN="$ERP_TOKEN"
python -m pytest -q tests/test_trade_live.py tests/test_trade_native_stock_live.py tests/test_hr_live.py
```

For customer sign-off define independent record counts and control totals in each company's project. An integration result above cannot establish coverage for a customer's custom modules, local tax behaviour, source snapshots, or excluded data. [Acceptance controls](acceptance.md) · [Source adapters](sources.md)

For the payroll integration use a disposable database with `hr_payroll_history` and `l10n_id_hr_payroll` installed, and give the test principal Payroll Manager, HR and import access. The test imports frozen history, checks append-only controls and replays a reviewed synthetic rule and contract crosswalk.

```sh
export ERP_MIGRATE_PAYROLL_TEST_URL=http://127.0.0.1:8069
export ERP_MIGRATE_PAYROLL_TEST_DB=migration_test
export ERP_MIGRATE_PAYROLL_TEST_TOKEN="$ERP_TOKEN"
export ERP_MIGRATE_PAYROLL_TEST_COMPANY=1
python -m pytest -q tests/test_payroll_live.py
```

### Original domestic allocations

`erp_migrate.original_allocations.restore_open_allocations` accepts identified, posted journal items, the original debit and credit amounts, the maximum item date, and evidence that the source has no full settlement. Use one company and ledger account per call on ERPForAll Accounting 1.34 or later. The service applies the issued amount even when both items have larger balances. Each native batch commits atomically and binds the original reference to its match. If interrupted, submit the same evidence again. The adapter reads back both journal item IDs, the company, date and three amounts on every run.

The bank-history adapter accepts staged original bank transactions with a verified journal and liquidity item on Accounting 1.37 or later. Provide the original suspense item for a posted transaction that the source still shows as open. The adapter checks stable aliases, the bank party, currency, date and signed amount, then reads the receipt and reconciliation status back. The posted journal keeps its separate header party.

### Issued invoice tax accounts

On ERPForAll Accounting 1.38 and later, an Accounting Manager can register a complete issued tax ledger on its staged invoice or bill. Call `erp_migrate.issued_tax.adopt_issued_tax_items` before the first commercial header edit. Each `IssuedTaxItem` identifies the original journal item, tax, repartition, posting account and currency, together with signed company and document amounts. Resolve the original document and journal item external IDs during staging. Ordinary posting then retains the verified tax accounts. The adapter reads the ledger and native receipt after each call and supports replay on the posted document. The native integration suite verifies that a newly issued bill continues to use the current tax configuration.

### Historical invoice counterparty

Accounting 1.41 can post a staged issued invoice whose financial items identify a different ledger counterparty from the billing contact. Supply an `IssuedLedgerParty` to `post_issued_installments` with both qualified partner references, the original financial item identities, and a SHA-256 digest of the original evidence. The adapter verifies each identity, the receiving bank and the native receipt on posting and replay. Synthetic contract tests exercise the adapter and reject substituted evidence.

Base 1.33 supports distinct, anonymised counterparties for historical postings. Keep the source-to-random-token crosswalk in a restricted archive. With a designated custodian in the issuing company, call `erp_migrate.private_counterparties.restore_private_counterparty` on that token. It verifies the native archived type, company, inactive status and empty contact fields before returning the ID for ordinary journal and bank partner relations. Replay reads the same external ID; a conflicting record stops the import.
