# Read-only sources

Place the chosen configuration under the project's `source` key. Technical entity and field names come from discovery. Request the fields used by your mapping and keep the source stable for the extraction. Each adapter exposes `list_entities()`, `discover(entity)` and `rows(entity, fields)`. Odoo adapters also expose `read_binary(entity, record_id, field)`. Pagination and large-file readers stream records to the engine.

## Direct Odoo RPC

Install the [native connector](native-connectors.md) and use the origin of a server that supports the external JSON-RPC API. Use a read-only account. Provide values for the two environment variables to the process running Studio or the connector.

```yaml
type: odoo-rpc
url: https://erpforall.example.id
database: demo
login_env: SOURCE_LOGIN
password_env: SOURCE_PASSWORD
company_id: 2
page_size: 200
```

Studio accepts the same settings as JSON under `config` in a snapshot request. The reader uses model metadata and bounded ID pages. Select a single company for company-dependent fields. As with the MCP adapter, keep the source stable during extraction. A page limit does not freeze changes to earlier rows.

## Odoo through odoo-rust-mcp

Configure the upstream Odoo instance in the existing MCP service. Use its alias in the project.

```yaml
type: odoo-mcp
instance: demo
url: http://127.0.0.1:8787/mcp
page_size: 200
context:
  allowed_company_ids: [2]
  lang: en_US
entities:
  sale.order:
    domain: [[company_id, "=", 2]]
```

For a protected HTTP service set `token_env` to the environment variable containing its MCP bearer token. For stdio replace `url` with the installed server's `command` and list of `args`; `env_refs` maps a child environment variable to a variable in the operator's environment. Source project files are operator-controlled, including the choice of executable.

