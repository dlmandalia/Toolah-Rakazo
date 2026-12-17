#!/usr/bin/env python3
"""Install and supervise this edition of Toolaah BBMS."""
import argparse
import json
import os
import re
import secrets
import shutil
import subprocess
import sys
import time
from pathlib import Path


PACKAGE = Path(__file__).resolve().parent
PLATFORM = (PACKAGE / "platform.txt").read_text().strip()
SLUG = {"Orca": "Toolah-Okra", "OpenBot": "Toolah-OpenBot", "Rakazo": "Toolah-Rakazo"}[PLATFORM]
WINDOWS = os.name == "nt"
NAMES = ["bullion-demo", "bullion-native", "bullion-sinks", "bullion-router", "bullion-documents",
         "bullion-allocation", "bullion-measure"]
SHEET = re.compile(r"https://docs\.google\.com/spreadsheets/d/([A-Za-z0-9_-]{25,100})(?:[/?#].*)?")


def write(path, value):
    tmp = path.with_name(path.name + ".tmp")
    with os.fdopen(os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600), "w", encoding="utf-8") as handle:
        json.dump(value, handle, ensure_ascii=False, indent=2)
        handle.write("\n")
    os.replace(tmp, path)


def read(path):
    return json.loads(path.read_text(encoding="utf-8-sig"))


def command(args, **kw):
    return subprocess.run([str(arg) for arg in args], check=True, **kw)


def docker():
    return ["wsl", "-d", "Ubuntu", "--exec", "docker"] if WINDOWS else ["docker"]


def need(name):
    if not shutil.which(name):
        raise RuntimeError(f"Missing prerequisite: {name}")


def executable(folder, name):
    return folder / (name + (".exe" if WINDOWS else ""))


def compile_binaries(root):
    need("cargo")
    need("go")
    binaries = root / "bin"
    binaries.mkdir(exist_ok=True)
    target = root / "build-rust"
    command(["cargo", "build", "--locked", "--release", "--target-dir", target, "--bins"], cwd=PACKAGE / "engine")
    for name in NAMES:
        shutil.copy2(executable(target / "release", name), executable(binaries, name))
    command(["go", "build", "-trimpath", "-o", executable(binaries, "bullion-whatsapp"), "."], cwd=PACKAGE / "transport", env={**os.environ, "CGO_ENABLED": "1"})
    return binaries


def database(cfg, env, verify=False):
    service = cfg.get("pgService")
    if service:
        # libpq resolves the host, restricted database user and TLS settings.
        # The connection credentials stay in the destination account's libpq files.
        need(cfg.get("psql", "psql"))
        env["PGSERVICE"] = service
        env["BULLION_PSQL"] = cfg.get("psql", "psql")
        return [env["BULLION_PSQL"]]

    options = docker()
    container = cfg["pgContainer"]
    volume = container + "-data"
    label = "org.toolaah.bbms.installation"
    identity = cfg["installationId"]
    cmd = [*options, "inspect", "--type", "container", container, "--format", '{{index .Config.Labels "' + label + '"}}']
    inspect = subprocess.run(cmd, capture_output=True, text=True)
    if inspect.returncode == 0:
        if inspect.stdout.strip() != identity:
            raise RuntimeError("The PostgreSQL container belongs to a different installation.")
        if not verify:
            command([*options, "start", container], stdout=subprocess.DEVNULL)
    else:
        if verify:
            raise RuntimeError("Install the database before running verification.")
        v = subprocess.run([*options, "volume", "inspect", volume, "--format", '{{index .Labels "' + label + '"}}'], capture_output=True, text=True)
        if v.returncode == 0 and v.stdout.strip() != identity:
            raise RuntimeError("The PostgreSQL volume belongs to a different installation.")
        if v.returncode:
            command([*options, "volume", "create", "--label", f"{label}={identity}", volume], stdout=subprocess.DEVNULL)
        password = secrets.token_urlsafe(32)
        create = ["run","-d","--name",container,"--label",f"{label}={identity}",
                  "--network","none","--restart","unless-stopped","--mount",f"type=volume,source={volume},target=/var/lib/postgresql/data",
                  "--env","POSTGRES_PASSWORD","--env","POSTGRES_DB=bullion_trial","postgres:16"]
        if WINDOWS:
            # Read the secret inside WSL. Its Docker client can then inherit it
            # without needing to reopen the Windows stdin pipe as a Linux file.
            shell = 'IFS= read -r POSTGRES_PASSWORD && export POSTGRES_PASSWORD && exec docker "$@"'
            command([*options[:-1],"bash","-c",shell,"bbms",*create], input=(password+"\n").encode(), stdout=subprocess.DEVNULL)
        else:
            command([*options,*create], env={**os.environ,"POSTGRES_PASSWORD":password}, stdout=subprocess.DEVNULL)
    for _ in range(2 if verify else 60):
        if subprocess.run([*options,"exec",container,"pg_isready","-q","-h","127.0.0.1","-U","postgres","-d","bullion_trial"]).returncode == 0:
            break
        time.sleep(1)
    else:
        raise RuntimeError("PostgreSQL did not become ready.")
    env["BULLION_PG_CONTAINER"] = container
    return [*options, "exec", "-i", container, "psql", "-U", "postgres", "-d", "bullion_trial"]


