"""The council: an odd number of model seats decides what no number can (DESIGN.md §6.3).

Step 1: every seat answers alone (parallel). Step 2: answers get labels A, B, C... in a shuffled order and each seat
ranks the OTHER seats' answers without knowing who wrote them. Step 3: every seat votes.
Decision: most votes; ties go to the choice whose backing answers have the most Borda points; then option order.
Argument: the best-ranked answer backing the winner. Tripwire: the best-ranked answer backing a losing choice.
"""
from __future__ import annotations

import random
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from typing import Callable

from factory.contracts import (
    COUNCIL_ANSWER_SCHEMA, COUNCIL_RANK_SCHEMA, COUNCIL_VOTE_SCHEMA,
    AgentCall, AgentConfig, Settings,
)
from factory.prompts import council_answer_prompt, council_rank_prompt, council_vote_prompt

NO_ANSWER = "(no answer: error)"


def _label(index: int) -> str:
    """0 -> A, 25 -> Z, 26 -> AA."""
    letters = ""
    index += 1
    while index:
        index, rem = divmod(index - 1, 26)
        letters = chr(65 + rem) + letters
    return letters


def _pick_option(choice: str, options: list[str]) -> str:
    """Map a seat's choice onto one of the options: exact (case-insensitive), then substring, else the first option."""
    c = (choice or "").strip().lower()
    for o in options:
        if o.lower() == c:
            return o
    containing = [o for o in options if c and o.lower() in c]
    if containing:
        return max(containing, key=lambda o: len(o))
    inside = [o for o in options if c and c in o.lower()]
    if inside:
        return inside[0]
    return options[0]


