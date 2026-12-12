"""Tests for factory/engine.py (DESIGN.md §4). No network, no model calls."""
import threading
import time

import pytest

from factory.blueprint import Blueprint
from factory.contracts import FOUNDRY_LEASE, Attempt, Settings, Status, Step
from factory.engine import Engine, LeaseLost
from factory.store import Store

FIRST_SEVEN = {"trace-ops", "define-evals", "run-reference", "seal-tests",
               "survey-prior", "set-envelope", "clear-rights"}


class FakeTools:
    """Stands in for factory.tools.ToolRegistry: the rules a ruler lock needs, nothing more."""

    def __init__(self, bp: Blueprint) -> None:
        self.bp = bp

    def seed_entries(self) -> list[dict]:
        return [{"name": n, "ruler": self.bp.is_ruler(n), "builders": self.bp.tool_builders(n),
                 "status": "missing", "path": None, "sha256": None} for n in self.bp.tool_names()]

    def may_change(self, task_def, tool_name: str) -> bool:
        return (not self.bp.is_ruler(tool_name)) or task_def.id in self.bp.tool_builders(tool_name)


@pytest.fixture
def bp():
    return Blueprint.load()


@pytest.fixture
def eng(tmp_path, bp, runs_dir):
    store = Store(tmp_path / "f.sqlite")
    engine = Engine(store, bp, runs_dir, Settings(), tools=FakeTools(bp))
    yield engine
    store.close()


def new_order(eng) -> str:
    return eng.place_order({"model": "tiny test model", "name": "Test order"})


def answer(eng, oid, tid, value=1, extra=None):
    """A fake maker answer: one number, on the first page the task may write."""
    d = eng.task_def(oid, tid)
    page = "orders" if "orders" in d.writes else d.writes[0]
    ans = {"summary": f"{tid} made", "numbers": [{"name": "x", "value": value, "page": page}],
           "artifacts": [], "library": [], "requests": [], "tools": [], "journal": [],
           "decision_needed": None}
    ans.update(extra or {})
    return ans


def post_task(eng, oid, tid, loop="loop-01", value=1, extra=None, approach_dir=None):
    st = eng.state(oid, tid)
    eng.post(oid, tid, loop, None, answer(eng, oid, tid, value, extra), dict(st.claim_inputs), approach_dir)


def work(eng, oid, hold=(), loop="loop-01"):
    """Claim and post until nothing is ready. Tasks in `hold` are claimed but left on their lease."""
    for _ in range(500):
        tid = eng.claim(oid, loop)
        if tid is None:
            return
        if tid in hold:
            continue
        post_task(eng, oid, tid, loop)
    raise AssertionError("work did not settle")


def take(eng, oid, tid, loop="loop-01"):
    """Claim until `tid` comes off the ready list. Other tasks claimed on the way stay on their leases."""
    for _ in range(500):
        got = eng.claim(oid, loop)
        assert got is not None, f"{tid} never became ready"
        if got == tid:
            return
    raise AssertionError(f"could not take {tid}")


def drive_until(eng, oid, sign=(), hold=()):
    """Work, and sign the person tasks named in `sign`, until nothing moves."""
    for _ in range(200):
        work(eng, oid, hold=hold)
        todo = [w["task"] for w in eng.snapshot(oid)["waiting"] if w["kind"] == "sign" and w["task"] in sign]
        if not todo:
            return
        for tid in todo:
            eng.sign(oid, tid, "tester")
    raise AssertionError("drive did not settle")


def messages(eng, oid) -> list[str]:
    return [e.message for e in eng.store.events(oid, limit=100000)]


def order_status(eng, oid) -> str:
    return next(o["status"] for o in eng.orders() if o["id"] == oid)


# ───────────────────────── 1. fresh order ─────────────────────────

def test_fresh_order_has_seven_ready_and_nothing_active(eng):
    oid = new_order(eng)
    assert set(eng.ready_list(oid)) == FIRST_SEVEN
    counts = eng.snapshot(oid)["counts"]
    assert counts == {"done": 0, "active": 0, "ready": 7, "blocked": 58, "person": 0}
    assert "trace-ops is ready: everything it needs is on the pages." in messages(eng, oid)


# ───────────────────────── 2. claims ─────────────────────────

def test_claim_follows_rank_and_paused_claims_nothing(eng):
    oid = new_order(eng)
    ready = eng.ready_list(oid)
    assert eng.claim(oid, "loop-01") == ready[0]
    got = [eng.claim(oid, "loop-02") for _ in range(6)]
    assert got == ready[1:]
    assert eng.claim(oid, "loop-03") is None

    eng.set_order_status(oid, "paused")
    assert eng.open_orders() == [oid]
    assert eng.running_orders() == []
    eng.set_order_status(oid, "running")
    assert eng.running_orders() == [oid]


def test_person_task_is_never_claimed(eng):
    oid = new_order(eng)
    take(eng, oid, "survey-prior")
    post_task(eng, oid, "survey-prior")
    assert eng.state(oid, "sign-access").status is Status.PERSON
    while (tid := eng.claim(oid, "loop-02")) is not None:
        assert tid != "sign-access"
        post_task(eng, oid, tid, "loop-02")
    assert eng.state(oid, "sign-access").status is Status.PERSON


# ───────────────────────── 3. leases ─────────────────────────

def test_heartbeat_wrong_loop_false_and_expiry_keeps_try_number(eng):
    oid = new_order(eng)
    tid = eng.claim(oid, "loop-01")
    assert eng.heartbeat(oid, tid, "loop-02", Step.MAKE, 0.5) is False
    assert eng.heartbeat(oid, tid, "loop-01", Step.MAKE, 0.5) is True
    assert eng.fail_try(oid, tid, "loop-01", "a case", None) == "retry"
    assert eng.state(oid, tid).tries == 2

    st = eng.state(oid, tid)
    st.lease_expires = time.time() - 1
    eng.store.save_state(st)
    eng.refresh(oid)
    assert eng.state(oid, tid).status is Status.READY
    assert f"The lease on {tid} ran out. Another loop will take it." in messages(eng, oid)

    assert eng.claim(oid, "loop-02") == tid
    assert eng.state(oid, tid).tries == 2
    assert eng.state(oid, tid).lease == "loop-02"


