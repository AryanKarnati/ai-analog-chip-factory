"""made.py: how a test runs what a maker made (DESIGN.md §5.5 Y). The factory puts this file beside every test.

A test never loads or starts the maker's work by itself: that code could read the hidden test, or print a false pass.
It uses only these, and each of them starts a process of its own:

    import made
    r = made.run(["python", "outputs/plan.py", "--seed", "3"])      r.returncode, r.stdout, r.stderr, r.folder
    y = made.call("outputs/plan.py", "settle", 3.0, corner="ss")    one function of a file; JSON goes in and out
    ys = made.calls("outputs/plan.py", "settle", [[3.0], [4.0]])    many calls in one process

Every run starts in a new folder with a copy of outputs/ as posted, inputs/, tools/ and result.json. In the factory's
sandbox it sees nothing else of the test. made.Failed is raised when the made thing breaks or takes too long. A test
that does not catch it fails with that as its case. A time limit is meant for a quiet computer: while other work keeps
this one busy, a program gets up to twice as long.

`python tests/open/made.py` runs the tests beside this file the way the factory does, on the work in your folder.

This file needs only Python's own library, because it is copied away from the factory.
"""
from __future__ import annotations

import dataclasses
import json
import os
import shlex
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import traceback
import types
from pathlib import Path

TIMEOUT_S = 60
MOST_OUTPUT = 64 * 1024 * 1024          # a program that prints more is stopped
KEEP_BYTES = 2 * 1024 ** 3              # the folders of earlier runs go once they hold more than this together
WORK = ("outputs", "inputs", "tools")   # what agents made: never loaded into the test
RESULT = "result.json"
RUN = "run-"                            # the name of a run's folder starts with this
FAULT_EXIT = 97                         # the exit code for a mistake of the test itself, not of what was made
FAULT_MARK = "made.py: "
EMPTY_ANSWER = {"summary": "", "numbers": [], "artifacts": [], "library": [], "requests": [], "tools": [],
                "journal": [], "seal": [], "decision_needed": None}
# The words a number of an answer may hold, as in crates/core/src/contracts.rs: this file also runs alone, in an agent's folder.
WORDS = {"rung": ("ref", "guess", "model", "spice", "layout"),
         "page": ("orders", "tests", "library", "requests", "journal", "tools")}

ROOT = Path(__file__).resolve().parent
_inner: list[str] = []                  # the prefix of the second sandbox, when the factory gave one
_places: tuple[str, ...] = ()           # where the files that agents made lie, for the guard
_faults: list[str] = []
_mine = threading.local()               # .on while this file itself starts a process
_lock = threading.Lock()
_folders: list[tuple[Path, int]] = []   # finished runs and their size, oldest first


class Failed(Exception):
    """What was made broke, or took too long. `what` says it in the factory's words, `why` in those of the program."""

    def __init__(self, what: str, why: str = ""):
        super().__init__(f"{what}: {why}" if why else f"{what}.")
        self.what = what


class Fault(Exception):
    """The test itself did something it may not do. Its checker has to repair it."""


@dataclasses.dataclass
class Ran:
    """A finished program. folder is what it left behind: r.folder / "outputs" / "x.json" is a file it wrote."""
    returncode: int
    stdout: str
    stderr: str
    folder: Path


# ───────────────────────── what a test calls ─────────────────────────

def run(argv, timeout: float = TIMEOUT_S, files: dict | None = None, input: str | None = None,
        check: bool = False) -> Ran:
    """Run a program on what was made: a script under outputs/, a tool under tools/, ngspice, klayout ...

    files: {name: text, bytes or a Path} to put in its folder first, such as a bench of your own. check: raise Failed
    when it ends with another exit code than 0. Paths are relative to its folder: "outputs/plan.py"."""
    argv = shlex.split(argv) if isinstance(argv, str) else [str(a) for a in argv]
    paths = [a for a in argv if os.sep in a]             # a word like "sealed" is no path, even if a folder has that name
    argv = [a.replace(f"{ROOT}{os.sep}", "") for a in argv]
    paths = [a.replace(f"{ROOT}{os.sep}", "") for a in paths]
    if argv and argv[0].endswith(".py"):
        argv.insert(0, "python")
    if not argv or argv == ["python"]:
        _fault("made.run needs a program, such as ['python', 'outputs/plan.py'].")
    python = argv[0] in ("python", "python3")
    name = argv[1] if python else argv[0]
    if not python and os.sep not in name and shutil.which(name) is None:
        _fault(f"{name} is not installed here.")
    folder = _new_folder(files or {})
    if name.startswith(tuple(f"{sub}/" for sub in WORK)) and not _there(folder, name):
        raise Failed(f"{name} is not there")
    for a in argv[1:]:
        if not _there(folder, a) and _exists(ROOT / a) and (a in paths or (ROOT / a).is_file()):
            _fault(f"{a} is not in the folder the program runs in. Hand it over with files={{...}}.")
    code, out, err = _process([sys.executable, *argv[1:]] if python else argv, folder, input, timeout, name)
    if check and code != 0:
        raise Failed(f"{name} ended with exit code {code}",
                     _with_stopped(f"{_last_lines(err or out)} (started as: {' '.join(argv)[:300]})", code))
    return Ran(code, out, err, folder)


