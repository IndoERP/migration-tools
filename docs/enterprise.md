# SAP, Oracle and Dynamics exports

`prepare-enterprise` takes seven frozen CSV or XLSX reporting extracts and produces inputs for the accounting, inventory, trade and employee workflows. It checks the cutoff, line identities, legal entities, row counts, crosswalks and inventory valuation control before publishing a local bundle. It reports missing source columns by table and logical field. An ERPForAll target is needed when rehearsing the generated projects.

| Source | Starter API connector | Five-domain export example | Live vendor sandbox |
|---|---|---|---|
| SAP S/4HANA | OData business partners | [SAP example](../examples/enterprise/sap/project.yaml) | Unavailable. Contract and file fixtures cover this release. |
| Oracle Fusion Cloud ERP | REST suppliers and resource descriptions | [Oracle example](../examples/enterprise/oracle/project.yaml) | Unavailable. Contract and file fixtures cover this release. |
| Microsoft Dynamics 365 Finance & Operations | OData customers scoped to legal entity | [Dynamics example](../examples/enterprise/dynamics/project.yaml) | Unavailable. Contract and file fixtures cover this release. |

The examples each use an invented legal entity, purchase, sale, journal, stocked lot and employee directory. They include two employees and one archived employee. Each file is a **reviewed reporting layout**. Columns prefixed with `Extract` are aliases supplied by the exporter. A customer needs to join headers, delivery/receipt records, billing and organizational assignments where these values live in different reports.

## Required controls

| Domain | Extracts and required meaning |
|---|---|
| Sales and Purchase | `sales` and `purchases` contain one row per document line with its legal entity, stable document/line keys, date, status, customer or supplier, currency, product, unit, ordered/fulfilled/invoiced quantities, unit price, discount, tax codes, net and gross line totals. Quantities and totals are cumulative through the snapshot date. Parameters define the meaning of each exported status. |
| Inventory | `inventory` contains a signed quantity and book value for the chosen company, product, location, lot/serial and unit. For an on-hand snapshot, use one closing balance per dimension. A dated movement extract must aggregate to the same closing balance. The signed stock value must equal the opening balance of the dedicated inventory GL accounts. |
| Accounting | `ledger` gives an unambiguous line key, legal entity, date, document, account, currency, debit, credit and signed transaction-currency amount. Include partner, open item and due date for receivables/payables. Every included document must balance in the company currency. This workflow posts the opening entries through ERPForAll. |
| Employee | `departments`, `jobs` and `employees` contain stable local IDs, active flags and company codes. Employees reference their department, position and reporting manager. Departments identify their parent and manager. Work email and phone are optional values. The loader preserves archived people and verifies company boundaries. |

Configure input `path`, `sheet` for workbooks and `columns` per extract. Legal-entity crosswalks map source dimensions to actual destination IDs. The fixture IDs are placeholders. Operators must resolve accounts, journal, partner, currency, product, unit, location, lot/serial and warehouse in their own ERPForAll deployment. Taxes and foreign-currency sales pricelists need their corresponding crosswalks. Distinct already-invoiced physical and already-fulfilled billing obligations require the routes and service products described in the trade instructions. Use independent source reports to set `expected_counts`, including explicit zeros.

## Rehearse a cutover

Copy the example closest to the source. Confirm the snapshot date and crosswalks, then run the local preparation.

```sh
erp-migrate -p project.yaml prepare-enterprise
```

The JSON output identifies the checksum-named directory and three projects.

1. `operations.yaml` loads opening journal balances and stock counts. Run `dry-run`, `apply` on the rehearsal instance, `resume` and `reconcile`. This checks target stock quantities, lot identities and ledger balances.
2. `directory.yaml` migrates departments, jobs, employees and reporting relationships. Use the same command sequence. [Employee walkthrough](employee.md)
3. Run `erp-migrate -p <bundle>/trade.yaml prepare-trade`. Read the `project` path in the result and run the migration sequence against that project. It applies the verified sales and purchasing workflow for the open obligations and checks residual quantities and money. The bundle includes `order_identities.csv` to trace intermediate order/line IDs back to source document keys.

Keep the generated bundle in an access-controlled directory. It contains HR data and financial records. A repeat preparation of the same inputs and settings produces the same checksum and verifies the saved files. The preparation validates the selected fields in memory. Rehearse with a production-sized export before scheduling a production cutover.

## Source references

Consult the licensed tenant's metadata and report definitions before mapping. These primary references describe the source products and business resources used to select the examples.

- SAP documents sales order items, purchase order items and general ledger line items. Validate plant/storage-location derivations, workforce assignments and ledger selection against the installation. [Sales Order Item](https://help.sap.com/docs/SAP_S4HANA_CLOUD/c0c54048d35849128be8e872df5bea6d/4cb98651bcae44c3a2924681ca194988.html) · [Purchase Order Item](https://help.sap.com/docs/SAP_S4HANA_CLOUD/bb9f1469daf04bd894ab2167f8132a1a/3c55df577ec43528e10000000a441470.html) · [G/L line items](https://help.sap.com/docs/SAP_S4HANA_CLOUD/b978f98fc5884ff2aeb10c8fdeb8a43b/80214b5ede2f4e97b640137a4eca208a.html)
- Oracle publishes separate order management, procurement, financial and HCM resources. Select the accounting ledger and legal entity, join fulfillment and billing facts, and export the effective HR assignment at cutoff. [Sales Orders for Order Hub](https://docs.oracle.com/en/cloud/saas/supply-chain-and-manufacturing/26d/fasrp/api-order-management-sales-orders-order-hub.html) · [Purchase Orders](https://docs.oracle.com/en/cloud/saas/procurement/26b/fapra/api-purchase-orders.html) · [Financials metadata](https://docs.oracle.com/en/cloud/saas/financials/25d/farfa/Use_Metadata_Catalog.html)
- Dynamics publishes sales order lines and human resources entities. Resolve entity names and data areas from the tenant's OData metadata and determine physical/financial quantities with the data owner. [Sales order lines V2](https://learn.microsoft.com/en-us/dynamics365/fin-ops-core/dev-itpro/data-entities/entity-sales-order-lines-v2-salesorderline) · [Worker entity](https://learn.microsoft.com/en-us/dynamics365/human-resources/hr-worker) · [OData data entities](https://learn.microsoft.com/en-us/dynamics365/fin-ops-core/dev-itpro/data-entities/odata)

## Verification on 2026-12-03

Each vendor's synthetic export ran through the public preparation and migration entry points on a disposable ERPForAll server with HR, sales, purchase, stock and accounting installed. Each rehearsal posted a balanced two-line opening journal, applied a lot-tracked stock adjustment, loaded two employees including one archived employee, and reconstructed one partially fulfilled sales line and one partially received purchase line. Resume and reconciliation passed for all three families. These runs exercise ERPForAll as the real destination. Vendor HTTP adapters were tested against protocol fixtures.

To repeat the live test, provide `ERP_ENTERPRISE_TEST_URL` for a disposable loopback target, `ERP_ENTERPRISE_TEST_DB` and `ERP_ENTERPRISE_TEST_TOKEN`, then run `pytest -q tests/test_enterprise_exports.py -k real_destination`. The selected company needs USD, a configured warehouse and a storable lot-tracked product. The test creates its own lot, general journal, accounts and employees.
