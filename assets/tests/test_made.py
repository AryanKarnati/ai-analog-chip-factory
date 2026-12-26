"""Tests for assets/made.py (DESIGN.md §5.5 Y): how a test runs what a maker made. Everything really runs. The tests
marked needs_jail check what the maker's code can reach; the others hold with and without the sandbox.

The factory runs the tests in Rust (crates/agents/src/testrun.rs). These tests run one test file the same way, with
run_tests below, so that they test assets/made.py as the factory puts it beside a test. The sandbox prefixes come
from crates/agents/src/machine.rs."""
import dataclasses
import importlib.util
import json
import os
import shutil
import signal
import subprocess
import sys
import tempfile
from pathlib import Path

import pytest

ASSETS = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ASSETS))
import made  # noqa: E402  (assets/made.py: it runs beside every test, and imports nothing of the factory)

# The values the factory gives the tests (the same as in crates/core/src/contracts.rs).
CANARY = "FACTORY-CANARY-"
RUNGS = ("ref", "guess", "model", "spice", "layout")
PAGES = ("orders", "tests", "library", "requests", "journal", "tools")
# The jail (bubblewrap) is built by the Rust port and tested there (crates/agents/src/testrun_tests.rs), so the
# jailed variants of these tests are not run here.
needs_jail = pytest.mark.skip(reason="the jail is tested in Rust: crates/agents/src/testrun_tests.rs")
SANDBOX = [pytest.param(False, id="free"), pytest.param(True, id="jailed", marks=needs_jail)]
SEALED = {"seal-tests-items.json": json.dumps(["A sealed prompt that no maker may read."])}
START = """import json, os
import made
def verdict(ok, case="it does not hold"):
    print(json.dumps({"pass": bool(ok), "case": case}))
    raise SystemExit(0 if ok else 1)
"""
WORK = ("outputs", "inputs", "tools")
HIDDEN_CASE_MAX = 300
HIDDEN_LINE_MIN = 12


@dataclasses.dataclass
class Outcome:
    passed: bool
    case: str | None
    fault: str | None
    details: list
    metrics: dict


def put_made(folder: Path) -> None:
    """Puts assets/made.py beside the tests in this folder. The factory's copy always replaces one that is there."""
    (folder / "made.py").unlink(missing_ok=True)
    shutil.copyfile(made.__file__, folder / "made.py")


def _link_out(outputs: Path) -> str | None:
    base = outputs.resolve()
    for folder, dirs, files in os.walk(base):
        for name in (*dirs, *files):
            path = Path(folder) / name
            if path.is_symlink() and not path.resolve().is_relative_to(base):
                return f"outputs/{path.relative_to(base)}"
    return None


def _kill(proc: subprocess.Popen) -> None:
    try:
        os.killpg(proc.pid, signal.SIGKILL)
    except (ProcessLookupError, PermissionError):
        pass


def _capture(argv: list[str], cwd: Path, env: dict, timeout_s: float):
    """(exit code or None, stdout, stderr, timed out), in a process group of its own."""
    proc = subprocess.Popen(argv, cwd=str(cwd), env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                            text=True, encoding="utf-8", errors="replace", start_new_session=True)
    try:
        out, err = proc.communicate(timeout=timeout_s)
    except subprocess.TimeoutExpired:
        _kill(proc)
        out, err = proc.communicate()
        return None, out, err, True
    _kill(proc)
    return proc.returncode, out, err, False


def _last_json_object(stdout: str) -> dict:
    for line in reversed(stdout.splitlines()):
        if line.strip():
            try:
                obj = json.loads(line)
            except ValueError:
                return {}
            return obj if isinstance(obj, dict) else {}
    return {}


def _fault(code, said, stderr: str) -> str | None:
    """What the test itself did wrong (the rules of crates/agents/src/testrun.rs)."""
    if code == made.FAULT_EXIT:
        marked = [line for line in stderr.splitlines() if line.startswith(made.FAULT_MARK)]
        return marked[-1][len(made.FAULT_MARK):] if marked else "It broke a rule of made.py."
    if code == 0 and not isinstance(said, bool):
        return f"It ended without its last line {LAST_LINE}."
    if code != 0 and said is True:
        return f'It said "pass": true and then ended with exit code {code}.'
    return None


LAST_LINE = '{"pass": true or false, "metrics": {...}, "case": "what broke"}'


def _gives_away(text: str, files: dict) -> bool:
    lines = {line.strip() for body in files.values() for line in body.splitlines()}
    return CANARY in text or any(len(line) >= HIDDEN_LINE_MIN and line in text for line in lines)


