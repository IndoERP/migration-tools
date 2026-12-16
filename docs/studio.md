# Migration Studio

Migration Studio opens on the project board. The desktop, streaming runner, metadata inspector and built-in MCP server run locally in Rust. They work without a Python installation. For single-company imports, open **ERP delivery** on a saved workflow. The built-in [native delivery engine](native-delivery.md) supports local QA, separate confirmation for the destination and read-back. Existing YAML plans and specialized business workflows continue to use the Python package.

## Find rows in a list

Use the arrows or edit the page number to jump directly. Choose 5, 10, 25, 50 or 100 rows. Filtering returns to the first page. Group headings count every match across pages and repeat when a group continues. The view keeps the original workflow numbers and field identities.

| List | Find and group |
| --- | --- |
| Workflows | Search steps, files or models. Filter by status and group by status or model. |
| Source models | Filter by template or custom model and group by namespace. |
| Mappings | Search fields and checkpoints. Filter by scope or type, then group by either one. |
| Field editor | Group by status, requirement or transformation. Editing changes the original field. |
| Data quality | Search the sampled rejections by record, step or reason. Group by step and click its number to inspect it. |
| Workflow checks | Filter by result or filtered rows. Group by result or reason. |

These controls affect display only. **Validate all**, **Export all** and **Check all** keep their full project scope. **Copy report** includes the original sample.

## Open a project

Choose **Open Project** (Cmd+O) and select [demo.studio.json](../examples/studio/demo.studio.json) in a private copy of the examples. The built-in sample is temporary. Use **New Project** (Cmd+N) to create a permanent project. Give it a name and keep the `.studio.json` extension. Keep private files outside the repository.

Each project lists up to 256 workflow paths relative to its folder. Each workflow is a standalone JSON job with its own input files and output destination relative to that job. Paths cannot escape the folder or follow symbolic links. Project and workflow files are limited to 1 MiB each.

- Choose **Add existing** to select one or more jobs in the project tree, or **New** to create an empty workflow beside the project.
- Search by workflow, filename, step or model. Select a workflow to inspect the execution order. Click a step to select it on the canvas. Draft components are visible even when connections need repair.
- Use the arrows in the detail pane to reorder workflows. Removing a reference keeps its job on disk. Membership and order save automatically. Save canvas edits before a batch run.
- Choose **Validate all** to stream the saved workflows in order without writing output. Each workflow needs an available input and a unique output. Validation stops at the first error. Use **Audit** on the affected canvas for more diagnostics.
- **Export all** writes local CSVs in order. A failure or cancellation leaves completed files in place. **Run job** on a saved member opened through the project also creates a receipt. A standalone CLI job export produces only a CSV.

For each successful project export, the runner publishes a sibling `.receipt.json` with counts and SHA-256 fingerprints. The board distinguishes a receipt on disk from a verified result. **Resume** rereads the saved workflow, inputs, lookup files and output and skips only matching pairs. It restarts an unfinished workflow from the beginning. Changed files, a missing receipt or a missing CSV stop the export. Preserve the files for review and use a new destination for an intentional rerun. Keep receipts private alongside the extracts. Local integrity checks do not authenticate an operator or prove ERP reconciliation.

```sh
erp-migration-run --project demo.studio.json
erp-migration-run --project demo.studio.json --write
erp-migration-run --project demo.studio.json --write --resume
```

## Continue a saved migration

Open a specific project with `erp-migration-studio --project /absolute/path/to/example.studio.json`. For a persistent startup preference, save the absolute file path as a JSON string in `~/.config/erp-migration-studio/startup.json`. Explicit project arguments take precedence. Opening a project never starts a run.

Use **Sources** to [extract a new private snapshot](native-connectors.md) and add an editable workflow. **Mappings** indexes the saved field rules. Search for a model or workflow, then choose **Edit** on a field to open the corresponding module mapper. Save changes before reopening the catalog.

