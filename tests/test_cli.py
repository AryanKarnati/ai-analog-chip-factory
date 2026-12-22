"""Tests for factory/__main__.py (DESIGN.md §8.3). main() is called directly. No model calls."""
import shutil
import sys
import types
from pathlib import Path

import pytest

from factory.__main__ import main
from factory.blueprint import Blueprint
from factory.contracts import Settings
from factory.engine import Engine
from factory.store import Store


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


def test_sign_shows_each_covered_task_and_passes_those_versions(runs_dir, capsys, monkeypatch):
    from factory.engine import Engine
    main(["order", "--preset", "pilot", "--runs", str(runs_dir)])
    capsys.readouterr()
    shown = [{"task": "survey-prior", "name": "Survey prior", "version": 3, "decisions": 2, "summary": "", "numbers": [],
              "files": [{"name": "a.csv", "sha256": "x"}, {"name": "b.csv", "sha256": "y"}]}]
    passed = []
    monkeypatch.setattr(Engine, "covers", lambda self, order, task: shown)
    monkeypatch.setattr(Engine, "sign", lambda self, order, task, signer, note="", *seen: passed.append(seen))
    assert main(["sign", "order-1", "sign-access", "--as", "Ana", "--runs", str(runs_dir)]) == 0
    out = capsys.readouterr().out
    assert out.splitlines()[0] == "Survey prior: version 3, 2 files"
    assert passed == [({"survey-prior": 3}, {"survey-prior": 2})]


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


def test_run_auto_sign_finishes_a_dryrun_order(runs_dir, capsys):
    store = Store(runs_dir / "factory.sqlite")
    store.put_settings(Settings(dryrun_speed=0.001, approaches=1).to_dict())
    store.close()
    assert main(["order", "--preset", "pilot", "--runs", str(runs_dir)]) == 0
    capsys.readouterr()
    assert main(["run", "order-1", "--auto-sign", "--timeout", "200", "--runs", str(runs_dir)]) == 0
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
    from factory import machine

    monkeypatch.setattr(machine, "sandbox_available", lambda: True)
    assert main(["doctor", "--runs", str(runs_dir)]) == 0
    out = capsys.readouterr().out.splitlines()
    assert "sandbox: available (bubblewrap and socat start)" in out
    assert "sandbox setting: auto" in out
    assert not any(line.startswith("sandbox:") and "missing" in line for line in out)


def test_doctor_says_the_sandbox_is_missing_and_how_to_install_it(runs_dir, capsys, monkeypatch):
    _which_with(monkeypatch, present=("socat",))
    assert main(["doctor", "--runs", str(runs_dir)]) == 0
    out = capsys.readouterr().out.splitlines()
    assert ("sandbox: missing. Live agents' shell commands are not isolated. "
            "Install with: .venv/bin/python -m factory setup --sandbox (or: sudo apt install bubblewrap socat)") in out


def test_doctor_says_when_the_sandbox_is_there_but_cannot_start(runs_dir, capsys, monkeypatch):
    from factory import machine

    _which_with(monkeypatch, present=("bwrap", "socat"))
    monkeypatch.setattr(machine, "sandbox_available", lambda: False)
    assert main(["doctor", "--runs", str(runs_dir)]) == 0
    assert "sandbox: found, but bubblewrap can't start here" in capsys.readouterr().out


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


def test_doctor_lists_the_live_checks_with_fixes(runs_dir, capsys, monkeypatch):
    from factory import machine

    monkeypatch.setattr(machine, "sandbox_available", lambda: False)
    monkeypatch.setattr(machine, "lab_packages", lambda: {n: None for n in machine.LAB_PACKAGES})
    assert main(["doctor", "--runs", str(runs_dir)]) == 0
    out = capsys.readouterr().out.splitlines()
    i = out.index("Ready for live orders:")
    rest = out[i + 1:]
    assert any(line.strip().startswith("NO  Lab Python") for line in rest)
    assert any("fix: .venv/bin/python -m factory setup --lab" in line for line in rest)


