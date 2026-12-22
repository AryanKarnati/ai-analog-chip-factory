"""Tests for factory/testrun.py (DESIGN.md §5.2). Test files really run, in a subprocess."""
import json
import sys
from pathlib import Path

import pytest

from factory import machine, testrun
from factory.testrun import NOTHING_PASSES, check_tests, run_tests, selftest_ruler


def _approach(tmp_path: Path, outputs: dict[str, str] | None = None) -> Path:
    root = tmp_path / "approach-0"
    (root / "outputs").mkdir(parents=True)
    (root / "inputs").mkdir()
    (root / "tools").mkdir()
    for name, text in (outputs or {}).items():
        (root / "outputs" / name).write_text(text, encoding="utf-8")
    return root


def _pass_script(metrics: dict | None = None) -> str:
    return "import json\nprint(json.dumps({'pass': True, 'metrics': %r}))\n" % (metrics or {})


def test_passing_test_passes_with_metrics(tmp_path):
    out = run_tests([("open", {"test_a.py": _pass_script({"x": 1})})], _approach(tmp_path), {}, timeout_s=30)
    assert out.passed is True
    assert out.case is None
    assert out.metrics == {"x": 1}
    assert out.details == [{"name": "test_a.py", "part": "open", "passed": True, "exit": 0,
                            "tail": out.details[0]["tail"]}]


def test_failing_json_case_becomes_the_case(tmp_path):
    script = "import json, sys\nprint(json.dumps({'pass': False, 'case': 'the sum is wrong'}))\nsys.exit(1)\n"
    out = run_tests([("open", {"test_a.py": script})], _approach(tmp_path), {}, timeout_s=30)
    assert out.passed is False
    assert out.case == "the sum is wrong"
    assert out.details[0]["passed"] is False
    assert out.details[0]["exit"] == 1


def test_failing_exit_code_without_json_uses_output_tail(tmp_path):
    script = "print('line one')\nprint('the file is missing')\nraise SystemExit(3)\n"
    out = run_tests([("open", {"test_a.py": script})], _approach(tmp_path), {}, timeout_s=30)
    assert out.passed is False
    assert out.details[0]["exit"] == 3
    assert "the file is missing" in out.case


def test_json_pass_false_with_exit_zero_fails(tmp_path):
    script = "import json\nprint(json.dumps({'pass': False, 'case': 'bad'}))\n"
    out = run_tests([("open", {"test_a.py": script})], _approach(tmp_path), {}, timeout_s=30)
    assert out.passed is False
    assert out.case == "bad"
    assert out.details[0]["exit"] == 0


def test_timeout_fails_with_case(tmp_path):
    script = "import time\ntime.sleep(10)\n"
    out = run_tests([("open", {"test_slow.py": script})], _approach(tmp_path), {}, timeout_s=0.5)
    assert out.passed is False
    assert out.case == "timed out after 0.5 s"
    assert out.details[0]["exit"] is None


def test_verify_hook_fails_without_running_tests(tmp_path):
    approach = _approach(tmp_path)
    seen = []

    def verify(tools_dir: Path):
        seen.append(tools_dir)
        return ["tools/check.py differs from its checksum"]

    marker = tmp_path / "ran.txt"
    script = f"import pathlib\npathlib.Path({str(marker)!r}).write_text('ran')\nprint('{{\"pass\": true}}')\n"
    out = run_tests([("open", {"test_a.py": script})], approach, {}, timeout_s=30, verify=verify)
    assert out.passed is False
    assert out.case == "A ruler was changed: tools/check.py differs from its checksum"
    assert out.details == []
    assert not marker.exists()
    assert seen == [approach / "tools"]


def test_verify_hook_returning_nothing_lets_tests_run(tmp_path):
    out = run_tests([("open", {"test_a.py": _pass_script()})], _approach(tmp_path), {}, timeout_s=30,
                    verify=lambda tools_dir: [])
    assert out.passed is True