To continue with fresh data, select the saved workflow on the project board, then open **Sources**. Extract a snapshot or choose **Use local CSV** for a comma-separated file beside the manifest. Choose **Copy selected steps** to reuse the filters, lookups, mappings and layout. The original input must still be available. The names and order of the new columns must match. The copy uses a new workflow file and a new review output. It refers to the same lookup files, including those in subfolders. Review company scope and any holds on the original before validating. Notes and receipts stay with the original. Use **Add as workflow** for a fresh workflow without the previous rules.

An optional sibling `example.studio.catalog.json` provides local notes and historical references. Use version 1, a `notes` object keyed by relative workflow path and an `entries` array. Each entry supplies strings for `scope`, `source`, `target` and `mapping`, with an optional unsigned `rows` count. Keep the file below 4 MiB and 20,000 references. Counts can overlap across snapshots. Keep environment-specific identifiers and secrets out of the catalog. Studio never executes entries and the MCP server does not load them. Workflow validation checks local data and graph structure. Inspect operator notes separately for business holds and outstanding QA.

## Connect an agent

Use **MCP** on the board for the saved project or on the canvas for just one saved workflow. Choose **Copy configuration** and add the entry to a trusted local client. The entry contains private absolute paths. The client starts the same Studio executable over stdio with no GUI or listening port.

```json
{
  "mcpServers": {
    "migration-studio": {
      "command": "/absolute/path/erp-migration-studio",
      "args": ["--mcp", "/private/project/demo.studio.json"]
    }
  }
}
```

| Tool | Project arguments | Result |
| --- | --- | --- |
| `studio_describe` | `{}` | Ordered workflows, technical targets and transforms without source rows |
| `studio_validate` | `{"workflow": 1}` | Check the first workflow and stop on the first error |
| `studio_audit` | `{"workflow": 2}` | Count accepted, filtered and rejected records for the second workflow and return up to 20 issue locations |
| `studio_checkpoint` | `{}` | Recheck the operator-selected checkpoint and return `blocked` and aggregate `counts` when enabled |

To enable `studio_checkpoint`, append `"--checkpoint", "/private/project/ledger.sqlite"` to the launch arguments. Choose an absolute path to a regular SQLite ledger, identity map or JSON reconciliation control file with its sibling ledger. Each call reads the current file for the entire session. It accepts no path or workflow selector. A blocked result indicates unresolved, pending, incomplete or held work. An inspection error gives no clearance. Check the source, destination and business approvals separately before any replay, even when `blocked` is false.

For a single job all tools take `{}`. Only connect reviewed workflows. The server pins the saved definitions at startup, reads the current CSVs on each scan and supports cancellation. Restart the client after editing the project or mapping. A project session accepts 1–128 valid workflows and at most 4 MiB of job JSON in total. For larger projects select individual jobs. The client cannot submit paths, publish files, connect to an ERP or run arbitrary commands. Technical target names, counts and row positions may still be sensitive.

## Work on the canvas

Choose **Sample canvas** and then **Validate** to check 100,000 synthetic orders without writing an output file. The filter keeps 75,000 rows. To try an edit, select **Module mapping**, drag **Require value** above the link from **Filter rows** and enter `ref` in **Required column** in the inspector. Validate again. The new check runs before the mapping and each card shows how many rows passed.

Click a library item to insert it at the selected step, or drag it to choose a position without moving existing cards. Press Escape to cancel a drag. Drag empty space to pan and scroll over a point to zoom. Press **F** or double-click the background to fit the flow. Drag the side panel dividers to resize them or toggle either panel from the toolbar.

| Action | Shortcut |
| --- | --- |
| Find a component | Cmd+F |
| New, open, save, save as | Cmd+N, Cmd+O, Cmd+S, Cmd+Shift+S |
| Undo or redo a canvas edit | Cmd+Z, Cmd+Shift+Z |
| Remove the selected step and its links | Delete or Backspace |
| Validate without writing output | Cmd+Enter |
| Audit records | Cmd+Shift+Enter |

Use Ctrl in place of Cmd on Windows and Linux. **Run job** writes a CSV. When editing a real project, save the job beside its input file and check the destination path first.

## Discover a source

Choose **Connect source** to inspect technical metadata. The desktop launches its own metadata inspector over a private pipe. Install native PostgreSQL 18 client tools when inspecting a PostgreSQL connection (`psql`) or custom dump (`pg_restore`). Plain SQL, ZIP and JSON-RPC discovery use Rust directly.

