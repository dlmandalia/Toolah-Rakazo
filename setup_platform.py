"""Provision the local AI platform for one independent BBMS installation."""
import hashlib
import http.cookiejar
import json
import os
import secrets
import shutil
import subprocess
import time
import urllib.error
import urllib.request
from pathlib import Path

WINDOWS = os.name == "nt"
RAKAZO = "http://127.0.0.1:5173"
ASSETS = {
    ("Orca", True): ("stablyai/orca", "v1.4.311", "orca-windows-setup.exe",
                     "728a96f964902edd4669409bcff7e5707ea0dc17eb3ed83633c21279c6bd8efe"),
    ("Orca", False): ("stablyai/orca", "v1.4.311", "orca-linux.AppImage",
                      "2d9807218dd7d0b3815bf72c8fdfe0a4820ddf0c73320f0b972e406e1f2089dc"),
    ("OpenBot", True): ("nightly-labs/openbot", "v0.88.0", "OpenBot-0.88.0-x64.exe",
                        "0bb2525aada6e6c822e66e4b49ff9967f6c17dd6acc647f81494d1ff68b657d9"),
    ("OpenBot", False): ("nightly-labs/openbot", "v0.88.0", "OpenBot-0.88.0-x86_64.AppImage",
                         "9d3414253c864864f52777e0b803f7b335a149bcc2c279e79b2c5cec2334332a"),
}


def checksum(path):
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def download(url, path, expected):
    if not path.is_file() or checksum(path) != expected:
        pending = path.with_suffix(path.suffix + ".partial")
        with urllib.request.urlopen(url, timeout=60) as source, pending.open("wb") as dest:
            shutil.copyfileobj(source, dest)
        if checksum(pending) != expected:
            pending.unlink()
            raise RuntimeError(f"Checksum mismatch for {path.name}.")
        pending.replace(path)
    return path


def machine_json(args, timeout=90, **kwargs):
    result = subprocess.run(list(map(str, args)), text=True, encoding="utf-8",
                            capture_output=True, timeout=timeout, **kwargs)
    if result.returncode:
        raise RuntimeError(f"{Path(args[0]).name} {args[1]} failed (status {result.returncode}).")
    return json.loads(result.stdout)


def desktop(platform, root):
    directory = root / "platform"
    directory.mkdir(exist_ok=True)
    programs = Path(os.environ.get("LOCALAPPDATA", "")) / "Programs"
    if platform == "Orca":
        cli = programs / "orca/resources/bin/orca.exe" if WINDOWS else directory / "orca-linux.AppImage"
        if WINDOWS and shutil.which("orca"):
            cli = Path(shutil.which("orca"))
        if cli.is_file():
            return cli
    else:
        cli = (programs / "OpenBot/resources/cli/openbot-cli.mjs" if WINDOWS else
               directory / "squashfs-root/resources/cli/openbot-cli.mjs")
        if cli.is_file():
            return cli
    repo, tag, asset, digest = ASSETS[(platform, WINDOWS)]
    app = download(f"https://github.com/{repo}/releases/download/{tag}/{asset}", directory / asset, digest)
    if WINDOWS:
        subprocess.run([str(app), "/S"], check=True, timeout=300)
        if platform == "OpenBot":
            exe = programs / "OpenBot/OpenBot.exe"
            if exe.is_file():
                subprocess.Popen([str(exe)], creationflags=subprocess.CREATE_NO_WINDOW)
    else:
        app.chmod(0o700)
        if platform == "OpenBot":
            subprocess.run([str(app), "--appimage-extract"], cwd=directory, check=True,
                           stdout=subprocess.DEVNULL, timeout=180)
            subprocess.Popen([str(directory / "squashfs-root/AppRun")], cwd=directory)
    if not cli.is_file():
        raise RuntimeError(f"Locate the installed {platform} CLI using --platform-cli.")
    return cli


