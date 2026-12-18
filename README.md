# ERPForAll migration tools

[ERPForAll website](https://erfora.org/) · [Evaluate ERPForAll](https://erfora.org/#evaluate) · [Framework documentation](https://indoerp.github.io/ERPForAll/en/)

Migration Studio, its built-in read-only MCP server, [data connectors](docs/native-connectors.md) and the streaming CSV runner are native Rust applications. For single-company imports, [native delivery](docs/native-delivery.md) handles extraction, mapping, local QA, authorized creation and read-back in Rust. The Python engine continues to support YAML plans and specialized workflows. It moves data from Odoo, SAP S/4HANA, Oracle Fusion Cloud ERP and Microsoft Dynamics 365 Finance & Operations into ERPForAll. The load plan defines its source, target, company mapping, cutoff and field mappings in YAML. ERPForAll receives writes through authenticated JSON-2 calls and its native workflows.

## Can two companies use the same site code?

In the [sample assets](examples/studio/assets.csv), both business units refer to site `007`.
The [site directory](examples/studio/sites.csv) assigns that code to a different site in each company.
Run the [lookup workflow](examples/studio/lookup.json) and verify that `UNIT-01` resolves to
`x_example.north_site` and `UNIT-02` to `x_example.south_site`. Both rows can pass a count check even when
one asset points to the wrong site.

## Design a migration

Open [Migration Studio](docs/studio.md) to create a project, search its workflows and open any step directly on the canvas. Try the [three-workflow project](examples/studio/demo.studio.json) with the supplied CSVs. Validate all workflows, audit rejected rows or resume a local export using SHA-256 receipts. Start with one of 16 standard models or a custom module. [Discover source metadata](docs/studio.md#discover-a-source) from PostgreSQL, Odoo JSON-RPC or a local backup and review field suggestions. Map the source columns, set field requirements and defaults, and validate all rows before publishing a new file. The [examples](examples/studio) include a contact directory and a custom model.

```sh
cargo install --locked --path studio
erp-migration-studio
```

The desktop app and headless runner execute locally in Rust. Studio can extract a new snapshot from a trusted request. Existing Python plans can use the same native connectors for source reads and authorized target calls while retaining their business rules and checkpoints. Validate relationships, access and workflows against the target before applying a project.

## Watch a run

After installing the Python package, build the two local helpers for a synthetic demo.

```sh
cargo install --locked --path live
cargo install --locked --path native
erp-migrate-live --demo --rows 100000 --open
```

The Rust viewer listens on loopback and streams aggregate progress from the running job. The demo uses a temporary archive, verifies it with the native audit helper and cleans up. Keep the browser on a trusted machine. Other local processes may see the counters. The viewer has no write controls. For a private project, run `erp-migrate-live -p project.yaml --operation dry-run --open`. An explicit apply or resume uses the normal migration engine and can write to the target.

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

### Inspect a migration offline

Generate a private snapshot from the local checkpoint ledger. Open it in a browser to filter by company, review pending receipts, inspect entity counts and export a filtered CSV.

```sh
erp-migrate-ui -p migration.yaml -o review.html
erp-migrate-ui -p migration.yaml --company 2 -o company-review.html
```

The canvas groups receipts by module and draws their paths to each outcome. Drag nodes to rearrange the local diagram. Select a module to inspect its entities, or an outcome to narrow the table. Use the zoom controls or the keyboard (+, −, arrow keys, 0 to fit). Choose **Summary** to see the compact view. Moving nodes never changes project mappings.

Each command creates a new file. The dashboard works offline and cannot apply or retry a migration. It uses ordinal company labels and groups custom entity names under `other`. Keep both the page and its CSV private. Generate a fresh file after the next run. The page timestamp shows when the snapshot was created.

A recorded receipt can be loaded without being verified. Archived rows represent retained history. The plan is shown only when the ledger proves the selected scope. Check `status --brief` and reconcile the target before resuming a run.

### Measure archive throughput

Run `PYTHONPATH=src python benchmarks/archive.py --rows 100000 --batch-size 100` on Linux or macOS. This synthetic workload reports staging, dry run, archive writes, replay, reconciliation and peak process memory separately. It checks counts and attachment deduplication before cleaning the temporary directory. Check free disk space before increasing the row count. The benchmark excludes source network latency and ERP writes.

The engine streams input through bounded transactions. SQLite holds temporary indexes on disk. An initial writable run on an existing ledger builds status indexes and needs additional free space. Opening the dashboard does not upgrade an older ledger.

### Bind the checkpoint

For a new frozen delivery, set `checkpoint: {source_snapshot: freeze-01, target_generation: qa-01}` in the private project. Use a generation label established independently for that target. The writer also fingerprints the projected rows per company (the manifest for original files); changing the declared scope or fingerprint refuses the next write on that ledger. New generations use a separate `state_path` and must recheck the target. Projects without these labels retain their incremental-update behaviour.

| Source | Starter |
| --- | --- |
| Odoo | Named instance via odoo-rust-mcp, restored PostgreSQL and filestore, or exports. Use the version-specific catalog, contacts, employee directory, Odoo 16 payroll, trade, inventory, document history and accounting profiles according to installed modules. |
| SAP S/4HANA | [Business Partner via OData](examples/sap/api.yaml) and [CSV export](examples/sap/file.yaml) |
| Oracle Fusion | [Suppliers via REST](examples/oracle/api.yaml) and [CSV export](examples/oracle/file.yaml) |
| Dynamics 365 F&O | [CustomersV3 via OData](examples/dynamics/api.yaml) and [CSV export](examples/dynamics/file.yaml) |

See [source adapters](docs/sources.md), [project schema and cutover](docs/cutover.md), [sales, purchase and native inventory](docs/trade.md), [enterprise exports](docs/enterprise.md), [Employee migration](docs/employee.md), [payroll history and contracts](docs/payroll.md), [issued recognition schedules](docs/recognition.md), [posted analytic fact reconciliation](docs/analytic-audit.md), [cutover acceptance controls](docs/acceptance.md), [verification coverage](docs/coverage.md) and [bundled profiles](src/erp_migrate/profiles). The source model and module inventory determines compatibility on each installation. Treat a similar field name as a candidate for review.

## For agents

For a [Studio project or single job](docs/studio.md#connect-an-agent), choose **MCP** in the desktop app or launch `erp-migration-studio --mcp /absolute/path/demo.studio.json`. This read-only server runs over stdio without a window or Python. Agents can inspect workflow order, validate rows and audit rejects.

The separate Python server for YAML migration plans uses stdio. Set an absolute project path in the MCP client's configuration and pin the company when providing archive access. The example below is the server command and arguments, adaptable to the host client's MCP configuration.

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