def test_hidden_output_is_redacted_and_case_prefixed(tmp_path):
    secret = "SECRET-HIDDEN-SEED-4411"
    long_case = "x" * 400
    script = (f"import json, sys\nprint('{secret}')\n"
              f"print(json.dumps({{'pass': False, 'case': {long_case!r}}}))\nsys.exit(1)\n")
    out = run_tests([("open", {"test_open.py": _pass_script()}),
                     ("hidden", {"test_hidden.py": script})], _approach(tmp_path), {}, timeout_s=30)
    assert out.passed is False
    assert out.case.startswith("Hidden test: ")
    assert len(out.case) <= 300
    hidden = [d for d in out.details if d["part"] == "hidden"][0]
    assert hidden["tail"] == "(hidden)"
    assert hidden["passed"] is False
    assert secret not in json.dumps(out.details)
    assert secret not in out.case


def test_no_test_files_is_not_passed(tmp_path):
    out = run_tests([("open", {"helper.py": "x = 1\n"})], _approach(tmp_path), {}, timeout_s=30)
    assert out.passed is False
    assert out.details == []
    assert out.case


def test_empty_parts_list_is_not_passed(tmp_path):
    out = run_tests([], _approach(tmp_path), {}, timeout_s=30)
    assert out.passed is False


def test_environment_points_at_copies_and_result(tmp_path):
    answer = {"n": 7, "numbers": []}
    script = (
        "import json, os\n"
        "r = json.load(open(os.environ['FACTORY_RESULT']))\n"
        "ok = (r['n'] == 7 and os.path.isdir(os.environ['FACTORY_OUTPUTS'])\n"
        "      and os.path.isdir(os.environ['FACTORY_INPUTS']) and os.path.isdir(os.environ['FACTORY_TOOLS'])\n"
        "      and os.environ.get('PYTHONDONTWRITEBYTECODE') == '1')\n"
        "print(json.dumps({'pass': ok, 'metrics': {'n': r['n']}}))\n"
    )
    out = run_tests([("open", {"test_env.py": script})], _approach(tmp_path), answer, timeout_s=30)
    assert out.passed is True
    assert out.metrics == {"n": 7}


def test_outputs_are_copied_into_the_test_folder(tmp_path):
    script = (
        "import os, json\n"
        "text = open(os.path.join(os.environ['FACTORY_OUTPUTS'], 'data.txt')).read()\n"
        "print(json.dumps({'pass': text == 'hello'}))\n"
    )
    out = run_tests([("open", {"test_out.py": script})], _approach(tmp_path, {"data.txt": "hello"}), {},
                    timeout_s=30)
    assert out.passed is True


def test_metrics_from_all_files_are_merged(tmp_path):
    files = {"test_a.py": _pass_script({"a": 1, "shared": "first"}),
             "test_b.py": _pass_script({"b": 2, "shared": "second"})}
    out = run_tests([("open", files)], _approach(tmp_path), {}, timeout_s=30)
    assert out.passed is True
    assert out.metrics == {"a": 1, "b": 2, "shared": "second"}
    assert [d["name"] for d in out.details] == ["test_a.py", "test_b.py"]


def test_one_failing_file_fails_the_part(tmp_path):
    files = {"test_a.py": _pass_script(), "test_b.py": "raise SystemExit(2)\n"}
    out = run_tests([("open", files)], _approach(tmp_path), {}, timeout_s=30)
    assert out.passed is False
    assert [d["passed"] for d in out.details] == [True, False]


def test_hidden_failure_without_json_case_never_leaks_output(tmp_path):
    secret = "SECRET-LINE-9182-DO-NOT-LEAK"
    script = f"print('{secret}')\nraise SystemExit(1)\n"
    out = run_tests([("hidden", {"test_hidden.py": script})], _approach(tmp_path), {}, timeout_s=30)
    assert out.passed is False
    assert out.case == "Hidden test: test_hidden.py failed."
    assert secret not in out.case
    assert secret not in json.dumps(out.details)


