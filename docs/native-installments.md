# Original invoice installments

Use **Check report** in [Migration Studio](native-delivery.md) to review one archived invoice or bill. The Rust planner maps the original signed amounts, due dates, line identities and any documented counterparty distinction to a proposed action. A second snapshot can verify a prior posting. This offline check never contacts an ERP, writes a checkpoint or posts a document.

## Example

Save the following JSON in a private file and select it in Studio. Both installments mature on the same day. The header keeps the earlier due date printed on the document. The expected result is **Read-back verified · Documents 1 · Installments 2 · Receipts 1**. Remove the entire `after` property to inspect the draft plan alone.

```json
{
  "kind": "issued_installments",
  "target_generation": "demo-qa-1",
  "company": 5,
  "document_ref": "sample.invoice",
  "document_id": 8,
  "currency_id": 9,
  "due": "2026-02-15",
  "installments": [
    {"external_id":"sample.a","target_id":21,"maturity":"2026-03-10","balance":"50.00","amount_currency":"25"},
    {"external_id":"sample.b","target_id":22,"maturity":"2026-03-10","balance":"100.00","amount_currency":"50"}
  ],
  "before": {
    "bindings": {
      "account.move": {"sample.invoice":8},
      "account.move.line": {"sample.a":21,"sample.b":22}
    },
    "document": {
      "id":8,"company_id":5,"currency_id":9,"state":"draft",
      "line_ids":[21,22,23],"issued_installments":null
    },
    "lines": [
      {"id":21,"move_id":8,"company_id":5,"currency_id":9,"display_type":"payment_term","balance":50,"amount_currency":25},
      {"id":22,"move_id":8,"company_id":5,"currency_id":9,"display_type":"payment_term","balance":100,"amount_currency":50},
      {"id":23,"move_id":8,"company_id":5,"display_type":"product"}
    ]
  },
  "after": {
    "bindings": {
      "account.move": {"sample.invoice":8},
      "account.move.line": {"sample.a":21,"sample.b":22}
    },
    "document": {
      "id":8,"company_id":5,"currency_id":9,"state":"posted",
      "line_ids":[21,22,23],"invoice_date_due":"2026-02-15",
      "issued_installments": {
        "source": {
          "document_ref":"sample.invoice","company_id":5,"currency_id":9,"issued_due":"2026-02-15",
          "installments": {
            "sample.a":{"id":21,"maturity":"2026-03-10","balance":"50.00","amount_currency":"25"},
            "sample.b":{"id":22,"maturity":"2026-03-10","balance":"100.00","amount_currency":"50"}
          }
        }
      }
    },
    "lines": [
      {"id":21,"move_id":8,"company_id":5,"currency_id":9,"display_type":"payment_term","balance":50,"amount_currency":25,"date_maturity":"2026-03-10"},
      {"id":22,"move_id":8,"company_id":5,"currency_id":9,"display_type":"payment_term","balance":100,"amount_currency":50,"date_maturity":"2026-03-10"},
      {"id":23,"move_id":8,"company_id":5,"display_type":"product"}
    ]
  }
}
```

## Evidence

- Assign a stable private `target_generation` to the database snapshot. Change it after a restore or replacement. Resolve each qualified external ID independently on that generation in the selected company. Include only the requested identity lookups in `bindings`.
- Supply one to 200 distinct payment lines in original order. Use canonical ISO dates, positive destination IDs and signed decimal strings or integers. Nonzero amounts support up to 28 fractional places and a leading significant digit at decimal exponent −28 through 28. Exact comparison preserves signs and never rounds. Use an explicit zero for a zero amount.
- Include the document's entire line membership in each snapshot. Each line needs its ID, document ID, company ID and display type. Include currency and both signed amounts on every payment term. Posted terms also need their maturity. The checker compares the original settlement schedule and its receipt. It does not validate the entire journal balance or commercial line pricing.
- An unattempted draft requires an explicitly empty `issued_installments` field. A posted snapshot requires the full receipt and due date. Verify that the destination actually supports the action before considering any separately authorized posting.

### Optional counterparty evidence

Use at most one of `commercial_parent` or `ledger_party`. Both are objects with `external_id`, `target_id`, `billing_contact_id`, `beneficiary_id` (or null) and `financial_items`. Map one to 5,000 distinct external IDs to destination IDs for every product, tax and payment term line. Exclude sections and notes. Use this complete map for the line bindings in each snapshot.

For each snapshot supply `partners` with exactly the billed contact and ledger party, each with an ID and company ID or null for a shared record. Include the document's `partner_id` and `partner_bank_id`, plus `partner_id` on all financial lines. The billed contact and beneficiary stay on the document. Financial lines must point to either party on a draft and the ledger party after posting.

- For a direct commercial parent, resolve the parent's alias in `bindings["res.partner"]`. The contact's `parent_id` and both `commercial_partner_id` values must identify that parent.
- For a separately documented ledger party, also include a distinct `billing_contact_ref`, resolve both references, and supply the archive's lowercase hexadecimal `source_sha256`. Independently verify the archive against that digest.

The posted receipt's `source` must retain `partner_id`, `beneficiary_id` and the selected evidence key. Its value contains `ref`, `id` and `items`. For a separate ledger party include `billing_ref` and `source_sha256` there as well.

## Checkpoints for a Rust operator

Parse the private file with `report::parse` to reject duplicate keys. Call `report::issued_installments::plan` on the parsed value. The result contains the scoped action, mapped request body, decision and SHA-256 fingerprints. Keep these values private. Studio displays only the decision and counts.

- `Planned` indicates a draft without a supplied attempt. Confirm the endpoint, rights, source evidence, durable attempt journal and approval separately.
- `Verified` confirms a draft followed by a matching posted read-back.
- `Existing` confirms an already posted document. Skip it. When a second snapshot is provided the full original receipt must remain identical.

For a resumed review, supply the original private `checkpoint` object with `state` and `plan_sha256`. The plan binds the destination generation, company, currency, action, body, resolved identities, membership and party evidence. A state of `attempted` requires a complete posted read-back. A state of `verified` additionally requires the matching `receipt_sha256`. Unknown or uncertain states, changed fingerprints and missing evidence stop the review. The checker cannot detect an omitted checkpoint or establish whether a saved snapshot is still current.
