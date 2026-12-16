"""Review and apply an owner-approved Rust patch in a Modifier checkout."""

import argparse
import hashlib
import json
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
    if (repo / "platform.txt").read_text().strip() not in {"Orca", "OpenBot", "Rakazo"}:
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
    metadata = json.dumps([base, branch, tests], separators=(",", ":")).encode()
    approval = hashlib.sha256(metadata + b"\0" + patch).hexdigest()
    return repo, patch, tests, paths, approval


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=("review", "apply"))
    parser.add_argument("--repo", type=Path, required=True)
    parser.add_argument("--patch", type=Path, required=True)
    parser.add_argument("--test-bin")
    parser.add_argument("--test-filter")
    parser.add_argument("--approve")
    args = parser.parse_args()
    if args.test_filter and not args.test_bin:
        parser.error("--test-filter requires --test-bin")
    if any(value and not re.fullmatch(r"[a-zA-Z0-9_:-]+", value)
           for value in (args.test_bin, args.test_filter)):
        parser.error("Invalid test binary or filter")

    try:
        repo, patch, tests, paths, approval = load_review(args)
        if args.action == "review":
            print(patch.decode("utf-8"), end="\n")
            print(f"Files: {', '.join(paths)}")
            print(f"Tests: {' '.join(tests)}")
            print(f"Review ID: {approval}")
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
    except (OSError, ValueError) as error:
        print(f"Modifier: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
