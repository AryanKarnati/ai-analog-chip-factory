"""The council: an odd number of model seats decides what no number can (DESIGN.md §6.3).

Step 1: every seat answers alone (parallel). Step 2: answers get labels A, B, C... in a shuffled order and each seat
ranks the OTHER seats' answers without knowing who wrote them. Step 3: every seat votes.
Decision: most votes; ties go to the choice whose backing answers have the most Borda points; then option order.
Argument: the best-ranked answer backing the winner. Tripwire: the best-ranked answer backing a losing choice; when no
answer backs a losing choice, the "against" of the best-ranked answer backing the winner that has one (round 7).
Runner-up: the losing option with the most votes, then the most points, then the first in the list; when no option
lost a vote or an answer, the "second" of the best-ranked answer backing the winner (round 7).

Quorum (DESIGN.md §5.0): only seats whose call returned ok with a valid answer count. A seat whose answer failed or
names no option is recorded with "failed": true and takes no part in ranking, voting, Borda points or the tripwire.
Quorum is more than half of the seats used; without it after the answer step or after the vote step, the record has
choice None and the argument NO_QUORUM.

Service out (DESIGN.md §5.5 E): a seat whose call came back with result.unavailable (usage limit, login, outage) is
not a failed answer. When the good answers or votes make no quorum and such a seat is among the missing, decide raises
contracts.Unavailable (the first such seat's reason, the latest retry_at, the spend so far) and stores nothing.
"""
from __future__ import annotations

import random
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from typing import Callable

from factory.contracts import (
    COUNCIL_ANSWER_SCHEMA, COUNCIL_RANK_SCHEMA, COUNCIL_VOTE_SCHEMA,
    AgentCall, AgentConfig, Settings, Unavailable,
)
from factory.prompts import council_answer_prompt, council_rank_prompt, council_vote_prompt

NO_ANSWER = "(no answer: error)"
NO_QUORUM = "The council could not reach a quorum."


def _label(index: int) -> str:
    """0 -> A, 25 -> Z, 26 -> AA."""
    letters = ""
    index += 1
    while index:
        index, rem = divmod(index - 1, 26)
        letters = chr(65 + rem) + letters
    return letters


def _pick_option(choice: str, options: list[str]) -> str | None:
    """Map a seat's choice onto one of the options: exact (case-insensitive), then the longest option named inside
    the choice, then the first option that contains the choice. None when no option matches."""
    c = (choice or "").strip().lower()
    if not c:
        return None
    for o in options:
        if o.lower() == c:
            return o
    containing = [o for o in options if o and o.lower() in c]
    if containing:
        return max(containing, key=len)
    inside = [o for o in options if c in o.lower()]
    if inside:
        return inside[0]
    return None


def _second(raw, options: list[str], choice: str) -> str:
    """The option a seat would fall back on: one of the options and never its own choice. "" when there is none."""
    option = _pick_option(str(raw or ""), options)
    return "" if option is None or option == choice else option


def _best(answers: list[dict], points: dict[str, int]) -> dict | None:
    """The best-ranked answer of a list, by Borda points, or None when the list is empty."""
    return max(answers, key=lambda a: points[a["label"]], default=None)


def _cost(result) -> float:
    try:
        return float(getattr(result, "cost_usd", 0.0) or 0.0)
    except (TypeError, ValueError):
        return 0.0


def _usable(result) -> bool:
    """True when the call returned ok with a dict answer."""
    return result is not None and bool(getattr(result, "ok", False)) and isinstance(getattr(result, "data", None), dict)


