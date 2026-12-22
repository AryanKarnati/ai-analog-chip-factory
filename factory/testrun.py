"""Run a task's tests against one maker approach (DESIGN.md §5.2), check that a test can fail (§5.5 I) and self-test
a ruler (§5.5 A).

A test part is a list of ``(part_name, {filename: text})``. Each part runs in its own fresh temporary folder that
holds a copy of the approach's outputs/, the answer as result.json, and the part's files. inputs/ and tools/ are the
factory's own (``base_dir``), never the maker's copies: read-only in the sandbox, links without it.
Every folder is made inside ``hidden_root`` when given (mode 0700, a place makers are denied) and deleted afterwards.
The hidden part's output never reaches a maker: its details show "(hidden)" and its case text is prefixed
"Hidden test: ". The sealed items are written to its sealed/ folder, named by FACTORY_SEALED. The open part never
sees them. ``jail`` gives the sandbox prefix for a folder (machine.jail): a test runs code that agents wrote (§5.5 R).
"""
from __future__ import annotations

import ast
import json
import os
import re
import shutil
import signal
import subprocess
import sys
import tempfile
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
from pathlib import Path
from typing import Callable, Iterator

from factory import machine
from factory.contracts import TestOutcome

# (a folder, {folder in it: folder it shows read-only}) -> the command prefix that runs a program with only it writable
Jail = Callable[[Path, dict], list[str]]
SHOWN = ("inputs", "tools")

TAIL_LINES = 20
HIDDEN_CASE_MAX = 300
HIDDEN_PART = "hidden"
CHECK_JOBS = 4
NOTHING_PASSES = "The test passes with nothing made, so it tests nothing."
EMPTY_ANSWER = {"summary": "", "numbers": [], "artifacts": [], "library": [], "requests": [], "tools": [],
                "journal": [], "seal": [], "decision_needed": None}
_MISSING_MODULE = re.compile(r"ModuleNotFoundError: No module named '([^']+)'")


def _is_test_name(name: str) -> bool:
    base = Path(name).name
    return base.startswith("test_") and base.endswith(".py")


def _text(value) -> str:
    if value is None:
        return ""
    if isinstance(value, bytes):
        return value.decode("utf-8", errors="replace")
    return str(value)


def _tail(output: str) -> str:
    lines = output.splitlines()
    return "\n".join(lines[-TAIL_LINES:]).rstrip()


def _last_json_object(stdout: str) -> dict | None:
    """The last non-empty stdout line, if it is a JSON object."""
    for line in reversed(stdout.splitlines()):
        if line.strip():
            try:
                obj = json.loads(line)
            except (ValueError, TypeError):
                return None
            return obj if isinstance(obj, dict) else None
    return None


def _write_part(root: Path, files: dict[str, str]) -> None:
    for name, text in files.items():
        target = (root / name).resolve()
        if root.resolve() not in target.parents:
            raise ValueError(f"test file name escapes its folder: {name!r}")
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(text, encoding="utf-8")


def copy_folder(src: Path, dst: Path) -> None:
    """Copy what is in src into dst (made if missing); links stay links. One cp process: Python's own copy takes the
    interpreter's lock for every small file, which is many times slower when ten loops copy at once."""
    dst.mkdir(parents=True, exist_ok=True)
    done = subprocess.run(["cp", "-R", "--", f"{src}/.", str(dst)], capture_output=True, text=True)
    if done.returncode:
        raise OSError(f"{src.name}/ could not be copied: {done.stderr.strip()[:300]}")


def _prepare(root: Path, outputs: Path | None, base_dir: Path, answer: dict, files: dict[str, str], *,
             hidden: bool = False, sealed: dict[str, str] | None = None, jailed: bool = False) -> None:
    """Fill a test's folder. outputs None: nothing was made. jailed: the sandbox shows inputs/ and tools/ itself."""
    if outputs is not None and outputs.is_dir():
        copy_folder(outputs, root / "outputs")
    else:
        (root / "outputs").mkdir()
    for sub in SHOWN:
        if jailed or not (base_dir / sub).is_dir():
            (root / sub).mkdir()
        else:
            (root / sub).symlink_to((base_dir / sub).resolve(), target_is_directory=True)
    (root / "result.json").write_text(json.dumps(answer, indent=1), encoding="utf-8")
    _write_part(root, files)
    if hidden:
        (root / "sealed").mkdir(exist_ok=True)
        _write_part(root / "sealed", dict(sealed or {}))


