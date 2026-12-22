"""ToolRegistry: the Tools page, ruler locks and health checks (DESIGN.md §7).

A tool is a script or program a task uses. Makers may change the "maker tools" listed in the
blueprint's makerTools; every other tool is a ruler, changed only by its builders or a council vote.
"""
from __future__ import annotations

import hashlib
import json
import os
import shutil
from pathlib import Path
from typing import Any

from factory import contracts

BUILTIN_DIR = Path(__file__).resolve().parent / "builtin"

# Tools the agents run themselves (their own web search). Never copied, never missing, never changed (DESIGN §5.5 A).
AGENT_TOOLS: dict[str, str] = {
    "search-papers": "Agents search the web themselves (WebSearch, WebFetch).",
}

TOOL_INFO: dict[str, str] = {
    "trace-model": "Traces a neural network into its list of operations, with tensor shapes.",
    "compare-to-reference": "Compares saved outputs with the reference's, exactly or within a tolerance.",
    "profile-ranges": "Measures the value range of each layer's activations and names the outlier channels.",
    "physics-budget": "Works out the physical limits (noise, converter energy, settling, density) and checks targets against them.",
    "system-model": "A system model of host, chip and power that checks the targets end to end.",
    "trace-requirements": "Checks that every requirement traces to a task and a test, and finds contradictions.",
    "score-hidden-set": "Scores a candidate's answers on a hidden set: agreement, flips and divergence.",
    "run-reference": "Runs the reference model from its seed so every saved number can be rerun exactly.",
    "seal-tests": "Splits test items into open and hidden parts with a seeded draw that replays exactly.",
    "inject-error": "Injects a modelled error (noise, rounding, defects) into the model and records the accuracy.",
    "search-papers": "Searches published papers and reports for chip and process numbers and their sources.",
    "read-pdk": "Summarises a process design kit: model files, check decks, layer maps and pad libraries.",
    "size-from-tables": "Sizes a circuit from the device tables in the process kit.",
    "draw-cell": "Draws a layout cell in GDSII from a sized circuit.",
    "check-rules": "Runs a KLayout design-rule (DRC) deck on a layout and counts the violations.",
    "extract-wiring": "Runs a KLayout extraction or LVS deck to pull the wiring out of a layout.",
    "precheck-gds": "Prechecks a GDSII file: header, checksums, a top cell and the basic rules.",
    "cost-model": "Adds up the cost from quotes and published ranges.",
    "yield-model": "Estimates the die yield and the escape rate from the defect density.",
    "fold-and-round": "Folds the model's weights and rounds them to the chip's number formats.",
    "chip-sim": "Simulates the chip's event and token timing at block level.",
    "sim-vs-spice": "Compares the chip simulator with SPICE on sampled sub-circuits.",
    "check-settling": "Measures how long a node takes to settle inside a band around its final value.",
    "spice-optimize": "Sizes and tunes a circuit by running SPICE.",
    "fit-block-model": "Fits a fast behavioural model of a block to its SPICE or extracted results.",
    "run-corners": "Runs an ngspice netlist over process corners and temperatures and collects the measurements.",
    "check-em": "Checks current density against the electromigration limits.",
    "compile-weights": "Turns the rounded weights into the geometry of the arrays.",
    "read-back-weights": "Reads the weights back out of the compiled geometry, level by level.",
    "build-padring": "Builds the pad ring from the process kit's pad library.",
    "check-esd": "Checks ESD discharge paths and latch-up rules against the foundry's rules.",
    "plan-package": "Plans the package: bond wires and the signal map from die to package.",
    "place-chip": "Places the blocks on the floorplan and checks that each die fits one reticle.",
    "inject-defects": "Plants random array defects in the fault simulation.",
    "estimate-yield": "Estimates the yield behind each target, using the error bars.",
    "finish-chip": "Adds the fill and the seal ring to the final GDSII file.",
    "check-power-grid": "Checks supply drop, current density and heat on the power grid.",
    "xor-layout": "XORs two layout files layer by layer and counts what differs.",
    "submit-tapeout": "Packages the tapeout files and submits them to the foundry.",
    "compare-checksum": "Compares the checksums the foundry holds with the signed ones.",
}