def prepare(args, root, config_path):
    if config_path.exists():
        cfg = read(config_path)
        if not cfg.get("production"):
            raise RuntimeError("Use a separate data root for production.")
        if args.sheet_url and args.sheet_url != cfg.get("sheetUrl"):
            raise RuntimeError("Use another data root for a different Sheet.")
        if args.pg_service and args.pg_service != cfg.get("pgService"):
            raise RuntimeError("Use another data root for a different PostgreSQL database.")
        return cfg
    if not args.sheet_url or not SHEET.fullmatch(args.sheet_url):
        raise RuntimeError("Supply a writable Google Sheets URL with --sheet-url.")
    identity = secrets.token_hex(6)
    cfg = {"sheetUrl":args.sheet_url, "installationId":identity, "production":True,
           "edition":PLATFORM, "pgContainer":f"bbms-{PLATFORM.lower()}-{identity}",
           "pgService":args.pg_service, "codex":args.codex}
    write(config_path, cfg)
    return cfg


def configure_communications(root):
    policy = root / "communications" / "policy.json"
    policy.parent.mkdir(mode=0o700, exist_ok=True)
    if not policy.exists():
        write(policy, read(PACKAGE / "communications.example.json"))
    return policy


def business_access(policy, sheet_operators, sheet_delivery):
    def numbers(values):
        if (not isinstance(values, list) or len(values) > 500
                or any(not isinstance(x, str) or not re.fullmatch(r"[1-9][0-9]{7,14}", x) for x in values)
                or len(set(values)) != len(values)):
            raise ValueError("Operator numbers must be distinct international phone numbers.")
        return [x + "@s.whatsapp.net" for x in values]

    configured = policy.get("bookingOperators")
    operators = sheet_operators if configured is None else numbers(configured)
    delivery = policy.get("delivery")
    if delivery is None:
        if configured is not None and set(sheet_delivery["senders"]) - set(operators):
            raise ValueError("Include the Sheet delivery operators in bookingOperators or set delivery explicitly.")
        return operators, sheet_delivery
    if (not isinstance(delivery, dict) or delivery.keys() != {"chat", "operators"}
            or not isinstance(delivery["chat"], str)
            or (delivery["chat"] and not re.fullmatch(r"[0-9]{8,25}@g\.us", delivery["chat"]))):
        raise ValueError("Set delivery to a group JID and operators, or clear both to disable it.")
    senders = numbers(delivery["operators"])
    if bool(delivery["chat"]) != bool(senders):
        raise ValueError("Configure both the delivery group and its operator numbers.")
    return sorted(set(operators) | set(senders)), {"chat":delivery["chat"], "senders":senders}