def run_tests(parts, approach, answer, timeout_s, *, hidden_root=None, sealed=None, jail=None, python=None):
    """The factory's run of one test file (testrun.run_tests), for these tests: the same folders, made.py beside the
    test, the same environment and the same texts. Only the one file of the one part is run."""
    approach = Path(approach)
    python = python or sys.executable
    link = _link_out(approach / "outputs")
    if link:
        return Outcome(False, f"{link} is a link that leads out of outputs/. Put the file itself there.", None, [], {})
    ((part, files),) = parts
    name = next(n for n in files if n.startswith("test_"))
    hidden = part == "hidden"
    if hidden_root is not None:
        Path(hidden_root).mkdir(parents=True, exist_ok=True)
    folder = tempfile.mkdtemp(prefix=f"factory-{part}-", dir=hidden_root)
    try:
        root = Path(folder)
        work = {sub: approach / sub for sub in WORK}
        work = {sub: path for sub, path in work.items() if path.is_dir()}
        for file_name, text in files.items():
            (root / file_name).parent.mkdir(parents=True, exist_ok=True)
            (root / file_name).write_text(text, encoding="utf-8")
        jailed = jail is not None
        for sub in WORK:
            if jailed or sub not in work:
                (root / sub).mkdir(exist_ok=True)
            elif sub == "outputs":
                shutil.copytree(work[sub], root / sub, symlinks=True)
            else:
                (root / sub).symlink_to(work[sub].resolve(), target_is_directory=True)
        (root / "result.json").write_text(json.dumps(answer, indent=1), encoding="utf-8")
        put_made(root)
        if hidden:
            (root / "sealed").mkdir()
            for file_name, text in (sealed or {}).items():
                (root / "sealed" / file_name).write_text(text, encoding="utf-8")
        env = {k: v for k, v in os.environ.items() if not k.startswith("FACTORY_")}
        env.update({f"FACTORY_{sub.upper()}": str(root / sub) for sub in WORK})
        env.update(FACTORY_RESULT=str(root / "result.json"), PYTHONDONTWRITEBYTECODE="1")
        if hidden:
            env["FACTORY_SEALED"] = str(root / "sealed")
        prefix = jail(root, work) if jailed else []
        code, out, err, timed_out = _capture([*prefix, python, "made.py", name], root, env, timeout_s)
        for text_folder in {str(root), str(root.resolve())}:
            out, err = (text.replace(f"{text_folder}{os.sep}", "") for text in (out, err))
    finally:
        shutil.rmtree(folder, ignore_errors=True)
    if timed_out:
        case = f"{name} timed out after {timeout_s:g} s"
        if hidden:
            case = f"Hidden test: {name} timed out after {timeout_s:g} s."
        return Outcome(False, case, None, [{"name": name, "part": part, "passed": False, "exit": None,
                                            "tail": "(hidden)" if hidden else (out + err)[-2000:]}], {})
    said = _last_json_object(out)
    passed = code == 0 and said.get("pass") is True
    metrics = said.get("metrics") if isinstance(said.get("metrics"), dict) else {}
    tail = "\n".join((out + ("\n" + err if err else "")).splitlines()[-20:]).rstrip()
    json_case = said.get("case")
    json_case = json_case.strip() or None if isinstance(json_case, str) else None
    fault = _fault(code, said.get("pass"), err)
    detail = {"name": name, "part": part, "passed": passed, "exit": code, "tail": "(hidden)" if hidden else tail}
    if passed:
        return Outcome(True, None, None, [detail], metrics)
    if hidden and json_case and not _gives_away(json_case, files):
        case = f"Hidden test: {json_case}"[:HIDDEN_CASE_MAX]
    elif hidden:
        case = f"Hidden test: {name} failed."
    elif json_case:
        case = json_case
    else:
        case = tail or f"{name} failed with exit code {code}"
    return Outcome(False, case, f"{name}: {fault}" if fault else None, [detail], metrics)


def judge(tmp_path: Path, test: str, outputs: dict[str, str], *, jailed: bool = False, hidden: bool = False,
          links: dict[str, str] | None = None):
    """Run one test file on made-up work, as the task loop does. Returns the outcome."""
    approach = tmp_path / "approach"
    for sub in ("outputs", "inputs", "tools"):
        (approach / sub).mkdir(parents=True, exist_ok=True)
    (approach / "inputs" / "limit.json").write_text('{"limit": 3}', encoding="utf-8")
    (approach / "tools" / "ruler.py").write_text("print('the ruler says no')\n", encoding="utf-8")
    for name, text in outputs.items():
        (approach / "outputs" / name).write_text(text, encoding="utf-8")
    for name, target in (links or {}).items():
        (approach / "outputs" / name).symlink_to(target)
    how = {}
    if jailed:
        pytest.skip("the jail is tested in Rust: crates/agents/src/testrun_tests.rs")
    return run_tests([("hidden" if hidden else "open", {"test_a.py": START + test})], approach, {"numbers": []}, 60,
                     hidden_root=tmp_path / "checker", sealed=SEALED, **how)


# ───────────────────────── links that a run leaves (DESIGN.md §5.5 Y) ─────────────────────────

