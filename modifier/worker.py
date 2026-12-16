"""Supervised WhatsApp Modifier worker for bounded Rust display edits."""
import argparse
import difflib
import hashlib
import json
import os
import re
import socket
import subprocess
import time
from pathlib import Path

from change import git, load_review

FILE = "engine/src/bin/shared/telemetry.rs"
TOKEN_TEST = "engine/src/bin/native/tests.rs"
LABELS = (
    (r"\b(?:missing|unavailable) (?:processing )?(?:time|timing)\b|\bprocessing time unavailable\b",
     "Processing time unavailable"),
    (r"\b(?:missing|unreported) (?:ai )?tokens\b|\bai tokens not yet reported\b",
     "AI tokens not yet reported"),
)


def sha(text):
    return hashlib.sha256(text.encode()).hexdigest()


def read(path):
    return json.loads(path.read_text(encoding="utf-8-sig"))


def write(path, value):
    path.parent.mkdir(parents=True, exist_ok=True)
    staged = path.with_suffix(".tmp")
    with staged.open("w", encoding="utf-8") as output:
        json.dump(value, output, ensure_ascii=False)
        output.flush()
        os.fsync(output.fileno())
    staged.replace(path)


def scope(runtime):
    owner = read(runtime / "booking-owner.json")
    return [owner["group"], owner["owner"]]


def fields(request):
    target = next((value for pattern, value in LABELS if re.search(pattern, request, re.I)), None)
    quoted = re.search(r'\bto\s+(["“])(.+?)(?:"|”)\s*[.!]?$', request, re.I)
    if not quoted:
        quoted = re.search(r"\bto\s+'([^']+)'\s*[.!]?$", request, re.I)
    plain = re.search(r"\b(?:wording|text|label)\s+to\s+(.+)$", request, re.I)
    replacement = (quoted.groups()[-1] if quoted else plain.group(1) if plain else "").strip()
    if target and not replacement and re.search(r"\b(?:change|update|rename|reword)\b", request, re.I):
        replacement = ("Timing was not recorded" if target == "Processing time unavailable"
                       else "AI token count unavailable")
    if not target or not replacement:
        raise ValueError('Tell me which receipt wording to change and what it should say. Example: '
                         'Modifier: change the missing timing wording to "Timing unavailable". '
                         'I can also change the unreported AI tokens wording.')
    if len(replacement) > 120 or not replacement.isprintable() or any(c in replacement for c in '`{}'):
        raise ValueError("Use a plain single-line label of up to 120 characters.")
    if target == replacement:
        raise ValueError("That wording is already in the selected revision.")
    return target, replacement


def verify_source(source, platform, base):
    if not source.is_dir() or not re.fullmatch(r"[0-9a-f]{40}", base):
        raise ValueError("Modifier needs a local product checkout pinned to a Git revision.")
    if git(source, "show", f"{base}:platform.txt").decode().strip() != platform:
        raise ValueError("The Modifier source checkout belongs to another product.")


def proof_args(repo, patch, runtime):
    return argparse.Namespace(repo=repo, patch=patch, runtime=runtime,
                              test_bin="bullion-native", test_filter=None)


