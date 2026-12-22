"""Tests for factory/setup.py (DESIGN.md §7.4). `run` and `say` are fakes: no network, nothing installed."""
from types import SimpleNamespace

import pytest

from factory import contracts, machine
from factory import setup as factory_setup


@pytest.fixture
def folders(tmp_path, monkeypatch):
    lab, tools = tmp_path / ".lab", tmp_path / ".tools"
    monkeypatch.setattr(contracts, "LAB_DIR", lab)
    monkeypatch.setattr(contracts, "TOOLS_DIR", tools)
    monkeypatch.setattr(contracts, "MODELS_DIR", tmp_path / "models")
    return SimpleNamespace(lab=lab, tools=tools, models=tmp_path / "models")


class Recorder:
    """A fake subprocess.run: records argv, answers with the code for the first matching word (default 0)."""

    def __init__(self, codes=None, on_call=None):
        self.calls = []
        self.codes = codes or {}
        self.on_call = on_call

    def __call__(self, argv, **kw):
        self.calls.append(list(argv))
        if self.on_call:
            self.on_call(argv)
        code = 0
        for word, c in self.codes.items():
            if any(word in str(a) for a in argv):
                code = c
                break
        return SimpleNamespace(returncode=code, stdout="", stderr="")


def test_sandbox_is_skipped_when_it_already_works(folders, monkeypatch):
    monkeypatch.setattr(machine, "sandbox_available", lambda: True)
    run = Recorder()
    lines = []
    assert factory_setup.setup_sandbox(run, lines.append) is True
    assert run.calls == []
    assert "already available" in lines[0]


def test_sandbox_without_apt_says_how_to_install(folders, monkeypatch):
    monkeypatch.setattr(machine, "sandbox_available", lambda: False)
    monkeypatch.setattr(factory_setup.shutil, "which", lambda name: None)
    lines = []
    assert factory_setup.setup_sandbox(Recorder(), lines.append) is False
    assert "sudo apt install bubblewrap socat" in lines[-1]


def test_sandbox_unpacks_into_tools_and_links_the_programs(folders, monkeypatch):
    monkeypatch.setattr(machine, "sandbox_available", lambda: False)
    monkeypatch.setattr(factory_setup.shutil, "which", lambda name: f"/usr/bin/{name}")
    libdir = folders.tools / "root" / "usr" / "lib" / "x86_64-linux-gnu"

    def fake_unpack(argv):
        if argv[0] == "apt-get":
            (folders.tools / "debs").mkdir(parents=True, exist_ok=True)
            (folders.tools / "debs" / "bubblewrap.deb").write_text("x", encoding="utf-8")
        if argv[0] == "dpkg-deb":
            (folders.tools / "root" / "usr" / "bin").mkdir(parents=True, exist_ok=True)
            (folders.tools / "root" / "usr" / "bin" / "bwrap").write_text("", encoding="utf-8")
            (folders.tools / "root" / "usr" / "bin" / "socat1").write_text("", encoding="utf-8")
            libdir.mkdir(parents=True, exist_ok=True)
            (libdir / "libwrap.so.0").write_text("", encoding="utf-8")

    run = Recorder(on_call=fake_unpack)
    lines = []
    assert factory_setup.setup_sandbox(run, lines.append) is True
    assert run.calls[0][:3] == ["apt-get", "download", "bubblewrap"]
    link = folders.tools / "bin" / "bwrap"
    assert link.is_symlink()
    assert link.resolve() == (folders.tools / "root" / "usr" / "bin" / "bwrap").resolve()
    wrapper = (folders.tools / "bin" / "socat").read_text(encoding="utf-8")
    assert "LD_LIBRARY_PATH" in wrapper and "usr/lib/x86_64-linux-gnu" in wrapper
    assert "../root/usr/bin/socat1" in wrapper or "root/usr/bin/socat1" in wrapper
    assert (folders.tools / "bin" / "socat").stat().st_mode & 0o111
    assert all(line.endswith(".") or line.endswith(")") or line for line in lines)


