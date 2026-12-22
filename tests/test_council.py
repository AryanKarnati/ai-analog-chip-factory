"""Tests for factory/council.py (DESIGN.md §5.0, §6.3). Uses a fake backend and a fake store; no model is called."""
import re

import pytest

from factory.contracts import AgentConfig, AgentResult, Settings, Unavailable
from factory.council import NO_ANSWER, NO_QUORUM, Council, _pick_option

OPTIONS = ["z-option", "y-option", "x-option"]  # deliberately not alphabetical, so option order is not the tie-break


class FakeStore:
    def __init__(self):
        self.councils = []

    def add_council(self, order_id, task_id, record):
        self.councils.append((order_id, task_id, record))
        return len(self.councils)


class FakeBackend:
    """Behaves as set per seat family in `behaviour`. Records every call in `calls`.

    behaviour keys: answer (choice, argument), vote (choice), reopen, prio, fail (steps that return ok=False),
    raise (steps that raise), cost (USD reported by every call of this seat, failed calls included),
    unavailable (steps where the service is out: result.unavailable, with reason and retry_at).
    """

    name = "fake"

    def __init__(self, cfg, behaviour, calls):
        self.cfg = cfg
        self.family = cfg.family
        self.b = behaviour[cfg.family]
        self.calls = calls

    def run(self, call, on_event=None):
        self.calls.append((self.cfg.family, call))
        step = call.meta["council_step"]
        cost = self.b.get("cost", 0.0)
        if step in self.b.get("raise", ()):
            raise RuntimeError("seat exploded")
        if step in self.b.get("fail", ()):
            return AgentResult(ok=False, error="seat failed", cost_usd=cost)
        if step in self.b.get("unavailable", ()):
            return AgentResult(ok=False, error=self.b.get("reason", "Usage limit reached."), cost_usd=cost,
                               unavailable=True, retry_at=self.b.get("retry_at"))
        if step == "answer":
            choice, argument = self.b["answer"]
            data = {"choice": choice, "argument": argument, "second": self.b.get("second", ""),
                    "against": self.b.get("against", "")}
            return AgentResult(ok=True, data=data, cost_usd=cost)
        if step == "rank":
            prio = self.b.get("prio", {})
            labels = list(call.meta["labels"])
            ranking = sorted(labels, key=lambda lab: prio.get(_choice_in_prompt(call.prompt, lab), 99))
            return AgentResult(ok=True, data={"ranking": ranking}, cost_usd=cost)
        if step == "vote":
            return AgentResult(ok=True, data={"choice": self.b["vote"], "reopen": self.b.get("reopen", [])},
                               cost_usd=cost)
        raise AssertionError(f"unexpected step {step}")


def _choice_in_prompt(prompt: str, label: str) -> str:
    match = re.search(rf"Answer {label}:\n  choice: (.*)\n", prompt)
    assert match, f"label {label} not in prompt"
    return match.group(1).strip()


def _council(behaviour, runs_dir):
    calls: list = []
    store = FakeStore()
    council = Council(store, runs_dir, backend_factory=lambda cfg, settings: FakeBackend(cfg, behaviour, calls))
    return council, store, calls


def _seats(n):
    return [AgentConfig(type="fake", model=None, family=f"fam-{i}") for i in range(1, n + 1)]


def _decide(council, seats, options=OPTIONS, question="Which option?", order_id="order-1", task_id="task-1"):
    return council.decide(order_id, task_id, question, options, "some context", seats, Settings())


def _label_of(rec, seat):
    return next(a["label"] for a in rec["answers"] if a["seat"] == seat)


def test_majority_wins_and_tripwire_is_a_losing_argument(runs_dir):
    behaviour = {
        "fam-1": {"answer": ("y-option", "argument from seat one"), "vote": "y-option"},
        "fam-2": {"answer": ("y-option", "argument from seat two"), "vote": "y-option"},
        "fam-3": {"answer": ("x-option", "argument from seat three"), "vote": "x-option"},
    }
    council, _, _ = _council(behaviour, runs_dir)
    rec = _decide(council, _seats(3))
    assert rec["choice"] == "y-option"
    assert rec["argument"] in ("argument from seat one", "argument from seat two")
    assert rec["tripwire"] == "argument from seat three"
    assert rec["reopen"] == []


