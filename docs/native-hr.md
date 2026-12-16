# Check employee directory links in Studio

Open the synthetic [HR packet](../examples/delivery/hr.json) with **Check report**. Its three references include one department parent, one employee parent and one department manager. Two already matched. The third was checked against the original delivery and its independent read-back. Use the same check from a terminal with `erp-migration-connect --check-report examples/delivery/hr.json`.

This offline report prepares deferred links after the directory records have been mapped. It does not import employees, send a request, update a checkpoint or calculate payroll. Use one private packet per destination company. Never store directory snapshots in a shared project.

## Prepare the packet

1. Use `kind` equal to `hr` and identify the `namespace`, target `company` and `target_generation`. Reuse the resolved cutover profile with exactly one selected company, `employee_directory` aliases, entity definitions and `cutover.staged` rows. Keep the three deferred links out of ordinary field mappings.
2. Include normalized source keys in `id`, destination external identifiers in `xid` and mapped company identifiers in `company_id/.id`. A shared department uses an empty company string and cannot name an employee as its manager. Use source keys for `parent_id` and `manager_id`. A null or false link means no relationship. Include archived rows.
3. In `fields`, capture each deferred relation's target model, type and explicit writable status. In `before`, repeat the three scope values. Include departments and all company employees in increasing destination ID order, including records outside the batch. Include the work address or an explicit null for each employee. Mark `employees_complete` true only after reading every page. A snapshot cannot prove its own completeness.
4. Include `xid` for each resolved destination identity. Use numeric destination IDs for existing links. Matching addresses are checked after trimming and lowercasing. A shared address requires `allow_shared_work_emails` and distinct, proven identities. Addresses never select identities.
5. If a checkpoint exists, repeat the same scope and include `employee_link_receipts` for this company. Keep null targets. Any existing receipt locks that relationship. Supply outstanding directory delivery signatures in `pending`. An unresolved delivery requires the original pre-write snapshot and matching verification evidence.

## Interpret the operation

- `dry-run` allows endpoint records that have yet to be loaded. The result is a preview.
- `apply` and `resume` require every endpoint. The planner fills only missing links. It rejects changed links and ambiguous references. To check completed work, include a fresh `after` snapshot and ordered `deliveries` with each original signature and the returned record IDs.
- `reconcile` checks a fresh `before` snapshot and fails on any missing or changed link. Omit `after`.

The Rust API `report::hr::plan` returns private rows grouped by model and field. It sorts owners by external identifier and divides them into chunks of 200 before selecting pending changes. The SHA-256 signature covers the canonical JSON array of `employee-directory`, model, field and the ordered pairs of external identifiers. A verified plan includes receipts for empty links as well. Keep receipts and signatures private. Do not resubmit verified batches.