def call(path, function: str, /, *args, timeout: float = TIMEOUT_S, **kwargs):
    """The answer of one function of a file, called in a process of its own. Tuples come back as lists."""
    return _calls(str(path), function, [[list(args), kwargs]], timeout)[0]


def calls(path, function: str, many, timeout: float = TIMEOUT_S) -> list:
    """The answers of many calls in one process. Each item of many: a list of arguments, or a dict of named ones."""
    rows = [[[], one] if isinstance(one, dict) else [list(one) if isinstance(one, (list, tuple)) else [one], {}]
            for one in many]
    return _calls(str(path), function, rows, timeout)


# ───────────────────────── a process of its own ─────────────────────────

def _calls(path: str, function: str, rows: list, timeout: float) -> list:
    path = path.replace(f"{ROOT}{os.sep}", "")
    folder = _new_folder({})
    if not _there(folder, path):
        raise Failed(f"{path} is not there")
    name = f"{function} in {path}"
    argv = [sys.executable, str(ROOT / Path(__file__).name), "--call", path, function]
    code, out, err = _process(argv, folder, json.dumps(rows, default=_plain), timeout, name)
    try:
        answer = json.loads(out)
        if "values" in answer:
            return answer["values"]
        what, why = str(answer["what"]), str(answer["why"])
    except (ValueError, TypeError, KeyError):
        what, why = f"ended with exit code {code} and no answer", _with_stopped(_last_lines(err), code)
    raise Failed(f"{name} {what}", why)


def _new_folder(files: dict) -> Path:
    """A new folder for one run: a copy of outputs/, the files the test hands over, and the rest to read."""
    folder = Path(tempfile.mkdtemp(prefix=RUN, dir=ROOT))
    shutil.copytree(ROOT / "outputs", folder / "outputs", symlinks=True)
    for sub in ("inputs", "tools"):
        if _inner:                      # the sandbox shows them there, read-only, at every start
            (folder / sub).mkdir()
        else:
            (folder / sub).symlink_to(os.path.realpath(ROOT / sub), target_is_directory=True)
    shutil.copyfile(ROOT / RESULT, folder / RESULT)
    for name, body in files.items():
        target = Path(os.path.normpath(folder / str(name)))
        first = target.relative_to(folder).parts[:1] if target.is_relative_to(folder) else ()
        if not first or first[0] in ("inputs", "tools", RESULT):
            _fault(f"files may not name {name}: only its own files, and files under outputs/.")
        target.parent.mkdir(parents=True, exist_ok=True)
        if isinstance(body, Path):
            shutil.copyfile(body, target)
        else:
            target.write_bytes(body if isinstance(body, bytes) else str(body).encode())
    return folder


def _there(folder: Path, name: str) -> bool:
    """Whether a program that runs in folder finds this file."""
    first = name.split(os.sep, 1)[0]
    return _exists((ROOT if first in ("inputs", "tools", RESULT) else folder) / name)


def _exists(path: Path) -> bool:
    try:
        return path.exists()
    except (OSError, ValueError):       # an argument that is no path: too long, or with a zero byte
        return False


def _process(argv: list[str], folder: Path, data: str | None, timeout: float, name: str) -> tuple[int, str, str]:
    """Start argv in folder, in the second sandbox when there is one. Raises Failed when it does not end well in time."""
    env = {k: v for k, v in os.environ.items() if k != "FACTORY_SEALED"}
    env.update({f"FACTORY_{sub.upper()}": str(folder / sub) for sub in WORK}, FACTORY_RESULT=str(folder / RESULT))
    if _inner:
        shown = [x for sub in ("inputs", "tools", RESULT) for x in ("--ro-bind", str(ROOT / sub), str(folder / sub))]
        argv = [*_inner, "--bind", str(folder), str(folder), *shown, "--chdir", str(folder), *argv]
    _mine.on = True
    try:
        proc = subprocess.Popen(argv, cwd=folder, env=env, stdin=subprocess.PIPE if data is not None else subprocess.DEVNULL,
                                stdout=subprocess.PIPE, stderr=subprocess.PIPE, start_new_session=True)
    except OSError as exc:
        raise Failed(f"{name} could not start", str(exc)) from None
    finally:
        _mine.on = False
    texts, too_much, given = _listen(proc, data, timeout)
    link = _finished(folder)
    if link:
        raise Failed(f"{name} left a link that leads out of its folder", link)
    if too_much:
        raise Failed(f"{name} printed more than {MOST_OUTPUT // 1024 ** 2} MB")
    if texts is None:
        raise Failed(f"{name} did not finish in {timeout:g} s"
                     + (f", nor in {given:.3g} s on a busy computer" if given > timeout else ""))
    return proc.returncode, *texts