| Source | What to supply | What Studio reads |
| --- | --- | --- |
| PostgreSQL | Host or private Unix socket directory, port, database and a read-only account | A read-only, repeatable-read transaction over the source registry and schema. Remote connections verify the server certificate against system roots. |
| Odoo RPC | HTTPS service URL, database, login and API key or password | JSON-RPC authentication, registry and module inventory, then field metadata for the chosen model. Plain HTTP is limited to loopback. |
| Local backup | Plain SQL, a ZIP containing one root `dump.sql` or a PostgreSQL custom dump | Metadata from standard COPY blocks in the public schema. Custom dumps require a compatible `pg_restore` on PATH. SQL is never executed and the filestore is left alone. |

For a local walkthrough select [registry.sql](../examples/studio/registry.sql), choose **Discover source**, select `x_example.site`, then **Inspect fields** and **Review mapping**. Review the source module, stable identifier, company scope and related models. The draft uses rules based on field names and types, with curated templates for standard models. Check for private fields even if a suggestion looks correct. Sensitive names and relations are excluded from automatic mapping. The inspector receives credentials on standard input. PostgreSQL credentials pass to the local client in the child environment. Use a trusted workstation. Saved jobs contain no connection credentials. Keep credentials out of URLs.

Discovery creates a mapping draft. Provide a separate CSV extract with matching headers for row processing. The PostgreSQL and RPC credentials do not carry over to the project. For large SQL and ZIP backups, reading metadata can still require scanning the stream. Unsupported layouts such as INSERT-only dumps require a compatible metadata export.

## Install and try the examples

From the repository root, use a current stable Rust toolchain with Cargo. The desktop build also needs the platform's windowing and graphics development libraries. Skip the desktop install on headless systems.

```sh
cargo install --locked --path studio
cargo install --locked --path flow-core --bin erp-migration-run
work="$(mktemp -d)"
cp examples/studio/*.csv examples/studio/*.json "$work/"
cd "$work"
```

Launch `erp-migration-studio` and use **Open Project** for the manifest or **Open** on the canvas to inspect an individual workflow. To open a file directly, press **Ctrl+Shift+O** (**Cmd+Shift+O** on macOS), paste its absolute path and press **Enter**. Opening a job does not run it. The built-in demo uses temporary files. Save real jobs beside private extracts outside the repository.

| Job | Expected result |
| --- | --- |
| [Contacts](../examples/studio/contacts.json) | Read three contacts, keep the two from NORTH, trim names and normalize active flags in `contacts-ready.csv`. |
| [Custom sites](../examples/studio/custom.json) | Prepare two sites in `custom-ready.csv`. Preserve decimal precision, validate dates and supply `UNKNOWN` for a missing region. The example model `x_example.site` is fictional. |
| [Company references](../examples/studio/lookup.json) | Resolve the same site key to two different external IDs using the original company column. |

Run each export once in a fresh copy, either in the editor or in the terminal. **Validate** checks the whole pipeline without creating output. **Run job** publishes the CSV only after all rows pass. Cancel a running job before closing the editor. To repeat an export, choose a fresh output filename and save the job.

```sh
erp-migration-run contacts.json
erp-migration-run contacts.json --write
erp-migration-run custom.json
erp-migration-run custom.json --write
```

The CLI defaults to validation. Append `--events` for line-delimited progress events. Validation can succeed with an existing output file, but a write refuses to replace it.

## Inspect data quality

**Audit** scans past row-level failures without publishing data. It counts all rejected records and retains up to 100 issue locations with static reasons. Select an issue to open its step. Structural failures such as malformed CSV or an ambiguous lookup stop the scan. A source record can contain up to 16 MiB and 65,536 columns. Freeze input files during each run. Single jobs check file metadata for changes while project exports also hash files.

```sh
erp-migration-run custom.json --audit
```

The command returns JSON and exits with status 1 when rows are rejected. Audit cannot be combined with writes or progress events.

## Configure a mapping

