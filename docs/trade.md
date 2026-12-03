# Sales and purchasing cutover

Use `prepare-trade` to migrate the remaining obligations on sales orders and purchase orders from Odoo. It accepts the Odoo MCP, restored PostgreSQL and file adapters. Quotation and RFQ headers stay in draft. Confirmed orders use ERPForAll's `sale.order.action_confirm` or `purchase.order.button_confirm` after the detail lines are in place. This profile implements **opening cutover**. Historical fulfilments and invoices remain in the source evidence, and the inventory and accounting cutovers own the corresponding opening balances.

## Prepare the source

Freeze order, delivery and invoiced quantities at the cutoff. Include the four technical entities `sale.order`, `sale.order.line`, `purchase.order` and `purchase.order.line`. Export company, date, state, currency, partner, order and line identifiers; product, unit, price, discount, taxes, source subtotal/total; and quantities ordered, delivered/received and invoiced. Numeric many-to-one IDs and normal Odoo RPC many-to-one pairs work. For CSV tax lists, use comma-separated source IDs. Source financial amounts should use the document currency.

Define crosswalks with reviewed **target** IDs for each source company, including each tax used on an order. Configure a sales pricelist in the target currency when it differs from company currency. For an already-fulfilled, uninvoiced quantity, select a dedicated service product for the original item unit. Its sales invoice policy or purchase control policy must use ordered quantities. Set direct routes for already-billed goods awaiting a physical transfer. All identifiers below are synthetic.

```yaml
version: 1
source_id: legacy-retail
source: {type: odoo-mcp, instance: synthetic, url: 'http://127.0.0.1:8787/mcp'}
target: {url: 'http://127.0.0.1:8069', token_env: ERP_TOKEN}
companies:
  - {source: 1, target: 2, mode: opening, cutoff: '2026-03-31'}
trade:
  snapshot_as_of: '2026-03-31'
  output: private/trade-cutover
  companies:
    '1':
      warehouse: 8
      refs:
        partners: {'30': 40}
        currencies: {'2': 2}
        products: {'11': 77}
        units: {'1': 4}
        taxes: {'15': 35}
      pricelists: {'2': 6}
      billing_services: {sale: {'4': 98}, purchase: {'4': 99}}
      routes:
        sale: {type: 12, from: 13, to: 14}
        purchase: {type: 16, from: 15, to: 13}
```

```sh
erp-migrate -p source.yaml prepare-trade
erp-migrate -p private/trade-cutover/migration.yaml dry-run
erp-migrate -p private/trade-cutover/migration.yaml apply
erp-migrate -p private/trade-cutover/migration.yaml reconcile
```

`prepare-trade` reads target master data and checks the automatic-sales-invoice setting. Disable automatic invoicing before preparation and keep it disabled through cutover. The prepared project's dry-run, apply and resume commands recheck that setting before loading records. Prepared files carry deterministic record IDs and checksums. Repeating preparation validates an existing bundle; after an interrupted load use `resume` against the same prepared project. The source date, source document number and full ordered/fulfilled/billed quantities remain available in `trade_evidence`. ERPForAll sets its operational confirmation timestamp when it confirms the order.

## Partial obligations

For a line with quantity **10**, already delivered/received **6**, and already billed **2**, create a goods line for **4** and a billable service line for **4**. This permits billing **8** and permits moving only **4** goods. If fulfilled is **2** and billed is **6**, create a goods line for **4** plus a separate unbilled-value-free stock transfer for **4** already-paid goods. Its origin references the source document, and read-back verifies the product, quantity and original line identity. The separate transfer is an open draft warehouse operation. For a fully settled line only the source evidence remains.

Reconciliation checks native order and line IDs, original partner and currency, discounted prices and taxes, prorated untaxed/total values, actual generated delivery/receipt demand, absence of regenerated historical invoices, and unchanged fulfilment/billing counters immediately after cutover. Fractional allocation of a previously rounded source amount has one minimum currency unit of tolerance per resulting commercial line. Source returns, over-fulfilments, approvals and custom workflows that cannot be represented by this profile raise an explicit error. Rehearse with the customer's actual tax, warehouse, procurement and valuation policies before cutover.

For normalized pre-reviewed input with matching outstanding physical and billing quantities, `prepare-opening` emits `open_orders`, `open_sale_headers` and `open_purchase_headers` for `builtin:opening-trade`. This simpler recipe produces operational **drafts** at company currency for sales. Use `prepare-trade` for source-confirmed orders and unequal fulfilment/invoicing.

## Native physical stock history

Use `builtin:native-physical-stock` in a `native` company project to replay reviewed receipts, shipments, internal moves and partial returns in chronological order. Configure the source entities `physical_events` and `physical_controls` using the headers declared in the [profile](../src/erp_migrate/profiles/native-physical-stock.yaml). The normal `dry-run → apply/resume → reconcile` entry points drive the full process.

Each event line carries sequence, source transfer/move/line IDs, source date, operation type, reviewed target IDs for product, inventory unit, lot and both locations, and a positive quantity. Use a unique sequence per transfer. Multiple detail lines for one move may have distinct lots. For a return, specify its original transfer and move IDs and reverse the route. The profile uses the target's return operation type, which falls back to the original type when its return type is empty. Use an explicit zero lot key for untracked controls. Provide independent opening and closing quantities for **every** internal product/location/lot dimension in the input. Keep owner and package dimensions empty on this profile. The target product must track stock and use the supplied inventory unit.

The profile creates native pickings, moves and lot detail lines, validates them through `button_validate`, and opens reversals through `action_return`. It verifies the native original-return links, line identities, final states, and final lot/location balances. A retry first checks quantities against all already-completed transfers and validates the remaining chronological suffix. Stock validation records its current UTC time. Dry-run, apply and resume reject pending transfers with a past or future day or an exact source timestamp before the first stock mutation. A transfer whose evidence gives only the current UTC day can be executed and checked on that day. A cutover crossing UTC midnight requires another preflight.

Reconciliation checks the effective transfer, move and executed detail times against the original evidence. Date-only rows require the recorded UTC day; timestamped rows require the same instant. For a configured native management cost book, reconciliation requires read access to the original valuation sources, layers and journals. The posting-book engine also checks distribution recognition dates in the company's timezone for timestamped events. The physical-only workflow rejects a published primary posting book and journal-linked cost distributions. Historical events awaiting dated completion remain in the archive. Opening inventory uses the separate counted-quantity workflow.

The opt-in integration suites require a disposable ERPForAll demo database with sales, purchase, stock, sale/purchase stock bridges, lot tracking, multi-location access and a warehouse with an internal stock location. Grant the test principal inventory, sales, purchase and accounting management rights. The tests provision isolated products/lots where needed. Both variables identifying the endpoint and database must refer to the disposable installation.

```sh
export MIGRATION_TRADE_TEST_URL=http://127.0.0.1:8069
export MIGRATION_TRADE_TEST_DB=synthetic_migration_test
# Provision MIGRATION_TRADE_TEST_TOKEN in the environment.
pytest tests/test_trade_live.py tests/test_trade_native_stock_live.py
```