def _alive(pid: int) -> bool:
    """True while the process exists and is not a zombie."""
    try:
        with open(f"/proc/{pid}/stat") as f:
            state = f.read().rsplit(")", 1)[1].split()[0]
    except (FileNotFoundError, ProcessLookupError, IndexError):
        return False
    return state != "Z"


def test_dangling_symlink_in_outputs_fails_cleanly(tmp_path):
    approach = _approach(tmp_path)
    (approach / "outputs" / "link.txt").symlink_to("missing-target.txt")
    script = ("import os\n"
              "open(os.path.join(os.environ['FACTORY_OUTPUTS'], 'link.txt')).read()\n")
    out = run_tests([("open", {"test_link.py": script})], approach, {}, timeout_s=30)
    assert out.passed is False
    assert isinstance(out.case, str) and out.case
    assert out.details[0]["exit"] == 1


@pytest.mark.parametrize("case, told", [
    ("the gain is 3 dB too low", "Hidden test: the gain is 3 dB too low"),
    ("SEEDS = [8231, 77, 1904] broke it", "Hidden test: test_hidden.py failed."),
    ("FACTORY-CANARY-1234", "Hidden test: test_hidden.py failed."),
])
def test_a_hidden_case_that_quotes_the_hidden_file_is_withheld(tmp_path, case, told):
    script = ("import json, sys\nSEEDS = [8231, 77, 1904]\n# FACTORY-CANARY-1234\n"
              f"print(json.dumps({{'pass': False,\n    'case': {case!r}}}))\nsys.exit(1)\n")
    out = run_tests([("hidden", {"test_hidden.py": script})], _approach(tmp_path), {}, timeout_s=30)
    assert out.case == told


def test_hidden_metrics_are_not_in_the_outcome(tmp_path):
    open_script = "import json\nprint(json.dumps({'pass': True, 'metrics': {'x': 2}}))\n"
    hidden_script = "import json\nprint(json.dumps({'pass': True, 'metrics': {'secret_score': 99}}))\n"
    out = run_tests([("open", {"test_open.py": open_script}), ("hidden", {"test_hidden.py": hidden_script})],
                    _approach(tmp_path), {}, timeout_s=30)
    assert out.passed is True
    assert out.metrics == {"x": 2}
    assert "secret_score" not in out.metrics


def test_timeout_kills_grandchildren(tmp_path):
    import time
    pidfile = tmp_path / "grandchild.pid"
    script = (
        "import subprocess, time, pathlib\n"
        "p = subprocess.Popen(['sleep', '30'])\n"
        f"pathlib.Path({str(pidfile)!r}).write_text(str(p.pid))\n"
        "time.sleep(30)\n"
    )
    started = time.monotonic()
    out = run_tests([("open", {"test_sleep.py": script})], _approach(tmp_path), {}, timeout_s=2)
    assert time.monotonic() - started < 20
    assert out.passed is False
    assert out.case == "timed out after 2 s"
    assert pidfile.exists()
    pid = int(pidfile.read_text())
    assert not _alive(pid)


def test_ruler_problems_are_prefixed_once(tmp_path):
    out = run_tests([("open", {"test_a.py": _pass_script()})], _approach(tmp_path), {}, timeout_s=30,
                    verify=lambda d: ["check-rules (file changed)", "run-corners (file is missing)"])
    assert out.passed is False
    assert out.case == ("A ruler was changed: check-rules (file changed); run-corners (file is missing)")
    assert out.details == []


def test_verify_exception_returns_could_not_start(tmp_path):
    def boom(tools_dir):
        raise RuntimeError("tools.json is unreadable\n  badly")

    out = run_tests([("open", {"test_a.py": _pass_script()})], _approach(tmp_path), {}, timeout_s=30, verify=boom)
    assert out.passed is False
    assert out.case == "The test could not start: tools.json is unreadable badly"