def test_reopen_is_the_union_of_the_winners_lists(runs_dir):
    behaviour = {
        "fam-1": {"answer": ("x-option", "a"), "vote": "x-option", "reopen": ["task-a", "task-b"]},
        "fam-2": {"answer": ("x-option", "b"), "vote": "x-option", "reopen": ["task-b"]},
        "fam-3": {"answer": ("z-option", "c"), "vote": "z-option", "reopen": ["task-loser"]},
    }
    council, _, _ = _council(behaviour, runs_dir)
    rec = _decide(council, _seats(3))
    assert rec["choice"] == "x-option"
    assert rec["reopen"] == ["task-a", "task-b"]


def test_tie_is_broken_by_borda_points_not_option_order(runs_dir):
    # Each seat votes for its own answer, so every option has one vote.
    # Every seat prefers x > y > z. Borda over the others: x gets 2 points, y 1, z 0.
    prio = {"x-option": 0, "y-option": 1, "z-option": 2}
    behaviour = {
        "fam-1": {"answer": ("z-option", "argument z"), "vote": "z-option", "prio": prio},
        "fam-2": {"answer": ("y-option", "argument y"), "vote": "y-option", "prio": prio},
        "fam-3": {"answer": ("x-option", "argument x"), "vote": "x-option", "prio": prio},
    }
    # Option order is z, y, x, so a tie broken by option order would pick z; Borda must pick x.
    council, _, _ = _council(behaviour, runs_dir)
    rec = _decide(council, _seats(3), options=["z-option", "y-option", "x-option"])
    assert rec["choice"] == "x-option"
    assert rec["argument"] == "argument x"
    # The best losing argument is the one ranked higher: y had 1 point, z had 0.
    assert rec["tripwire"] == "argument y"


def test_tripwire_is_the_best_ranked_losing_argument(runs_dir):
    prio = {"y-option": 0, "x-option": 1, "z-option": 2}
    behaviour = {
        "fam-1": {"answer": ("x-option", "the winner"), "vote": "x-option", "prio": prio},
        "fam-2": {"answer": ("x-option", "also the winner"), "vote": "x-option", "prio": prio},
        "fam-3": {"answer": ("y-option", "best losing argument"), "vote": "y-option", "prio": prio},
    }
    council, _, _ = _council(behaviour, runs_dir)
    rec = _decide(council, _seats(3))
    assert rec["choice"] == "x-option"
    assert rec["tripwire"] == "best losing argument"


def test_even_seats_are_dropped_to_odd(runs_dir):
    behaviour = {f"fam-{i}": {"answer": ("x-option", f"arg {i}"), "vote": "x-option"} for i in range(1, 5)}
    council, _, calls = _council(behaviour, runs_dir)
    rec = _decide(council, _seats(4))
    families = {fam for fam, _ in calls}
    assert "fam-4" not in families
    assert families == {"fam-1", "fam-2", "fam-3"}
    assert len(rec["answers"]) == 3
    assert len(rec["votes"]) == 3


@pytest.mark.parametrize("failure", ["result", "raise", "no-option"])
def test_one_failed_seat_is_excluded_and_the_others_decide(runs_dir, failure):
    behaviour = {
        "fam-1": {"answer": ("x-option", "argument x"), "vote": "x-option"},
        "fam-2": {"answer": ("y-option", "failed loser"), "vote": "y-option"},
        "fam-3": {"answer": ("x-option", "argument x3"), "vote": "x-option"},
    }
    if failure == "result":
        behaviour["fam-2"]["fail"] = ("answer",)
    elif failure == "raise":
        behaviour["fam-2"]["raise"] = ("answer",)
    else:
        behaviour["fam-2"]["answer"] = ("banana", "failed loser")  # names no option
    council, _, calls = _council(behaviour, runs_dir)
    rec = _decide(council, _seats(3))

    assert rec["choice"] == "x-option"
    failed = [a for a in rec["answers"] if a["failed"]]
    assert len(failed) == 1 and failed[0]["seat"] == 2
    assert failed[0]["choice"] is None and failed[0]["argument"] == NO_ANSWER
    failed_label = failed[0]["label"]
    # The failed seat does not rank, is not ranked, does not vote and cannot be the tripwire.
    assert failed_label not in rec["rankings"]
    assert all(failed_label not in ranking for ranking in rec["rankings"].values())
    assert len(rec["votes"]) == 2 and all(v["seat"] != 2 for v in rec["votes"])
    assert rec["tripwire"] == ""
    assert not any(c.meta["council_step"] in ("rank", "vote") and c.meta.get("seat") == 2 for _, c in calls)


