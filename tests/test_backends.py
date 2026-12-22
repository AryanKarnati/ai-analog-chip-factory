"""Tests for factory/backends. Nothing here calls a real model: the Claude Code backend runs tests/fake_claude.py."""
import json
import os
import shutil
import stat
import subprocess
import sys
import threading
import time
from pathlib import Path

import pytest

import factory
from factory.backends import ClaudeCodeBackend, CommandBackend, DryRunBackend, make_backend
from factory.backends.claude_code import SANDBOX_MISSING, sandbox_available
from factory.contracts import MAKER_SCHEMA, AgentCall, AgentConfig, Settings

ROOT = Path(__file__).resolve().parent.parent
FAKE_CLAUDE = ROOT / "tests" / "fake_claude.py"


@pytest.fixture(autouse=True)
def _fake_claude_is_executable():
    mode = FAKE_CLAUDE.stat().st_mode
    if not mode & stat.S_IXUSR:
        os.chmod(FAKE_CLAUDE, mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)


class _MachineStub:
    """Stands in for factory/machine.py: fixed secret paths, the real PATH lookup, no sandbox unless the tests say so."""
    AGENT_BIN = Path("/factory/bin")

    def __init__(self):
        self.secrets: list[str] = []
        self.env_seen: list[dict] = []

    def which(self, name):
        return shutil.which(name)  # looked up at call time, so a test's monkeypatched shutil.which applies

    def agent_env(self):
        env = dict(os.environ)
        self.env_seen.append(env)
        return env

    def secret_paths(self):
        return list(self.secrets)

    def sandbox_available(self):
        return bool(shutil.which("bwrap") and shutil.which("socat"))


@pytest.fixture(autouse=True)
def machine(monkeypatch):
    stub = _MachineStub()
    monkeypatch.setitem(sys.modules, "factory.machine", stub)
    monkeypatch.setattr(factory, "machine", stub, raising=False)
    return stub


def _call(workdir: Path, role="maker", kind="make", try_n=1, approach=0, **meta_extra) -> AgentCall:
    meta = {"kind": kind, "try": try_n, "approach": approach, "rung": "ref", "canary": "CANARY-123"}
    meta.update(meta_extra)
    return AgentCall(
        role=role,
        order_id="order-1",
        task_id="trace-ops",
        prompt="Do the task.",
        workdir=workdir,
        schema=MAKER_SCHEMA if role == "maker" else None,
        meta=meta,
    )


def _settings(**kw) -> Settings:
    kw.setdefault("dryrun_speed", 0.001)
    return Settings(**kw)


def _fast_sim(fail_make=0.0, max_tries=3):
    return {
        "duration": {"make": 1.0, "lab": 1.0, "outside": 1.0},
        "jitter": 0.0,
        "fail": {"make": fail_make, "lab": fail_make, "outside": fail_make},
        "maxTries": max_tries,
    }


def _number(data: dict, name: str):
    for n in data["numbers"]:
        if n["name"] == name:
            return n["value"]
    raise KeyError(name)


# ───────────────────────── dry run: maker ─────────────────────────

def test_dryrun_maker_is_deterministic(tmp_path):
    backend = DryRunBackend(AgentConfig("dryrun", None, "dryrun-maker"), _settings())
    a = backend.run(_call(tmp_path / "a", try_n=1))
    b = backend.run(_call(tmp_path / "b", try_n=1))
    assert a.ok and b.ok
    assert a.data == b.data
    out_a = json.loads((tmp_path / "a" / "outputs" / "dryrun.json").read_text())
    out_b = json.loads((tmp_path / "b" / "outputs" / "dryrun.json").read_text())
    assert out_a == out_b
    assert out_a["task"] == "trace-ops" and out_a["try"] == 1 and out_a["approach"] == 0


def test_dryrun_maker_output_and_data_shape(tmp_path):
    backend = DryRunBackend(AgentConfig("dryrun"), _settings())
    res = backend.run(_call(tmp_path / "w"))
    assert res.ok and res.cost_usd == 0.0
    data = res.data
    assert set(MAKER_SCHEMA["required"]) <= set(data)
    assert data["artifacts"] == ["outputs/dryrun.json"]
    assert data["tools"] == [] and data["journal"] == []
    assert _number(data, "dryrun_ok") in (0, 1)
    est = [n for n in data["numbers"] if n["name"] == "estimate"][0]
    assert 0.5 <= est["value"] <= 2.0 and est["unit"] == "a.u." and est["rung"] == "ref"
    assert (tmp_path / "w" / "outputs" / "dryrun.json").exists()


def test_dryrun_fail_rate_roughly_matches_blueprint(tmp_path):
    backend = DryRunBackend(AgentConfig("dryrun"), _settings(dryrun_speed=0.0001, dryrun_request_rate=0.0))
    n = 400
    fails = 0
    for i in range(n):
        call = _call(tmp_path / f"t{i}")
        call.task_id = f"task-{i}"
        res = backend.run(call)
        if _number(res.data, "dryrun_ok") == 0:
            fails += 1
    rate = fails / n
    # blueprint sim fail rate for make tasks is 0.2
    assert 0.12 < rate < 0.28, rate


def test_dryrun_never_fails_on_last_try(tmp_path):
    sim = _fast_sim(fail_make=1.0, max_tries=3)  # would always fail if allowed
    backend = DryRunBackend(AgentConfig("dryrun"), _settings(), sim=sim)
    for i in range(20):
        call = _call(tmp_path / f"t{i}", try_n=3)
        call.task_id = f"task-{i}"
        res = backend.run(call)
        assert _number(res.data, "dryrun_ok") == 1
        assert json.loads((call.workdir / "outputs" / "dryrun.json").read_text())["ok"] is True
    # on try 1 with fail probability 1 it always fails
    res = backend.run(_call(tmp_path / "first", try_n=1))
    assert _number(res.data, "dryrun_ok") == 0


