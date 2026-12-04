# Reconcile posted analytic facts

Run `erp-migrate -p project.yaml --company 9 audit-analytic` after posting a batch of journal items with full analytic coverage. The `audit_analytic` tool runs the same operation through local MCP. Both use native reads and write a private JSONL report. The project defines the target connection and a scope for the original company and its ERPForAll company.

```yaml
target:
  url: http://erp.localhost:8080
  database: rehearsal
  token_env: ERP_AUDIT_KEY
analytic_audit:
  source_company: 7
  target_company: 9
  crosswalk: reviewed-ids.json
  input: original-facts.jsonl
  output: reconciled-facts.jsonl
```

Use the same `accounts` array as `prepare-analytic`. Add reviewed pairs of source and target IDs for each original journal item, general account and partner, including accounts on historical facts that differ from the journal account.

```json
{"source_company":7,"target_company":9,"accounts":[{"source_account":31,"target_account":51,"source_root_plan":4}],"journal_items":[[11,101]],"general_accounts":[[36,37]],"partners":[]}
```

Each input line contains the original posted journal controls and all its issued analytic rows. Export the original journal identity and company on each fact. Use company-currency signed amounts, an ISO accounting date, exact decimal strings and `null` for an absent partner.

```json
{"source_company":7,"source_item":11,"source_account":36,"date":"2025-01-01","parent_state":"posted","balance":"101.25","facts":[{"id":1,"source_company":7,"source_item":11,"source_axis":31,"source_account":36,"source_partner":null,"date":"2025-01-01","name":"Goods","unit_amount":"2","amount":"-101.25"}]}
```

The result counts each sealed native economic fact once. On each analytic account it compares the signed sums and looks for unique source-to-dimension pairs using the original amount, quantity, date, description, general account and partner. Multiple source dimensions can correspond to different memberships of the same economic fact. Rows with multiple candidates remain ambiguous. The report includes unpaired native memberships even when the amounts balance. Use the `matched` flag and the individual rows before adopting any crosswalk entries.

An unavailable journal, unsealed fact, changed source journal controls, wrong company or incomplete crosswalk fails the run. A successful run replaces the previous output atomically. Keep these inputs and reports private because they contain company accounting information.