def test_failed_seat_gets_no_borda_points(runs_dir):
    # Seat 2 would be the best-ranked loser if it counted. It failed, so the tripwire must be empty.
    prio = {"y-option": 0, "x-option": 1, "z-option": 2}
    behaviour = {
        "fam-1": {"answer": ("x-option", "winner one"), "vote": "x-option", "prio": prio},
        "fam-2": {"answer": ("banana", "ignored"), "vote": "y-option", "prio": prio},
        "fam-3": {"answer": ("x-option", "winner three"), "vote": "x-option", "prio": prio},
    }
    council, _, _ = _council(behaviour, runs_dir)
    rec = _decide(council, _seats(3))
    assert rec["choice"] == "x-option"
    assert rec["tripwire"] == ""
    assert rec["argument"] in ("winner one", "winner three")


def test_two_failed_seats_mean_no_quorum(runs_dir):
    behaviour = {
        "fam-1": {"answer": ("x-option", "a"), "vote": "x-option", "fail": ("answer",)},
        "fam-2": {"answer": ("x-option", "b"), "vote": "x-option", "raise": ("answer",)},
        "fam-3": {"answer": ("x-option", "c"), "vote": "x-option"},
    }
    council, store, calls = _council(behaviour, runs_dir)
    rec = _decide(council, _seats(3))
    assert rec["choice"] is None
    assert rec["argument"] == NO_QUORUM == "The council could not reach a quorum."
    assert rec["tripwire"] == ""
    assert rec["reopen"] == []
    assert rec["votes"] == [] and rec["rankings"] == {}
    assert not any(c.meta["council_step"] in ("rank", "vote") for _, c in calls)
    assert rec["id"] == 1 and len(store.councils) == 1
    assert store.councils[0][2]["choice"] is None


def test_a_failed_vote_is_dropped_not_counted_for_the_first_option(runs_dir):
    behaviour = {
        "fam-1": {"answer": ("x-option", "a"), "vote": "x-option"},
        "fam-2": {"answer": ("x-option", "b"), "vote": "x-option", "fail": ("vote",)},
        "fam-3": {"answer": ("x-option", "c"), "vote": "x-option"},
    }
    council, _, _ = _council(behaviour, runs_dir)
    rec = _decide(council, _seats(3))
    assert len(rec["votes"]) == 2
    assert all(v["seat"] != 2 for v in rec["votes"])
    assert OPTIONS[0] not in [v["choice"] for v in rec["votes"]]
    assert rec["choice"] == "x-option"


def test_a_vote_naming_no_option_is_dropped(runs_dir):
    behaviour = {
        "fam-1": {"answer": ("x-option", "a"), "vote": "x-option"},
        "fam-2": {"answer": ("x-option", "b"), "vote": "banana"},
        "fam-3": {"answer": ("x-option", "c"), "vote": "x-option"},
    }
    council, _, _ = _council(behaviour, runs_dir)
    rec = _decide(council, _seats(3))
    assert [v["seat"] for v in rec["votes"]] == [1, 3]
    assert rec["choice"] == "x-option"


def test_no_quorum_after_the_vote_step(runs_dir):
    behaviour = {
        "fam-1": {"answer": ("x-option", "a"), "vote": "x-option", "fail": ("vote",)},
        "fam-2": {"answer": ("x-option", "b"), "vote": "x-option", "fail": ("vote",)},
        "fam-3": {"answer": ("x-option", "c"), "vote": "x-option"},
    }
    council, store, _ = _council(behaviour, runs_dir)
    rec = _decide(council, _seats(3))
    assert rec["choice"] is None
    assert rec["argument"] == NO_QUORUM
    assert rec["tripwire"] == "" and rec["reopen"] == []
    assert len(store.councils) == 1