def setup_orca(root, cfg, brief):
    cli = cfg.get("platformCli") or desktop("Orca", root)
    cfg["platformCli"] = str(cli)
    workspace = root / "booking-workspace"
    workspace.mkdir(exist_ok=True)
    (workspace / "AGENTS.md").write_text(brief + "\n", encoding="utf-8")
    selector = "path:" + workspace.as_posix()

    def orca(*args, **kwargs):
        response = machine_json([cli, *args, "--json"], cwd=workspace, **kwargs)
        if not response.get("ok"):
            raise RuntimeError("Orca could not provision the booking chat. Check its Codex sign-in.")
        return response["result"]

    status = orca("status", timeout=30)
    if not status["runtime"]["reachable"]:
        subprocess.Popen([str(cli), "open"], cwd=workspace,
                         stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        deadline = time.monotonic() + 90
        while not orca("status", timeout=15)["runtime"]["reachable"]:
            if time.monotonic() >= deadline:
                raise RuntimeError("Orca did not start. Open Orca under the server account and retry.")
            time.sleep(2)
    listings = orca("worktree", "list")["worktrees"]
    if not any(Path(x["path"]) == workspace for x in listings):
        orca("repo", "add", "--kind", "folder", "--path", workspace)
    cfg["workspace"] = selector
    chats = orca("agent", "list", "--worktree", selector)["agents"]
    matching = [agent["orcaSessionId"] for agent in chats if agent.get("kind") == "chat"]
    if len(matching) > 1:
        raise RuntimeError("More than one Orca chat in the booking folder. Select one with --booking-agent.")
    if matching:
        return matching[0]
    launched = orca("agent", "launch", "--worktree", selector, "--agent", "codex", "--surface", "chat",
                    "--prompt", "Reply TOOLAH_SETUP_OK only. Do not use tools or write files.")
    outcome = launched["outcome"]
    if outcome["kind"] != "structured" or not outcome.get("sessionId"):
        raise RuntimeError("Orca has not exposed a Codex booking chat. Check its sign-in and retry.")
    return outcome["sessionId"]


def setup_openbot(root, cfg, brief):
    cli = cfg.get("platformCli") or desktop("OpenBot", root)
    cfg["platformCli"] = str(cli)
    if not shutil.which("node"):
        raise RuntimeError("Install Node.js LTS, then retry the OpenBot setup.")

    def openbot(*args, **kwargs):
        response = machine_json(["node", cli, *args, "--json"], **kwargs)
        return response

    try:
        data = openbot("list")
    except RuntimeError as error:
        raise RuntimeError("Start OpenBot, authorize a model, and enable Local scripts on one setup agent, then retry.") from error
    candidates = data["agents"] if isinstance(data, dict) else data
    name = "Toolah Booking " + cfg["installationId"]
    match = next((agent for agent in candidates if agent["name"] == name), None)
    if match:
        openbot("agent", "instructions", match["id"], "--set", "-", input=brief)
        return match["id"]
    if not candidates:
        raise RuntimeError("Enable Local scripts on one OpenBot setup agent, then retry.")
    seed = os.environ.get("TOOLAH_OPENBOT_SEED")
    if not seed and len(candidates) != 1:
        raise RuntimeError("Select an authorized OpenBot setup agent in TOOLAH_OPENBOT_SEED.")
    openbot("agent", "create", seed or candidates[0]["id"], name,
                      "--description", "Toolah sales booking fallback", "--task", "-",
                      "--id", name.replace(" ", "-"), input=brief)
    # Creation can succeed while OpenBot keeps Local scripts off for the new agent.
    current = openbot("list")
    visible = current["agents"] if isinstance(current, dict) else current
    match = next((agent for agent in visible if agent["name"] == name), None)
    if not match:
        raise RuntimeError(f"Enable Local scripts on newly created OpenBot agent {name}, then retry.")
    openbot("agent", "instructions", match["id"], "--set", "-", input=brief)
    return match["id"]


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args, **kwargs):
        return None


def rakazo_request():
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}), NoRedirect(),
                 urllib.request.HTTPCookieProcessor(http.cookiejar.CookieJar()))

    def api(path, body=None):
        payload = None if body is None else json.dumps(body).encode()
        request = urllib.request.Request(RAKAZO + path, data=payload,
                    headers={"Origin": RAKAZO, "Content-Type": "application/json"})
        with opener.open(request, timeout=15) as result:
            return json.load(result)

    return api