def test_copy_exception_returns_could_not_start(tmp_path, monkeypatch):
    def fail_copy(*args, **kwargs):
        raise OSError("disk full")

    monkeypatch.setattr(testrun, "copy_folder", fail_copy)
    out = run_tests([("open", {"test_a.py": _pass_script()})], _approach(tmp_path, {"a.txt": "x"}), {},
                    timeout_s=30)
    assert out.passed is False
    assert out.case == "The test could not start: disk full"


def _sealed_check_script(expected_items: str) -> str:
    return ("import json, os\n"
            "p = os.environ.get('FACTORY_SEALED', '')\n"
            "ok = bool(p) and open(os.path.join(p, 'items.json'), encoding='utf-8').read() == %r\n"
            "print(json.dumps({'pass': ok, 'case': 'sealed items are wrong'}))\n" % expected_items)


def test_sealed_items_reach_only_the_hidden_part(tmp_path):
    open_script = ("import json, os\n"
                   "print(json.dumps({'pass': 'FACTORY_SEALED' not in os.environ}))\n")
    parts = [("open", {"test_open.py": open_script}),
             ("hidden", {"test_hidden.py": _sealed_check_script("[1, 2]")})]
    out = run_tests(parts, _approach(tmp_path), {}, timeout_s=30, hidden_root=tmp_path / "hidden",
                    sealed={"items.json": "[1, 2]"})
    assert out.passed is True
    assert out.case is None


def test_hidden_part_sees_an_empty_sealed_folder_when_none_are_given(tmp_path):
    script = "import json, os\nprint(json.dumps({'pass': os.path.isdir(os.environ['FACTORY_SEALED'])}))\n"
    out = run_tests([("hidden", {"test_hidden.py": script})], _approach(tmp_path), {}, timeout_s=30)
    assert out.passed is True


def test_hidden_folder_is_made_in_hidden_root_private_and_deleted(tmp_path):
    seen = tmp_path / "seen.txt"
    script = ("import json, os, stat\n"
              f"open({str(seen)!r}, 'w').write(os.getcwd() + ' ' + oct(stat.S_IMODE(os.stat('.').st_mode)))\n"
              "print(json.dumps({'pass': True}))\n")
    hidden_root = tmp_path / "hidden-root"
    out = run_tests([("hidden", {"test_hidden.py": script})], _approach(tmp_path), {}, timeout_s=30,
                    hidden_root=hidden_root)
    assert out.passed is True
    folder, mode = seen.read_text().rsplit(" ", 1)
    assert Path(folder).parent == hidden_root
    assert mode == "0o700"
    assert list(hidden_root.iterdir()) == []


def test_hidden_folder_is_deleted_when_the_test_is_killed(tmp_path):
    script = "import time\ntime.sleep(10)\n"
    hidden_root = tmp_path / "hidden-root"
    out = run_tests([("hidden", {"test_hidden.py": script})], _approach(tmp_path), {}, timeout_s=0.5,
                    hidden_root=hidden_root)
    assert out.passed is False
    assert list(hidden_root.iterdir()) == []


def test_python_argument_runs_the_tests(tmp_path):
    shim = tmp_path / "shim-python"
    log = tmp_path / "log.txt"
    shim.write_text(f"#!/bin/sh\necho ran >> {log}\nexec {sys.executable} \"$@\"\n", encoding="utf-8")
    shim.chmod(0o755)
    out = run_tests([("open", {"test_a.py": _pass_script()})], _approach(tmp_path), {}, timeout_s=30,
                    python=str(shim))
    assert out.passed is True
    assert log.read_text() == "ran\n"


# check_tests (DESIGN.md §5.5 I)

def _missing(file: str, package: str) -> str:
    return (f"{file} needs {package}, which is not installed for this Python. If it is something the maker makes, use "
            "made.call.")


def _base(tmp_path: Path) -> Path:
    base = tmp_path / "base"
    (base / "inputs").mkdir(parents=True)
    (base / "tools").mkdir()
    (base / "inputs" / "order.json").write_text("{}", encoding="utf-8")
    return base


