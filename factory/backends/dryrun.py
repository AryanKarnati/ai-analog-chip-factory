"""Dry-run backend: no model call. Deterministic fake agents that follow the blueprint's sim numbers.

Every random choice comes from random.Random(<string>) built from the seed, the order, the task, the role,
the try, the approach, and the council step/seat, so the same inputs always give the same answer.
"""
from __future__ import annotations

import json
import os
import random
import time
from functools import lru_cache
from typing import Callable

from factory.contracts import (
    COUNCIL_CAP_OPTIONS,
    BLUEPRINT_JSON,
    AgentCall,
    AgentConfig,
    AgentResult,
    Settings,
)

_SLICES = 4
_DEFAULT_OPTIONS = ["keep the leading option", "switch to the runner-up"]


@lru_cache(maxsize=1)
def _blueprint_sim() -> dict:
    with open(BLUEPRINT_JSON, encoding="utf-8") as f:
        return json.load(f)["sim"]


def _default_sim() -> dict:
    return json.loads(json.dumps(_blueprint_sim()))  # a private copy


_TEST_TEMPLATE = '''"""Dry-run check (written by the dry-run checker): the number dryrun_ok must be 1."""
__CANARY_LINE__
import json
import os
import sys

TASK = __TASK__
TRY = __TRY__


def main():
    path = os.environ.get("FACTORY_RESULT", "result.json")
    with open(path, encoding="utf-8") as f:
        result = json.load(f)
    value = None
    for number in result.get("numbers", []) or []:
        if isinstance(number, dict) and number.get("name") == "dryrun_ok":
            value = number.get("value")
            break
    passed = value == 1
    case = "" if passed else "dryrun_ok was " + str(value) + " on try " + str(TRY)
    print(json.dumps({"pass": passed, "metrics": {"dryrun_ok": value}, "case": case}))
    return 0 if passed else 1


if __name__ == "__main__":
    sys.exit(main())
'''


def _pause(call: AgentCall, seconds: float) -> bool:
    """Sleep for `seconds`, stopping early when the lease is lost. True when the call was cancelled."""
    if call.cancel is not None:
        return bool(call.cancel.wait(seconds))
    time.sleep(seconds)
    return False


def _test_file(task_id: str, try_n, canary: str | None) -> str:
    text = _TEST_TEMPLATE.replace("__TASK__", json.dumps(task_id)).replace("__TRY__", json.dumps(try_n))
    line = ""
    if canary is not None:
        line = "# canary: " + str(canary).replace("\n", " ")
    return text.replace("__CANARY_LINE__", line)