def _could_not_start(exc: BaseException) -> TestOutcome:
    reason = " ".join(str(exc).split()) or exc.__class__.__name__
    return TestOutcome(passed=False, case=f"The test could not start: {reason[:200]}")


def _kill_group(proc: subprocess.Popen) -> None:
    """Kill the test's whole process group, so grandchildren (sleep, ngspice, ...) die with it."""
    try:
        os.killpg(proc.pid, signal.SIGKILL)
    except (ProcessLookupError, PermissionError):
        pass


@contextmanager
def _folder(part_name: str, hidden_root: Path | None) -> Iterator[Path]:
    """A fresh folder for one part (mode 0700), deleted on exit. It goes under hidden_root when given."""
    if hidden_root is not None:
        Path(hidden_root).mkdir(parents=True, exist_ok=True)
    tmp = tempfile.mkdtemp(prefix=f"factory-{part_name}-", dir=str(hidden_root) if hidden_root is not None else None)
    try:
        yield Path(tmp).absolute()
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


def _env(root: Path, hidden: bool) -> dict[str, str]:
    env = machine.test_env()
    env.pop("FACTORY_SEALED", None)
    env.update({
        "FACTORY_OUTPUTS": str(root / "outputs"),
        "FACTORY_INPUTS": str(root / "inputs"),
        "FACTORY_TOOLS": str(root / "tools"),
        "FACTORY_RESULT": str(root / "result.json"),
        "PYTHONDONTWRITEBYTECODE": "1",
    })
    if hidden:
        env["FACTORY_SEALED"] = str(root / "sealed")
    return env


def _capture(argv: list[str], cwd: Path, env: dict[str, str], timeout_s: float) -> tuple[int | None, str, str, bool]:
    """Run argv in its own process group. Returns (exit code or None, stdout, stderr, timed out)."""
    proc = subprocess.Popen(
        argv, cwd=str(cwd), env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        text=True, encoding="utf-8", errors="replace", start_new_session=True)
    try:
        stdout, stderr = proc.communicate(timeout=timeout_s)
    except subprocess.TimeoutExpired:
        _kill_group(proc)
        try:
            stdout, stderr = proc.communicate(timeout=10)
        except subprocess.TimeoutExpired:
            proc.kill()
            stdout, stderr = "", ""
        return None, _text(stdout), _text(stderr), True
    _kill_group(proc)  # leftovers from the test's own children, if any
    return proc.returncode, _text(stdout), _text(stderr), False


def _run_one(name: str, root: Path, env: dict[str, str], timeout_s: float, python: str, prefix: list[str]) -> dict:
    """Run one test file. Returns {"passed", "exit", "tail", "case", "metrics", "stderr", ...}."""
    code, stdout, stderr, timed_out = _capture([*prefix, python, name], root, env, timeout_s)
    if timed_out:
        return {"passed": False, "exit": None, "tail": _tail(stdout + stderr), "metrics": {}, "json_case": None,
                "timed_out": True, "stderr": stderr}
    obj = _last_json_object(stdout)
    metrics = obj.get("metrics") if obj and isinstance(obj.get("metrics"), dict) else {}
    passed = code == 0 and (obj is None or "pass" not in obj or obj["pass"] is True)
    tail = _tail(stdout + ("\n" + stderr if stderr else ""))
    json_case = obj.get("case") if obj else None
    if not (isinstance(json_case, str) and json_case.strip()):
        json_case = None
    return {"passed": passed, "exit": code, "tail": tail, "metrics": metrics,
            "json_case": json_case.strip() if json_case else None, "timed_out": False, "stderr": stderr}


