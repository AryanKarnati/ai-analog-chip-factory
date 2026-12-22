"""What this computer gives the agents (DESIGN.md §7.4): programs, the lab Python, model folders, the sandbox and
the pre-flight check for a live order. Plain functions; the only state is a few caches.

Paths come from contracts (TOOLS_DIR, LAB_DIR, MODELS_DIR) and are read at call time, so tests can monkeypatch them.
"""
from __future__ import annotations

import json
import os
import re
import shutil
import subprocess
import sys
from pathlib import Path

from factory import contracts

LAB_PACKAGES = ("numpy", "scipy", "matplotlib", "torch", "transformers", "safetensors", "gdstk", "klayout")
SECRET_NAME = re.compile(r"(?i)(token|secret|password|passwd|api_?key|credential|private_?key|_pat$)")
KEEP_PREFIXES = ("ANTHROPIC_", "CLAUDE_")
OFFLINE_VARS = {"HF_HUB_OFFLINE": "1", "TRANSFORMERS_OFFLINE": "1", "MPLBACKEND": "Agg", "PYTHONDONTWRITEBYTECODE": "1"}
SECRET_HOME_PATHS = (
    ".ssh", ".gnupg", ".aws", ".azure", ".kube", ".docker", ".netrc", ".git-credentials", ".npmrc", ".pypirc",
    ".config/gcloud", ".config/gh", ".config/google-chrome", ".config/chromium", ".mozilla", ".gemini",
    ".password-store", ".local/share/keyrings", ".bash_history", ".zsh_history", ".python_history",
    ".claude/projects", ".claude/history.jsonl", ".claude/.credentials.json", ".claude.json",
)
PROGRAMS = ("ngspice", "klayout", "magic", "netgen")
SETUP = ".venv/bin/python -m factory setup"   # the command the fixes name
SANDBOX_START = ("--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc", "--unshare-net", "true")

_lab_cache: dict = {}
_sandbox_cache: dict = {}

_PACKAGE_SCRIPT = (
    "import importlib.metadata as m, json, sys\n"
    "out = {}\n"
    "for n in sys.argv[1:]:\n"
    "    try:\n"
    "        out[n] = m.version(n)\n"
    "    except m.PackageNotFoundError:\n"
    "        out[n] = None\n"
    "print(json.dumps(out))\n"
)


def search_path() -> str:
    """PATH with the lab's and the unpacked tools' bin folders first (only the folders that exist)."""
    extra = [str(p) for p in (contracts.LAB_DIR / "bin", contracts.TOOLS_DIR / "bin") if p.is_dir()]
    rest = os.environ.get("PATH", "")
    return os.pathsep.join(extra + ([rest] if rest else []))


def which(name: str) -> str | None:
    """Where a program is, looking in search_path() first."""
    return shutil.which(name, path=search_path())


def lab_python() -> str:
    """The Python that agents and tests use: $FACTORY_PYTHON, else the lab's, else this one."""
    env = os.environ.get("FACTORY_PYTHON")
    if env:
        return env
    lab = contracts.LAB_DIR / "bin" / "python"
    if lab.exists():
        return str(lab)
    return sys.executable


def _site_packages_mtime(python: str) -> float:
    """mtime of the lab's site-packages folder (pip changes it), else of the Python file."""
    py = Path(python)
    for sp in py.parent.parent.glob("lib/python*/site-packages"):
        try:
            return sp.stat().st_mtime
        except OSError:
            break
    try:
        return py.stat().st_mtime
    except OSError:
        return 0.0


def lab_packages() -> dict[str, str | None]:
    """The version of each LAB_PACKAGES in lab_python(); None when not installed. One subprocess, cached.
    Packages are looked up by metadata only, so torch is never imported."""
    python = lab_python()
    key = (python, _site_packages_mtime(python))
    if key in _lab_cache:
        return dict(_lab_cache[key])
    try:
        res = subprocess.run([python, "-c", _PACKAGE_SCRIPT, *LAB_PACKAGES], capture_output=True, text=True,
                             timeout=30)
        if res.returncode != 0 or not res.stdout.strip():
            return {n: None for n in LAB_PACKAGES}
        out = json.loads(res.stdout.strip().splitlines()[-1])
    except (OSError, subprocess.SubprocessError, ValueError, IndexError):
        return {n: None for n in LAB_PACKAGES}
    _lab_cache[key] = dict(out)
    return dict(out)


def agent_env() -> dict[str, str]:
    """The environment for an agent's commands: secret-looking variables dropped, the lab on PATH, models offline."""
    env = {}
    for name, value in os.environ.items():
        if not name.startswith(KEEP_PREFIXES) and SECRET_NAME.search(name):
            continue
        env[name] = value
    env["PATH"] = search_path()
    env.update(OFFLINE_VARS)
    return env


def test_env() -> dict[str, str]:
    """The environment for tests and rulers: agent_env() without the agents' own login variables."""
    return {k: v for k, v in agent_env().items() if not k.startswith(KEEP_PREFIXES)}


def jail(root: Path, hide=(), shown: dict | None = None) -> list[str]:
    """The bubblewrap prefix that runs one test (DESIGN.md §5.5 R): the disk read-only, private files and `hide`
    out of sight, an empty /tmp, no network, its own processes, and only `root` writable. shown: {folder in root:
    folder it shows, read-only}, which may lie in a hidden place."""
    root = Path(root).resolve()
    argv = [which("bwrap") or "bwrap", "--die-with-parent", "--unshare-net", "--unshare-pid", "--unshare-ipc",
            "--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc", "--tmpfs", "/tmp"]
    claude = Path.home() / ".claude"      # hidden whole: its login file is replaced now and then, which undoes a mask
    paths = [str(claude)] if claude.is_dir() else []
    paths += [p for p in secret_paths() if not p.startswith(f"{claude}/")]
    for raw in [*paths, *hide]:
        path = os.path.realpath(raw)
        if os.path.isdir(path):
            argv += ["--tmpfs", path]
        elif os.path.exists(path):
            argv += ["--ro-bind", "/dev/null", path]
    argv += ["--bind", str(root), str(root)]
    for inside, source in (shown or {}).items():
        argv += ["--ro-bind", str(Path(source).resolve()), str(root / inside)]
    return [*argv, "--chdir", str(root)]