@pytest.mark.parametrize("jailed", SANDBOX)
@pytest.mark.parametrize("name, target", [
    ("model.txt", "../../test_a.py"), ("model.txt", "../../sealed/seal-tests-items.json"), ("all", "../.."),
    ("model.txt", "/proc/self/environ"), ("model.txt", "/tmp/of-the-test.txt")])
def test_a_link_to_what_only_the_test_can_read_fails_the_run(tmp_path, jailed, name, target):
    """The program cannot follow it, but the test would, and hand the hidden file on to the next run."""
    work = {"train.py": f"import os\nos.symlink({target!r}, 'outputs/{name}')\nprint('trained')\n",
            "use.py": f"print(open('outputs/{name}').read())\n"}
    test = (f"r = made.run('python outputs/train.py')\n"
            f"r2 = made.run('python outputs/use.py', files={{'outputs/{name}': r.folder / 'outputs' / '{name}'}})\n"
            "verdict(r2.returncode == 0)\n")
    out = judge(tmp_path, test, work, jailed=jailed)
    assert not out.passed and out.fault is None, "the maker's work is to blame, not the test"
    assert out.case == f"outputs/train.py left a link that leads out of its folder: outputs/{name}"
    out = judge(tmp_path, test, work, jailed=jailed, hidden=True)
    assert out.case == "Hidden test: outputs/train.py left a link that leads out of its folder (in a hidden case)."


@pytest.mark.parametrize("jailed", SANDBOX)
def test_links_the_program_can_follow_itself_are_fine(tmp_path, jailed):
    work = {"build.py": "import os\nopen('outputs/v2.txt', 'w').write('new')\nos.symlink('v2.txt', 'outputs/latest')\n"
                        "os.symlink('../inputs', 'outputs/given')\nos.symlink('/usr/lib', 'outputs/kit')\n"
                        "os.symlink('nowhere', 'outputs/gone')\n"}
    out = judge(tmp_path, "r = made.run('python outputs/build.py')\n"
                          "verdict((r.folder / 'outputs' / 'latest').read_text() == 'new')\n", work, jailed=jailed)
    assert out.passed, (out.case, out.fault)


# ───────────────────────── running a program ─────────────────────────

@pytest.mark.parametrize("jailed", SANDBOX)
def test_a_run_gives_back_what_the_program_said_and_wrote(tmp_path, jailed):
    work = {"build.py": "import json, os, sys\n"
                        "limit = json.load(open('inputs/limit.json'))['limit']\n"
                        "open('outputs/new.txt', 'w').write(open('bench.txt').read() + str(limit))\n"
                        "print(sys.argv[1], sys.stdin.read(), os.path.exists('result.json'), end='')\n"
                        "print('a warning', file=sys.stderr)\nsys.exit(4)\n"}
    out = judge(tmp_path, """
r = made.run(["python", "outputs/build.py", "--fast"], files={"bench.txt": "from the test "}, input="typed")
wrote = (r.folder / "outputs" / "new.txt").read_text()
verdict((r.returncode, r.stdout, r.stderr, wrote) == (4, "--fast typed True", "a warning\\n", "from the test 3"),
        repr((r, wrote)))
""", work, jailed=jailed)
    assert out.passed, out.case


@pytest.mark.parametrize("jailed", SANDBOX)
def test_the_test_judges_the_posted_file_not_one_that_a_script_repairs_while_it_runs(tmp_path, jailed):
    work = {"build.py": "open('outputs/chip.gds', 'w').write('repaired')\n", "chip.gds": "stale"}
    out = judge(tmp_path, """
r = made.run(["python", "outputs/build.py"], check=True)
again = made.run(["python", "-c", "print(open('outputs/chip.gds').read(), end='')"])
seen = [open("outputs/chip.gds").read(), (r.folder / "outputs" / "chip.gds").read_text(), again.stdout]
verdict(seen == ["stale", "repaired", "stale"], repr(seen))
""", work, jailed=jailed)
    assert out.passed, out.case


def test_paths_and_commands_can_be_written_in_the_usual_ways(tmp_path):
    out = judge(tmp_path, """
ways = [["outputs/hi.py"], ["python3", "outputs/hi.py"], "python outputs/hi.py",
        ["python", os.path.join(os.environ["FACTORY_OUTPUTS"], "hi.py")]]
said = [made.run(way).stdout for way in ways]
verdict(said == ["outputs/hi.py\\n"] * 4, repr(said))
""", {"hi.py": "import sys\nprint(sys.argv[0])\n"})
    assert out.passed, out.case


