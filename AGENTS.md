# Working on migration-tools

Keep the ETL engine shared by the CLI and local MCP tools. Treat all source adapters as read-only. Use the project directory for synthetic examples, and a private directory for live migrations, credentials, archives and checkpoints.

Verify ERPForAll model, field and workflow claims against the running target and the official agent kit. Distinguish tested product editions and versions in docs/coverage.md. Use synthetic fixtures and tests for each changed behaviour. Run python -m pytest and python -m build before proposing changes. The human submitter supplies their DCO sign-off.