def test_dryrun_sleep_scales_with_speed(tmp_path):
    sim = _fast_sim()  # 1.0 time unit, no jitter
    backend = DryRunBackend(AgentConfig("dryrun"), Settings(dryrun_speed=0.2), sim=sim)
    events = []
    t0 = time.monotonic()
    res = backend.run(_call(tmp_path / "slow"), on_event=events.append)
    elapsed = time.monotonic() - t0
    assert res.ok
    assert 0.19 <= elapsed < 1.5, elapsed
    assert events == ["working 25%", "working 50%", "working 75%", "working 100%"]

    fast = DryRunBackend(AgentConfig("dryrun"), Settings(dryrun_speed=0.001), sim=sim)
    t0 = time.monotonic()
    fast.run(_call(tmp_path / "fast"))
    assert time.monotonic() - t0 < 0.15


def test_dryrun_lab_adds_offer_and_no_requests(tmp_path):
    backend = DryRunBackend(AgentConfig("dryrun"), _settings(dryrun_request_rate=1.0))
    res = backend.run(_call(tmp_path / "lab", kind="lab"))
    assert res.data["library"] == [{"name": "trace-ops-block", "description": "Dry-run block",
                                    "files": ["outputs/dryrun.json"]}]
    assert res.data["requests"] == []


def test_dryrun_request_rate_one_opens_request_for_make(tmp_path):
    backend = DryRunBackend(AgentConfig("dryrun"), _settings(dryrun_request_rate=1.0))
    res = backend.run(_call(tmp_path / "make"))
    assert len(res.data["requests"]) == 1
    assert res.data["requests"][0]["kind"] == "block"


def test_dryrun_decision_needed_only_on_first_try_approach_zero(tmp_path):
    backend = DryRunBackend(AgentConfig("dryrun"), _settings())
    seen = 0
    for i in range(60):
        call = _call(tmp_path / f"c{i}", council_rule="Which option?")
        call.task_id = f"task-{i}"
        res = backend.run(call)
        if res.data["decision_needed"] is not None:
            seen += 1
            assert res.data["decision_needed"]["question"] == "Which option?"
            assert len(res.data["decision_needed"]["options"]) == 2
    assert 0 < seen < 60

    for i in range(20):
        call = _call(tmp_path / f"d{i}", council_rule="Q?", try_n=2)
        call.task_id = f"task-{i}"
        assert backend.run(call).data["decision_needed"] is None
        call = _call(tmp_path / f"e{i}", council_rule="Q?", approach=1)
        call.task_id = f"task-{i}"
        assert backend.run(call).data["decision_needed"] is None


# ───────────────────────── dry run: checker and red team ─────────────────────────

def test_dryrun_checker_writes_both_test_files(tmp_path):
    backend = DryRunBackend(AgentConfig("dryrun"), _settings())
    call = _call(tmp_path / "checker", role="checker", try_n=2)
    res = backend.run(call)
    assert res.ok
    assert set(res.data) >= {"open_description", "hidden_description"}
    assert "requests" not in res.data, "a checker files no requests (round 6)"
    assert (tmp_path / "checker" / "tests" / "open" / "test_open.py").exists()
    assert (tmp_path / "checker" / "tests" / "hidden" / "test_hidden.py").exists()


def test_dryrun_checker_canary_only_in_hidden(tmp_path):
    backend = DryRunBackend(AgentConfig("dryrun"), _settings())
    call = _call(tmp_path / "checker", role="checker")
    backend.run(call)
    open_text = (tmp_path / "checker" / "tests" / "open" / "test_open.py").read_text()
    hidden_text = (tmp_path / "checker" / "tests" / "hidden" / "test_hidden.py").read_text()
    assert "CANARY-123" not in open_text
    assert "CANARY-123" in hidden_text


@pytest.mark.parametrize("value,expect_pass", [(1, True), (0, False)])
def test_dryrun_checker_files_pass_and_fail_correctly(tmp_path, value, expect_pass):
    backend = DryRunBackend(AgentConfig("dryrun"), _settings())
    workdir = tmp_path / "checker"
    backend.run(_call(workdir, role="checker", try_n=1))
    result = {"numbers": [{"name": "dryrun_ok", "value": value}, {"name": "estimate", "value": 1.0}]}
    (tmp_path / "result.json").write_text(json.dumps(result))
    for part in ("open", "hidden"):
        test = workdir / "tests" / part / f"test_{part}.py"
        env = dict(os.environ, FACTORY_RESULT=str(tmp_path / "result.json"))
        proc = subprocess.run([sys.executable, str(test)], cwd=str(workdir), env=env,
                              capture_output=True, text=True, timeout=60)
        last = json.loads(proc.stdout.strip().splitlines()[-1])
        assert last["pass"] is expect_pass
        assert last["metrics"] == {"dryrun_ok": value}
        if expect_pass:
            assert last["case"] == ""
            assert proc.returncode == 0
        else:
            assert last["case"] == "dryrun_ok was 0 on try 1"
            assert proc.returncode != 0


def test_dryrun_maker_stops_early_when_cancelled(tmp_path):
    sim = _fast_sim()  # 1.0 time unit
    backend = DryRunBackend(AgentConfig("dryrun"), Settings(dryrun_speed=1.0), sim=sim)
    cancel = threading.Event()
    threading.Timer(0.1, cancel.set).start()
    call = _call(tmp_path / "cancel-dry")
    call.cancel = cancel
    t0 = time.monotonic()
    res = backend.run(call)
    assert time.monotonic() - t0 < 0.6
    assert res.ok is False
    assert res.error == "cancelled: the lease was lost"


def test_dryrun_redteam_always_passes(tmp_path):
    backend = DryRunBackend(AgentConfig("dryrun"), _settings())
    res = backend.run(_call(tmp_path / "rt", role="redteam"))
    assert res.ok
    assert res.data == {"pass": True, "findings": [], "case": ""}


# ───────────────────────── dry run: council ─────────────────────────