def test_post_without_the_lease_raises(eng):
    oid = new_order(eng)
    tid = eng.claim(oid, "loop-01")
    with pytest.raises(LeaseLost):
        eng.post(oid, tid, "loop-02", None, answer(eng, oid, tid), {}, None)


# ───────────────────────── 4. posts unlock dependents ─────────────────────────

def test_post_survey_prior_waits_sign_access_and_unlocks_cost_schedule(eng):
    oid = new_order(eng)
    take(eng, oid, "survey-prior")
    post_task(eng, oid, "survey-prior")
    assert eng.state(oid, "sign-access").status is Status.PERSON
    assert eng.state(oid, "cost-schedule").status is Status.READY
    msgs = messages(eng, oid)
    assert "sign-access is waiting for a person." in msgs
    assert "cost-schedule is ready: everything it needs is on the pages." in msgs


# ───────────────────────── 5. soft use ─────────────────────────

def test_soft_use_reruns_a_posted_dependent(eng):
    oid = new_order(eng)
    work(eng, oid, hold={"physics-budget"})
    assert eng.state(oid, "set-targets").status is Status.DONE
    assert eng.state(oid, "physics-budget").status is Status.ACTIVE

    post_task(eng, oid, "physics-budget")
    st = eng.state(oid, "set-targets")
    assert st.stale and st.status is Status.READY
    assert "physics-budget moved. set-targets reruns on the real numbers." in messages(eng, oid)


def test_soft_use_restarts_an_active_dependent(eng):
    oid = new_order(eng)
    work(eng, oid, hold={"physics-budget", "set-targets"})
    assert eng.state(oid, "set-targets").status is Status.ACTIVE
    assert not eng.restart_requested(oid, "set-targets")

    post_task(eng, oid, "physics-budget")
    assert eng.restart_requested(oid, "set-targets")
    assert "physics-budget landed. set-targets reruns on the real numbers." in messages(eng, oid)
    eng.begin_rerun(oid, "set-targets")
    assert not eng.restart_requested(oid, "set-targets")


# ───────────────────────── 6. identical reposts are quiet ─────────────────────────

def test_identical_repost_bumps_nothing_changed_number_does(eng):
    oid = new_order(eng)
    work(eng, oid)
    rv = eng.state(oid, "trace-ops").result_version
    eng.apply_council(oid, "trace-ops", {"choice": "more budget", "reopen": ["trace-ops"]})
    take(eng, oid, "trace-ops")
    post_task(eng, oid, "trace-ops", value=1)
    assert eng.state(oid, "trace-ops").result_version == rv
    assert not eng.state(oid, "set-targets").stale

    eng.apply_council(oid, "trace-ops", {"choice": "more budget", "reopen": ["trace-ops"]})
    take(eng, oid, "trace-ops")
    post_task(eng, oid, "trace-ops", value=2)
    assert eng.state(oid, "trace-ops").result_version == rv + 1
    st = eng.state(oid, "set-targets")
    assert st.stale and st.status is Status.READY


# ───────────────────────── 7. writes, library, artifacts ─────────────────────────

def test_write_to_a_page_not_owned_is_refused(eng):
    oid = new_order(eng)
    take(eng, oid, "define-evals")          # writes only the tests page
    bad = {"numbers": [{"name": "x", "value": 1, "page": "orders"}]}
    post_task(eng, oid, "define-evals", extra=bad)   # orders is not its page: refused
    assert eng.state(oid, "define-evals").result_version == 1  # first post is still a post
    assert eng.store.latest(oid, "orders", "define-evals/x") is None
    assert "define-evals tried to write to the orders page, which it does not own. The write was refused." \
        in messages(eng, oid)


def test_library_offer_lands_with_the_task_rung(eng):
    oid = new_order(eng)
    drive_until(eng, oid, sign=("sign-access",))
    eng.apply_council(oid, "mvm-circuit", {"choice": "more budget", "reopen": ["mvm-circuit"]})
    take(eng, oid, "mvm-circuit")
    post_task(eng, oid, "mvm-circuit", extra={"library": [
        {"name": "mvm-block", "description": "A matrix-vector block.", "files": []}]})
    lib = eng.store.latest(oid, "library", "mvm-block")
    assert lib is not None
    assert lib.value["task"] == "mvm-circuit"
    assert lib.value["rung"] == eng.task_def(oid, "mvm-circuit").rung == "spice"
    assert lib.rung == "spice"


def test_artifacts_are_content_addressed(eng, tmp_path, runs_dir):
    oid = new_order(eng)
    work(eng, oid)
    approach = tmp_path / "approach"
    approach.mkdir()
    (approach / "out.txt").write_text("hello")
    eng.apply_council(oid, "trace-ops", {"choice": "more budget", "reopen": ["trace-ops"]})
    take(eng, oid, "trace-ops")
    post_task(eng, oid, "trace-ops", extra={"artifacts": ["out.txt"]}, approach_dir=approach)
    first = eng.store.latest(oid, "orders", "trace-ops/artifacts").value["files"][0]
    assert first["path"].startswith("pages/trace-ops/") and first["path"].endswith("/out.txt")
    assert (runs_dir / oid / first["path"]).read_text() == "hello"

    eng.apply_council(oid, "trace-ops", {"choice": "more budget", "reopen": ["trace-ops"]})
    take(eng, oid, "trace-ops")
    post_task(eng, oid, "trace-ops", extra={"artifacts": ["out.txt"]}, approach_dir=approach)
    again = eng.store.latest(oid, "orders", "trace-ops/artifacts").value["files"][0]
    assert again["path"] == first["path"]

    eng.apply_council(oid, "trace-ops", {"choice": "more budget", "reopen": ["trace-ops"]})
    take(eng, oid, "trace-ops")
    post_task(eng, oid, "trace-ops", extra={"artifacts": ["../escape.txt"]}, approach_dir=approach)
    assert any("trace-ops listed ../escape.txt" in m for m in messages(eng, oid))


