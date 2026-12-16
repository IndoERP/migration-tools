# Private archived counterparties

Use **Check report** in [Migration Studio](native-delivery.md) to open the [synthetic example](../examples/delivery/private-counterparties.json). The same check is available offline from the connector.

```sh
erp-migration-connect --check-report examples/delivery/private-counterparties.json
```

The expected result is **Private counterparties 1 · Read-back verified**. The check never contacts a server or creates a contact. Keep the original party, any personal fields and the mapping from its source identity in a separate sealed archive.

## Capturing evidence

Use an opaque alias with the exact prefix `__import__.archived_party_` and 32 lowercase hexadecimal digits. Generate the token privately. Never encode a source reference, email or name in it. A packet describes one company and one destination generation.

Capture the target selection metadata for the party type and a fresh alias lookup under `before.bindings`. Keep the matching anonymous read-back under `before.records`, keyed by decimal destination ID. Both maps must be empty for a missing alias. A first delivery requires the single returned ID in `created` and an independently resolved `after` snapshot. For a previously restored identity, put its current snapshot in `before` and omit `created`. Preserve every field shown in the example. Stop if any required field is unavailable or any withheld information is populated.

The optional checkpoint binds the plan to the generation, company, fixed import data and idempotency key. A verified receipt also binds the resolved ID. An attempted operation without a confirmed identity cannot pass the checkpoint.

## Live operator

The Rust target operations `verify-private-counterparty` and `restore-private-counterparty` use `res.partner` and accept only `external_id` in the body. Verification returns a destination ID or null when no alias exists. Restoration requires explicit write authorization. It uses a fixed inactive anonymous record and the same URL-namespace UUID v5 idempotency key as the previous operator. A matching existing identity requires no write. If a response is lost, verify the binding and inspect the receipt before taking further action.