class DryRunBackend:
    name = "dryrun"

    def __init__(self, cfg: AgentConfig, settings: Settings, sim: dict | None = None):
        self.cfg = cfg
        self.settings = settings
        self.family = cfg.family
        self.sim = sim if sim is not None else _default_sim()

    # ------------------------------------------------------------------ dispatch

    def run(self, call: AgentCall, on_event: Callable[[str], None] | None = None) -> AgentResult:
        started = time.monotonic()
        call.workdir.mkdir(parents=True, exist_ok=True)
        try:
            if call.role == "maker":
                result = self._maker(call, on_event)
            elif call.role == "checker":
                result = self._checker(call)
            elif call.role == "redteam":
                result = AgentResult(ok=True, data={"pass": True, "findings": [], "case": ""}, text="dry run: passed")
            elif call.role == "council":
                result = self._council(call)
            else:
                result = AgentResult(ok=False, error=f"dryrun backend has no role {call.role!r}")
        except Exception as e:  # a dry run should never take the loop down silently
            result = AgentResult(ok=False, error=f"dryrun error: {e}")
        result.duration_s = time.monotonic() - started
        result.cost_usd = float(self.settings.dryrun_cost_usd)   # every call costs the same simulated amount
        self._transcript(call, result)
        return result

    def _transcript(self, call: AgentCall, result: AgentResult) -> None:
        """A short plain transcript.txt in the workdir: what the dry run did. No tool calls, no hidden content."""
        lines = [
            f"dry run: {call.role} for {call.task_id}, try {call.meta.get('try', 1)}"
            + (f", approach {call.meta['approach']}" if "approach" in call.meta else ""),
            "result: " + ("ok" if result.ok else "failed: " + str(result.error or "no answer")),
        ]
        if result.ok and isinstance(result.data, dict) and call.role == "maker":
            pages = sorted({str(n.get("page") or "orders") for n in result.data.get("numbers") or []
                            if isinstance(n, dict)})
            lines.append("posted numbers to: " + (", ".join(pages) if pages else "no page"))
        lines.append(f"cost: {float(result.cost_usd):.2f} usd (simulated)")
        (call.workdir / "transcript.txt").write_text("\n".join(lines) + "\n", encoding="utf-8")

    @staticmethod
    def _number_page(writes) -> str | None:
        """Where the dry run posts its numbers: orders if the task writes it, else the first writable page.

        No "writes" key at all (a direct call without a task) keeps the old behaviour: orders. An explicit empty
        list means the task may write no page, so no numbers."""
        if writes is None:
            return "orders"
        pages = [str(w) for w in writes]
        if not pages:
            return None
        return "orders" if "orders" in pages else pages[0]

    def _rng(self, call: AgentCall) -> random.Random:
        m = call.meta
        key = "|".join(
            str(x)
            for x in (
                self.settings.dryrun_seed,
                call.order_id,
                call.task_id,
                call.role,
                m.get("try", 1),
                m.get("approach", 0),
                m.get("council_step", ""),
                m.get("seat", ""),
            )
        )
        if m.get("round"):                 # each council round draws afresh (older keys stay as they were)
            key += f"|round{m['round']}"
        return random.Random(key)

    # ------------------------------------------------------------------ maker

    def _maker(self, call: AgentCall, on_event) -> AgentResult:
        m = call.meta
        rng = self._rng(call)
        kind = m.get("kind", "make")
        try_n = m.get("try", 1)
        approach = m.get("approach", 0)
        rung = m.get("rung") or "guess"
        sim = self.sim

        # sleep: blueprint duration, jittered, scaled to dry-run wall time
        duration = sim["duration"].get(kind, sim["duration"]["make"])
        jitter = float(sim.get("jitter", 0.0))
        total = duration * (1 + jitter * (2 * rng.random() - 1)) * self.settings.dryrun_speed
        for i in range(_SLICES):
            if _pause(call, max(total, 0.0) / _SLICES):
                return AgentResult(ok=False, error="cancelled: the lease was lost")
            if on_event:
                on_event(f"working {int(100 * (i + 1) / _SLICES)}%")

        # fail: only while try < maxTries, so the last try always passes
        max_tries = sim.get("maxTries", self.settings.max_tries)
        fail = try_n < max_tries and rng.random() < sim["fail"].get(kind, 0.0)

        # outputs
        outputs = call.workdir / "outputs"
        outputs.mkdir(parents=True, exist_ok=True)
        (outputs / "dryrun.json").write_text(
            json.dumps({"ok": not fail, "task": call.task_id, "try": try_n, "approach": approach}, indent=2),
            encoding="utf-8",
        )

        estimate = round(rng.uniform(0.5, 2.0), 4)
        page = self._number_page(m.get("writes"))
        numbers = [
            {"name": "dryrun_ok", "value": 0 if fail else 1},
            {"name": "estimate", "value": estimate, "unit": "a.u.", "rung": rung},
        ] if page is not None else []
        for number in numbers:
            number["page"] = page
        library = []
        if kind == "lab":
            library.append({"name": f"{call.task_id}-block", "description": "Dry-run block"})

        requests = []
        if kind != "lab" and rng.random() < self.settings.dryrun_request_rate:
            requests.append({
                "kind": "block",
                "title": f"Dry-run block for {call.task_id}",
                "detail": "A block the dry run pretends is missing.",
            })

        council_rule = m.get("council_rule")
        decision_needed = None
        if (
            council_rule
            and try_n == 1
            and approach == 0
            and not m.get("decision")
            and rng.random() < 0.25
        ):
            decision_needed = {"question": council_rule, "options": list(_DEFAULT_OPTIONS)}

        summary = (
            f"Dry run of {call.task_id} on try {try_n}: "
            + ("the made output failed its check on purpose." if fail else "made a placeholder output that passes.")
        )
        data = {
            "summary": summary,
            "numbers": numbers,
            "artifacts": ["outputs/dryrun.json"],
            "library": library,
            "requests": requests,
            "tools": [],
            "journal": [],
            "decision_needed": decision_needed,
        }
        return AgentResult(ok=True, data=data, text=summary, cost_usd=0.0)

    # ------------------------------------------------------------------ checker

    def _checker(self, call: AgentCall) -> AgentResult:
        m = call.meta
        open_dir = call.workdir / "tests" / "open"
        hidden_dir = call.workdir / "tests" / "hidden"
        open_dir.mkdir(parents=True, exist_ok=True)
        hidden_dir.mkdir(parents=True, exist_ok=True)
        try_n = m.get("try", 1)
        (open_dir / "test_open.py").write_text(_test_file(call.task_id, try_n, None), encoding="utf-8")
        (hidden_dir / "test_hidden.py").write_text(
            _test_file(call.task_id, try_n, m.get("canary") or ""), encoding="utf-8"
        )
        data = {
            "open_description": "Checks that the dry-run number dryrun_ok is 1.",
            "hidden_description": "Checks the same number again, with a sealed part.",
            "requests": [],
        }
        return AgentResult(ok=True, data=data, text="dry run: tests written")

    # ------------------------------------------------------------------ council

    @staticmethod
    def _council_pick(rng, options: list) -> str:
        """A dry-run seat's pick. At the spend cap it leans like a sensible person: mostly more budget, sometimes
        another approach or the fallback, rarely parking the order. Other questions: any option, evenly."""
        if list(options) == list(COUNCIL_CAP_OPTIONS):
            return rng.choices(options, weights=[0.55, 0.25, 0.15, 0.05])[0]
        return rng.choice(options)

    def _council(self, call: AgentCall) -> AgentResult:
        m = call.meta
        rng = self._rng(call)
        step = m.get("council_step") or "answer"
        options = list(m.get("options") or []) or ["none"]
        if step == "answer":
            choice = self._council_pick(rng, options)
            data = {"choice": choice, "argument": f"Dry run: {choice} is the sensible pick."}
        elif step == "rank":
            labels = list(m.get("labels") or [])
            rng.shuffle(labels)
            data = {"ranking": labels}
        elif step == "vote":
            data = {"choice": self._council_pick(rng, options), "reopen": []}
        else:
            return AgentResult(ok=False, error=f"dryrun council has no step {step!r}")
        return AgentResult(ok=True, data=data, text=json.dumps(data))
