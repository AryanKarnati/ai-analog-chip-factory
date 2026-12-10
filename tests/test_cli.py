"""Tests for factory/__main__.py (DESIGN.md §8.3). main() is called directly. No model calls."""
import shutil
import sys
import types
from pathlib import Path

import pytest

from factory.__main__ import main
from factory.contracts import Settings
from factory.store import Store

TASKLOOP = Path(__file__).resolve().parent.parent / "factory" / "taskloop.py"


def test_no_command_prints_help_and_fails(capsys):
    assert main([]) == 1


def test_order_then_status(runs_dir, capsys):
    assert main(["order", "--preset", "pilot", "--runs", str(runs_dir)]) == 0
    assert capsys.readouterr().out == "order-1\n"

    assert main(["status", "order-1", "--runs", str(runs_dir)]) == 0
    out = capsys.readouterr().out
    assert "order-1" in out
    assert "running" in out
    assert "ready 7" in out
    assert "Last events:" in out


def test_status_of_unknown_order(runs_dir, capsys):
    assert main(["status", "order-42", "--runs", str(runs_dir)]) == 1
    assert "order-42" in capsys.readouterr().err


def test_sign_refusal_has_a_sentence(runs_dir, capsys):
    main(["order", "--preset", "pilot", "--runs", str(runs_dir)])
    capsys.readouterr()
    assert main(["sign", "order-1", "trace-ops", "--as", "Ana", "--runs", str(runs_dir)]) == 1
    err = capsys.readouterr().err
    assert "not a person task" in err


def test_sign_unknown_task(runs_dir, capsys):
    main(["order", "--preset", "pilot", "--runs", str(runs_dir)])
    capsys.readouterr()
    assert main(["sign", "order-1", "no-such-task", "--as", "Ana", "--runs", str(runs_dir)]) == 1
    assert "no-such-task" in capsys.readouterr().err


def test_foundry_with_nothing_waiting(runs_dir, capsys):
    main(["order", "--preset", "pilot", "--runs", str(runs_dir)])
    capsys.readouterr()
    assert main(["foundry", "order-1", "--accept", "--report", "fine", "--runs", str(runs_dir)]) == 1
    assert "Nothing is waiting for the foundry." in capsys.readouterr().err


def test_foundry_needs_accept_or_reject(runs_dir):
    with pytest.raises(SystemExit):
        main(["foundry", "order-1", "--report", "x", "--runs", str(runs_dir)])


def test_order_live_applies_the_live_settings_to_that_order_only(runs_dir, capsys):
    assert main(["order", "--preset", "pilot", "--live", "--runs", str(runs_dir)]) == 0
    live_id = capsys.readouterr().out.strip()
    assert main(["order", "--preset", "pilot", "--runs", str(runs_dir)]) == 0
    plain_id = capsys.readouterr().out.strip()

    store = Store(runs_dir / "factory.sqlite")
    try:
        assert store.get_order(live_id)["settings"]["maker"]["type"] == "claude-code"
        assert store.get_order(plain_id)["settings"]["maker"]["type"] == "dryrun"
        assert store.get_settings()["maker"]["type"] == "dryrun"
    finally:
        store.close()


def test_doctor_without_ping(runs_dir, capsys):
    assert main(["doctor", "--runs", str(runs_dir)]) == 0
    out = capsys.readouterr().out
    assert "programs:" in out and "pdks:" in out
    assert "P5" in out


@pytest.mark.skipif(TASKLOOP.exists(), reason="factory/taskloop.py exists, so run really runs")
def test_run_says_so_when_there_is_no_task_loop(runs_dir, capsys):
    main(["order", "--preset", "pilot", "--runs", str(runs_dir)])
    capsys.readouterr()
    assert main(["run", "order-1", "--timeout", "5", "--runs", str(runs_dir)]) == 1
    assert "task loop" in capsys.readouterr().err