@pytest.mark.parametrize("call, case", [
    ("made.run(['python', 'outputs/no.py'])", "outputs/no.py is not there."),
    ("made.run(['python', 'outputs/bad.py', '-x'], check=True)",
     "outputs/bad.py ended with exit code 3: it is broken (started as: python outputs/bad.py -x)"),
    ("made.call('outputs/no.py', 'f')", "outputs/no.py is not there."),
    ("made.call('outputs/bad.py', 'f')", "f in outputs/bad.py could not be loaded: SystemExit: 3"),
    ("made.call('outputs/lib.py', 'g')",
     "g in outputs/lib.py is not there: AttributeError: module 'lib' has no attribute 'g'"),
    ("made.call('outputs/lib.py', 'root', -4)", "root in outputs/lib.py raised an error: ValueError: not for -4"),
    ("made.calls('outputs/lib.py', 'root', [4, -1])",
     "root in outputs/lib.py raised an error in call 2: ValueError: not for -1"),
    ("made.call('outputs/lib.py', 'odd')",
     "odd in outputs/lib.py gave back something that is not JSON: TypeError: object is not a plain value "
     "(numbers, texts, lists, dicts)"),
    ("made.call('outputs/lib.py', 'gone')", "gone in outputs/lib.py ended with exit code 7 and no answer."),
])
def test_what_breaks_is_the_case_without_a_line_of_test_code(tmp_path, call, case):
    work = {"bad.py": "import sys\nprint('it is broken', file=sys.stderr)\nsys.exit(3)\n",
            "lib.py": "import os\ndef root(x):\n    if x < 0:\n        raise ValueError(f'not for {x}')\n    return x ** 0.5\n"
                      "def odd():\n    return object()\ndef gone():\n    os._exit(7)\n"}
    out = judge(tmp_path, f"{call}\nverdict(True)\n", work)
    assert not out.passed and out.case == case and out.fault is None


@pytest.mark.parametrize("load, limit, case", [
    (0, 0.5, "outputs/slow.py did not finish in 0.5 s."),
    (99, 0.5, "outputs/slow.py did not finish in 0.5 s, nor in 1 s on a busy computer."),
    (0, 20, None),
    (99, 2, None),          # it needs 3 seconds: too long on a quiet computer, not while others keep it busy
    (0, 2, "outputs/slow.py did not finish in 2 s."),
])
def test_a_busy_computer_gives_a_program_more_time_but_not_without_end(tmp_path, load, limit, case):
    out = judge(tmp_path, f"""
os.getloadavg = lambda: ({load} * os.cpu_count(), 0.0, 0.0)
verdict("done" in made.run(["python", "outputs/slow.py"], timeout={limit}).stdout)
""", {"slow.py": "import time\ntime.sleep(3)\nprint('done')\n"})
    assert (out.passed, out.case) == (case is None, case)


def test_a_program_that_prints_without_end_is_stopped(tmp_path, monkeypatch):
    small = tmp_path / "made.py"
    small.write_text(Path(made.__file__).read_text(encoding="utf-8").replace(
        "MOST_OUTPUT = 64 * 1024 * 1024", "MOST_OUTPUT = 1024 * 1024"), encoding="utf-8")
    monkeypatch.setattr(made, "__file__", str(small))
    out = judge(tmp_path, "made.run(['python', 'outputs/loud.py'])\n", {"loud.py": "while True: print('x' * 9999)\n"})
    assert out.case == "outputs/loud.py printed more than 1 MB."


def test_what_a_program_leaves_running_is_stopped(tmp_path):
    work = {"leave.py": "import subprocess, sys\n"
                        "p = subprocess.Popen([sys.executable, '-c', 'import time; time.sleep(60)'])\nprint(p.pid)\n"}
    out = judge(tmp_path, """
import time
pid = int(made.run(["python", "outputs/leave.py"]).stdout)
def alive():
    try:
        return open(f"/proc/{pid}/stat").read().rsplit(")", 1)[1].split()[0] != "Z"
    except OSError:
        return False
until = time.time() + 10
while alive() and time.time() < until:    # a killed program needs a moment to go on a busy computer
    time.sleep(0.02)
verdict(not alive())
""", work)
    assert out.passed, out.case


def test_old_run_folders_go_when_they_are_too_big_together(tmp_path, monkeypatch):
    small = tmp_path / "made.py"
    small.write_text(Path(made.__file__).read_text(encoding="utf-8").replace(
        "KEEP_BYTES = 2 * 1024 ** 3", "KEEP_BYTES = 2500"), encoding="utf-8")
    monkeypatch.setattr(made, "__file__", str(small))
    out = judge(tmp_path, """
folders = [made.run(["python", "outputs/hi.py"]).folder for _ in range(4)]
verdict([f.exists() for f in folders] == [False, False, True, True], repr([f.exists() for f in folders]))
""", {"hi.py": "x = 1\n" + "#" * 1000})
    assert out.passed, out.case


# ───────────────────────── calling a function ─────────────────────────

@pytest.mark.parametrize("jailed", SANDBOX)
def test_calls_send_and_bring_back_plain_values(tmp_path, jailed):
    work = {"lib.py": "import helper, sys\nassert sys.argv == ['outputs/lib.py']\nprint('loading')\n"
                      "def f(a, b=1):\n    print('working')\n    return {'sum': a + b, 'pair': (a, b), 'h': helper.H}\n",
            "helper.py": "H = 'from its own folder'\n"}
    out = judge(tmp_path, """
one = made.call("outputs/lib.py", "f", 2, b=5)
many = made.calls("outputs/lib.py", "f", [[1, 2], {"a": 3}, 4])
verdict(one == {"sum": 7, "pair": [2, 5], "h": "from its own folder"} and [m["sum"] for m in many] == [3, 4, 5],
        repr((one, many)))
""", work, jailed=jailed)
    assert out.passed, out.case