def configure_bot_number(args, cfg):
    number = args.bot_number if args.bot_number is not None else cfg.get("botNumber")
    if not isinstance(number, str) or not re.fullmatch(r"\+?[1-9][0-9]{7,14}", number):
        raise ValueError("Supply the bot phone's international number with --bot-number, or set botNumber in server.json. This is the phone that scans the QR.")
    cfg["botNumber"] = number.removeprefix("+")


def validate(cfg):
    if not cfg.get("production") or cfg["edition"] != PLATFORM:
        raise RuntimeError("Use the production data directory for this edition.")
    need(cfg.get("codex") or "codex")
    if (not re.fullmatch(r"[0-9a-f]{12}", cfg["installationId"])
            or cfg["pgContainer"] != f"bbms-{PLATFORM.lower()}-{cfg['installationId']}"):
        raise RuntimeError("Invalid installation identity.")
    if not SHEET.fullmatch(cfg["sheetUrl"]):
        raise RuntimeError("Invalid Sheet URL.")


def runtime(args, root, cfg):
    validate(cfg)
    where = root / "runtime"
    where.mkdir(exist_ok=True)
    state = root / "whatsapp"
    state.mkdir(exist_ok=True)
    binaries = PACKAGE / "bin" if executable(PACKAGE / "bin", "bullion-native").is_file() else root / "bin"
    if args.action == "verify" and not executable(binaries, "bullion-native").is_file():
        raise RuntimeError("Install binaries before running verification.")
    if args.action != "verify" and (args.build or not executable(binaries, "bullion-native").is_file()):
        binaries = compile_binaries(root)
    env = dict(os.environ)
    for key in ("PGSERVICE", "PGHOST", "PGDATABASE", "PGUSER", "PGPORT", "PGPASSWORD",
                "BULLION_MODIFIER_ONLY", "BULLION_RAKAZO_LOGIN", "BULLION_RAKAZO_BOT"):
        env.pop(key, None)
    env["BULLION_ROOT"] = str(where)
    sql = database(cfg, env, verify=args.action == "verify")
    identity = cfg["installationId"]
    schema = (PACKAGE / "schema.sql").read_text(encoding="utf-8").strip().removeprefix("BEGIN;").removesuffix("COMMIT;")
    setup_sql = f"""
BEGIN;
SELECT pg_advisory_xact_lock(645019823);
CREATE TABLE IF NOT EXISTS public.toolaah_installation (
  singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
  installation text NOT NULL, edition text NOT NULL
);
DO $installation$
BEGIN
  IF EXISTS (SELECT 1 FROM public.toolaah_installation WHERE installation <> '{identity}' OR edition <> '{PLATFORM}') THEN
    RAISE EXCEPTION 'Database already belongs to another BBMS installation';
  END IF;
  IF NOT EXISTS (SELECT 1 FROM public.toolaah_installation) AND to_regclass('public.booking_results') IS NOT NULL THEN
    IF EXISTS (SELECT 1 FROM public.booking_results) THEN
      RAISE EXCEPTION 'Use a new dedicated database. Existing bookings need an explicit migration.';
    END IF;
  END IF;
END
$installation$;
INSERT INTO public.toolaah_installation(installation, edition) VALUES ('{identity}', '{PLATFORM}') ON CONFLICT DO NOTHING;
{schema}
COMMIT;
"""
    if args.action != "verify":
        command([*sql, "-Xq", "-v", "ON_ERROR_STOP=1"], input=setup_sql.encode(), env=env, stdout=subprocess.DEVNULL)
    sheet = SHEET.fullmatch(cfg["sheetUrl"]).group(1)
    production_runtime(args, where, state, binaries, env, sql, cfg, sheet)


