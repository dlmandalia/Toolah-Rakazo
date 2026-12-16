"""Optional contacts snapshot. Google access runs in the scheduler, outside AI."""
import argparse
import datetime as dt
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile
import time


def tag(value):
    return " ".join(value.lower().split())


def phone(value):
    value = re.sub(r"[ ()-]", "", value)
    return value if re.fullmatch(r"\+[1-9]\d{7,14}", value) else None


def read(path):
    return json.loads(path.read_text(encoding="utf-8"))


def publish(path, payload):
    fd, temp = tempfile.mkstemp(dir=path.parent, prefix=".contacts-")
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as file:
            json.dump(payload, file, ensure_ascii=False, separators=(",", ":"))
            file.flush()
            os.fsync(file.fileno())
        os.replace(temp, path)
    finally:
        Path(temp).unlink(missing_ok=True)


def fetch(cfg, run=subprocess.run):
    rows = {}
    seen = set()
    page = ""
    while True:
        args = [cfg.get("gog", "gog"), "contacts", "list", "--account", cfg["account"],
                "--readonly", "--no-input", "--json", "--max", "500"]
        if cfg.get("gogHome"):
            args += ["--home", cfg["gogHome"]]
        if page:
            args += ["--page", page]
        output = run(args, check=True, capture_output=True, text=True, encoding="utf-8", timeout=60)
        result = json.loads(output.stdout)
        if not isinstance(result.get("contacts"), list):
            raise ValueError("Unexpected gog contacts response")
        for contact in result["contacts"]:
            resource = contact["resource"]
            if not re.fullmatch(r"people/[A-Za-z0-9_-]+", resource) or resource in rows:
                raise ValueError("Duplicate or invalid contact identity")
            rows[resource] = phone(contact.get("phone") or "")
        page = result.get("nextPageToken") or ""
        if not page:
            return rows
        if page in seen or len(seen) >= 200:
            raise ValueError("Could not confirm that the entire address book was read")
        seen.add(page)


def snapshot(cfg, rows, now=None):
    aliases = {}
    companies = {}
    for company in cfg["companies"]:
        key = company["id"]
        legal = company["legalName"].strip()
        if not key or key in companies or not legal:
            raise ValueError("Company IDs must be unique and legal names must be present")
        approved = company.get("approvedWhatsApp")
        if approved is not None and phone(approved) != approved:
            raise ValueError("Approved WhatsApp numbers must be international E.164 numbers")
        # A changed, unrecognized, or deleted Google number never becomes a recipient.
        match = approved is not None and rows.get(company.get("googleContact")) == approved
        companies[key] = {"legalName": legal, "whatsapp": approved if match else None,
                          "recipientStatus": "approved" if match else "review"}
        for alias in [legal, *company["tags"]]:
            normalized = tag(alias)
            if not normalized:
                raise ValueError("Empty contact tag")
            aliases.setdefault(normalized, set()).add(key)
    return {"version": 1, "syncedAt": (now or dt.datetime.now(dt.timezone.utc)).isoformat(),
            "contactCount": len(rows), "aliases": {k: sorted(v) for k, v in aliases.items()},
            "companies": companies}


def sync(config, directory, run=subprocess.run):
    cfg = read(config)
    result = snapshot(cfg, fetch(cfg, run))
    path = directory / "contacts.json"
    if not result["contactCount"] and path.exists() and read(path)["contactCount"]:
        raise ValueError("Empty Google export requires owner review")
    publish(path, result)
    return result


class Directory:
    """Cache the decoded snapshot and replace it only when the file changes."""
    def __init__(self, path):
        self.path = path
        self.signature = None
        self.data = None

    def lookup(self, nickname):
        try:
            st = self.path.stat()
            signature = (st.st_mtime_ns, st.st_size, st.st_ino)
            if signature != self.signature:
                data = read(self.path)
                if data["version"] != 1:
                    raise ValueError("Unknown contact snapshot version")
                self.data, self.signature = data, signature
        except (OSError, ValueError, TypeError, KeyError):
            return {"status": "unavailable"}
        ids = self.data["aliases"].get(tag(nickname), [])
        if len(ids) != 1:
            return {"status": "ambiguous" if ids else "missing",
                    "companies": [self.data["companies"][key]["legalName"] for key in ids]}
        key = ids[0]
        # Requests from other bots can identify a company without revealing phone numbers.
        return {"status": "matched", "companyId": key, "legalName": self.data["companies"][key]["legalName"]}


def watch(config, directory):
    last = None
    request = directory / "sync-request"
    status = directory / "sync-status.json"
    if status.exists():
        last = read(status).get("localDate")
    while True:
        today = dt.date.today().isoformat()
        pending = request.exists()
        if pending:
            request.unlink(missing_ok=True)
        if pending or today != last:
            last = today
            try:
                result = sync(config, directory)
                info = {"status": "ok", "lastSuccess": result["syncedAt"], "count": result["contactCount"]}
            except (OSError, subprocess.SubprocessError, ValueError, KeyError, TypeError):
                info = {"status": "failed", "message": "Check Google sign-in and configuration. Last valid snapshot preserved."}
            publish(status, {**info, "localDate": today})
        time.sleep(5)


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("action", choices=("watch", "request", "status", "lookup"))
    cli.add_argument("--dir", type=Path, required=True)
    cli.add_argument("--config", type=Path)
    cli.add_argument("--tag")
    args = cli.parse_args()
    args.dir.mkdir(mode=0o700, parents=True, exist_ok=True)
    if args.action == "watch":
        if not args.config:
            cli.error("watch requires --config")
        watch(args.config, args.dir)
    elif args.action == "request":
        (args.dir / "sync-request").touch()
        print("Sync requested. Check status for the result.")
    elif args.action == "status":
        status = args.dir / "sync-status.json"
        print(json.dumps(read(status) if status.exists() else {"status": "pending"}))
    else:
        if not args.tag:
            cli.error("lookup requires --tag")
        print(json.dumps(Directory(args.dir / "contacts.json").lookup(args.tag)))


if __name__ == "__main__":
    main()
