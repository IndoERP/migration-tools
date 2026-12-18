# Project schema and cutover

A project has version 1, a stable source_id, one source adapter, a target base URL and bearer-token environment variable, company mappings, and named entities. Extends accepts a relative YAML path, a list, or a builtin:PROFILE name. Dictionaries merge, while lists replace inherited lists. Use the [synthetic contact and archive project](../examples/cutover/contacts.yaml) as a complete example.

## Map records

Each entity identifies its source, target model, stable key (field name or list), scope, and field expressions. Company-scoped rows use company_field. Mixed scope distinguishes shared and company-specific records by that column. Each company selects opening or native and an inclusive cutoff. Configure date_field for dated records, and freeze all associated parent/line tables at the same cutoff. The engine reports included and excluded rows.

Simple fields use a source field name. A mapping object may select a source field or const, a transform (strip, upper, lower, decimal, date or odoo_id), a map of enumeration values, or ref to another entity. Many-to-one paths use field/id with an entity ref, or field/.id with a reviewed target-database ID. For many-to-many use many: true. The physical IDs in synthetic cutover CSVs represent already reviewed destination crosswalks. Build that crosswalk privately from master data before importing a real customer's balances.

Each entity can select modes, where (equality filters), date_field, depends_on, and checks.sum for selected numeric fields. Use disposition: archive to retain data locally. For attached files use blobs with explicit binary field names. Archive detail returns a manifest and archive blob retrieves the verified bytes. Keep the same state file and stable source identity when resuming. Protect its directory and back it up with the project.

## Opening balances

prepare-opening reads three normalized, dated CSV exports shown in [the example](../examples/cutover/prepare.yaml). Ledger input includes both sides of every document in company currency, and signed foreign amount by line. Use the same open_item for an invoice and the payment allocation that settles it. Stock rows contain signed movement in a consistent product unit and signed value in company currency. Orders carry ordered, fulfilled and invoiced quantities as of cutoff. Bundle output retains target account, partner, product, location, unit and lot crosswalk IDs supplied by the project.

Use builtin:opening-journal with the generated opening_entries and opening_lines CSVs. Select a general journal in the project override where multiple journals exist. builtin:opening-stock calls the target physical-count wizard and checks the resulting quant. Configure opening_stock.value_accounts by target-company ID (quoted string keys, integer target account IDs) for valued inventory. The sum of the stock's values must match the dedicated opening ledger accounts. A published primary stock posting book blocks this recipe.

Use builtin:opening-trade with the open_orders and two header CSVs to create operational drafts carrying remaining fulfilment. The draft quantity can be billed correctly when the open delivery and invoice quantities agree. Differing quantities require a dedicated billing or credit profile. Keep that difference in the evidence. Use explicit company target credentials and an isolated target for rehearsals. Stock counts take effect on the target's adjustment date, so plan the run at cutover.

## Native history

builtin:odoo-plain-journal reconstructs **general journal entries** from reviewed document headers and journal lines, then calls account.move.action_post after all lines exist. Native customer invoices, vendor bills, VAT and single-document payments use builtin:native-invoices, documented below. Keep original historical evidence with builtin:odoo-history. The bundled Odoo history mapping preserves headers, lines, dates, balances, references and attachments. Adapt it to installed models and source version. Configure independent frozen archives when multiple sources contribute to a project.

A native action identifies an audited target method and observed pre/post states. Arbitrary workflow methods and direct assignments to state or quant balances are rejected. Choose an explicit valuation owner for a project combining stock and ledger replay. Review posting, history retention, and numeric totals with each company's accounting and inventory operators before cutover.

## Source and target evidence

Record the release or service revision, model metadata, graph revision, access gaps, filtered row counts, immutable bundle digest, dry-run, target readback and ledger/stock controls. Retain each reconciliation report with local state. Archive search requires a single target company for multi-company projects.

## Native domestic invoices and allocated payments

Use builtin:native-invoices with three frozen streams named invoices, invoice_lines and payments. The [profile](../src/erp_migrate/profiles/native-invoices.yaml) lists each column. Supply reviewed target IDs for the company-currency journal, partner, line posting accounts, payment journal and applicable tax. Keep the original document number in reference. Keep the source payment identity in payment and its originating document key in document.

The profile reconstructs posted customer invoices and vendor bills with matching invoice, accounting and maturity dates. It supports quantities, unit prices, simple discounts and one ordinary, tax-exclusive domestic percentage VAT per line. Enter the source line subtotal, tax, rate and the independently captured document subtotal, tax, total and residual. For an untaxed line, leave tax_id empty and record zero rate and tax. Foreign-currency accounting, complex taxes, credit notes, instalment plans, overpayments and one payment covering several documents require their own profiles.

