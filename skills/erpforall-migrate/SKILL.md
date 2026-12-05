---
name: erpforall-migrate
description: Discover, map, rehearse, migrate, and reconcile a source ERP into ERPForAll using migration-tools.
---

# ERPForAll migration

For a returning project, first call `status_brief` or `erp-migrate -p PROJECT status --brief`. Expand only the affected company or entity. Treat absent generation, time or plan counts as unknown. Use `verify-originals` for attachment readback; `restore-originals` and `resume` can write.

1. Scope the frozen source, target, companies, cutoff, currencies, and mode. Get the source schema through inventory and inspect-source. Use the operator’s named odoo-rust-mcp connection for Odoo. Collect technical metadata ahead of customer data.
2. Copy an appropriate source example into a private working directory. Keep a stable source_id across reruns. For Odoo, inventory installed modules and custom fields. Check field type, relation and company scope against the runtime target and erpforall-knowledge-graph.
3. Run discover, map and plan. Review unmapped fields, similar-name suggestions and excluded rows. Distinguish a company's own records from shared partners and products. For a custom addon gap use erpforall-for-odoo-developers and the ERPForAll addon skill named by the missing feature.
4. Choose opening or native per company. Reconcile each published opening figure to a dated, frozen export. Open items must retain customer, currency, maturity and source document. Check both unfulfilled and uninvoiced quantities. Assign one owner for inventory and ledger effects.
5. Run dry-run then apply on an isolated target. Verify balances, inventory by lot/location, document totals, outstanding invoices and attachment checksums. For an interruption, retain local state and use resume with the same bundle.
6. Run reconcile and account for source exceptions. Publish the specific source version, ERPForAll revision, profile, companies, checks and remaining gaps. Keep raw records and extracted attachments in the authorized project workspace.

## References

- https://github.com/IndoERP/migration-tools
- https://github.com/IndoERP/erpforall-agent-kit
- https://github.com/rachmataditiya/odoo-rust-mcp