def production_runtime(args, where, state, binaries, env, sql, cfg, sheet):
    stored = subprocess.check_output(
        [*sql, "-XqAt", "-v", "ON_ERROR_STOP=1", "-c",
         "SELECT installation || ':' || edition FROM public.toolaah_installation"],
        env=env, text=True, timeout=30,
    ).strip()
    if stored != f"{cfg['installationId']}:{PLATFORM}":
        raise RuntimeError("This PostgreSQL database belongs to another installation.")
    sink = executable(binaries, "bullion-sinks")
    if args.action == "verify":
        count = subprocess.check_output(
            [*sql, "-XqAt", "-v", "ON_ERROR_STOP=1", "-c",
             "SELECT count(*) FROM public.booking_results"], env=env, text=True, timeout=30
        ).strip()
        if int(count):
            command([sink, "verify-sheets"], env=env, timeout=180)
        else:
            print("The live database is connected. There are no bookings yet.")
        command([sink, "verify-guha"], env=env, timeout=180)
        return
    write(where / "native-broadcast.json", {
        "mode":"independent", "run":"production-" + cfg["installationId"],
        "platforms":[PLATFORM], "production":True,
    })
    write(where / "routes.json", {})
    write(where / "sheets.json", {PLATFORM:sheet})
    write(where / "sheet-writer-settings.json", {
        "codex":cfg.get("codex") or "codex", "production":True, "after":0,
    })
    command([sink, "configure-production-sheets"], env=env, timeout=180)
    env["BULLION_PARTY_FORMS"] = str(where / "production-parties.json")
    agents = cfg.get("agents", {})
    if agents:
        login = Path(cfg["loginFile"]).resolve(strict=True)
        env.update(BULLION_RAKAZO_LOGIN=str(login), BULLION_RAKAZO_BOT=agents["booking"])
        write(where / "role-service.json", {
            "production":True,
            **{role:{PLATFORM:agent} for role,agent in agents.items() if role not in ("modifier", "communications")},
        })
    else:
        write(where / "role-service.json", None)
    listener = [executable(binaries,"bullion-whatsapp"), "-state-dir", state, "-pair", "-dedicated",
                "-router", executable(binaries,"bullion-router"), "-queue-path", state/"queue.db",
                "-bot-number", cfg["botNumber"], "-communications", where.parent / "communications/policy.json"]
    operator_file = where / "production-operators.json"
    policy = read(where.parent / "communications/policy.json")
    operators, access = business_access(
        policy, read(operator_file), read(where / "delivery-access.json"))
    write(operator_file, operators)
    if access["chat"]:
        storage = where.parent / "guha"
        storage.mkdir(exist_ok=True)
        template = Path(cfg.get("allocationTemplate") or PACKAGE / "templates/Allocation.xlsx").resolve(strict=True)
        guha = where / "guha-production.json"
        adapter = where / "guha-adapter.json"
        write(guha, {"production": True, "run": cfg["installationId"], "chat": access["chat"],
                     "senders": access["senders"], "storage": str(storage), "template": str(template)})
        write(adapter, {"Production": True, "Chat": access["chat"], "Senders": access["senders"],
                        "Storage": str(storage), "LinuxConfig": str(guha),
                        "LinuxBinary": str(executable(binaries,"bullion-allocation")),
                        "Outbox": str(where.parent / "training/sequential")})
        listener.extend(["-guha-trial", adapter])
    if args.action == "install":
        print(f"{SLUG} live setup is ready. Start the service to link WhatsApp.")
        return
    workers = {name:[executable(binaries,name),"worker"] for name in ("bullion-native","bullion-sinks")}
    if agents:
        workers["bullion-specialists"] = [executable(binaries,"bullion-native"),"role-worker"]
    workers["whatsapp"] = listener
    supervise(workers, where, state, env)


