"""Loads the blueprint (parallel/src/data.json) and computes its work graph exactly as parallel/src/graph.js does."""
from __future__ import annotations

import copy
import json
from collections import deque
from pathlib import Path

from factory.contracts import BLUEPRINT_JSON, TaskDef


def _topo_order(tasks: list[TaskDef]) -> tuple[list[str], list[str]]:
    """Task ids with every need before its feed, plus the ids stuck in (or behind) a cycle."""
    ids = {t.id for t in tasks}
    need_sets = {t.id: {n for n in t.needs if n in ids} for t in tasks}
    feeds: dict[str, list[str]] = {i: [] for i in ids}
    for tid, needs in need_sets.items():
        for n in needs:
            feeds[n].append(tid)
    left = {tid: len(needs) for tid, needs in need_sets.items()}
    queue = deque(t.id for t in tasks if left[t.id] == 0)
    order: list[str] = []
    while queue:
        cur = queue.popleft()
        order.append(cur)
        for f in feeds[cur]:
            left[f] -= 1
            if left[f] == 0:
                queue.append(f)
    stuck = sorted(tid for tid, k in left.items() if k > 0)
    return order, stuck


class Blueprint:
    """The blueprint as data: tasks, stages, pages, tools and simulation settings."""

    def __init__(self, raw: dict) -> None:
        self.raw: dict = raw
        self.meta: dict = raw["meta"]
        self.task_list: list[TaskDef] = [TaskDef.from_dict(t) for t in raw["tasks"]]
        self.tasks: dict[str, TaskDef] = {t.id: t for t in self.task_list}
        self.stage_order: list[str] = [s["id"] for s in raw["stages"]]
        self.stages: dict[str, dict] = {s["id"]: s for s in raw["stages"]}
        self.maker_tools: set[str] = set(raw["makerTools"])
        self.sim: dict = raw["sim"]
        self.pool_loops: list = raw["pool"]["loops"]

    @classmethod
    def load(cls, path: Path | str | None = None) -> "Blueprint":
        """Read the blueprint JSON (default: contracts.BLUEPRINT_JSON)."""
        p = Path(path) if path is not None else BLUEPRINT_JSON
        return cls(json.loads(p.read_text(encoding="utf-8")))

    def tool_names(self) -> list[str]:
        """Every tool any task lists, sorted."""
        return sorted({tool for t in self.task_list for tool in t.tools})

    def is_ruler(self, name: str) -> bool:
        """A ruler is a tool of the blueprint that the maker may never change (checksum-locked)."""
        return name in self.tool_names() and name not in self.maker_tools

    def tool_builders(self, name: str) -> list[str]:
        """Tasks that may build the tool, as exported in the blueprint's toolBuilders (empty if none)."""
        return list(self.raw.get("toolBuilders", {}).get(name, []))

    def req_ids(self) -> list[str]:
        """Every requirement id any task cites, sorted."""
        return sorted({r for t in self.task_list for r in t.req})

    def validate(self) -> list[str]:
        """Return a list of error strings; empty when the blueprint is consistent."""
        errors: list[str] = []
        pages = {p["id"] for p in self.raw["pages"]}
        for t in self.task_list:
            for dep in t.needs:
                if dep not in self.tasks:
                    errors.append(f"{t.id}: unknown need {dep!r}")
            for dep in t.uses:
                if dep not in self.tasks:
                    errors.append(f"{t.id}: unknown use {dep!r}")
            for both in sorted(set(t.needs) & set(t.uses)):
                errors.append(f"{t.id}: {both!r} is both a need and a use")
            for page in (*t.reads, *t.writes):
                if page not in pages:
                    errors.append(f"{t.id}: unknown page {page!r}")
            if t.stage not in self.stages:
                errors.append(f"{t.id}: unknown stage {t.stage!r}")
            else:
                lanes = {lane["id"] for lane in self.stages[t.stage].get("lanes", [])}
                if t.lane not in lanes:
                    errors.append(f"{t.id}: unknown lane {t.lane!r} in stage {t.stage!r}")
        _, stuck = _topo_order(self.task_list)
        if stuck:
            errors.append(f"cycle in needs among: {', '.join(stuck)}")
        return errors

    def task_dicts(self) -> list[dict]:
        """Deep copies of the raw task dicts, in file order."""
        return copy.deepcopy(self.raw["tasks"])