# ───────────────────────── 8. failures, spend, journal ─────────────────────────

def test_fail_try_retries_then_asks_the_council(eng):
    oid = new_order(eng)
    tid = eng.claim(oid, "loop-01")
    results = [eng.fail_try(oid, tid, "loop-01", f"case {i}", None) for i in range(3)]
    assert results == ["retry", "retry", "council"]
    assert eng.store.latest(oid, "tests", f"{tid}/case/1") is not None
    texts = [e.value["text"] for e in eng.store.entries(oid, "journal", author=tid)]
    assert "case 0" in texts


def test_spend_over_the_cap_goes_to_the_council(eng):
    oid = new_order(eng)
    tid = eng.claim(oid, "loop-01")
    eng.add_spend(oid, tid, 5.0)
    assert eng.fail_try(oid, tid, "loop-01", "too dear", None) == "council"


def test_add_spend_never_raises_for_a_valid_task_without_a_lease(eng):
    oid = new_order(eng)
    # every task of the order, whatever its status: ready, blocked, person, unclaimed
    for tid in eng.task_defs(oid):
        eng.add_spend(oid, tid, 0.1)
    assert eng.spent(oid) == pytest.approx(0.1 * 65)

    # a leased task, then the lease goes back: spend still lands. The claim opens a new run, so this
    # run's spend starts at 0; the total keeps the 0.1 spent before it.
    take(eng, oid, "trace-ops")
    eng.add_spend(oid, "trace-ops", 0.25)
    eng.release(oid, "trace-ops", "loop-01", "")
    eng.add_spend(oid, "trace-ops", 0.5)
    st = eng.state(oid, "trace-ops")
    assert st.spent_usd == pytest.approx(0.25 + 0.5)
    assert st.spent_total_usd == pytest.approx(0.1 + 0.25 + 0.5)

    # a finished task (a council or checker call can finish after the post); the run continues, no reset
    work(eng, oid)
    eng.add_spend(oid, "trace-ops", 1.0)
    st = eng.state(oid, "trace-ops")
    assert st.status is Status.DONE
    assert st.spent_usd == pytest.approx(0.25 + 0.5 + 1.0)
    assert st.spent_total_usd == pytest.approx(0.1 + 0.25 + 0.5 + 1.0)
    assert eng.spent(oid) == pytest.approx(0.1 * 64 + 0.1 + 0.25 + 0.5 + 1.0)


def test_add_spend_on_a_dynamic_lab_task(eng):
    oid = new_order(eng)
    key = eng.open_request(oid, "set-targets", "block", "Need a bias block", "A bias stage.")
    lab = f"lab-q{key[2:].lstrip('0')}"
    eng.add_spend(oid, lab, 0.3)
    assert eng.state(oid, lab).spent_usd == pytest.approx(0.3)


def test_journal_same_text_merges(eng):
    oid = new_order(eng)
    eng.journal(oid, "trace-ops", "the same finding")
    entry = eng.journal(oid, "trace-ops", "the same finding")
    assert entry.value["count"] == 2
    assert len(eng.store.entries(oid, "journal", author="trace-ops")) == 1


# ───────────────────────── 9. council ─────────────────────────

def test_apply_council_each_choice(eng):
    oid = new_order(eng)
    eng.apply_council(oid, "trace-ops", {"choice": "more budget", "argument": "more money"})
    st = eng.state(oid, "trace-ops")
    assert (st.cap_usd, st.max_tries) == (10.0, 5)

    eng.apply_council(oid, "trace-ops", {"choice": "another approach", "argument": "a bias-first sizing"})
    st = eng.state(oid, "trace-ops")
    assert (st.max_tries, st.approach_hint) == (7, "a bias-first sizing")

    eng.apply_council(oid, "trace-ops", {"choice": "the fallback", "argument": "use the table"})
    st = eng.state(oid, "trace-ops")
    assert (st.max_tries, st.approach_hint) == (9, "use the table")
    assert eng.store.council(oid, "trace-ops")[-1]["choice"] == "the fallback"

    with pytest.raises(ValueError):
        eng.apply_council(oid, "trace-ops", {"choice": "guess"})


def test_apply_council_reopen_marks_posted_task_stale(eng):
    oid = new_order(eng)
    work(eng, oid)
    eng.apply_council(oid, "trace-ops", {"choice": "more budget", "reopen": ["survey-prior"]})
    st = eng.state(oid, "survey-prior")
    assert st.stale and st.status is Status.READY


def test_apply_council_no_quorum_parks_with_the_argument_as_note(eng):
    oid = new_order(eng)
    take(eng, oid, "trace-ops")
    eng.apply_council(oid, "trace-ops", {"choice": None, "argument": "Two seats were silent."})
    assert order_status(eng, oid) == "parked"
    assert eng.store.get_order(oid)["note"] == "Two seats were silent."
    st = eng.state(oid, "trace-ops")
    assert st.lease is None and st.lease_expires is None and st.status is Status.READY
    assert eng.claim(oid, "loop-02") is None   # a parked order claims nothing
    rec = eng.store.council(oid, "trace-ops")[-1]
    assert rec["choice"] is None and rec["argument"] == "Two seats were silent."
    assert any(e.value["text"] == "Two seats were silent." and e.value["kind"] == "council"
               for e in eng.store.entries(oid, "journal", author="trace-ops"))
    events = [e for e in eng.store.events(oid, limit=100000) if e.kind == "council"]
    assert events[-1].task_id == "trace-ops"
    assert events[-1].message == ("The council could not reach a quorum on trace-ops. "
                                  "The order is parked until a person resumes it.")