def test_check_tests_passes_silently_for_a_test_that_fails_on_nothing(tmp_path):
    script = "import json, sys\nprint(json.dumps({'pass': False, 'case': 'no numbers'}))\nsys.exit(1)\n"
    assert check_tests([("open", {"test_a.py": script})], _base(tmp_path), timeout_s=30) == []


def test_check_tests_reports_a_test_that_passes_on_nothing(tmp_path):
    problems = check_tests([("open", {"test_a.py": _pass_script()})], _base(tmp_path), timeout_s=30)
    assert problems == [NOTHING_PASSES]


def test_check_tests_reports_a_syntax_error_with_file_and_line(tmp_path):
    problems = check_tests([("open", {"test_a.py": "x = 1\ndef broken(:\n"})], _base(tmp_path), timeout_s=30)
    assert len(problems) == 1
    assert problems[0].startswith("test_a.py has a syntax error on line 2")


def test_check_tests_reports_a_package_that_is_not_installed(tmp_path):
    script = "import no_such_package_for_factory_tests\n" + _pass_script()
    problems = check_tests([("open", {"test_a.py": script})], _base(tmp_path), timeout_s=30)
    assert problems == [_missing("test_a.py", "no_such_package_for_factory_tests")]


def test_check_tests_reports_a_timeout(tmp_path):
    problems = check_tests([("open", {"test_slow.py": "import time\ntime.sleep(10)\n" + _pass_script()})],
                           _base(tmp_path), timeout_s=0.5)
    assert problems == ["test_slow.py did not finish in 0.5 s with nothing made."]


@pytest.mark.parametrize("line, named", [
    ("import sys; sys.path.insert(0, 'outputs')", "sys.path"),
    ("import subprocess", "subprocess"),
    ("from subprocess import run", "subprocess"),
    ("import importlib.util", "importlib.util"),
    ("from importlib import util", "importlib.util"),
    ("import os, sys\nHERE = os.path.dirname(__file__)\nsys.path.insert(0, os.path.join(HERE, 'outputs'))", "sys.path"),
    ("import importlib.metadata; importlib.import_module('plan')", "importlib.import_module"),
    ("import os; os.system('true')", "os.system"),
    ("from os import popen", "os.popen"),
    ("import os; os.execv('/bin/true', ['true'])", "os.execv"),
    ("import os; os._exit(0)", "os._exit"),
    ("import pickle", "pickle"),
    ("import ctypes", "ctypes"),
    ("exec('x = 1')", "exec"),
    ("eval('1')", "eval"),
    ("from concurrent.futures import ProcessPoolExecutor", "ProcessPoolExecutor"),
    ("load = lambda *a, **k: 0; load('outputs/a.npy', allow_pickle=True)", "allow_pickle=True"),
    ("load = lambda *a, **k: 0; load('outputs/a.pt', weights_only=False)", "weights_only=False"),
])
@pytest.mark.parametrize("where", ["test_a.py", "helper.py"])
def test_check_tests_refuses_ways_around_made_py(tmp_path, line, named, where):
    """DESIGN.md §5.5 Y, before any maker starts. Also in a helper beside the test."""
    failing = "import json, sys\nprint(json.dumps({'pass': False}))\nsys.exit(1)\n"
    files = {"test_a.py": failing, **({"helper.py": line + "\n"} if where == "helper.py" else {})}
    if where == "test_a.py":
        files["test_a.py"] = line + "\n" + failing
    (problem, *rest) = check_tests([("open", files)], _base(tmp_path), timeout_s=30)
    assert problem.startswith(f"{where} uses {named}. ") and "made.run" in problem and not rest


def test_check_tests_leaves_ordinary_code_alone(tmp_path):
    script = ("import json, os, re, sys\n"
              "import importlib.metadata\nfrom importlib import metadata\nfrom importlib.metadata import version\n"
              "from pathlib import Path\nsys.path.insert(0, os.path.dirname(__file__))\n"
              "HERE = Path(__file__).resolve().parent\nsys.path.append(str(HERE))\n"
              "class Model:\n    def eval(self): return self\n"
              "Model().eval()\nre.compile('x')\nos.path.join('a', 'b')\n"
              "def load(name, allow_pickle=None, weights_only=None): pass\n"
              "load('outputs/a.npy', allow_pickle=False, weights_only=True)\n"
              "print('never import subprocess', file=sys.stderr)\n"
              "print(json.dumps({'pass': False}))\nsys.exit(1)\n")
    assert check_tests([("open", {"test_a.py": script})], _base(tmp_path), timeout_s=30) == []