def _case_text(name: str, res: dict, hidden: bool) -> str:
    """The case for a failing file. A hidden file never contributes its output: only its JSON case or a fixed sentence."""
    if hidden:
        if res["json_case"]:
            text = "Hidden test: " + res["json_case"]
        elif res["timed_out"]:
            text = f"Hidden test: {name} timed out after {res['timeout_s']:g} s."
        else:
            text = f"Hidden test: {name} failed (exit {res['exit']})."
        return text[:HIDDEN_CASE_MAX]
    if res["json_case"]:
        return res["json_case"]
    if res["timed_out"]:
        return f"timed out after {res['timeout_s']:g} s"
    if res["tail"]:
        return res["tail"]
    return f"{name} failed with exit code {res['exit']}"


def _run_names(part_name: str, files: dict[str, str], names: list[str], outputs: Path | None, base_dir: Path,
               answer: dict, timeout_s: float, python: str, hidden_root: Path | None,
               sealed: dict[str, str] | None, jail: Jail | None) -> dict:
    """Run the named test files of one part in one fresh folder. Returns {name: result}. Raises when the folder
    cannot be prepared."""
    hidden = part_name == HIDDEN_PART
    results: dict[str, dict] = {}
    with _folder(part_name, hidden_root) as root:
        _prepare(root, outputs, base_dir, answer, files, hidden=hidden, sealed=sealed, jailed=jail is not None)
        env = _env(root, hidden)
        prefix = jail(root, {s: base_dir / s for s in SHOWN if (base_dir / s).is_dir()}) if jail else []
        for name in names:
            res = _run_one(name, root, env, timeout_s, python, prefix)
            res["timeout_s"] = timeout_s
            results[name] = res
    return results


def run_tests(parts: list[tuple[str, dict[str, str]]], approach_dir: Path, answer: dict,
              timeout_s: float = 900, verify: Callable[[Path], list[str]] | None = None, *,
              base_dir: Path | None = None, python: str | None = None, hidden_root: Path | None = None,
              sealed: dict[str, str] | None = None, jail: Jail | None = None) -> TestOutcome:
    """Run every test file of every part against one approach. See DESIGN.md §5.2 and §5.5 H, J, R. base_dir holds
    the factory's own inputs/ and tools/ (default: the approach's folder)."""
    approach_dir = Path(approach_dir)
    base_dir = Path(base_dir) if base_dir is not None else approach_dir
    python = python or sys.executable
    try:
        problems = verify(approach_dir / "tools") if verify is not None else []
    except Exception as exc:  # any failure here means the test did not start
        return _could_not_start(exc)
    if problems:
        return TestOutcome(passed=False, case="A ruler was changed: " + "; ".join(str(p) for p in problems))

    metrics: dict = {}
    details: list[dict] = []
    case: str | None = None
    ran = 0
    all_passed = True

    for part_name, files in parts:
        names = sorted(n for n in files if _is_test_name(n))
        if not names:
            continue
        hidden = part_name == HIDDEN_PART
        try:
            results = _run_names(part_name, files, names, approach_dir / "outputs", base_dir, answer, timeout_s,
                                 python, hidden_root, sealed, jail)
        except Exception as exc:
            return _could_not_start(exc)
        for name in names:
            ran += 1
            res = results[name]
            if not hidden:  # hidden metrics never reach the outcome
                metrics.update(res["metrics"])
            if not res["passed"]:
                all_passed = False
                if case is None:
                    case = _case_text(name, res, hidden)
            details.append({
                "name": name, "part": part_name, "passed": res["passed"], "exit": res["exit"],
                "tail": "(hidden)" if hidden else res["tail"],
            })

    if ran == 0:
        return TestOutcome(passed=False, metrics=metrics, case="No tests ran: no test_*.py files were given.",
                           details=details)
    passed = all_passed
    return TestOutcome(passed=passed, metrics=metrics, case=None if passed else case, details=details)