def test_dryrun_council_steps(tmp_path):
    backend = DryRunBackend(AgentConfig("dryrun"), _settings())
    options = ["more budget", "another approach", "the fallback"]
    answer = backend.run(_call(tmp_path / "ans", role="council", council_step="answer",
                               options=options, seat="dryrun-a"))
    assert answer.ok and answer.data["choice"] in options and answer.data["argument"]

    labels = ["A", "B", "C"]
    rank = backend.run(_call(tmp_path / "rank", role="council", council_step="rank",
                             labels=labels, seat="dryrun-a"))
    assert rank.ok and sorted(rank.data["ranking"]) == labels

    vote = backend.run(_call(tmp_path / "vote", role="council", council_step="vote",
                             options=options, seat="dryrun-b"))
    assert vote.ok and vote.data["choice"] in options and vote.data["reopen"] == []


# ───────────────────────── claude-code backend ─────────────────────────

def _cc_call(workdir: Path, role="maker", timeout_s=60, schema=True, model=None, budget=None) -> AgentCall:
    return AgentCall(
        role=role,
        order_id="order-1",
        task_id="trace-ops",
        prompt="Build the thing.",
        workdir=workdir,
        schema=MAKER_SCHEMA if schema else None,
        model=model,
        timeout_s=timeout_s,
        max_budget_usd=budget,
    )


@pytest.fixture
def fake_claude(monkeypatch, tmp_path):
    monkeypatch.setenv("CLAUDE_CODE_BIN", str(FAKE_CLAUDE))
    log = tmp_path / "fake-log.jsonl"
    monkeypatch.setenv("FAKE_CLAUDE_LOG", str(log))
    monkeypatch.delenv("FAKE_CLAUDE_MODE", raising=False)
    monkeypatch.delenv("FAKE_CLAUDE_OUTPUT", raising=False)
    return log


def _logged(log: Path):
    return [json.loads(line) for line in log.read_text().splitlines()]


def test_claude_code_ok_mode(tmp_path, fake_claude, monkeypatch):
    monkeypatch.setenv("FAKE_CLAUDE_MODE", "ok")
    monkeypatch.setenv("FAKE_CLAUDE_OUTPUT", json.dumps({"summary": "made it", "numbers": []}))
    workdir = tmp_path / "work"
    seen = []
    backend = ClaudeCodeBackend(AgentConfig("claude-code", "opus", "anthropic", effort="high"), _settings())
    res = backend.run(_cc_call(workdir, budget=1.5), on_event=seen.append)

    assert res.ok, res.error
    assert res.data == {"summary": "made it", "numbers": []}
    assert res.text == "done"
    assert res.cost_usd == pytest.approx(0.0123)
    assert res.model == "claude-opus-5-5"
    assert res.duration_s >= 0

    # argv and cwd
    entry = _logged(fake_claude)[-1]
    argv = entry["argv"]
    assert Path(entry["cwd"]).resolve() == workdir.resolve()
    assert argv[0] == "-p"
    for flag, value in [
        ("--output-format", "stream-json"),
        ("--model", "opus"),
        ("--permission-mode", "dontAsk"),
        ("--tools", "Bash,Read,Write,Edit,Glob,Grep"),
        ("--max-budget-usd", "1.50"),
        ("--effort", "high"),
    ]:
        assert argv[argv.index(flag) + 1] == value, flag
    assert "--verbose" in argv and "--safe-mode" in argv and "--no-session-persistence" in argv
    assert "bypassPermissions" not in argv
    assert json.loads(argv[argv.index("--json-schema") + 1]) == MAKER_SCHEMA

    # transcript holds every line, on_event got readable lines
    lines = (workdir / "transcript.jsonl").read_text().splitlines()
    assert len(lines) == 3  # init, assistant, result
    assert json.loads(lines[-1])["type"] == "result"
    assert res.transcript_path == str(workdir / "transcript.jsonl")
    assert any(s.startswith("Bash: ") and "ls outputs" in s for s in seen)
    assert "Listing the outputs folder." in seen


def test_claude_code_model_override_and_roles_tools(tmp_path, fake_claude):
    backend = ClaudeCodeBackend(AgentConfig("claude-code", "sonnet", "anthropic"), _settings())
    backend.run(_cc_call(tmp_path / "m", model="haiku"))
    backend.run(_cc_call(tmp_path / "r", role="redteam", schema=True))
    backend.run(_cc_call(tmp_path / "c", role="council", schema=True))
    entries = _logged(fake_claude)
    argvs = [e["argv"] for e in entries]
    assert argvs[0][argvs[0].index("--model") + 1] == "haiku"
    assert argvs[1][argvs[1].index("--tools") + 1] == "Read,Glob,Grep"
    assert argvs[2][argvs[2].index("--tools") + 1] == ""
    assert "--max-budget-usd" not in argvs[0]
    assert "--effort" not in argvs[0]
    # the allow rules per role (DESIGN §5.5 K)
    assert entries[0]["settings"]["permissions"]["allow"] == [
        "Bash", "Read", "Glob", "Grep", f"Edit(/{(tmp_path / 'm').resolve()}/**)"]
    assert entries[1]["settings"]["permissions"]["allow"] == ["Read", "Glob", "Grep"]
    assert entries[2]["settings"]["permissions"]["allow"] == []


def test_claude_code_checker_is_allowed_to_write_only_its_folder(tmp_path, fake_claude):
    backend = ClaudeCodeBackend(AgentConfig("claude-code"), _settings())
    workdir = tmp_path / "checker-folder"
    backend.run(_cc_call(workdir, role="checker"))
    entry = _logged(fake_claude)[-1]
    assert entry["settings"]["permissions"]["allow"] == [
        "Bash", "Read", "Glob", "Grep", f"Edit(/{workdir.resolve()}/**)"]
    assert entry["argv"][entry["argv"].index("--tools") + 1] == "Bash,Read,Write,Edit,Glob,Grep"