def test_check_tests_wants_the_verdict_line(tmp_path):
    asserts, base = "import os\nassert os.listdir(os.environ['FACTORY_OUTPUTS'])\n", _base(tmp_path)
    (problem,) = check_tests([("open", {"test_a.py": asserts})], base, timeout_s=30)
    assert problem.startswith('test_a.py never prints its last line {"pass": true or false')
    helper = {"test_a.py": "from helper import say\nsay(False)\n",
              "helper.py": "import json, sys\ndef say(ok):\n    print(json.dumps({'pass': ok}))\n    sys.exit(not ok)\n"}
    assert check_tests([("open", helper)], base, timeout_s=30) == []


def test_check_tests_says_when_a_test_ends_without_its_verdict(tmp_path):
    script = "import json\nif False:\n    print(json.dumps({'pass': True}))\n"
    (problem,) = check_tests([("open", {"test_a.py": script})], _base(tmp_path), timeout_s=30)
    assert problem.startswith("test_a.py: It ended without its last line")


def test_check_tests_hidden_problems_do_not_quote_the_hidden_text(tmp_path):
    secret = "SECRET_HIDDEN_CASE_TEXT_123"
    script = f"# {secret}\nimport no_such_package_for_factory_tests\n" + _pass_script()
    problems = check_tests([("hidden", {"test_hidden.py": script})], _base(tmp_path), timeout_s=30,
                           hidden_root=tmp_path / "hidden")
    assert problems == [_missing("test_hidden.py", "no_such_package_for_factory_tests")]
    assert secret not in " ".join(problems)


def test_check_tests_without_any_test_file_says_so(tmp_path):
    problems = check_tests([("open", {"helper.py": "x = 1\n"})], _base(tmp_path), timeout_s=30)
    assert problems == ["No test_*.py file was written, so nothing is tested."]


def test_check_tests_keeps_a_passing_part_with_other_problems(tmp_path):
    parts = [("open", {"test_a.py": _pass_script()}), ("open", {"test_b.py": "def broken(:\n"})]
    problems = check_tests(parts, _base(tmp_path), timeout_s=30)
    assert any(p.startswith("test_b.py has a syntax error") for p in problems)
    assert NOTHING_PASSES not in problems


# selftest_ruler (DESIGN.md §5.5 A)

_GOOD_RULER = (
    "import argparse, json, sys\n"
    "p = argparse.ArgumentParser(description='a ruler')\n"
    "p.add_argument('--selftest', action='store_true')\n"
    "a = p.parse_args()\n"
    "if a.selftest:\n"
    "    print('selftest ok')\n"
    "else:\n"
    "    print(json.dumps({'value': 1}))\n"
)


def test_selftest_ruler_is_none_when_help_and_selftest_pass(tmp_path):
    ruler = tmp_path / "ruler.py"
    ruler.write_text(_GOOD_RULER, encoding="utf-8")
    assert selftest_ruler(ruler, timeout_s=30) is None


def test_selftest_ruler_names_the_failing_flag_and_last_line(tmp_path):
    ruler = tmp_path / "ruler.py"
    ruler.write_text(_GOOD_RULER.replace("print('selftest ok')", "print('planted bad case accepted')\n    sys.exit(4)"),
                     encoding="utf-8")
    problem = selftest_ruler(ruler, timeout_s=30)
    assert problem == "ruler.py --selftest failed with exit code 4: planted bad case accepted"