def _imported_modules(text: str) -> set[str]:
    """Top-level module names a Python file imports (relative imports excluded)."""
    names: set[str] = set()
    for node in ast.walk(ast.parse(text)):
        if isinstance(node, ast.Import):
            names.update(alias.name.split(".")[0] for alias in node.names)
        elif isinstance(node, ast.ImportFrom) and node.level == 0 and node.module:
            names.add(node.module.split(".")[0])
    return names


def _imports_from_the_work(text: str) -> bool:
    """True when a test changes its import path, so a missing module may be one the maker has yet to write."""
    return "sys.path" in text


def check_tests(parts: list[tuple[str, dict[str, str]]], base_dir: Path, *, timeout_s: float = 60,
                python: str | None = None, hidden_root: Path | None = None,
                sealed: dict[str, str] | None = None, jail: Jail | None = None) -> list[str]:
    """Run every test on an empty result and list what is wrong with it (DESIGN.md §5.5 I). base_dir holds inputs/
    and tools/. Returns plain sentences, each with the file name; an empty list means the tests are fit to store."""
    python = python or sys.executable
    base_dir = Path(base_dir)
    problems: list[str] = []
    jobs: list[tuple[str, str, dict[str, str]]] = []
    for part_name, files in parts:
        for name in sorted(n for n in files if _is_test_name(n)):
            try:
                compile(files[name], name, "exec")
            except SyntaxError as exc:
                problems.append(f"{name} has a syntax error on line {exc.lineno or '?'}: {exc.msg}.")
                continue
            jobs.append((part_name, name, files))
    if not jobs and not problems:
        return ["No test_*.py file was written, so nothing is tested."]

    def run_job(job: tuple[str, str, dict[str, str]]) -> tuple[str, str, dict, dict]:
        part_name, name, files = job
        try:
            out = _run_names(part_name, files, [name], None, base_dir, EMPTY_ANSWER, timeout_s, python,
                             hidden_root, sealed, jail)
            return part_name, name, files, out[name]
        except Exception as exc:
            return part_name, name, files, {"passed": False, "exit": None, "timed_out": False, "tail": "",
                                            "metrics": {}, "json_case": None, "stderr": "",
                                            "error": " ".join(str(exc).split())[:200]}

    results: list[tuple[str, str, dict, dict]] = []
    if jobs:
        with ThreadPoolExecutor(max_workers=min(CHECK_JOBS, len(jobs))) as pool:
            results = list(pool.map(run_job, jobs))

    all_passed = not problems
    for _, name, files, res in results:
        if res.get("error"):
            all_passed = False
            problems.append(f"{name} could not start: {res['error']}.")
            continue
        if res["timed_out"]:
            all_passed = False
            problems.append(f"{name} did not finish in {timeout_s:g} s with nothing made.")
            continue
        if res["passed"]:
            continue
        all_passed = False
        text = files[name]
        for module in _MISSING_MODULE.findall(res["stderr"]):
            top = module.split(".")[0]
            if top in _imported_modules(text) and not _imports_from_the_work(text):
                problems.append(f"{name} needs {top}, which is not installed for this Python.")
                break
    if all_passed and results:
        problems.append(NOTHING_PASSES)
    return problems


def selftest_ruler(path: Path, *, python: str | None = None, timeout_s: float = 120,
                   jail: Jail | None = None) -> str | None:
    """Run a ruler's --help and --selftest (DESIGN.md §5.5 A). None when both exit 0, else one plain sentence."""
    python = python or sys.executable
    path = Path(path).absolute()
    with _folder("ruler", None) as tmp:
        shutil.copyfile(path, tmp / path.name)      # the jail hides the folder the checker wrote it in
        prefix = jail(tmp, {}) if jail else []
        for flag in ("--help", "--selftest"):
            code, stdout, stderr, timed_out = _capture([*prefix, python, path.name, flag], tmp, machine.test_env(),
                                                       timeout_s)
            if timed_out:
                return f"{path.name} {flag} did not finish in {timeout_s:g} s."
            if code != 0:
                lines = [line for line in (stdout + "\n" + stderr).splitlines() if line.strip()]
                last = lines[-1].strip() if lines else "no output"
                return f"{path.name} {flag} failed with exit code {code}: {last}"
    return None
