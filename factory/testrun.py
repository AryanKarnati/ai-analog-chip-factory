"""Run a task's tests against one maker approach (DESIGN.md §5.2).

A test part is a list of ``(part_name, {filename: text})``. Each part runs in its own fresh temporary folder that
holds a copy of the approach's outputs/, inputs/ and tools/, the answer as result.json, and the part's files.
The hidden part's folder is deleted afterwards, and its output never reaches a maker: its details show "(hidden)"
and its case text is prefixed "Hidden test: ".
"""
from __future__ import annotations

import json
import os
import shutil
import signal
import subprocess
import sys
import tempfile
from pathlib import Path
from typing import Callable

from factory.contracts import TestOutcome

TAIL_LINES = 20
HIDDEN_CASE_MAX = 300
HIDDEN_PART = "hidden"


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


def _prepare(root: Path, approach_dir: Path, answer: dict, files: dict[str, str]) -> None:
    for sub in ("outputs", "inputs", "tools"):
        src = approach_dir / sub
        if src.is_dir():
            shutil.copytree(src, root / sub, symlinks=True, ignore_dangling_symlinks=True)
        else:
            (root / sub).mkdir()
    (root / "result.json").write_text(json.dumps(answer, indent=1), encoding="utf-8")
    _write_part(root, files)


def _could_not_start(exc: BaseException) -> TestOutcome:
    reason = " ".join(str(exc).split()) or exc.__class__.__name__
    return TestOutcome(passed=False, case=f"The test could not start: {reason[:200]}")


def _kill_group(proc: subprocess.Popen) -> None:
    """Kill the test's whole process group, so grandchildren (sleep, ngspice, ...) die with it."""
    try:
        os.killpg(proc.pid, signal.SIGKILL)
    except (ProcessLookupError, PermissionError):
        pass


def _env(root: Path) -> dict[str, str]:
    env = dict(os.environ)
    env.update({
        "FACTORY_OUTPUTS": str(root / "outputs"),
        "FACTORY_INPUTS": str(root / "inputs"),
        "FACTORY_TOOLS": str(root / "tools"),
        "FACTORY_RESULT": str(root / "result.json"),
        "PYTHONDONTWRITEBYTECODE": "1",
    })
    return env


def _run_one(name: str, root: Path, env: dict[str, str], timeout_s: float) -> dict:
    """Run one test file. Returns {"passed", "exit", "tail", "case", "metrics"} (case only when it failed)."""
    proc = subprocess.Popen(
        [sys.executable, name], cwd=str(root), env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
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
        output = _text(stdout) + _text(stderr)
        return {"passed": False, "exit": None, "tail": _tail(output), "metrics": {},
                "json_case": None, "timed_out": True}
    _kill_group(proc)  # leftovers from the test's own children, if any

    stdout = _text(stdout)
    stderr = _text(stderr)
    obj = _last_json_object(stdout)
    metrics = obj.get("metrics") if obj and isinstance(obj.get("metrics"), dict) else {}
    passed = proc.returncode == 0 and (obj is None or "pass" not in obj or obj["pass"] is True)
    tail = _tail(stdout + ("\n" + stderr if stderr else ""))
    json_case = obj.get("case") if obj else None
    if not (isinstance(json_case, str) and json_case.strip()):
        json_case = None
    return {"passed": passed, "exit": proc.returncode, "tail": tail, "metrics": metrics,
            "json_case": json_case.strip() if json_case else None, "timed_out": False}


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


def run_tests(parts: list[tuple[str, dict[str, str]]], approach_dir: Path, answer: dict,
              timeout_s: float = 900, verify: Callable[[Path], list[str]] | None = None) -> TestOutcome:
    """Run every test file of every part against one approach. See DESIGN.md §5.2."""
    approach_dir = Path(approach_dir)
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
        test_names = sorted(n for n in files if _is_test_name(n))
        if not test_names:
            continue
        hidden = part_name == HIDDEN_PART
        with tempfile.TemporaryDirectory(prefix=f"factory-{part_name}-") as tmp:
            root = Path(tmp).absolute()
            try:
                _prepare(root, approach_dir, answer, files)
            except Exception as exc:
                return _could_not_start(exc)
            env = _env(root)
            for name in test_names:
                ran += 1
                res = _run_one(name, root, env, timeout_s)
                res["timeout_s"] = timeout_s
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
