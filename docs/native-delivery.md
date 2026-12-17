# Native delivery and recovery

Studio can deliver a **single company, one model and one reviewed packet** through ERPForAll JSON-2. Use the [QA-only example](../examples/delivery/profile.json) with an isolated, disposable local installation. Disable scheduled work and outgoing messages there. Confirm the company, database, record rules, required fields, defaults and import permissions on that installation before preparing the packet.

Keep the operator profile and checkpoint folder private. Select them independently of the project. Use environment variable **names** for credentials and never put tokens in the project, CSV or profile. The delivery section of a profile for both QA and a subsequent authorized destination has this shape.

```json
{
  "model": "res.partner",
  "batch_size": 200,
  "qa": {
    "url": "http://127.0.0.1:8070",
    "database": "demo_qa",
    "company": 1,
    "token_env": "DEMO_QA_TOKEN"
  },
  "target": {
    "url": "https://erpforall.example.id",
    "database": "demo_stage",
    "company": 42,
    "token_env": "DEMO_STAGE_TOKEN"
  }
}
```

QA requires HTTP on loopback. Remote destinations require HTTPS. Configure separate databases and token variables. Confirm the endpoint behind any port forward. Omitting `target` disables Apply and makes Reconcile read QA. Adding a destination later changes the plan and requires fresh QA.

## Mapped packet

The delivery boundary consumes UTF-8 CSV with a header and at least one record. Studio prepares this file internally. For a synthetic model with a name and a partner relation, one example is shown below.

```csv
id,name,partner_id/id
demo.row_1,First,demo.buyer
demo.row_2,Second,
```

- Supply a unique qualified external ID in `id` and at least one distinct mapped field. Studio derives each ID from the source identity, company, entity alias and stable keys.
- The source mapping includes the original `company_id` for scope validation. Studio removes it from the packet. Delivery binds `company_id/.id` independently on each endpoint and checks it again on read-back. The selected model needs a writable company relation to `res.company`.
- Use text, selection keys, booleans, dates, UTC datetimes, integers, decimal or monetary amounts. Deliver selection keys after translation. Numeric comparison uses decimal coefficients and exponents. Blank values are checked against the actual stored values.
- Supply qualified external IDs for many-to-one fields. For many-to-many fields, the packet accepts a quoted, comma-separated list of distinct external IDs when already resolved. Use the field name or `field/id`. A profile reference converts a single source key to an external ID. Raw destination IDs, nested lines and unresolved references are rejected. Each related row must be accessible in the selected company or shared.
- Workflow states, approval fields and internal metadata are excluded. Sales and purchase headers must read back in draft. Use dedicated workflows for postings, stock balances, payments, reconciliation entries, payroll, protected models and document lines. No transition or approval action runs in this path.

## Operator sequence

1. Prepare the packet and review the selected scope and counts. Keep the mapping, packet, plan and checkpoint location stable. Use one trusted local checkpoint folder per packet. Never share folders between independent writers.
2. Select QA explicitly. The engine snapshots and verifies the exact prepared bytes, checks metadata, validates input values and rejects duplicate external IDs before the first load. Existing exact matches count as verified. A different value or company stops the run. Delivery only submits missing records. Prevent concurrent changes to this range of external IDs while a delivery runs.
3. Apply requires a separate operator decision and a complete QA receipt for the exact plan and packet. The engine compares selected field types, relation models and requirements. It resolves external IDs on the destination again. An earlier QA database ID never identifies a destination record.
4. Reconcile reads every selected record and compares identity, company, mapped fields and resolved references. Progress counts rows after verification. This check covers the packet only. Complete the separate business reconciliation for balances, totals, related documents and side effects.

Batches default to 200 rows and accept 1 to 1,000. The packet check limits a batch to 16 MiB of decoded cells plus framing allowance. Reduce the batch size and repeat QA if needed. The input snapshot uses temporary private disk space. Duplicate detection keeps fixed-width keys in memory and moves to a disposable SQLite index after 524,288 keys. Reserve room for both before starting.

## Interruptions and conflicts

The local `delivery-v1.json` receipt tracks QA and destination progress independently, including a digest of the ordered target identities. It contains counts, flags and digests. Protect it as private evidence. The receipt assumes a trusted operator directory. The operator must authorize each write stage separately.

The writer locks the checkpoint directory and durably marks the batch pending **before** sending a load. It persists a digest of the returned IDs, checks them against external IDs and reads back the values before clearing the pending flag. A cancelled run can leave committed batches. A lost reply or incomplete response stops the run.