def _more_time(limit: float) -> float:
    """Seconds to add to a time limit that has passed: none on a quiet computer, up to as many again on a busy one."""
    try:
        busy = os.getloadavg()[0] / (os.cpu_count() or 1)
    except OSError:
        return 0.0
    return limit * min(1.0, busy) if busy > 0.5 else 0.0


def _listen(proc: subprocess.Popen, data: str | None, timeout: float) -> tuple[tuple[str, str] | None, bool, float]:
    """((stdout, stderr), printed too much, seconds it was given). The texts are None when time ran out. Nothing it
    started stays behind."""
    parts: dict = {proc.stdout: [], proc.stderr: []}
    size = [0]

    def read(pipe) -> None:
        while block := pipe.read1(65536):
            size[0] += len(block)
            if size[0] > MOST_OUTPUT:
                _kill(proc)
                return
            parts[pipe].append(block)

    def write() -> None:
        try:
            proc.stdin.write(data.encode())
            proc.stdin.close()
        except OSError:                 # it ended before it read everything
            pass

    threads = [threading.Thread(target=read, args=(pipe,), daemon=True) for pipe in parts]
    threads += [threading.Thread(target=write, daemon=True)] if data is not None else []
    for t in threads:
        t.start()
    late, given = False, timeout
    try:
        proc.wait(timeout)
    except subprocess.TimeoutExpired:
        given += _more_time(timeout)
        try:
            proc.wait(given - timeout)
        except subprocess.TimeoutExpired:
            late = True
    _kill(proc)                         # also what it left running
    proc.wait()
    for t in threads:
        t.join(5)
    texts = tuple(b"".join(parts[pipe]).decode(errors="replace") for pipe in parts)
    return None if late else texts, size[0] > MOST_OUTPUT, given


def _kill(proc: subprocess.Popen) -> None:
    try:
        os.killpg(proc.pid, signal.SIGKILL)
    except (ProcessLookupError, PermissionError):
        pass


def _finished(folder: Path) -> str | None:
    """Keep a finished run's folder to read, and drop the oldest ones when they are too big together. Returns the
    first link in it that leads where only the test can look, if there is one."""
    size, link = 0, None
    for where, folders, names in os.walk(folder):
        for name in names:
            try:
                size += os.lstat(os.path.join(where, name)).st_size
            except OSError:
                pass
        for path in (os.path.join(where, name) for name in (*folders, *names)):
            if link is None and os.path.islink(path) and _leads_out(path, folder):
                link = os.path.relpath(path, folder)
    with _lock:
        _folders.append((folder, size))
        while len(_folders) > 1 and sum(s for _, s in _folders) > KEEP_BYTES:
            shutil.rmtree(_folders.pop(0)[0], ignore_errors=True)
    return link


def _leads_out(link: str, folder: Path) -> bool:
    """Whether a link that a run left leads where the program could not look but the test can: the test's own folder,
    /tmp, /proc or /dev. The test would follow it to a hidden file and take that for the program's work. A link to a
    process kit or the model is fine: the program can read those itself."""
    to = os.path.realpath(link)
    own = (os.path.realpath(folder), *(os.path.realpath(ROOT / sub) for sub in ("inputs", "tools")))
    if any(_lies_in(to, place) for place in own):
        return False
    return any(_lies_in(to, place) for place in (str(ROOT), "/tmp", "/proc", "/dev"))


def _lies_in(path: str, folder: str) -> bool:
    return f"{path}{os.sep}".startswith(f"{folder}{os.sep}")


def _with_stopped(why: str, code: int) -> str:
    """The why of a failure, with a note when the program was stopped for too much memory (SIGKILL, or exit code 137)."""
    if code not in (-9, 137):
        return why
    note = "It was stopped, most likely because it used too much memory."
    return f"{why} {note}" if why else note


def _last_lines(text: str) -> str:
    return " ".join(" ".join(text.split("\n")[-6:]).split())[-500:]