class Graph:
    """The static work graph: who feeds whom, how many steps deep, and the ready-list rank (DESIGN.md 4.2)."""

    def __init__(
        self,
        tasks: list[TaskDef],
        stage_order: list[str],
        extra_uses: dict[str, list[str]] | None = None,
    ) -> None:
        ids = [t.id for t in tasks]
        self.tasks: dict[str, TaskDef] = {t.id: t for t in tasks}
        stage_index = {s: i for i, s in enumerate(stage_order)}
        self.feeds: dict[str, list[str]] = {i: [] for i in ids}
        self.used_by: dict[str, list[str]] = {i: [] for i in ids}
        self._uses: dict[str, list[str]] = {}
        for t in tasks:
            if t.stage not in stage_index:
                raise ValueError(f"{t.id}: unknown stage {t.stage!r}")
            for n in t.needs:
                if n not in self.tasks:
                    raise ValueError(f"{t.id}: unknown need {n!r}")
                self.feeds[n].append(t.id)
            for u in t.uses:
                if u not in self.tasks:
                    raise ValueError(f"{t.id}: unknown use {u!r}")
                self.used_by[u].append(t.id)
            self._uses[t.id] = list(t.uses)
        for user, targets in (extra_uses or {}).items():
            if user not in self.tasks:
                raise ValueError(f"extra_uses: unknown task {user!r}")
            for target in targets:
                if target not in self.tasks:
                    raise ValueError(f"extra_uses: unknown task {target!r}")
                if user not in self.used_by[target]:
                    self.used_by[target].append(user)
                if target not in self._uses[user]:
                    self._uses[user].append(target)

        order, stuck = _topo_order(tasks)
        if stuck:
            raise ValueError(f"cycle in needs among: {', '.join(stuck)}")
        self.step: dict[str, int] = {}
        for tid in order:
            self.step[tid] = 1 + max((self.step[n] for n in self.tasks[tid].needs), default=0)
        self.remaining: dict[str, int] = {}
        for tid in reversed(order):
            self.remaining[tid] = max((1 + self.remaining[f] for f in self.feeds[tid]), default=0)
        self.max_step: int = max(self.step.values(), default=0)
        self.rank: list[str] = sorted(
            ids,
            key=lambda i: (-self.remaining[i], stage_index[self.tasks[i].stage], self.step[i], i),
        )
        self.critical: set[str] = {i for i in ids if self.step[i] + self.remaining[i] == self.max_step}
        self._before: dict[str, list[str]] = {}

    def uses_of(self, task_id: str) -> list[str]:
        """Static uses plus any extra uses for this task."""
        return list(self._uses[task_id])

    def before(self, task_id: str) -> list[str]:
        """Everything upstream of a task, through needs and uses, in rank order: what must hold still before a person
        signs it or the foundry gets it (DESIGN.md §5.5 T). A task that can only run after this one is left out, or the
        two would wait for each other."""
        if task_id not in self._before:
            after = self._reach(task_id, lambda t: self.feeds[t])
            found = self._reach(task_id, lambda t: [*self.tasks[t].needs, *self._uses[t]], skip=after)
            self._before[task_id] = [t for t in self.rank if t in found]
        return self._before[task_id]

    @staticmethod
    def _reach(start: str, step, skip: set[str] | None = None) -> set[str]:
        """Every task reached from start (not start itself) by repeating step, never through one in skip."""
        seen: set[str] = set()
        todo = [start]
        while todo:
            for n in step(todo.pop()):
                if n != start and n not in seen and n not in (skip or ()):
                    seen.add(n)
                    todo.append(n)
        return seen

    def dependents(self, task_id: str) -> list[str]:
        """Tasks that feed this one or use it, no duplicates, feeds first."""
        seen: dict[str, None] = {}
        for d in (*self.feeds[task_id], *self.used_by[task_id]):
            seen.setdefault(d, None)
        return list(seen)