Stop and inspect the target and receipt after an error. Keep the same checkpoint and never delete the pending flag to force a retry. When explicitly authorized to resume the same stage, Studio rechecks all previously verified rows and the pending batch. Missing records in a protected batch, conflicting values or a changed verified identity stop the run. A pending batch that now matches exactly, including any confirmed response IDs, can be adopted without replay. A failed QA recheck invalidates the earlier success. A changed source packet or endpoint needs investigation, then new QA in a separate directory once the earlier result is resolved.

## Try the desktop workflow

Copy [the contact project](../examples/delivery) to a private folder. Open `contacts.studio.json` and select **Company contacts → ERP delivery → Choose profile**. In the private copy of `profile.json`, set an absolute checkpoint directory and the isolated ERP endpoint. Supply the token through the named environment variable when launching Studio. Keep the endpoint available throughout the test.

**Prepare packet** works with the saved input CSV. To read Odoo during preparation, supply a [native extraction request](native-connectors.md) in the optional `source` property. Select exactly the same single company as `source_company` and include `company_id`. The profile must identify the selected workflow. The mapped columns include `company_id` and the ordered `keys` used to generate the stable identity. Keep the same `source_id`, `alias` and keys across runs. Changing them can create duplicate business records under different external IDs.

Optional `selections` maps each output field to a dictionary of source values and target keys. An unlisted value stops preparation. Optional `references` maps a field to the alias of an already delivered entity with a single key in the same source and company. For instance, `{"references":{"parent_id":"organizations"}}` resolves a source parent key through that alias.

Choose **Run QA** and type the local database name. If the profile also specifies a destination, **Apply to ERP** becomes available once QA is verified. Check the destination and confirm its database name separately. **Reconcile** reads the mapped fields back. Counts on the stage cards come from actual work. QA and destination counters advance on verified batches. A moving indicator with no total means the job is still measuring or waiting for a reply. **Stop** requests cancellation at a safe boundary. Opening a project, running local validation or using the built-in MCP server cannot start delivery.

## Existing projects and cutover

- **Inspect checkpoint** opens a legacy SQLite ledger read-only and reports verified, archived, unresolved, in-flight and incomplete work. It leaves the schema and receipts intact. To guard a new entity against a previous run, bind the private profile's `legacy` object to the original absolute `path`, `namespace`, `snapshot`, `generation` and optional `target_id`. Keep its companion lock. Studio checks the source, company, destination, run status and receipt digest. Existing receipts for the alias require separate reconciliation. Do not rename the alias to repeat an earlier import.
- **Check cutover** validates a resolved JSON plan with an `entities` object. **Opening files** uses a separate [preparation profile](../examples/cutover/prepare.json). Copy the three referenced CSVs with it to a private folder. Studio groups ledger, stock and order inputs, then verifies six local tables in a content-addressed directory. Neither action posts entries or imports balances.
- Projects tagged with a catalog or provenance file open in review mode. A locally registered, fingerprinted verifier can check one workflow or the entire project offline. Successful historical comparisons do not authorize delivery. Prepare a fresh business selection with current source and destination checks before any new migration.
- **Migration status** reads the registered verifier's local checkpoint. **Check all** lists matches and holds for the whole project. Search, select **Stopped** and group **By reason** to locate holds. Group totals include all matching pages. The project cards always show the full run.

A historical namespace, snapshot or generation change invalidates the QA receipt even if the exported bytes are identical. For a mixed batch, Studio records which rows already existed and their identity digest before loading the missing rows. Older pending attempts without sufficient identity evidence stop for manual inspection. Freeze concurrent imports to the same external IDs for the entire run. The checkpoint lock covers one directory and the ERP load operation can update an ID created concurrently elsewhere.

## Isolated QA for a saved selection

In the project, press Ctrl/Cmd+J or K to select the next or previous workflow in the filtered order. Ctrl/Cmd+D opens **ERP delivery**. Ctrl/Cmd+B checks all saved evidence offline. See [checkpoint checks](native-checkpoints.md) for ledger and cutover coverage.

An operator can opt specific review workflows into a local rehearsal. Only install a trusted reviewer. In the private, owner-only file `~/.config/erp-migration-studio/reviewer.json`, set `project` and `executable` to absolute paths, `sha256` to the executable digest and `local_qa_workflows` to a list of one-based workflow numbers. Omit this list to disable rehearsals. A project cannot register an executable. The reviewer must independently pin the selected workflow, its inputs, the source and the disposable environment.