@pytest.mark.skipif(not TASKLOOP.exists(), reason="factory/taskloop.py is not written yet")
def test_run_auto_sign_finishes_a_dryrun_order(runs_dir, capsys):
    store = Store(runs_dir / "factory.sqlite")
    store.put_settings(Settings(dryrun_speed=0.001).to_dict())
    store.close()
    assert main(["order", "--preset", "pilot", "--runs", str(runs_dir)]) == 0
    capsys.readouterr()
    assert main(["run", "order-1", "--auto-sign", "--timeout", "60", "--runs", str(runs_dir)]) == 0
    out = capsys.readouterr().out
    assert "finish" in out or "finished" in out


def _which_with(monkeypatch, present):
    """shutil.which that finds bwrap and socat only when named in `present`; everything else is the real lookup."""
    real = shutil.which

    def which(name, *a, **k):
        if name in ("bwrap", "socat"):
            return f"/usr/bin/{name}" if name in present else None
        return real(name, *a, **k)

    monkeypatch.setattr(shutil, "which", which)


def test_doctor_says_the_sandbox_is_available(runs_dir, capsys, monkeypatch):
    _which_with(monkeypatch, present=("bwrap", "socat"))
    assert main(["doctor", "--runs", str(runs_dir)]) == 0
    out = capsys.readouterr().out.splitlines()
    assert "sandbox: available (bubblewrap and socat found)" in out
    assert "sandbox setting: auto" in out
    assert not any(line.startswith("sandbox:") and "missing" in line for line in out)


def test_doctor_says_the_sandbox_is_missing_and_how_to_install_it(runs_dir, capsys, monkeypatch):
    _which_with(monkeypatch, present=("socat",))
    assert main(["doctor", "--runs", str(runs_dir)]) == 0
    out = capsys.readouterr().out.splitlines()
    assert ("sandbox: missing. Live agents' shell commands are not isolated. "
            "Install with: sudo apt install bubblewrap socat") in out


def test_doctor_prints_the_current_sandbox_setting(runs_dir, capsys, monkeypatch):
    from factory.blueprint import Blueprint
    from factory.engine import Engine
    from factory.store import Store

    _which_with(monkeypatch, present=())
    store = Store(runs_dir / "factory.sqlite")
    engine = Engine(store, Blueprint.load(), runs_dir)
    engine.update_settings(Settings.from_dict({**engine.settings.to_dict(), "sandbox": "off"}))
    store.close()
    assert main(["doctor", "--runs", str(runs_dir)]) == 0
    assert "sandbox setting: off" in capsys.readouterr().out.splitlines()


def test_run_recovers_leases_before_it_looks_at_the_order(runs_dir, capsys, monkeypatch):
    calls = []
    fake = types.ModuleType("factory.taskloop")
    fake.TaskLoop = lambda engine, tools, root: object()
    monkeypatch.setitem(sys.modules, "factory.taskloop", fake)
    monkeypatch.setattr("factory.engine.Engine.recover", lambda self: calls.append("recover") or 0, raising=False)
    assert main(["run", "order-404", "--runs", str(runs_dir)]) == 1
    assert calls == ["recover"]
    assert "There is no order named order-404." in capsys.readouterr().err


def test_cli_registry_resolves_maker_built_tools_under_the_runs_folder(tmp_path):
    """Every subcommand opens the registry through _open, which must pass the --runs root (not the default)."""
    from factory.__main__ import _open

    runs = tmp_path / "runs-here"
    assert main(["order", "--preset", "pilot", "--runs", str(runs)]) == 0
    store, engine, tools, root = _open(str(runs))
    try:
        assert root == runs
        name = next(n for n in tools.names() if not tools.is_ruler(n))
        built = runs / "order-1" / "built" / "tool.py"
        built.parent.mkdir(parents=True)
        built.write_text("print('built by a maker')\n", encoding="utf-8")
        store.put_entry("order-1", "tools", name, {"name": name, "path": "built/tool.py"}, author="test")
        out = tools.materialize("order-1", store, tmp_path / "dest", [name])
        assert out["index"][name]["status"] == "ready"
        assert out["index"][name]["path"] == str(built)
    finally:
        store.close()
