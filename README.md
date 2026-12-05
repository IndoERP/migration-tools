# ERPForAll migration tools

A Python CLI and local MCP server for agents moving data from Odoo, SAP S/4HANA, Oracle Fusion Cloud ERP and Microsoft Dynamics 365 Finance & Operations into ERPForAll. Each project defines its source, target, company mapping, cutoff and field mappings in YAML. ERPForAll receives writes through authenticated JSON-2 calls and its native workflows.

## Try a cutover locally

Use Python 3.11 or newer. All examples in this repository use synthetic data.

```sh
python3 -m venv .venv
. .venv/bin/activate
python -m pip install -e '.[test]'
erp-migrate -p examples/cutover/prepare.yaml prepare-opening
```

The output identifies a local directory containing opening journal entries and lines, inventory balances by location and lot, and remaining sale/purchase quantities. The sample's invoice of 100 and payment of 40 produce one outstanding item of 60. Its sales order for ten units has six still to deliver. Rerunning against the same frozen evidence produces the same directory.

## Run a migration

Make a private copy of an example project. Set its target URL, company IDs and cutoff, then provide the credential named by `target.token_env` in the environment. Relative source file paths are resolved from the project directory. The account must be able to read external IDs, inspect metadata and import its authorized models in the selected companies.

For a migration that supplies the original project stages, set `target.preserve_project_stages: true` in the mapping. This uses the request-scoped Project 1.4 option on project loads and preserves the interactive board preference. The target account needs read access to the installed module version.

For flat historical imports, `target.empty_relation_defaults` accepts a mapping such as `{"project.task": ["partner_id"]}`. An explicitly blank many-to-one cell then sends an empty native creation default for that field in the request. Populated cells retain their mapped values. The normal readback checks still apply.

```sh
erp-migrate -p migration.yaml inventory
erp-migrate -p migration.yaml inspect-source res.partner
erp-migrate -p migration.yaml discover
erp-migrate -p migration.yaml map
erp-migrate -p migration.yaml plan
erp-migrate -p migration.yaml dry-run
erp-migrate -p migration.yaml apply
erp-migrate -p migration.yaml reconcile
```

Use `status` for local checkpoints and `resume` after an interruption. Preserve the project state directory with the frozen source extract. Target divergence and unsupported native workflows require resolution before continuing. CLI output is JSON. Supply `--company TARGET_ID` before the subcommand to scope a run.

**Returning to a project:** start with `erp-migrate -p migration.yaml status --brief` (MCP: `status_brief`). It reads local receipts without credentials or an ERP connection. It returns phase counts, planned rows, time of the last recorded run, blockers and a next check. Use full `status` for per-entity counts. A loaded row or a local timestamp alone does not establish successful reconciliation. Legacy ledgers show unknown scope and time where evidence is missing.

For a new frozen delivery, set `checkpoint: {source_snapshot: freeze-01, target_generation: qa-01}` in the private project. Use a generation label established independently for that target. The writer also fingerprints the projected rows per company (the manifest for original files); changing the declared scope or fingerprint refuses the next write on that ledger. New generations use a separate `state_path` and must recheck the target. Projects without these labels retain their incremental-update behaviour.

| Source | Starter |
| --- | --- |
| Odoo | Named instance via odoo-rust-mcp, restored PostgreSQL and filestore, or exports. Use the version-specific catalog, contacts, employee directory, Odoo 16 payroll, trade, inventory, document history and accounting profiles according to installed modules. |
| SAP S/4HANA | [Business Partner via OData](examples/sap/api.yaml) and [CSV export](examples/sap/file.yaml) |
| Oracle Fusion | [Suppliers via REST](examples/oracle/api.yaml) and [CSV export](examples/oracle/file.yaml) |
| Dynamics 365 F&O | [CustomersV3 via OData](examples/dynamics/api.yaml) and [CSV export](examples/dynamics/file.yaml) |

See [source adapters](docs/sources.md), [project schema and cutover](docs/cutover.md), [sales, purchase and native inventory](docs/trade.md), [enterprise exports](docs/enterprise.md), [Employee migration](docs/employee.md), [payroll history and contracts](docs/payroll.md), [issued recognition schedules](docs/recognition.md), [posted analytic fact reconciliation](docs/analytic-audit.md), [cutover acceptance controls](docs/acceptance.md), [verification coverage](docs/coverage.md) and [bundled profiles](src/erp_migrate/profiles). The source model and module inventory determines compatibility on each installation. Treat a similar field name as a candidate for review.

## For agents

The MCP server uses stdio. Set an absolute project path in the MCP client's configuration and pin the company when providing archive access. The example below is the server command and arguments, adaptable to the host client's MCP configuration.

```sh
erp-migrate-mcp --project /absolute/path/migration.yaml --company 1
```

For Codex, Claude Code and other skill-capable clients, copy or link [the migration skill](skills/erpforall-migrate/SKILL.md) into the client's skills folder. Pair it with the [ERPForAll agent kit](https://github.com/IndoERP/erpforall-agent-kit). To attach the target's source graph to runtime mapping suggestions:

```sh
erpforall-addon-graph --framework-root /path/to/ERPForAll --addons-path /path/to/ERPForAll/addons export > target-graph.json
erp-migrate -p migration.yaml --kit-graph target-graph.json map
```

Archive search, detail and attachment retrieval operate on the project’s local SQLite state. Grant local project access only to operators entitled to the retained data.

```sh
erp-migrate -p migration.yaml --company 1 archive search INV-A
erp-migrate -p migration.yaml --company 1 archive read EXTERNAL_ID
erp-migrate -p migration.yaml --company 1 archive blob EXTERNAL_ID attachment invoice.pdf
```

## Development

```sh
python -m pytest
python -m build
```

Licensed under MIT OR Apache-2.0.