def test_selftest_ruler_fails_without_help(tmp_path):
    ruler = tmp_path / "ruler.py"
    ruler.write_text("import sys\nsys.exit(0 if '--selftest' in sys.argv else 1)\n", encoding="utf-8")
    problem = selftest_ruler(ruler, timeout_s=30)
    assert problem is not None and problem.startswith("ruler.py --help failed with exit code 1")


def test_selftest_ruler_times_out(tmp_path):
    ruler = tmp_path / "ruler.py"
    ruler.write_text("import sys, time\nif '--selftest' in sys.argv:\n    time.sleep(10)\n", encoding="utf-8")
    assert selftest_ruler(ruler, timeout_s=0.5) == "ruler.py --selftest did not finish in 0.5 s."


def test_check_tests_reports_a_missing_package_even_when_the_test_reads_outputs(tmp_path):
    text = "import os, no_such_package\nprint(os.environ['FACTORY_OUTPUTS'])\n" + _pass_script()
    problems = check_tests([("open", {"test_a.py": text})], _base(tmp_path), timeout_s=30)
    assert problems == [_missing("test_a.py", "no_such_package")]


def test_the_open_part_also_runs_under_the_given_root(tmp_path):
    root = tmp_path / "run"
    script = "import json, os\nprint(json.dumps({'pass': True, 'metrics': {'here': os.getcwd()}}))\n"
    out = run_tests([("open", {"test_a.py": script})], _approach(tmp_path), {}, timeout_s=30, hidden_root=root)
    assert out.passed and Path(out.metrics["here"]).parent == root
    assert list(root.iterdir()) == []


def test_tests_get_no_secrets_and_no_login(tmp_path, monkeypatch):
    monkeypatch.setenv("MY_API_KEY", "x")
    monkeypatch.setenv("ANTHROPIC_API_KEY", "y")
    script = ("import json, os\nbad = [k for k in ('MY_API_KEY', 'ANTHROPIC_API_KEY') if k in os.environ]\n"
              "print(json.dumps({'pass': not bad, 'case': str(bad)}))\n")
    out = run_tests([("open", {"test_a.py": script})], _approach(tmp_path), {}, timeout_s=30)
    assert out.passed, out.case


# ───────────────────────── the sandbox (DESIGN.md §5.5 R) ─────────────────────────

needs_sandbox = pytest.mark.skipif(not machine.sandbox_available(), reason="bubblewrap does not start here")


def _jailed(hidden: Path) -> dict:
    """How the task loop starts a test in a live order: with the lab's Python, in the sandbox."""
    needs = machine.test_needs()
    return {"python": machine.lab_python(), "jail": lambda root, shown: machine.jail(root, [hidden], shown, needs)}


JAIL_SCRIPT = """
import json, os, socket
def can(f):
    try:
        return bool(f()) or True
    except OSError:
        return False
r = {
    "own": can(lambda: open("mine.txt", "w").write("x")),
    "home": can(lambda: open(%(outside)r, "w").write("x")),
    "hidden": can(lambda: open(%(hidden)r).read()),
    "net": can(lambda: socket.create_connection(("127.0.0.1", %(port)d), 1)),
}
r.pop("home")       # the jail shows an empty home in memory: what is written there is gone with the test
print(json.dumps({"pass": r == {"own": True, "hidden": False, "net": False}, "case": json.dumps(r)}))
"""


@needs_sandbox
def test_a_test_in_the_jail_reaches_only_its_own_folder(tmp_path):
    import socket

    runs = tmp_path / "runs"
    (runs / "order-1").mkdir(parents=True)
    secret = runs / "factory.sqlite"
    secret.write_text("hidden tests", encoding="utf-8")
    server = socket.create_server(("127.0.0.1", 0))
    script = JAIL_SCRIPT % {"outside": str(Path.home() / "factory-jail-probe"), "hidden": str(secret),
                            "port": server.getsockname()[1]}
    parts = [("open", {"test_a.py": script}), ("hidden", {"test_b.py": script})]
    args = dict(timeout_s=30, hidden_root=runs / "order-1" / "run")
    try:
        free = run_tests(parts, _approach(tmp_path), {}, **args)
        (Path.home() / "factory-jail-probe").unlink(missing_ok=True)
        jailed = run_tests(parts, _approach(tmp_path / "b"), {}, **args, **_jailed(runs))
    finally:
        server.close()
    assert not free.passed                      # the same script does reach out without the jail
    assert jailed.passed, jailed.case
    assert not (Path.home() / "factory-jail-probe").exists()


