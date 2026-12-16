# Native connectors

Studio and the standalone connector use the same Rust readers. They run without Python. The desktop accepts source extraction requests only. An operator can also run the executable in a pipeline or use the compatibility bridge with existing Python load plans.

## Extract a snapshot

Build the connector and check a synthetic file from the repository root.

```sh
cargo install --locked --path connectors
erp-migration-connect --request examples/connectors/sites.json
```

Choose **Sources** in a permanent Studio project. Select the same trusted request, check its source, then use **Extract new snapshot**. Save a new CSV beside the project and choose **Add as workflow**. The resulting job is editable and contains only local file references. Studio checks each encoded CSV record against the same reader limits of 16 MiB and 65,536 fields. Extraction uses a temporary file in the destination directory and never replaces an existing input. Cancellation takes effect between records. Verify the server, file paths, scope and environment variable names in any request before loading it.

Use a request with `operation` set to `rows`, a technical `entity` and a nonempty array of unique `fields` in output order. Supply the [source configuration](sources.md) under `config`. Paths in a request file resolve relative to its directory. Select a single Odoo company with a positive `company` ID when required. String cells remain strings. A null becomes an empty cell. For Odoo RPC and MCP snapshots, many-to-one fields store the related ID. Missing relationships, text, dates and selections become empty cells. Boolean false stays false. Other arrays and objects are encoded as JSON. These files contain raw data and may contain spreadsheet formulas as text. Treat them as ETL inputs.

| Source | Reader | Checks |
| --- | --- | --- |
| CSV and XLSX | `file` | Strict column counts, selected sheet, data cells only. XLSX requires a single-volume classic ZIP. Large shared string tables spill to disk. |
| Odoo restored database | `odoo-postgres` | Read-only repeatable read per request. Use `dsn_env` with a single explicit host. A remote connection requires certificate verification. |
| Odoo direct | `odoo-rpc` | Read-only JSON-RPC with a fixed database, optional company scope and no redirects. |
| Odoo MCP | `odoo-mcp` | Read tools only. For stdio, pin the exact command, argument list and environment bindings in the operator environment. |
| SAP S/4HANA, Dynamics 365 | `sap`, `dynamics` | OData reads, metadata, restricted continuation links and pagination checks. |
| Oracle Fusion | `oracle` | Resource metadata, child collections, offset and count checks. |

Odoo reads support page sizes from 1 to 5,000, decoded attachments up to 64 MiB and MCP messages up to 96 MiB. Use an absolute executable for MCP stdio. Set `ERP_MIGRATION_MCP_STDIO_JSON` to a JSON object with the same `command`, `args` and `env_refs` as the approved configuration. The child receives only the explicitly bound environment. Keep secrets in the operator environment and outside jobs, requests, source control and logs.

## Streaming protocol

Use `--request FILE` or pass one UTF-8 JSON object to `--stdio` and close stdin. Requests are bounded to 128 MiB in the CLI and 1 MiB in Studio. Source operations are `list_entities`, `discover` and `rows`. All Odoo readers also expose `module_inventory`, `rows_matching` with `field` and `ids`, and `read_binary` with `key` and `field`. The CLI emits one JSON object with a `value` per result. A final `{"done":true,"count":2}` confirms two results. A consumer must check the count and successful process exit before publishing anything. Discard partial streams on error.

Direct RPC operators can use `rpc_check` to obtain a numeric user ID. For `rpc_read`, pass the model as `entity`, the read method as `field` and exactly `args` and `kwargs` in `body`. Supported methods are `read`, `search`, `search_read`, `search_count`, `fields_get` and `read_group`. A `uid_env` reference can reuse an authenticated ID. Each call still requires the credential. Access depends on the source user's permissions. A company context does not replace record rules.

The `stream_binary` operation reads one `ir.attachment` field `datas` over XML-RPC. Supply a verified `uid_env`, `password_env` and positive record ID in `key`. Select one company when the configuration lists multiple companies. Decode each base64 result into a private temporary file. Check completion, the expected byte count and the source digest before publishing. The legacy `NativeOdooRpc.download` callback receives provisional decoded bytes.

The ERPForAll target uses `config.type` set to `erpforall`. Provide a URL, database and `token_env` reference, an explicit company and a model in `entity`. Available operations include `fields`, `rights`, `ids`, `records`, `load` and `call`. For `call`, the method is `field` and the parameters are `body`. A target write requires both the separate operator flag `--allow-write` and a nonempty idempotency key. An input document cannot grant write access. Use the reviewed load plan for actual writes so checkpointing and read-back run. Stop on an unconfirmed outcome and inspect the destination.

Expense receipt verification and restoration use a dedicated authenticated session. The operator checks size, digest, company and the previous attachment binding. Only restoration may upload. The bridge retains the pending checkpoint until read-back completes.

## Existing operators

For a legacy Python installation, place the compiled companions beside its virtual environment's Python executable, or explicitly set absolute paths in the launching shell.

```sh
export ERP_MIGRATION_CONNECTOR="$(command -v erp-migration-connect)"
export ERP_MIGRATION_STUDIO="$(command -v erp-migration-studio)"
```

The first setting selects Rust for sources, opening input, Studio CSV header checks, target JSON-2 calls and original receipt transport. The second selects Studio for metadata inspection through PostgreSQL, JSON-RPC or a backup. The old Python adapters remain available to installations without either a configured executable or a companion in the virtual environment. Invalid pins, failed native calls and incomplete streams stop the operation. The bridge never retries through a different adapter. Legacy plan orchestration, business rules and checkpoint management still run in Python.

Use a separate target instance per endpoint and database. The bridge passes the instance credential through the child environment. Operators that explicitly inject their own transport keep that session for every call, including failures. They must verify its destination independently. Native mode does not provide a Python HTTP opener for scripts that call it directly.