def test_order_takes_a_name_and_a_model_folder(runs_dir, capsys, tmp_path):
    folder = tmp_path / "weights"
    folder.mkdir()
    assert main(["order", "--preset", "pilot", "--name", "Mine", "--model-path", str(folder),
                 "--runs", str(runs_dir)]) == 0
    oid = capsys.readouterr().out.strip()
    store = Store(runs_dir / "factory.sqlite")
    try:
        o = store.get_order(oid)
        assert o["name"] == "Mine"
        assert o["form"]["model_path"] == str(folder)
    finally:
        store.close()


def test_order_with_a_missing_model_folder_says_so(runs_dir, capsys, tmp_path):
    assert main(["order", "--preset", "pilot", "--model-path", str(tmp_path / "nope"),
                 "--runs", str(runs_dir)]) == 1
    assert f"There is no folder at {tmp_path / 'nope'}." in capsys.readouterr().err


def test_serve_on_all_addresses_warns_and_passes_the_allowed_hosts(monkeypatch, capsys):
    import factory.server as server
    import uvicorn

    seen = {}
    monkeypatch.setattr(server, "create_app", lambda **kw: seen.update(kw) or object())
    monkeypatch.setattr(uvicorn, "run", lambda *a, **k: None)
    assert main(["serve", "--host", "0.0.0.0", "--allow-host", "box.local", "--allow-host", "10.0.0.5"]) == 0
    out = capsys.readouterr().out
    assert "Anyone who can reach this address can use the factory: it has no login." in out
    assert seen["allowed_hosts"] == ("0.0.0.0", "box.local", "10.0.0.5")


def test_serve_on_loopback_passes_no_allowed_hosts(monkeypatch, capsys):
    import factory.server as server
    import uvicorn

    seen = {}
    monkeypatch.setattr(server, "create_app", lambda **kw: seen.update(kw) or object())
    monkeypatch.setattr(uvicorn, "run", lambda *a, **k: None)
    assert main(["serve"]) == 0
    assert "allowed_hosts" not in seen
    assert "no login" not in capsys.readouterr().out


def test_allow_host_needs_all_addresses(capsys):
    assert main(["serve", "--allow-host", "box.local"]) == 1
    assert "--host 0.0.0.0" in capsys.readouterr().err


def test_run_prints_a_hold_once(runs_dir, capsys, monkeypatch):
    fake = types.ModuleType("factory.taskloop")
    fake.TaskLoop = lambda engine, tools, root: object()
    monkeypatch.setitem(sys.modules, "factory.taskloop", fake)

    class Idle:
        def __init__(self, *a, **k):
            pass

        def start(self):
            pass

        def stop(self, timeout=None):
            pass

    import factory.loops as loops
    monkeypatch.setattr(loops, "LoopPool", Idle)
    monkeypatch.setattr(loops, "Supervisor", Idle)
    snaps = [{"events": [], "finished": False, "waiting": [],
              "hold": {"reason": "The usage limit is reached.", "until": 1}},
             {"events": [], "finished": False, "waiting": [],
              "hold": {"reason": "The usage limit is reached.", "until": 1}},
             {"events": [], "finished": True, "waiting": [], "finish_text": "Finished."}]
    monkeypatch.setattr("factory.engine.Engine.snapshot", lambda self, oid, after_event=0: snaps.pop(0))
    assert main(["order", "--preset", "pilot", "--runs", str(runs_dir)]) == 0
    capsys.readouterr()
    assert main(["run", "order-1", "--runs", str(runs_dir)]) == 0
    out = capsys.readouterr().out
    assert out.count("Waiting: The usage limit is reached.") == 1