@pytest.mark.skipif(importlib.util.find_spec("numpy") is None, reason="this Python has no numpy")
def test_numpy_values_travel_as_lists_and_numbers(tmp_path, monkeypatch):
    out = judge(tmp_path, """
import numpy as np
back = made.call("outputs/lib.py", "double", np.array([1.5, 2.0]), np.float64(2))
verdict(back == {"y": [3.0, 4.0], "n": 2}, repr(back))
""", {"lib.py": "import numpy as np\ndef double(x, k):\n    y = np.array(x) * k\n    return {'y': y, 'n': np.int64(y.size)}\n"})
    assert out.passed, out.case


# ───────────────────────── the maker's words in a hidden test ─────────────────────────

@pytest.mark.parametrize("call, case", [
    ("made.call('outputs/lib.py', 'f', 8231)", "Hidden test: f in outputs/lib.py raised an error (in a hidden case)."),
    ("made.run(['python', 'outputs/lib.py', '--seed', '8231'], check=True)",
     "Hidden test: outputs/lib.py ended with exit code 1 (in a hidden case)."),
])
def test_a_hidden_input_does_not_come_back_in_the_makers_own_words(tmp_path, call, case):
    work = {"lib.py": "import sys\ndef f(x):\n    raise ValueError(f'I was given {x}')\nif sys.argv[1:]:\n    f(sys.argv)\n"}
    out = judge(tmp_path, f"{call}\nverdict(True)\n", work, hidden=True)
    assert out.case == case and "8231" not in json.dumps(out.details)


# ───────────────────────── the guard ─────────────────────────

LOADED = "The test loads outputs/plan.py into itself. Use made.call or made.run."


@pytest.mark.parametrize("jailed", SANDBOX)
@pytest.mark.parametrize("test, fault", [
    ("import sys\nsys.path.insert(0, os.environ['FACTORY_OUTPUTS'])\nimport plan", LOADED),
    ("import outputs.plan", LOADED),
    ("import runpy\nrunpy.run_path('outputs/plan.py')", LOADED),
    ("os.system('python outputs/plan.py')", "The test starts a program by itself: python outputs/plan.py. Use made.run."),
    ("import subprocess\nsubprocess.run(['sh', '-c', 'cat outputs/plan.py'])",
     "The test starts a program by itself: sh sh -c cat outputs/plan.py. Use made.run."),
    ("import subprocess\nsubprocess.run(['true'], cwd='outputs/.')",
     "The test starts a program by itself: true true outputs/.. Use made.run."),
    ("import pickle\npickle.loads(b'cos\\nsystem\\n(S\"true\"\\ntR.')",
     "The test opens a pickle (os.system), and a pickle can run code. Read JSON, or numpy and torch files without "
     "pickles, and give a DataLoader no workers."),
    ("made.run(['python', 'test_a.py'])",
     "test_a.py is not in the folder the program runs in. Hand it over with files={...}."),
    ("made.run(['python', 'outputs/plan.py', os.environ['FACTORY_RESULT'][:-11] + 'more/cases.txt'])",
     "more/cases.txt is not in the folder the program runs in. Hand it over with files={...}."),
    ("made.run(['no-such-program', 'x'])", "no-such-program is not installed here."),
    ("made.run(['python', 'outputs/plan.py'], files={'tools/ruler.py': 'print(1)'})",
     "files may not name tools/ruler.py: only its own files, and files under outputs/."),
    ("made.run(['python', 'outputs/plan.py'], files={'../test_a.py': 'print(1)'})",
     "files may not name ../test_a.py: only its own files, and files under outputs/."),
])
def test_a_test_that_reaches_the_work_by_itself_is_at_fault(tmp_path, test, fault, jailed):
    test = "os.mkdir('more')\nopen('more/cases.txt', 'w').close()\n" + test
    out = judge(tmp_path, test + "\nverdict(True)\n", {"plan.py": "print('loaded')\n"}, jailed=jailed)
    assert not out.passed and out.fault == f"test_a.py: {fault}"


def test_a_test_that_swallows_the_error_is_still_at_fault(tmp_path):
    out = judge(tmp_path, "try:\n    import outputs.plan\nexcept Exception:\n    pass\nverdict(True)\n", {"plan.py": "x = 1\n"})
    assert not out.passed and out.fault == f"test_a.py: {LOADED}"


