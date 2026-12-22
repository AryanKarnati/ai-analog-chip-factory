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
# What makes each program print its version and stop. Seen on this computer: ngspice and KLayout. The other two are from
# their documentation; a program that answers in another way is left out.
VERSION_ARGS = {"ngspice": ("-v",), "klayout": ("-v",), "magic": ("--version",), "netgen": ("-batch", "quit")}
VERSION_CALL_S = 10.0                # the longest a version call may take (DESIGN 7.4)
_NUMBER = re.compile(r"\d+(?:\.\d+)*")
_COMMIT = re.compile(r"[0-9a-f]{40}")
SETUP = ".venv/bin/python -m factory setup"   # the command the fixes name
SANDBOX_START = ("--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc", "--unshare-net", "--unshare-pid")
# Folders a test cannot see at all (§5.5 R). /tmp is always emptied too.
PRIVATE_ROOTS = ("/home", "/root", "/mnt", "/media", "/run", "/srv", "/var/tmp")
# What a test's environment may hold: a name in the list, a prefix, or a suffix. Nothing else gets through.
TEST_ENV_NAMES = ("PATH", "HOME", "LANG", "LANGUAGE", "TZ", "TERM", "USER", "LOGNAME", "PDK", "PDK_ROOT", "PDKPATH")
TEST_ENV_PREFIXES = ("LC_", "KLAYOUT", "NGSPICE", "SPICE")
TEST_ENV_SUFFIXES = ("_NUM_THREADS",)
# Names an agent's programs must not get, besides the secret-looking ones.
AGENT_DROP_NAMES = ("SSH_AUTH_SOCK", "GPG_AGENT_INFO", "DBUS_SESSION_BUS_ADDRESS", "WSL_INTEROP")
URL_LOGIN = re.compile(r"://[^/\s:@]+:[^/\s@]+@")          # https://name:password@host
CLAUDE_LOGIN_VARS = ("ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "CLAUDE_CODE_OAUTH_TOKEN")

_lab_cache: dict = {}
_sandbox_cache: dict = {}
AGENT_BIN = Path(__file__).resolve().parent / "bin"     # launchers that come first on an agent's PATH (DESIGN §7.4)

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


def _agent_drops(name: str, value: str) -> bool:
    """True when an agent's command must not get this variable. A proxy may hold a login: it is kept."""
    lower = name.lower()
    if not name.startswith(KEEP_PREFIXES) and SECRET_NAME.search(name):
        return True
    if "access_key" in lower or "accesskey" in lower or "passphrase" in lower or name in AGENT_DROP_NAMES:
        return True
    return not lower.endswith("_proxy") and bool(URL_LOGIN.search(value))


def agent_env() -> dict[str, str]:
    """The environment for an agent's commands: login-looking variables dropped, the lab on PATH, models offline.
    Claude Code keeps its key from its own shell commands only when it is told to (§5.5 R)."""
    env = {k: v for k, v in os.environ.items() if not _agent_drops(k, v)}
    env["PATH"] = os.pathsep.join([str(AGENT_BIN), search_path()])
    env.update(OFFLINE_VARS)
    if any(name in os.environ for name in CLAUDE_LOGIN_VARS):
        env["CLAUDE_CODE_SUBPROCESS_ENV_SCRUB"] = "1"
    return env


def test_env() -> dict[str, str]:
    """The environment for tests and rulers (§5.5 R): only the names an allow-list lists, the lab on PATH."""
    env = {k: v for k, v in os.environ.items()
           if k in TEST_ENV_NAMES or k.startswith(TEST_ENV_PREFIXES) or k.endswith(TEST_ENV_SUFFIXES)}
    env["PATH"] = search_path()
    env.update(OFFLINE_VARS)
    return env


def _real_private_roots() -> list[str]:
    """The PRIVATE_ROOTS that are real folders here. A link is not hidden: what it points to is, if it is private."""
    return [r for r in PRIVATE_ROOTS if os.path.isdir(r) and not os.path.islink(r)]


def _inside(path: str, folder: str) -> bool:
    """True when path is folder or lies under it. Both must be real paths."""
    return path == folder or path.startswith(folder.rstrip("/") + "/")


def _hidden_roots() -> list[str]:
    """Real folders that a test cannot see unless it is shown again: the private roots, the home folder, /tmp."""
    home = os.path.realpath(Path.home())
    return [*_real_private_roots(), home, "/tmp"]


def _spellings(raw: str | Path) -> list[str]:
    """A path as given and, when it goes through a link, its real path too."""
    path = os.path.abspath(raw)
    return list(dict.fromkeys([path, os.path.realpath(path)]))


def jail(root: Path, hide=(), shown: dict | None = None, needs=()) -> list[str]:
    """The bubblewrap prefix that runs one test (DESIGN.md §5.5 R). The test sees an allow-list: the system's own
    folders read-only, an empty /tmp, no private folders, no network, its own processes, and only `root` writable.
    needs: folders shown read-only again (machine.test_needs). hide: folders and files kept out of sight.
    shown: {folder in root: folder it shows, read-only}, which may lie in a hidden place. Later mounts cover earlier."""
    root = Path(root).resolve()
    argv = [which("bwrap") or "bwrap", "--die-with-parent", "--unshare-net", "--unshare-pid", "--unshare-ipc",
            "--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc", "--tmpfs", "/tmp"]
    roots = _real_private_roots()
    for folder in roots:
        argv += ["--tmpfs", folder]
    home = os.path.realpath(Path.home())
    if os.path.isdir(home) and not any(_inside(home, r) for r in roots):
        argv += ["--tmpfs", home]
    for raw in needs:
        if os.path.exists(raw):
            for path in _spellings(raw):
                argv += ["--ro-bind", path, path]
    for raw in hide:
        path = os.path.realpath(raw)
        if os.path.isdir(path):
            argv += ["--tmpfs", path]
        elif os.path.exists(path):
            argv += ["--ro-bind", "/dev/null", path]
    argv += ["--bind", str(root), str(root)]
    for inside, source in (shown or {}).items():
        argv += ["--ro-bind", str(Path(source).resolve()), str(root / inside)]
    return [*argv, "--setenv", "HOME", "/tmp", "--chdir", str(root)]


def inner_jail(root: Path, shown=()) -> list[str]:
    """The bubblewrap prefix that runs a program a maker made, inside a test's jail (DESIGN.md §5.5 Y). Everything
    under root is hidden, and the names in `shown` that exist in root are shown read-only (outputs, inputs, tools,
    result.json, made.py). Nothing is writable: the caller adds the one folder that may be written, with a bind
    and a chdir. No test file, no sealed item and no process of the outer jail."""
    root = Path(root).resolve()
    argv = [which("bwrap") or "bwrap", "--die-with-parent", "--unshare-net", "--unshare-pid", "--unshare-ipc",
            "--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc", "--tmpfs", "/tmp"]
    for folder in (contracts.LAB_DIR, contracts.TOOLS_DIR, contracts.MODELS_DIR):
        for path in _spellings(folder):
            if _inside(path, "/tmp"):       # this repo lies in /tmp: show again what the outer jail shows
                argv += ["--ro-bind-try", path, path]
    argv += ["--tmpfs", str(root)]
    for name in shown:
        if (root / name).exists():
            argv += ["--ro-bind", str(root / name), str(root / name)]
    return argv


def _prefix_needs(program: str, name: str) -> list[str]:
    """What a program needs from its own prefix (the folder above bin): bin, lib, lib64, libexec and share/<name>.
    Its path and its real path both count. Not the prefix itself: a home folder like ~/.local is never shown."""
    found = []
    for spelling in _spellings(program):
        prefix = Path(spelling).parent.parent
        for sub in ("bin", "lib", "lib64", "libexec"):
            found.append(prefix / sub)
        for share in dict.fromkeys([name, Path(spelling).name]):
            found.append(prefix / "share" / share)
    return [str(p) for p in found if p.is_dir()]


def _covered(path: str) -> bool:
    """True when a hidden folder covers the path, so showing it again changes what a test sees."""
    real = os.path.realpath(path)
    return any(_inside(p, root) for p in (path, real) for root in _hidden_roots())


def test_needs(form: dict | None = None) -> list[str]:
    """The folders outside the system's own that a test may read (§5.5 R), as existing absolute paths. Only what a
    hidden folder covers is listed: the rest is visible anyway. Never a hidden root, the home folder, or a folder
    that contains the home folder."""
    py = lab_python()
    env = Path(py).parent.parent
    found = [str(env)] if (env / "pyvenv.cfg").is_file() else []
    found += _prefix_needs(py, Path(py).name)
    for name in (*PROGRAMS, "bwrap"):
        program = which(name)
        if program:
            found += _prefix_needs(program, name)
    found.append(str(contracts.TOOLS_DIR))
    found += [path for path in _pdks().values() if path]
    model = find_model(form) if form is not None else None
    if model:
        found.append(model)
    home = os.path.realpath(Path.home())
    hidden = _hidden_roots()
    out: list[str] = []
    for raw in found:
        if not os.path.exists(raw):
            continue
        path = os.path.abspath(raw)
        real = os.path.realpath(path)
        if path in hidden or real in hidden or _inside(home, real) or not _covered(path):
            continue
        if path not in out:
            out.append(path)
    # a folder that is shown whole already shows what lies under it
    return [p for p in out if not any(q != p and _inside(p, q) for q in out)]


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
    """True when bubblewrap and socat are found and a sandbox really starts, also inside another one: a test runs what
    a maker made that way (§5.5 Y). Checked once per bwrap path."""
    bwrap, socat = which("bwrap"), which("socat")
    if not (bwrap and socat):
        return False
    if bwrap in _sandbox_cache:
        return _sandbox_cache[bwrap]
    try:
        res = subprocess.run([bwrap, *SANDBOX_START, bwrap, *SANDBOX_START, "true"], capture_output=True, timeout=5)
        ok = res.returncode == 0
    except (OSError, subprocess.SubprocessError):
        ok = False
    _sandbox_cache[bwrap] = ok
    return ok


def _pdks() -> dict:
    """PDK folders as ToolRegistry.health() finds them (not copied here). $PDK_ROOT counts only when it is set.
    Each is the real folder: volare gives a link, and the agents' sandbox shows only what the link points to."""
    from factory.blueprint import Blueprint
    from factory.tools import ToolRegistry

    found = ToolRegistry(Blueprint.load()).health()["pdks"]
    return {name: os.path.realpath(path) if path else path for name, path in found.items() if path or name != "PDK_ROOT"}


def _memory_gb() -> float | None:
    try:
        for line in Path("/proc/meminfo").read_text(encoding="utf-8").splitlines():
            if line.startswith("MemTotal:"):
                return round(int(line.split()[1]) / (1024 * 1024), 1)
    except (OSError, ValueError, IndexError):
        return None
    return None


def versions() -> dict[str, str]:
    """What this computer runs, to notice when it changes (DESIGN 7.4): each installed program's version number, and
    each installed process kit's real path (with its git commit when it has one). Never raises.

    Every program is asked with its own VERSION_ARGS, so none opens a window. Each call has VERSION_CALL_S seconds; one
    that is too slow or fails is left out.
    """
    out: dict[str, str] = {}
    try:
        for name in PROGRAMS:
            path = which(name)
            found = _NUMBER.search(_run([path, *VERSION_ARGS[name]])) if path else None
            if found:
                out[name] = found.group(0)
        for name, path in _pdks().items():
            if path:
                out[name] = _kit_version(path)
    except Exception:    # a version check must never stop an order from starting
        return out
    return out


def _run(argv: list[str]) -> str:
    """The text a program prints (stdout and stderr), or "" when it cannot run or does not finish in time."""
    try:
        done = subprocess.run(argv, capture_output=True, text=True, stdin=subprocess.DEVNULL,
                              timeout=VERSION_CALL_S, check=False)
    except (OSError, ValueError, subprocess.SubprocessError):
        return ""
    return done.stdout + done.stderr


def _kit_version(path: str) -> str:
    """A process kit's real path, and its git commit when the kit is a git checkout."""
    real = os.path.realpath(path)
    commit = _run(["git", "-C", real, "rev-parse", "HEAD"]).strip()
    return f"{real} (git {commit})" if _COMMIT.fullmatch(commit) else real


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
            sb_why = "The sandbox is off, so agents' commands and the tests they wrote are not isolated."
        elif sb_ok:
            sb_why = "Agents' commands and tests run in a sandbox that cannot reach other folders or the network."
        else:
            sb_why = "The sandbox is missing, so agents' commands and the tests they wrote are not isolated."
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
                f"{SETUP} --model {form.get('model') or 'MODEL_ID'} "
                "(or give the model's folder when you place the order)"))
        items.append(_item(
            "spice", which("ngspice") is not None, "ngspice",
            "ngspice runs the circuit simulations.", "sudo apt install ngspice"))
        if sandbox_available() and settings.sandbox != "off" and which("ngspice"):
            items.append(_item(
                "cc", shutil.which("cc") is not None, "C compiler",
                "In the sandbox, ngspice needs a small helper that is built on this computer (factory/bin/tmpfile.c).",
                "sudo apt install gcc libc6-dev"))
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