class Council:
    def __init__(self, store, runs_dir: Path, backend_factory: Callable[[AgentConfig, Settings], object] | None = None):
        self.store = store
        self.runs_dir = Path(runs_dir)
        self._backend_factory = backend_factory

    def _backend(self, cfg: AgentConfig, settings: Settings):
        if self._backend_factory is not None:
            return self._backend_factory(cfg, settings)
        from factory.backends import make_backend
        return make_backend(cfg, settings)

    def _call(self, cfg: AgentConfig, settings: Settings, call: AgentCall):
        """Run one seat's call. Returns the AgentResult, or None when the call failed or raised."""
        try:
            result = self._backend(cfg, settings).run(call)
        except Exception:  # a failing seat is handled, never fatal
            return None
        if result is None or not getattr(result, "ok", False) or not isinstance(getattr(result, "data", None), dict):
            return None
        return result

    def decide(self, order_id: str, task_id: str, question: str, options: list[str], context: str,
               seats: list[AgentConfig], settings: Settings) -> dict:
        options = list(options)
        if not options:
            raise ValueError("a council decision needs at least one option")
        seats = list(seats)
        if len(seats) % 2 == 0:
            seats = seats[:-1]
        if not seats:
            raise ValueError("a council needs at least one seat")
        n_seats = len(seats)

        base = self.runs_dir / order_id / "council"
        n = 1
        while (base / f"{task_id}-{n}").exists():
            n += 1
        folder = base / f"{task_id}-{n}"

        # Step 1: each seat answers alone.
        def answer_seat(i: int) -> dict:
            workdir = folder / f"seat-{i + 1}" / "answer"
            workdir.mkdir(parents=True, exist_ok=True)
            call = AgentCall(
                role="council", order_id=order_id, task_id=task_id,
                prompt=council_answer_prompt(question, options, context), workdir=workdir,
                schema=COUNCIL_ANSWER_SCHEMA, timeout_s=settings.agent_timeout_s,
                meta={"council_step": "answer", "options": options, "seat": i + 1})
            res = self._call(seats[i], settings, call)
            if res is None:
                return {"choice": options[0], "argument": NO_ANSWER}
            data = res.data
            return {"choice": _pick_option(str(data.get("choice", "")), options),
                    "argument": str(data.get("argument", ""))}

        with ThreadPoolExecutor(max_workers=n_seats) as pool:
            answers_by_seat = list(pool.map(answer_seat, range(n_seats)))

        # Labels in a shuffled order that depends only on the order, task and question.
        order_of_seats = list(range(n_seats))
        random.Random(f"{order_id}|{task_id}|{question}").shuffle(order_of_seats)
        label_of_seat = {seat: _label(pos) for pos, seat in enumerate(order_of_seats)}
        seat_of_label = {lab: seat for seat, lab in label_of_seat.items()}
        labels_sorted = sorted(seat_of_label)
        answers_by_label = {
            label_of_seat[s]: {"choice": answers_by_seat[s]["choice"], "argument": answers_by_seat[s]["argument"]}
            for s in range(n_seats)}
        answers = [{"label": lab, "seat": seat_of_label[lab] + 1, "family": seats[seat_of_label[lab]].family,
                    "choice": answers_by_label[lab]["choice"], "argument": answers_by_label[lab]["argument"]}
                   for lab in labels_sorted]

        # Step 2: each seat ranks the other seats' answers.
        def rank_seat(s: int) -> tuple[str, list[str]] | None:
            own = label_of_seat[s]
            others = {lab: answers_by_label[lab] for lab in labels_sorted if lab != own}
            if not others:
                return None
            other_labels = list(others)
            workdir = folder / f"seat-{s + 1}" / "rank"
            workdir.mkdir(parents=True, exist_ok=True)
            call = AgentCall(
                role="council", order_id=order_id, task_id=task_id,
                prompt=council_rank_prompt(question, others), workdir=workdir,
                schema=COUNCIL_RANK_SCHEMA, timeout_s=settings.agent_timeout_s,
                meta={"council_step": "rank", "labels": other_labels, "seat": s + 1})
            res = self._call(seats[s], settings, call)
            given = [str(x).strip().upper() for x in (res.data.get("ranking") or [])] if res else []
            ranking: list[str] = []
            for lab in given:
                if lab in other_labels and lab not in ranking:
                    ranking.append(lab)
            ranking += [lab for lab in other_labels if lab not in ranking]
            return own, ranking

        with ThreadPoolExecutor(max_workers=n_seats) as pool:
            ranked = [r for r in pool.map(rank_seat, range(n_seats)) if r is not None]
        rankings = {own: ranking for own, ranking in ranked}

        # Borda points per answer: the best of k ranked labels gets k-1 points, the last gets 0.
        points = {lab: 0 for lab in labels_sorted}
        for ranking in rankings.values():
            k = len(ranking)
            for pos, lab in enumerate(ranking):
                points[lab] += k - 1 - pos

        # Step 3: every seat votes.
        def vote_seat(s: int) -> dict:
            workdir = folder / f"seat-{s + 1}" / "vote"
            workdir.mkdir(parents=True, exist_ok=True)
            call = AgentCall(
                role="council", order_id=order_id, task_id=task_id,
                prompt=council_vote_prompt(question, options, answers_by_label, rankings), workdir=workdir,
                schema=COUNCIL_VOTE_SCHEMA, timeout_s=settings.agent_timeout_s,
                meta={"council_step": "vote", "options": options, "seat": s + 1})
            res = self._call(seats[s], settings, call)
            if res is None:
                return {"seat": s + 1, "choice": options[0], "reopen": []}
            reopen = res.data.get("reopen") or []
            return {"seat": s + 1, "choice": _pick_option(str(res.data.get("choice", "")), options),
                    "reopen": [str(x) for x in reopen if isinstance(x, str)]}

        with ThreadPoolExecutor(max_workers=n_seats) as pool:
            votes = list(pool.map(vote_seat, range(n_seats)))

        # Decision: most votes, then Borda points of the answers backing each choice, then option order.
        vote_count = {o: 0 for o in options}
        for v in votes:
            vote_count[v["choice"]] += 1
        backing_points = {o: 0 for o in options}
        for a in answers:
            backing_points[a["choice"]] += points[a["label"]]
        winner = max(options, key=lambda o: (vote_count[o], backing_points[o], -options.index(o)))

        def best_argument(choice_filter: Callable[[str], bool]) -> str:
            candidates = [a for a in answers if choice_filter(a["choice"])]
            if not candidates:
                return ""
            best = max(candidates, key=lambda a: points[a["label"]])
            return best["argument"]

        argument = best_argument(lambda c: c == winner)
        tripwire = best_argument(lambda c: c != winner)
        reopen: list[str] = []
        for v in votes:
            if v["choice"] == winner:
                for task in v["reopen"]:
                    if task not in reopen:
                        reopen.append(task)

        record = {
            "question": question,
            "options": options,
            "answers": answers,
            "rankings": rankings,
            "votes": votes,
            "choice": winner,
            "argument": argument,
            "tripwire": tripwire,
            "reopen": reopen,
        }
        record_id = self.store.add_council(order_id, task_id, record)
        return {**record, "id": record_id}