def test_apply_council_no_quorum_default_note_and_no_lease_needed(eng):
    oid = new_order(eng)
    eng.apply_council(oid, "trace-ops", {"choice": None})
    assert order_status(eng, oid) == "parked"
    assert eng.store.get_order(oid)["note"] == "The council could not reach a quorum."
    assert eng.state(oid, "trace-ops").lease is None


def test_apply_council_no_quorum_still_rejects_unknown_choice(eng):
    oid = new_order(eng)
    with pytest.raises(ValueError):
        eng.apply_council(oid, "trace-ops", {"choice": "guess"})
    assert order_status(eng, oid) == "running"


def test_apply_council_park_parks_the_order(eng):
    oid = new_order(eng)
    eng.apply_council(oid, "trace-ops", {"choice": "park the order", "argument": "needs a person"})
    assert order_status(eng, oid) == "parked"
    assert eng.claim(oid, "loop-01") is None


def test_foundry_attempts_counts_only_this_orders_foundry_submissions(eng):
    oid = new_order(eng)
    other = new_order(eng)
    assert eng.foundry_attempts(oid) == 0
    eng.store.start_attempt(Attempt(order_id=oid, task_id="foundry-accept", try_n=1, approach=0,
                                    role="foundry", workdir="/w/1"))
    eng.store.start_attempt(Attempt(order_id=oid, task_id="trace-ops", try_n=1, approach=0,
                                    role="maker", workdir="/w/2"))
    eng.store.start_attempt(Attempt(order_id=other, task_id="foundry-accept", try_n=1, approach=0,
                                    role="foundry", workdir="/w/3"))
    assert eng.foundry_attempts(oid) == 1
    eng.store.start_attempt(Attempt(order_id=oid, task_id="foundry-accept", try_n=2, approach=0,
                                    role="foundry", workdir="/w/4"))
    assert eng.foundry_attempts(oid) == 2
    assert eng.foundry_attempts(other) == 1
    assert 1 + eng.foundry_attempts(oid) == 3   # the submission number for the next attempt


# ───────────────────────── 10. requests become lab tasks ─────────────────────────

def test_open_request_creates_a_lab_task_in_the_requesters_lane(eng):
    oid = new_order(eng)
    n = len(eng.task_defs(oid))
    key = eng.open_request(oid, "set-targets", "block", "Need a bias block",
                           "A bias stage that holds the operating point.")
    assert key == "Q-24"
    lab = eng.task_def(oid, "lab-q24")
    assert lab.kind == "lab" and lab.dynamic
    assert lab.lane == eng.task_def(oid, "set-targets").lane
    assert lab.needs == ("sign-access",)
    assert lab.rung == "spice"
    assert eng.state(oid, "lab-q24").status is Status.BLOCKED
    assert "lab-q24" in eng.state(oid, "set-targets").extra_uses
    assert "lab-q24" in eng.graph(oid).uses_of("set-targets")
    assert len(eng.task_defs(oid)) == n + 1

    assert eng.open_request(oid, "set-targets", "block", "  need a BIAS block ", "other") == "Q-24"
    assert len(eng.task_defs(oid)) == n + 1

    assert eng.open_request(oid, "lab-q24", "answer", "A lab's own question", "detail") == "Q-25"
    assert len(eng.task_defs(oid)) == n + 1
    assert eng.store.latest(oid, "requests", "Q-25").value["status"] == "noted"


# ───────────────────────── 11. signatures ─────────────────────────

def test_sign_refusals_and_the_exact_sentence(eng):
    oid = new_order(eng)
    with pytest.raises(ValueError, match="not a person task"):
        eng.sign(oid, "trace-ops", "me")
    with pytest.raises(ValueError, match="not waiting"):
        eng.sign(oid, "sign-access", "me")

    drive_until(eng, oid, sign=(), hold=())
    eng.sign(oid, "sign-access", "Ada")
    assert eng.state(oid, "sign-access").status is Status.DONE
    assert "sign-access was signed by a person. The process kits and tool licences arrive." in messages(eng, oid)
    assert eng.store.latest(oid, "orders", "sign-access/signature").value["signer"] == "Ada"


def test_sign_refused_while_a_need_is_stale(eng):
    oid = new_order(eng)
    drive_until(eng, oid, sign=("sign-access",))
    assert eng.state(oid, "sign-tapeout").status is Status.PERSON
    eng.apply_council(oid, "sign-tapeout", {"choice": "more budget", "reopen": ["predict-lock"]})
    with pytest.raises(ValueError, match="predict-lock is rerunning. Sign once it posts again."):
        eng.sign(oid, "sign-tapeout", "Ada")

    take(eng, oid, "predict-lock")
    post_task(eng, oid, "predict-lock")
    eng.sign(oid, "sign-tapeout", "Ada")
    assert "sign-tapeout was signed by a person. The predictions and GDSII files it covers are locked." \
        in messages(eng, oid)


def test_signed_task_needs_signing_again_when_a_need_moves(eng):
    oid = new_order(eng)
    drive_until(eng, oid, sign=("sign-access",))
    assert eng.state(oid, "sign-access").status is Status.DONE
    eng.apply_council(oid, "trace-ops", {"choice": "more budget", "reopen": ["survey-prior"]})
    take(eng, oid, "survey-prior")
    post_task(eng, oid, "survey-prior", value=2)
    assert eng.state(oid, "sign-access").status is Status.PERSON
    assert "survey-prior moved. sign-access needs its signature again." in messages(eng, oid)


# ───────────────────────── 12. the foundry ─────────────────────────

