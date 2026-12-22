"""Tests for factory/machine.py (DESIGN.md §7.4). No network, no model calls."""
import os
import shlex
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path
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
    assert env["PATH"] == os.pathsep.join([str(machine.AGENT_BIN), machine.search_path()])
    assert str(machine.AGENT_BIN) not in machine.test_env()["PATH"], "a test has a /tmp of its own"


def _find(argv: list, *items) -> int:
    """Where the items come one after the other in argv; -1 when they do not."""
    for i in range(len(argv) - len(items) + 1):
        if argv[i:i + len(items)] == list(items):
            return i
    return -1


def _environ(monkeypatch, env: dict) -> None:
    """Replace the process environment for one test."""
    monkeypatch.setattr(os, "environ", dict(env))


def test_agent_env_drops_more_logins_and_keeps_proxies(lab_dirs, monkeypatch):
    _environ(monkeypatch, {
        "AWS_ACCESS_KEY_ID": "x", "MY_ACCESSKEY": "x", "SSH_KEY_PASSPHRASE": "x", "SSH_AUTH_SOCK": "x",
        "GPG_AGENT_INFO": "x", "DBUS_SESSION_BUS_ADDRESS": "x", "WSL_INTEROP": "x",
        "DATABASE_URL": "postgres://dbuser:pw@db.local/app",
        "HTTPS_PROXY": "http://user:pw@proxy.local:3128", "http_proxy": "http://user:pw@proxy.local:3128",
        "SITE_URL": "https://example.com/docs", "EDITOR": "vim",
    })
    env = machine.agent_env()
    for name in ("AWS_ACCESS_KEY_ID", "MY_ACCESSKEY", "SSH_KEY_PASSPHRASE", "SSH_AUTH_SOCK", "GPG_AGENT_INFO",
                 "DBUS_SESSION_BUS_ADDRESS", "WSL_INTEROP", "DATABASE_URL"):
        assert name not in env
    assert env["HTTPS_PROXY"] == "http://user:pw@proxy.local:3128"
    assert env["http_proxy"] == "http://user:pw@proxy.local:3128"
    assert env["SITE_URL"] == "https://example.com/docs" and env["EDITOR"] == "vim"


def test_agent_env_asks_claude_code_to_scrub_only_when_a_key_is_set(lab_dirs, monkeypatch):
    _environ(monkeypatch, {"PATH": "/bin"})
    assert "CLAUDE_CODE_SUBPROCESS_ENV_SCRUB" not in machine.agent_env()
    for name in machine.CLAUDE_LOGIN_VARS:
        _environ(monkeypatch, {"PATH": "/bin", name: "k"})
        assert machine.agent_env()["CLAUDE_CODE_SUBPROCESS_ENV_SCRUB"] == "1"


def test_test_env_is_an_allow_list(lab_dirs, monkeypatch):
    _environ(monkeypatch, {
        "PATH": "/usr/bin", "HOME": "/home/x", "LANG": "C.UTF-8", "LC_ALL": "C", "TZ": "UTC", "TERM": "xterm",
        "USER": "x", "LOGNAME": "x", "PDK": "p", "PDK_ROOT": "/pdk", "PDKPATH": "/pdk2", "OMP_NUM_THREADS": "4",
        "MKL_NUM_THREADS": "4", "KLAYOUT_PATH": "/k", "NGSPICE_HOME": "/n", "SPICE_LIB": "/s",
        "ANTHROPIC_API_KEY": "a", "CLAUDE_CODE_OAUTH_TOKEN": "b", "GITHUB_TOKEN": "c", "RANDOM_VAR": "d",
        "PYTHONPATH": "/x", "LD_PRELOAD": "/y", "AWS_ACCESS_KEY_ID": "e",
    })
    env = machine.test_env()
    kept = {"PATH", "HOME", "LANG", "LC_ALL", "TZ", "TERM", "USER", "LOGNAME", "PDK", "PDK_ROOT", "PDKPATH",
            "OMP_NUM_THREADS", "MKL_NUM_THREADS", "KLAYOUT_PATH", "NGSPICE_HOME", "SPICE_LIB"}
    assert set(env) == kept | set(machine.OFFLINE_VARS)
    assert env["PATH"] == machine.search_path()
    assert env["HOME"] == "/home/x" and env["LC_ALL"] == "C"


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
    assert calls[0].count("/fake/bwrap") == 2, "a test starts a second sandbox inside its own (DESIGN.md §5.5 Y)"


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
    assert "the tests they wrote" in items["sandbox"]["why"]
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