def test_web_tools_only_for_web_calls_of_web_roles(tmp_path, fake_claude):
    backend = ClaudeCodeBackend(AgentConfig("claude-code"), _settings())
    web_maker = _cc_call(tmp_path / "wm")
    web_maker.web = True
    backend.run(web_maker)
    entry = _logged(fake_claude)[-1]
    assert entry["argv"][entry["argv"].index("--tools") + 1] == "Bash,Read,Write,Edit,Glob,Grep,WebSearch,WebFetch"
    assert entry["settings"]["permissions"]["allow"][-2:] == ["WebSearch", "WebFetch"]

    web_red = _call_role_web(tmp_path / "wr", "redteam")
    backend.run(web_red)
    entry = _logged(fake_claude)[-1]
    assert entry["argv"][entry["argv"].index("--tools") + 1] == "Read,Glob,Grep,WebSearch,WebFetch"

    web_council = _call_role_web(tmp_path / "wc", "council")
    backend.run(web_council)
    entry = _logged(fake_claude)[-1]
    assert entry["argv"][entry["argv"].index("--tools") + 1] == ""
    assert entry["settings"]["permissions"]["allow"] == []

    plain = _cc_call(tmp_path / "pm")
    backend.run(plain)
    entry = _logged(fake_claude)[-1]
    assert "WebSearch" not in json.dumps(entry["argv"]) and "WebSearch" not in json.dumps(entry["settings"])


def _call_role_web(workdir: Path, role: str) -> AgentCall:
    call = _cc_call(workdir, role=role)
    call.web = True
    return call


def test_claude_code_gets_its_process_env_from_machine(tmp_path, fake_claude, machine):
    backend = ClaudeCodeBackend(AgentConfig("claude-code"), _settings())
    res = backend.run(_cc_call(tmp_path / "envcheck"))
    assert res.ok, res.error
    assert machine.env_seen, "the process env came from machine.agent_env()"


def test_claude_code_error_mode(tmp_path, fake_claude, monkeypatch):
    monkeypatch.setenv("FAKE_CLAUDE_MODE", "error")
    backend = ClaudeCodeBackend(AgentConfig("claude-code"), _settings())
    res = backend.run(_cc_call(tmp_path / "err"))
    assert res.ok is False
    assert res.error and "fake failure" in res.error
    assert res.cost_usd == pytest.approx(0.004)


def test_claude_code_noresult_mode(tmp_path, fake_claude, monkeypatch):
    monkeypatch.setenv("FAKE_CLAUDE_MODE", "noresult")
    backend = ClaudeCodeBackend(AgentConfig("claude-code"), _settings())
    res = backend.run(_cc_call(tmp_path / "nores"))
    assert res.ok is False
    assert "fake claude: something went wrong before any result" in res.error


def test_claude_code_missing_structured_output(tmp_path, fake_claude, monkeypatch):
    monkeypatch.setenv("FAKE_CLAUDE_OUTPUT", json.dumps("just a string"))
    backend = ClaudeCodeBackend(AgentConfig("claude-code"), _settings())
    res = backend.run(_cc_call(tmp_path / "nostruct", schema=True))
    assert res.ok is False
    assert res.error == "no structured output"


def test_claude_code_timeout_kills_process(tmp_path, fake_claude, monkeypatch):
    monkeypatch.setenv("FAKE_CLAUDE_MODE", "sleep")
    backend = ClaudeCodeBackend(AgentConfig("claude-code"), _settings())
    t0 = time.monotonic()
    res = backend.run(_cc_call(tmp_path / "sleepy", timeout_s=1))
    elapsed = time.monotonic() - t0
    assert res.ok is False
    assert res.error == "timed out after 1 s"
    assert elapsed < 15
    pid = _logged(fake_claude)[-1]["pid"]
    with pytest.raises(ProcessLookupError):
        os.kill(pid, 0)


def test_claude_code_missing_cli_is_unavailable(tmp_path, monkeypatch):
    monkeypatch.setenv("CLAUDE_CODE_BIN", str(tmp_path / "no-such-claude"))
    backend = ClaudeCodeBackend(AgentConfig("claude-code"), _settings())
    res = backend.run(_cc_call(tmp_path / "missing"))
    assert res.ok is False
    assert res.unavailable is True
    assert res.error == "Claude Code is not installed."


# ───────────────────────── the service being away (DESIGN §5.5 E) ─────────────────────────

def test_rate_limit_rejected_is_unavailable_with_retry_time(tmp_path, fake_claude, monkeypatch):
    monkeypatch.setenv("FAKE_CLAUDE_MODE", "limit")
    backend = ClaudeCodeBackend(AgentConfig("claude-code"), _settings())
    res = backend.run(_cc_call(tmp_path / "limit"))
    assert res.ok is False and res.unavailable is True
    assert res.error == "Claude's usage limit is reached."
    assert res.retry_at == 1900000000.0
    assert res.cost_usd == pytest.approx(0.002), "cost is still reported for a failed call"


def test_overloaded_status_is_unavailable_without_retry_time(tmp_path, fake_claude, monkeypatch):
    monkeypatch.setenv("FAKE_CLAUDE_MODE", "overloaded")
    backend = ClaudeCodeBackend(AgentConfig("claude-code"), _settings())
    res = backend.run(_cc_call(tmp_path / "busy"))
    assert res.unavailable is True and res.retry_at is None
    assert res.error == "Claude is overloaded right now."


def test_ordinary_api_error_is_a_failed_try_not_away(tmp_path, fake_claude, monkeypatch):
    monkeypatch.setenv("FAKE_CLAUDE_MODE", "apierr")
    backend = ClaudeCodeBackend(AgentConfig("claude-code"), _settings())
    res = backend.run(_cc_call(tmp_path / "apierr"))
    assert res.ok is False and res.unavailable is False
    assert "bad request" in res.error


