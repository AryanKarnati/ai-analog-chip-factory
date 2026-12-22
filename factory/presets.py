"""Order presets, the order form (DESIGN.md §8.2.1) and the two settings presets (dryrun, live)."""
from __future__ import annotations

import copy
import math
from pathlib import Path

from factory.contracts import LIVE_PRESET, Settings

# The blueprint's factory: 10 maker loops, and several unlike approaches at once. "Several" is read as 3, the least.
BLUEPRINT_LOOPS = 10
BLUEPRINT_APPROACHES = 3
FEWER_NOTE = ("The blueprint's factory runs 10 loops with several approaches at once. Fewer cost less and take longer. "
              "Change this in Settings.")

GIVE_UP_ORDER = ["users per chip", "tokens/J", "context length", "tokens/s"]

ORDER1: dict = {
    "name": "Order 1 — Llama 3.1 8B",
    "preset": "order1",
    "model": "meta-llama/Llama-3.1-8B",
    "decoding": "greedy",
    "targets": {
        "tokens_per_s": 20000,
        "context_len": 131072,
        "users_per_chip": 1,
        "tokens_per_j": None,
        "accuracy_floor": 0.99,
    },
    "budget_usd": None,
    "process_candidates": [],
    "adapters_allowed": False,
    "give_up_first": list(GIVE_UP_ORDER),
    "notes": "",
}

PILOT: dict = {
    "name": "Pilot — tiny model on IHP SG13G2",
    "preset": "pilot",
    "model": "roneneldan/TinyStories-1M",
    "decoding": "greedy",
    "targets": {
        "tokens_per_s": 1000,
        "context_len": 256,
        "users_per_chip": 1,
        "tokens_per_j": None,
        "accuracy_floor": 0.99,
    },
    "budget_usd": None,
    "process_candidates": ["IHP SG13G2 (open PDK)"],
    "adapters_allowed": False,
    "give_up_first": ["tokens/s", "context length"],
    "notes": "",
}

PRESETS: dict[str, dict] = {"order1": ORDER1, "pilot": PILOT}

SETTINGS_PRESETS: dict[str, dict] = {
    "dryrun": Settings().to_dict(),
    "live": Settings.from_dict({**Settings().to_dict(), **copy.deepcopy(LIVE_PRESET)}).to_dict(),
}


def _split_candidates(value) -> list[str]:
    """The dashboard sends a text box ("a, b" or one per line); the API also accepts a list."""
    if value is None:
        return []
    if isinstance(value, str):
        parts = value.replace("\n", ",").split(",")
        return [p.strip() for p in parts if p.strip()]
    return [str(v).strip() for v in value if str(v).strip()]


def _number(name: str, value, low: float = 0.0, high: float | None = None, whole: bool = False):
    """A number of the form, or None when it is left empty. ValueError in plain words for anything else."""
    if value is None or value == "":
        return None
    ok = isinstance(value, (int, float)) and not isinstance(value, bool) and math.isfinite(value) and value > low
    if not ok or (high is not None and value > high) or (whole and value != int(value)):
        kind = "a whole number" if whole else "a number"
        raise ValueError(f"{name} must be {kind} above {low:g}{f' and at most {high:g}' if high is not None else ''}.")
    return int(value) if whole else value


def order_form(body: dict) -> dict:
    """Fill a posted order form from its preset. Missing (or null) top-level fields take the preset's value;
    targets merge key by key; give_up_first may be a list, a comma-separated string or the dashboard's checkbox
    (True = the preset's list). model_path is a folder with the model's files, or None."""
    body = dict(body or {})
    preset_name = body.get("preset") or "order1"
    if preset_name not in PRESETS:
        raise ValueError(f"There is no preset named {preset_name!r}. Use order1 or pilot.")
    base = copy.deepcopy(PRESETS[preset_name])
    form: dict = {}
    for key in ("name", "model", "decoding", "budget_usd", "adapters_allowed", "notes"):
        v = body.get(key)
        form[key] = base[key] if v is None else v
    form["preset"] = preset_name
    targets = dict(base["targets"])
    for k, v in (body.get("targets") or {}).items():
        targets[k] = v
    for key, high, whole in (("tokens_per_s", None, False), ("context_len", None, True),
                             ("users_per_chip", None, True), ("tokens_per_j", None, False), ("accuracy_floor", 1, False)):
        if key in targets:
            targets[key] = _number(f"targets.{key}", targets[key], high=high, whole=whole)
    form["targets"] = targets
    form["budget_usd"] = _number("budget_usd", form["budget_usd"])
    form["process_candidates"] = _split_candidates(
        body["process_candidates"] if body.get("process_candidates") is not None else base["process_candidates"])
    gu = body.get("give_up_first")
    if gu is None:
        form["give_up_first"] = base["give_up_first"]
    elif isinstance(gu, bool):
        form["give_up_first"] = list(GIVE_UP_ORDER) if gu else []
    elif isinstance(gu, str):
        form["give_up_first"] = [p.strip() for p in gu.split(",") if p.strip()]
    else:
        form["give_up_first"] = [str(x) for x in gu]
    path = body.get("model_path")
    path = path.strip() if isinstance(path, str) else ""
    folder = Path(path).expanduser().absolute() if path else None
    if folder and not folder.is_dir():
        raise ValueError(f"There is no folder at {path}.")
    form["model_path"] = str(folder) if folder else None
    form["adapters_allowed"] = bool(form["adapters_allowed"])
    if not form["name"]:
        form["name"] = base["name"]
    form["notes"] = form["notes"] or ""
    return form


def start_lines(settings: Settings) -> list[str]:
    """What the Start box of a live order says: the loops, the approaches, and the spend limits, in plain sentences."""
    lines = [f"Loops working at once: {settings.pool_size}. Approaches each try makes: {settings.approaches}."]
    if settings.pool_size < BLUEPRINT_LOOPS or settings.approaches < BLUEPRINT_APPROACHES:
        lines.append(FEWER_NOTE)
    limit = f"${settings.order_cap_usd:.2f}" if settings.order_cap_usd > 0 else "no limit (none is set)"
    lines.append(f"Each task run may spend ${settings.cap_usd:.2f}. The whole order may spend {limit}.")
    return lines