def test_foundry_wait_rejection_and_acceptance(eng):
    oid = new_order(eng)
    drive_until(eng, oid, sign=("sign-access",), hold=("foundry-accept",))
    assert eng.state(oid, "foundry-accept").status is Status.BLOCKED   # sign-tapeout not signed yet

    eng.sign(oid, "sign-tapeout", "Ada")
    assert eng.state(oid, "foundry-accept").status is Status.READY

    eng.apply_council(oid, "sign-tapeout", {"choice": "more budget", "reopen": ["sign-tapeout"]})
    assert eng.state(oid, "sign-tapeout").status is Status.PERSON
    assert eng.state(oid, "foundry-accept").status is Status.BLOCKED
    eng.sign(oid, "sign-tapeout", "Ada")
    assert eng.state(oid, "foundry-accept").status is Status.READY

    take(eng, oid, "foundry-accept")
    eng.foundry_wait(oid, "foundry-accept", "loop-01")
    st = eng.state(oid, "foundry-accept")
    assert st.lease == FOUNDRY_LEASE and st.status is Status.ACTIVE and st.lease_expires is None
    eng.refresh(oid)
    assert eng.state(oid, "foundry-accept").lease == FOUNDRY_LEASE
    waiting = eng.snapshot(oid)["waiting"]
    assert {"task": "foundry-accept", "kind": "foundry", "label": "Record the foundry's answer"} in waiting

    eng.foundry_result(oid, "foundry-accept", False, "metal2 spacing fails DRC")
    assert eng.state(oid, "finish-gdsii").stale
    assert eng.state(oid, "sign-tapeout").status is Status.PERSON
    assert eng.store.latest(oid, "tests", "finish-gdsii/case/1").value["case"] == "metal2 spacing fails DRC"
    assert any(e.value["text"] == "metal2 spacing fails DRC" for e in eng.store.entries(oid, "journal", author="foundry-accept"))
    assert "The foundry rejected the files. finish-gdsii reopens with the foundry's report as a new test." \
        in messages(eng, oid)

    # Fix path: finish-gdsii reruns, sign-tapeout is signed again, the foundry takes the files.
    drive_until(eng, oid, sign=("sign-tapeout",), hold=("foundry-accept",))
    assert eng.state(oid, "sign-tapeout").status is Status.DONE
    assert eng.state(oid, "foundry-accept").status is Status.ACTIVE   # held by loop-01 again
    eng.foundry_wait(oid, "foundry-accept", "loop-01")
    eng.foundry_result(oid, "foundry-accept", True, "accepted")
    assert "The foundry accepted the files." in messages(eng, oid)
    assert eng.state(oid, "foundry-accept").status is Status.DONE
    assert order_status(eng, oid) == "finished"


# ───────────────────────── 13. a whole order ─────────────────────────

def test_whole_order_finishes_with_the_blueprint_sentence(eng, bp):
    oid = new_order(eng)
    drive_until(eng, oid, sign=("sign-access", "sign-tapeout"))
    snap = eng.snapshot(oid)
    assert snap["counts"]["done"] == len(bp.task_list) == 65
    assert all(t["status"] == "done" for t in snap["tasks"].values())
    assert order_status(eng, oid) == "finished"
    assert snap["finished"] and not snap["running"]
    last = eng.store.events(oid, limit=100000)[-1]
    assert last.kind == "finish"
    assert last.message == bp.raw["meta"]["finished"]


# ───────────────────────── 14. shapes for the UI ─────────────────────────

def test_snapshot_and_order_spec_shapes(eng, bp):
    oid = new_order(eng)
    snap = eng.snapshot(oid)
    assert set(snap) == {"order", "counts", "tasks", "ready", "leases", "waiting", "events",
                         "last_event", "spent_usd", "p5_ok", "finished", "running"}
    assert sum(snap["counts"].values()) == 65
    assert set(snap["ready"]) == FIRST_SEVEN
    t = snap["tasks"]["trace-ops"]
    assert set(t) >= {"status", "step", "tries", "progress", "lease", "stale", "restart",
                      "result_version", "spent_usd", "cap_usd", "last_outcome", "failed", "dynamic", "note"}
    assert t["dynamic"] is False and t["failed"] is False

    drive_until(eng, oid, sign=("sign-access",))
    snap = eng.snapshot(oid)
    assert sum(snap["counts"].values()) == 65
    kinds = {(w["task"], w["kind"]) for w in snap["waiting"]}
    assert kinds == {("sign-tapeout", "sign")}
    assert snap["leases"] == []
    evs = snap["events"]
    assert evs and len(evs) <= 200
    rest = eng.snapshot(oid, after_event=evs[-1]["id"])["events"]
    assert rest and rest[-1]["id"] == snap["last_event"]
    assert eng.snapshot(oid, after_event=snap["last_event"])["events"] == []

    spec = eng.order_spec(oid)
    assert {"stages", "pages", "meta", "tasks"} <= set(spec)
    assert len(spec["tasks"]) == 65
    row = next(r for r in spec["tasks"] if r["id"] == "sign-tapeout")
    assert row["state"] == "person" and row["lease"] is None and row["progress"] is None
    row = next(r for r in spec["tasks"] if r["id"] == "trace-ops")
    assert row["state"] == "done" and row["lease"] is None and row["progress"] is None


# ───────────────────────── settings ─────────────────────────

def test_update_settings_persists_and_is_loaded_on_restart(eng, tmp_path, bp, runs_dir):
    eng.update_settings(Settings(lease_ttl_s=42.0))
    eng.store.close()
    store = Store(tmp_path / "f.sqlite")
    again = Engine(store, bp, runs_dir, tools=FakeTools(bp))
    assert again.settings.lease_ttl_s == 42.0
    store.close()


# ───────────────────────── 15. hardening rules (DESIGN §5.4) ─────────────────────────

def test_tests_page_names_are_refused_and_the_hidden_entry_is_unchanged(eng):
    oid = new_order(eng)
    eng.store.put_entry(oid, "tests", "define-evals/hidden", {"sealed": "the cases"}, author="factory", hidden=True)
    before = eng.store.latest(oid, "tests", "define-evals/hidden", include_hidden=True)
    take(eng, oid, "define-evals")
    nums = [{"name": n, "value": 1, "page": "tests"} for n in ["open", "hidden", "x/../y", "summary"]]
    post_task(eng, oid, "define-evals", extra={"numbers": nums})
    after = eng.store.latest(oid, "tests", "define-evals/hidden", include_hidden=True)
    assert after.version == before.version and after.value == before.value and after.hidden
    assert eng.store.latest(oid, "tests", "define-evals/open", include_hidden=True) is None
    summary = eng.store.latest(oid, "tests", "define-evals/summary", include_hidden=True)
    assert summary is not None and summary.author == "define-evals" and summary.value != 1   # the engine's, not the number
    msgs = messages(eng, oid)
    assert "define-evals used a number name the factory keeps for itself: open." in msgs
    assert "define-evals used a number name that is not allowed: x/../y." in msgs


