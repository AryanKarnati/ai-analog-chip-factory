"""Runs every test of the factory, many at once. `./test.sh` starts it.

The Rust tests are dealt out in groups of at most 12, one process per group; a test that runs a whole order gets a process
of its own. The Python tools that agents and tests use (assets/) have their own tests, run by pytest. A group's output is
shown only when it failed. The exit code is 0 only when every listed test ran and passed.
"""
from __future__ import annotations

import argparse
import json
import os
import re
import subprocess
import sys
import tempfile
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
GROUP = 12
WHOLE_ORDERS = "e2e"
SLOW_FIRST = ("e2e", "taskloop", "guard", "backends", "testrun", "foundry", "loops", "server", "cli")
RESULT = re.compile(r"test result: \w+\. (\d+) passed; (\d+) failed; (\d+) ignored")
PYTEST = re.compile(r"(\d+) (?:passed|failed|skipped|errors?|xfailed|xpassed)")
# Building needs the most memory of all. Where systemd can, it gets a limit of its own (as in run.sh).
LIMIT = ["systemd-run", "--user", "--scope", "--quiet", "--collect", "-p", "OOMPolicy=continue",
         "-p", "MemorySwapMax=256M", "-p", "MemoryMax=3G", "--"]


def limited(command: list[str]) -> list[str]:
    try:
        works = subprocess.run([*LIMIT, "true"], capture_output=True, timeout=20).returncode == 0
    except (OSError, subprocess.TimeoutExpired):
        works = False
    return [*LIMIT, *command] if works else command


def build() -> list[tuple[str, Path]]:
    """Builds the test programs. Each with the folder cargo would start it in."""
    command = limited(["cargo", "test", "--workspace", "--no-run", "--message-format=json-render-diagnostics"])
    done = subprocess.run(command, cwd=ROOT, stdout=subprocess.PIPE, text=True)
    if done.returncode != 0:
        sys.exit("The tests could not be built.")
    found = []
    for line in done.stdout.splitlines():
        message = json.loads(line)
        if message.get("reason") == "compiler-artifact" and message.get("executable") and message["profile"]["test"]:
            found.append((message["executable"], Path(message["manifest_path"]).parent))
    return found