def test_jail_hides_private_roots_and_home_and_binds_the_root_last(tmp_path, monkeypatch):
    home, root, runs = tmp_path / "home", tmp_path / "runs" / "t", tmp_path / "runs"
    secret = tmp_path / "secret.txt"
    for d in (home / ".ssh", root):
        d.mkdir(parents=True)
    secret.write_text("x", encoding="utf-8")
    monkeypatch.setenv("HOME", str(home))
    argv = machine.jail(root, [runs, tmp_path / "gone", secret])
    for folder in machine._real_private_roots():
        assert _find(argv, "--tmpfs", folder) >= 0
    assert _find(argv, "--tmpfs", str(home)) >= 0     # the home folder is under /tmp, not a private root
    assert _find(argv, "--tmpfs", str(runs)) >= 0
    assert _find(argv, "--ro-bind", "/dev/null", str(secret)) >= 0
    assert str(home / ".ssh") not in argv             # no mask of its own: the whole home is hidden
    assert str(tmp_path / "gone") not in argv
    assert argv[-8:] == ["--bind", str(root), str(root), "--setenv", "HOME", "/tmp", "--chdir", str(root)]
    assert argv.index("--bind") > argv.index(str(runs))


def test_jail_puts_needs_after_the_private_roots_and_before_hide(tmp_path, monkeypatch):
    home, root, tool = tmp_path / "home", tmp_path / "run", tmp_path / "home" / "tools"
    for d in (root, tool):
        d.mkdir(parents=True)
    monkeypatch.setenv("HOME", str(home))
    argv = machine.jail(root, hide=[tool / "keep"], needs=[tool, tmp_path / "missing"])
    shown = _find(argv, "--ro-bind", str(tool), str(tool))
    assert 0 <= _find(argv, "--tmpfs", str(home)) < shown < argv.index("--bind")
    assert str(tmp_path / "missing") not in argv


def test_jail_shows_a_linked_need_under_its_name_and_its_real_path(tmp_path, monkeypatch):
    real, link, root = tmp_path / "store" / "py", tmp_path / "lab", tmp_path / "run"
    real.mkdir(parents=True)
    root.mkdir()
    link.symlink_to(real)
    monkeypatch.setenv("HOME", str(tmp_path / "home"))
    argv = machine.jail(root, needs=[link])
    assert _find(argv, "--ro-bind", str(link), str(link)) >= 0
    assert _find(argv, "--ro-bind", str(real), str(real)) >= 0


def test_inner_jail_shows_the_named_files_read_only_and_writes_nothing(tmp_path):
    root = tmp_path / "run"
    (root / "outputs").mkdir(parents=True)
    (root / "inputs").mkdir()
    (root / "result.json").write_text("{}", encoding="utf-8")
    argv = machine.inner_jail(root, shown=["outputs", "inputs", "result.json", "made.py"])   # made.py does not exist
    assert _find(argv, "--tmpfs", str(root)) >= 0
    for name in ("outputs", "inputs", "result.json"):
        assert _find(argv, "--ro-bind", str(root / name), str(root / name)) >= 0
    assert _find(argv, "--bind") < 0 and "--chdir" not in argv
    assert not any(str(root / "made.py") in a for a in argv)
    assert _find(argv, "--tmpfs", str(root)) < _find(argv, "--ro-bind", str(root / "outputs"), str(root / "outputs"))


def test_inner_jail_shows_the_lab_again_when_the_repo_lies_in_tmp(tmp_path, monkeypatch):
    root = tmp_path / "run"
    root.mkdir()
    monkeypatch.setattr(machine.contracts, "LAB_DIR", Path("/tmp/a-clone/.lab"))
    monkeypatch.setattr(machine.contracts, "TOOLS_DIR", Path("/home/someone/repo/.tools"))
    argv = machine.inner_jail(root)
    lab = _find(argv, "--ro-bind-try", "/tmp/a-clone/.lab", "/tmp/a-clone/.lab")
    assert _find(argv, "--tmpfs", "/tmp") < lab < _find(argv, "--tmpfs", str(root))
    assert not any(".tools" in a for a in argv), "outside /tmp nothing hides it"