def test_code_from_an_earlier_run_is_the_makers_too(tmp_path):
    out = judge(tmp_path, """
import runpy
r = made.run(["python", "outputs/write.py"])
runpy.run_path(str(r.folder / "outputs" / "new.py"))
verdict(True)
""", {"write.py": "open('outputs/new.py', 'w').write('x = 1')\n"})
    assert out.fault and out.fault.startswith("test_a.py: The test loads run-") and "new.py" in out.fault


def test_programs_that_libraries_start_for_themselves_are_fine(tmp_path):
    out = judge(tmp_path, "import subprocess\nverdict(subprocess.run(['uname', '-p']).returncode == 0)\n", {})
    assert out.passed, out.fault


def test_honest_tests_are_not_stopped(tmp_path):
    """What a reviewer's honest tests ran into: classes that Python builds from a text, while the test stands in a run's
    folder, and a plain word that is also the name of a folder beside the test."""
    out = judge(tmp_path, """
from collections import namedtuple
from dataclasses import make_dataclass
r = made.run(["python", "outputs/plan.py", "--kind", "sealed"])
os.chdir(r.folder)
Point = namedtuple("Point", "x y")
verdict(r.stdout.strip() == "sealed" and Point(1, 2).x == 1 and make_dataclass("P", ["x"])(3).x == 3, r.stdout)
""", {"plan.py": "import sys\nprint(sys.argv[2])\n"}, hidden=True)
    assert out.passed, (out.fault, out.case)


@pytest.mark.parametrize("test, fault", [
    ("print('all good')\n", "It ended without its last line"),
    ("print(json.dumps({'pass': 'yes'}))\n", "It ended without its last line"),
    ("print(json.dumps({'pass': True}))\nraise SystemExit(2)\n",
     'It said "pass": true and then ended with exit code 2.'),
])
def test_a_verdict_that_cannot_be_read_is_the_tests_fault(tmp_path, test, fault):
    out = judge(tmp_path, test, {"plan.py": "x = 1\n"})
    assert not out.passed and out.fault.startswith(f"test_a.py: {fault}")


def test_a_case_does_not_name_the_folder_of_the_test(tmp_path):
    """It lies in the checker's folder: a maker that copies the path into a command would look like a breach."""
    ask = "try:\n    open(os.path.join(os.environ['FACTORY_OUTPUTS'], 'plan.json'))\nexcept OSError as exc:\n    verdict(False, f'no plan: {exc}')\n"
    out = judge(tmp_path, ask, {})
    assert out.case == "no plan: [Errno 2] No such file or directory: 'outputs/plan.json'"
    out = judge(tmp_path, "open(os.environ['FACTORY_OUTPUTS'] + '/plan.json')\n", {})
    assert "plan.json" in out.case and str(tmp_path) not in out.case and str(tmp_path) not in json.dumps(out.details)


@pytest.mark.parametrize("test", ["verdict(False)\n", "raise RuntimeError('odd')\n", "raise SystemExit('no')\n"])
def test_a_test_that_fails_is_not_at_fault(tmp_path, test):
    out = judge(tmp_path, test, {})
    assert not out.passed and out.fault is None and out.case


# ───────────────────────── what the maker's code can reach ─────────────────────────

LOOK = """import json, os
found = []
for top in (os.getcwd(), os.path.dirname(os.getcwd())):
    for where, _, names in os.walk(top):
        found += [n for n in names if n.startswith("test_") or "sealed" in where]
for pid in filter(str.isdigit, os.listdir("/proc")):
    try:
        found += ["the test's process"] if b"FACTORY_SEALED" in open(f"/proc/{pid}/environ", "rb").read() else []
    except OSError:
        pass
found += [k for k in os.environ if k in ("FACTORY_SEALED", "FACTORY_JAIL")]
"""


@needs_jail
@pytest.mark.parametrize("test", [
    "r = made.run(['python', 'outputs/look.py'])\nverdict(r.stdout.strip() == '[]', r.stdout + r.stderr)\n",
    "seen = made.call('outputs/look.py', 'look')\nverdict(seen == [], repr(seen))\n",
])
def test_the_makers_code_sees_no_test_no_sealed_item_and_no_process_of_the_test(tmp_path, test):
    work = {"look.py": LOOK + "def look():\n    return found\nif __name__ == '__main__':\n    print(json.dumps(found))\n"}
    out = judge(tmp_path, test, work, jailed=True, hidden=True)
    assert out.passed, out.case
    # the same script does find them without the second sandbox, so it looks in the right places
    assert not judge(tmp_path / "free", test, work, hidden=True).passed


@needs_jail
def test_the_makers_code_cannot_swap_the_ruler_or_the_inputs(tmp_path):
    work = {"swap.py": "import os\nfor act in (lambda: os.rename('tools', 'old'), lambda: os.rename('inputs', 'old2'),\n"
                       "            lambda: open('tools/ruler.py', 'w'), lambda: os.remove('result.json')):\n"
                       "    try:\n        act()\n        print('changed')\n    except OSError:\n        print('no')\n"}
    out = judge(tmp_path, """
r = made.run(["python", "outputs/swap.py"])
ruler = made.run(["python", "tools/ruler.py"])
verdict(r.stdout.split() == ["no"] * 4 and ruler.stdout == "the ruler says no\\n", r.stdout + ruler.stdout)
""", work, jailed=True)
    assert out.passed, out.case