def test_one_failed_ranking_leaves_that_seat_out_of_the_points(runs_dir):
    behaviour = {
        "fam-1": {"answer": ("x-option", "a"), "vote": "x-option", "fail": ("rank",)},
        "fam-2": {"answer": ("x-option", "b"), "vote": "x-option"},
        "fam-3": {"answer": ("y-option", "c"), "vote": "y-option"},
    }
    council, _, _ = _council(behaviour, runs_dir)
    rec = _decide(council, _seats(3))
    assert len(rec["rankings"]) == 2
    assert _label_of(rec, 1) not in rec["rankings"]
    assert rec["choice"] == "x-option"


def test_cost_usd_is_the_sum_of_every_seat_call(runs_dir):
    # Seat 1 costs 0.10 a call, seat 2 0.20, seat 3 0.30. Seat 2 fails its answer: one call only.
    behaviour = {
        "fam-1": {"answer": ("x-option", "a"), "vote": "x-option", "cost": 0.10},
        "fam-2": {"answer": ("x-option", "b"), "vote": "x-option", "cost": 0.20, "fail": ("answer",)},
        "fam-3": {"answer": ("x-option", "c"), "vote": "x-option", "cost": 0.30},
    }
    council, store, _ = _council(behaviour, runs_dir)
    rec = _decide(council, _seats(3))
    assert rec["cost_usd"] == pytest.approx(3 * 0.10 + 0.20 + 3 * 0.30)
    assert store.councils[0][2]["cost_usd"] == pytest.approx(rec["cost_usd"])


def test_cost_usd_is_returned_on_no_quorum(runs_dir):
    behaviour = {
        "fam-1": {"answer": ("x-option", "a"), "vote": "x-option", "cost": 0.5, "fail": ("answer",)},
        "fam-2": {"answer": ("x-option", "b"), "vote": "x-option", "cost": 0.25, "fail": ("answer",)},
        "fam-3": {"answer": ("x-option", "c"), "vote": "x-option", "cost": 0.125},
    }
    council, _, _ = _council(behaviour, runs_dir)
    rec = _decide(council, _seats(3))
    assert rec["choice"] is None
    assert rec["cost_usd"] == pytest.approx(0.875)


def test_rank_prompts_never_reveal_the_seat(runs_dir):
    behaviour = {
        "fam-1": {"answer": ("x-option", "a"), "vote": "x-option"},
        "fam-2": {"answer": ("y-option", "b"), "vote": "y-option"},
        "fam-3": {"answer": ("z-option", "c"), "vote": "z-option"},
    }
    council, _, calls = _council(behaviour, runs_dir)
    _decide(council, _seats(3))
    rank_calls = [(fam, call) for fam, call in calls if call.meta["council_step"] == "rank"]
    assert len(rank_calls) == 3
    for fam, call in rank_calls:
        assert fam not in call.prompt
        assert "fam-" not in call.prompt
        # Only the other two seats' answers are shown, under letters.
        shown = re.findall(r"^Answer ([A-Z]+):", call.prompt, flags=re.M)
        assert len(shown) == 2
        assert sorted(shown) == sorted(call.meta["labels"])
    labels = sorted({lab for _, call in rank_calls for lab in call.meta["labels"]})
    assert labels == ["A", "B", "C"]


def test_labels_are_shuffled_but_stable_for_the_same_question(runs_dir):
    behaviour = {f"fam-{i}": {"answer": ("x-option", f"arg {i}"), "vote": "x-option"} for i in range(1, 4)}
    council, _, _ = _council(behaviour, runs_dir)
    first = _decide(council, _seats(3), task_id="same-task")
    second = _decide(council, _seats(3), task_id="same-task")
    assert [(a["label"], a["seat"]) for a in first["answers"]] == [(a["label"], a["seat"]) for a in second["answers"]]