def test_test_needs_lists_the_lab_and_a_home_program_but_never_the_home(lab_dirs, tmp_path, monkeypatch):
    home = tmp_path / "home"
    lab, local = home / ".lab", home / ".local"
    (lab / "bin").mkdir(parents=True)
    (lab / "pyvenv.cfg").write_text("home = /usr/bin\n", encoding="utf-8")
    py = lab / "bin" / "python"
    py.write_text("", encoding="utf-8")
    (local / "bin").mkdir(parents=True)
    ngspice = local / "bin" / "ngspice"
    ngspice.write_text("", encoding="utf-8")
    ngspice.chmod(0o755)
    (local / "lib").mkdir()
    (local / "share" / "ngspice").mkdir(parents=True)
    (local / "share" / "other").mkdir()
    (local / "etc").mkdir()
    model = home / "models" / "x"
    model.mkdir(parents=True)
    monkeypatch.setenv("HOME", str(home))
    monkeypatch.setenv("PATH", str(local / "bin"))
    monkeypatch.setenv("FACTORY_PYTHON", str(py))
    # a visible folder, and a folder that holds the home folder, must not be listed
    monkeypatch.setattr(machine, "_pdks", lambda: {"ihp-sg13g2": str(home / "pdk"), "visible": "/usr/share",
                                                   "parent": str(tmp_path)})
    (home / "pdk").mkdir()
    needs = machine.test_needs({"model_path": str(model)})
    assert "/usr/share" not in needs
    assert str(lab) in needs and str(lab / "bin") not in needs       # shown whole, so its bin is not repeated
    assert str(local / "bin") in needs and str(local / "lib") in needs
    assert str(local / "share" / "ngspice") in needs
    assert str(local / "share" / "other") not in needs and str(local / "etc") not in needs
    assert str(local) not in needs and str(home) not in needs and str(tmp_path) not in needs
    assert str(model) in needs and str(home / "pdk") in needs
    assert all(os.path.isabs(p) and os.path.exists(p) for p in needs)
    assert len(needs) == len(set(needs))


def test_test_needs_shows_only_the_prefix_of_a_real_python(lab_dirs, tmp_path, monkeypatch):
    home = tmp_path / "home"
    lab, real = home / ".lab", home / ".local" / "share" / "uv" / "py"
    (lab / "bin").mkdir(parents=True)
    (lab / "pyvenv.cfg").write_text("home = x\n", encoding="utf-8")
    (real / "bin").mkdir(parents=True)
    (real / "share" / "python3.12").mkdir(parents=True)
    (real / "bin" / "python3.12").write_text("", encoding="utf-8")
    (lab / "bin" / "python").symlink_to(real / "bin" / "python3.12")
    (home / ".local" / "share" / "uv" / "other").mkdir()
    monkeypatch.setenv("HOME", str(home))
    monkeypatch.setenv("FACTORY_PYTHON", str(lab / "bin" / "python"))
    monkeypatch.setattr(machine, "_pdks", lambda: {})
    needs = machine.test_needs()
    assert str(real / "bin") in needs and str(real / "share" / "python3.12") in needs
    assert str(home / ".local" / "share" / "uv") not in needs and str(real) not in needs
    assert str(home / ".local" / "share" / "uv" / "other") not in needs


def test_test_needs_never_lists_the_real_home_or_its_parents():
    needs = machine.test_needs()
    home = os.path.realpath(Path.home())
    assert home not in needs
    assert not any(home.startswith(p.rstrip("/") + "/") for p in needs)
    assert "/home" not in needs and "/" not in needs


@pytest.fixture
def sandbox():
    """Skip the real-bubblewrap tests where the sandbox does not start."""
    if not machine.sandbox_available():
        pytest.skip("bubblewrap and socat are not available here")


@pytest.fixture
def private_home(monkeypatch):
    """A fake home under /var/tmp, not /tmp: /tmp is emptied in every jail, so only the jail's own rules hide it."""
    home = Path(tempfile.mkdtemp(dir="/var/tmp", prefix="factory-home-"))
    try:
        monkeypatch.setenv("HOME", str(home))
        yield home
    finally:
        shutil.rmtree(home, ignore_errors=True)