def test_sandbox_failure_names_the_fallback(folders, monkeypatch):
    monkeypatch.setattr(machine, "sandbox_available", lambda: False)
    monkeypatch.setattr(factory_setup.shutil, "which", lambda name: f"/usr/bin/{name}")
    lines = []
    assert factory_setup.setup_sandbox(Recorder(codes={"download": 100}), lines.append) is False
    assert any("sudo apt install bubblewrap socat" in line for line in lines)


def test_lab_makes_the_venv_then_installs_torch_from_the_cpu_index(folders):
    py = folders.lab / "bin" / "python"

    def fake_venv(argv):
        if "venv" in argv:
            py.parent.mkdir(parents=True)
            py.write_text("", encoding="utf-8")

    run = Recorder(on_call=fake_venv)
    lines = []
    assert factory_setup.setup_lab(run, lines.append) is True
    assert "2 GB" in lines[0]
    torch = next(c for c in run.calls if "torch" in c)
    assert torch[torch.index("--index-url") + 1] == "https://download.pytorch.org/whl/cpu"
    pkgs = next(c for c in run.calls if "numpy" in c)
    for name in ("scipy", "transformers", "gdstk", "klayout", "safetensors", "matplotlib"):
        assert name in pkgs


def test_lab_skips_the_venv_when_it_exists(folders):
    (folders.lab / "bin").mkdir(parents=True)
    (folders.lab / "bin" / "python").write_text("", encoding="utf-8")
    run = Recorder()
    assert factory_setup.setup_lab(run, lambda s: None) is True
    assert not any("venv" in c for c in run.calls)


def test_lab_pip_failure_is_reported(folders):
    (folders.lab / "bin").mkdir(parents=True)
    (folders.lab / "bin" / "python").write_text("", encoding="utf-8")
    lines = []
    assert factory_setup.setup_lab(Recorder(codes={"torch": 1}), lines.append) is False
    assert any("Could not install torch" in x for x in lines)


def test_model_needs_the_lab_first(folders):
    lines = []
    assert factory_setup.setup_model("x/y", Recorder(), lines.append) is False
    assert "setup --lab" in lines[-1]


def test_model_gated_gives_a_plain_sentence(folders):
    (folders.lab / "bin").mkdir(parents=True)
    (folders.lab / "bin" / "python").write_text("", encoding="utf-8")
    lines = []
    assert factory_setup.setup_model("meta-llama/Llama-3.1-8B", Recorder(codes={"-c": 3}), lines.append) is False
    assert any("is gated" in x and "meta-llama/Llama-3.1-8B" in x for x in lines)


def test_model_goes_into_models_folder(folders):
    (folders.lab / "bin").mkdir(parents=True)
    (folders.lab / "bin" / "python").write_text("", encoding="utf-8")
    run = Recorder()
    lines = []
    assert factory_setup.setup_model("x/y", run, lines.append) is True
    argv = run.calls[0]
    assert argv[-2:] == ["x/y", str(folders.models / "x__y")]
    assert "models" in lines[-1]


def test_model_script_takes_safetensors_else_bin(folders):
    assert "safetensors" in factory_setup._MODEL_SCRIPT and ".bin" in factory_setup._MODEL_SCRIPT


def test_run_setup_exit_code_is_1_when_any_step_fails(folders, monkeypatch):
    monkeypatch.setattr(factory_setup, "setup_sandbox", lambda run, say: True)
    monkeypatch.setattr(factory_setup, "setup_lab", lambda run, say: False)
    assert factory_setup.run_setup(sandbox=True, lab=True, model=None) == 1
    monkeypatch.setattr(factory_setup, "setup_lab", lambda run, say: True)
    assert factory_setup.run_setup(sandbox=True, lab=True, model=None) == 0
