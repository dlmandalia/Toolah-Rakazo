"""Review and apply an owner-approved Rust patch in a Modifier checkout."""

import argparse
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
from pathlib import Path


def git(repo, *args, patch=None):
    result = subprocess.run(
        ["git", "-C", str(repo), *args], input=patch, capture_output=True
    )
    if result.returncode:
        raise ValueError(result.stderr.decode("utf-8", errors="replace").strip())
    return result.stdout


def load_review(args):
    repo = args.repo.resolve()
    if Path(git(repo, "rev-parse", "--show-toplevel").decode().strip()).resolve() != repo:
        raise ValueError("Select the root of the isolated product checkout")
    branch = git(repo, "branch", "--show-current").decode().strip()
    if not branch.startswith("modifier/"):
        raise ValueError("Use a dedicated modifier/ branch")
    if git(repo, "status", "--porcelain", "--untracked-files=all"):
        raise ValueError("The Modifier checkout must be clean")
    platform = (repo / "platform.txt").read_text().strip()
    if platform not in {"Orca", "OpenBot", "Rakazo"}:
        raise ValueError("Select an Orca, OpenBot or Rakazo product checkout")

    with args.patch.open("rb") as stream:
        patch = stream.read(256 * 1024 + 1)
    if not patch or len(patch) > 256 * 1024:
        raise ValueError("Supply a nonempty Git patch under 256 KiB")
    if git(repo, "apply", "--summary", "-", patch=patch):
        raise ValueError("This command only modifies existing Rust files")
    rows = git(repo, "apply", "--numstat", "-z", "-", patch=patch).split(b"\0")
    paths = []
    for row in filter(None, rows):
        added, removed, filename = row.split(b"\t", 2)
        path = filename.decode("utf-8")
        if not (added.isdigit() and removed.isdigit()
                and re.fullmatch(r"engine/src/(?:[\w-]+/)*[\w-]+\.rs", path, re.ASCII)):
            raise ValueError("Only text changes in engine/src Rust files are allowed")
        tracked = git(repo, "ls-files", "--stage", "--", path)
        target = repo / path
        if (not tracked.startswith((b"100644 ", b"100755 "))
                or not target.is_file() or target.resolve() != target):
            raise ValueError(f"Use a regular tracked Rust file: {path}")
        paths.append(path)
    if not paths:
        raise ValueError("The patch contains no Rust edits")
    git(repo, "apply", "--check", "-", patch=patch)

    tests = ["cargo", "test", "--locked", "--manifest-path", "engine/Cargo.toml"]
    if args.test_bin:
        tests.extend(["--bin", args.test_bin])
    if args.test_filter:
        tests.extend(["--", "--exact", args.test_filter])
    base = git(repo, "rev-parse", "HEAD").decode().strip()
    scope = None
    if args.runtime:
        owner = json.loads((args.runtime.resolve(strict=True) / "booking-owner.json").read_text(encoding="utf-8"))
        scope = [owner["group"], owner["owner"]]
    metadata = json.dumps([platform, base, branch, tests, scope], separators=(",", ":")).encode()
    approval = hashlib.sha256(metadata + b"\0" + patch).hexdigest()
    return repo, patch, tests, paths, approval, base, scope


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=("review", "stage", "apply"))
    parser.add_argument("--repo", type=Path, required=True)
    parser.add_argument("--patch", type=Path, required=True)
    parser.add_argument("--test-bin")
    parser.add_argument("--test-filter")
    parser.add_argument("--approve")
    parser.add_argument("--runtime", type=Path, help="product runtime for WhatsApp approval")
    args = parser.parse_args()
    if args.test_filter and not args.test_bin:
        parser.error("--test-filter requires --test-bin")
    if any(value and not re.fullmatch(r"[a-zA-Z0-9_:-]+", value)
           for value in (args.test_bin, args.test_filter)):
        parser.error("Invalid test binary or filter")

    try:
        repo, patch, tests, paths, approval, base, scope = load_review(args)
        if args.action in {"review", "stage"}:
            print(patch.decode("utf-8"), end="\n")
            print(f"Files: {', '.join(paths)}")
            print(f"Tests: {' '.join(tests)}")
            print(f"Review ID: {approval}")
        if args.action == "review":
            return 0
        if args.action == "stage":
            if not args.runtime:
                raise ValueError("Provide the isolated product runtime for staging")
            runtime = args.runtime.resolve(strict=True)
            owner_file = runtime / "booking-owner.json"
            if not owner_file.is_file():
                raise ValueError("Use an enrolled product runtime")
            if repo.is_relative_to(runtime.parent) or runtime.is_relative_to(repo):
                raise ValueError("Keep the test checkout separate from the installation")
            plans = runtime / "modifier-inbox"
            plans.mkdir(mode=0o700, exist_ok=True)
            patch_path = plans / f"{approval}.diff"
            try:
                patch_fd = os.open(patch_path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
            except FileExistsError:
                if patch_path.read_bytes() != patch:
                    raise ValueError("The saved review patch no longer matches the proposed diff")
            else:
                with os.fdopen(patch_fd, "wb") as stream:
                    stream.write(patch)
            plan = {
                "platform": (repo / "platform.txt").read_text().strip(),
                "review": approval,
                "repo": str(repo),
                "patch": str(patch_path),
                "patch_sha256": hashlib.sha256(patch).hexdigest(),
                "base": base,
                "scope": scope,
                "files": paths,
                "tests": tests,
                "python": sys.executable,
                "tool": str(Path(__file__).resolve()),
                "testBin": args.test_bin,
                "testFilter": args.test_filter,
            }
            fd = os.open(plans / f"{approval}.json", os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
            with os.fdopen(fd, "w", encoding="utf-8") as stream:
                json.dump(plan, stream)
            print(f"WhatsApp review command: Modifier: review {approval}")
            return 0

        if args.approve != approval:
            raise ValueError("Approval does not match this patch, base and test selection")
        if not shutil.which(tests[0]):
            raise ValueError("Cargo must be available before applying a Rust patch")
        git(repo, "apply", "-", patch=patch)
        print("Approved Rust patch applied. Running tests.", flush=True)
        result = subprocess.run(tests, cwd=repo, text=True, encoding="utf-8",
                                errors="replace", stdout=subprocess.PIPE)
        print(result.stdout, end="")
        if result.returncode or not any(
            re.search(r"test result: ok\. [1-9][0-9]* passed", line)
            for line in result.stdout.splitlines()
        ):
            raise ValueError("Tests failed or ran zero cases. Review the isolated checkout.")
        print("Tests passed. The Rust changes are ready for review.")
        return 0
    except (OSError, ValueError, KeyError) as error:
        print(f"Modifier: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
