# Toolah Rakazo production

Rakazo provisions six independent profiles for this installation. Sugriva handles booking, pricing and reports. Guha allocates verified packing-list stock against existing bookings and sends the allocation workbook. File Processing reads PDFs and sends structured evidence for review. Nala drafts business rules. Open Modifier directly in Rakazo for software changes and approvals.

## Give this GitHub URL to Antigravity

Use the latest stable release archive for Windows x64 or Linux x64. Verify its SHA-256 sidecar and unpack it in a new application directory. Install Python 3.10 or newer and use the existing authorized Codex Google Drive connection. Reuse the production PostgreSQL service profile when one already exists. Use Docker for an isolated database on new hosts without native PostgreSQL. Windows Docker builds use Ubuntu WSL 2. Install Poppler and Tesseract on Linux or in Ubuntu WSL 2 on Windows.

### Upgrading an existing server

1. Identify the current application's runtime directory from its launcher or scheduled task. It contains `server.json`, the WhatsApp session directory, and the local queue. Record the current application directory and supervisor settings for rollback. Back up PostgreSQL and the runtime. Keep the current Sheet, runtime folder, database service profile, and Windows user account.
2. Run `python install.py provision-agents --root "EXISTING_RUNTIME"` once from the new package while the old service is stopped. Reuse the host-local Rakazo login already saved for this runtime. When authorizing an existing Rakazo account, pass `--rakazo-login "HOST_LOCAL_PRIVATE_LOGIN_JSON"` with a file already approved on that server. Keep the file private. The installer can provision a managed local Rakazo deployment when the host does not already have one. Authorize the platform's model if no approved account/model is available.
3. Run `python install.py install --root "EXISTING_RUNTIME"` to apply the additive database schema and initialize any missing managed tabs. Edit only the launcher's application path to point to the new release. Run `python install.py start --root "EXISTING_RUNTIME"` under the current service account, and `python install.py verify --root "EXISTING_RUNTIME"` once the workers are running. Keep the old installation and its profile available for rollback. A valid existing linked device is reused.

### First installation

Supply the writable production Sheet URL. Run `python install.py provision-agents --root "LIVE_RUNTIME" --sheet-url "SHEET_URL" --bot-number "+COUNTRY_CODE_AND_NUMBER"` and then `python install.py up --root "LIVE_RUNTIME"`. On a host with native PostgreSQL, supply its dedicated `--pg-service` when initializing the runtime. Scan the WhatsApp QR on the dedicated bot phone once. Configure host startup under that same Windows user or Linux service account.

Modifier runs in Rakazo's native chat. Give that profile a separate development checkout and Rust toolchain in its Rakazo computer when enabling edits. Keep live runtime files and credentials out of that computer. Review and approve changes in the native chat, then make a separate deployment decision.

## Installation and Communications Settings

Supply the writable Sheet URL and the bot phone's international number with country code. On that phone, scan the WhatsApp QR. The bot phone is the account that receives and sends messages. The authorized operator numbers in **Booking parties** are the people who can submit trades.

```text
python install.py up --sheet-url "SHEET_URL" --bot-number "+COUNTRY_CODE_AND_NUMBER"
```

The installation stores `sheetUrl`, `botNumber`, and its other settings in `server.json` in the runtime directory. Stop the service before editing this file. Keep the existing Sheet and database together when upgrading a live installation. When moving to a different bot phone, prepare a separate installation and pair the intended phone. The listener rejects a linked session whose number differs from `botNumber`.

Open the sixth native bot, **Communications Settings**, to review or change `communications/policy.json`. Authorize its file tool to access the installation's communications directory only. If the native platform runs on another host, make this directory available to that board through the platform's approved file access. The admin can also edit the same file directly using [the example](communications.example.json). Rules take effect on the next message without restarting. Inbound and outbound filtering does not grant booking permissions. See [Communications Settings](Communications.md) for supported rules.

## Business access and delivery

The **Booking parties** tab lists the trading alias, canonical ledger party, and authorized international WhatsApp number. Save those numbers as text. An operator can be added on a row with both party columns blank. Use the existing operator registry when upgrading.

The **Delivery access** tab lists the exact business WhatsApp group JID and the operator phone numbers allowed to allocate stock. Each phone must already be registered in **Booking parties**. Put the same delivery group JID on each operator's row. On the server, `python install.py list-groups --root "LIVE_RUNTIME"` lists the linked device's group names and IDs while the live listener is stopped. Use the owner's established delivery group. Restart the service after registry edits. Until a delivery group is configured, the booking listener stays active and Guha can provide read-only advice in Rakazo. No test group or enrollment challenge is part of the production setup. The Communications Settings board can instead set the delivery group and operators in the policy file. Booking aliases remain business data in the Sheet. Leave both access settings empty at setup and configure them later.

Guha reads fixed booking lots from the production PostgreSQL ledger, records allocations and their original booking/bar references there, and projects an audit row to **Delivery activity**. It waits for readback before confirming. On retry it reuses the committed event and its Sheet row. The required stock comes from the packing-list PDF. An operator requests delivery in the approved group, quotes any weight-fixing question, and can request `master allocation`. The packaged blank workbook uses the approved 16-tab layout. Use `--allocation-template` to specify a different approved blank XLSX. Guha confirms allocation separately from inventory dispatch or payment.

Use isolated PostgreSQL, Sheet and WhatsApp test scopes for fictional acceptance messages. Do not use a production workbook for tests.