1. Create and save a **New** job. Add **CSV input**, then **Choose CSV**. Use paths relative to the job folder, with no symbolic links. Leave the delimiter blank for comma or enter `\t` for tab.
2. Connect one linear path. Add filters, required-value checks, renames or column selections as needed. Place **Module mapping** immediately before **CSV output**. Link an output dot to the next input dot. Dragging nodes changes their layout only.
3. Select **Edit mapping**, choose a starting template and select **Use template**. **Custom module** lets you supply the installed addon's technical name and model, such as `x_example` and `x_example.site`. The editor also accepts extra fields on standard models.
4. Map a stable source key to required `external_id` without a fallback. **Auto-map** fills empty sources by exact name and can use `id` for `external_id`. Review **Add unmapped** carefully to exclude private fields and source-only columns. Reorder rows to control CSV column order.
5. Choose `copy`, `trim`, `upper`, `lower`, `integer`, `decimal`, `boolean` or `date` (YYYY-MM-DD). Blank inputs use the fallback before validation. A blank source with a fallback creates a constant. Fallbacks are saved in plain text, so keep credentials out of jobs.
6. Select **Apply mapping**, **Save**, then **Validate**. Review counts before **Run job**. Fix invalid values in the source extract or mapping and validate again.

The 16 templates cover contacts, contact tags, industries, products, product categories, units, employees, departments, job positions, employee tags, work locations, projects, CRM tags, campaigns, marketing sources and marketing media. They seed scalar fields. Verify requirements against the installed model. For example, creating products requires a unit relation. See the [catalog profile](../src/erp_migrate/profiles/odoo-catalog.yaml) for external ID lookups. For a company-scoped external ID, insert **Company lookup** before the module. Select the reference column to replace and a comma-separated [lookup file](../examples/studio/sites.csv) with the exact header `company_id,source_id,external_id`. The original `company_id` must be present. Matching is exact and never falls back to another company. Duplicate keys fail setup. Missing keys reject the row. Each workflow can have up to eight lookup steps. Each lookup file is limited to 16 MiB and 100,000 entries. General joins, branching and ERP workflow transitions remain outside the canvas.

## Hand off to the migration engine

Install the separate Python 3.11+ package in a virtual environment from the repository root with `python -m pip install -e .`. From the temporary folder, generate a new YAML file beside each job. This command checks the prepared CSV headers against the saved mapping and refuses to replace a project. It does not contact an ERP server.

```sh
python -m erp_migrate.studio contacts.json --project contacts.yaml \
  --source-id example-site --company NORTH --target-company 1 --cutoff 2026-06-30
python -m erp_migrate.studio custom.json --project custom.yaml \
  --source-id example-site --company NORTH --target-company 1 --cutoff 2026-06-30
```

Keep the source ID, entity alias and company identifiers stable across reruns. The engine derives migration identities from them and the source key. Never copy source database IDs into target relations.

Keep the original input CSV available when exporting a project. The bridge reads its header and follows the company column through renames and field selections. If the input contains `company_id` or `company`, map it to `company_id` or `company` using `copy` or `trim` without a fallback. When both columns exist, use `company_id`. Add this mapping manually if the suggested draft skipped company scope. Keep the column even after filtering so the migration engine can verify each prepared row. The engine uses the source value for filtering and binds the target company separately.

| Scope | Rows selected by the engine |
| --- | --- |
| `--scope company` (default) | Rows matching NORTH in this example. Without a company column, supply an extract isolated to that one company. |
| `--scope shared` | Shared rows with a blank company, or all rows in a shared-only extract without a company column. Use for global records such as marketing sources. |
| `--scope mixed` | Both the selected company and shared rows. Requires a company column that permits blanks. |

The bridge produces one entity and one company mapping. Review the target URL, company, cutoff, scope and model before proceeding. An authorized operator supplies `ERP_TOKEN` via the environment and runs [discovery, mapping and dry-run](../README.md#run-a-migration) against an isolated target with the addon installed. Check metadata, access rights, IDs and relationships before authorizing a separate apply and reconciliation. Restrict access to extracts, jobs, outputs and checkpoints to the migration team.
