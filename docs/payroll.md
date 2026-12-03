# Odoo 16 payroll

Use `builtin:odoo16-payroll` with the ERPForAll Employees, Payroll, Accounting and Payroll History addons installed. The migration principal needs Payroll Manager and the native import and external-ID rights. Work in a private directory. The bundled profile links the employee name and active flag using the employee-directory crosswalk and namespaces source IDs per company. Run the employee-directory profile first when the job and reporting hierarchy is ready, using the same source ID. For later directory enrichment, reuse its payroll employee crosswalk and checkpoint, resolve cross-company organization assignments, and review the employee entity’s `conflict: update` setting before applying additional fields. This allows a historic payslip to follow its employee even when the source’s organization chart contains references to another employer. One frozen snapshot per company includes all slip states and dates through its cutoff. The live-source rehearsal used Odoo 16 via the named MCP adapter. A restored source must expose both the computed header amounts or reviewed rule controls, and the child ID lists used to check slip membership.

| Source | ERPForAll |
| --- | --- |
| `hr.payslip` | Historical Payslips, linked from Employees → Payroll. Source status, paid flag, refund, dates, employee, gross, withholding and net amounts remain available. |
| `hr.payslip.line`, `hr.payslip.input`, `hr.payslip.worked_days` | Separate read-only detail rows retain original totals, unit amounts, quantities, rates, and time. Every source child ID must occur exactly once on its owning slip. |
| Structure, rule, contract, batch and accounting move | Historical reference records shared across the corresponding slips. Source program expressions are fingerprinted. An employee or contract that subsequently moved companies is represented by the identity originally visible on the slip. Its current employer's remuneration stays with that company. |
| `account.move` | One reference per source journal entry. Supply a qualified external ID in `payroll16.journal_xids` to link to an already migrated accounting entry. Payroll history creates no accounting or payment transactions. |

Use `erp-migrate -p migration.yaml audit-payroll` to count slips by status, their details and shared journals. The source-only report lists rules whose signed monetary amount matches each original header on every finalized payslip in its structure. Comparisons require at least one nonzero value. Several rules can match the same header, and an empty list records absence of an exact match. Review the income and deduction classifications independently before setting YTD controls.

Use `erp-migrate -p migration.yaml prepare-payroll` to create a new private `payroll-rule-review.yaml` beside the project. The file lists rule IDs, definition digests and active contract IDs. Its `REVIEW` markers must be replaced before activation. Preserve the original file and save the reviewed policy as a second profile. Keep the project, private policies, state database and evidence outside version control.

A project specifies actual source and target company IDs. The following IDs and dates are synthetic.

```yaml
extends: [builtin:odoo16-payroll, reviewed-policy.yaml]
source_id: example-payroll
source: {type: odoo-mcp, url: "http://127.0.0.1:8100/mcp", instance: example}
target: {url: "http://127.0.0.1:8069", token_env: ERP_TOKEN}
companies: [{source: 7, target: 1, cutoff: "2025-11-30", mode: opening}]
snapshot_dates: {"7": "2025-11-30"}
```

## Tax carry-forward and control totals

Classify every salary rule ID on each structure from the frozen source. Enter the contribution sign for each YTD field. The five fields are `taxable_gross`, `tax_withheld`, `pension_deduction`, `job_expense`, and `religious_deduction`. An empty mapping declares that the rule adds nothing to these totals. A subtotal can appear under several codes, so count its economic effect once. Include archived historical rules. At a midyear cutover, unclassified finalized slips of the current tax year stop the load. Source details retain their booked signs. Positive credit-note lines subtract from YTD by default. Set `refund_values: signed` if the source already negates its refund lines.

```yaml
payroll16:
  tax_rule_map:
    "20":
      "301": {taxable_gross: 1}
      "302": {tax_withheld: -1}
      "303": {}
  totals_by_structure:
    "20": {net_amount: "303"}
  journal_xids:
    "7": {"101": "__import__.already_migrated_entry"}
```