@needs_sandbox
def test_a_ruler_selftest_runs_in_the_jail(tmp_path):
    runs = tmp_path / "runs"
    runs.mkdir()
    ruler = runs / "my_ruler.py"
    ruler.write_text(f"import os, sys\nsys.exit(1 if os.listdir({str(runs)!r}) else 0)\n", encoding="utf-8")
    assert selftest_ruler(ruler, timeout_s=30) is not None
    assert selftest_ruler(ruler, timeout_s=30, **_jailed(runs)) is None


INPUT_SCRIPT = """
import json, os
limit = json.load(open(os.path.join(os.environ["FACTORY_INPUTS"], "dep.json")))["limit"]
tool = open(os.path.join(os.environ["FACTORY_TOOLS"], "r.py")).read()
try:
    open("inputs/dep.json", "w").write("{}")
    wrote = True
except OSError:
    wrote = False
print(json.dumps({"pass": limit == 1 and tool == "ruler", "metrics": {"wrote": wrote}, "case": f"{limit} {tool}"}))
"""


def _base_and_edited_approach(tmp_path):
    """The factory's inputs say limit 1; the maker changed its own copies."""
    base, approach = tmp_path / "try", _approach(tmp_path)
    for folder, limit, tool in ((base, 1, "ruler"), (approach, 99, "my own ruler")):
        for sub in ("inputs", "tools"):
            (folder / sub).mkdir(parents=True, exist_ok=True)
        (folder / "inputs" / "dep.json").write_text(json.dumps({"limit": limit}), encoding="utf-8")
        (folder / "tools" / "r.py").write_text(tool, encoding="utf-8")
    return base, approach


def test_tests_read_the_factorys_inputs_and_tools_not_the_makers_copies(tmp_path):
    base, approach = _base_and_edited_approach(tmp_path)
    parts = [("open", {"test_a.py": INPUT_SCRIPT.replace('open("inputs/dep.json", "w").write("{}")', "raise OSError")})]
    assert run_tests(parts, approach, {}, timeout_s=30, base_dir=base).passed
    assert not run_tests(parts, approach, {}, timeout_s=30).passed


@needs_sandbox
def test_the_jail_shows_the_inputs_read_only(tmp_path):
    base, approach = _base_and_edited_approach(tmp_path)
    out = run_tests([("open", {"test_a.py": INPUT_SCRIPT})], approach, {}, timeout_s=30, base_dir=base,
                    **_jailed(tmp_path / "try"))
    assert out.passed and out.metrics == {"wrote": False}, out.case
    assert json.loads((base / "inputs" / "dep.json").read_text()) == {"limit": 1}


def test_copy_folder_merges_keeps_links_and_says_what_failed(tmp_path):
    src, dst = tmp_path / "src", tmp_path / "dst"
    (src / "die 1").mkdir(parents=True)
    (src / "die 1" / "-chip.gds").write_text("gds", encoding="utf-8")
    (src / "run.sh").write_text("#!/bin/sh\n", encoding="utf-8")
    (src / "run.sh").chmod(0o755)
    (src / "dangling").symlink_to("nowhere")
    dst.mkdir()
    (dst / "kept.txt").write_text("kept", encoding="utf-8")
    testrun.copy_folder(src, dst)
    assert (dst / "die 1" / "-chip.gds").read_text() == "gds" and (dst / "kept.txt").read_text() == "kept"
    assert (dst / "dangling").is_symlink() and (dst / "run.sh").stat().st_mode & 0o100
    with pytest.raises(OSError, match="gone/ could not be copied"):
        testrun.copy_folder(tmp_path / "gone", tmp_path / "other")