def prepare(runtime, cfg, job, key):
    old, new = fields(job["value"])
    source = Path(cfg["source"])
    base = cfg["base"]
    verify_source(source, cfg["platform"], base)
    store = runtime / "modifier-state"
    checkout = Path(cfg["workspaces"]) / key
    checkout.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    if not checkout.exists():
        creating = checkout.with_name(checkout.name + "-creating")
        if creating.exists():
            raise ValueError("A prior checkout was interrupted. Send a fresh Modifier request.")
        subprocess.run(["git", "clone", "--quiet", "--no-local", "--no-checkout", "--",
                        str(source), str(creating)], check=True, timeout=180, capture_output=True)
        git(creating, "switch", "--quiet", "-c", "modifier/" + key[:16], base)
        creating.replace(checkout)
    if git(checkout, "rev-parse", "HEAD").decode().strip() != base:
        raise ValueError("The isolated checkout is no longer on the reviewed revision.")
    current = (checkout / FILE).read_bytes().decode()
    needle = json.dumps(old, ensure_ascii=False) + ".into()"
    if current.count(needle) != 1:
        raise ValueError("I could not locate one exact editable label in this revision.")
    edit = json.dumps(new, ensure_ascii=False) + ".into()"
    changed = current.replace(needle, edit, 1)
    def diff_for(path, before, after):
        return "".join(difflib.unified_diff(before.splitlines(keepends=True), after.splitlines(keepends=True),
                                            fromfile=f"a/{path}", tofile=f"b/{path}", n=2))

    diff = diff_for(FILE, current, changed)
    if old == "AI tokens not yet reported":
        regression = (checkout / TOKEN_TEST).read_bytes().decode()
        # This expectation includes a literal escaped WhatsApp footer prefix.
        safe_label = json.dumps(new, ensure_ascii=False)[1:-1]
        if regression.count(old) != 1:
            raise ValueError("I could not locate the matching receipt regression expectation.")
        diff += diff_for(TOKEN_TEST, regression, regression.replace(old, safe_label, 1))
    patch = store / "patches" / (key + ".diff")
    patch.parent.mkdir(parents=True, exist_ok=True)
    patch.write_bytes(diff.encode())
    _, _, _, paths, review, _, _ = load_review(proof_args(checkout, patch, runtime))
    runner = cfg.get("runner", "native")
    review = sha(review + ":" + runner)
    state = store / "plans" / (review + ".json")
    plan = {"origin":key, "platform":cfg["platform"], "scope":job["scope"], "base":base, "runner":runner,
            "patch_sha":sha(diff), "paths":paths, "new_text":new, "state":"reviewed"}
    if not state.exists():
        write(state, plan)
    return preview(plan, diff, review)


def preview(plan, diff, review):
    edition = "Okra" if plan["platform"] == "Orca" else plan["platform"]
    return (f"Proposed change • {plan['base'][:12]}\n"
            f"Files: {', '.join(plan['paths'])}\n"
            f"Tests: cargo test --locked --bin bullion-native ({plan['runner']})\n\n"
            f"```\n{diff}```\n"
            f"To apply and test in the isolated checkout, send:\nModifier {edition}: approve {review}")


def test_environment():
    keep = {"PATH", "PATHEXT", "SYSTEMROOT", "WINDIR", "TEMP", "TMP", "USERPROFILE",
            "HOME", "APPDATA", "LOCALAPPDATA", "CARGO_HOME", "RUSTUP_HOME",
            "RUSTUP_TOOLCHAIN", "CARGO_TARGET_DIR"}
    return {name: value for name, value in os.environ.items() if name.upper() in keep}


def run_tests(tests, directory, runner):
    env = test_environment()
    if runner == "wsl":
        linux_dir = subprocess.check_output(["wsl", "-d", "Ubuntu", "--exec", "wslpath", "-a",
                                             directory.as_posix()], env=env, text=True, timeout=12).strip()
        extra = []
        if env.get("CARGO_TARGET_DIR"):
            extra = ["env", "CARGO_TARGET_DIR=" + env["CARGO_TARGET_DIR"]]
        tests = ["wsl", "-d", "Ubuntu", "--cd", linux_dir, "--exec", *extra,
                 "sh", "-c", 'export PATH="$HOME/.cargo/bin:$PATH"; exec cargo "$@"', "cargo", *tests[1:]]
    return subprocess.run(tests, cwd=directory, env=env, check=False, text=True,
                          errors="replace", capture_output=True, timeout=420)