def setup_rakazo(root, cfg, brief, write):
    api = rakazo_request()
    directory = root / "platform"
    directory.mkdir(exist_ok=True)
    owned = directory / "managed-rakazo"
    credentials = root / "platform-private" / "rakazo-login.json"
    try:
        api("/api/auth/get-session")
        reachable = True
    except (urllib.error.URLError, ValueError):
        reachable = False
    if not reachable and (not cfg.get("loginFile") or (owned / ".env").is_file()):
        runner = ["wsl", "-d", "Ubuntu", "--exec"] if WINDOWS else []
        try:
            subprocess.run([*runner, "docker", "info"], check=True, capture_output=True, timeout=30)
            subprocess.run([*runner, "docker", "compose", "version"], check=True, capture_output=True, timeout=30)
        except (OSError, subprocess.CalledProcessError) as error:
            raise RuntimeError("Start Docker Engine with Compose in Ubuntu WSL 2 on Windows, or on the Linux host, then retry.") from error
        owned.mkdir(exist_ok=True)
        download("https://raw.githubusercontent.com/elie222/rakazo/v0.26.0/infra/compose/install-images.sh",
                 owned / "install-images.sh", "99a5245efb40d0a8e36f377b78993427a00d133959bc2d948d8d5bf8f2f7f83f")
        if WINDOWS:
            folder = subprocess.check_output([*runner, "wslpath", "-a", str(owned)], text=True).strip()
        else:
            folder = str(owned)
        subprocess.run([*runner, "setsid", "--wait", "bash", "-c",
                        'cd "$1" && COMPOSE_PROJECT_NAME="$2" RAKAZO_IMAGE_TAG=v0.26.0 bash install-images.sh',
                        "bbms", folder, "bbms-rakazo-platform-" + cfg["installationId"]],
                       stdin=subprocess.DEVNULL, check=True, timeout=1800)
        until = time.monotonic() + 120
        while True:
            try:
                api("/api/auth/get-session")
                break
            except (urllib.error.URLError, ValueError):
                if time.monotonic() >= until:
                    raise RuntimeError("Rakazo did not become reachable on loopback.")
                time.sleep(2)
    if not cfg.get("loginFile"):
        if not (owned / ".env").is_file():
            raise RuntimeError("An existing Rakazo service is running. Authorize it with a private --rakazo-login file.")
        if not credentials.exists():
            private = root / "platform-private"
            private.mkdir(mode=0o700, exist_ok=True)
            if WINDOWS:
                who = subprocess.check_output(["whoami"], text=True).strip()
                subprocess.run(["icacls", str(private), "/inheritance:r", "/grant:r", who + ":(OI)(CI)F"],
                               stdout=subprocess.DEVNULL, check=True)
            write(credentials, {"email": f"bbms-{cfg['installationId']}@toolah.invalid",
                                "password": secrets.token_urlsafe(32)})
        cfg["loginFile"] = str(credentials)
    login = json.loads(Path(cfg["loginFile"]).read_text(encoding="utf-8-sig"))
    try:
        api("/api/auth/sign-in/email", login)
    except urllib.error.HTTPError as error:
        managed = Path(cfg["loginFile"]) == root / "platform-private" / "rakazo-login.json"
        if not managed or error.code not in {400, 401, 403}:
            raise RuntimeError(f"Rakazo sign-in needs attention (HTTP {error.code}).") from error
        api("/api/auth/sign-up/email", {**login, "name": "Toolah BBMS"})

    def rpc(endpoint, body):
        return api("/rpc/bots/" + endpoint, {"json": body})["json"]

    title = "Sugriva · Sales Booking · Live " if cfg.get("production") else (
        "Sugriva · Sales Booking " if cfg.get("specialistsTrial") else "Toolah Booking "
    )
    def ensure_bot(name, instructions):
        result = rpc("list", {})
        bots = result["bots"] if isinstance(result, dict) else result
        matches = [bot for bot in bots if bot["name"] == name]
        if len(matches) > 1:
            raise RuntimeError(f"Rakazo has duplicate profiles named {name}.")
        if matches:
            return matches[0]["id"]
        return rpc("create", {"name": name, "title": "", "description": "Toolah BBMS",
                              "instructions": instructions, "notifyOnFinish": False})["id"]

    booking = ensure_bot(title + cfg["installationId"], brief)
    if cfg.get("production"):
        ids = {"booking": booking}
        for role, label, filename in (
            ("delivery", "Guha · Delivery", "Guha.md"),
            ("files", "File Processing", "File-Processing.md"),
            ("nala", "Nala · Rules and Skills", "Nala.md"),
            ("modifier", "Modifier", "Modifier.md"),
            ("communications", "Communications Settings", "Communications.md"),
        ):
            instructions = (Path(__file__).parent / filename).read_text(encoding="utf-8-sig").strip()
            if role == "communications":
                instructions += "\n\nAssigned policy: " + str(root / "communications/policy.json")
            ids[role] = ensure_bot(f"{label} · Live {cfg['installationId']}", instructions)
        if len(set(ids.values())) != len(ids):
            raise RuntimeError("Rakazo did not assign six distinct agent profiles.")
        cfg["agents"] = ids
    return booking


def provision(platform, root, cfg, package, write):
    brief = (package / "Booking.md").read_text(encoding="utf-8").strip()
    if platform == "Rakazo":
        return setup_rakazo(root, cfg, brief, write)
    if platform == "Orca":
        return setup_orca(root, cfg, brief)
    return setup_openbot(root, cfg, brief)