1. **Check live data** (Ctrl/Cmd+L) calls `refresh` with the project path and zero-based workflow index. It may read live systems. Confirm the scope and number of eligible records.
2. **Run local QA** (Ctrl/Cmd+R) opens a separate confirmation. Escape cancels. **Confirm local QA** (Ctrl/Cmd+Enter) calls `rehearse` for that selection. Keep Studio open while the reviewer creates, tests and removes its private local copy. The copy counter tracks compressed bytes transferred. The reviewer must keep background jobs and outbound mail disabled.
3. Studio requires a successful process exit and a final progress event with a positive count, all candidates verified and none held. A preview ends at `target`. A rehearsal ends at `receipt` after read-back and cleanup. A live check of an existing delivery may finish at `receipt` after read-back. If the process stops, inspect the private attempt record before any further action.

## Registered destination

Delivery from a review project is disabled by default. To enable it for approved workflows, register `delivery_target` (a short, unambiguous destination label) and `delivery_workflows` (one-based workflow numbers) in the same private reviewer file. These settings are independent of local QA. The destination and all permissions must be enforced by the trusted reviewer. Never take a URL or executable path from a workflow.

1. Open **ERP delivery**. Use **Review live write** (Ctrl/Cmd+Shift+A) to check the selected workflow and target. Escape cancels.
2. **Confirm live write** (Ctrl/Cmd+Shift+Enter) invokes `apply-efa` once. The reviewer must recheck authorization, source, destination, application version and the matching QA receipt. It must record the attempt before any mutation and reject duplicate attempts. Keep Studio open until read-back and reconciliation finish.
3. **Verify destination** (Ctrl/Cmd+Shift+Y) invokes `verify-efa` independently. It must only read data. Both commands take the project path and zero-based workflow index. Both require a successful exit and a complete `receipt` event. Treat a missing receipt as unconfirmed. Inspect the operator journal before taking further action.

After a successful delivery, remove the workflow from `delivery_workflows` and register it in `verification_workflows` to retain read-back access without the write button. Verification takes priority if both lists contain a workflow. Remove the local rehearsal registration too when a one-use QA receipt is already sealed.

A reviewer that implements both `ticket-cases` and `ticket-hours` can opt in with `"service_checks": true`. **Service history** checks archived ticket conversations, files, access grants and service-hour statements. Only aggregate counts are shown. The two archives can cover different populations and must be checked independently.

Set `"source_changes": true` in the private registration to enable **Check source changes** from any archived workflow. The pinned reviewer receives `source-window <absolute-project-path>` and reads the live source for the whole project without writing to either ERP. The first verified run establishes a private baseline. Later checks show newly visible, changed and no longer visible records. A change in visibility alone does not prove a deletion. The reviewer must fail if the source moves during a check and finish with one aggregate JSON line on success, for example `{"status":"verified","models":3,"records":42,"entered":1,"changed":2,"no_longer_visible":0,"baseline":false}`. The initial baseline uses `true` and zero changes.

Studio sets `STUDIO_SOURCE_PROGRESS=1` only for this command. Reviewers may return the summary alone or first stream one JSON line per completed model, such as `{"stage":"source","pass":1,"models":1,"total":3,"records":12}`. Stream two consecutive passes, numbering models from 1 and resetting the cumulative record count at the start of each pass. Both passes must finish with the same totals as the summary.

### Review dependencies

In **ERP delivery**, run **Live data → Check source changes** before **Review dependencies**. The source check compares consecutive captures. The dependency review uses the last capture and the migration baseline designated by the registered reviewer. Rerunning the source check alone cannot clear outstanding mappings. Review counts can overlap. They never enable a live write or mark a workflow as delivered.

To opt in, set both `source_changes` and `operational_delta` to `true` in the private registration. Studio runs the pinned reviewer with `operational-delta <absolute-project-path>`. It must use read-only connections and return a single JSON object of at most 4 KiB, with numeric counts and no identities, message text or credentials. A minimal response looks like this.

```json
{
  "status": "read_only",
  "window": {"status": "verified", "baseline": false},
  "projects": {"processed": 12, "unmapped": 3, "access_differences": 2},
  "sales": {"lines": 5, "missing_order": 1, "time_rows": 20, "time_missing": 4},
  "support": {"tickets": 4, "missing_history": 3, "missing_portal_access": 2}
}
```