def decide(runtime, cfg, job, key):
    if job["platform"] != cfg["platform"] or job["scope"] != scope(runtime):
        raise ValueError("The installation or enrolled owner changed. Send a fresh request.")
    if job["action"] == "prepare":
        return prepare(runtime, cfg, job, key)
    review = job["value"]
    if not re.fullmatch(r"[0-9a-f]{64}", review):
        raise ValueError("Send the full review ID.")
    state_path = runtime / "modifier-state/plans" / (review + ".json")
    if not state_path.exists():
        raise ValueError("I can’t find that review in this installation.")
    plan = read(state_path)
    if plan["scope"] != job["scope"] or plan["platform"] != cfg["platform"]:
        raise ValueError("This review belongs to a different installation or owner.")
    origin = plan["origin"]
    if not re.fullmatch(r"[0-9a-f]{64}", origin):
        raise ValueError("Invalid proposal origin.")
    patch = runtime / "modifier-state/patches" / (origin + ".diff")
    diff = patch.read_bytes().decode()
    if sha(diff) != plan["patch_sha"]:
        raise ValueError("The reviewed diff changed. Send a fresh request.")
    if job["action"] == "review":
        return preview(plan, diff, review)
    if plan["state"] in {"passed", "failed", "interrupted"}:
        return plan["result"]
    if plan["state"] == "applying":
        result = ("The worker was interrupted during approval. The checkout was retained for inspection. "
                  "This approval will not apply again.")
        write(state_path, dict(plan, state="interrupted", result=result))
        return result
    if job["action"] == "status":
        return f"Awaiting owner approval.\nModifier: approve {review}"
    receipt = runtime.parent / "training/sequential" / origin / (cfg["platform"] + ".sent")
    if not receipt.is_file():
        raise ValueError("Wait for the original proposal to arrive in WhatsApp before approving.")
    checkout = Path(cfg["workspaces"]) / origin
    verify_source(checkout, cfg["platform"], plan["base"])
    directory, exact_patch, tests, _, bound, base, _ = load_review(proof_args(checkout, patch, runtime))
    if sha(bound + ":" + plan["runner"]) != review or plan["base"] != base:
        raise ValueError("The proposal no longer matches the reviewed revision or tests.")
    write(state_path, dict(plan, state="applying", approved_by=key))
    try:
        git(directory, "apply", "-", patch=exact_patch)
        applied = json.dumps(plan["new_text"], ensure_ascii=False).encode() in (checkout / FILE).read_bytes()
        if not applied:
            raise ValueError("The expected edit was absent after Git applied the diff.")
        test = run_tests(tests, directory, plan["runner"])
        matches = [int(n) for n in re.findall(r"test result: ok\. ([1-9][0-9]*) passed", test.stdout)]
        (state_path.parent / (review + ".log")).write_text(test.stdout + test.stderr, encoding="utf-8")
        if test.returncode or not matches:
            raise ValueError("Cargo tests failed or returned zero passing cases.")
        message = (f"✅ Approved patch applied and tested in the isolated checkout.\n"
                   f"{sum(matches)} Rust tests passed.\n"
                   f"Revision {base[:12]} · Review {review}\nDeployment is a separate approval.")
        write(state_path, dict(plan, state="passed", result=message, approved_by=key))
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        print(f"Modifier test {review} failed: {error}", flush=True)
        message = ("⚠️ The approved change did not pass verification. The isolated checkout was retained. "
                   "This approval will not apply again.")
        write(state_path, dict(plan, state="failed", result=message, approved_by=key))
    return message


def work(runtime, cfg):
    inbox = runtime / "modifier-jobs"
    inbox.mkdir(exist_ok=True)
    for path in sorted(inbox.glob("*.json"), key=lambda item: item.stat().st_mtime_ns):
        key = path.stem
        if not re.fullmatch(r"[0-9a-f]{64}", key):
            continue
        folder = runtime.parent / "training/sequential" / key
        ready = folder / (cfg["platform"] + ".ready")
        if ready.exists() or ready.with_suffix(".sent").exists():
            path.unlink()
            continue
        try:
            job = read(path)
            if sha(job["id"]) != key:
                raise ValueError("The request has an invalid event ID.")
            body = decide(runtime, cfg, job, key)
        except ValueError as error:
            body = str(error)
        except (OSError, KeyError, subprocess.SubprocessError) as error:
            print(f"Modifier job {key} could not finish: {error}", flush=True)
            body = "I could not prepare or test this change. Check the Modifier worker log."
        if body.startswith(("Proposed change", "✅")):
            ready.with_suffix(".status").write_text("specialist_reply", encoding="ascii")
        elif body.startswith("Tell me which receipt wording"):
            ready.with_suffix(".status").write_text("clarification", encoding="ascii")
        write(ready, f"Modifier · {cfg['platform']}\n{body}")
        path.unlink()


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--runtime", type=Path, required=True)
    parser.add_argument("--once", action="store_true")
    args = parser.parse_args()
    runtime = args.runtime.resolve()
    cfg = read(runtime / "modifier-worker.json")
    if cfg["platform"] not in {"Orca", "OpenBot", "Rakazo"}:
        raise ValueError("Unknown product edition.")
    verify_source(Path(cfg["source"]), cfg["platform"], cfg["base"])
    with socket.socket() as lock:
        lock.bind(("127.0.0.1", 45000 + int(sha(str(runtime))[:6], 16) % 16000))
        while True:
            work(runtime, cfg)
            if args.once:
                break
            time.sleep(0.4)


if __name__ == "__main__":
    main()
