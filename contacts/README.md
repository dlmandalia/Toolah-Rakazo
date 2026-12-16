# Optional Google Contacts sync

Each edition has an independent copy. Install [gogcli](https://github.com/openclaw/gogcli) and set up its desktop OAuth client. Authorize the dedicated address book account on the installation host.

    gog auth credentials set PATH_TO_DESKTOP_OAUTH_CLIENT_JSON
    gog auth add ACCOUNT_EMAIL --services contacts --readonly

Copy contacts-config.example.json to contacts-config.json in the edition's installation data root. Replace the samples with your account, stable company IDs, exact ledger names, and approved tags. A company can have several tags, and a tag can map to several companies. Use the Google resource ID of the intended recipient. Place their approved international confirmation number first on the Google contact, since the exporter uses the primary number returned by gogcli. Restrict these files to the installation account and keep them outside the Git checkout.

Run python install.py start --build once from the updated source checkout to build the local lookup into Rust. Subsequent starts reuse the local build. With the config present, the installed supervisor starts a deterministic job on first launch and once per calendar day while running, in the host timezone. A partial or failed export leaves the last complete snapshot intact.

    python contacts/contact_sync.py request --dir INSTALLATION_ROOT/contacts
    python contacts/contact_sync.py status --dir INSTALLATION_ROOT/contacts
    python contacts/contact_sync.py lookup --dir INSTALLATION_ROOT/contacts --tag "North"

Create a dedicated Contact Sync bot in your installed Orca, OpenBot, or Rakazo workspace and load [the skill](SKILL.md). Give it the installation root and allow only the three local commands above. Rakazo on a separate host or in a restricted container needs an owner-configured bridge for those commands. The bot queues the job, and the scheduler runs gogcli outside the model. No Google consent is performed by the installer.

Booking shorthand and Guha delivery use the local contact lookup. Ask for the legal company when a tag is unfamiliar or shared. Booking keeps an ambiguous shorthand order as a draft. For other workflows, the agent can run lookup first and use the returned legal ledger name.

The snapshot includes a WhatsApp destination only when the explicit approval matches Google. A changed or deleted number needs review. Customer messages for verified trades, amendments, cancellations, allocations, and weight-fixings are a separate outbound feature. Keep sends disabled until a durable outbox tied to verified events, recipient approval, and actual WhatsApp acceptance are in place.

On an enabled installation the booking group owner can also send **Sync now** as a standalone WhatsApp message. The reply acknowledges the request. Use status to check completion.

Every booking format checks for conflicts between the official party directory and the contacts snapshot before choosing a ledger party. When the nickname conflicts, reply to the clarification with the exact legal company. If the optional directory is enabled and the snapshot cannot be read, the booking worker holds the request until the directory is available. A failed refresh keeps the last complete snapshot readable.
