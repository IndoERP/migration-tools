# Migration Studio

Use the Rust desktop editor to prepare a CSV extract for one ERPForAll model. The command-line runner uses the same streaming engine. Both work locally. A separate Python command turns the prepared CSV and saved job into a migration project for review.

## Work on the canvas

Open the sample and choose **Validate** to check 100,000 synthetic orders without writing an output file. The filter keeps 75,000 rows. To try an edit, select **Module mapping**, drag **Require value** above the link from **Filter rows** and enter `ref` in **Required column** in the inspector. Validate again. The new check runs before the mapping and each card shows how many rows passed.

Click a library item to insert it at the selected step, or drag it to choose a position without moving existing cards. Press Escape to cancel a drag. Drag empty space to pan and scroll over a point to zoom. Press **F** or double-click the background to fit the flow. Drag the side panel dividers to resize them or toggle either panel from the toolbar.

| Action | Shortcut |
| --- | --- |
| Find a component | Cmd+F |
| New, open, save, save as | Cmd+N, Cmd+O, Cmd+S, Cmd+Shift+S |
| Undo or redo a canvas edit | Cmd+Z, Cmd+Shift+Z |
| Remove the selected step and its links | Delete or Backspace |
| Validate without writing output | Cmd+Enter |

Use Ctrl in place of Cmd on Windows and Linux. **Run job** writes a CSV. When editing a real project, save the job beside its input file and check the destination path first.

## Discover a source

Choose **Connect source** to inspect technical metadata. Run `python -m pip install -e .` and put the resulting `erp-migrate-discover` executable on PATH before launching the desktop editor. When using a virtual environment, launch Studio from the activated shell. A packaged app can provide the same helper in its Resources directory.

| Source | What to supply | What Studio reads |
| --- | --- | --- |
| PostgreSQL | Host or private Unix socket directory, port, database and a read-only account | A read-only, repeatable-read transaction over the source registry and schema. Remote connections verify the server certificate against system roots. |
| Odoo RPC | HTTPS service URL, database, login and API key or password | JSON-RPC authentication, registry and module inventory, then field metadata for the chosen model. Plain HTTP is limited to loopback. |
| Local backup | Plain SQL, a ZIP containing one root `dump.sql` or a PostgreSQL custom dump | Metadata from standard COPY blocks in the public schema. Custom dumps require a compatible `pg_restore` on PATH. SQL is never executed and the filestore is left alone. |

For a local walkthrough select [registry.sql](../examples/studio/registry.sql), choose **Discover source**, select `x_example.site`, then **Inspect fields** and **Review mapping**. Review the source module, stable identifier, company scope and related models. The draft uses rules based on field names and types, with curated templates for standard models. Check for private fields even if a suggestion looks correct. Sensitive names and relations are excluded from automatic mapping. Credentials go to the helper through standard input and stay out of saved jobs. Keep credentials out of URLs.

Discovery creates a mapping draft. Provide a separate CSV extract with matching headers for row processing. The PostgreSQL and RPC credentials do not carry over to the project. For large SQL and ZIP backups, reading metadata can still require scanning the stream. Unsupported layouts such as INSERT-only dumps require a compatible metadata export.

## Install and try two jobs

From the repository root, use a current stable Rust toolchain with Cargo and Python 3.11 or newer. The desktop build also needs the platform's windowing and graphics development libraries. Skip the desktop install on headless systems.

```sh
cargo install --locked --path studio
cargo install --locked --path flow-core --bin erp-migration-run
python3 -m venv .venv
. .venv/bin/activate
python -m pip install -e .
work="$(mktemp -d)"
cp examples/studio/*.csv examples/studio/*.json "$work/"
cd "$work"
```

Launch `erp-migration-studio` and use **Open** to inspect either JSON job. To open a file directly, press **Ctrl+Shift+O** (**Cmd+Shift+O** on macOS), paste its absolute path and press **Enter**. Opening a job does not run it. The built-in demo uses temporary files. Save real jobs beside private extracts outside the repository.

| Job | Expected result |
| --- | --- |
| [Contacts](../examples/studio/contacts.json) | Read three contacts, keep the two from NORTH, trim names and normalize active flags in `contacts-ready.csv`. |
| [Custom sites](../examples/studio/custom.json) | Prepare two sites in `custom-ready.csv`. Preserve decimal precision, validate dates and supply `UNKNOWN` for a missing region. The example model `x_example.site` is fictional. |

Run each export once, either in the editor or in the terminal. **Validate** checks the whole pipeline without creating output. **Run job** publishes the CSV only after all rows pass. Cancel a running job before closing the editor. To repeat an export, choose a fresh output filename and save the job.

```sh
erp-migration-run contacts.json
erp-migration-run contacts.json --write
erp-migration-run custom.json
erp-migration-run custom.json --write
```

The CLI defaults to validation. Append `--events` for line-delimited progress events. Validation can succeed with an existing output file, but a write refuses to replace it.

## Configure a mapping

1. Create and save a **New** job. Add **CSV input**, then **Choose CSV**. Use paths relative to the job folder, with no symbolic links. Leave the delimiter blank for comma or enter `\t` for tab.
2. Connect one linear path. Add filters, required-value checks, renames or column selections as needed. Place **Module mapping** immediately before **CSV output**. Link an output dot to the next input dot. Dragging nodes changes their layout only.
3. Select **Edit mapping**, choose a starting template and select **Use template**. **Custom module** lets you supply the installed addon's technical name and model, such as `x_example` and `x_example.site`. The editor also accepts extra fields on standard models.
4. Map a stable source key to required `external_id` without a fallback. **Auto-map** fills empty sources by exact name and can use `id` for `external_id`. Review **Add unmapped** carefully to exclude private fields and source-only columns. Reorder rows to control CSV column order.
5. Choose `copy`, `trim`, `upper`, `lower`, `integer`, `decimal`, `boolean` or `date` (YYYY-MM-DD). Blank inputs use the fallback before validation. A blank source with a fallback creates a constant. Fallbacks are saved in plain text, so keep credentials out of jobs.
6. Select **Apply mapping**, **Save**, then **Validate**. Review counts before **Run job**. Fix invalid values in the source extract or mapping and validate again.

The 16 templates cover contacts, contact tags, industries, products, product categories, units, employees, departments, job positions, employee tags, work locations, projects, CRM tags, campaigns, marketing sources and marketing media. They seed scalar fields. Verify requirements against the installed model. For example, creating products requires a unit relation. See the [catalog profile](../src/erp_migrate/profiles/odoo-catalog.yaml) for external ID lookups. Joins, branching and workflow transitions are outside the editor.

## Hand off to the migration engine

From the temporary folder, generate a new YAML file beside each job. This command checks the prepared CSV headers against the saved mapping and refuses to replace a project. It does not contact an ERP server.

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