def test_run_of_a_live_order_prints_what_is_not_ready(runs_dir, capsys, monkeypatch):
    from factory import machine

    monkeypatch.setattr(machine, "sandbox_available", lambda: True)
    fake = types.ModuleType("factory.taskloop")
    fake.TaskLoop = lambda engine, tools, root: object()
    monkeypatch.setitem(sys.modules, "factory.taskloop", fake)

    class Idle:
        def __init__(self, *a, **k):
            pass

        def start(self):
            pass

        def stop(self, timeout=None):
            pass

    import factory.loops as loops
    monkeypatch.setattr(loops, "LoopPool", Idle)
    monkeypatch.setattr(loops, "Supervisor", Idle)
    monkeypatch.setattr("factory.engine.Engine.snapshot",
                        lambda self, oid, after_event=0: {"events": [], "finished": True, "waiting": [],
                                                          "finish_text": "Finished."})
    assert main(["order", "--preset", "pilot", "--live", "--runs", str(runs_dir)]) == 0
    capsys.readouterr()
    assert main(["run", "order-1", "--runs", str(runs_dir)]) == 1      # no --yes: nothing starts
    out = capsys.readouterr()
    assert "Not ready: Checker from another family." in out.out
    assert "Loops working at once: 3. Approaches each try makes: 1." in out.out
    assert "Each task run may spend $5.00. The whole order may spend $50.00." in out.out
    assert "The blueprint's factory runs 10 loops with several approaches at once." in out.out
    assert "--anyway" in out.err                                          # a check is not ready
    assert main(["run", "order-1", "--yes", "--runs", str(runs_dir)]) == 1   # --yes alone does not start it
    assert "--anyway" in capsys.readouterr().err
    assert main(["run", "order-1", "--yes", "--anyway", "--runs", str(runs_dir)]) == 0
    assert "Finished." in capsys.readouterr().out


def test_setup_defaults_to_sandbox_and_lab(monkeypatch):
    from factory import setup as factory_setup

    seen = []
    monkeypatch.setattr(factory_setup, "run_setup", lambda sandbox, lab, model, **k: seen.append((sandbox, lab, model)) or 0)
    assert main(["setup"]) == 0
    assert main(["setup", "--model", "x/y"]) == 0
    assert main(["setup", "--lab"]) == 0
    assert seen == [(True, True, None), (False, False, "x/y"), (False, True, None)]


def test_presets_model_path_and_give_up_string(tmp_path):
    from factory import presets

    assert presets.order_form({"preset": "pilot"})["model_path"] is None
    f = presets.order_form({"preset": "pilot", "model_path": f"  {tmp_path}  ", "give_up_first": "tokens/s, notes"})
    assert f["model_path"] == str(tmp_path)
    assert f["give_up_first"] == ["tokens/s", "notes"]
    with pytest.raises(ValueError, match="There is no folder at"):
        presets.order_form({"preset": "pilot", "model_path": str(tmp_path / "missing")})


def _fake_loops(monkeypatch, snapshot):
    """The loop pool and supervisor do nothing, and the order's snapshot is `snapshot` (a dict or a function)."""
    fake = types.ModuleType("factory.taskloop")
    fake.TaskLoop = lambda engine, tools, root: object()
    monkeypatch.setitem(sys.modules, "factory.taskloop", fake)

    class Idle:
        def __init__(self, *a, **k):
            pass

        def start(self):
            pass

        def stop(self, timeout=None):
            pass

    import factory.loops as loops
    monkeypatch.setattr(loops, "LoopPool", Idle)
    monkeypatch.setattr(loops, "Supervisor", Idle)
    monkeypatch.setattr("factory.engine.Engine.snapshot", lambda self, oid, after_event=0: snapshot)


def test_run_of_a_live_order_with_auto_sign_is_refused(runs_dir, capsys):
    main(["order", "--preset", "pilot", "--live", "--runs", str(runs_dir)])
    capsys.readouterr()
    assert main(["run", "order-1", "--auto-sign", "--yes", "--runs", str(runs_dir)]) == 1
    assert "A person signs a live order: python -m factory sign order-1 TASK --as NAME" in capsys.readouterr().err


def test_run_prints_the_finish_text_at_the_end(runs_dir, capsys, monkeypatch):
    _fake_loops(monkeypatch, {"events": [], "finished": True, "waiting": [],
                              "finish_text": "The foundry accepted the files. Nothing more is made."})
    main(["order", "--preset", "pilot", "--runs", str(runs_dir)])
    capsys.readouterr()
    assert main(["run", "order-1", "--runs", str(runs_dir)]) == 0
    assert capsys.readouterr().out.rstrip().endswith("The foundry accepted the files. Nothing more is made.")