def _plain(value):
    """What JSON does not know, as plain values: numpy arrays and numbers, sets, paths, data classes."""
    if hasattr(value, "tolist"):
        return value.tolist()
    if isinstance(value, (set, frozenset)):
        return list(value)
    if isinstance(value, Path):
        return str(value)
    if dataclasses.is_dataclass(value) and not isinstance(value, type):
        return dataclasses.asdict(value)
    raise TypeError(f"{type(value).__name__} is not a plain value (numbers, texts, lists, dicts)")


def _serve(path: str, function: str) -> int:
    """The other side of made.call: load the file, call the function, and answer in JSON."""
    rows = json.load(sys.stdin)
    answers = os.fdopen(os.dup(1), "w")
    os.dup2(2, 1)                       # what the made code prints stays out of the answer
    what = "could not be loaded"
    try:
        import importlib.util
        full = os.path.abspath(path)
        sys.argv = [path]               # as if the file was started, not this one
        sys.path.insert(0, os.path.dirname(full))
        spec = importlib.util.spec_from_file_location(Path(path).stem, full)
        module = importlib.util.module_from_spec(spec)
        sys.modules[spec.name] = module
        spec.loader.exec_module(module)
        what = "is not there"
        f = getattr(module, function)
        values = []
        for i, (args, kwargs) in enumerate(rows, 1):
            what = "raised an error" + (f" in call {i}" if len(rows) > 1 else "")
            values.append(f(*args, **kwargs))
        what = "gave back something that is not JSON"
        text = json.dumps({"values": values}, default=_plain)
    except BaseException as exc:        # also sys.exit in the made code
        text = json.dumps({"what": what, "why": f"{type(exc).__name__}: {exc}"[:500]})
    answers.write(text)
    answers.close()
    return 0


# ───────────────────────── the guard ─────────────────────────

def _fault(text: str) -> None:
    """The test did something it may not do. It is remembered, so a test that catches the error still does not pass."""
    _faults.append(text)
    raise Fault(text)


def _made_by_agents(name) -> bool:
    """Whether a path leads to something agents made: the work folders, or what a run left behind."""
    try:
        path = os.path.abspath(os.fsdecode(name))
        return path.startswith(_places) or os.path.realpath(path).startswith(_places)
    except (OSError, ValueError):       # no path at all
        return False


def _loads(args) -> None:
    """exec (a code object), import (name, file) and dlopen (file): code from the work folders stays out."""
    name = getattr(args[0], "co_filename", None) or (args[1] if len(args) > 1 else args[0])
    if isinstance(name, str) and name.startswith("<"):      # <string>: Python's own library builds small classes that way
        return
    if isinstance(name, (str, bytes)) and _made_by_agents(name):
        _fault(f"The test loads {os.path.relpath(os.fsdecode(name), ROOT)} into itself. Use made.call or made.run.")


def _starts(args) -> None:
    """Programs that libraries start for themselves are fine, but not one that is given the work folders."""
    words = []
    for a in args[:3]:
        words += [os.fsdecode(w) for w in (a if isinstance(a, (list, tuple)) else [a])
                  if isinstance(w, (str, bytes, os.PathLike))]
    if any(f"{sub}{os.sep}" in w for w in words for sub in WORK) or any(_made_by_agents(w) for w in words):
        _fault(f"The test starts a program by itself: {' '.join(words)[:200]}. Use made.run.")


def _unpickles(args) -> None:
    _fault(f"The test opens a pickle ({args[0]}.{args[1]}), and a pickle can run code. Read JSON, or numpy and torch "
           "files without pickles, and give a DataLoader no workers.")


_WATCHED = {"exec": _loads, "import": _loads, "ctypes.dlopen": _loads, "pickle.find_class": _unpickles,
            "subprocess.Popen": _starts, "os.system": _starts, "os.exec": _starts, "os.posix_spawn": _starts}


def _guard(event: str, args) -> None:
    look = _WATCHED.get(event)
    if look is not None and not getattr(_mine, "on", False):
        look(args)


# ───────────────────────── starting tests ─────────────────────────