The adapter calls MCP `tools/list` to verify capabilities. Give the instance user read access to the selected models and fields. The upstream tool names used are `odoo_list_models`, `odoo_get_model_metadata`, `odoo_search_read` and `odoo_read`. A disabled tool or access refusal ends the operation. The upstream Odoo connection handles version-specific authentication and transport. [odoo-rust-mcp](https://github.com/rachmataditiya/odoo-rust-mcp)

Discovery returns the field metadata reported by the instance, including relation, type, required flags and installed custom fields. Inspect `x_*` fields and selection values before mapping. Native many-to-one fields may arrive as `[id, display_name]`. Archival extraction includes inactive records. Set company and language context for company defaults and translated values. Use separate extractions when multiple translations or company values are needed.

Rows are ordered by increasing record ID, bounded by the highest visible ID at the beginning of that model's scan. A live database can still change existing records. For a reproducible cutover use a source freeze or restored backup. Global record counts need the same domain and company permissions as the extraction.

For company-mapped migrations the reader sets one source company for each pass. A project allowlist still constrains those passes. The stock detail field `product_uom_id` also resolves the newer `uom_id` spelling. Attachment `datas` reads the instance's `raw` binary field when that is its public bytes API. On a restored database it reads the actual blob using `store_fname` or `db_datas`.

The virtual fields `__xmlids` and `__xmlid` return sorted external IDs and the first such ID, respectively. Reading them requires access to `ir.model.data`. A record without an external ID returns an empty list and a null first ID. Use the source instance, technical model and record ID for a stable migration identity in this case. Reading `ir.attachment.datas` through `read_binary` verifies length and SHA-1 against Odoo metadata. URL-based attachments need a separate file export.

## Restored Odoo PostgreSQL and filestore

Restore the backup into an isolated database before extraction. Set `MIGRATION_ODOO_DSN` to its connection string. Grant the reader SELECT on the restored tables. A backup reader can see restored rows outside the access rules enforced by the Odoo server. Apply an explicit company filter and preview it in the migration profile.

```yaml
type: odoo-postgres
dsn_env: MIGRATION_ODOO_DSN
schema: public
filestore: ./private/filestore/demo
lang: en_US
company_id: 2
entities:
  x.example:
    table: x_example
```

The adapter inspects `ir_model`, `ir_model_fields`, physical columns, and `ir_model_data`. It uses a read-only, repeatable-read transaction per entity scan and a server-side cursor. Table names default to dots replaced with underscores, with explicit overrides for models using a different physical table. Many-to-one values are numeric source IDs. One-to-many and many-to-many fields require inverse/relation metadata. Stored JSON translations select the configured language with an English fallback. Company-dependent JSON selects the company key. Runtime defaults, legacy property values, legacy translation overlays, inherited or computed fields with unavailable storage, and custom ORM behaviour require the MCP reader or a suitable export.

Set `filestore` to the directory for this specific database. Stored attachment paths must resolve inside it, including through symlinks. Database and filestore contents are checked against Odoo's size and checksum when present. Missing blobs and mismatches stop extraction.

## CSV and XLSX

```yaml
type: file
entities:
  partner:
    path: private/partners.csv
    encoding: utf-8-sig
    delimiter: ","
  product:
    path: private/products.xlsx
    sheet: Products
```

Header names are exact and must be unique. Export stable record IDs and relation IDs alongside business values. CSV retains strings such as `001`; XLSX retains cell types. Export formula results as values. Rows with a different column count or spreadsheet error cells produce an error. All paths are configured by the operator relative to the project directory, or absolute.

## SAP, Oracle and Microsoft Dynamics

Set `url` to the vendor's service root. All three readers accept a bearer token via `token_env` or HTTP Basic credentials via `username_env` and `password_env`. Credentials stay in the environment. Use HTTPS for remote services. The HTTP reader refuses redirects and only follows pagination within the configured service.

| Source type | Service root example | Example mapping from alias to collection and stable key |
| --- | --- | --- |
| `sap` | `https://tenant.example/sap/opu/odata/sap/API_BUSINESS_PARTNER` | `partner: {resource: A_BusinessPartner, key: BusinessPartner}` |
| `oracle` | `https://tenant.example/fscmRestApi/resources/11.13.18.05` | `partner: {resource: suppliers, key: SupplierId}` |
| `dynamics` | `https://tenant.example/data` | `partner: {resource: CustomersV3, key: [dataAreaId, CustomerAccount]}` |

Use the deployed metadata to confirm collection and key names. OData discovery reads `$metadata` and supports inherited fields, keys and namespace aliases. SAP follows both V2 `d.results/__next` and V4 `value/@odata.nextLink`. Dynamics supports V4 server-driven paging. Set `cross_company: true` for extraction across permitted legal entities, include `dataAreaId` in the source identity, and map it to the target company. [SAP Business Partner](https://help.sap.com/docs/SAP_S4HANA_CLOUD/3c916ef10fc240c9afc594b346ffaf77/85043858ea0f9244e10000000a4450e5.html) · [Dynamics 365 OData](https://learn.microsoft.com/en-us/dynamics365/fin-ops-core/dev-itpro/data-entities/odata)

Oracle uses `/describe?metadataMode=list` and `/<resource>/describe` to inspect resources, attributes and child names. Configure a stable unique key for each collection; pagination uses `orderBy`, `limit`, `offset` and `hasMore`. A discovered child resource needs its own extraction or file export for loading. [Oracle metadata](https://docs.oracle.com/en/cloud/saas/financials/25d/farfa/Use_Metadata_Catalog.html) · [Suppliers resource](https://docs.oracle.com/en/cloud/saas/procurement/26b/fapra/op-suppliers-get.html)

## Source verification

| Path | Evidence |
| --- | --- |
| Odoo 16 live MCP | Read-only discovery of contact model metadata and relation types via Streamable HTTP |
| Odoo 20 backup structure | Restored model table definitions populated with synthetic contacts, external IDs and attachment bytes |
| Odoo MCP, PostgreSQL, file sources | Synthetic MCP stdio server, pagination and XML-ID contract tests, optional PostgreSQL integration, missing/corrupt filestore, CSV and XLSX fixtures |
| SAP, Oracle, Dynamics | Protocol fixtures for schema discovery and paged extraction. Tenant entitlements, custom entity contracts and real data require a tenant-specific trial. |

Run source tests with `pytest tests/test_sources*.py`. To include the database integration, set `MIGRATION_TEST_PG_DSN` to a disposable PostgreSQL database in which the test role can create a temporary test schema. The test drops its own schema on completion.
