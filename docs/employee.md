# Employee directory

Use `extends: builtin:odoo-employees` and map each Odoo company ID to one ERPForAll company ID. Install the ERPForAll `hr` addon first. The target principal needs the directory create/write permissions (for example, the HR Manager group) plus access to migration external IDs. The Odoo user should have read access to employees, archived employees, departments and jobs for the selected companies.

The profile loads departments and positions, then employees and their department/job references. It follows up with department parents, department managers and employee reporting lines. A manager can arrive later in the same file. Preflight detects cycles, absent managers, conflicting identifiers and cross-company links. Reconciliation reads back each relationship. The source employee ID is the identity key. Equal names are supported. An existing destination employee with the same work email and a different migration identity blocks the import for review. Emails are compared within each company, including inactive employees.

The default employee data consists of the name, active flag, work email and phone, department, job and manager. The source adapter projects only the fields the profile requests. Keep the SQLite ledger private because it contains work contact details for replay and comparison. Use read-only Odoo credentials for the source. Public examples and tests contain invented people and email addresses. A customer-specific extension can introduce contracts or a payroll migration as a separate project with its own permission and reconciliation checks.

## Run the example

Copy `examples/employees` and edit its target URL and company mappings. Set `ERP_TOKEN` using your deployment's secret provider. Run these against an isolated target for rehearsal.

```sh
erp-migrate -p examples/employees/project.yaml plan
erp-migrate -p examples/employees/project.yaml dry-run
erp-migrate -p examples/employees/project.yaml apply
erp-migrate -p examples/employees/project.yaml resume
erp-migrate -p examples/employees/project.yaml reconcile
```

For a live Odoo connector, replace the file source with `{type: odoo-mcp, url: ..., instance: ...}` using the documented transport options. Each company uses its own source context. For a restored PostgreSQL database, check the source column report against your release; some versions delegate employee fields to a version or resource model. Resolve nonphysical fields via Odoo MCP or a reviewed export.

## Verification

On 2026-12-03, Odoo 16 MCP metadata exposed all mapped fields and hierarchy links on `hr.employee`, `hr.department` and `hr.job`. The real ERPForAll import used the synthetic Odoo-shaped CSV example, two active companies, three departments, three jobs and four employees. One employee was archived. Three department managers, one parent department and two employee reporting links passed target read-back. Resume loaded zero additional records. Scoped JSON-2 reads retrieved three employees for company 1 and one for company 2, including the inactive record.

For repeatable live verification, the opt-in test `tests/test_hr_live.py` consumes this example. Set the disposable ERP target and company IDs described in that file, then run `pytest -q tests/test_hr_live.py`.

When distinct employees intentionally share a work mailbox, set
`employee_directory: {allow_shared_work_emails: true}` in a project extending the
employee profile. Each employee keeps their own source identity. An existing target
record using the same address must carry one of that company's expected migration
identities before the loader can proceed. The default rejects repeated source addresses.
