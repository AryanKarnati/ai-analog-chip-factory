"""Run a task's tests against one maker approach (DESIGN.md §5.2), check that a test can fail (§5.5 I) and self-test
a ruler (§5.5 A).

A test part is a list of ``(part_name, {filename: text})``. Each part runs in its own fresh temporary folder that
holds the approach's outputs/, the answer as result.json, and the part's files. inputs/ and tools/ are the factory's
own (``base_dir``), never the maker's copies. In the sandbox all three are shown read-only. Without it outputs/ is a
copy and the others are links. ``jail`` gives the sandbox prefix for a folder (machine.jail, §5.5 R).

Tests start through made.py, which lies beside them: it keeps what agents made out of the test's own process (§5.5 Y).

Every folder is made inside ``hidden_root`` when given (mode 0700, a place makers are denied) and deleted afterwards.
The hidden part's output never reaches a maker: its details show "(hidden)" and its case text is prefixed
"Hidden test: ". The sealed items are written to its sealed/ folder, named by FACTORY_SEALED. The open part never
sees them.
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

from factory import machine, made
from factory.contracts import CANARY, TestOutcome

# (a folder, {folder in it: folder it shows read-only}) -> the command prefix that runs a program with only it writable
Jail = Callable[[Path, dict], list[str]]
MADE = "made.py"

TAIL_LINES = 20
HIDDEN_CASE_MAX = 300
HIDDEN_LINE_MIN = 12                    # a line of a hidden file this long tells it apart from ordinary words
HIDDEN_PART = "hidden"
CHECK_JOBS = 4
NOTHING_PASSES = "The test passes with nothing made, so it tests nothing."
LAST_LINE = '{"pass": true or false, "metrics": {...}, "case": "what broke"}'
_MISSING_MODULE = re.compile(r"ModuleNotFoundError: No module named '([^']+)'")

# What a test may not use: each is a way to run code or a program without made.py (§5.5 Y)
NOT_IMPORTED = {"subprocess", "multiprocessing", "importlib", "imp", "runpy", "ctypes", "cffi", "pickle", "_pickle",
                "cPickle", "dill", "cloudpickle", "joblib", "shelve", "marshal", "pty", "code"}
NOT_CALLED = {"exec", "eval", "__import__"}
NOT_REACHED = {"os": re.compile(r"system$|popen|exec|spawn|posix_spawn|fork|_exit$"), "sys": re.compile(r"path$"),
               "importlib": re.compile(r"(?!metadata$)"), "yaml": re.compile(r"(full_|unsafe_)?load(_all)?$"),
               "": re.compile(r"ProcessPoolExecutor$|read_pickle$")}
NOT_GIVEN = {"allow_pickle": True, "weights_only": False, "trust_remote_code": True}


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


def put_made(folder: Path) -> None:
    """Put made.py beside the tests in this folder. The factory's own always replaces one that is there."""
    (folder / MADE).unlink(missing_ok=True)      # never through a link
    shutil.copyfile(made.__file__, folder / MADE)


def _prepare(root: Path, work: dict[str, Path], answer: dict, files: dict[str, str], *, hidden: bool = False,
             sealed: dict[str, str] | None = None, jailed: bool = False) -> None:
    """Fill a test's folder. work: the folders outputs, inputs and tools that exist. jailed: the sandbox shows them."""
    _write_part(root, files)
    for sub in made.WORK:
        if jailed or sub not in work:
            (root / sub).mkdir(exist_ok=True)
        elif sub == "outputs":
            copy_folder(work[sub], root / sub)
        else:
            (root / sub).symlink_to(work[sub].resolve(), target_is_directory=True)
    (root / made.RESULT).write_text(json.dumps(answer, indent=1), encoding="utf-8")
    put_made(root)
    if hidden:
        (root / "sealed").mkdir(exist_ok=True)
        _write_part(root / "sealed", dict(sealed or {}))


def _link_out(outputs: Path) -> str | None:
    """The first link in outputs/ that leads out of it: it could show a sealed file, and nothing is posted by it."""
    base = outputs.resolve()
    for folder, dirs, files in os.walk(base):
        for name in (*dirs, *files):
            path = Path(folder) / name
            if path.is_symlink() and not path.resolve().is_relative_to(base):
                return f"outputs/{path.relative_to(base)}"
    return None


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