def _unavailable(result) -> bool:
    return bool(getattr(result, "unavailable", False))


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

    def _call(self, cfg: AgentConfig, settings: Settings, call: AgentCall) -> tuple[object | None, float]:
        """Run one seat's call. Returns (result, cost_usd): the result is the backend's own answer, or None when the
        call raised. Callers check it with _usable and _unavailable."""
        try:
            result = self._backend(cfg, settings).run(call)
        except Exception:  # a failing seat is handled, never fatal
            return None, 0.0
        return result, _cost(result)

    def _finish(self, order_id: str, task_id: str, record: dict) -> dict:
        record_id = self.store.add_council(order_id, task_id, record)
        return {**record, "id": record_id}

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

        def quorum(count: int) -> bool:
            return count * 2 > n_seats

        base = self.runs_dir / order_id / "council"
        n = 1
        while (base / f"{task_id}-{n}").exists():
            n += 1
        folder = base / f"{task_id}-{n}"

        # Step 1: each seat answers alone.
        def answer_seat(i: int) -> tuple[dict, float, object | None]:
            workdir = folder / f"seat-{i + 1}" / "answer"
            workdir.mkdir(parents=True, exist_ok=True)
            call = AgentCall(
                role="council", order_id=order_id, task_id=task_id,
                prompt=council_answer_prompt(question, options, context), workdir=workdir,
                schema=COUNCIL_ANSWER_SCHEMA, timeout_s=settings.agent_timeout_s, web=False,
                meta={"council_step": "answer", "options": options, "seat": i + 1, "round": n})
            res, cost = self._call(seats[i], settings, call)
            choice = None
            if _usable(res):
                choice = _pick_option(str(res.data.get("choice") or ""), options)
            if choice is None:
                return {"choice": None, "argument": NO_ANSWER, "second": "", "against": "", "failed": True}, cost, res
            return {"choice": choice, "argument": str(res.data.get("argument") or ""),
                    "second": _second(res.data.get("second"), options, choice),
                    "against": str(res.data.get("against") or "").strip(), "failed": False}, cost, res

        with ThreadPoolExecutor(max_workers=n_seats) as pool:
            answered = list(pool.map(answer_seat, range(n_seats)))
        answers_by_seat = [a for a, _, _ in answered]
        cost_usd = sum(c for _, c, _ in answered)
        unavailable: dict[int, object] = {}  # seat index -> the result that said the service was out
        for i, (_, _, res) in enumerate(answered):
            if _unavailable(res):
                unavailable[i] = res

        def wait_if_out_of_service(count: int) -> None:
            """Raise Unavailable when `count` good answers make no quorum and some seats could not work: asked again
            later, those seats can still make one."""
            if not unavailable or quorum(count):
                return
            first = unavailable[min(unavailable)]
            reason = str(getattr(first, "error", None) or "The council's agent service is unavailable.")
            times = [r.retry_at for r in unavailable.values() if getattr(r, "retry_at", None) is not None]
            raise Unavailable(reason, max(times) if times else None, cost_usd)

        # Labels in a shuffled order that depends only on the order, task and question.
        order_of_seats = list(range(n_seats))
        random.Random(f"{order_id}|{task_id}|{question}").shuffle(order_of_seats)
        label_of_seat = {seat: _label(pos) for pos, seat in enumerate(order_of_seats)}
        seat_of_label = {lab: seat for seat, lab in label_of_seat.items()}
        labels_sorted = sorted(seat_of_label)
        answers = []
        for lab in labels_sorted:
            seat = seat_of_label[lab]
            a = answers_by_seat[seat]
            answers.append({"label": lab, "seat": seat + 1, "family": seats[seat].family,
                            "choice": a["choice"], "argument": a["argument"], "second": a["second"],
                            "against": a["against"], "failed": a["failed"]})
        valid = [a for a in answers if not a["failed"]]
        valid_labels = [a["label"] for a in valid]
        shown = {a["label"]: {"choice": a["choice"], "argument": a["argument"]} for a in valid}

        rankings: dict[str, list[str]] = {}
        votes: list[dict] = []

        def no_quorum() -> dict:
            record = {
                "question": question, "options": options, "answers": answers, "rankings": rankings,
                "votes": votes, "choice": None, "argument": NO_QUORUM, "tripwire": "", "runner_up": "", "reopen": [],
                "cost_usd": cost_usd,
            }
            return self._finish(order_id, task_id, record)

        wait_if_out_of_service(len(valid))
        if not quorum(len(valid)):
            return no_quorum()

        # Step 2: each answering seat ranks the other answering seats' answers.
        def rank_seat(s: int) -> tuple[str | None, list[str] | None, float]:
            if answers_by_seat[s]["failed"]:
                return None, None, 0.0
            own = label_of_seat[s]
            others = {lab: shown[lab] for lab in valid_labels if lab != own}
            if not others:
                return None, None, 0.0
            other_labels = list(others)
            workdir = folder / f"seat-{s + 1}" / "rank"
            workdir.mkdir(parents=True, exist_ok=True)
            call = AgentCall(
                role="council", order_id=order_id, task_id=task_id,
                prompt=council_rank_prompt(question, others), workdir=workdir,
                schema=COUNCIL_RANK_SCHEMA, timeout_s=settings.agent_timeout_s, web=False,
                meta={"council_step": "rank", "labels": other_labels, "seat": s + 1, "round": n})
            res, cost = self._call(seats[s], settings, call)
            if not _usable(res):
                return None, None, cost
            raw = res.data.get("ranking")
            given = [str(x).strip().upper() for x in (raw if isinstance(raw, list) else [])]
            ranking: list[str] = []
            for lab in given:
                if lab in other_labels and lab not in ranking:
                    ranking.append(lab)
            if not ranking:
                return None, None, cost
            ranking += [lab for lab in other_labels if lab not in ranking]
            return own, ranking, cost

        with ThreadPoolExecutor(max_workers=n_seats) as pool:
            ranked = list(pool.map(rank_seat, range(n_seats)))
        for own, ranking, cost in ranked:
            cost_usd += cost
            if own is not None:
                rankings[own] = ranking

        # Borda points per answer: the best of k ranked labels gets k-1 points, the last gets 0.
        points = {lab: 0 for lab in valid_labels}
        for ranking in rankings.values():
            k = len(ranking)
            for pos, lab in enumerate(ranking):
                points[lab] += k - 1 - pos

        # Step 3: every answering seat votes.
        def vote_seat(s: int) -> tuple[dict | None, float, object | None]:
            if answers_by_seat[s]["failed"]:
                return None, 0.0, None
            workdir = folder / f"seat-{s + 1}" / "vote"
            workdir.mkdir(parents=True, exist_ok=True)
            call = AgentCall(
                role="council", order_id=order_id, task_id=task_id,
                prompt=council_vote_prompt(question, options, shown, rankings), workdir=workdir,
                schema=COUNCIL_VOTE_SCHEMA, timeout_s=settings.agent_timeout_s, web=False,
                meta={"council_step": "vote", "options": options, "seat": s + 1, "round": n})
            res, cost = self._call(seats[s], settings, call)
            if not _usable(res):
                return None, cost, res
            choice = _pick_option(str(res.data.get("choice") or ""), options)
            if choice is None:
                return None, cost, res
            raw = res.data.get("reopen")
            reopen = raw if isinstance(raw, list) else []
            return {"seat": s + 1, "choice": choice,
                    "reopen": [str(x) for x in reopen if isinstance(x, str)]}, cost, res

        with ThreadPoolExecutor(max_workers=n_seats) as pool:
            voted = list(pool.map(vote_seat, range(n_seats)))
        for s, (vote, cost, res) in enumerate(voted):
            cost_usd += cost
            if _unavailable(res):
                unavailable[s] = res
            if vote is not None:
                votes.append(vote)
        wait_if_out_of_service(len(votes))
        if not quorum(len(votes)):
            return no_quorum()

        # Decision: most votes, then Borda points of the answers backing each choice, then option order.
        vote_count = {o: 0 for o in options}
        for v in votes:
            vote_count[v["choice"]] += 1
        backing_points = {o: 0 for o in options}
        for a in valid:
            backing_points[a["choice"]] += points[a["label"]]
        winner = max(options, key=lambda o: (vote_count[o], backing_points[o], -options.index(o)))

        backers = [a for a in valid if a["choice"] == winner]
        losing = [a for a in valid if a["choice"] != winner]
        best_backer = _best(backers, points)
        argument = best_backer["argument"] if best_backer else ""
        if losing:
            tripwire = _best(losing, points)["argument"]
        else:                            # no answer backs a losing choice: the strongest objection to the winner
            objected = [a for a in backers if a["against"]]
            tripwire = _best(objected, points)["against"] if objected else ""
        # the runner-up: the losing option the seats backed most, or what the best backer would fall back on
        lost = [o for o in options if o != winner and (vote_count[o] or any(a["choice"] == o for a in valid))]
        if lost:
            runner_up = max(lost, key=lambda o: (vote_count[o], backing_points[o], -options.index(o)))
        else:
            second = best_backer["second"] if best_backer else ""
            runner_up = second if second in options and second != winner else ""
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
            "runner_up": runner_up,
            "reopen": reopen,
            "cost_usd": cost_usd,
        }
        return self._finish(order_id, task_id, record)