def test_real_jail_hides_private_files_and_shows_only_what_is_needed(sandbox, private_home, tmp_path):
    secret = private_home / "secret.txt"
    secret.write_text("private", encoding="utf-8")
    tool = private_home / "tools"
    tool.mkdir()
    (tool / "hello.txt").write_text("tool-ran", encoding="utf-8")
    root = tmp_path / "run"
    root.mkdir()
    argv = machine.jail(root, needs=[tool])

    def sh(script):
        return subprocess.run([*argv, "/bin/sh", "-c", script], capture_output=True, text=True, timeout=60)

    assert sh(f"cat {secret}").returncode != 0
    assert "secret.txt" not in sh(f"ls {private_home}").stdout
    assert "tool-ran" in sh(f"cat {tool}/hello.txt").stdout
    assert sh(f"echo x > {tool}/new.txt").returncode != 0
    assert sh(f"echo ok > {root}/made.txt").returncode == 0
    assert (root / "made.txt").read_text(encoding="utf-8").strip() == "ok"
    for folder in ("/mnt", "/run", "/media"):
        assert sh(f"ls -A {folder} | wc -l").stdout.strip() == "0", folder


def test_real_inner_jail_writes_only_its_own_folder(sandbox, tmp_path):
    root = tmp_path / "run"
    (root / "outputs").mkdir(parents=True)
    (root / "outputs" / "old.txt").write_text("old", encoding="utf-8")
    (root / "inputs").mkdir()
    (root / "inputs" / "a.json").write_text("{}", encoding="utf-8")
    (root / "result.json").write_text("{}", encoding="utf-8")
    (root / "test_plan.py").write_text("print('secret test')", encoding="utf-8")
    (root / "sealed").mkdir()
    (root / "sealed" / "hidden.json").write_text("{}", encoding="utf-8")
    work = root / "work"
    work.mkdir()
    inner_script = " ; ".join([
        f"if test -e {root}/test_plan.py; then echo visible-test-file; else echo hidden-test-file; fi",
        f"if test -e {root}/sealed; then echo visible-sealed; else echo hidden-sealed; fi",
        f"test -f {root}/outputs/old.txt && echo outputs-readable",
        f"(echo bad > {root}/outputs/new.txt) 2>/dev/null || echo outputs-read-only",
        f"test -f {root}/inputs/a.json && echo inputs-ok",
        f"test -f {root}/result.json && echo result-ok",
        f"echo made > {work}/out.txt && echo work-writable",
        "echo sleeping: $(cat /proc/[0-9]*/cmdline 2>/dev/null | tr '\\0' '\\n' | grep -cx '[s]leep')",
    ])
    # the caller adds the one folder that may be written, as made.py does
    inner = [*machine.inner_jail(root, shown=["outputs", "inputs", "result.json"]),
             "--bind", str(work), str(work), "--chdir", str(work), "/bin/sh", "-c", inner_script]
    # a process of the outer jail, which the inner one must not see
    outer = [*machine.jail(root, needs=machine.test_needs()), "/bin/sh", "-c",
             f"sleep 30 & {shlex.join(inner)}; kill $!"]
    res = subprocess.run(outer, capture_output=True, text=True, timeout=120)
    out = res.stdout
    for word in ("hidden-test-file", "hidden-sealed", "outputs-readable", "outputs-read-only", "inputs-ok",
                 "result-ok", "work-writable", "sleeping: 0"):
        assert word in out, res.stderr
    assert "visible" not in out
    assert (work / "out.txt").read_text(encoding="utf-8").strip() == "made"
    assert not (root / "outputs" / "new.txt").exists()


def test_real_lab_python_imports_json_in_the_jail(sandbox, tmp_path):
    root = tmp_path / "run"
    root.mkdir()
    argv = machine.jail(root, needs=machine.test_needs())
    res = subprocess.run([*argv, machine.lab_python(), "-c", "import json; print('json-ok')"],
                         capture_output=True, text=True, timeout=120)
    assert res.returncode == 0 and "json-ok" in res.stdout, res.stderr


@pytest.mark.parametrize("program, flag", [("ngspice", "--version"), ("klayout", "-v")])
def test_installed_programs_run_in_the_jail(sandbox, tmp_path, program, flag):
    exe = machine.which(program)
    if exe is None:
        pytest.skip(f"{program} is not installed")
    root = tmp_path / "run"
    root.mkdir()
    argv = machine.jail(root, needs=machine.test_needs())
    res = subprocess.run([*argv, exe, flag], capture_output=True, text=True, timeout=120, env=machine.test_env())
    assert res.returncode == 0, res.stderr[-300:]


