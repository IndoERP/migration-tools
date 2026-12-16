# Check Indonesian payroll contract settings in Studio

Open **ERP delivery → Check cutover** and choose a private, resolved JSON profile. The Rust checker applies the [Indonesian contract policy](payroll.md#indonesian-contract-settings) to the supplied source fields and compares the result with each staged contract. It performs no network requests, payroll calculations, posting or data changes.

Use the `payroll_contracts` alias from [the live payroll profile](../src/erp_migrate/profiles/odoo16-payroll-live.yaml) with [the Indonesian fields](../src/erp_migrate/profiles/odoo16-payroll-id.yaml). Keep the source snapshots, identifiers, decisions and resolved files outside version control.

## Prepare the evidence

1. Key `payroll16.indonesia_contracts` by **source** company ID. Use `defaults` for common decisions and `contracts` for exceptions keyed by source contract ID. Each override must match one staged contract in that company. Scope the policy to the reviewed batch.
2. Key `cutover.staged` by **target** company ID. Include each contract's original key as `id`, its target company as `company_id/.id` and all 16 mapped settings. Add `source_contract` with the original `id`, source `company_id` and fields referenced by the decisions. A source company may also be an ID and label pair. This nested evidence belongs only in the local check.
3. Supply a literal or a single `source` reference for each decision. For the two amounts, a `sum` can name distinct source fields. All components must be nonnegative and exactly representable at the chosen scale. Set eligibility flags using JSON booleans. The corresponding mapped values may also use the strings `"true"` or `"false"`.
4. Use calendar dates in `YYYY-MM-DD` format. Preserve reporting identifiers as strings, including leading zeros. An explicit null or false decision for an optional date or identifier maps to the empty string.

The example below uses invented values. One override changes the PTKP selection and the allowance adds two source fields.

```json
{
  "companies": [{"source": 7, "target": 9, "mode": "native", "cutoff": "2026-01-31"}],
  "entities": {
    "payroll_contracts": {
      "model": "hr.employee.version", "source": "payroll16.live_contracts"
    }
  },
  "payroll16": {
    "indonesia_contracts": {
      "7": {
        "defaults": {
          "id_tax_recipient": "employee", "id_ptkp": "K/1", "id_jkk_risk": "low",
          "id_jkn": {"source": "insured"}, "id_jht": false, "id_jp": false,
          "id_jkm": true, "id_jkp": false,
          "id_minimum_wage": 300, "id_fixed_allowance": {"sum": ["a", "b"]},
          "id_service_start": {"source": "date_start"},
          "id_pkwt_start": "", "id_employment_end": null,
          "id_payroll_tin": "000001", "id_payroll_kpj": false, "id_payroll_jkn_number": ""
        },
        "contracts": {"3": {"id_ptkp": "TK/0"}}
      }
    }
  },
  "cutover": {
    "staged": {
      "9": {
        "scale": 2,
        "rows": {
          "payroll_contracts": [{
            "id": "3", "company_id/.id": 9,
            "source_contract": {
              "id": 3, "company_id": 7, "date_start": "2024-02-29",
              "insured": true, "a": "25.5", "b": 24.5
            },
            "id_tax_recipient": "employee", "id_ptkp": "TK/0", "id_jkk_risk": "low",
            "id_jkn": true, "id_jht": false, "id_jp": false, "id_jkm": true, "id_jkp": false,
            "id_minimum_wage": "300", "id_fixed_allowance": "50.00",
            "id_service_start": "2024-02-29", "id_pkwt_start": "", "id_employment_end": "",
            "id_payroll_tin": "000001", "id_payroll_kpj": "", "id_payroll_jkn_number": ""
          }]
        }
      }
    }
  },
  "acceptance": {"companies": {"9": {"payroll_contracts": {"count": 1}}}}
}
```

A successful check covers the supplied decisions and rows. Independently confirm the eligible contract population, payroll structure assignments, employment periods, approval of the decisions and destination read-back before activation. Use [acceptance controls](native-checkpoints.md#check-a-cutover-before-delivery) to compare each staged count against the reviewed population.