def _sha256(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def _field(task: Any, key: str) -> Any:
    return task.get(key) if isinstance(task, dict) else getattr(task, key, None)


def _index_problem(path: Path) -> str | None:
    """Whether dest/tools.json can be read as a JSON object. Its contents are never trusted."""
    if not path.is_file():
        return "tools.json is missing from the tools folder"
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, UnicodeDecodeError, ValueError) as exc:
        return f"tools.json is malformed ({exc.__class__.__name__})"
    if not isinstance(data, dict):
        return "tools.json is malformed (not an object)"
    return None


def _ruler_problem(name: str, folder: Path, want: str) -> str | None:
    if folder.is_symlink():
        return f"{name} (file changed)"
    if not folder.is_dir():
        return f"{name} (file is missing)"
    entries = sorted(folder.iterdir())
    if not entries:
        return f"{name} (file is missing)"
    for path in entries:
        if path.is_symlink() or not path.is_file():
            return f"{name} (file changed)"
        try:
            if _sha256(path) != want:
                return f"{name} (file changed)"
        except OSError:
            return f"{name} (file changed)"
    return None


class ToolRegistry:
    """Knows every tool the blueprint names, which ones are rulers, and who may change them."""

    def __init__(self, blueprint, builtin_dir: Path | None = None, runs_dir: Path | None = None):
        self._tasks = list(blueprint.raw.get("tasks", []))
        self._tool_builders: dict = dict(blueprint.raw.get("toolBuilders") or {})
        self._makers = set(blueprint.maker_tools)
        self._builtin = Path(builtin_dir) if builtin_dir is not None else BUILTIN_DIR
        self._runs = Path(runs_dir) if runs_dir is not None else contracts.RUNS_DIR
        self._names: list[str] = []
        for task in self._tasks:
            for name in task.get("tools") or []:
                if name not in self._names:
                    self._names.append(name)

    def names(self) -> list[str]:
        """Every tool named in any task's tools, in blueprint order."""
        return list(self._names)

    def is_ruler(self, name: str) -> bool:
        """A tool that a lab task added (DESIGN.md §7.2) is not in the blueprint, so it is no ruler."""
        return name in self._names and name not in self._makers

    def builders(self, name: str) -> list[str]:
        """The tasks that may build or change the tool: blueprint toolBuilders[name] (DESIGN §5.5 A)."""
        return list((self._tool_builders or {}).get(name, []))

    def description(self, name: str) -> str:
        return AGENT_TOOLS.get(name) or TOOL_INFO.get(name, "")

    def builtin_path(self, name: str) -> Path | None:
        path = self._builtin / (name.replace("-", "_") + ".py")
        return path if path.is_file() else None

    def seed_entries(self) -> list[dict]:
        """The starting entries for the tools page, one per tool."""
        out = []
        for name in self._names:
            if name in AGENT_TOOLS:
                out.append({
                    "name": name, "description": self.description(name), "ruler": self.is_ruler(name),
                    "builders": self.builders(name), "maker_tool": not self.is_ruler(name), "agent": True,
                    "status": "ready", "path": None, "sha256": None,
                })
                continue
            path = self.builtin_path(name)
            out.append({
                "name": name,
                "description": self.description(name),
                "ruler": self.is_ruler(name),
                "builders": self.builders(name),
                "maker_tool": not self.is_ruler(name),
                "agent": False,
                "status": "ready" if path else "missing",
                "path": str(path) if path else None,
                "sha256": _sha256(path) if path else None,
            })
        return out

    def materialize(self, order_id: str, store, dest: Path, names: list[str]) -> dict:
        """Copy each tool's current file into dest/<tool>/<file>. Returns {"index", "expected"}.

        The file is the tools page's latest path when that file exists, else the built-in one. A relative page path
        is taken from runs/<order_id>/ (where the engine stores maker-built tools), not from the current directory.
        Each tool has its own folder, so two tools with the same file name never collide. "index" is the tools.json
        record (informational: verify_rulers never trusts it). "expected" maps each ready ruler to the sha256 the
        caller must keep in memory: the tools page's value["sha256"] when present, else the hash of the source file.
        """
        dest = Path(dest)
        dest.mkdir(parents=True, exist_ok=True)
        index: dict[str, dict] = {}
        expected: dict[str, str] = {}
        for name in names:
            if name in AGENT_TOOLS:   # the agents' own search: nothing to copy, nothing to check
                index[name] = {"description": self.description(name), "ruler": self.is_ruler(name),
                               "builders": self.builders(name), "maker_tool": not self.is_ruler(name), "agent": True,
                               "status": "ready", "path": None, "sha256": None, "file": None}
                continue
            entry = store.latest(order_id, "tools", name)
            value = entry.value if entry is not None and isinstance(entry.value, dict) else {}
            page_path = value.get("path")
            src: Path | None = None
            if page_path:
                candidate = Path(page_path)
                if not candidate.is_absolute():
                    candidate = self._runs / order_id / candidate
                if candidate.is_file():
                    src = candidate
            if src is None:
                src = self.builtin_path(name)
            ruler = self.is_ruler(name)
            rec = {"description": value.get("description") or self.description(name), "ruler": ruler,
                   "builders": self.builders(name) or value.get("builders") or [], "maker_tool": not ruler, "agent": False,
                   "status": "missing", "path": None, "sha256": None, "file": None}
            if src is not None:
                folder = dest / name
                if folder.is_dir() and not folder.is_symlink():
                    shutil.rmtree(folder)
                elif folder.exists() or folder.is_symlink():
                    folder.unlink()
                folder.mkdir(parents=True)
                target = folder / src.name
                shutil.copyfile(src, target)
                target.chmod(0o444 if ruler else 0o644)
                registered = value.get("sha256") or _sha256(src)
                if ruler:
                    expected[name] = registered
                rec.update(status="ready", path=str(src), sha256=registered, file=f"{name}/{src.name}")
            index[name] = rec
        (dest / "tools.json").write_text(json.dumps(index, indent=2, sort_keys=True) + "\n")
        return {"index": index, "expected": expected}

    def verify_rulers(self, dest: Path, expected: dict[str, str]) -> list[str]:
        """Plain clauses naming each problem with the rulers in dest. Empty list means all clear.

        expected maps ruler name to its sha256, as returned by materialize. Every regular file in dest/<name>/ must
        match it, so a maker cannot hide a change by editing tools.json or adding a second copy. dest/tools.json is
        read only to report whether it is readable. Nothing here raises.
        """
        dest = Path(dest)
        problems: list[str] = []
        index_problem = _index_problem(dest / "tools.json")
        if index_problem:
            problems.append(index_problem)
        for name in sorted(expected):
            problem = _ruler_problem(name, dest / name, expected[name])
            if problem:
                problems.append(problem)
        return problems

    def may_change(self, task_def, tool_name: str) -> bool:
        """DESIGN.md §7.2: the task lists the tool and writes "tools"; a ruler also needs the task to be its builder."""
        tools = _field(task_def, "tools") or ()
        writes = _field(task_def, "writes") or ()
        if tool_name not in tools or "tools" not in writes:
            return False
        if self.is_ruler(tool_name):
            return _field(task_def, "id") in self.builders(tool_name)
        return True

    def health(self) -> dict:
        """Which programs, process kits and sandbox tools this machine has. A missing one is None."""
        from factory import machine

        def found(path) -> str | None:
            return str(path) if path else None

        claude = os.environ.get("CLAUDE_CODE_BIN") or "claude"
        programs = {
            "ngspice": found(machine.which("ngspice")),
            "klayout": found(machine.which("klayout")),
            "magic": found(machine.which("magic")),
            "netgen": found(machine.which("netgen")),
            "claude": found(machine.which(claude)),
            "gemini": found(machine.which("gemini")),
        }
        pdk_root = os.environ.get("PDK_ROOT") or None
        sky = None
        for cand in ([Path(pdk_root) / "sky130A"] if pdk_root else []) + [Path.home() / ".volare" / "sky130A"]:
            if cand.is_dir():
                sky = cand
                break
        ihp = Path.home() / "pdk" / "IHP-Open-PDK" / "ihp-sg13g2"
        pdks = {
            "sky130A": found(sky),
            "ihp-sg13g2": found(ihp if ihp.is_dir() else None),
            "PDK_ROOT": pdk_root,
        }
        sandbox = {
            "bwrap": found(machine.which("bwrap")),
            "socat": found(machine.which("socat")),
            "available": bool(machine.sandbox_available()),
        }
        return {"programs": programs, "pdks": pdks, "sandbox": sandbox}