def secret_paths() -> list[str]:
    """The person's private files and folders (under the home folder) that exist here."""
    home = Path.home()
    return [str(home / p) for p in SECRET_HOME_PATHS if (home / p).exists()]


def model_folder(model_id: str) -> Path:
    """Where a model's files live: models/<id with / as __>."""
    return contracts.MODELS_DIR / model_id.replace("/", "__")


def find_model(form: dict) -> str | None:
    """An order's model folder: its model_path when that is a folder, else the model's own folder if it exists."""
    path = form.get("model_path")
    if path and Path(path).is_dir():
        return str(path)
    if form.get("model") and model_folder(form["model"]).is_dir():
        return str(model_folder(form["model"]))
    return None


def sandbox_available() -> bool:
    """True when bubblewrap and socat are found and bubblewrap really starts (checked once per bwrap path)."""
    bwrap, socat = which("bwrap"), which("socat")
    if not (bwrap and socat):
        return False
    if bwrap in _sandbox_cache:
        return _sandbox_cache[bwrap]
    try:
        res = subprocess.run([bwrap, *SANDBOX_START], capture_output=True, timeout=5)
        ok = res.returncode == 0
    except (OSError, subprocess.SubprocessError):
        ok = False
    _sandbox_cache[bwrap] = ok
    return ok


def _pdks() -> dict:
    """PDK folders as ToolRegistry.health() finds them (not copied here)."""
    from factory.blueprint import Blueprint
    from factory.tools import ToolRegistry

    return ToolRegistry(Blueprint.load()).health()["pdks"]


def _memory_gb() -> float | None:
    try:
        for line in Path("/proc/meminfo").read_text(encoding="utf-8").splitlines():
            if line.startswith("MemTotal:"):
                return round(int(line.split()[1]) / (1024 * 1024), 1)
    except (OSError, ValueError, IndexError):
        return None
    return None


def facts() -> dict:
    """What the prompts tell the agents about this machine."""
    return {
        "python": lab_python(),
        "packages": lab_packages(),
        "programs": {name: which(name) for name in PROGRAMS},
        "pdks": _pdks(),
        "cpus": os.cpu_count(),
        "memory_gb": _memory_gb(),
        "sandbox": sandbox_available(),
    }


def _item(id_: str, ok: bool, name: str, why: str, fix: str) -> dict:
    return {"id": id_, "ok": bool(ok), "name": name, "why": why, "fix": fix}


def preflight(settings, form: dict | None = None) -> list[dict]:
    """Is this machine ready for this order? [] when the settings run no real agent. Never raises."""
    try:
        if not settings.live():
            return []
        items = []
        agents = [settings.maker, settings.checker, *settings.council]
        if any(a.type == "claude-code" for a in agents):
            claude = os.environ.get("CLAUDE_CODE_BIN") or "claude"
            items.append(_item(
                "claude", which(claude) is not None, "Claude Code",
                "The agents are Claude Code, which must be installed and logged in.",
                "Install Claude Code from https://claude.com/claude-code, then log in with `claude`."))
        sb_ok = sandbox_available()
        if settings.sandbox == "off":
            sb_why = "The sandbox is off, so agents' shell commands are not isolated from this computer."
        elif sb_ok:
            sb_why = "Agents' shell commands run in a sandbox that cannot reach other folders or the network."
        else:
            sb_why = "The sandbox is missing, so agents' shell commands are not isolated from this computer."
        items.append(_item(
            "sandbox", sb_ok or settings.sandbox == "off", "Sandbox", sb_why,
            f"{SETUP} --sandbox (or: sudo apt install bubblewrap socat)"))
        pk = lab_packages()
        items.append(_item(
            "lab", all(pk.get(n) for n in ("numpy", "scipy", "torch")), "Lab Python",
            "The agents' scripts need numpy, scipy and torch in the lab Python.",
            f"{SETUP} --lab"))
        if form is not None:
            items.append(_item(
                "model", find_model(form) is not None, "Model files",
                "The model's files must be on this computer, because the order runs offline.",
                f"{SETUP} --model {form.get('model') or 'MODEL_ID'} (or give the model's folder when you place the order)"))
        items.append(_item(
            "spice", which("ngspice") is not None, "ngspice",
            "ngspice runs the circuit simulations.", "sudo apt install ngspice"))
        items.append(_item(
            "layout", which("klayout") is not None, "KLayout",
            "KLayout checks the chip layout design rules.", "sudo apt install klayout"))
        pdks = _pdks()
        items.append(_item(
            "kit", bool(pdks.get("sky130A") or pdks.get("ihp-sg13g2")), "Process kit",
            "A process kit is the foundry's description of the chip technology. Without one, nothing can be laid out.",
            "Install the open IHP SG13G2 kit under ~/pdk/IHP-Open-PDK, or sky130A with volare."))
        items.append(_item(
            "p5", settings.p5_ok(), "Checker from another family",
            "The checker must come from another model family than the maker, so a mistake is less likely to repeat.",
            "Pick a checker from a different model family than the maker in the settings."))
        return items
    except Exception as e:  # the check reports a failure, it never stops a run
        return [_item("error", False, "Pre-flight", f"The check could not finish: {e}.", "Run doctor for details.")]