def _start(name: str) -> int:
    """Run one test file in this process, with the guard on. Returns its exit code."""
    global _places
    _inner[:] = json.loads(os.environ.pop("FACTORY_JAIL", "[]"))
    _places = (f"{ROOT}{os.sep}{RUN}", *(f"{p}{os.sep}" for sub in WORK for p in (ROOT / sub, os.path.realpath(ROOT / sub))))
    sys.modules["made"] = sys.modules["__main__"]        # `import made` in the test gives this very module
    path = ROOT / name
    test = types.ModuleType("__main__")
    test.__file__ = str(path)
    sys.modules["__main__"] = test
    sys.argv = [str(path)]
    sys.addaudithook(_guard)
    code: object = 1
    try:
        exec(compile(path.read_text(encoding="utf-8"), str(path), "exec"), test.__dict__)
        code = 0
    except SystemExit as exc:
        code = 0 if exc.code is None else exc.code
    except Failed as exc:
        hidden = "FACTORY_SEALED" in os.environ          # its own words could carry a hidden input to the makers
        print(json.dumps({"pass": False, "case": f"{exc.what} (in a hidden case)." if hidden else str(exc)}))
    except Fault:
        pass
    except BaseException:
        traceback.print_exc()
    if not isinstance(code, int):
        print(code, file=sys.stderr)
        code = 1
    if _faults:
        print(FAULT_MARK + " ".join(_faults[0].split()), file=sys.stderr)
        return FAULT_EXIT
    return code


def _try_here(names: list[str]) -> int:
    """Run the tests beside this file as the factory does, on the work in this folder: outputs/ and result.json."""
    work = ROOT.parent.parent if ROOT.parent.name == "tests" else ROOT
    names = names or sorted(p.name for p in ROOT.glob("test_*.py"))
    if not (work / "outputs").is_dir() or not any((work / "outputs").iterdir()):
        print("Nothing is made yet, so every test should fail.")
    draft, refused = _draft(work / RESULT)
    for line in refused:
        print(line)
    passed = 0
    for name in names:
        with tempfile.TemporaryDirectory(prefix="made-") as tmp:
            root = Path(tmp).resolve() / "test"
            shutil.copytree(ROOT, root)
            if (work / "outputs").is_dir():
                shutil.copytree(work / "outputs", root / "outputs", symlinks=True)
            links = [*WORK, *(["sealed"] if ROOT.name == "hidden" else [])]
            for sub in links:
                if not (root / sub).exists() and (work / sub).is_dir():
                    (root / sub).symlink_to((work / sub).resolve(), target_is_directory=True)
                (root / sub).mkdir(exist_ok=True)
            (root / RESULT).write_text(draft, encoding="utf-8")
            env = {**os.environ, "FACTORY_RESULT": str(root / RESULT), "PYTHONDONTWRITEBYTECODE": "1",
                   **{f"FACTORY_{sub.upper()}": str(root / sub) for sub in links}}
            done = subprocess.run([sys.executable, Path(__file__).name, name], cwd=root, env=env, text=True,
                                  stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        lines = done.stdout.strip().split("\n")
        try:
            said = json.loads(lines[-1])
            said = said if isinstance(said, dict) else {}
        except ValueError:
            said = {}
        ok = done.returncode == 0 and said.get("pass") is True
        passed += ok
        why = said.get("case") or done.stderr.strip()[-1500:] or 'it ended without its last line {"pass": true or false}'
        print(f"{name}: passed" if ok else f"{name}: failed (exit code {done.returncode}): {why}")
    print(f"{passed} of {len(names)} passed.")
    return 0 if names and passed == len(names) and not refused else 1


def _draft(path: Path) -> tuple[str, list[str]]:
    """The draft of an answer as the factory will read it: a part that is left out or null is empty. And one line for
    each word in its numbers that the factory does not take: no answer can hold it, whatever a test asks for."""
    text = path.read_text(encoding="utf-8", errors="replace") if path.is_file() else "{}"
    try:
        # an answer travels as JSON, where 1.0 may arrive as 1, so the draft is read that way too
        draft = json.loads(text, parse_float=lambda s: int(float(s)) if float(s).is_integer() else float(s))
    except ValueError:                  # not JSON yet: the tests say so
        return text, []
    if not isinstance(draft, dict):
        return text, []
    draft = {**EMPTY_ANSWER, **{part: value for part, value in draft.items() if value is not None}}
    refused = []
    if isinstance(draft["numbers"], list):
        draft["numbers"] = [{"unit": "", "note": "", **n} if isinstance(n, dict) else n for n in draft["numbers"]]
        refused = [f"result.json: the {part} of {n.get('name')} is {n[part]!r}. The factory takes only {', '.join(words)}. "
                   "A test that asks for another word is wrong."
                   for n in draft["numbers"] if isinstance(n, dict) for part, words in WORDS.items()
                   if n.get(part) is not None and n[part] not in words]
    return json.dumps(draft), refused


def main(argv: list[str]) -> int:
    if argv[:1] == ["--call"]:
        return _serve(*argv[1:3])
    if "FACTORY_RESULT" in os.environ:
        return _start(argv[0])
    return _try_here(argv)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