def test_budget_stop_is_not_away_even_with_limit_text(tmp_path, fake_claude, monkeypatch):
    monkeypatch.setenv("FAKE_CLAUDE_MODE", "budget")
    backend = ClaudeCodeBackend(AgentConfig("claude-code"), _settings())
    res = backend.run(_cc_call(tmp_path / "budget"))
    assert res.ok is False and res.unavailable is False
    assert res.cost_usd == pytest.approx(0.5)


def test_allowed_rate_limit_warning_on_a_success_is_never_unavailable(tmp_path, fake_claude, monkeypatch):
    monkeypatch.setenv("FAKE_CLAUDE_MODE", "warning")
    monkeypatch.setenv("FAKE_CLAUDE_OUTPUT", json.dumps({"summary": "fine", "numbers": []}))
    backend = ClaudeCodeBackend(AgentConfig("claude-code"), _settings())
    res = backend.run(_cc_call(tmp_path / "warn"))
    assert res.ok and res.unavailable is False


def test_login_failure_without_a_result_is_unavailable(tmp_path, fake_claude, monkeypatch):
    monkeypatch.setenv("FAKE_CLAUDE_MODE", "login")
    backend = ClaudeCodeBackend(AgentConfig("claude-code"), _settings())
    res = backend.run(_cc_call(tmp_path / "login"))
    assert res.ok is False and res.unavailable is True
    assert res.error == "Claude Code is not logged in. Run `claude` once and log in."


def test_plain_failures_keep_their_old_errors(tmp_path, fake_claude, monkeypatch):
    monkeypatch.setenv("FAKE_CLAUDE_MODE", "error")
    backend = ClaudeCodeBackend(AgentConfig("claude-code"), _settings())
    res = backend.run(_cc_call(tmp_path / "plainerr"))
    assert res.unavailable is False and "fake failure" in res.error
    monkeypatch.setenv("FAKE_CLAUDE_MODE", "noresult")
    res = backend.run(_cc_call(tmp_path / "plainnores"))
    assert res.unavailable is False


def test_timeout_and_cancel_are_not_away(tmp_path, fake_claude, monkeypatch):
    monkeypatch.setenv("FAKE_CLAUDE_MODE", "sleep")
    backend = ClaudeCodeBackend(AgentConfig("claude-code"), _settings())
    res = backend.run(_cc_call(tmp_path / "slow", timeout_s=1))
    assert res.unavailable is False and res.error == "timed out after 1 s"


# ───────────────────────── command backend ─────────────────────────

def test_command_backend_runs_template_and_parses_last_json(tmp_path):
    script = "import sys, json; print('noise'); print(json.dumps({'first': 1})); print(json.dumps({'last': sys.argv[1]}))"
    cfg = AgentConfig("command", "x", "other", command=[sys.executable, "-c", script, "{prompt_file}"])
    backend = CommandBackend(cfg, _settings())
    workdir = tmp_path / "cmd"
    res = backend.run(_cc_call(workdir, role="maker"))
    assert res.ok, res.error
    assert res.data == {"last": str(workdir / "prompt.txt")}
    prompt = (workdir / "prompt.txt").read_text()
    assert prompt.startswith("Build the thing.")
    assert json.loads((workdir / "schema.json").read_text()) == MAKER_SCHEMA
    assert "noise" in (workdir / "transcript.txt").read_text()


def test_command_backend_no_json_is_not_ok(tmp_path):
    cfg = AgentConfig("command", command=[sys.executable, "-c", "print('hello')"])
    res = CommandBackend(cfg, _settings()).run(_cc_call(tmp_path / "nojson"))
    assert res.ok is False


def test_command_backend_non_zero_exit_is_not_ok(tmp_path):
    script = "import json, sys; print(json.dumps({'answer': 1})); sys.exit(2)"
    cfg = AgentConfig("command", command=[sys.executable, "-c", script])
    res = CommandBackend(cfg, _settings()).run(_cc_call(tmp_path / "exit2", schema=False))
    assert res.ok is False
    assert "command exit 2" in res.error


def test_command_backend_parses_pretty_printed_multiline_json(tmp_path):
    script = "import json; print('thinking...'); print(json.dumps({'choice': 'x', 'nested': {'a': [1, 2]}}, indent=2))"
    cfg = AgentConfig("command", command=[sys.executable, "-c", script])
    res = CommandBackend(cfg, _settings()).run(_cc_call(tmp_path / "pretty", schema=False))
    assert res.ok, res.error
    assert res.data == {"choice": "x", "nested": {"a": [1, 2]}}


def test_command_backend_parses_fenced_json_and_takes_the_last_object(tmp_path):
    script = (
        "import json\n"
        "print('first draft:')\n"
        "print('```json\\n' + json.dumps({'choice': 'old'}) + '\\n```')\n"
        "print('final:')\n"
        "print('```json')\n"
        "print(json.dumps({'choice': 'new', 'argument': 'a {brace} in text'}, indent=2))\n"
        "print('```')\n"
    )
    cfg = AgentConfig("command", command=[sys.executable, "-c", script])
    res = CommandBackend(cfg, _settings()).run(_cc_call(tmp_path / "fenced", schema=False))
    assert res.ok, res.error
    assert res.data == {"choice": "new", "argument": "a {brace} in text"}


def test_command_backend_appends_schema_to_the_prompt_file(tmp_path):
    cfg = AgentConfig("command", command=[sys.executable, "-c", "print('{}')", "{prompt_file}"])
    workdir = tmp_path / "schema"
    res = CommandBackend(cfg, _settings()).run(_cc_call(workdir, role="maker"))
    assert res.ok, res.error
    prompt = (workdir / "prompt.txt").read_text()
    assert prompt.startswith("Build the thing.")
    assert "Answer with one JSON object matching this schema:\n" in prompt
    assert json.dumps(MAKER_SCHEMA) in prompt