ERPForAll generates the VAT and counterparty lines, posts the document and registers each single-document payment through its payment wizard. Reconciliation verifies posted ledger balances, target commercial lines and VAT, actual payment-to-document links, amounts and remaining AR/AP. Keep the original source GL out of the same replay. The project archive retains the source evidence and attachment associations.

For builtin:odoo-history, explicitly declare snapshot_dates by source company matching its cutoff. Freeze all documents, lines and attachments together before discovery, including rows without their own business date. For catalog imports use builtin:odoo-catalog for the older product/consu/service type convention and builtin:odoo-modern-catalog when the source exposes is_storable. The simple catalog supports root units and one variant per template. The loader checks the inverse variant-to-template link, including archived children omitted by the source counter. It verifies each generated child’s SKU, barcode and active state and checkpoints its native ID. Templates with multiple or missing children require a reviewed variant crosswalk.

For an Odoo 16 catalog using non-reference units, select `builtin:odoo16-catalog-units`. This profile loads each source category as a separate ERPForAll unit tree. Each source unit keeps its conversion to the original reference quantity, including archived units and ratio-one aliases. It creates separate unit records even if target seed data has the same display labels. Verify conversion and inventory rounding controls before stock replay. The single-variant template restriction still applies.


### Historic service orders

Install the optional ERPForAll `trade_history_migration` addon in the rehearsal database. Its restore method requires both the system-administrator group and the historical-order import group. Stage each source order as a native draft with a qualified import external ID and all order lines. Verify amounts, currency, units, line identities and tax details before restoring the original state.

The Python adapter `erp_migrate.service_history.service_order_evidence` accepts the source header, lines and product-type map together with the reviewed target identities. It rejects source transfers, stock movements, non-service lines, ambiguous line ownership and missing purchase approval dates. Pass the resulting evidence to `restore_service_order` to restore the original status, date and lock, then verify the immutable target receipt. Reconcile the original invoice and timesheet links independently before treating the order history as complete.

When a later export records an additional **manual service receipt** on an approved purchase order, keep the original `trade.history.receipt`. With Trade History Migration 1.7 or later, call `advance_purchase_service_receipt` with both source line snapshots, the verified product type, the target company, the order and line external IDs, the original receipt ID and the preceding evidence digest. For the first advance, use the original receipt's `source_digest`. For a subsequent advance on the same line, use the preceding `trade.service.receipt.change.name`. The adapter compares the owner, product, unit, ordered quantity, timestamps and manual quantities in both snapshots. The server verifies the previous received quantity under a lock and returns an immutable change receipt. The same evidence returns the same receipt. A source reduction or a physical movement needs its own return or stock workflow.

For a closed purchase order with a partial physical receipt, restore the issued receipt and link its original movements to the purchase lines before adopting the bill lines. Use `restore_purchase_bill_origins` for each already posted vendor bill, including bills in different accounting periods. Verify each bill item against its purchase line and compare the received and billed quantities per line after replay. The historical sales route for physical goods attributes one fully invoiced sale with one invoice. A partially delivered sale with several posted customer invoices uses `restore_closed_sale_origins`, described below, which needs the native `restore_invoiced_sale` route.

`erp_migrate.closed_sale_origins.closed_sale_origins` validates the original attribution of a closed, partially delivered sale. The source order must be `done` and must have a stock delivery. The sale needs exactly one done original delivery transfer, at least two posted customer invoices dated in different accounting periods, and every line's posted invoice items and delivery moves with exact positive quantities that total the line's invoiced and delivered quantities. Ambiguous, duplicate, draft, refund or unqualified input is rejected before any target call. It returns a digest-bound evidence set.

`restore_closed_sale_origins` sends that evidence once per attempt to `trade.history.receipt.restore_invoiced_sale` with a fresh idempotency key. It first confirms the receipt capability and every verified target identity, then calls the target, confirms the identities again, and reads the stored receipt back against the evidence. A target without the receipt fields, or one that refuses the evidence, fails closed. This adapter requires a native ERPForAll release whose `trade.history.receipt.restore_invoiced_sale` accepts this evidence. The multi-invoice route is native commit `bcc836d1` ("Restore closed partially delivered sales with original invoices and transfer") and its fix `259e8b63`. The addon manifest reads 1.8.0 both before and after that commit, so the version number alone does not identify it; confirm the route by its presence in the target's addon source. Run it only against a target that has that code; an older target keeps such a sale in the restricted archive.

