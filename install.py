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
from setup_platform import provision


PACKAGE = Path(__file__).resolve().parent
PLATFORM = (PACKAGE / "platform.txt").read_text().strip()
SLUG = {"Orca": "Toolah-Okra", "OpenBot": "Toolah-OpenBot", "Rakazo": "Toolah-Rakazo"}[PLATFORM]
WINDOWS = os.name == "nt"
NAMES = ["bullion-demo", "bullion-native", "bullion-sinks", "bullion-router", "bullion-documents", "bullion-allocation", "bullion-measure"]
GROUP = re.compile(r"[0-9]+@g\.us")
SENDER = re.compile(r"[0-9]+(?::[0-9]+)?@(lid|s\.whatsapp\.net)")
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
        if args.sheet_url and args.sheet_url != cfg.get("sheetUrl"):
            raise RuntimeError("Use another data root for a different Sheet.")
        if args.specialists_trial and not cfg.get("specialistsTrial"):
            raise RuntimeError("Use a new data root for the specialist trial.")
        if cfg.get("specialistsTrial") and args.delivery_chat:
            if cfg.get("deliveryChat") and cfg["deliveryChat"] != args.delivery_chat:
                raise RuntimeError("Use a new trial root for a different delivery group.")
            if not cfg.get("deliveryChat"):
                if not (args.delivery_sender and args.delivery_group and args.delivery_group_size >= 2
                        and Path(args.allocation_template or "").is_file()):
                    raise RuntimeError("Adding delivery needs the verified group, owner and allocation template.")
                pin = root / "enrollment.json"
                booked_group = read(pin)["chat"] if pin.is_file() else cfg.get("bookingChat")
                if booked_group == args.delivery_chat:
                    raise RuntimeError("Choose a separate approved group for trial delivery.")
                cfg.update(deliveryChat=args.delivery_chat, deliverySender=args.delivery_sender,
                           deliveryGroup=args.delivery_group, deliveryGroupSize=args.delivery_group_size,
                           allocationTemplate=args.allocation_template)
                write(config_path, cfg)
        return cfg
    if not args.sheet_url or not SHEET.fullmatch(args.sheet_url):
        raise RuntimeError("Supply a writable Google Sheets URL with --sheet-url.")
    suffix = secrets.token_hex(6)
    cfg = {"sheetUrl":args.sheet_url, "installationId":suffix,
           "pgContainer":f"bbms-{PLATFORM.lower()}-{suffix}",
           "pgService":args.pg_service or (None if args.specialists_trial else existing_service()),
           "specialistsTrial":args.specialists_trial,
           "codex":args.codex, "platformCli":args.platform_cli, "bookingAgent":args.booking_agent,
           "workspace":args.workspace, "loginFile":args.rakazo_login,
           "bookingChat":args.booking_chat,"bookingOwner":args.booking_owner,
           "allowGroupMembers":args.allow_group_members,
           "deliveryChat":args.delivery_chat,"deliverySender":args.delivery_sender,
           "deliveryGroup":args.delivery_group,"deliveryGroupSize":args.delivery_group_size,
           "allocationTemplate":args.allocation_template}
    cfg["edition"] = PLATFORM
    write(config_path, cfg)
    return cfg


def existing_service():
    if not shutil.which("psql"):
        return None
    service = SLUG.lower()
    env = {key: value for key, value in os.environ.items()
           if key not in {"PGHOST", "PGDATABASE", "PGUSER", "PGPORT", "PGPASSWORD"}}
    env.update(PGSERVICE=service, PGCONNECT_TIMEOUT="5")
    result = subprocess.run(["psql", "-XqAtw", "-c", "SELECT 1"], env=env,
                            capture_output=True, text=True, timeout=10)
    return service if result.returncode == 0 and result.stdout.strip() == "1" else None