def test_command_backend_cancel_kills_the_process_group(tmp_path):
    cfg = AgentConfig("command", command=[sys.executable, "-c", "import time; time.sleep(30)"])
    cancel = threading.Event()
    threading.Timer(0.5, cancel.set).start()
    call = _cc_call(tmp_path / "cmd-cancel", schema=False, timeout_s=60)
    call.cancel = cancel
    t0 = time.monotonic()
    res = CommandBackend(cfg, _settings()).run(call)
    assert time.monotonic() - t0 < 5
    assert res.ok is False
    assert res.error == "cancelled: the lease was lost"


def test_command_backend_placeholders_expand_workdir_and_model(tmp_path):
    script = "import sys, json; print(json.dumps({'args': sys.argv[1:]}))"
    cfg = AgentConfig("command", model="m1", command=[sys.executable, "-c", script, "{workdir}", "{model}", "{schema_file}"])
    workdir = tmp_path / "ph"
    res = CommandBackend(cfg, _settings()).run(_cc_call(workdir))
    assert res.ok
    assert res.data["args"] == [str(workdir), "m1", str(workdir / "schema.json")]


def test_claude_code_budget_is_clamped_to_one_cent(tmp_path, fake_claude, monkeypatch):
    monkeypatch.setenv("FAKE_CLAUDE_MODE", "ok")
    backend = ClaudeCodeBackend(AgentConfig("claude-code"), _settings())
    res = backend.run(_cc_call(tmp_path / "clamp", budget=0.001))
    assert res.ok, res.error
    argv = _logged(fake_claude)[-1]["argv"]
    assert argv[argv.index("--max-budget-usd") + 1] == "0.01"


def test_claude_code_on_event_raising_does_not_leave_the_process_running(tmp_path, fake_claude, monkeypatch):
    monkeypatch.setenv("FAKE_CLAUDE_MODE", "sleep")

    def boom(text):
        raise RuntimeError("listener exploded")

    backend = ClaudeCodeBackend(AgentConfig("claude-code"), _settings())
    res = backend.run(_cc_call(tmp_path / "boom", timeout_s=1), on_event=boom)
    assert res.ok is False
    assert res.error == "timed out after 1 s"
    pid = _logged(fake_claude)[-1]["pid"]
    with pytest.raises(ProcessLookupError):
        os.kill(pid, 0)


def test_claude_code_cancel_stops_the_process_quickly(tmp_path, fake_claude, monkeypatch):
    monkeypatch.setenv("FAKE_CLAUDE_MODE", "sleep")
    cancel = threading.Event()
    at = []

    def cancel_once_it_runs():
        while not at and time.monotonic() < give_up:       # on a busy computer the program starts late
            if fake_claude.exists() and fake_claude.read_text().endswith("\n"):
                at.append(time.monotonic())
            time.sleep(0.05)
        cancel.set()
    call = _cc_call(tmp_path / "cancel", timeout_s=30)
    call.cancel = cancel
    backend = ClaudeCodeBackend(AgentConfig("claude-code"), _settings())
    give_up = time.monotonic() + 20
    threading.Thread(target=cancel_once_it_runs, daemon=True).start()
    res = backend.run(call)
    assert at, "the fake program never started"
    elapsed = time.monotonic() - at[0]
    assert elapsed < 2.5, elapsed
    assert res.ok is False
    assert res.error == "cancelled: the lease was lost"
    pid = _logged(fake_claude)[-1]["pid"]
    with pytest.raises(ProcessLookupError):
        os.kill(pid, 0)


def test_claude_code_grandchild_holding_stdout_does_not_hang(tmp_path, fake_claude, monkeypatch):
    monkeypatch.setenv("FAKE_CLAUDE_MODE", "grandchild")
    monkeypatch.setenv("FAKE_CLAUDE_OUTPUT", json.dumps({"summary": "left behind", "numbers": []}))
    backend = ClaudeCodeBackend(AgentConfig("claude-code"), _settings())
    timeout = 20
    t0 = time.monotonic()
    res = backend.run(_cc_call(tmp_path / "grand", timeout_s=timeout))
    elapsed = time.monotonic() - t0
    assert elapsed < timeout, elapsed
    assert res.ok, res.error
    assert res.data == {"summary": "left behind", "numbers": []}


# ───────────────────────── dispatch ─────────────────────────

def test_make_backend_dispatch():
    s = _settings()
    assert isinstance(make_backend(AgentConfig("dryrun"), s), DryRunBackend)
    assert isinstance(make_backend(AgentConfig("claude-code"), s), ClaudeCodeBackend)
    assert isinstance(make_backend(AgentConfig("command", command=["true"]), s), CommandBackend)
    b = make_backend(AgentConfig("dryrun", family="fam-x"), s)
    assert b.name == "dryrun" and b.family == "fam-x"


def test_make_backend_unknown_type_raises():
    with pytest.raises(ValueError):
        make_backend(AgentConfig("telepathy"), _settings())


# ───────────────────────── sandbox and deny rules ─────────────────────────

def _fake_which(monkeypatch, present=()):
    """shutil.which that finds bwrap and socat only when named in `present`; everything else is the real lookup."""
    real = shutil.which

    def which(name, *a, **k):
        if name in ("bwrap", "socat"):
            return f"/usr/bin/{name}" if name in present else None
        return real(name, *a, **k)

    monkeypatch.setattr(shutil, "which", which)


def _sent_settings(log: Path) -> dict | None:
    """The JSON the fake CLI read from the --settings file, or None when the flag was not passed."""
    return _logged(log)[-1].get("settings")


def _call_with_deny(workdir: Path, deny_paths) -> AgentCall:
    call = _cc_call(workdir)
    call.deny_paths = [str(p) for p in deny_paths]
    return call


def test_sandbox_available_needs_both_programs(monkeypatch):
    _fake_which(monkeypatch, present=("bwrap", "socat"))
    assert sandbox_available() is True
    _fake_which(monkeypatch, present=("bwrap",))
    assert sandbox_available() is False
    _fake_which(monkeypatch, present=("socat",))
    assert sandbox_available() is False
    _fake_which(monkeypatch, present=())
    assert sandbox_available() is False


