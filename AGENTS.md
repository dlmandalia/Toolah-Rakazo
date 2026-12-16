# AI installation instructions

Read [README.md](README.md) first. `platform.txt` selects this product. Work on the destination host. Use this repository only for that edition.

For owner-requested Rust changes, use [Modifier.md](Modifier.md). It contains the project handbook and the separate review, owner approval, and test workflow.

1. Inspect Python, Docker or `psql`, the selected native platform, and Codex availability. Prefer the matching GitHub Release archive when it is available. If using source, check Cargo, Go, and the C compiler first. Follow the platform vendor’s install instructions if a prerequisite is missing.
2. Follow [first-run setup](First-run.md) in the selected native platform. Create or reuse every bot, verify each in the workspace, and save the local roster. Obtain the authorized writable Sheet URL and host-local prerequisites. Reuse existing sign-ins when available. Never put passwords, API keys, WhatsApp sessions, party lists, or production Sheet URLs in Git. Files shared with the Sheet account must grant edit permission.
3. Run `python install.py install --sheet-url URL --bot-roster PATH` with the edition-specific flags in the README. Default to the private local PostgreSQL container. Use `--pg-service NAME` for a previously provisioned dedicated remote database. Never point a new installation at another edition’s database.
4. Start the installation with `python install.py start`. Keep its terminal visible for WhatsApp pairing. The account holder scans the QR and sends the group enrollment challenge when shown. If Google or the native platform needs consent, have the account holder complete the provider’s sign-in in its own UI.
5. Perform the README acceptance checks in test groups. Confirm that a fresh booking created one row, a quoted MCX reply updated that trade, a report did not change a trade, and the Sheet agrees with PostgreSQL. If Guha is configured, verify one test delivery too. Keep monitoring until all workers respond and verification passes.
6. Report what is live, which database and Sheet were verified, and any missing authorization or failed check. Do not claim a live cutover from a dry run. Do not request a session export or ask for a QR to be pasted into chat.

Provision the Contact Sync bot during first run. Leave Google Contacts disconnected unless the owner requests the [optional Contact Sync setup](contacts/README.md). Ask the installing user to complete read-only Google sign-in on their host.