def supervise(workers, where, state, env):
    children = {}
    restarts = {name:0 for name in workers}

    def start(name):
        if name == "whatsapp":
            # Keep the link QR visible on the first start.
            process = subprocess.Popen(workers[name],cwd=where,env=env)
        else:
            with (where / (name + ".log")).open("ab") as log:
                process = subprocess.Popen(workers[name],cwd=where,env=env,stdout=log,stderr=subprocess.STDOUT,
                                           creationflags=subprocess.CREATE_NO_WINDOW if WINDOWS else 0)
        children[name] = (process,time.monotonic())

    try:
        for name in workers:
            start(name)
        while True:
            for name,(child,started) in list(children.items()):
                if child.poll() is None:
                    continue
                if time.monotonic()-started >= 60:
                    restarts[name] = 0
                if restarts[name] >= 3:
                    raise RuntimeError(f"{name} failed repeatedly. Check {where}.")
                if name == "whatsapp" and not (state/"dedicated-device.db").exists():
                    raise RuntimeError("WhatsApp pairing failed before saving a session.")
                restarts[name] += 1
                print(f"{name} stopped with status {child.returncode}. Restart {restarts[name]} of 3.",flush=True)
                time.sleep(2*restarts[name])
                start(name)
            time.sleep(1)
    except KeyboardInterrupt:
        pass
    finally:
        for child,_ in children.values():
            if child.poll() is None:
                child.terminate()
        for child,_ in children.values():
            try:
                child.wait(timeout=5)
            except subprocess.TimeoutExpired:
                child.kill()
                child.wait()


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("action",choices=["install","start","up","verify","provision-agents","list-groups"])
    default_root = Path(os.environ.get("LOCALAPPDATA",Path.home())) if WINDOWS else Path.home()/".local/state"
    ap.add_argument("--root",type=Path,default=default_root/(SLUG+"-Live"))
    ap.add_argument("--sheet-url")
    ap.add_argument("--bot-number", help="international mobile number of the phone that scans the QR")
    ap.add_argument("--pg-service")
    ap.add_argument("--rakazo-login", help="private host-local login file for an existing Rakazo service")
    ap.add_argument("--allocation-template", help="approved local blank allocation workbook")
    ap.add_argument("--codex", default="codex")
    ap.add_argument("--build", action="store_true")
    args = ap.parse_args()
    root = args.root.expanduser().resolve()
    root.mkdir(mode=0o700,parents=True,exist_ok=True)
    path = root / "server.json"
    if args.action == "verify":
        if not path.is_file():
            raise RuntimeError("Install this edition before running verification.")
        runtime(args,root,read(path))
        return
    import socket
    # The single instance lock is released automatically on process exit.
    import hashlib
    lock_port = 20000 + int(hashlib.sha256(str(root).encode()).hexdigest()[:6],16) % 25000
    with socket.socket() as lock:
        try:
            lock.bind(("127.0.0.1",lock_port))
        except OSError as error:
            raise RuntimeError("Another operation is active for this data root.") from error
        if not path.exists() and args.action != "list-groups":
            configure_bot_number(args, {})
        cfg = prepare(args,root,path)
        configure_bot_number(args, cfg)
        configure_communications(root)
        write(path, cfg)
        if args.action == "list-groups":
            command([executable(PACKAGE / "bin","bullion-whatsapp"), "-state-dir", root / "whatsapp",
                     "-dedicated", "-bot-number", cfg["botNumber"], "-list-groups"], timeout=45)
            return
        if args.allocation_template:
            template = Path(args.allocation_template).expanduser().resolve(strict=True)
            if not template.is_file() or template.suffix.lower() != ".xlsx":
                raise RuntimeError("Supply a blank allocation XLSX.")
            cfg["allocationTemplate"] = str(template)
            write(path, cfg)
        if args.rakazo_login:
            cfg["loginFile"] = str(Path(args.rakazo_login).expanduser().resolve(strict=True))
        if (args.action == "provision-agents" or args.rakazo_login or
                (args.action in ("install", "start", "up") and not cfg.get("agents", {}).get("communications"))):
            if PLATFORM != "Rakazo":
                raise RuntimeError("Native production provisioning is available for Rakazo.")
            from setup_platform import provision
            provision(PLATFORM, root, cfg, PACKAGE, write)
            write(path,cfg)
            if args.action == "provision-agents":
                print("Six native Rakazo profiles are ready. Modifier is available in Rakazo.")
                return
        if args.action == "up":
            args.action = "install"
            runtime(args,root,cfg)
            args.action = "start"
            args.build = False
        runtime(args,root,cfg)


if __name__ == "__main__":
    try:
        main()
    except (RuntimeError,OSError,ValueError,subprocess.SubprocessError) as error:
        sys.exit(f"{SLUG}: {error}")