def test_deny_rules_for_folders_and_files(tmp_path, fake_claude, monkeypatch):
    monkeypatch.setenv("FAKE_CLAUDE_MODE", "ok")
    _fake_which(monkeypatch, present=())            # no sandbox here: only the deny rules
    folder = tmp_path / "checker"
    folder.mkdir()
    db = tmp_path / "factory.sqlite"
    db.write_text("")                               # an existing file: rules on itself only
    later = tmp_path / "later"                      # a folder made after the call starts: folder rules too
    backend = ClaudeCodeBackend(AgentConfig("claude-code"), _settings(sandbox="off"))
    res = backend.run(_call_with_deny(tmp_path / "work", [folder, db, later]))
    assert res.ok, res.error
    f, d, l = folder.resolve(), db.resolve(), later.resolve()
    assert _sent_settings(fake_claude) == {
        "permissions": {
            "allow": ["Bash", "Read", "Glob", "Grep", f"Edit(/{(tmp_path / 'work').resolve()}/**)"],
            "deny": [
                f"Read(/{f})", f"Edit(/{f})", f"Read(/{f}/**)", f"Edit(/{f}/**)",
                f"Read(/{d})", f"Edit(/{d})",
                f"Read(/{l})", f"Edit(/{l})", f"Read(/{l}/**)", f"Edit(/{l}/**)",
            ]},
    }
    assert str(f).startswith("/")


def test_settings_go_to_a_private_temp_file_that_is_deleted_after_the_call(tmp_path, fake_claude, monkeypatch):
    monkeypatch.setenv("FAKE_CLAUDE_MODE", "ok")
    _fake_which(monkeypatch, present=())
    folder = tmp_path / "checker"
    folder.mkdir()
    workdir = tmp_path / "work"
    backend = ClaudeCodeBackend(AgentConfig("claude-code"), _settings(sandbox="off"))
    res = backend.run(_call_with_deny(workdir, [folder]))
    assert res.ok, res.error

    entry = _logged(fake_claude)[-1]
    path = Path(entry["argv"][entry["argv"].index("--settings") + 1])
    assert path.is_absolute() and path.suffix == ".json"
    assert path.name.startswith("factory-claude-settings-")
    assert not str(path).startswith(str(workdir.resolve())), "never in the call's folder"
    assert entry["settings_mode"] == "0o600"
    assert "permissions" not in json.dumps(entry["argv"]), "the JSON is not in argv"
    assert not path.exists(), "the file is deleted when the call ends"
    assert not list(workdir.glob("factory-claude-settings-*"))


def test_settings_file_is_deleted_when_the_call_fails(tmp_path, fake_claude, monkeypatch):
    monkeypatch.setenv("FAKE_CLAUDE_MODE", "error")
    _fake_which(monkeypatch, present=())
    folder = tmp_path / "checker"
    folder.mkdir()
    backend = ClaudeCodeBackend(AgentConfig("claude-code"), _settings(sandbox="off"))
    res = backend.run(_call_with_deny(tmp_path / "work", [folder]))
    assert not res.ok
    entry = _logged(fake_claude)[-1]
    assert entry["settings"]["permissions"]["deny"], "the settings were sent"
    settings_arg = entry["argv"][entry["argv"].index("--settings") + 1]
    assert not Path(settings_arg).exists()


def test_settings_flag_is_always_sent_with_the_allow_rules(tmp_path, fake_claude, monkeypatch):
    monkeypatch.setenv("FAKE_CLAUDE_MODE", "ok")
    _fake_which(monkeypatch, present=())
    backend = ClaudeCodeBackend(AgentConfig("claude-code"), _settings(sandbox="auto"))
    res = backend.run(_call_with_deny(tmp_path / "bare", []))
    assert res.ok, res.error
    assert _sent_settings(fake_claude) == {"permissions": {
        "allow": ["Bash", "Read", "Glob", "Grep", f"Edit(/{(tmp_path / 'bare').resolve()}/**)"],
        "deny": []}}


def test_auto_adds_the_sandbox_block_when_bwrap_and_socat_exist(tmp_path, fake_claude, monkeypatch):
    monkeypatch.setenv("FAKE_CLAUDE_MODE", "ok")
    _fake_which(monkeypatch, present=("bwrap", "socat"))
    folder = tmp_path / "checker"
    folder.mkdir()
    backend = ClaudeCodeBackend(AgentConfig("claude-code"),
                                _settings(sandbox="auto", sandbox_domains=["pypi.org"]))
    res = backend.run(_call_with_deny(tmp_path / "work", [folder]))
    assert res.ok, res.error
    sent = _sent_settings(fake_claude)
    f = str(folder.resolve())
    assert sent == {
        "permissions": {
            "allow": ["Bash", "Read", "Glob", "Grep", f"Edit(/{(tmp_path / 'work').resolve()}/**)"],
            "deny": [f"Read(/{f})", f"Edit(/{f})", f"Read(/{f}/**)", f"Edit(/{f}/**)"],
            "blockReadsOutsideWorkingDirectories": True},
        "sandbox": {
            "enabled": True,
            "autoAllowBashIfSandboxed": True,
            "allowUnsandboxedCommands": False,
            "failIfUnavailable": True,
            "filesystem": {"denyRead": [f, "/run"], "allowRead": []},
            "network": {"allowedDomains": ["pypi.org"]},
        },
    }


def test_auto_without_bwrap_sends_deny_rules_only(tmp_path, fake_claude, monkeypatch):
    monkeypatch.setenv("FAKE_CLAUDE_MODE", "ok")
    _fake_which(monkeypatch, present=("socat",))    # bwrap missing
    folder = tmp_path / "checker"
    folder.mkdir()
    backend = ClaudeCodeBackend(AgentConfig("claude-code"), _settings(sandbox="auto"))
    res = backend.run(_call_with_deny(tmp_path / "work", [folder]))
    assert res.ok, res.error
    sent = _sent_settings(fake_claude)
    assert "sandbox" not in sent and "blockReadsOutsideWorkingDirectories" not in sent["permissions"]
    assert sent["permissions"]["deny"][0].startswith("Read(//")