def test_unnamed_page_goes_to_the_first_written_page(eng):
    oid = new_order(eng)
    take(eng, oid, "define-evals")          # writes only the tests page
    post_task(eng, oid, "define-evals", extra={"numbers": [{"name": "coverage", "value": 3}]})
    assert eng.store.latest(oid, "tests", "define-evals/coverage").value == 3
    assert eng.store.latest(oid, "orders", "define-evals/coverage") is None


def test_unnamed_page_goes_to_orders_when_the_task_writes_orders(eng):
    oid = new_order(eng)
    take(eng, oid, "trace-ops")
    post_task(eng, oid, "trace-ops", extra={"numbers": [{"name": "rate", "value": 7}]})
    assert eng.store.latest(oid, "orders", "trace-ops/rate").value == 7


def test_task_with_no_writes_refuses_its_numbers_with_one_event(eng):
    import dataclasses
    oid = new_order(eng)
    d = dataclasses.replace(eng.task_def(oid, "trace-ops"), writes=())
    before = len(messages(eng, oid))
    changed = eng._write_answer(oid, d, {"numbers": [{"name": "a", "value": 1}, {"name": "b", "value": 2}]},
                                None, [], {})
    assert changed is False
    assert messages(eng, oid)[before:] == ["trace-ops has no page it may write to, so its numbers were refused."]
    assert eng.store.latest(oid, "orders", "trace-ops/a") is None


def test_give_up_three_times_parks_the_order_with_the_note(eng):
    oid = new_order(eng)
    tid = eng.claim(oid, "loop-01")
    eng.give_up(oid, tid, "loop-01", "the agent crashed")
    st = eng.state(oid, tid)
    assert st.errors == 1 and st.lease is None and st.status is Status.READY
    assert order_status(eng, oid) == "running"
    for _ in range(2):
        assert eng.claim(oid, "loop-01") == tid
        eng.give_up(oid, tid, "loop-01", "the agent crashed")
    assert eng.state(oid, tid).errors == 3
    assert order_status(eng, oid) == "parked"
    note = (f"{tid} hit the same error 3 times: the agent crashed. "
            "The order is parked until a person resumes it.")
    assert eng.store.get_order(oid)["note"] == note
    assert note in messages(eng, oid)
    assert eng.claim(oid, "loop-02") is None


def test_give_up_without_the_lease_does_not_raise(eng):
    oid = new_order(eng)
    eng.give_up(oid, "trace-ops", "loop-99", "not my task")
    assert eng.state(oid, "trace-ops").errors == 1
    assert "trace-ops stopped on an error: not my task" in messages(eng, oid)


def test_errors_reset_on_a_post_but_not_on_a_failed_try(eng):
    oid = new_order(eng)
    tid = eng.claim(oid, "loop-01")
    eng.give_up(oid, tid, "loop-01", "x")
    assert eng.state(oid, tid).errors == 1
    take(eng, oid, tid)
    assert eng.fail_try(oid, tid, "loop-01", "a case", None) == "retry"
    assert eng.state(oid, tid).errors == 1
    eng.release(oid, tid, "loop-01", "")
    eng.give_up(oid, tid, "loop-01", "y")
    take(eng, oid, tid)
    post_task(eng, oid, tid)
    assert eng.state(oid, tid).errors == 0


def test_stale_rerun_starts_with_zero_spend_and_the_total_keeps_the_sum(eng):
    oid = new_order(eng)
    work(eng, oid)
    eng.add_spend(oid, "trace-ops", 0.4)
    assert eng.state(oid, "trace-ops").spent_usd == pytest.approx(0.4)
    eng.apply_council(oid, "trace-ops", {"choice": "more budget", "reopen": ["trace-ops"]})
    take(eng, oid, "trace-ops")
    st = eng.state(oid, "trace-ops")
    assert st.spent_usd == 0.0
    assert st.spent_total_usd == pytest.approx(0.4)
    eng.add_spend(oid, "trace-ops", 0.1)
    st = eng.state(oid, "trace-ops")
    assert st.spent_usd == pytest.approx(0.1)
    assert st.spent_total_usd == pytest.approx(0.5)
    assert eng.spent(oid) == pytest.approx(0.5)
    assert eng.snapshot(oid)["tasks"]["trace-ops"]["spent_total_usd"] == pytest.approx(0.5)


def test_recover_releases_loop_leases_and_keeps_the_foundry_lease(eng):
    oid = new_order(eng)
    a = eng.claim(oid, "loop-01")
    b = eng.claim(oid, "loop-02")
    c = eng.claim(oid, "loop-03")
    st = eng.state(oid, c)
    st.lease = FOUNDRY_LEASE
    st.lease_expires = None
    eng.store.save_state(st)
    assert eng.recover() == 2
    for tid in (a, b):
        s = eng.state(oid, tid)
        assert s.lease is None and s.status is Status.READY
        assert f"The factory restarted. {tid} goes back to the ready list." in messages(eng, oid)
    assert eng.state(oid, c).lease == FOUNDRY_LEASE
    assert eng.recover() == 0


