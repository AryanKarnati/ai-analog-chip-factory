"""Tests for factory/machine.py (DESIGN.md §7.4). No network, no model calls."""
import subprocess
import sys
from types import SimpleNamespace

import pytest

from factory import contracts, machine
from factory.contracts import AgentConfig, Settings


@pytest.fixture
def lab_dirs(tmp_path, monkeypatch):
    """Point the lab, tools and models folders at a temp repo; no bin folders yet."""
    lab, tools, models = tmp_path / ".lab", tmp_path / ".tools", tmp_path / "models"
    monkeypatch.setattr(contracts, "LAB_DIR", lab)
    monkeypatch.setattr(contracts, "TOOLS_DIR", tools)
    monkeypatch.setattr(contracts, "MODELS_DIR", models)
    monkeypatch.setattr(machine, "_lab_cache", {})
    monkeypatch.setattr(machine, "_sandbox_cache", {})
    return SimpleNamespace(lab=lab, tools=tools, models=models)


def test_search_path_puts_the_lab_and_tools_first_when_they_exist(lab_dirs, monkeypatch):
    monkeypatch.setenv("PATH", "/usr/bin:/bin")
    assert machine.search_path() == "/usr/bin:/bin"
    (lab_dirs.lab / "bin").mkdir(parents=True)
    (lab_dirs.tools / "bin").mkdir(parents=True)
    assert machine.search_path().split(":")[:2] == [str(lab_dirs.lab / "bin"), str(lab_dirs.tools / "bin")]


def test_lab_python_prefers_factory_python_then_the_lab(lab_dirs, monkeypatch):
    monkeypatch.delenv("FACTORY_PYTHON", raising=False)
    assert machine.lab_python() == sys.executable
    (lab_dirs.lab / "bin").mkdir(parents=True)
    (lab_dirs.lab / "bin" / "python").write_text("", encoding="utf-8")
    assert machine.lab_python() == str(lab_dirs.lab / "bin" / "python")
    monkeypatch.setenv("FACTORY_PYTHON", "/opt/py")
    assert machine.lab_python() == "/opt/py"


def test_lab_packages_reads_versions_without_importing_them(lab_dirs, monkeypatch):
    monkeypatch.setenv("FACTORY_PYTHON", sys.executable)
    pk = machine.lab_packages()
    assert set(pk) == set(machine.LAB_PACKAGES)
    assert pk["numpy"] is None or isinstance(pk["numpy"], str)


def test_lab_packages_cached_per_python_and_mtime(lab_dirs, monkeypatch):
    monkeypatch.setenv("FACTORY_PYTHON", sys.executable)
    calls = []
    real = subprocess.run

    def counting(*a, **k):
        calls.append(a)
        return real(*a, **k)

    monkeypatch.setattr(machine.subprocess, "run", counting)
    machine.lab_packages()
    machine.lab_packages()
    assert len(calls) == 1


def test_lab_packages_all_missing_when_the_python_fails(lab_dirs, monkeypatch):
    monkeypatch.setenv("FACTORY_PYTHON", "/no/such/python")
    assert machine.lab_packages() == {n: None for n in machine.LAB_PACKAGES}


def test_agent_env_drops_secrets_but_keeps_claude_and_anthropic(lab_dirs, monkeypatch):
    monkeypatch.setenv("GITHUB_TOKEN", "x")
    monkeypatch.setenv("MY_SECRET", "x")
    monkeypatch.setenv("DB_PASSWORD", "x")
    monkeypatch.setenv("OPENAI_API_KEY", "x")
    monkeypatch.setenv("APIKEY", "x")
    monkeypatch.setenv("SOME_PAT", "x")
    monkeypatch.setenv("ANTHROPIC_API_KEY", "keep")
    monkeypatch.setenv("CLAUDE_CODE_OAUTH_TOKEN", "keep")
    monkeypatch.setenv("HOME_DIR", "keep")
    env = machine.agent_env()
    for name in ("GITHUB_TOKEN", "MY_SECRET", "DB_PASSWORD", "OPENAI_API_KEY", "APIKEY", "SOME_PAT"):
        assert name not in env
    assert env["ANTHROPIC_API_KEY"] == "keep"
    assert env["CLAUDE_CODE_OAUTH_TOKEN"] == "keep"
    assert env["HOME_DIR"] == "keep"
    assert env["HF_HUB_OFFLINE"] == "1" and env["TRANSFORMERS_OFFLINE"] == "1"
    assert env["MPLBACKEND"] == "Agg" and env["PYTHONDONTWRITEBYTECODE"] == "1"
    assert env["PATH"] == machine.search_path()


