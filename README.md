# Toolaah BBMS

This repository installs one independent WhatsApp booking and delivery edition. `platform.txt` identifies the edition. Each installation owns its WhatsApp linked-device session, queue, PostgreSQL database, Sheet configuration, and local files.

**Installing with an AI agent?** Give it this repository URL and ask it to follow [AGENTS.md](AGENTS.md). The commands below also work directly.

## Prerequisites

- Windows x64 or Linux x64 with Python 3.10 or newer. On Windows, the bundled database uses Docker in WSL 2 under the `Ubuntu` distribution. On Linux it uses local Docker. For an existing PostgreSQL host, install `psql` and configure a dedicated database with a libpq service profile instead.
- The selected platform installed, signed in, and able to answer a test prompt. Use the [first-run setup](First-run.md) to create or reuse the native bots and record their IDs. OpenBot needs Node.js, the installed `openbot-cli.mjs`, and Local scripts enabled on the selected agent. Orca needs its local CLI and booking session. Rakazo needs the local instance at `127.0.0.1:5173` with a configured model and a restricted local login file.
- A signed-in Codex CLI with the Google Drive connector authorized for Google Sheets. Share a writable Google Sheet with that connected account. Provide its URL to the installer. A Sheet URL alone does not grant access.
- A dedicated WhatsApp account and an authorized booking group. The account holder scans the Linked Devices QR. A group owner sends the enrollment challenge if the installer has not already been given the approved group and sender IDs.
- For Guha delivery, supply a reviewed blank allocation XLSX template matching the layout in [Guha.md](Guha.md), plus a separate approved WhatsApp group and sender. Install Poppler and Tesseract on Linux or inside Windows WSL Ubuntu. Delivery Order issuance is pending.
- A release archive contains the platform-specific binaries when available. For a source checkout, have Rust, Cargo, Go 1.26.4 or newer, and a native C compiler on PATH. The installer builds locally when binaries are missing.

Platform setup references: [Orca](https://orca.dev/docs/bots), [OpenBot Local Scripts](https://github.com/nightly-labs/openbot/blob/main/docs/automation.md), [Rakazo self-hosting](https://rakazo.com/docs/self-host/).

## Install and start

Open a local shell in the extracted release or repository directory. Use `python` or `python3`, whichever runs Python 3. Complete [first-run setup](First-run.md) in the platform and use the resulting local roster with your Sheet URL.

```text
python install.py first-run
python install.py install --sheet-url "https://docs.google.com/spreadsheets/d/YOUR_SHEET_ID/edit" --bot-roster "PATH_TO_ROSTER"
python install.py start
python install.py verify
```

Supply these additional flags on the first `install` command where applicable:

| Use | Flags |
| --- | --- |
| Orca | `--platform-cli PATH --workspace WORKSPACE_ID` |
| OpenBot | `--platform-cli PATH_TO_OPENBOT_CLI_MJS` |
| Rakazo | `--rakazo-login PATH_TO_PRIVATE_LOGIN_JSON` |
| Existing PostgreSQL | `--pg-service SERVICE_NAME` |
| Known approved booking group | `--booking-chat GROUP_JID --booking-owner SENDER_JID` |
| Allow all members of that booking group | `--allow-group-members` |
| Guha delivery | `--delivery-chat GROUP_JID --delivery-sender SENDER_JID --delivery-group GROUP_NAME --delivery-group-size COUNT --allocation-template PATH_TO_XLSX` |

The Rakazo login JSON contains `email` and `password`. Create it on the destination host, outside the repository, and restrict it to the service user. On Windows set a restricted NTFS ACL. On Linux use mode `0600`. The installer does not transmit or commit that file. The bundled database publishes no port. An external libpq service should use a dedicated database and a verified TLS connection when remote.

Scan the QR under **WhatsApp → Linked Devices**. If the listener prints an enrollment challenge, send it from the authorized owner phone in the approved group. The terminal stays open while the workers run. The launcher retries an exited worker and reports repeated failures. Use the same `--root PATH` for every command if you choose a custom root. Stop the process with Ctrl+C. Configure the host to restart `start` after a reboot under the same signed-in account.

## Acceptance before use

1. Use an empty writable Sheet and a test WhatsApp group. Start with the owner as the only booking sender. Add real party aliases to the installation’s `party-forms.json` only after verifying their ledger names.
2. Send `Demo Metals 2 peti -1100` in the authorized group. Expect a named premium-booked reply and two peti MCX pending. Quote that reply and send `MCX 151500/kg`. Confirm that the same trade was fixed.
3. Run `python install.py verify` in a separate terminal. Confirm that the audit and pricing rows agree with PostgreSQL. Test an ambiguous party and confirm that it asks for the name without writing a trade.
4. If Guha is enabled, send a synthetic packing list and authorized delivery request in its group. Reconcile the allocations and review the workbook and proforma results before using delivery on live bookings.

Only after those checks should you move an existing number from another listener. Separate installations must retain separate data roots, database destinations, and writable Sheets. Keep the old data root for rollback and reconcile the last confirmed transaction before switching listeners.

## Optional Contact Sync

[Set up daily Google Contacts sync and the Sync now skill](contacts/README.md). Each installer needs one read-only Google sign-in on the host.
