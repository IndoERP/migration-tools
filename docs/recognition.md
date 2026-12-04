# Original deferred expense and revenue periods

Stage a draft ERPForAll deferred schedule, its journals, their lines and any original funding items. Give each a reviewed external ID. The schedule uses the actual first date, issued period count and positive total amount. The input also preserves the signed original basis, remaining value and nominal period count.

Run `erp-migrate -p project.yaml --company 8 adopt-recognition` or call `adopt_recognition` via local MCP. Use a target credential for an Accounting Manager in the selected company. Each schedule is checked and bound in its own transaction. Repeating a partly completed file resumes through the same business method.

```yaml
recognition_adoption:
  target_company: 8
  input: recognition.jsonl
```

Supply the usual ERPForAll target connection in the same project. Each input line describes one complete schedule. The example uses a signed deferred revenue basis of −100. A posted period recognizes 40, and the original draft reserves 60 for a later date.

```json
{"target_company":8,"schedule":{"schedule_ref":"s.schedule","schedule_id":3,"state":"open","basis":"-100","remaining":"-60","nominal_periods":2,"debit_account":11,"credit_account":12},"periods":[{"move_ref":"s.first","move_id":14,"date":"2024-01-15","amount":"40","posted":true},{"move_ref":"s.next","move_id":15,"date":"2024-04-30","amount":"60","posted":false}],"origin_items":{"s.income":16}}
```

Use an empty object for funding references when the retained schedule has none. Accepted original states are `open`, `closed` and `disabled`. The native ledger verifies the currency, posting state, date and both signed accounts of each recognition entry. The adapter reads back period IDs, original and current state, source items and the next posting date. Later operational recognition uses the reserved journal through the schedule or the journal's standard posting action.