If a reviewed statutory base is stored on the original header, supply a per-structure `tax_header_map`. For example, `{"20": {taxable_gross: {source: bruto_amount, sign: 1}}}` takes the approved original gross base. Remove any salary-line contribution to the same YTD field, and continue to classify every source line. The importer rejects duplicate contribution sources and missing header values.

For shared Odoo structures with different employer treatments, put the complete company-specific `tax_rule_map`, `tax_header_map`, `totals_by_structure`, `refund_values` or `source_fields` under `payroll16.by_company."<source company ID>"`. Each supplied setting replaces that company’s shared setting.

The header mapping reads `net_wage`, and reads `bruto_amount` and `pph21_amount` where present. Each component line is also preserved in its original form. If a customized structure uses a different control total, assign the source rule ID explicitly under `totals_by_structure`. A missing or duplicate control line fails reconciliation. The original header values remain in the source snapshot. Extra supported contract, slip, batch and rule metadata fields can be added through `payroll16.source_fields` using an explicit per-model list. Configure separate currency cohorts for control sums if a company uses multiple currencies.

## Activate contracts and rules

For operational payroll, use `builtin:odoo16-payroll-live`. Assign every selected active/draft contract its approved structure. Set a target code, calculation kind and `affects_net` for each active rule on that structure. Fixed amounts require an explicit amount, and Luau rules require independently authored Luau. Pin each source definition digest to its reviewed translation. A changed definition, unclassified active rule, duplicate code, or missing active-contract decision stops the run. A documented `retired_reason` can close an unused structure, retire a contract mapping, or replace a former rule with the current Indonesian statutory calculation. Contracts with an active mapping must point to an enabled structure.

For salary-rule category totals, map the source category IDs under `payroll16.live."<source company ID>".categories`, for example `{"2": {code: BASIC, name: Basic pay}}`. Rules retain that source category relationship and later formulas can read the previous total in `categories.BASIC`. Expand hierarchical category totals explicitly when a source has nested categories.

For allowances and rates that vary by contract, map each target code to a numeric source contract field in `payroll16.contract_values."<source company ID>"`. For example, `{BASE_POSITION: x_position_allowance}` loads a dated contract value that an independently written salary rule reads as `contract_values.BASE_POSITION`.

Run `dry-run`, `apply`, `resume`, and `reconcile`. Compare every original line and set per-company acceptance counts for income, withheld tax, net, cancellations and journal links. A repeat pass should load zero additional records. Payroll History is append-only. Use a disposable rehearsal database when reviewing tax classifications, control totals and ledger crosswalks before the final import.

### Indonesian contract settings

Use `builtin:odoo16-payroll-id` when installing `l10n_id_hr_payroll`. In addition to the executable structure and contract crosswalks, this profile imports tax recipient and PTKP status, BPJS enrollment, JKK risk class, the local minimum wage, fixed allowances, continuous and fixed-term service dates, employment end, and reporting identifiers. Keep identifiers as text to preserve leading zeros. Empty optional dates or identifiers are represented by the empty string.

Provide reviewed settings in `payroll16.indonesia_contracts` using the source company ID. Use company defaults only where they actually apply to all contracts, and override individual employees' circumstances under the source contract ID. Every field must have a decision after merging company and contract settings. Synthetic example:

```yaml
payroll16:
  indonesia_contracts:
    "7":
      defaults:
        id_tax_recipient: employee
        id_service_start: {source: date_start}
        id_pkwt_start: ""
        id_employment_end: ""
        id_jkn: {source: bpjs}
        id_jht: {source: jht}
        id_jp: true
        id_jkm: {source: jkm}
        id_jkp: false
        id_jkk_risk: low
        id_payroll_tin: ""
        id_payroll_kpj: ""
        id_payroll_jkn_number: ""
      contracts:
        "3":
          id_ptkp: TK/0
          id_minimum_wage: 5000000
          id_fixed_allowance: {sum: [x_competence_allowance, x_position_allowance]}
```

For custom contract fields, add them to `payroll16.source_fields.hr.contract`. Match enrollment and eligible fixed-pay fields to the source employer's scheme before cutover. Importing operational configuration for future runs leaves each historical slip's original calculation intact.