def test_in_the_sandbox_reading_is_an_allow_list(tmp_path, fake_claude, monkeypatch):
    """DESIGN.md §5.5 K: besides its folder an agent's shell reads only what the call names, also through a link."""
    monkeypatch.setenv("FAKE_CLAUDE_MODE", "ok")
    _fake_which(monkeypatch, present=("bwrap", "socat"))
    kit, link = tmp_path / "kit", tmp_path / "link"
    kit.mkdir()
    link.symlink_to(kit)
    backend = ClaudeCodeBackend(AgentConfig("claude-code"), _settings(sandbox="auto"))
    call = _cc_call(tmp_path / "work")
    call.read_paths = [str(kit), str(link)]
    assert backend.run(call).ok
    sent = _sent_settings(fake_claude)
    assert sent["permissions"]["blockReadsOutsideWorkingDirectories"] is True
    assert sent["sandbox"]["filesystem"] == {"denyRead": ["/run"], "allowRead": [str(kit), str(link), "/factory/bin"]}
    # a kit on a drive under /run stays readable: a denied folder would hide it for good
    call = _cc_call(tmp_path / "work2")
    call.read_paths = ["/run/media/disk/kit"]
    assert backend.run(call).ok
    assert _sent_settings(fake_claude)["sandbox"]["filesystem"]["denyRead"] == []


def test_off_never_sends_the_sandbox_block(tmp_path, fake_claude, monkeypatch):
    monkeypatch.setenv("FAKE_CLAUDE_MODE", "ok")
    _fake_which(monkeypatch, present=("bwrap", "socat"))
    backend = ClaudeCodeBackend(AgentConfig("claude-code"), _settings(sandbox="off"))
    res = backend.run(_call_with_deny(tmp_path / "off", [tmp_path / "x.sqlite"]))
    assert res.ok, res.error
    assert "sandbox" not in _sent_settings(fake_claude)


def test_required_with_missing_programs_fails_without_starting_the_cli(tmp_path, fake_claude, monkeypatch):
    monkeypatch.setenv("FAKE_CLAUDE_MODE", "ok")
    _fake_which(monkeypatch, present=("bwrap",))    # socat missing
    backend = ClaudeCodeBackend(AgentConfig("claude-code"), _settings(sandbox="required"))
    res = backend.run(_call_with_deny(tmp_path / "req", [tmp_path / "x.sqlite"]))
    assert res.ok is False
    assert res.error == "The sandbox is required but bubblewrap and socat are not installed."
    assert res.error == SANDBOX_MISSING
    assert not fake_claude.exists()                  # the fake CLI never ran: no log line was written


def test_required_with_programs_present_sends_the_sandbox(tmp_path, fake_claude, monkeypatch):
    monkeypatch.setenv("FAKE_CLAUDE_MODE", "ok")
    _fake_which(monkeypatch, present=("bwrap", "socat"))
    backend = ClaudeCodeBackend(AgentConfig("claude-code"), _settings(sandbox="required"))
    res = backend.run(_call_with_deny(tmp_path / "req-ok", [tmp_path / "x.sqlite"]))
    assert res.ok, res.error
    assert _sent_settings(fake_claude)["sandbox"]["failIfUnavailable"] is True


def test_secret_paths_join_the_deny_rules_and_the_sandbox_denial(tmp_path, fake_claude, monkeypatch, machine):
    monkeypatch.setenv("FAKE_CLAUDE_MODE", "ok")
    _fake_which(monkeypatch, present=("bwrap", "socat"))
    secret = tmp_path / ".ssh"
    secret.mkdir()
    machine.secrets = [str(secret)]
    folder = tmp_path / "checker"
    folder.mkdir()
    backend = ClaudeCodeBackend(AgentConfig("claude-code"), _settings(sandbox="auto"))
    res = backend.run(_call_with_deny(tmp_path / "work", [folder, secret]))
    assert res.ok, res.error
    sent = _sent_settings(fake_claude)
    s_abs = str(secret.resolve())
    assert f"Read(/{s_abs}/**)" in sent["permissions"]["deny"]
    assert sent["permissions"]["deny"].count(f"Read(/{s_abs})") == 1, "a path given twice is denied once"
    assert sent["sandbox"]["filesystem"]["denyRead"] == [str(folder.resolve()), s_abs, "/run"]


def test_command_backend_away_text_on_failure_is_unavailable(tmp_path):
    script = "import sys; sys.stderr.write('Error: usage limit reached for this key'); sys.exit(2)"
    cfg = AgentConfig("command", "x", "other", command=[sys.executable, "-c", script])
    res = CommandBackend(cfg, _settings()).run(_cc_call(tmp_path / "away"))
    assert res.ok is False and res.unavailable is True
    program = Path(sys.executable).name
    assert res.error == f"{program}'s usage limit is reached.", "the sentence names the program, not Claude"


def test_command_backend_plain_failure_is_not_unavailable(tmp_path):
    script = "import sys; sys.stderr.write('boom'); sys.exit(2)"
    cfg = AgentConfig("command", "x", "other", command=[sys.executable, "-c", script])
    res = CommandBackend(cfg, _settings()).run(_cc_call(tmp_path / "plain"))
    assert res.ok is False and res.unavailable is False
    assert "command exit 2" in res.error


def test_command_backend_uses_the_agent_env(tmp_path, machine):
    cfg = AgentConfig("command", "x", "other", command=[sys.executable, "-c", "import json; print(json.dumps({'a': 1}))"])
    res = CommandBackend(cfg, _settings()).run(_cc_call(tmp_path / "envc"))
    assert res.ok, res.error
    assert machine.env_seen