def _env(root: Path, hidden: bool, jailed: bool) -> dict[str, str]:
    env = machine.test_env()
    env.update({f"FACTORY_{sub.upper()}": str(root / sub) for sub in made.WORK})
    env.update({"FACTORY_RESULT": str(root / made.RESULT), "PYTHONDONTWRITEBYTECODE": "1"})
    if hidden:
        env["FACTORY_SEALED"] = str(root / "sealed")
    if jailed:                          # what agents made runs in a second, narrower sandbox
        env["FACTORY_JAIL"] = json.dumps(machine.inner_jail(root, [*made.WORK, made.RESULT, MADE]))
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
    """Run one test file. Returns {"passed", "exit", "tail", "json_case", "metrics", "stderr", "timed_out", "fault"}.
    A pass needs exit code 0 and the test's own last line with "pass": true."""
    code, stdout, stderr, timed_out = _capture([*prefix, python, MADE, name], root, env, timeout_s)
    # Makers read the case. The path of this folder leads to the checker's, which they may not even name (§5.4).
    for folder in {str(root), str(root.resolve())}:
        stdout, stderr = (text.replace(f"{folder}{os.sep}", "") for text in (stdout, stderr))
    if timed_out:
        return {"passed": False, "exit": None, "tail": _tail(stdout + stderr), "metrics": {}, "json_case": None,
                "timed_out": True, "stderr": stderr, "fault": None}
    obj = _last_json_object(stdout) or {}
    metrics = obj.get("metrics") if isinstance(obj.get("metrics"), dict) else {}
    tail = _tail(stdout + ("\n" + stderr if stderr else ""))
    json_case = obj.get("case")
    return {"passed": code == 0 and obj.get("pass") is True, "exit": code, "tail": tail, "metrics": metrics,
            "json_case": json_case.strip() or None if isinstance(json_case, str) else None, "timed_out": False,
            "stderr": stderr, "fault": _fault(code, obj.get("pass"), stderr)}


def _fault(code: int | None, said, stderr: str) -> str | None:
    """What the test itself did wrong, whatever was made: it broke a rule of made.py, or its verdict cannot be read."""
    if code == made.FAULT_EXIT:
        marked = [line for line in stderr.splitlines() if line.startswith(made.FAULT_MARK)]
        return marked[-1][len(made.FAULT_MARK):] if marked else "It broke a rule of made.py."
    if code == 0 and not isinstance(said, bool):
        return f"It ended without its last line {LAST_LINE}."
    if code != 0 and said is True:
        return f'It said "pass": true and then ended with exit code {code}.'
    return None


def _gives_away(text: str, files: dict[str, str]) -> bool:
    """Whether a text holds a line of a hidden file, or the canary. (The task loop looks for sealed items.)"""
    lines = {line.strip() for body in files.values() for line in body.splitlines()}
    return CANARY in text or any(len(line) >= HIDDEN_LINE_MIN and line in text for line in lines)


def _case_text(name: str, res: dict, hidden: bool, files: dict[str, str]) -> str:
    """The case for a failing file. A hidden file never contributes its output: only its JSON case, when that gives
    nothing away, or a fixed sentence."""
    if hidden:
        if res["json_case"] and not _gives_away(res["json_case"], files):
            return f"Hidden test: {res['json_case']}"[:HIDDEN_CASE_MAX]
        if res["timed_out"]:
            return f"Hidden test: {name} timed out after {res['timeout_s']:g} s."
        return f"Hidden test: {name} failed."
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
    work = {"outputs": outputs, "inputs": base_dir / "inputs", "tools": base_dir / "tools"}
    work = {sub: folder for sub, folder in work.items() if folder is not None and folder.is_dir()}
    with _folder(part_name, hidden_root) as root:
        _prepare(root, work, answer, files, hidden=hidden, sealed=sealed, jailed=jail is not None)
        env = _env(root, hidden, jail is not None)
        prefix = jail(root, work) if jail else []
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
    link = _link_out(approach_dir / "outputs")
    if link:
        return TestOutcome(passed=False, case=f"{link} is a link that leads out of outputs/. Put the file itself there.")

    metrics: dict = {}
    details: list[dict] = []
    case: str | None = None
    fault: str | None = None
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
                if fault is None and res["fault"]:
                    fault = f"{name}: {res['fault']}"
                if case is None:
                    case = _case_text(name, res, hidden, files)
            details.append({
                "name": name, "part": part_name, "passed": res["passed"], "exit": res["exit"],
                "tail": "(hidden)" if hidden else res["tail"],
            })

    if ran == 0:
        return TestOutcome(passed=False, metrics=metrics, case="No tests ran: no test_*.py files were given.",
                           details=details)
    return TestOutcome(passed=all_passed, metrics=metrics, case=case, fault=fault, details=details)


def _imported_modules(text: str) -> set[str]:
    """Top-level module names a Python file imports (relative imports excluded)."""
    names: set[str] = set()
    for node in ast.walk(ast.parse(text)):
        if isinstance(node, ast.Import):
            names.update(alias.name.split(".")[0] for alias in node.names)
        elif isinstance(node, ast.ImportFrom) and node.level == 0 and node.module:
            names.add(node.module.split(".")[0])
    return names