def test_secret_paths_lists_only_existing_ones_under_home(tmp_path, monkeypatch):
    monkeypatch.setenv("HOME", str(tmp_path))
    (tmp_path / ".ssh").mkdir()
    (tmp_path / ".config" / "gh").mkdir(parents=True)
    (tmp_path / ".claude.json").write_text("{}", encoding="utf-8")
    got = machine.secret_paths()
    assert str(tmp_path / ".ssh") in got
    assert str(tmp_path / ".config" / "gh") in got
    assert str(tmp_path / ".claude.json") in got
    assert str(tmp_path / ".aws") not in got
    assert all(p.startswith(str(tmp_path)) for p in got)


def test_model_folder_and_find_model(lab_dirs, tmp_path):
    assert machine.model_folder("meta-llama/Llama-3.1-8B") == lab_dirs.models / "meta-llama__Llama-3.1-8B"
    assert machine.find_model({"model": "x/y"}) is None
    own = machine.model_folder("x/y")
    own.mkdir(parents=True)
    assert machine.find_model({"model": "x/y"}) == str(own)
    given = tmp_path / "weights"
    given.mkdir()
    assert machine.find_model({"model": "x/y", "model_path": str(given)}) == str(given)
    assert machine.find_model({"model": "x/y", "model_path": str(tmp_path / "nope")}) == str(own)


def test_sandbox_needs_bwrap_and_socat(lab_dirs, monkeypatch):
    monkeypatch.setattr(machine, "which", lambda name: None)
    assert machine.sandbox_available() is False


def test_sandbox_checks_a_real_start_once_per_bwrap(lab_dirs, monkeypatch):
    monkeypatch.setattr(machine, "which", lambda name: f"/fake/{name}")
    calls = []

    def fake_run(argv, **k):
        calls.append(argv)
        return SimpleNamespace(returncode=0)

    monkeypatch.setattr(machine.subprocess, "run", fake_run)
    assert machine.sandbox_available() is True
    assert machine.sandbox_available() is True
    assert len(calls) == 1
    assert calls[0][0] == "/fake/bwrap" and "--unshare-net" in calls[0]


def test_sandbox_false_when_bwrap_does_not_start(lab_dirs, monkeypatch):
    monkeypatch.setattr(machine, "which", lambda name: f"/fake/{name}")

    def broken(argv, **k):
        raise OSError("no such file")

    monkeypatch.setattr(machine.subprocess, "run", broken)
    assert machine.sandbox_available() is False


def test_facts_has_the_keys_the_prompts_use(lab_dirs, monkeypatch):
    monkeypatch.setattr(machine, "sandbox_available", lambda: False)
    monkeypatch.setattr(machine, "lab_packages", lambda: {n: None for n in machine.LAB_PACKAGES})
    f = machine.facts()
    assert set(f) == {"python", "packages", "programs", "pdks", "cpus", "memory_gb", "sandbox"}
    assert set(f["programs"]) == set(machine.PROGRAMS)
    assert f["sandbox"] is False


def _live_settings(**changes):
    d = Settings().to_dict()
    d.update(maker=AgentConfig("claude-code", "opus", "anthropic").__dict__,
             checker=AgentConfig("claude-code", "sonnet", "openai").__dict__)
    d.update(changes)
    return Settings.from_dict(d)


def test_preflight_is_empty_for_the_dry_run(lab_dirs):
    assert machine.preflight(Settings()) == []