def rust_groups(program: str, folder: Path, words: list[str]) -> list[tuple[str, list[str], Path, int]]:
    listed = subprocess.run([program, "--list", "--format", "terse"], cwd=folder, capture_output=True, text=True, check=True)
    names = [line.removesuffix(": test") for line in listed.stdout.splitlines() if line.endswith(": test")]
    crate = re.sub(r"-[0-9a-f]+$", "", Path(program).name).removeprefix("factory_")
    if words and crate not in words:
        names = [n for n in names if any(w in n for w in words)]
    by_module: dict[str, list[str]] = {}
    for name in names:
        module = "::".join(p for p in name.split("::")[:-1] if p != "tests") or crate
        by_module.setdefault(module, []).append(name)
    groups = []
    for module, mine in by_module.items():
        size = 1 if WHOLE_ORDERS in module else GROUP
        count = -(-len(mine) // size)
        # dealt out like cards, so that slow neighbours do not end up in one group
        for i in range(count):
            part = mine[i::count]
            groups.append((f"{crate} {module} {i + 1}/{count}", [program, "--exact", *part], folder, len(part)))
    return groups


def python_groups(words: list[str]) -> list[tuple[str, list[str], Path, int]]:
    files = [f for f in sorted((ROOT / "assets/tests").glob("test_*.py")) if not words or any(w in f.stem for w in words)]
    if not files:
        return []
    python = ROOT / ".venv/bin/python"
    if not python.exists():
        print("Making .venv with pytest, for the tests of the Python tools.", flush=True)
        subprocess.run([sys.executable, "-m", "venv", ROOT / ".venv"], check=True)
        subprocess.run([python, "-m", "pip", "install", "-q", "pytest"], check=True)
    groups = []
    for file in files:
        listed = subprocess.run([python, "-m", "pytest", "--collect-only", "-q", "-o", "addopts=", "-p", "no:cacheprovider", file], cwd=ROOT,
                                capture_output=True, text=True)
        names = [line for line in listed.stdout.splitlines() if "::" in line]
        if listed.returncode != 0 or not names:
            sys.exit(f"The tests of {file.name} could not be read:\n{listed.stdout}{listed.stderr}")
        count = -(-len(names) // (2 * GROUP))
        for i in range(count):
            part = names[i::count]
            groups.append((f"python {file.stem} {i + 1}/{count}", [str(python), "-m", "pytest", "-q", "-o", "addopts=", "-p", "no:cacheprovider", *part],
                           ROOT, len(part)))
    return groups


def run(group: tuple[str, list[str], Path, int], temp: str) -> tuple[bool, int]:
    name, command, folder, wanted = group
    began = time.monotonic()
    env = {"RUST_TEST_THREADS": "2", "RUST_BACKTRACE": "1", **os.environ, "TMPDIR": temp}
    # into a file, not a pipe: a program that a test left running would keep a pipe open
    with tempfile.TemporaryFile() as said:
        code = subprocess.run(command, cwd=folder, env=env, stdin=subprocess.DEVNULL, stdout=said, stderr=subprocess.STDOUT).returncode
        said.seek(0)
        text = said.read().decode(errors="replace")
    # the last line counts: a test may start test programs itself, and their lines come before it
    found = PYTEST.findall(text.strip().rsplit("\n", 1)[-1]) if name.startswith("python ") else (RESULT.findall(text) or [()])[-1]
    ran = sum(int(n) for n in found)
    ok = code == 0 and ran == wanted
    print(f"{'ok  ' if ok else 'FAIL'} {time.monotonic() - began:5.0f}s  {ran:3d}  {name}", flush=True)
    if not ok:
        print("\n".join(f"    {line}" for line in text.splitlines()[-80:]), flush=True)
    return ok, ran


def main() -> int:
    parser = argparse.ArgumentParser(prog="./test.sh", description="Runs every test, many at once.")
    parser.add_argument("words", nargs="*", help="only tests whose crate, module or name has one of these words")
    parser.add_argument("--jobs", type=int, default=max(2, (os.cpu_count() or 4) * 2 // 3), help="groups at once")
    asked = parser.parse_args()
    began = time.monotonic()
    groups = [g for program, folder in build() for g in rust_groups(program, folder, asked.words)] + python_groups(asked.words)
    if not groups:
        sys.exit("No test has that word.")
    rank = {word: i for i, word in enumerate(SLOW_FIRST)}
    groups.sort(key=lambda g: min((rank[w] for w in SLOW_FIRST if w in g[0]), default=len(rank)))
    total = sum(g[3] for g in groups)
    built = time.monotonic()
    # memory is quicker than a disk, when there is room for the tests' small files
    shm = Path("/dev/shm")
    fast = shm.is_dir() and os.access(shm, os.W_OK) and os.statvfs(shm).f_bavail * os.statvfs(shm).f_frsize > 2 << 30
    with tempfile.TemporaryDirectory(prefix="factory-tests-", dir=shm if fast else None, ignore_cleanup_errors=True) as temp, \
            ThreadPoolExecutor(asked.jobs) as pool:
        results = list(pool.map(lambda g: run(g, temp), groups))
    ran, seconds = sum(r[1] for r in results), time.monotonic() - built
    if all(ok for ok, _ in results) and ran == total:
        print(f"All {total} tests ran, none failed ({seconds:.0f} s, after {built - began:.0f} s of building).")
        return 0
    print(f"Some tests failed or did not run ({ran} of {total} ran, {seconds:.0f} s).")
    print("Look above for:", ", ".join(group[0] for group, (ok, _) in zip(groups, results) if not ok))
    return 1


if __name__ == "__main__":
    sys.exit(main())
