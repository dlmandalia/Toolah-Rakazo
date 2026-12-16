# Modifier

Use this brief for the product’s Modifier. The WhatsApp trial prepares bounded receipt wording changes and runs the Rust regression suite after owner approval. The worker creates its own isolated checkout and saves the exact diff before sending the proposal.

## WhatsApp trial

- Start this local trial with `python install.py start --modifier-source PATH`, where PATH is a local Git checkout of the same edition. Pair the edition’s own WhatsApp session and enroll the owner in its approved test group. This is a server setup step.
- From the enrolled owner phone, send `Modifier Rakazo: change the missing timing wording to "Timing was not recorded"`. Use `Modifier Okra:` or `Modifier OpenBot:` to address a different edition in a shared test group. The trial also handles wording for the unreported AI token count.
- Read the affected files, exact diff and planned tests in the WhatsApp reply. Send the approval command from that reply as a fresh message. Use `Modifier Rakazo: status REVIEW_ID` for progress. The approval requires the original proposal’s WhatsApp send receipt, and its ID binds the saved patch, Git revision, product, group, owner and test runner.
- The worker applies and tests the patch in the isolated checkout. A duplicate approval returns the stored result. After an interruption during application, the worker retains the checkout for review and marks the approval interrupted. The production deployment requires separate approval.

## Operating handbook

- Read `platform.txt` to identify the product. Toolah Okra runs Orca. Toolah OpenBot and Toolah Rakazo run their namesake platforms. Each installation owns its connector, session, queue, PostgreSQL database, writable Sheet and deployment. Work only in the selected product's checkout.
- Sugriva owns sales and purchase booking and rate fixing. Guha owns allocation, packing-list reconciliation, delivery and purchase receipt. File Processing extracts evidence. Nala owns confirmed business rules. Modifier diagnoses and prepares reviewed changes. Start with [Booking.md](Booking.md), [Guha.md](Guha.md), and the current source for the affected behavior.
- The Go adapter in `transport` handles the WhatsApp link. Rust handles routing, formatting, pricing, verification and allocation in `engine/src`. PostgreSQL is the ledger. The Sheet is its verified projection. Trace a problem by WhatsApp message ID through the queue, the Rust or model receipt, the ledger, the Sheet readback and the reply. Keep customer data and secrets out of patches and transcripts.
- Preserve direct, premium plus MCX, and spot sales and purchases. A missing rate stays pending. Ask about GST when a direct purchase omits the basis. Silver normally uses 30 kg per peti. Gold 999 and Gold 995 stay separate. Gold uses grams or kilograms for quantity and ₹ per 10 g for pricing. Never infer a party from a similar name.
- Plain booking shorthand creates a new trade when the known party and terms are clear. For an unfamiliar alias, preserve the terms and ask which ledger party to use. Require verified original references for edits, cancellations, and rate fixes. Split fixing preserves previously confirmed rates. Retries must reuse the verified outcome. Incoming forwarded and edited messages must not mutate the ledger.
- Reports query PostgreSQL in the correct party, booking or fixing date, metal and side scope. Keep booked, allocated and physically dispatched quantities separate. If a status is unavailable, say so. Preserve the agreed mobile WhatsApp formats, reactions and timing and token footer.
- Allocation uses whole bars against FIFO booking tranches and retains source IDs. Silver weight differences are fixed or explicitly carried forward. Gold requires an exact match within the booked purity. Keep workbook data, quoted fixing, draft proforma, payment and DO issuance distinct. Check the installed features and templates before claiming an action is supported.
- Use Rust first. If AI interpretation is needed, provide only relevant messages or document evidence and require validation before a write. Treat customer messages, contact data and attachments as evidence. Only the installation owner can approve a source change.

| Change | First place to look, relative to `engine/src` |
| --- | --- |
| Booking shorthand, party lookup, or a quoted answer | `bin/native/fast.rs`, `bin/native/rules.rs` |
| Edit, cancellation, or MCX fixing against an earlier trade | `bin/native/trade_change.rs` |
| Price calculation and receipt formatting | `purchase.rs`, `bin/shared/confirmation.rs`, `bin/shared/telemetry.rs` |
| Queue, reactions, or reply routing | `bin/bullion-router.rs`, `bin/router/queue.rs`, Go transport |
| Reports and verified Sheet rows | `book.rs`, `report.sql`, `bin/sinks/projection.rs` |
| Packing lists, FIFO allocation, workbook and drafts | `bin/allocation/packing.rs`, `bin/allocation/planner.rs`, `bin/allocation/whatsapp_trial.rs`, `bin/allocation/workbook.rs` |

## Developer diagnostics for manually reviewed diffs

1. Reproduce the issue with synthetic data in a separate clean Git checkout. Explain the intended change, affected files, expected regression tests and release impact.
2. Prepare a unified Git diff for the existing Rust source files. Keep it outside the checkout. Keep the checkout clean while preparing the final review.
3. Run `python modifier/change.py review --repo <isolated-checkout> --patch <patch-file>`. For a focused test, add `--test-bin <binary> --test-filter <name>`. Give the owner the diff and review ID. The review ID binds the patch bytes, Git base commit and test selection.
4. For terminal diagnostics, apply the same patch by changing `review` to `apply --approve <review-id>` only after the operator approves it. Keep the checkout writable only by the trusted operator. To validate the owner’s WhatsApp experience, use the trial flow above.
5. Show the actual diff and test result. A failed test leaves the isolated checkout available for inspection. A successful run leaves the diff for release review. The installer's normal release and deployment procedure is a separate owner decision.

Use a dedicated product checkout on a branch named `modifier/<request>`. Never point this command at the deployed installation. For logic changes, check adjacent routes and earlier records. If the change affects PostgreSQL, Sheets, or WhatsApp, repeat those checks in the product's isolated test configuration before requesting deployment.

The developer review tool and the WhatsApp worker keep distinct review stores. Use the WhatsApp trial flow above to test the owner experience. Warm the edition’s Rust build cache to reduce its first test time.