def test_preflight_lists_each_check_with_why_and_fix(lab_dirs, monkeypatch):
    monkeypatch.setattr(machine, "sandbox_available", lambda: False)
    monkeypatch.setattr(machine, "lab_packages", lambda: {n: None for n in machine.LAB_PACKAGES})
    monkeypatch.setattr(machine, "which", lambda name: None)
    monkeypatch.setattr(machine, "_pdks", lambda: {"sky130A": None, "ihp-sg13g2": None, "PDK_ROOT": None})
    items = machine.preflight(_live_settings(), form={"model": "x/y"})
    ids = [i["id"] for i in items]
    assert ids == ["claude", "sandbox", "lab", "model", "spice", "layout", "kit", "p5"]
    for item in items:
        assert item["why"] and item["fix"] and set(item) == {"id", "ok", "name", "why", "fix"}
    by_id = {i["id"]: i for i in items}
    assert by_id["sandbox"]["ok"] is False and by_id["lab"]["ok"] is False
    assert by_id["p5"]["ok"] is True           # families differ: anthropic and openai
    assert by_id["lab"]["fix"] == ".venv/bin/python -m factory setup --lab"


def test_preflight_sandbox_off_is_ok_but_says_commands_are_not_isolated(lab_dirs, monkeypatch):
    monkeypatch.setattr(machine, "sandbox_available", lambda: False)
    monkeypatch.setattr(machine, "lab_packages", lambda: {n: "1" for n in machine.LAB_PACKAGES})
    monkeypatch.setattr(machine, "which", lambda name: "/bin/x")
    monkeypatch.setattr(machine, "_pdks", lambda: {"ihp-sg13g2": "/pdk"})
    items = {i["id"]: i for i in machine.preflight(_live_settings(sandbox="off"))}
    assert items["sandbox"]["ok"] is True
    assert "not isolated" in items["sandbox"]["why"]
    assert "claude" in items and "model" not in items


def test_preflight_never_raises(lab_dirs, monkeypatch):
    def boom(*a, **k):
        raise RuntimeError("broken")

    monkeypatch.setattr(machine, "sandbox_available", boom)
    items = machine.preflight(_live_settings())
    assert items and items[-1]["ok"] is False


def test_test_env_has_no_agent_login(monkeypatch):
    monkeypatch.setenv("ANTHROPIC_API_KEY", "a")
    monkeypatch.setenv("CLAUDE_CODE_OAUTH_TOKEN", "b")
    monkeypatch.setenv("GITHUB_TOKEN", "c")
    assert {"ANTHROPIC_API_KEY", "CLAUDE_CODE_OAUTH_TOKEN"} <= set(machine.agent_env())
    assert not {"ANTHROPIC_API_KEY", "CLAUDE_CODE_OAUTH_TOKEN", "GITHUB_TOKEN"} & set(machine.test_env())


def test_jail_hides_private_files_and_binds_the_root_last(tmp_path, monkeypatch):
    home, root, runs = tmp_path / "home", tmp_path / "runs" / "t", tmp_path / "runs"
    for d in (home / ".ssh", home / ".claude" / "projects", root):
        d.mkdir(parents=True)
    (home / ".claude.json").write_text("{}", encoding="utf-8")
    monkeypatch.setattr(machine.Path, "home", classmethod(lambda cls: home))
    argv = machine.jail(root, [runs, tmp_path / "gone"])
    pairs = list(zip(argv, argv[1:]))
    for hidden in (home / ".ssh", home / ".claude", runs):
        assert ("--tmpfs", str(hidden)) in pairs
    assert str(home / ".claude" / "projects") not in argv          # its whole folder is hidden already
    assert argv[argv.index(str(home / ".claude.json")) - 2:][:2] == ["--ro-bind", "/dev/null"]
    assert str(tmp_path / "gone") not in argv
    assert argv[-5:] == ["--bind", str(root), str(root), "--chdir", str(root)]
    assert argv.index("--bind") > argv.index(str(runs))
