"""`python -m factory setup` (DESIGN.md §7.4): prepares this machine without root, inside the repo.

Sandbox: bubblewrap and socat unpacked from the Debian/Ubuntu archive into .tools/.
Lab: a venv in .lab/ with the lab packages (torch from the CPU index).
Model: a Hugging Face model's files into models/<id>/.
`run` (subprocess.run-like) and `say` (print-like) are parameters so tests need no network.
"""
from __future__ import annotations

import os
import shutil
import subprocess
import sys
from pathlib import Path

from factory import contracts, machine

SANDBOX_HINT = "sudo apt install bubblewrap socat"
TORCH_INDEX = "https://download.pytorch.org/whl/cpu"
LAB_PIP = ("numpy", "scipy", "matplotlib", "transformers", "safetensors", "gdstk", "klayout", "huggingface_hub")

# The model download runs inside the lab Python (it has huggingface_hub). Exit codes say what went wrong.
_MODEL_SCRIPT = r'''
import sys
from huggingface_hub import list_repo_files, hf_hub_download
from huggingface_hub.utils import GatedRepoError, RepositoryNotFoundError
repo, dest = sys.argv[1], sys.argv[2]
try:
    files = list_repo_files(repo)
except GatedRepoError:
    sys.exit(3)
except RepositoryNotFoundError:
    sys.exit(4)
weights = [f for f in files if f.endswith(".safetensors")] or [f for f in files if f.endswith(".bin")]
if not weights:
    sys.exit(5)
extra = [f for f in files if f.endswith((".json", ".txt", ".model")) or "tokenizer" in f.lower()]
for f in dict.fromkeys(weights + extra):
    hf_hub_download(repo, f, local_dir=dest)
'''

MODEL_ERRORS = {
    3: "The model {m} is gated. Accept its licence on huggingface.co with your account, then run setup again "
       "after `huggingface-cli login`.",
    4: "There is no model named {m} on Hugging Face. Check the name, which looks like owner/model.",
    5: "The model {m} has no safetensors or .bin weights, so the factory cannot load it.",
}


def setup_sandbox(run=subprocess.run, say=print) -> bool:
    """Make bubblewrap and socat available to the agents' shell commands."""
    if machine.sandbox_available():
        say("The sandbox is already available (bubblewrap and socat start).")
        return True
    if not (shutil.which("apt-get") and shutil.which("dpkg-deb")):
        say(f"Starting the sandbox setup, but this system has no apt-get. Install it with: {SANDBOX_HINT}")
        return False
    say("Starting the sandbox setup: unpacking bubblewrap and socat into .tools/ (no root needed).")
    tools = contracts.TOOLS_DIR
    debs, root, bin_ = tools / "debs", tools / "root", tools / "bin"
    for d in (debs, root, bin_):
        d.mkdir(parents=True, exist_ok=True)
    res = run(["apt-get", "download", "bubblewrap", "socat", "libwrap0"], cwd=str(debs),
              capture_output=True, text=True)
    if res.returncode != 0:
        say(f"Could not download the packages from the archive. Install the sandbox with: {SANDBOX_HINT}")
        return False
    for deb in sorted(debs.glob("*.deb")):
        run(["dpkg-deb", "-x", str(deb), str(root)], capture_output=True, text=True)
    bwrap_real = root / "usr" / "bin" / "bwrap"
    socat_real = root / "usr" / "bin" / "socat1"
    if not socat_real.exists():
        socat_real = root / "usr" / "bin" / "socat"
    if not (bwrap_real.exists() and socat_real.exists()):
        say(f"The unpacked files are incomplete. Install the sandbox with: {SANDBOX_HINT}")
        return False
    wrap_lib = next(root.rglob("libwrap.so.0"), None)
    lib_rel = wrap_lib.parent.relative_to(root) if wrap_lib else Path("usr/lib")
    link = bin_ / "bwrap"
    if link.is_symlink() or link.exists():
        link.unlink()
    os.symlink(os.path.relpath(bwrap_real, bin_), link)
    socat = bin_ / "socat"
    socat_rel = os.path.relpath(socat_real, bin_)
    socat.write_text(
        "#!/bin/sh\n"
        "here=$(cd \"$(dirname \"$0\")\" && pwd)\n"
        f"LD_LIBRARY_PATH=\"$here/../root/{lib_rel.as_posix()}${{LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}}\"\n"
        "export LD_LIBRARY_PATH\n"
        f"exec \"$here/{socat_rel}\" \"$@\"\n", encoding="utf-8")
    socat.chmod(0o755)
    checks = {"bwrap": [str(link), *machine.SANDBOX_START, "true"], "socat": [str(socat), "-V"]}
    for name, argv in checks.items():
        try:
            ok = run(argv, capture_output=True, text=True).returncode == 0
        except OSError:
            ok = False
        if not ok:
            say(f"{name} was unpacked but does not start here. Install the sandbox with: {SANDBOX_HINT}")
            return False
    machine._sandbox_cache.clear()
    say("The sandbox is ready: bubblewrap and socat start from .tools/bin.")
    return True


def setup_lab(run=subprocess.run, say=print) -> bool:
    """Make .lab/ with the lab packages. Needs about 2 GB of disk for torch and the rest."""
    lab = contracts.LAB_DIR
    py = lab / "bin" / "python"
    say("The lab needs about 2 GB of disk space for torch and the other packages.")
    if not py.exists():
        say("Starting: making the lab Python in .lab/.")
        res = run([sys.executable, "-m", "venv", str(lab)], capture_output=True, text=True)
        if res.returncode != 0 or not py.exists():
            say("Could not make the lab Python. Check that python3-venv is installed.")
            return False
        say("The lab Python is made.")
    say("Starting: installing torch (CPU build).")
    res = run([str(py), "-m", "pip", "install", "torch", "--index-url", TORCH_INDEX], capture_output=True, text=True)
    if res.returncode != 0:
        say("Could not install torch. Check the network, then run setup --lab again.")
        return False
    say("Torch is installed. Starting: installing the other lab packages.")
    res = run([str(py), "-m", "pip", "install", *LAB_PIP], capture_output=True, text=True)
    if res.returncode != 0:
        say("Could not install the lab packages. Check the network, then run setup --lab again.")
        return False
    say("The lab packages are installed.")
    return True


def setup_model(model_id: str, run=subprocess.run, say=print) -> bool:
    """Fetch a model's weights and small files from Hugging Face into models/<id>/."""
    py = contracts.LAB_DIR / "bin" / "python"
    if not py.exists():
        say("Could not fetch the model: the lab is not set up yet. Run: " + machine.SETUP + " --lab")
        return False
    dest = machine.model_folder(model_id)
    say(f"Starting: fetching {model_id} into {dest}.")
    res = run([str(py), "-c", _MODEL_SCRIPT, model_id, str(dest)], capture_output=True, text=True)
    if res.returncode != 0:
        say(MODEL_ERRORS.get(res.returncode, "Could not fetch {m}. Check the network and the name.").format(m=model_id))
        say(f"Failed: the model {model_id} was not fetched.")
        return False
    say(f"The model {model_id} is in {dest}.")
    return True


def run_setup(sandbox: bool, lab: bool, model: str | None, run=subprocess.run, say=print) -> int:
    """Run the chosen steps in order. Returns 0 when all succeeded, else 1."""
    ok = True
    if sandbox:
        ok = setup_sandbox(run, say) and ok
    if lab:
        ok = setup_lab(run, say) and ok
    if model:
        ok = setup_model(model, run, say) and ok
    return 0 if ok else 1
