# Toolah Rakazo production installer

Use the [production guide](README.md) when given this private repository URL. Select the latest stable archive rather than a prerelease. Preserve the existing production runtime, credentials, database, workbook, WhatsApp session and service account when upgrading. Arrange any required account authorization or WhatsApp QR scan with the owner. Verify the installation and announce only what passed. Use a separate workbook, database and WhatsApp scope for fictional testing.

For a new installation, ask for the writable Sheet URL and the bot phone number with country code. Pair WhatsApp using that same phone. For upgrades, add `--bot-number` on the first installer command or set `botNumber` in `server.json`. Keep the current runtime and Sheet. Configure the Communications Settings board with file access to its policy directory.