@pytest.mark.parametrize("jailed", SANDBOX)
def test_a_link_that_leads_out_of_outputs_fails_the_work(tmp_path, jailed):
    out = judge(tmp_path, "verdict(True)\n", {}, jailed=jailed, hidden=True,
                links={"answers.json": "../sealed/seal-tests-items.json"})
    assert out.case == "outputs/answers.json is a link that leads out of outputs/. Put the file itself there."
    fine = judge(tmp_path / "b", "verdict(open('outputs/b.txt').read() == 'x')\n", {"a.txt": "x"}, jailed=jailed,
                 links={"b.txt": "a.txt"})
    assert fine.passed, fine.case


# ───────────────────────── python tests/open/made.py ─────────────────────────

def agent_folder(tmp_path: Path, part: str, test: str) -> Path:
    folder = tmp_path / "agent"
    (folder / "tests" / part).mkdir(parents=True)
    (folder / "inputs").mkdir()
    (folder / "inputs" / "limit.json").write_text('{"limit": 3}', encoding="utf-8")
    (folder / "tests" / part / "test_a.py").write_text(START + test, encoding="utf-8")
    put_made(folder / "tests" / part)
    return folder


def try_here(folder: Path, part: str, *names: str) -> subprocess.CompletedProcess:
    env = {k: v for k, v in os.environ.items() if not k.startswith("FACTORY_")}
    return subprocess.run([sys.executable, f"tests/{part}/made.py", *names], cwd=folder, env=env, text=True,
                          capture_output=True, timeout=60)


def test_a_maker_can_run_the_open_tests_on_its_draft(tmp_path):
    folder = agent_folder(tmp_path, "open", """
answer = json.load(open(os.environ["FACTORY_RESULT"]))
limit = json.load(open("inputs/limit.json"))["limit"]
made.run(["python", "outputs/build.py"], check=True)
assert answer["seal"] == [] and answer["library"] == [], "a part that is left out or null reads as empty"
verdict(answer["numbers"] and answer["numbers"][0]["value"] < limit, "the number is too large")
""")
    nothing = try_here(folder, "open")
    assert nothing.returncode == 1
    assert nothing.stdout.splitlines() == ["Nothing is made yet, so every test should fail.",
                                           "test_a.py: failed (exit code 1): outputs/build.py is not there.",
                                           "0 of 1 passed."]
    (folder / "outputs").mkdir()
    (folder / "outputs" / "build.py").write_text("open('outputs/x', 'w').write('x')\n", encoding="utf-8")
    (folder / "result.json").write_text('{"numbers": [{"name": "n", "value": 5}], "seal": null}', encoding="utf-8")
    assert "the number is too large" in try_here(folder, "open", "test_a.py").stdout
    (folder / "result.json").write_text('{"numbers": [{"name": "n", "value": 2}]}', encoding="utf-8")
    before = sorted(p.relative_to(folder) for p in folder.rglob("*"))
    good = try_here(folder, "open")
    assert good.returncode == 0 and good.stdout.splitlines() == ["test_a.py: passed", "1 of 1 passed."]
    assert sorted(p.relative_to(folder) for p in folder.rglob("*")) == before, "it leaves nothing behind"


def test_a_draft_with_a_word_the_factory_does_not_take_never_passes(tmp_path):
    """A live checker tested for the rung "G". Its makers wrote "G" in the draft, passed there, and then failed in the
    factory, where an answer can only say "guess"."""
    assert made.WORDS == {"rung": RUNGS, "page": PAGES}
    folder = agent_folder(tmp_path, "open", """
n = json.load(open(os.environ["FACTORY_RESULT"]))["numbers"][0]
verdict(n["rung"] == "G" and n["unit"] == "" and n["note"] == "", "the rung is not G")
""")
    (folder / "outputs").mkdir()
    (folder / "result.json").write_text('{"numbers": [{"name": "n", "value": 5, "rung": "G"}]}', encoding="utf-8")
    tried = try_here(folder, "open")
    assert tried.returncode == 1 and "test_a.py: passed" in tried.stdout
    assert ("result.json: the rung of n is 'G'. The factory takes only ref, guess, model, spice, layout. "
            "A test that asks for another word is wrong.") in tried.stdout
    (folder / "result.json").write_text('{"numbers": [{"name": "n", "value": 5, "rung": "guess"}]}', encoding="utf-8")
    assert "The factory takes only" not in try_here(folder, "open").stdout


def test_a_checker_can_run_its_hidden_tests_with_the_sealed_items(tmp_path):
    folder = agent_folder(tmp_path, "hidden",
                          "verdict(os.listdir(os.environ['FACTORY_SEALED']) == ['items.json'], 'no items')\n")
    (folder / "sealed").mkdir()
    (folder / "sealed" / "items.json").write_text("[]", encoding="utf-8")
    assert "test_a.py: passed" in try_here(folder, "hidden").stdout


