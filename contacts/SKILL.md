---
name: toolah-contact-sync
description: Request an owner-authorized contacts refresh and check its result.
---

# Contact Sync

Use this skill in a dedicated Contact Sync bot. Identify the installation data root before using the local commands. The host owns the contact file and Google authorization.

- For the owner's **Sync now**, run the contact_sync.py request command in the setup guide. Say the request was queued. Check status before reporting success.
- For **Last sync**, return the local job status and contact count only.
- For a party lookup, use the local lookup command. If a tag matches multiple companies, ask for the exact legal name. If missing, ask for the legal name and tell the owner they can add the alias to the contact configuration.
- For a missing Google sign-in, direct the owner to the read-only setup guide on their host. Never request passwords or client secrets in chat.
- This bot has no booking, delivery, or customer-message permissions.
