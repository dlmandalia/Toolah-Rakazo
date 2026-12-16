# Install this edition with Antigravity or another AI agent

**For an Antigravity install request from this GitHub URL, follow [the specialist trial install and WhatsApp test guide](SPECIALIST-TRIAL.md).** Create all five profiles, use a new Sheet and database, and report actual WhatsApp results.

Give the AI this repository URL. It must access the private repository with an authorized GitHub login. Use the latest prerelease for **this repository** and pick the Windows x64 or Linux x64 archive. Verify its accompanying SHA-256 file before extracting. Use the prebuilt archive on a new server.

## What the installer needs

- Python 3.10 or newer and a signed-in Codex CLI with the Google Drive app authorized for Sheets.
- A Google Sheet shared with edit access to that connected Google account. Ask the user for the URL.
- Docker and Compose on Linux, or in Ubuntu WSL 2 on Windows, where the installer needs to provision containers. If the host already has the dedicated PostgreSQL libpq service for this edition, the installer detects it. Keep the Google and platform services on the same host account that will run the bot.
- For a new model account, open the platform sign-in prompt for the account holder. An existing authorized model account can be reused.
- A dedicated WhatsApp number and an approved booking group. Reuse previously authorized group and owner JIDs if available. Otherwise, the one-time group enrollment message establishes them. The QR links the number.

On Windows, run `wsl --list --verbose` before installing Rakazo or using bundled PostgreSQL. If Ubuntu WSL 2 is missing and the server supports it, provision it with `wsl --install -d Ubuntu` from an elevated PowerShell. Complete any Windows-requested reboot and distro initialization, then check `wsl -d Ubuntu --exec docker info` and `wsl -d Ubuntu --exec docker compose version`. A native PostgreSQL libpq service skips the bundled database but does not run the Rakazo application stack.

## Commands

From the extracted archive directory, run these commands under the intended server account. Use the same optional data root for every invocation.

```text
python install.py install --sheet-url "YOUR_WRITABLE_GOOGLE_SHEET_URL"
python install.py start
python install.py verify
```

Run verification after the first approved booking. Keep the start terminal visible so the user can scan the WhatsApp QR under Linked Devices. Existing paired data roots reuse their own session. The installer checks the Sheet before pairing and prepares the three managed tabs with headers. It creates a private PostgreSQL database or uses an edition-specific service profile. The PostgreSQL ownership marker prevents sharing an existing BBMS database between editions.

## Platform steps the installing AI can take

- **Toolah Rakazo** starts a pinned self-hosted Rakazo stack if the loopback port is free and no external Rakazo credentials were supplied. It generates a restricted local account for its own stack and creates its Booking bot. For a previously installed Rakazo service use an authorized host-local JSON login file via `--rakazo-login`. Configure the model in Rakazo if one is missing.
- **Toolah Okra** uses the local Orca CLI to create an isolated folder workspace and a Codex booking chat. Connect Codex in Orca first if the host lacks an authorized model. Keep the Orca runtime online on the account running BBMS.
- **Toolah OpenBot** can use an existing local-script-enabled agent to create its Booking teammate. If no such agent exists, use the OpenBot UI to create a setup agent with an authorized model and enable Local scripts. If more than one setup agent exists, set `TOOLAH_OPENBOT_SEED` to the intended setup agent ID. If OpenBot requires Local scripts approval for the new Booking agent, use its settings and rerun the installer.

Run a safe native prompt in the selected platform before enabling live bookings. Verify the actual WhatsApp reply, the PostgreSQL booking and the Google Sheet row with an approved test trade. Keep the three editions in distinct data roots, use different Sheets and databases, and pair each installation directly.

See the README for the explicit platform overrides and optional Guha delivery settings. Booking can be installed before delivery or contact synchronization is configured. This private Rakazo prerelease is for the live Modifier acceptance trial.