Access differences count mapped project records only. Order gaps count sales lines, even when several lines share an order. Portal gaps count tickets with one or more missing reader permissions. A record that leaves the source scope must never trigger a deletion.

## Offline report checks

In **ERP delivery**, choose **Check report** and select one or more private JSON files of up to 64 MiB each. The worker opens one file at a time, shows progress and stops at the first error. Results follow the order returned by the file chooser. A plan without a receipt remains a plan even if every check completes. The check reads a local file, rejects duplicate keys and displays counts. Always verify extraction coverage and the dates and companies in both snapshots before interpreting the result.

The command `erp-migration-connect --check-report FILE` runs the same offline check and prints a JSON summary. A failed comparison exits with a nonzero status. This command does not accept write flags.

- [Service history](native-service-history.md) checks service orders, receipts and historical timesheet deliveries.
- [Directory links](native-hr.md) checks deferred department, job and manager links and their receipts.
- [Payroll control review](native-payroll-audit.md) intersects possible control rules across final slips.
- [Analytic audit](native-analytic-audit.md) reconciles account mappings, dimensions and economic totals.
- [Bank and payment history](native-history.md) checks linked accounting records and adoption receipts.
- [Issued tax](native-issued-tax.md) checks tax line ownership, signed amounts and receipts.
- [Purchase bill origins](native-purchase-bill-origins.md) checks links and installment schedules.
- [Original partial allocations](native-original-allocations.md) checks the open settlement evidence and exact amounts.
- [Private counterparties](native-private-counterparties.md) checks anonymous archived identities.
- [Installments](native-installments.md) checks payment schedules and the receipt for an issued document.
- [Legacy units](native-legacy-units.md) checks parent units, shared external IDs and additional units on product variants.
- [Stock planning](native-stock-plan.md) checks move order, lots, returns and recovery from partial delivery.
- [Recognition](native-recognition.md) checks deferred revenue and expense schedules against recorded evidence.
- For a [quotation](native-quote-identity.md), use `quote_identity` to verify the staged header, line membership and which external ID resolves to the order.
- For [inventory](native-stock-dates.md), use `stock_dates` to verify transfer and valuation timestamps, including recognition dates in each applicable time zone.
- For a previously sealed chart comparison, choose `balance-gate-<sha256>.json` alongside its original `odoo-chart-<sha256>.json`. Both names must match the file contents. The checker reads only that named sibling, verifies both trial balances, and independently recomputes every account code, type and amount discrepancy. An accurate record of a past mismatch still fails the balance check. Older receipts missing a database generation are labeled accordingly. These checks cover the archived period only.

- For [monthly ledger controls](../examples/delivery/periods.json), supply `kind` equal to `ledger_periods`. Normalize both sides to the same company, month, account and currency identifiers. Use decimal strings and a shared precision of 0–38 decimal places. Each key may appear once per side. Differences in line counts and movements are checked separately from closing balances. A discrepancy carries forward through active months of that company even if the account goes dormant.
- For [analytic allocations](../examples/delivery/analytic.json), use `analytic_projection`. Supply the source and destination company IDs, a one-to-one account mapping with source root plans, source distributions and projected results keyed by source record ID. Use positive numeric IDs and percentages with at most six decimal places. Composite keys use comma-separated IDs. The check reports missing, unexpected, invalid or changed rows.
- For an expansion check, supply `request`, `summary` and `expanded` without a top-level `kind`. Use the same report, companies, dates and options, changing only `unfold_all` from false to true. For Partner Ledger also include `partner` with `columns` holding the three zero-based debit, credit and balance positions in each row's cells and `pages` containing every additional page with its `parent`, `offset` and `lines`. The opening row does not count toward page offsets. Without those details, extra page markers indicate partial coverage. Expansion checks internal consistency only.

### Historical checks and recovery

The private reviewer registration accepts an optional `domain_checks` array.
For example, use `["payroll", "ledger", "stock", "mail", "recovery", "approvals", "marketing"]`
or a subset implemented by the registered reviewer. Omit it for workflow-only
review. Unknown or duplicate names invalidate the registration. A project file
cannot register a command or enable source access.

**Check all** runs the saved workflows first, then each registered offline
check. **Archive checks** runs just those checks. The reviewer receives
`domain-<name> <absolute-project-path>` and returns one aggregate JSON object
of at most 4096 bytes. A completed comparison with differences still exits
successfully and appears in amber. An invalid or incomplete comparison stops
the run. The workflow totals exclude these archive counts. Matching a past
checkpoint does not establish the current destination balance.

