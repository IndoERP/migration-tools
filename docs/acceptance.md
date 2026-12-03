# Cutover acceptance controls

Set independently approved expected counts for each company and entity after applying the cutoff. A count of zero is explicit and valid. A mismatch blocks dry-run and apply before target writes. Reconcile also checks how many target identities or archive entries exist and reads their values. Use a frozen source snapshot for reproducible evidence.

```yaml
acceptance:
  companies:
    1:
      employees: {count: 78}
      journal_lines:
        count: 1200
        groups:
          - by: [account_id/.id, currency_id/.id]
            sum: [balance, amount_currency]
```

Group and measure names are mapped target columns from the same entity. Use fields that exist on the loaded profile. A relation mapped with `/id` is compared using its verified external ID, and `/.id` compares its target database ID. Each group reports counts and source/destination sums using decimal arithmetic. An empty `by` list checks the total across the entire entity. Blank or nonnumeric measures, missing evidence and unequal totals produce an error. Choose technical grouping fields such as account, currency, location and lot that are appropriate for the audience of the report.

The returned `acceptance` object contains the checks explicitly configured. Keep an independent source control report for the cutoff, including domains whose filters intentionally select zero records. The built-in reconciliation also checks individual mapped target values and workflow postconditions.

The archive search supports `target:<model>/<id>`. For example, `erp-migrate -p migration.yaml --company 1 archive search target:res.partner/42` resolves the selected company's verified migration identity. Results include archived copies of the same source record, explicit external-ID references, and attachments with a matching `document_model` and `document_id`. A target ID with no matching migration identity returns an empty result.