WSL_EXE = Path("/mnt/c/Windows/System32/hostname.exe")


@pytest.mark.skipif(not WSL_EXE.exists(), reason="Windows programs are only on WSL")
def test_real_jail_cannot_start_a_windows_program(sandbox, tmp_path):
    control = subprocess.run([str(WSL_EXE)], capture_output=True, timeout=60)
    if control.returncode != 0:
        pytest.skip("Windows programs do not start here, so there is nothing to block")
    root = tmp_path / "run"
    (root / "outputs").mkdir(parents=True)
    copy = root / "outputs" / "hostname.exe"
    shutil.copy(WSL_EXE, copy)
    copy.chmod(0o755)
    argv = machine.jail(root, needs=machine.test_needs())
    for exe in (WSL_EXE, copy):
        res = subprocess.run([*argv, str(exe)], capture_output=True, timeout=60)
        assert res.returncode != 0, f"a Windows program started in the jail: {exe.name}"
        assert not res.stdout.strip()


def _fake_program(folder: Path, name: str, text: str, delay: float = 0.0) -> str:
    """A program that prints text (after delay seconds) and exits 0."""
    folder.mkdir(parents=True, exist_ok=True)
    path = folder / name
    path.write_text(f"#!/bin/sh\nsleep {delay}\necho '{text}'\n", encoding="utf-8")
    path.chmod(0o755)
    return str(path)


def test_versions_reads_each_installed_program_and_kit_with_its_commit(tmp_path, monkeypatch):
    """Part 5 (DESIGN 7.4). Only what is installed: a program's version number, a kit's real path and git commit."""
    bin_dir = tmp_path / "bin"
    progs = {"ngspice": _fake_program(bin_dir, "ngspice", "ngspice-42 : Circuit level simulation"),
             "klayout": _fake_program(bin_dir, "klayout", "KLayout 0.30.5")}
    kit = tmp_path / "sky130A"
    kit.mkdir()
    subprocess.run(["git", "init", "-q", str(kit)], check=True)
    subprocess.run(["git", "-C", str(kit), "-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q",
                    "--allow-empty", "-m", "kit"], check=True)
    commit = subprocess.run(["git", "-C", str(kit), "rev-parse", "HEAD"], capture_output=True, text=True,
                            check=True).stdout.strip()
    monkeypatch.setattr(machine, "which", lambda name: progs.get(name))
    monkeypatch.setattr(machine, "_pdks", lambda: {"sky130A": str(kit), "ihp-sg13g2": None})
    assert machine.versions() == {"ngspice": "42", "klayout": "0.30.5",
                                  "sky130A": f"{os.path.realpath(kit)} (git {commit})"}


def test_pdk_root_is_a_kit_only_when_it_is_set(tmp_path, monkeypatch):
    """The prompts said "Process kits NOT installed: PDK_ROOT", which is the name of a variable."""
    monkeypatch.delenv("PDK_ROOT", raising=False)
    assert "PDK_ROOT" not in machine._pdks()
    monkeypatch.setenv("PDK_ROOT", str(tmp_path))
    assert machine._pdks()["PDK_ROOT"] == str(tmp_path)


def test_each_program_is_asked_in_its_own_way(tmp_path, monkeypatch):
    """Magic opens a window when it gets a flag it does not know, so each program has its own words."""
    assert set(machine.VERSION_ARGS) == set(machine.PROGRAMS)
    magic = tmp_path / "magic"
    magic.write_text('#!/bin/sh\n[ "$*" = "--version" ] && echo 8.3.460\n', encoding="utf-8")
    magic.chmod(0o755)
    monkeypatch.setattr(machine, "which", lambda name: str(magic) if name == "magic" else None)
    monkeypatch.setattr(machine, "_pdks", lambda: {})
    assert machine.versions() == {"magic": "8.3.460"}


