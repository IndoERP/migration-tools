# Restore original receipt files

Use `erp-migrate -p project.yaml --company 4 restore-originals` after creating the historical expense report and its receipt descriptions. The local MCP operation is `restore_originals`. Both use the same project and checkpoint. The supported owner is `hr.expense.history.receipt` on targets that provide `restore_upload`, `restore_content` and `action_download`.

Add these settings to the migration project. Set the two environment variables in the launching process to the credentials of an authorized expense-history importer for this database. The target must support session sign-in for that account.

```yaml
original_files:
  manifest: originals.jsonl
  directory: frozen-files
  login_env: ERP_FILE_IMPORTER_LOGIN
  password_env: ERP_FILE_IMPORTER_PASSWORD
```

Each JSON line identifies a single frozen original, its issuing company and its native receipt. For this example, `frozen-files/sample.txt` contains the three ASCII bytes `abc`.

```json
{"company":4,"model":"hr.expense.history.receipt","owner_id":10,"source_system":"legacy","report_key":"claim-1","receipt_key":"scan-1","file":"sample.txt","size":3,"sha256":"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"}
```

The importer checks the local bytes, source identifiers, native receipt, company, size and SHA-256. It uploads nonempty originals as multipart files in an authenticated session. Empty originals use the receipt's zero-byte content operation. It then opens the parent's authenticated download, hashes the stream and checkpoints the permanent attachment ID. The checkpoint contains no session cookie, password or temporary upload ID.

After an interrupted request, repeat the command with the same manifest. The importer re-reads the owner and verifies an existing attachment even if the first acknowledgement was lost. Changed evidence, a replaced attachment or a different download route fails verification. The JSON result counts verified originals, originals already present on the target and total bytes verified.

## Readback after an interruption

Use `erp-migrate -p project.yaml verify-originals` (MCP: `verify_originals`) to read the existing owner, download the bound attachment and compare its size and digest. Missing content fails verification. This command does not stage or bind content, update receipts or create a local state file. `restore-originals` is the separate write operation: it records a pending receipt before the request and rechecks the owner on restart. `status --brief` can inspect those local receipts without signing in.