def test_run_checks_this_computer_once_when_a_paused_order_starts(runs_dir, capsys, monkeypatch):
    from factory import machine

    calls = []
    monkeypatch.setattr(Engine, "check_machine", lambda self, oid, versions: calls.append((oid, versions)) or [])
    monkeypatch.setattr(machine, "versions", lambda: {"ngspice": "42"})
    _fake_loops(monkeypatch, {"events": [], "finished": True, "waiting": [], "finish_text": "Finished."})
    main(["order", "--preset", "pilot", "--runs", str(runs_dir)])
    store = Store(runs_dir / "factory.sqlite")
    Engine(store, Blueprint.load(), runs_dir).set_order_status("order-1", "paused")
    store.close()
    capsys.readouterr()
    assert main(["run", "order-1", "--runs", str(runs_dir)]) == 0
    assert calls == [("order-1", {"ngspice": "42"})]


def test_a_failing_machine_check_never_stops_the_run(runs_dir, capsys, monkeypatch):
    def broken(self, oid, versions):
        raise RuntimeError("the tools could not be read")
    monkeypatch.setattr(Engine, "check_machine", broken)
    _fake_loops(monkeypatch, {"events": [], "finished": True, "waiting": [], "finish_text": "Finished."})
    main(["order", "--preset", "pilot", "--runs", str(runs_dir)])
    store = Store(runs_dir / "factory.sqlite")
    Engine(store, Blueprint.load(), runs_dir).set_order_status("order-1", "paused")
    store.close()
    capsys.readouterr()
    assert main(["run", "order-1", "--runs", str(runs_dir)]) == 0


def test_change_sets_fields_and_refuses_unknown_ones(runs_dir, capsys):
    main(["order", "--preset", "pilot", "--runs", str(runs_dir)])
    capsys.readouterr()
    assert main(["change", "order-1", "--set", "targets.tokens_per_s=10000", "--set", "budget_usd=5000",
                 "--runs", str(runs_dir)]) == 0
    out = capsys.readouterr().out
    assert out.startswith("Changed: ") and "budget_usd" in out
    store = Store(runs_dir / "factory.sqlite")
    form = store.get_order("order-1")["form"]
    store.close()
    assert form["targets"]["tokens_per_s"] == 10000 and form["budget_usd"] == 5000

    assert main(["change", "order-1", "--set", "nope=1", "--runs", str(runs_dir)]) == 1
    assert "There is no field named nope in an order." in capsys.readouterr().err
    assert main(["change", "order-1", "--set", "targets.nope=1", "--runs", str(runs_dir)]) == 1
    assert main(["change", "order-1", "--set", "budget_usd", "--runs", str(runs_dir)]) == 1
    assert "FIELD=VALUE" in capsys.readouterr().err
    assert main(["change", "order-42", "--set", "budget_usd=1", "--runs", str(runs_dir)]) == 1


def test_foundry_checksums_and_no_checksums_reach_the_engine(runs_dir, capsys, monkeypatch, tmp_path):
    from factory.contracts import FOUNDRY_LEASE, Status

    seen = []
    monkeypatch.setattr(Engine, "foundry_result",
                        lambda self, oid, tid, accepted, report, checksums=None, none_shown=False:
                        seen.append((tid, accepted, checksums, none_shown)))
    main(["order", "--preset", "pilot", "--runs", str(runs_dir)])
    capsys.readouterr()
    waiting = types.SimpleNamespace(task_id="finish-gdsii", status=Status.ACTIVE, lease=FOUNDRY_LEASE)
    monkeypatch.setattr(Store, "list_states", lambda self, oid: [waiting])
    sums = tmp_path / "sums.txt"
    sums.write_text("ab12\ncd34\n", encoding="utf-8")
    assert main(["foundry", "order-1", "--accept", "--checksums", str(sums), "--runs", str(runs_dir)]) == 0
    assert main(["foundry", "order-1", "--accept", "--no-checksums", "--runs", str(runs_dir)]) == 0
    assert seen == [("finish-gdsii", True, "ab12\ncd34\n", False), ("finish-gdsii", True, None, True)]
    assert main(["foundry", "order-1", "--accept", "--checksums", str(tmp_path / "none.txt"),
                 "--runs", str(runs_dir)]) == 1
    assert "There is no readable checksums file" in capsys.readouterr().err
    with pytest.raises(SystemExit):
        main(["foundry", "order-1", "--accept", "--checksums", str(sums), "--no-checksums", "--runs", str(runs_dir)])