def validate(cfg):
    if cfg["edition"] != PLATFORM:
        raise RuntimeError("Choose a separate data directory for each edition.")
    need(cfg.get("codex") or "codex")
    if not re.fullmatch(r"[0-9a-f]{12}", cfg["installationId"]) or cfg["pgContainer"] != f"bbms-{PLATFORM.lower()}-{cfg['installationId']}":
        raise RuntimeError("Invalid installation identity.")
    if not SHEET.fullmatch(cfg["sheetUrl"]):
        raise RuntimeError("Invalid Sheet URL.")
    if cfg.get("specialistsTrial") and (PLATFORM != "Rakazo" or cfg.get("pgService") == "toolah-rakazo"):
        raise RuntimeError("Use Toolah Rakazo and a separate trial PostgreSQL database.")
    trial_sheet = PACKAGE / "TRIAL-SHEET.txt"
    if trial_sheet.is_file():
        allowed = trial_sheet.read_text(encoding="utf-8").strip()
        if SHEET.fullmatch(cfg["sheetUrl"]).group(1) != allowed or cfg.get("pgService") == "toolah-rakazo":
            raise RuntimeError("This package is restricted to the specialist trial Sheet and a separate database.")
    if not cfg.get("bookingAgent"):
        raise RuntimeError("Provide the authorized platform agent ID or name with --booking-agent.")
    if PLATFORM == "OpenBot":
        need("node")
        if not cfg.get("platformCli") or not Path(cfg["platformCli"]).is_file():
            raise RuntimeError("Supply the installed OpenBot CLI path with --platform-cli.")
    elif PLATFORM == "Rakazo":
        path = Path(cfg.get("loginFile") or "")
        if not path.is_file():
            raise RuntimeError("Supply a host-local Rakazo login JSON path with --rakazo-login.")
        if not WINDOWS and path.stat().st_mode & 0o077:
            raise RuntimeError("Restrict the Rakazo login file to its owner (chmod 600).")
    for key, pattern in [("bookingChat",GROUP),("bookingOwner",SENDER),("deliveryChat",GROUP),("deliverySender",SENDER)]:
        if cfg.get(key) and not pattern.fullmatch(cfg[key]):
            raise RuntimeError(f"Invalid WhatsApp identifier: {key}")
    if bool(cfg.get("bookingChat")) != bool(cfg.get("bookingOwner")):
        raise RuntimeError("Provide both booking chat and owner, or enroll the group interactively.")
    if cfg.get("deliveryChat"):
        if not (cfg.get("deliverySender") and cfg.get("deliveryGroup") and cfg.get("deliveryGroupSize",0) >= 2
                and Path(cfg.get("allocationTemplate") or "").is_file()):
            raise RuntimeError("Delivery requires an authorized sender, group name and size, and blank allocation XLSX template.")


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
    aliases = root / "party-forms.json"
    if not aliases.exists() and args.action != "verify":
        write(aliases, {"demo metals":"Demo Metals"})
    parties = read(aliases)
    if not isinstance(parties,dict) or any(k != k.strip().lower() or not k or not isinstance(v,str) or not v.strip() for k,v in parties.items()):
        raise RuntimeError("party-forms.json must map lowercase aliases to registered party names.")
    env = dict(os.environ)
    for key in ("PGSERVICE", "PGHOST", "PGDATABASE", "PGUSER", "PGPORT", "PGPASSWORD"):
        env.pop(key, None)
    env.update(BULLION_ROOT=str(where), BULLION_PARTY_FORMS=str(aliases),
               BULLION_ORCA_SESSION=cfg["bookingAgent"], BULLION_OPENBOT_AGENT=cfg["bookingAgent"], BULLION_RAKAZO_BOT=cfg["bookingAgent"])
    if cfg.get("platformCli"):
        env["BULLION_ORCA_CLI" if PLATFORM=="Orca" else "BULLION_OPENBOT_CLI"] = cfg["platformCli"]
    if cfg.get("workspace"):
        env["BULLION_ORCA_WORKSPACE"] = cfg["workspace"]
    if cfg.get("loginFile"):
        env["BULLION_RAKAZO_LOGIN"] = str(Path(cfg["loginFile"]).resolve())
    sheet = SHEET.fullmatch(cfg["sheetUrl"]).group(1)
    if args.action == "install" and cfg.get("specialistsTrial"):
        write(where / "sheets.json", {PLATFORM:sheet})
        write(where / "sheet-writer-settings.json",
              {"codex":cfg.get("codex") or "codex", "group":"", "after":0})
        command([executable(binaries,"bullion-sinks"),"initialize-trial-sheets"],env=env,timeout=180)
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
    if args.action == "install":
        write(where / "sheets.json", {PLATFORM:sheet})
        write(where / "sheet-writer-settings.json",
              {"codex":cfg.get("codex") or "codex", "group":cfg.get("bookingChat") or "", "after":0})
        if cfg.get("specialistsTrial"):
            command([sys.executable, PACKAGE / "provision-rakazo-specialists.py", "--root", root],
                    timeout=180)
            cfg.update(read(root / "server.json"))
        else:
            command([executable(binaries, "bullion-sinks"), "initialize-sheets"], env=env, timeout=180)
        print(f"{SLUG} installed at {root}. PostgreSQL schema and Sheet tabs are ready.")
        return
    pin = root / "enrollment.json"
    adapter = executable(binaries,"bullion-whatsapp")
    if not pin.exists():
        if args.action == "verify":
            raise RuntimeError("Start WhatsApp once before running verification.")
        if cfg.get("bookingChat"):
            write(pin, {"chat":cfg["bookingChat"],"sender":cfg["bookingOwner"]})
        elif args.action == "start":
            command([adapter,"-state-dir",state,"-pair","-identify-test","-enroll",pin],env=env)
        else:
            raise RuntimeError("Start WhatsApp once before running verification.")
    scope = read(pin)
    if not GROUP.fullmatch(scope["chat"]) or not SENDER.fullmatch(scope["sender"]):
        raise RuntimeError("Invalid saved WhatsApp enrollment.")
    if cfg.get("deliveryChat") == scope["chat"]:
        raise RuntimeError("Choose a separate group for Guha delivery.")
    if args.action == "verify":
        stored = subprocess.check_output([*sql,"-XqAt","-v","ON_ERROR_STOP=1","-c","SELECT installation || ':' || edition FROM public.toolaah_installation"],env=env,text=True)
        if stored.strip() != f"{identity}:{PLATFORM}":
            raise RuntimeError("This database belongs to a different installation.")
        check = subprocess.check_output([*sql,"-XqAt","-v","ON_ERROR_STOP=1","-c",f"SELECT count(*) FROM public.booking_results WHERE platform='{PLATFORM}' AND outcome->>'status' IN ('demo_booked','purchase_booked','gold_booked')"], env=env, text=True)
        if int(check.strip()) == 0:
            raise RuntimeError("Send one approved test booking before verifying Sheets against PostgreSQL.")
        command([executable(binaries,"bullion-sinks"),"verify-sheets"],env=env)
        return
    run = "guha-whatsapp-" + cfg["installationId"]
    write(where / "native-broadcast.json", {"mode":"independent","run":run,"platforms":[PLATFORM]})
    write(where / "booking-owner.json", {"group":scope["chat"],"owner":scope["sender"],"owner_phone":scope["sender"],"project":str(root)})
    write(where / "conversation-test-group.json", scope["chat"])
    write(where / "sheets.json", {PLATFORM:sheet})
    write(where / "sheet-writer-settings.json", {"codex":cfg.get("codex") or "codex","group":scope["chat"],"after":0})
    write(where / "routes.json", {})
    write(where / "delivery-groups.json", [cfg["deliveryChat"]] if cfg.get("deliveryChat") else [])
    listener = [adapter,"-state-dir",state,"-pair","-test-chat",scope["chat"],"-router",executable(binaries,"bullion-router"),"-queue-path",state/"queue.db"]
    listener += ["-allow-group-members"] if cfg.get("allowGroupMembers") else ["-test-sender",scope["sender"]]
    if cfg.get("deliveryChat"):
        storage = root / "guha"
        storage.mkdir(exist_ok=True)
        allocator = root / "guha.json"
        write(allocator,{"run":run,"chat":cfg["deliveryChat"],"senders":[cfg["deliverySender"]],"storage":str(storage),"template":str(Path(cfg["allocationTemplate"]).resolve())})
        adapter_config = root / "guha-adapter.json"
        write(adapter_config,{"Chat":cfg["deliveryChat"],"Senders":[cfg["deliverySender"]],"Storage":str(storage),"LinuxBinary":str(executable(binaries,"bullion-allocation")),"LinuxConfig":str(allocator),"Outbox":str(root/"training/sequential")})
        listener += ["-guha-trial",adapter_config,"-verify-private-group",cfg["deliveryGroup"],"-verify-group-size",str(cfg["deliveryGroupSize"])]
    workers = {name:[executable(binaries,name),"worker"] for name in ("bullion-native","bullion-sinks")}
    if (root / "specialists.json").is_file():
        specialists = read(root / "specialists.json")
        required = ("files", "nala", "delivery", "modifier")
        if (specialists.get("edition") != PLATFORM or specialists.get("sheet") != sheet
                or any(not specialists.get(role) for role in required)
                or len({specialists[role] for role in required} | {cfg["bookingAgent"]}) != 5):
            raise RuntimeError("Specialist routing must match this edition, trial Sheet and separate agent IDs.")
        role_service = {role:{PLATFORM:specialists[role]} for role in ("files","nala","delivery")}
        role_service["booking"] = {PLATFORM:cfg["bookingAgent"]}
        role_service["guha_booking_review"] = cfg.get("specialistsTrial") and not cfg.get("deliveryChat")
        write(where / "role-service.json", role_service)
        workers["bullion-specialists"] = [executable(binaries,"bullion-native"),"role-worker"]
    modifier_source = args.modifier_source or cfg.get("modifierSource")
    if args.modifier_only and not modifier_source:
        raise RuntimeError("A Modifier-only trial needs --modifier-source.")
    if args.modifier_only:
        env["BULLION_MODIFIER_ONLY"] = "1"
        env["BULLION_MODIFIER_EDITION"] = "Okra" if PLATFORM == "Orca" else PLATFORM
    if modifier_source:
        source = Path(modifier_source).expanduser().resolve(strict=True)
        if source == root or root.is_relative_to(source) or source.is_relative_to(root):
            raise RuntimeError("Keep the Modifier source checkout separate from the runtime.")
        base = subprocess.check_output(
            ["git", "-C", source, "rev-parse", "HEAD"], text=True, timeout=15
        ).strip()
        source_edition = subprocess.check_output(
            ["git", "-C", source, "show", f"{base}:platform.txt"], text=True, timeout=15
        ).strip()
        if source_edition != PLATFORM:
            raise RuntimeError("The Modifier source checkout belongs to a different edition.")
        runner = args.modifier_runner or cfg.get("modifierRunner") or ("wsl" if WINDOWS else "native")
        if cfg.get("modifierSource") != str(source) or cfg.get("modifierRunner") != runner:
            cfg.update(modifierSource=str(source), modifierRunner=runner)
            write(root / "server.json", cfg)
        write(where / "modifier-worker.json", {
            "source":str(source), "base":base, "platform":PLATFORM,
            "workspaces":str(root.with_name(root.name + "-modifier-checkouts")),
            "runner":runner,
        })
        workers["modifier"] = [sys.executable, PACKAGE / "modifier/worker.py", "--runtime", where]
    workers["whatsapp"] = listener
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
    ap.add_argument("action",choices=["install","start","up","verify"])
    default_root = Path(os.environ.get("LOCALAPPDATA",Path.home())) if WINDOWS else Path.home()/".local/state"
    ap.add_argument("--root",type=Path,default=default_root/SLUG)
    for key in ("sheet-url","pg-service","platform-cli","booking-agent","workspace","rakazo-login","booking-chat","booking-owner","delivery-chat","delivery-sender","delivery-group","allocation-template"):
        ap.add_argument("--"+key)
    ap.add_argument("--delivery-group-size",type=int,default=2)
    ap.add_argument("--modifier-source", help="separate local Git checkout for this edition's Modifier")
    ap.add_argument("--modifier-runner", choices=["wsl","native"], help="Rust test toolchain for Modifier")
    ap.add_argument("--modifier-only", action="store_true", help="listen only for Modifier messages in the approved group")
    ap.add_argument("--specialists-trial", action="store_true", help="provision all five Rakazo profiles in a separate trial")
    ap.add_argument("--codex",default="codex")
    ap.add_argument("--allow-group-members",action="store_true")
    ap.add_argument("--build",action="store_true")
    args = ap.parse_args()
    if args.specialists_trial and PLATFORM != "Rakazo":
        ap.error("--specialists-trial is available only for Toolah Rakazo")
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
        cfg = prepare(args,root,path)
        need(cfg.get("codex") or "codex")
        if not cfg.get("bookingAgent"):
            for key, option in (("platformCli", args.platform_cli), ("loginFile", args.rakazo_login),
                                ("workspace", args.workspace), ("bookingAgent", args.booking_agent)):
                if option:
                    cfg[key] = option
            if not cfg.get("bookingAgent"):
                try:
                    cfg["bookingAgent"] = provision(PLATFORM,root,cfg,PACKAGE,write)
                finally:
                    write(path,cfg)
            else:
                write(path,cfg)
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