def test_versions_leaves_out_a_program_that_is_too_slow_and_never_raises(tmp_path, monkeypatch):
    slow = _fake_program(tmp_path, "magic", "8.3", delay=5)
    monkeypatch.setattr(machine, "which", lambda name: slow if name == "magic" else None)
    monkeypatch.setattr(machine, "VERSION_CALL_S", 0.5)
    monkeypatch.setattr(machine, "_pdks", lambda: {})
    assert machine.versions() == {}

    def broken():
        raise RuntimeError("no PDK folder list")
    monkeypatch.setattr(machine, "which", lambda name: None)
    monkeypatch.setattr(machine, "_pdks", broken)
    assert machine.versions() == {}


def test_versions_leaves_out_a_program_that_prints_no_number(tmp_path, monkeypatch):
    prog = _fake_program(tmp_path, "netgen", "no version here")
    monkeypatch.setattr(machine, "which", lambda name: prog if name == "netgen" else None)
    monkeypatch.setattr(machine, "_pdks", lambda: {})
    assert machine.versions() == {}


def test_the_lines_agents_get_for_the_ihp_kit_simulate_a_transistor(tmp_path):
    """The very lines of the prompt, on the real program and kit when this computer has them."""
    import re
    import shutil
    import subprocess

    from factory import prompts
    kit, ngspice = machine._pdks().get("ihp-sg13g2"), shutil.which("ngspice")
    if not kit or not ngspice:
        pytest.skip("ngspice or the IHP kit is not installed")
    text = "\n".join(prompts._machine_lines({"programs": {"ngspice": ngspice}, "pdks": {"ihp-sg13g2": kit}}))
    load = re.search(r"`(pre_osdi [^`]+)`", text).group(1)
    lib = re.search(r"\.lib '[^']+' mos_tt", text).group(0)
    fet = re.search(r"XM1 .* m=1", text).group(0).replace("d g s b", "d g 0 0")
    (tmp_path / "t.cir").write_text(f"* t\n{lib}\n{fet}\nVd d 0 1.2\nVg g 0 0.6\n.op\n.control\n{load}\nrun\n"
                                    "print i(Vd)\nquit\n.endc\n.end\n", encoding="utf-8")
    out = subprocess.run([ngspice, "-b", "t.cir"], cwd=tmp_path, capture_output=True, text=True, timeout=60).stdout
    assert 1e-6 < -float(re.search(r"i\(vd\) = (\S+)", out).group(1)) < 1e-3, out[-500:]


def test_an_agent_can_simulate_where_tmp_is_read_only(tmp_path):
    """In the agents' sandbox ngspice stopped at once: "tmpfile(): Read-only file system". No maker could simulate."""
    import shutil
    import subprocess
    bwrap = machine.which("bwrap")
    if not (bwrap and machine.sandbox_available() and shutil.which("ngspice") and shutil.which("cc")):
        pytest.skip("bubblewrap, ngspice or the C compiler is not installed")
    (tmp_path / "t.cir").write_text("* t\nV1 a 0 1\nR1 a 0 1k\n.op\n.print op i(V1)\n.end\n", encoding="utf-8")
    own = tmp_path / "own"
    own.mkdir()

    def simulate(path):
        return subprocess.run(
            [bwrap, "--dev-bind", "/", "/", "--ro-bind", "/tmp", "/tmp", "--bind", str(tmp_path), str(tmp_path),
             "--chdir", str(tmp_path), "ngspice", "-b", "t.cir"], capture_output=True, text=True, timeout=60,
            env={"PATH": path, "TMPDIR": str(own)})
    assert "tmpfile()" in simulate(machine.search_path()).stderr, "the real program alone still needs the launcher"
    for _ in range(2):                                   # built by the first run, used again by the second
        done = simulate(machine.agent_env()["PATH"])
        assert done.returncode == 0 and "-1.00000e-03" in done.stdout, done.stdout + done.stderr
    assert [p.name for p in own.iterdir()] == ["ngspice-tmpfile.so"], "nothing else is left behind"


def test_a_kit_that_is_a_link_is_named_by_its_real_folder(tmp_path, monkeypatch):
    """volare makes such a link. The agents' sandbox shows only what it points to, so the kit "was not there"."""
    (tmp_path / "versions" / "sky").mkdir(parents=True)
    (tmp_path / "sky").symlink_to(tmp_path / "versions" / "sky")
    monkeypatch.setenv("PDK_ROOT", str(tmp_path / "sky"))
    assert machine._pdks()["PDK_ROOT"] == str(tmp_path / "versions" / "sky")