def _post_one(eng, oid: str, folder: Path) -> str:
    """A maker posts one task with a file whose name needs care in a path."""
    tid = eng.claim(oid, "loop-01")
    (folder / "outputs").mkdir(parents=True)
    (folder / "outputs" / "top cell #1.gds").write_bytes(b"GDS")
    number = {"name": "ops", "value": 42, "unit": "ops", "page": eng.home_page(oid, tid)}
    answer = {"summary": "<b>made</b>", "numbers": [number], "library": [], "requests": [], "tools": [], "journal": [],
              "artifacts": ["outputs/top cell #1.gds"], "decision_needed": None}
    if "seal-tests" in eng.task_def(oid, tid).tools:
        (folder / "items.json").write_text('["one", "two"]', encoding="utf-8")
        answer["seal"] = [{"file": "items.json"}]
    eng.post(oid, tid, "loop-01", None, answer, dict(eng.state(oid, tid).claim_inputs), folder)
    return tid


def test_show_lists_done_tasks_and_one_task_with_its_files(runs_dir, capsys, tmp_path):
    main(["order", "--preset", "pilot", "--runs", str(runs_dir)])
    capsys.readouterr()
    assert main(["show", "order-1", "--runs", str(runs_dir)]) == 0
    assert capsys.readouterr().out == "No task is done yet.\n"
    assert main(["show", "order-1", "no-such-task", "--runs", str(runs_dir)]) == 1
    assert "There is no task named no-such-task" in capsys.readouterr().err

    store = Store(runs_dir / "factory.sqlite")
    eng = Engine(store, Blueprint.load(), runs_dir)
    tid = _post_one(eng, "order-1", tmp_path / "maker")
    store.close()
    assert main(["show", "order-1", "--runs", str(runs_dir)]) == 0
    listed = capsys.readouterr().out
    assert tid in listed and "<b>made</b>" in listed
    assert main(["show", "order-1", tid, "--runs", str(runs_dir)]) == 0
    out = capsys.readouterr().out.splitlines()
    assert out[0].endswith(f"({tid}): done") and out[1] == "Summary: <b>made</b>"
    assert any(line.startswith("  ops = 42 ops (rung ") for line in out)
    paths = [Path(line.strip()) for line in out if line.startswith("  /")]
    assert len(paths) == 1 and paths[0].is_file() and paths[0].name == "top cell #1.gds"


def test_a_live_order_whose_checks_are_all_ready_still_waits_for_yes(runs_dir, capsys, monkeypatch):
    from factory import machine

    monkeypatch.setattr(machine, "preflight",
                        lambda settings, form=None: [{"ok": True, "name": "Lab Python", "why": "", "fix": ""}])
    _fake_loops(monkeypatch, {"events": [], "finished": True, "waiting": [], "finish_text": "Finished."})
    assert main(["order", "--preset", "pilot", "--live", "--runs", str(runs_dir)]) == 0
    capsys.readouterr()
    store = Store(runs_dir / "factory.sqlite")
    before = store.get_order("order-1")["status"]
    store.close()
    assert main(["run", "order-1", "--runs", str(runs_dir)]) == 1
    assert "Give --yes to start." in capsys.readouterr().err
    store = Store(runs_dir / "factory.sqlite")
    assert store.get_order("order-1")["status"] == before
    store.close()


@pytest.mark.parametrize("field, value, said", [
    ("budget_usd", "lots", "budget_usd must be a number above 0."),
    ("targets.tokens_per_s", "0", "targets.tokens_per_s must be a number above 0."),
    ("targets.context_len", "1.5", "targets.context_len must be a whole number above 0."),
    ("targets.accuracy_floor", "2", "targets.accuracy_floor must be a number above 0 and at most 1."),
    ("targets.users_per_chip", "true", "targets.users_per_chip must be a whole number above 0.")])
def test_change_refuses_what_is_no_number(runs_dir, capsys, field, value, said):
    main(["order", "--preset", "pilot", "--runs", str(runs_dir)])
    capsys.readouterr()
    assert main(["change", "order-1", "--set", f"{field}={value}", "--runs", str(runs_dir)]) == 1
    assert capsys.readouterr().err.strip() == said