def test_resigning_the_same_covers_does_not_make_dependents_stale(eng):
    oid = new_order(eng)
    drive_until(eng, oid, sign=("sign-access",))
    dependents = [t for t in eng.graph(oid).dependents("sign-access")
                  if eng.state(oid, t).result_version >= 1]
    assert dependents
    before = {t: eng.state(oid, t).result_version for t in dependents}

    eng.apply_council(oid, "sign-access", {"choice": "more budget", "reopen": ["sign-access"]})
    sig_v = eng.store.latest(oid, "orders", "sign-access/signature").version
    signed_v = eng.state(oid, "sign-access").result_version
    eng.sign(oid, "sign-access", "tester")
    assert eng.store.latest(oid, "orders", "sign-access/signature").version == sig_v + 1   # still stored
    assert eng.state(oid, "sign-access").result_version == signed_v                    # nothing new covered
    assert eng.state(oid, "sign-access").status is Status.DONE
    for t in dependents:
        assert not eng.state(oid, t).stale
        assert eng.state(oid, t).result_version == before[t]

    # a different signer is a different signature: dependents are reached
    eng.apply_council(oid, "sign-access", {"choice": "more budget", "reopen": ["sign-access"]})
    eng.sign(oid, "sign-access", "someone else")
    assert all(eng.state(oid, t).stale for t in dependents)


def test_a_bad_reopen_id_is_journaled_and_does_not_raise(eng):
    oid = new_order(eng)
    work(eng, oid)
    eng.apply_council(oid, "trace-ops", {"choice": "more budget", "reopen": ["no-such-task", "survey-prior"]})
    assert eng.state(oid, "survey-prior").stale
    rec = eng.store.council(oid, "trace-ops")[-1]
    assert rec["reopen"] == ["survey-prior"]
    assert any(e.value["text"] == "The council asked to reopen no-such-task, which is not a task of this order."
               and e.value["kind"] == "finding"
               for e in eng.store.entries(oid, "journal", author="trace-ops"))


def test_approach_hint_is_set_for_another_approach_and_cleared_by_a_post(eng):
    oid = new_order(eng)
    eng.apply_council(oid, "trace-ops", {"choice": "another approach", "argument": "bias first"})
    assert eng.state(oid, "trace-ops").approach_hint == "bias first"
    eng.apply_council(oid, "trace-ops", {"choice": "more budget", "argument": "more money"})
    assert eng.state(oid, "trace-ops").approach_hint == "bias first"
    take(eng, oid, "trace-ops")
    post_task(eng, oid, "trace-ops")
    assert eng.state(oid, "trace-ops").approach_hint is None


def test_foundry_result_closes_the_running_foundry_attempt(eng):
    oid = new_order(eng)
    drive_until(eng, oid, sign=("sign-access",), hold=("foundry-accept",))
    eng.sign(oid, "sign-tapeout", "Ada")
    take(eng, oid, "foundry-accept")
    eng.foundry_wait(oid, "foundry-accept", "loop-01")
    a1 = eng.store.start_attempt(Attempt(order_id=oid, task_id="foundry-accept", try_n=1, approach=0,
                                         role="foundry", workdir="/w/f1"))
    eng.foundry_result(oid, "foundry-accept", False, "metal2 spacing fails DRC\nsecond line")
    att = eng.store.get_attempt(a1)
    assert att.outcome == "fail" and att.summary == "metal2 spacing fails DRC" and att.ended_at is not None

    drive_until(eng, oid, sign=("sign-tapeout",), hold=("foundry-accept",))
    eng.foundry_wait(oid, "foundry-accept", "loop-01")
    a2 = eng.store.start_attempt(Attempt(order_id=oid, task_id="foundry-accept", try_n=2, approach=0,
                                         role="foundry", workdir="/w/f2"))
    eng.foundry_result(oid, "foundry-accept", True, "accepted")
    att = eng.store.get_attempt(a2)
    assert att.outcome == "pass" and att.summary == "accepted"
    assert eng.store.get_attempt(a1).outcome == "fail"


def test_fail_try_finding_writes_no_case_entry_but_counts_the_try(eng):
    oid = new_order(eng)
    tid = eng.claim(oid, "loop-01")
    assert eng.fail_try(oid, tid, "loop-01", "no runnable test", None, kind="finding") == "retry"
    assert eng.store.entries(oid, "tests", prefix=f"{tid}/case/", include_hidden=True) == []
    st = eng.state(oid, tid)
    assert st.tries == 2 and st.last_outcome == "fail"
    assert any(e.value["text"] == "no runnable test" and e.value["kind"] == "finding"
               for e in eng.store.entries(oid, "journal", author=tid))
    assert eng.fail_try(oid, tid, "loop-01", "again", None, kind="finding") == "retry"
    assert eng.fail_try(oid, tid, "loop-01", "again", None, kind="finding") == "council"
    with pytest.raises(ValueError):
        eng.fail_try(oid, tid, "loop-01", "x", None, kind="guess")


def test_journal_key_includes_the_kind(eng):
    oid = new_order(eng)
    a = eng.journal(oid, "trace-ops", "same text", "finding")
    b = eng.journal(oid, "trace-ops", "same text", "case")
    assert a.key != b.key
    assert eng.journal(oid, "trace-ops", "same text", "case").value["count"] == 2


def test_artifacts_are_copied_before_the_engine_lock_is_taken(eng, tmp_path, monkeypatch):
    oid = new_order(eng)
    work(eng, oid)
    approach = tmp_path / "approach"
    approach.mkdir()
    (approach / "out.txt").write_text("hello")
    eng.apply_council(oid, "trace-ops", {"choice": "more budget", "reopen": ["trace-ops"]})
    take(eng, oid, "trace-ops")
    seen: list[bool] = []
    orig = eng._stash

    def spy(order_id, folder, src):
        seen.append(eng._lock._is_owned())
        return orig(order_id, folder, src)

    monkeypatch.setattr(eng, "_stash", spy)
    post_task(eng, oid, "trace-ops", extra={"artifacts": ["out.txt"]}, approach_dir=approach)
    assert seen == [False]
    assert eng.store.latest(oid, "orders", "trace-ops/artifacts") is not None


