# Toolah-Rakazo production

This branch installs the live booking service for a dedicated WhatsApp number. It handles supported booking, price-fixing and report requests. It keeps the source-code Modifier and the other specialist workflows on the beta branch.

## Start from this URL

If Antigravity receives just this branch URL, install the live booking service on the destination host. Use the matching **v0.1.0** Windows or Linux release from this private repository and verify the archive against its SHA-256 sidecar. Extract it into a separate production folder. Use a number reserved for live bookings. If it was used for beta, stop the beta listener on that number before linking it live, and use a different number for subsequent beta tests. Keep the beta package, session store and database separate.

1. Get the owner's production Google Sheet URL. Reuse the server's authorized Codex Google Drive connection with edit access to that Sheet. Complete its first-time authorization only if needed.
2. Start the live service and open its WhatsApp QR in a visible console. Ask the owner to scan it from the dedicated bot number under Linked Devices. The service accepts direct and group conversations after this scan. There is no trial group or enrollment message.

For installation use Python 3.10 or newer, an authorized Codex CLI with its Google Drive app, and PostgreSQL. A running Docker engine provides a private per-installation database. On Windows that Docker engine runs in Ubuntu WSL 2. If native PostgreSQL is already available, create a new database and restricted login for production, then set up a libpq service and pass `--pg-service`. Reuse existing host approvals and OS prerequisites wherever possible. Do this on the server rather than asking the owner to manually install components.

```text
python install.py up --sheet-url "OWNER_SUPPLIED_LIVE_GOOGLE_SHEET_URL"
```

The default runtime data directory ends in `-Live`. Use the same root for restarts with `python install.py start`. Run the console or host supervisor under the same account that can access the Google connection and WhatsApp device state. Preserve that data root on restart. The launcher supervises failed workers. After the first scan, arrange host-level auto-start under the same authorized account if the host allows it. The Google connection and WhatsApp link can require reauthorization when credentials expire.

## Live booking access

The installer initializes the managed Booking activity, Booking balances and Booking pricing tabs. It also reads the **Booking parties** tab from the supplied Sheet. Use column A for the trading alias, B for the exact ledger party name, and C for an authorized booking operator's international WhatsApp number. Add an operator on an otherwise blank alias row if they may book for multiple parties. Keep that Sheet editable only by trusted administrators. On a fresh Sheet this tab starts empty. Populate party names and operator numbers as business data before accepting bookings, then restart to load them. Do not copy synthetic trades into the Sheet.

Registered senders can send real booking messages directly or from a group containing the bot. The service keeps conversation history, quotes and report access scoped to the original sender and chat. An unregistered number receives an access message. The service asks for missing information without recording a trade. This build uses the Rust booking path and runs independently of the platform's beta AI agents. It does not enable the beta source-modification or specialist routes.

Check startup and PostgreSQL wiring with `python install.py verify`. It does not create a booking. Do not send acceptance or demo bookings through this production installation. Run any acceptance workflow in the separate beta release.

## Beta

[Beta branch](https://github.com/dlmandalia/Toolah-Rakazo/tree/beta) contains the five-role WhatsApp trials. Keep their separately paired listener and data outside production. Promote reviewed changes after their live beta acceptance.