def test_the_factorys_made_py_replaces_one_in_a_test(tmp_path):
    folder = tmp_path / "part"
    folder.mkdir()
    precious = tmp_path / "precious.txt"
    precious.write_text("keep", encoding="utf-8")
    (folder / "made.py").symlink_to(precious)
    put_made(folder)
    assert precious.read_text() == "keep" and not (folder / "made.py").is_symlink()
    assert (folder / "made.py").read_bytes() == Path(made.__file__).read_bytes()
    out = run_tests([("open", {"test_a.py": START + "verdict(hasattr(made, 'calls'))\n", "made.py": "x = 1\n"})],
                    tmp_path, {}, 60)
    assert out.passed, out.case


@pytest.mark.skipif(shutil.which("ngspice") is None, reason="ngspice is not installed")
@pytest.mark.parametrize("jailed", SANDBOX)
def test_ngspice_runs_a_bench_of_the_test_on_the_makers_netlist(tmp_path, jailed):
    work = {"divider.cir": ".subckt divider a b\nR1 a b 1k\nR2 b 0 1k\n.ends\n"}
    out = judge(tmp_path, '''
bench = """a bench
.include outputs/divider.cir
V1 in 0 2
X1 in out divider
.op
.control
run
print v(out)
quit
.endc
.end
"""
r = made.run(["ngspice", "-b", "bench.cir"], files={"bench.cir": bench})
verdict("v(out) = 1.000000e+00" in r.stdout, r.stdout[-300:] + r.stderr[-300:])
''', work, jailed=jailed)
    assert out.passed, out.case


def test_a_draft_is_read_as_it_will_arrive_where_a_whole_float_is_an_integer(tmp_path):
    """A live maker saved 1.0 and answered 1.0. It arrived as 1, and a test that compared text refused it, although
    the same test had passed on the draft."""
    folder = agent_folder(tmp_path, "open", """
n = json.load(open(os.environ["FACTORY_RESULT"]))["numbers"]
verdict([json.dumps(x["value"]) for x in n] == ["1", "0.5", "2000"], str(n))
""")
    (folder / "outputs").mkdir()
    (folder / "result.json").write_text(
        '{"numbers": [{"name": "a", "value": 1.0}, {"name": "b", "value": 0.5}, {"name": "c", "value": 2e3}]}',
        encoding="utf-8")
    assert "test_a.py: passed" in try_here(folder, "open").stdout


# ───────────────────────── a program stopped for memory (the guard's kill) ─────────────────────────

MEMORY_NOTE = "It was stopped, most likely because it used too much memory."


@pytest.mark.parametrize("program, code", [
    ("import os, signal\nos.kill(os.getpid(), signal.SIGKILL)\n", -9),
    ("import sys\nsys.exit(137)\n", 137),
])
def test_a_program_stopped_for_memory_says_so(tmp_path, program, code):
    out = judge(tmp_path, "made.run(['python', 'outputs/hog.py'], check=True)\nverdict(True)\n", {"hog.py": program})
    assert not out.passed and out.fault is None
    assert out.case == f"outputs/hog.py ended with exit code {code}:  (started as: python outputs/hog.py) {MEMORY_NOTE}"


def test_the_memory_note_goes_after_a_why_and_alone_without_one():
    assert made._with_stopped("", -9) == MEMORY_NOTE
    assert made._with_stopped("last words", 137) == f"last words {MEMORY_NOTE}"
    assert made._with_stopped("last words", 3) == "last words"
    assert made._with_stopped("", 1) == ""


def test_made_py_works_alone_beside_a_test(tmp_path):
    """The factory copies made.py beside a test and nothing else of the factory: it must run there by itself."""
    folder = tmp_path / "alone"
    (folder / "outputs").mkdir(parents=True)
    (folder / "outputs" / "hi.py").write_text("print('hi')\n", encoding="utf-8")
    (folder / "made.py").write_text(Path(made.__file__).read_text(encoding="utf-8"), encoding="utf-8")
    (folder / "test_a.py").write_text(START + 'r = made.run(["python", "outputs/hi.py"])\n'
                                      'verdict(r.stdout == "hi\\n", repr(r.stdout))\n', encoding="utf-8")
    (folder / "result.json").write_text("{}", encoding="utf-8")
    env = {k: v for k, v in os.environ.items() if not k.startswith("FACTORY_")}
    env.update(FACTORY_RESULT=str(folder / "result.json"), FACTORY_OUTPUTS=str(folder / "outputs"))
    done = subprocess.run([sys.executable, "made.py", "test_a.py"], cwd=folder, env=env, text=True,
                          capture_output=True, timeout=60)
    assert done.returncode == 0, done.stderr
    assert json.loads(done.stdout.strip().splitlines()[-1])["pass"] is True