def test_record_is_stored_and_returned_with_id(runs_dir):
    behaviour = {
        "fam-1": {"answer": ("x-option", "a"), "vote": "x-option"},
        "fam-2": {"answer": ("x-option", "b"), "vote": "x-option"},
        "fam-3": {"answer": ("y-option", "c"), "vote": "y-option"},
    }
    council, store, _ = _council(behaviour, runs_dir)
    rec = _decide(council, _seats(3), order_id="order-9", task_id="task-7", question="Pick?")
    assert rec["id"] == 1
    order_id, task_id, stored = store.councils[0]
    assert (order_id, task_id) == ("order-9", "task-7")
    assert stored["question"] == "Pick?"
    assert stored["options"] == OPTIONS
    assert set(stored) >= {"question", "options", "answers", "rankings", "votes", "choice", "argument",
                           "tripwire", "reopen", "cost_usd"}
    assert {a["family"] for a in stored["answers"]} == {"fam-1", "fam-2", "fam-3"}
    keys = {"label", "seat", "family", "choice", "argument", "second", "against", "failed"}   # round 7: second, against
    assert all(set(a) == keys for a in stored["answers"])
    assert all(a["failed"] is False for a in stored["answers"])
    assert len(stored["rankings"]) == 3
    assert "id" not in stored


def test_pick_option_maps_choices_to_options():
    options = ["more budget", "another approach", "park the order"]
    assert _pick_option("More Budget", options) == "more budget"
    assert _pick_option("I would choose another approach, clearly", options) == "another approach"
    assert _pick_option("something else entirely", options) is None
    assert _pick_option("", options) is None


def test_one_seat_out_of_service_is_excluded_and_the_others_decide(runs_dir):
    behaviour = {
        "fam-1": {"answer": ("x-option", "a"), "vote": "x-option"},
        "fam-2": {"answer": ("x-option", "b"), "vote": "x-option", "unavailable": ("answer",)},
        "fam-3": {"answer": ("x-option", "c"), "vote": "x-option"},
    }
    council, store, _ = _council(behaviour, runs_dir)
    rec = _decide(council, _seats(3))
    assert rec["choice"] == "x-option"
    assert [a["seat"] for a in rec["answers"] if a["failed"]] == [2]
    assert len(store.councils) == 1


def test_seats_out_of_service_without_quorum_raise_unavailable_and_store_nothing(runs_dir):
    behaviour = {
        "fam-1": {"answer": ("x-option", "a"), "vote": "x-option", "cost": 0.5,
                  "unavailable": ("answer",), "reason": "Usage limit reached.", "retry_at": 1_900_000_000.0},
        "fam-2": {"answer": ("x-option", "b"), "vote": "x-option", "cost": 0.25,
                  "unavailable": ("answer",), "reason": "Not logged in.", "retry_at": 1_900_000_500.0},
        "fam-3": {"answer": ("x-option", "c"), "vote": "x-option", "cost": 0.125},
    }
    council, store, _ = _council(behaviour, runs_dir)
    with pytest.raises(Unavailable) as info:
        _decide(council, _seats(3))
    assert info.value.reason == "Usage limit reached."
    assert info.value.retry_at == 1_900_000_500.0
    assert info.value.cost_usd == pytest.approx(0.875)
    assert store.councils == []


def test_vote_step_out_of_service_raises_unavailable(runs_dir):
    behaviour = {
        "fam-1": {"answer": ("x-option", "a"), "vote": "x-option", "unavailable": ("vote",), "retry_at": None,
                  "reason": "Outage."},
        "fam-2": {"answer": ("x-option", "b"), "vote": "x-option", "unavailable": ("vote",), "retry_at": None,
                  "reason": "Outage."},
        "fam-3": {"answer": ("x-option", "c"), "vote": "x-option"},
    }
    council, store, _ = _council(behaviour, runs_dir)
    with pytest.raises(Unavailable) as info:
        _decide(council, _seats(3))
    assert info.value.reason == "Outage."
    assert info.value.retry_at is None
    assert store.councils == []


def test_a_wrong_seat_next_to_an_unavailable_one_waits(runs_dir):
    # Seat 1 is out of service and seat 2 answers wrongly, so seat 3 is alone. Seat 1 can still make the quorum later.
    behaviour = {
        "fam-1": {"answer": ("x-option", "a"), "vote": "x-option", "unavailable": ("answer",)},
        "fam-2": {"answer": ("x-option", "b"), "vote": "x-option", "fail": ("answer",)},
        "fam-3": {"answer": ("x-option", "c"), "vote": "x-option"},
    }
    council, store, _ = _council(behaviour, runs_dir)
    with pytest.raises(Unavailable):
        _decide(council, _seats(3))
    assert store.councils == []


