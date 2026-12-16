"""Create Rakazo's independent trial specialist profiles and wire their runtime IDs."""
import argparse
import json
from pathlib import Path

from install import PACKAGE, SHEET, write
from setup_platform import rakazo_request

NATIVE_ROLES = (
    ("delivery", "Guha · Delivery", "Guha.md"),
    ("files", "File Processing", "File-Processing.md"),
    ("nala", "Nala · Rules and Skills", "Nala.md"),
    ("modifier", "Modifier", "Modifier.md"),
)


def provision(args):
    root = args.root.resolve(strict=True)
    cfg = json.loads((root / "server.json").read_text(encoding="utf-8-sig"))
    configured = SHEET.fullmatch(cfg["sheetUrl"])
    if (cfg["edition"] != "Rakazo" or not configured or not cfg.get("specialistsTrial")
            or cfg.get("pgService") == "toolah-rakazo"):
        raise ValueError("Use the separately provisioned specialist trial Sheet, root and database.")
    expected = configured.group(1)
    checked_sheets = json.loads((root / "runtime/sheets.json").read_text(encoding="utf-8-sig"))
    if checked_sheets != {"Rakazo":expected}:
        raise ValueError("Run the specialist trial installer before provisioning the profiles.")
    credentials = json.loads(Path(cfg["loginFile"]).read_text(encoding="utf-8-sig"))
    api = rakazo_request()
    api("/api/auth/sign-in/email", {"email":credentials["email"], "password":credentials["password"]})

    def rpc(operation, body):
        return api("/rpc/bots/" + operation, {"json": body})["json"]

    result = rpc("list", {})
    bots = result["bots"] if isinstance(result, dict) else result
    booking = next((bot for bot in bots if bot["id"] == cfg["bookingAgent"]), None)
    if booking is None:
        matching = [bot for bot in bots if bot["name"] == cfg["bookingAgent"]]
        booking = matching[0] if len(matching) == 1 else None
    if booking is None:
        raise ValueError("The trial Booking bot ID is not accessible to the authorized Rakazo account.")
    ids = {"edition":"Rakazo", "sheet":expected}
    print(f"Sugriva / Booking | {booking['name']} | {booking['id']}")
    for role, title, filename in NATIVE_ROLES:
        # Suffix only this trial's profiles so a prior deployment's agent is never modified.
        name = f"{title} · Trial {cfg['installationId']}"
        expected_id = [bot for bot in bots if bot["name"] == name]
        if len(expected_id) > 1:
            raise ValueError(f"More than one profile matches {name}. Select the correct one in Rakazo.")
        if expected_id:
            bot = expected_id[0]
        else:
            brief = (PACKAGE / filename).read_text(encoding="utf-8-sig").strip()
            bot = rpc("create", {"name":name, "title":"", "description":"Toolah specialist trial",
                                 "instructions":brief, "notifyOnFinish":False})
        ids[role] = bot["id"]
        print(f"{title} | {bot['name']} | {bot['id']}")
    if len({ids[role] for role, _, _ in NATIVE_ROLES} | {booking["id"]}) != 5:
        raise ValueError("Specialist IDs are not distinct.")
    if cfg["bookingAgent"] != booking["id"]:
        cfg["bookingAgent"] = booking["id"]
        write(root / "server.json", cfg)
    write(root / "specialists.json", ids)


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--root", type=Path, required=True)
    provision(cli.parse_args())