def _not_allowed(text: str) -> list[str]:
    """What a test file uses although it may not: ways to run code or a program without made.py (§5.5 Y)."""
    def reached(owner: str, name: str) -> list[str]:
        look = NOT_REACHED.get(owner)
        if look is not None and look.match(name):
            return [f"{owner}.{name}"]
        return [name] if NOT_REACHED[""].match(name) else []

    def refused(module: str) -> bool:       # importlib.metadata only tells which version of a package is here
        return module.split(".")[0] in NOT_IMPORTED and module != "importlib.metadata"

    tree = ast.parse(text)
    own_folder = _own_folder_paths(tree)
    found: list[str] = []
    for node in ast.walk(tree):
        if isinstance(node, ast.Import):
            found += [a.name for a in node.names if refused(a.name)]
        elif isinstance(node, ast.ImportFrom) and node.level == 0 and node.module:
            if node.module != "importlib" and refused(node.module):
                found.append(node.module)
            found += [x for a in node.names for x in reached(node.module, a.name)]
        elif isinstance(node, ast.Attribute) and id(node) not in own_folder:
            found += reached(node.value.id if isinstance(node.value, ast.Name) else "?", node.attr)
        elif isinstance(node, ast.Call):
            if isinstance(node.func, ast.Name) and node.func.id in NOT_CALLED:
                found.append(node.func.id)
            found += [f"{k.arg}={k.value.value}" for k in node.keywords
                      if k.arg in NOT_GIVEN and isinstance(k.value, ast.Constant) and k.value.value is NOT_GIVEN[k.arg]]
    return list(dict.fromkeys(found))


def _own_folder_paths(tree: ast.Module) -> set[int]:
    """The `sys.path` in each sys.path.insert(0, <the test's own folder>). Tests are often written with that line, and
    it changes nothing: helpers beside a test are found without it."""
    own = {"__file__"}

    def names_own(node: ast.AST) -> bool:       # and names no folder below it, such as HERE / "outputs"
        parts = list(ast.walk(node))
        return (any(isinstance(n, ast.Name) and n.id in own for n in parts)
                and not any(isinstance(n, ast.Constant) and isinstance(n.value, str) for n in parts))

    for node in tree.body:                  # HERE = Path(__file__).parent
        if isinstance(node, ast.Assign) and names_own(node.value):
            own |= {t.id for t in node.targets if isinstance(t, ast.Name)}
    return {id(node.func.value) for node in ast.walk(tree)
            if isinstance(node, ast.Call) and isinstance(node.func, ast.Attribute)
            and node.func.attr in ("insert", "append") and any(names_own(a) for a in node.args)}


def _text_problems(name: str, files: dict[str, str]) -> list[str]:
    """What is wrong with one Python file of a test, from reading it. Raises SyntaxError."""
    text = files[name]
    found = _not_allowed(text)
    problems = [f"{name} uses {', '.join(found)}. A test runs programs and the maker's code only with made.run, "
                "made.call or made.calls, and opens no pickles."] if found else []
    helpers = [body for other, body in files.items() if not _is_test_name(other)]
    if _is_test_name(name) and not any(re.search(r"""["']pass["']""", body) for body in (text, *helpers)):
        problems.append(f"{name} never prints its last line {LAST_LINE}.")
    return problems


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
        for name in sorted(n for n in files if n.endswith(".py")):
            try:
                problems += _text_problems(name, files)
            except SyntaxError as exc:
                problems.append(f"{name} has a syntax error on line {exc.lineno or '?'}: {exc.msg}.")
                continue
            if _is_test_name(name):
                jobs.append((part_name, name, files))
    read_wrong = len(problems)
    if not jobs and not problems:
        return ["No test_*.py file was written, so nothing is tested."]

    def run_job(job: tuple[str, str, dict[str, str]]) -> tuple[str, str, dict, dict]:
        part_name, name, files = job
        try:
            out = _run_names(part_name, files, [name], None, base_dir, made.EMPTY_ANSWER, timeout_s, python,
                             hidden_root, sealed, jail)
            return part_name, name, files, out[name]
        except Exception as exc:
            return part_name, name, files, {"passed": False, "timed_out": False, "stderr": "", "fault": None,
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
        if res["fault"]:
            if not any(p.startswith(f"{name} ") for p in problems[:read_wrong]):     # not the same mistake twice
                problems.append(f"{name}: {res['fault']}")
            continue
        for module in _MISSING_MODULE.findall(res["stderr"]):
            top = module.split(".")[0]
            if top in _imported_modules(files[name]):
                problems.append(f"{name} needs {top}, which is not installed for this Python. If it is something the "
                                "maker makes, use made.call.")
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
