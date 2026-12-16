# Install and test Toolah Rakazo from one prompt

For Antigravity or another installing agent, act on the repository URL as the install request. Perform the setup on the destination server and report actual results. The owner only needs to act for a Google or model authorization that cannot be reused, WhatsApp device pairing, authorization of a test group, and approval of the exact Modifier proposal.

## Set up the isolated trial

1. Download the private repository's latest **specialist trial** prerelease and the matching archive for the server. Verify the SHA-256 sidecar. Extract the archive to a new package folder. Clone this repository separately at the same prerelease tag to use as the Modifier source. Keep the source checkout and runtime separate.
2. Reuse a verified writable trial Sheet or create a new blank Google Sheet under the authorized Drive account. Never configure the main Bullion workbook. The specialist installer checks that the Sheet contains only trial tabs or a blank default tab before its first Sheet write.
3. Use a new data root and a new PostgreSQL database. On a server with existing native PostgreSQL, create a new restricted database role and a separate libpq service. Reuse the existing PostgreSQL server if appropriate. The installer can provision an isolated container database where Docker is available. Do not reuse the original `toolah-rakazo` libpq service. Choose trial WhatsApp groups outside the existing listener's scope.
4. Reuse the authorized local Rakazo login file and model connection. For an already installed Rakazo account, read the server-local BBMS configuration and resolve the existing Sugriva ID. Leave its instructions intact. On a new Rakazo install the installer creates Booking automatically. The trial provisions four distinct specialist profiles and persists their IDs across reruns.
5. Check Poppler and Tesseract for OCR and verify the Rust test toolchain in the selected environment. On Windows use native Cargo with the Visual C++ build toolchain or Ubuntu WSL with Cargo. Connect the dedicated bot number to this trial using the QR. The enrolled owner sends tests from a different account.

## Run the installer

Run from the extracted product directory. The installing agent resolves the variables and flags below. Set an explicit new runtime root. Use `--pg-service` for a dedicated native PostgreSQL profile. Pass `--rakazo-login` and `--booking-agent` when reusing the preauthorized service and existing Sugriva. Add the approved delivery flags for the full Guha allocation test.

```powershell
python install.py up --specialists-trial --root $TrialRoot --sheet-url $TrialSheetUrl --pg-service $TrialPgService --rakazo-login $LocalLoginPath --booking-agent $SugrivaId --modifier-source $TaggedSourceCheckout --modifier-runner $TestRunner --delivery-chat $DeliveryGroupJid --delivery-sender $DeliveryOwnerJid --delivery-group $DeliveryGroupName --delivery-group-size $DeliveryMemberCount --allocation-template $BlankAllocationTemplate
```

Use `native` or `wsl` for the test runner. Supply the authorized booking group and owner via `--booking-chat` and `--booking-owner` when already known. Otherwise the QR flow asks for a one-time message from the owner in the trial group. The template in `fixtures` is synthetic for the workbook smoke test. To verify the production workbook layout, use the owner's approved blank template. If delivery group details are pending, start without those delivery flags and run Guha's native review in the booking trial group. Add the verified delivery settings before claiming the allocation workflow passed.

`up` prepares the database and Sheet, creates or reuses all five profiles, and starts the trial listener and workers. It keeps account credentials server-local. Keep the launcher running under the authorized account.

## Run these tests in actual WhatsApp

Use one fictional case at a time. Capture replies, message IDs, timings, and persisted evidence. Verify the dedicated PostgreSQL database and Sheet. A native app conversation or a simulated message does not count as a live WhatsApp test.

| Role | Test | Evidence |
| --- | --- | --- |
| Sugriva | Send `Demo Metals 2 peti -1100`. Quote the reply with `MCX 151500/kg`. Then send an ambiguous booking. | Same trade fixed, zero pending, test Sheet and PostgreSQL agree, and an actual native receipt for the ambiguous case. |
| Guha | Send `Guha review: What is the FIFO rule for a split booking?`. In the approved delivery group upload the packing-list fixture, request `Demo Metals is taking 1 peti delivery today`, and send `master allocation`. | Native reply identifying the installed Guha skill, FIFO allocation for the fixed trade, and a WhatsApp Excel attachment. Report delivery state and any verified Sheet projection independently. |
| File Processing | Send the booking evidence PDF without a caption. Repeat with a scanned copy for OCR coverage. | Native evidence summary, page and recommendation. A file-only test produces no booking write. |
| Nala | Send `Nala: Draft the rule for a direct purchase when the customer leaves out GST.` | Native rules advice for owner review. Existing rules and trade records remain intact. |
| Modifier | Send `Modifier Rakazo: change the missing timing wording to "Timing not recorded in trial"`. Ask the owner to review the diff and send the exact approval command in WhatsApp. Replay it once. | The isolated checkout is clean before approval, gets the exact edit once, returns Rust test results in WhatsApp, and returns the same stored result on replay. Live deployment is separate. |

Run `python install.py verify --root PATH` after the booking and fixing. Report each role's profile ID, group scope and result. Resolve server-side installation errors and continue. If an account holder action is required, identify the specific blocker and continue every independent test. Modifier is limited to the trial's receipt wording edits. Its live WhatsApp acceptance is pending on all three editions. This prerelease is the private Rakazo trial only.