```json
{"domain":"ledger","status":"differences","processed":8,"exceptions":1}
```

Use `verified` for zero exceptions. The mail result also requires unsigned
`inbox` and `outbox` counts. For recovery, implement `recovery-plan` to show
paused file and ticket counts, including started tickets without a receipt.
The plan does not transfer files or change the pause state.

```json
{"status":"paused","files_planned":4,"files_completed":4,"files_remaining":0,"tickets_planned":3,"tickets_completed":2,"tickets_remaining":1,"tickets_started":1}
```

**Capture mail metadata** is a separate, explicit online action enabled with
`"mail_capture": true`. It calls `mail-capture` with `STUDIO_MAIL_PROGRESS=1`.
The reviewer emits newline-delimited progress objects with increasing `done`
and a fixed positive `total`, followed by the aggregate mail result. The
processed count must match the final total. The operator owns private,
resumable storage. It must exclude addresses, message bodies and display
names, and must never send mail. This action never runs through **Check all**.

### Online verification

Add `"destination_checks": ["files", "tickets", "approvals", "ledger", "qa"]` or a subset
to the same private registration to enable **Live checks**. Each menu item
starts one read-only operation. **Check all** never starts these requests.
Select **Verify Files** to verify ownership, content and access, **Verify
Tickets** to verify completed service records, **Verify Approvals** to
compare current reviewer assignments, or **Verify Ledger** to compare posted
movements by report and cutoff against the source. The reviewer owns the trusted endpoint
and company boundaries. A verification registration grants no delivery rights.

In ERP delivery, press **Ctrl/Cmd+Shift+J** for the ledger,
**Ctrl/Cmd+Shift+U** for approvals or **Ctrl/Cmd+Shift+E** for
reconciliation QA. The shortcuts require a registered check and an idle
operator. They stay inactive during text input or a pending confirmation.

**Run reconciliation QA** calls `verify-qa` for a read-only comparison of
reports and reviewer assignments in an isolated local copy. The operator
must clean up its copy before returning the final result. Studio waits for
the operator to finish. Any difference fails this diagnostic and leaves
the counts visible. A match does not issue a delivery receipt or grant
permission to apply a packet.

The reviewer receives `verify-<name> <absolute-project-path>` and
`STUDIO_READ_PROGRESS=1`. Emit the same bounded progress stream used by mail
capture, followed by the aggregate result for that name. Never return
addresses, IDs, attachments, ticket text or employee names. A nonzero exit,
unexpected result, missing final count or changed scope invalidates the run.
A completed comparison can report differences even when transport succeeded.

To show the cause of each difference, include an optional `reasons` object
in the result. Count each exception once. In a nonempty breakdown, counts
must be positive integers that sum to `exceptions`. Use only the keys for the
corresponding domain.

| Domain | Reason keys |
| --- | --- |
| `ledger` | `profit_loss`, `balance_sheet`, `trial_balance`, `partner_ledger` |
| `approvals` | `self_review`, `employee_unmapped`, `employee_inactive`, `employee_unavailable`, `owner_without_user`, `owner_identity`, `owner_access`, `reviewer_identity`, `reviewer_access`, `reviewer_mismatch`, `manager_mismatch` |
| `qa` | `ledger`, `approvals` |

For approvals, compare the assigned reviewer separately from the requester's
ability to submit a document. Include both `readiness` and `candidates` to
show the access breakdown. Count affected assignments using positive integers
under `owner_without_user`, `owner_identity` (ineligible source account) or
`owner_access` (ineligible destination account). Omit zero counts. The sum
cannot exceed `processed`. These counts may overlap reviewer differences.
`candidates` counts vacant slots to review in QA for employees without a
login. It cannot exceed either `owner_without_user` or the `manager_mismatch`
count. No account or assignment changes occur during this check.

A ledger result with differences can also include an `attribution` object.
Report unsigned counts for `components`, `gross_only`, `net`,
`unexplained_accounts` and `unexplained_partner_accounts`.
The historical component count must equal the sum of gross-only and
net-impact components. Measure the remaining movement by account and
partner group after matching historical evidence independently of the
current differences. Explaining all movements leaves the comparison
status and exception counts unchanged.

For example, this completed stream records a failed reconciliation with
two report differences and one reviewer exception.

```jsonl
{"done":9,"total":9}
{"domain":"qa","status":"differences","processed":9,"exceptions":3,"reasons":{"ledger":2,"approvals":1}}
```