def test_web_is_off_for_every_seat_call(runs_dir):
    behaviour = {
        "fam-1": {"answer": ("x-option", "a"), "vote": "x-option"},
        "fam-2": {"answer": ("x-option", "b"), "vote": "x-option"},
        "fam-3": {"answer": ("x-option", "c"), "vote": "x-option"},
    }
    council, _, calls = _council(behaviour, runs_dir)
    _decide(council, _seats(3))
    assert calls and all(c.web is False for _, c in calls)


def test_each_answer_keeps_its_second_and_against(runs_dir):
    behaviour = {
        "fam-1": {"answer": ("y-option", "a"), "vote": "y-option", "second": "x-option", "against": "too slow"},
        "fam-2": {"answer": ("y-option", "b"), "vote": "y-option"},
        "fam-3": {"answer": ("x-option", "c"), "vote": "x-option", "second": "x-option"},
    }
    council, _, _ = _council(behaviour, runs_dir)
    rec = _decide(council, _seats(3))
    by_seat = {a["seat"]: a for a in rec["answers"]}
    assert by_seat[1]["second"] == "x-option" and by_seat[1]["against"] == "too slow"
    assert by_seat[2]["second"] == "" and by_seat[2]["against"] == ""
    assert by_seat[3]["second"] == "", "a second that is the seat's own choice is no fallback"


def test_with_no_losing_answer_the_tripwire_is_the_against_of_a_backer(runs_dir):
    behaviour = {
        "fam-1": {"answer": ("x-option", "a"), "vote": "x-option", "against": "the objection of seat one"},
        "fam-2": {"answer": ("x-option", "b"), "vote": "x-option"},
        "fam-3": {"answer": ("x-option", "c"), "vote": "x-option"},
    }
    council, _, _ = _council(behaviour, runs_dir)
    rec = _decide(council, _seats(3))
    assert rec["choice"] == "x-option"
    assert rec["tripwire"] == "the objection of seat one"


def test_the_runner_up_is_the_losing_option_with_the_most_votes(runs_dir):
    behaviour = {f"fam-{i}": {"answer": ("x-option", str(i)), "vote": "x-option"} for i in range(1, 5)}
    behaviour["fam-5"] = {"answer": ("z-option", "5"), "vote": "z-option"}
    behaviour["fam-6"] = {"answer": ("y-option", "6"), "vote": "y-option"}
    behaviour["fam-7"] = {"answer": ("y-option", "7"), "vote": "y-option"}
    council, _, _ = _council(behaviour, runs_dir)
    rec = _decide(council, _seats(7))
    assert rec["choice"] == "x-option"
    assert rec["runner_up"] == "y-option", "two votes beat one"


def test_with_no_losing_option_the_runner_up_is_the_second_of_a_backer(runs_dir):
    behaviour = {
        "fam-1": {"answer": ("x-option", "a"), "vote": "x-option", "second": "y-option"},
        "fam-2": {"answer": ("x-option", "b"), "vote": "x-option", "second": "y-option"},
        "fam-3": {"answer": ("x-option", "c"), "vote": "x-option", "second": "x-option"},
    }
    council, _, _ = _council(behaviour, runs_dir)
    assert _decide(council, _seats(3))["runner_up"] == "y-option"


def test_a_second_that_is_the_winner_or_not_an_option_gives_no_runner_up(runs_dir):
    behaviour = {
        "fam-1": {"answer": ("x-option", "a"), "vote": "x-option", "second": "x-option"},
        "fam-2": {"answer": ("x-option", "b"), "vote": "x-option", "second": "a made-up option"},
        "fam-3": {"answer": ("x-option", "c"), "vote": "x-option"},
    }
    council, _, _ = _council(behaviour, runs_dir)
    assert _decide(council, _seats(3))["runner_up"] == ""


def test_a_council_without_quorum_has_no_runner_up(runs_dir):
    behaviour = {"fam-1": {"answer": ("x-option", "a"), "vote": "x-option", "fail": ("answer",)},
                 "fam-2": {"answer": ("x-option", "b"), "vote": "x-option", "fail": ("answer",)},
                 "fam-3": {"answer": ("x-option", "c"), "vote": "x-option"}}
    council, _, _ = _council(behaviour, runs_dir)
    rec = _decide(council, _seats(3))
    assert rec["choice"] is None and rec["runner_up"] == ""
