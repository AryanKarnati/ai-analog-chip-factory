"""Tests for factory/testrun.py (DESIGN.md §5.2). Test files really run, in a subprocess."""
import json
from pathlib import Path

from factory.testrun import run_tests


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
    assert out.case == "Hidden test: test_hidden.py failed (exit 1)."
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
    (approach / "outputs" / "link.txt").symlink_to(tmp_path / "missing-target.txt")
    script = ("import os\n"
              "open(os.path.join(os.environ['FACTORY_OUTPUTS'], 'link.txt')).read()\n")
    out = run_tests([("open", {"test_link.py": script})], approach, {}, timeout_s=30)
    assert out.passed is False
    assert isinstance(out.case, str) and out.case
    assert out.details[0]["exit"] == 1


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
    import factory.testrun as testrun

    def fail_copy(*args, **kwargs):
        raise OSError("disk full")

    monkeypatch.setattr(testrun.shutil, "copytree", fail_copy)
    out = run_tests([("open", {"test_a.py": _pass_script()})], _approach(tmp_path, {"a.txt": "x"}), {},
                    timeout_s=30)
    assert out.passed is False
    assert out.case == "The test could not start: disk full"