The native route also imposes these rules, which the adapter enforces before any target call. Every original identity (order, line, transfer, move, invoice and invoice item) must be `__import__.NAME`, where NAME is ASCII letters, digits or underscores and the whole identity is at most 240 characters. Each line holds at most one original delivery move. Invoice dates and the order date may not be later than the current UTC date. Quantities are sent as plain decimal text.


Version 1.1 of the optional addon can restore previously received services. Use `manual_purchase_receipts` with the verified target line identities and include its result as `manual_receipts` in the evidence. The adapter verifies the original manual and received quantities agree, then checks the native receipt count and every received line. For a service RFQ that was reopened or canceled after approval, preserve its current status while restoring the source approval timestamp. This path also accepts the verified target export ID for an existing RFQ already reconciled under its original status.

### Analytic distributions

Run `erp-migrate -p migration.yaml --company 91 prepare-analytic` to project a frozen line export using a reviewed account crosswalk. The local MCP tool `prepare_analytic` uses the same project and code. Keep one project per source and target company. Scope both sides explicitly in the project and crosswalk.

```yaml
analytic_projection:
  source_company: 7
  target_company: 91
  crosswalk: analytics.json
  input: lines.jsonl
  output: projected.jsonl
```

For example, `analytics.json` can contain:

```json
{"source_company":7,"target_company":91,"accounts":[{"source_account":1,"target_account":110,"source_root_plan":7},{"source_account":2,"target_account":103,"source_root_plan":8}]}
```

A line `{"source_company":7,"source_id":9,"distribution":{"1":100,"2":100}}` projects to the single joint share `{"103,110":"100"}`. Each dimension retains the full amount. Explicit combinations and splits totalling 100 retain their original shares. When the source supplies ambiguous splits across multiple axes, the command reports the input line and leaves any previously published output intact. Verify each root plan, scoped target account and source assignment before applying the resulting JSONL in the workflow that owns the journal or commercial document.

### Sales and purchase receipts

The domestic document profile accepts a sales receipt as `out_receipt` and a purchase receipt as `in_receipt` on ERPForAll Accounting 1.27 or later. Both retain their commercial type on the journal. Reconcile the original receivable or payable, tax, document total and payment reference independently. Use the payment adoption workflow below when an original payment already has a posted journal entry.

### Payments with an existing posted entry

ERPForAll Accounting 1.26 adds historical payment adoption for accounting managers. Preserve the original payment number, payment method, partner, company, currency and date on a staged payment. Resolve its original posted entry from the ledger crosswalk. When the entry includes a single documented income or expense adjustment, the original adjustment item also needs a stable external ID.

```python
from erp_migrate.payment_history import HistoricalPayment, adopt_posted_payments

payment = HistoricalPayment(
    payment_ref="legacy.receipt_8",
    payment_id=payment_id,
    move_ref="legacy.entry_19",
    move_id=move_id,
    issued_number="RCPT/008",
)
adopt_posted_payments(target, company_id, [payment])
```

Supply up to 200 payments from one legal company per call. The adapter verifies the payment-to-entry link, the entry-to-payment link and the original receipt after every call. Use the ordinary settlement reconciliation to compare original partial allocations and remaining balances independently.

### Issued installment schedules

Accounting 1.28 can post a staged commercial document on its original settlement items. Supply each item’s qualified external ID, native ID, original maturity and signed amounts in both the company and document currencies. The issued header due date is independent of the individual maturities. The target checks the recomputed commercial and tax totals during ordinary posting.

```python
from erp_migrate.issued_installments import IssuedInstallment, post_issued_installments

schedule = [
    IssuedInstallment("ledger.first_due", first_id, "2026-03-10", "50", "25"),
    IssuedInstallment("ledger.second_due", second_id, "2026-03-10", "100", "50"),
]
post_issued_installments(
    target, company_id, "ledger.invoice", invoice_id, currency_id, "2026-02-15", schedule
)
```

The adapter reads back the posted document, both signed amounts, its issued dates, and the unchanged set of original journal items. Replaying identical evidence returns the saved audit receipt.

## Original files on historical expense receipts

The `restore-originals` command streams a frozen file to its authorized business record and verifies the parent-bound download before checkpointing. See [restoring original receipt files](original-files.md) for project settings, the manifest format and resuming an interrupted upload.