def test_post_checks_the_lease_again_under_the_lock(eng):
    oid = new_order(eng)
    tid = eng.claim(oid, "loop-01")
    st = eng.state(oid, tid)
    st.lease = "loop-02"
    eng.store.save_state(st)
    with pytest.raises(LeaseLost):
        eng.post(oid, tid, "loop-01", None, answer(eng, oid, tid), {}, None)
    assert eng.store.latest(oid, "orders", f"{tid}/summary") is None


def test_refresh_is_cheap_when_nothing_changed(eng, monkeypatch):
    oid = new_order(eng)
    eng.refresh(oid)
    calls = []
    orig = eng._states

    def counting(o):
        calls.append(o)
        return orig(o)

    monkeypatch.setattr(eng, "_states", counting)
    eng.refresh(oid)
    assert calls == []
    eng.refresh(oid, force=True)
    assert calls == [oid]


def test_plain_refresh_still_expires_a_lease_when_its_time_is_up(eng):
    eng.update_settings(Settings(lease_ttl_s=0.05))
    oid = new_order(eng)
    tid = eng.claim(oid, "loop-01")
    time.sleep(0.1)
    eng.refresh(oid)
    assert eng.state(oid, tid).status is Status.READY
    assert f"The lease on {tid} ran out. Another loop will take it." in messages(eng, oid)


def test_council_spend_counts_to_the_total_but_not_the_run_cap(eng):
    oid = new_order(eng)
    take(eng, oid, "trace-ops")
    eng.add_spend(oid, "trace-ops", 0.5)
    eng.add_spend(oid, "trace-ops", 4.0, counts_to_cap=False)
    st = eng.state(oid, "trace-ops")
    assert st.spent_usd == 0.5 and st.spent_total_usd == 4.5
    assert eng.spent(oid) == 4.5


def test_council_count_resets_when_a_person_resumes_a_parked_order(eng):
    oid = new_order(eng)
    take(eng, oid, "trace-ops")
    eng.apply_council(oid, "trace-ops", {"choice": "the fallback", "argument": "x", "reopen": []})
    assert eng.state(oid, "trace-ops").councils == 1
    eng.set_order_status(oid, "parked", "Parked by the test.")
    eng.set_order_status(oid, "running")
    assert eng.state(oid, "trace-ops").councils == 0


# ───────────────────────── errors, budgets, stashing (DESIGN §5.4) ─────────────────────────


def test_fail_try_then_give_up_three_times_parks_the_order(eng):
    oid = new_order(eng)
    tid = eng.claim(oid, "loop-01")
    for i in range(3):
        if i:
            assert eng.claim(oid, "loop-01") == tid
        eng.fail_try(oid, tid, "loop-01", f"case {i}", None)
        eng.give_up(oid, tid, "loop-01", "the agent crashed")
    assert eng.state(oid, tid).errors == 3
    assert order_status(eng, oid) == "parked"


def test_resume_after_a_park_clears_errors_and_councils(eng):
    oid = new_order(eng)
    take(eng, oid, "trace-ops")
    eng.apply_council(oid, "trace-ops", {"choice": "the fallback", "argument": "x", "reopen": []})
    eng.give_up(oid, "trace-ops", "loop-01", "boom")
    for _ in range(2):
        assert eng.claim(oid, "loop-01") == "trace-ops"
        eng.give_up(oid, "trace-ops", "loop-01", "boom")
    assert order_status(eng, oid) == "parked"
    eng.set_order_status(oid, "running")
    st = eng.state(oid, "trace-ops")
    assert st.errors == 0 and st.councils == 0


def test_more_budget_doubles_the_run_cap_and_a_new_run_restores_the_settings(eng):
    oid = new_order(eng)
    base = eng.order_settings(oid)
    tid = eng.claim(oid, "loop-01")
    eng.apply_council(oid, tid, {"choice": "more budget", "reopen": []})
    st = eng.state(oid, tid)
    assert st.cap_usd == pytest.approx(base.cap_usd * 2)
    assert st.max_tries == base.max_tries + 2
    post_task(eng, oid, tid)
    eng.apply_council(oid, tid, {"choice": "park the order", "argument": "", "reopen": [tid]})
    eng.set_order_status(oid, "running")
    take(eng, oid, tid)
    st = eng.state(oid, tid)
    assert st.cap_usd == pytest.approx(base.cap_usd)
    assert st.max_tries == base.max_tries
    assert st.spent_usd == 0.0


def test_stash_leaves_no_tmp_files_and_concurrent_stashes_make_one_complete_file(eng, tmp_path):
    oid = new_order(eng)
    src = tmp_path / "data.bin"
    src.write_bytes(b"x" * 200_000)
    results: list = []
    errors: list = []
    barrier = threading.Barrier(8)

    def stash() -> None:
        try:
            barrier.wait()
            results.append(eng._stash(oid, "trace-ops", src))
        except Exception as exc:  # reported below, never swallowed
            errors.append(exc)

    threads = [threading.Thread(target=stash) for _ in range(8)]
    for t in threads:
        t.start()
    for t in threads:
        t.join()
    assert errors == []
    assert len(results) == 8 and len(set(results)) == 1
    rel, sha, size = results[0]
    assert size == 200_000
    dest = eng.runs_dir / oid / rel
    assert dest.read_bytes() == src.read_bytes()
    assert list(eng.runs_dir.rglob("*.tmp-*")) == []
    assert sorted(p.name for p in dest.parent.iterdir()) == [dest.name]


def test_fallback_registry_gets_the_engines_runs_dir(tmp_path, bp, runs_dir, monkeypatch):
    import factory.tools as tools_mod

    seen: dict = {}

    class SpyRegistry:
        def __init__(self, blueprint, **kwargs):
            seen.update(kwargs)

    monkeypatch.setattr(tools_mod, "ToolRegistry", SpyRegistry)
    store = Store(tmp_path / "fallback.sqlite")
    try:
        engine = Engine(store, bp, runs_dir, Settings())
        assert isinstance(engine._registry(), SpyRegistry)
        assert seen["runs_dir"] == engine.runs_dir == runs_dir
    finally:
        store.close()
