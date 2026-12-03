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

For builtin:odoo-history, explicitly declare snapshot_dates by source company matching its cutoff. Freeze all documents, lines and attachments together before discovery, including rows without their own business date. For catalog imports use builtin:odoo-catalog for the older product/consu/service type convention and builtin:odoo-modern-catalog when the source exposes is_storable. The simple catalog supports root units and one variant per template. A template with multiple or zero variants blocks the run and needs an attribute and variant crosswalk.
