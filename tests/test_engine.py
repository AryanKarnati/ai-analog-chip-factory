"""Tests for factory/engine.py (DESIGN.md §4). No network, no model calls."""
import dataclasses
import threading
import time

import pytest

from factory.blueprint import Blueprint
from factory.contracts import FOUNDRY_LEASE, Attempt, Settings, Status, Step
from factory.engine import Engine, LeaseLost
from factory.store import Store
from factory.tools import ToolRegistry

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
    """Post a fake answer. A task that seals test items hands over two short ones."""
    ans = answer(eng, oid, tid, value, extra)
    if "seal-tests" in eng.task_def(oid, tid).tools and "seal" not in ans:
        approach_dir = eng.runs_dir / "fake-maker"
        approach_dir.mkdir(parents=True, exist_ok=True)
        (approach_dir / "items.json").write_text('["one", "two"]', encoding="utf-8")
        ans["seal"] = [{"file": "items.json"}]
    eng.post(oid, tid, loop, None, ans, dict(eng.state(oid, tid).claim_inputs), approach_dir)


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


def test_a_library_block_keeps_its_files_and_a_changed_file_is_a_move(eng, tmp_path):
    oid = new_order(eng)
    drive_until(eng, oid, sign=("sign-access",))
    folder = tmp_path / "approach"
    folder.mkdir()
    offer = {"library": [{"name": "mvm-block", "description": "A block.", "files": ["cell.sp", "gone.sp", "../f.sqlite"]}]}

    def offer_again(text):
        (folder / "cell.sp").write_text(text, encoding="utf-8")
        eng.apply_council(oid, "mvm-circuit", {"choice": "more budget", "reopen": ["mvm-circuit"]})
        take(eng, oid, "mvm-circuit")
        post_task(eng, oid, "mvm-circuit", extra=offer, approach_dir=folder)
        return eng.store.latest(oid, "library", "mvm-block"), eng.state(oid, "mvm-circuit").result_version

    first, v1 = offer_again("* one")
    (kept,) = first.value["files"]
    assert kept["name"] == "cell.sp" and (eng.runs_dir / oid / kept["path"]).read_text() == "* one"
    assert "mvm-circuit listed gone.sp, which is missing or outside its folder. It was skipped." in messages(eng, oid)
    same, v2 = offer_again("* one")
    assert (same.version, v2) == (first.version, v1)
    changed, v3 = offer_again("* two")
    assert changed.version == first.version + 1 and v3 == v1 + 1


def test_a_block_name_cannot_reach_another_tasks_entry(eng):
    oid = new_order(eng)
    drive_until(eng, oid, sign=("sign-access",), hold=("kv-circuit",))
    before = eng.store.latest(oid, "library", "lab-kv/x")
    post_task(eng, oid, "kv-circuit", extra={"library": [
        {"name": "lab-kv/x", "description": "not mine", "files": []}, {"name": "kv-cell", "description": "mine"}]})
    assert eng.store.latest(oid, "library", "lab-kv/x").to_dict() == before.to_dict()
    assert eng.store.latest(oid, "library", "kv-cell").value["files"] == []
    assert "kv-circuit used a block name that is not allowed: lab-kv/x." in messages(eng, oid)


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


def test_nobody_signs_and_nothing_is_sent_while_a_task_far_upstream_is_redone(eng):
    """DESIGN 5.5 T. attn-layout is several steps before the signature: its rerun has not reached the GDSII yet."""
    oid = new_order(eng)
    drive_until(eng, oid, sign=("sign-access",))
    eng.apply_council(oid, "floorplan", {"choice": "more budget", "reopen": ["attn-layout"]})
    assert eng.state(oid, "finish-gdsii").status is Status.DONE
    snap = eng.snapshot(oid)
    assert snap["tasks"]["sign-tapeout"]["status"] == "blocked"
    assert snap["tasks"]["sign-tapeout"]["waits_for"] == ["attn-layout"] and not snap["waiting"]
    with pytest.raises(ValueError, match="attn-layout is rerunning. Sign once it posts again."):
        eng.sign(oid, "sign-tapeout", "Ada")
    take(eng, oid, "attn-layout")
    post_task(eng, oid, "attn-layout")                                   # the same numbers: nothing moved
    eng.sign(oid, "sign-tapeout", "Ada")
    assert eng.state(oid, "foundry-accept").status is Status.READY and eng.holds_still(oid, "foundry-accept")

    eng.apply_council(oid, "floorplan", {"choice": "more budget", "reopen": ["attn-layout"]})
    assert eng.state(oid, "sign-tapeout").status is Status.DONE, "nothing it covers has moved yet"
    assert eng.state(oid, "foundry-accept").status is Status.BLOCKED and not eng.holds_still(oid, "foundry-accept")
    take(eng, oid, "attn-layout")
    post_task(eng, oid, "attn-layout", value=2)                          # now it moved: what stands on it goes first
    assert "assemble-chip" in eng.snapshot(oid)["tasks"]["foundry-accept"]["waits_for"]
    work(eng, oid, hold=("foundry-accept",))
    assert eng.state(oid, "sign-tapeout").status is Status.DONE, "the reruns gave the same files: the signature holds"
    assert eng.state(oid, "foundry-accept").status is Status.ACTIVE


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
    assert eng.state(oid, "sign-tapeout").stale
    assert eng.snapshot(oid)["tasks"]["sign-tapeout"]["waits_for"] == ["finish-gdsii"]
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
    assert last.message == eng.finish_text(oid) == \
        "Dry run finished: every task of order 1 is done and the simulated foundry accepted its files. " \
        "No chip was designed: the files are placeholders."


# ───────────────────────── 14. shapes for the UI ─────────────────────────

def test_snapshot_and_order_spec_shapes(eng, bp):
    oid = new_order(eng)
    snap = eng.snapshot(oid)
    assert set(snap) == {"order", "counts", "tasks", "ready", "leases", "waiting", "events",
                         "last_event", "spent_usd", "p5_ok", "live", "order_cap_usd", "hold",
                         "finished", "finish_text", "stages", "running"}
    assert sum(snap["counts"].values()) == 65
    assert set(snap["ready"]) == FIRST_SEVEN
    t = snap["tasks"]["trace-ops"]
    assert set(t) >= {"status", "step", "tries", "progress", "lease", "stale", "restart",
                      "result_version", "spent_usd", "cap_usd", "errors", "councils", "last_outcome", "failed",
                      "dynamic", "note"}
    assert t["dynamic"] is False and t["failed"] is False

    drive_until(eng, oid, sign=("sign-access",))
    snap = eng.snapshot(oid)
    assert sum(snap["counts"].values()) == 65
    kinds = {(w["task"], w["kind"]) for w in snap["waiting"]}
    assert kinds == {("sign-tapeout", "sign")}
    assert snap["leases"] == []
    evs = snap["events"]                                     # a page that opens late gets the newest, not the first
    assert len(evs) == 200 and evs[-1]["id"] == snap["last_event"]
    assert [e["id"] for e in evs] == sorted(e["id"] for e in evs)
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


def test_recover_deletes_the_hidden_tests_a_crash_left_behind(eng):
    oid = new_order(eng)
    checker = eng.runs_dir / oid / "checker"
    for rel in ("run/factory-hidden-1/test_a.py", "trace-ops/try-1-ab/tests/hidden/test_a.py",
                "trace-ops/try-1-ab/sealed/items.json", "trace-ops/try-1-ab/tests/open/test_b.py"):
        (checker / rel).parent.mkdir(parents=True, exist_ok=True)
        (checker / rel).write_text("x", encoding="utf-8")
    eng.recover()
    assert [p.relative_to(checker).as_posix() for p in checker.rglob("*") if p.is_file()] == [
        "trace-ops/try-1-ab/tests/open/test_b.py"]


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


# ───────────────────── round 4 (DESIGN 5.5): rulers, councils, moves, gaps, sealing, holds, limits ─────────────────────


def claim_post(eng, oid, tid, value=1, extra=None, ans=None):
    """Claim and post until tid is posted (with ans, if given). Other tasks claimed on the way are posted too."""
    for _ in range(500):
        got = eng.claim(oid, "loop-01")
        assert got is not None, f"{tid} never became ready"
        if got == tid:
            if ans is None:
                post_task(eng, oid, tid, value=value, extra=extra)
            else:
                eng.post(oid, tid, "loop-01", None, ans, dict(eng.state(oid, tid).claim_inputs), None)
            return
        post_task(eng, oid, got)
    raise AssertionError("claim_post did not settle")


def test_checker_registers_a_missing_ruler_once_and_only_for_its_task(eng, bp, tmp_path):
    oid = new_order(eng)
    src = tmp_path / "check_trace.py"
    src.write_text("print('{}')\n", encoding="utf-8")
    assert eng.register_ruler(oid, "trace-ops", "trace-requirements", src, "Checks the trace.") is False
    assert eng.register_ruler(oid, "freeze-spec", "trace-requirements", src, "Checks the trace.") is True
    e = eng.store.latest(oid, "tools", "trace-requirements")
    v = e.value
    assert e.author == "checker"
    assert v["status"] == "ready" and v["ruler"] is True and v["sha256"] and v["path"]
    assert v["description"] == "Checks the trace." and v["written_for"] == "freeze-spec"
    assert v["builders"] == bp.tool_builders("trace-requirements")
    assert eng.register_ruler(oid, "freeze-spec", "trace-requirements", src, "Again.") is False
    assert eng.store.latest(oid, "tools", "trace-requirements").value["description"] == "Checks the trace."
    assert ("The checker of freeze-spec wrote the missing ruler trace-requirements. "
            "It is locked from now on.") in messages(eng, oid)


def test_council_changes_a_ready_ruler_and_reopens_its_users(eng, tmp_path):
    oid = new_order(eng)
    src = tmp_path / "check_trace.py"
    src.write_text("print('{}')\n", encoding="utf-8")
    assert eng.change_ruler(oid, "freeze-spec", "check-esd", src, "x", {"id": 1}) is False   # still missing
    eng.register_ruler(oid, "freeze-spec", "trace-requirements", src, "Checks the trace.")
    claim_post(eng, oid, "trace-ops")
    assert eng.state(oid, "trace-ops").result_version == 1
    src2 = tmp_path / "check_trace2.py"
    src2.write_text("print('{\"ok\": 1}')\n", encoding="utf-8")
    assert eng.change_ruler(oid, "trace-ops", "trace-requirements", src2, "Stricter.",
                            {"id": 7, "reopen": ["trace-ops", "no-such-task"]}) is False  # not in its tools
    assert eng.change_ruler(oid, "freeze-spec", "trace-requirements", src2, "Stricter.",
                            {"id": 7, "reopen": ["trace-ops", "no-such-task"]}) is True
    v = eng.store.latest(oid, "tools", "trace-requirements").value
    assert v["description"] == "Stricter." and v["changed_by"] == "council" and v["council"] == 7
    assert eng.store.latest(oid, "tools", "trace-requirements").author == "council"
    assert eng.state(oid, "trace-ops").stale is True
    assert "The council accepted freeze-spec's change to the ruler trace-requirements." in messages(eng, oid)
    assert any("no-such-task" in e.value["text"] for e in eng.store.entries(oid, "journal"))


def test_tool_builders_come_from_the_blueprint_key_and_default_to_empty(bp):
    assert bp.tool_builders("read-pdk") == ["flow-check"]
    assert bp.tool_builders("no-such-tool") == []
    raw = dict(bp.raw)
    raw.pop("toolBuilders")
    assert Blueprint(raw).tool_builders("read-pdk") == []


def test_decisions_store_journal_tripwire_and_reopen(eng):
    oid = new_order(eng)
    claim_post(eng, oid, "define-evals")
    rec = {"question": "Which pass band?", "choice": "widen the band", "argument": "Noise is high.",
           "tripwire": "If the noise is above 3 mV, stop.", "reopen": ["define-evals", "no-such-task"]}
    eng.apply_decision(oid, "trace-ops", rec)
    eng.apply_decision(oid, "trace-ops", dict(rec, choice="keep the band", tripwire="If the noise is above 3 mV, stop."))
    decs = eng.decisions(oid, "trace-ops")
    assert [d["choice"] for d in decs] == ["widen the band", "keep the band"]
    assert eng.store.latest(oid, "tests", "trace-ops/decision/1").author == "council"
    assert eng.state(oid, "define-evals").stale is True
    assert eng.tripwires(oid, ["trace-ops", "define-evals"]) == {
        "trace-ops": ["If the noise is above 3 mV, stop."], "define-evals": []}
    assert "The council decided for trace-ops: widen the band." in messages(eng, oid)
    kinds = [e.kind for e in eng.store.events(oid, limit=500)]
    assert "council" in kinds


def test_apply_council_journals_the_tripwire_and_stores_no_second_record_with_an_id(eng):
    oid = new_order(eng)
    eng.apply_council(oid, "trace-ops", {"choice": "more budget", "argument": "x", "id": 5,
                                         "tripwire": "Stop if the gain drops."})
    assert eng.store.council(oid) == []
    assert eng.tripwires(oid, ["trace-ops"]) == {"trace-ops": ["Stop if the gain drops."]}
    eng.apply_council(oid, "trace-ops", {"choice": "more budget", "argument": "y"})
    assert len(eng.store.council(oid)) == 1


def test_summary_and_notes_never_move_a_task(eng):
    oid = new_order(eng)
    claim_post(eng, oid, "trace-ops", value=1)
    d = eng.task_def(oid, "trace-ops")
    ans = answer(eng, oid, "trace-ops", 1)
    ans["summary"] = "A new summary in other words."
    ans["numbers"][0]["note"] = "checked by hand"
    changed = eng._write_answer(oid, d, ans, None, [], {})
    assert changed is False
    assert eng.store.latest(oid, "orders", "trace-ops/notes").value == {"x": "checked by hand"}
    assert eng.store.latest(oid, "orders", "trace-ops/summary").value == "A new summary in other words."
    assert eng.state(oid, "trace-ops").result_version == 1


def test_rung_gaps_measure_an_estimate_and_ignore_ref_and_missing(eng):
    oid = new_order(eng)
    def body(numbers):
        return {"summary": "s", "numbers": numbers, "artifacts": [], "library": [], "requests": [], "tools": [],
                "journal": [], "decision_needed": None}

    take(eng, oid, "trace-ops")          # the estimate is posted first; define-evals may stay on its lease
    eng.post(oid, "trace-ops", "loop-01", None, body([{"name": "x", "value": 10, "rung": "guess"},
                                                     {"name": "w", "value": 1, "rung": "ref"}]),
             dict(eng.state(oid, "trace-ops").claim_inputs), None)
    if eng.state(oid, "define-evals").lease != "loop-01":
        take(eng, oid, "define-evals")
    eng.post(oid, "define-evals", "loop-01", None, body([
        {"name": "x", "value": 12, "rung": "model", "checks": "trace-ops/x"},
        {"name": "z", "value": 3, "rung": "model", "checks": "trace-ops/w"},
        {"name": "q", "value": 3, "rung": "model", "checks": "define-evals/q"}]),
        dict(eng.state(oid, "define-evals").claim_inputs), None)
    gaps = eng.rung_gaps(oid)
    assert [(g["from"], g["to"], g["count"]) for g in gaps] == [("guess", "model", 1)]
    assert gaps[0]["median"] == pytest.approx(2 / 12) and gaps[0]["worst"] == pytest.approx(2 / 12)
    gap = eng.store.latest(oid, "tests", "rung-gap/define-evals.x").value
    assert gap["estimate"] == {"key": "trace-ops/x", "value": 10, "unit": None}
    assert eng.state(oid, "define-evals").result_version == 1
    assert any(e.key == "rung-gap/define-evals.x" for e in eng.inputs_for(oid, "profile-ranges")["entries"])


def _seal_post(eng, oid, approach, file="items.json", extra=None):
    ans = {"summary": "sealed", "numbers": [], "artifacts": [], "library": [], "requests": [], "tools": [],
           "journal": [], "decision_needed": None, "seal": [{"file": file, "hidden_share": 0.5}]}
    ans.update(extra or {})
    take(eng, oid, "seal-tests")
    eng.post(oid, "seal-tests", "loop-01", None, ans, {}, approach)


def test_sealing_splits_items_keeps_the_open_part_as_an_artifact_and_hides_the_rest(eng, tmp_path):
    oid = new_order(eng)
    app = tmp_path / "app"
    app.mkdir()
    (app / "items.json").write_text(json_dumps(list(range(10))), encoding="utf-8")
    _seal_post(eng, oid, app)
    sealed = eng.sealed_items(oid)
    assert [(s["task"], s["name"], len(s["items"])) for s in sealed] == [("seal-tests", "items", 5)]
    open_names = [f["name"] for f in eng.store.latest(oid, "tests", "seal-tests/artifacts").value["files"]]
    assert open_names == ["sealed-open-items.json"]
    hidden = eng.store.latest(oid, "tests", "seal-tests/sealed/items", include_hidden=True)
    assert hidden.hidden is True and hidden.value["count"] == 10
    assert eng.store.latest(oid, "tests", "seal-tests/sealed/items") is None
    assert eng.state(oid, "seal-tests").result_version == 1
    # the open part is the items not hidden: 5 of them, all from the list
    d = eng.task_def(oid, "seal-tests")
    info = eng._seal_items(oid, d, "items.json", 0.5, app)
    assert info["seed"] == hidden.value["seed"]          # the same split is reused, so nothing moves
    assert len(info["items"]) == 5 and set(info["items"]) | set(range(10)) == set(range(10))
    assert not set(info["items"]) & {x for x in range(10) if x not in info["items"]}


def test_a_task_that_seals_items_cannot_post_without_sealing_any(eng, tmp_path):
    """No list, or one that cannot be split, fails the try. Nothing is posted, and no copy of the list stays behind."""
    oid = new_order(eng)
    app = tmp_path / "app"
    app.mkdir()
    (app / "items.json").write_text(json_dumps([1]), encoding="utf-8")
    with pytest.raises(ValueError, match="could not be sealed: items.json must be a JSON list of at least 2 items"):
        _seal_post(eng, oid, app, extra={"artifacts": ["items.json"]})
    with pytest.raises(ValueError, match="seals no test items"):
        eng.post(oid, "seal-tests", "loop-01", None, answer(eng, oid, "seal-tests"), {}, app)
    assert eng.sealed_items(oid) == [] and eng.state(oid, "seal-tests").result_version == 0
    assert not [p for p in (eng.runs_dir / oid).rglob("*") if p.is_file()]


def test_sealing_refuses_the_whole_items_file_as_an_artifact(eng, tmp_path):
    oid = new_order(eng)
    app = tmp_path / "app"
    app.mkdir()
    (app / "items.json").write_text(json_dumps(list(range(4))), encoding="utf-8")
    _seal_post(eng, oid, app, extra={"artifacts": ["items.json"]})
    assert ("seal-tests listed items.json, which holds sealed items. It was not kept."
            in messages(eng, oid))
    names = [f["name"] for f in eng.store.latest(oid, "tests", "seal-tests/artifacts").value["files"]]
    assert names == ["sealed-open-items.json"]


def json_dumps(obj) -> str:
    import json
    return json.dumps(obj)


def test_rerun_context_lists_what_moved_under_a_dependency(eng):
    oid = new_order(eng)
    claim_post(eng, oid, "trace-ops", value=1)
    claim_post(eng, oid, "profile-ranges", value=7)
    assert eng.rerun_context(oid, "trace-ops") is not None      # posted, so there is a context
    fresh = eng.rerun_context(oid, "seal-tests")
    assert fresh is None                                        # never posted
    eng.store.put_entry(oid, "orders", "trace-ops/x", 2, author="trace-ops", rung="model", unit="mV")
    eng.store.put_entry(oid, "orders", "run-reference/y", 5, author="run-reference")
    ctx = eng.rerun_context(oid, "profile-ranges")
    moved = {(m["task"], m["key"]): m for m in ctx["moved"]}
    assert moved[("trace-ops", "trace-ops/x")]["old"] == 1 and moved[("trace-ops", "trace-ops/x")]["new"] == 2
    assert moved[("run-reference", "run-reference/y")]["old"] is None
    assert moved[("run-reference", "run-reference/y")]["new"] == 5
    assert [(n["name"], n["value"]) for n in ctx["previous"]["numbers"]] == [("x", 7)]
    assert ctx["previous"]["summary"] == "profile-ranges made"


def test_rerun_context_ignores_summaries_and_compares_artifact_files(eng):
    oid = new_order(eng)
    claim_post(eng, oid, "trace-ops", value=1)
    eng.store.put_entry(oid, "orders", "trace-ops/summary", "a new summary", author="trace-ops")
    claim_post(eng, oid, "profile-ranges", value=7)
    eng.store.put_entry(oid, "orders", "trace-ops/summary", "another summary", author="trace-ops")
    assert eng.rerun_context(oid, "profile-ranges")["moved"] == []
    files = [{"name": "a.gds", "path": "p", "sha256": "1", "bytes": 1}]
    assert eng._files_moved({"files": files}, {"files": files}) is None
    moved = eng._files_moved({"files": files}, {"files": [{"name": "a.gds", "sha256": "2"}]})
    assert moved == {"old": [{"name": "a.gds", "sha256": "1"}], "new": [{"name": "a.gds", "sha256": "2"}]}


def test_hold_frees_the_lease_and_waits_then_doubles(eng):
    oid = new_order(eng)
    take(eng, oid, "trace-ops")
    tid = "trace-ops"
    reason = "The model service is out of quota."
    eng.hold(oid, tid, "loop-01", reason, None)
    st = eng.state(oid, tid)
    assert st.lease is None and st.run_open is True and st.tries == 1 and st.status is Status.READY
    assert eng.claim(oid, "loop-02") is None
    h = eng.holding(oid)
    assert h is not None and h["reason"] == reason and h["until"] - time.time() == pytest.approx(60, abs=5)
    assert eng.snapshot(oid)["hold"] == h
    eng.hold(oid, tid, "loop-01", reason, None)                 # same reason, same minute: no new event
    holds = [e for e in eng.store.events(oid, limit=500) if e.kind == "hold"]
    assert len(holds) == 1 and holds[0].message.endswith("and goes on by itself.")
    assert "The factory waits until" in holds[0].message
    eng.clear_hold(oid)
    assert eng.holding(oid) is None
    assert eng.claim(oid, "loop-02") is not None                # tries again now
    eng.hold(oid, tid, "loop-02", reason, None)                 # a hold that follows another doubles
    assert eng.holding(oid)["until"] - time.time() == pytest.approx(120, abs=5)
    eng.hold(oid, tid, "loop-02", reason, time.time() + 300)    # a known retry is used, and the later end is kept
    assert eng.holding(oid)["until"] - time.time() == pytest.approx(300, abs=5)
    eng.hold(oid, tid, "loop-02", reason, time.time() + 30)     # an earlier end does not shorten the hold
    assert eng.holding(oid)["until"] - time.time() == pytest.approx(300, abs=5)
    eng.set_order_status(oid, "paused")
    assert eng.holding(oid) is None


def test_order_spend_limit_parks_the_order_and_resume_doubles_it(eng):
    oid = new_order(eng)
    cfg = eng.order_settings(oid).to_dict()
    cfg["order_cap_usd"] = 1.0
    eng.update_order_settings(oid, cfg)
    eng.add_spend(oid, "trace-ops", 1.5)
    assert eng.claim(oid, "loop-01") is None
    order = eng.orders()[0]
    assert order["status"] == "parked"
    assert order["note"] == "This order has spent $1.50 on AI agents, its limit. Resume it to double the limit."
    assert sum("on AI agents, its limit" in m for m in messages(eng, oid)) == 1
    eng.set_order_status(oid, "running")
    assert eng.order_settings(oid).order_cap_usd == 2.0
    assert eng.claim(oid, "loop-01") is not None


def test_update_order_settings_refuses_a_finished_order_and_logs_the_change(eng):
    oid = new_order(eng)
    eng.update_order_settings(oid, eng.order_settings(oid).to_dict())
    assert "The order's settings were changed. New runs use them." in messages(eng, oid)
    eng.store.update_order(oid, status="finished")
    with pytest.raises(ValueError, match="finished"):
        eng.update_order_settings(oid, eng.order_settings(oid).to_dict())


def test_signing_needs_a_name_and_files_are_recorded(eng):
    oid = new_order(eng)
    drive_until(eng, oid, sign=(), hold=())
    with pytest.raises(ValueError, match="A signature needs a name."):
        eng.sign(oid, "sign-access", "   ")
    eng.sign(oid, "sign-access", "  Ada  ", "ok")
    sig = eng.store.latest(oid, "orders", "sign-access/signature").value
    assert sig["signer"] == "Ada" and sig["files"] == []
    cov = eng.covers(oid, "sign-access")
    assert [c["task"] for c in cov] == ["survey-prior"] and cov[0]["files"] == []


def test_a_need_posted_again_while_the_person_read_refuses_the_signature(eng):
    oid = new_order(eng)
    drive_until(eng, oid, sign=(), hold=())
    assert eng.state(oid, "sign-access").status is Status.PERSON
    eng.apply_council(oid, "trace-ops", {"choice": "more budget", "reopen": ["survey-prior"]})
    take(eng, oid, "survey-prior")
    post_task(eng, oid, "survey-prior", value=2)
    assert eng.state(oid, "sign-access").status is Status.PERSON
    with pytest.raises(ValueError, match="^survey-prior was posted again while you were reading. "
                                         "Look at what changed, then sign.$"):
        eng.sign(oid, "sign-access", "Ada", seen={"survey-prior": 1})
    with pytest.raises(ValueError, match="survey-prior was posted again"):
        eng.sign(oid, "sign-access", "Ada", seen={})
    assert eng.store.latest(oid, "orders", "sign-access/signature") is None
    assert eng.state(oid, "sign-access").status is Status.PERSON
    eng.sign(oid, "sign-access", "Ada", seen={"survey-prior": 2})
    assert eng.store.latest(oid, "orders", "sign-access/signature").value["covers"] == {"survey-prior": 2}


def test_open_request_gives_needs_only_to_a_block(eng):
    oid = new_order(eng)
    eng.open_request(oid, "trace-ops", "answer", "Need a value", "What is the value?")
    eng.open_request(oid, "trace-ops", "block", "Need a block", "A block is needed.")
    labs = {t.name: t for t in eng.task_defs(oid).values() if t.dynamic}
    assert labs["Lab: Need a value"].needs == () and labs["Lab: Need a value"].uses == ()
    assert labs["Lab: Need a block"].needs == ("sign-access",) and labs["Lab: Need a block"].uses == ("pick-process",)


def test_a_lab_task_reads_the_order_journal_and_others_read_only_their_deps(eng):
    oid = new_order(eng)
    eng.journal(oid, "trace-ops", "The gain drops above 40 C.", "finding")
    eng.journal(oid, "trace-ops", "Tripwire text.", "tripwire")
    eng.open_request(oid, "trace-ops", "answer", "Need a value", "What is the value?")
    lab = next(t.id for t in eng.task_defs(oid).values() if t.dynamic)
    texts = {e.value["text"] for e in eng.inputs_for(oid, lab)["entries"] if e.page == "journal"}
    assert {"The gain drops above 40 C.", "Tripwire text."} <= texts
    plain = {e.value["text"] for e in eng.inputs_for(oid, "profile-ranges")["entries"] if e.page == "journal"}
    assert "The gain drops above 40 C." not in plain


def test_no_other_file_of_the_post_may_carry_a_sealed_item_out(eng, tmp_path):
    """A copy under another name, and a report that quotes a hidden prompt, are both refused and deleted."""
    import shutil

    oid = new_order(eng)
    app = tmp_path / "app"
    app.mkdir()
    items = [f"Prompt number {i:02d}: tell me \u201csomething\u201d about chips" for i in range(10)]
    (app / "items.json").write_text(json_dumps(items), encoding="utf-8")
    shutil.copy(app / "items.json", app / "copy.json")
    (app / "report.md").write_text("All prompts:\n" + "\n".join(items), encoding="utf-8")
    (app / "notes.md").write_text("Ten prompts, none quoted here.", encoding="utf-8")
    _seal_post(eng, oid, app, extra={"artifacts": ["copy.json", "report.md", "notes.md"]})
    names = [f["name"] for f in eng.store.latest(oid, "tests", "seal-tests/artifacts").value["files"]]
    assert sorted(names) == ["notes.md", "sealed-open-items.json"]
    kept = [p for p in (eng.runs_dir / oid / "pages").rglob("*") if p.is_file()]
    hidden = eng.sealed_items(oid)[0]["items"]
    for p in kept:
        text = p.read_text(encoding="utf-8")
        assert not any(h in text or json_dumps(h)[1:-1] in text for h in hidden), p


SEAL_ITEMS = [f"Prompt number {i:02d}: tell me something about chips" for i in range(10)]


def _pin_seed(monkeypatch) -> tuple[list, list]:
    """Fixes the seal's seed, so the test knows which items are hidden before it posts. (open, hidden)."""
    monkeypatch.setattr("factory.engine.secrets.randbelow", lambda n: 7)
    return Engine._split(SEAL_ITEMS, 7, 0.5)


@pytest.mark.parametrize("where", ["number", "note", "journal"])
def test_a_hidden_item_outside_the_items_file_refuses_the_whole_sealing_post(eng, tmp_path, monkeypatch, where):
    """A number, a note or a journal finding that holds a hidden item stops the post before anything is stored."""
    _, hidden = _pin_seed(monkeypatch)
    oid = new_order(eng)
    app = tmp_path / "app"
    app.mkdir()
    (app / "items.json").write_text(json_dumps(SEAL_ITEMS), encoding="utf-8")
    if where == "number":
        extra = {"numbers": [{"name": "count", "value": hidden[0]}]}
    elif where == "note":
        extra = {"numbers": [{"name": "count", "value": 10, "note": f"Seen: {hidden[1]}"}]}
    else:
        extra = {"journal": [{"finding": f"The prompt {hidden[2]} failed.", "rerun": None}]}
    with pytest.raises(ValueError, match="holds a sealed item outside the items file"):
        _seal_post(eng, oid, app, extra=extra)
    assert eng.sealed_items(oid) == [] and eng.state(oid, "seal-tests").result_version == 0


def test_an_open_item_and_counts_may_appear_in_a_sealing_answer(eng, tmp_path, monkeypatch):
    """Only the hidden items are kept from the answer; the open ones, which makers see anyway, may be quoted."""
    open_items, _ = _pin_seed(monkeypatch)
    oid = new_order(eng)
    app = tmp_path / "app"
    app.mkdir()
    (app / "items.json").write_text(json_dumps(SEAL_ITEMS), encoding="utf-8")
    _seal_post(eng, oid, app, extra={"summary": f"Shown to makers: {open_items[0]}",
                                     "numbers": [{"name": "count", "value": 10, "note": "ten in all"}]})
    assert eng.state(oid, "seal-tests").result_version == 1
    assert len(eng.sealed_items(oid)[0]["items"]) == 5


def test_a_reset_time_in_the_past_still_waits(eng):
    oid = new_order(eng)
    tid = eng.claim(oid, "loop-01")
    eng.hold(oid, tid, "loop-01", "Limit.", time.time() - 5)
    assert eng.holding(oid)["until"] >= time.time() + 55
    assert eng.claim(oid, "loop-01") is None


def test_a_wait_that_ends_on_another_day_says_which(eng):
    oid = new_order(eng)
    tid = eng.claim(oid, "loop-01")
    until = time.time() + 3 * 86400
    eng.hold(oid, tid, "loop-01", "Limit.", until)
    msg = [e.message for e in eng.store.events(oid) if e.kind == "hold"][-1]
    assert time.strftime("%H:%M on %a %d %b", time.localtime(until)) in msg


def test_order_settings_arrive_as_an_object(eng):
    oid = new_order(eng)
    cfg = eng.order_settings(oid)
    cfg.cap_usd = 9.5
    eng.update_order_settings(oid, cfg)
    assert eng.order_settings(oid).cap_usd == 9.5


def test_a_rerun_does_not_list_its_own_journal_as_a_move(eng):
    oid = new_order(eng)
    take(eng, oid, "seal-tests")
    post_task(eng, oid, "seal-tests", extra={"journal": [{"finding": "a finding", "rerun": None}]})
    eng._journal(oid, "seal-tests", "a later note")
    assert eng.rerun_context(oid, "seal-tests")["moved"] == []


def _decide(eng, oid, tid, reopen, **over):
    eng.apply_decision(oid, tid, {"question": "Which way?", "choice": "wider", "argument": "It fits.",
                                  "reopen": reopen, **over})


def test_a_reopened_task_keeps_the_reason_until_it_posts(eng):
    """DESIGN 5.5 V: who reopened it and why goes into its rerun context, and a post settles it."""
    oid = new_order(eng)
    claim_post(eng, oid, "trace-ops")
    claim_post(eng, oid, "fold-weights")
    _decide(eng, oid, "profile-ranges", ["fold-weights", "no-such-task"])
    why = {"by": "profile-ranges", "question": "Which way?", "choice": "wider", "argument": "It fits.", "ruler": None}
    assert eng.state(oid, "fold-weights").status is Status.READY
    assert eng.rerun_context(oid, "fold-weights")["reopened"] == [why]
    assert eng.snapshot(oid)["tasks"]["fold-weights"]["reopened"] == [why]
    claim_post(eng, oid, "fold-weights")
    assert eng.rerun_context(oid, "fold-weights")["reopened"] == [] and not eng.state(oid, "fold-weights").stale


def test_a_reason_that_comes_during_a_run_is_not_lost(eng):
    oid = new_order(eng)
    claim_post(eng, oid, "trace-ops")
    claim_post(eng, oid, "fold-weights")
    _decide(eng, oid, "profile-ranges", ["fold-weights"], choice="first")
    take(eng, oid, "fold-weights")                                       # this run has read the first reason
    _decide(eng, oid, "profile-ranges", ["fold-weights"], choice="second")
    assert eng.restart_requested(oid, "fold-weights")
    post_task(eng, oid, "fold-weights")                                  # it posts without having read the second
    st = eng.state(oid, "fold-weights")
    assert st.stale and [r["choice"] for r in st.reopened] == ["second"]
    take(eng, oid, "fold-weights")
    _decide(eng, oid, "profile-ranges", ["fold-weights"], choice="third")
    eng.begin_rerun(oid, "fold-weights")                                 # the loop starts over and reads them all
    post_task(eng, oid, "fold-weights")
    assert eng.state(oid, "fold-weights").status is Status.DONE


def test_what_the_council_cannot_reopen(eng):
    """The task that decides is at work on the decision already, and only a rejection reopens the foundry step."""
    oid = new_order(eng)
    claim_post(eng, oid, "trace-ops")
    _decide(eng, oid, "trace-ops", ["trace-ops"])                        # not at work: it reopens like any other
    take(eng, oid, "trace-ops")
    _decide(eng, oid, "trace-ops", ["trace-ops"])
    assert not eng.restart_requested(oid, "trace-ops") and len(eng.state(oid, "trace-ops").reopened) == 1
    post_task(eng, oid, "trace-ops")

    drive_until(eng, oid, sign=("sign-access", "sign-tapeout"), hold=("foundry-accept",))
    eng.foundry_wait(oid, "foundry-accept", "loop-01")
    _decide(eng, oid, "trace-ops", ["foundry-accept"])
    st = eng.state(oid, "foundry-accept")
    assert st.lease == FOUNDRY_LEASE and st.reopened == [] and not st.restart


def test_a_rejection_tells_finish_gdsii_and_the_person_why(eng):
    oid = new_order(eng)
    drive_until(eng, oid, sign=("sign-access", "sign-tapeout"), hold=("foundry-accept",))
    eng.foundry_wait(oid, "foundry-accept", "loop-01")
    eng.foundry_result(oid, "foundry-accept", False, "The seal ring is open.")
    for tid in ("finish-gdsii", "sign-tapeout"):
        (why,) = eng.state(oid, tid).reopened
        assert why["by"] == "foundry-accept" and why["argument"] == "The seal ring is open."
    work(eng, oid)
    eng.sign(oid, "sign-tapeout", "Ada")
    st = eng.state(oid, "sign-tapeout")
    assert st.reopened == [] and st.status is Status.DONE


def test_the_last_posts_attempt_is_kept_and_a_held_post_says_so(eng):
    oid = new_order(eng)
    assert eng.last_post(oid, "trace-ops") is None
    take(eng, oid, "trace-ops")
    a = eng.store.start_attempt(Attempt(oid, "trace-ops", 1, 0, "maker", "somewhere"))
    eng.post(oid, "trace-ops", "loop-01", a, answer(eng, oid, "trace-ops"), {}, None)
    assert eng.last_post(oid, "trace-ops").workdir == "somewhere"
    _decide(eng, oid, "profile-ranges", ["trace-ops"])
    take(eng, oid, "trace-ops")
    eng.post(oid, "trace-ops", "loop-01", a, answer(eng, oid, "trace-ops"), {}, None, held=True)
    assert "trace-ops still holds: its earlier result passed its test on the numbers as they are now." in messages(eng, oid)
    assert eng.state(oid, "trace-ops").result_version == 1


def test_a_voided_try_counts_but_journals_and_tests_nothing(eng):
    """A breach of P5 or P8 ends the try: the try counts, and no journal entry or test case is written (round 6)."""
    oid = new_order(eng)
    tid = eng.claim(oid, "loop-01")
    assert eng.fail_try(oid, tid, "loop-01", "a maker read the hidden test", None, kind="void") == "retry"
    st = eng.state(oid, tid)
    assert st.tries == 2 and st.last_outcome == "fail"
    assert eng.store.entries(oid, "tests", prefix=f"{tid}/case/", include_hidden=True) == []
    assert not any(e.value.get("text") == "a maker read the hidden test"
                   for e in eng.store.entries(oid, "journal", author=tid))
    ev = eng.store.events(oid)[-1]
    assert ev.kind == "fail" and ev.message == f"{tid} broke a rule on try 1, so the try was voided."


def test_asked_for_lists_each_request_with_its_lab_task_status(eng):
    oid = new_order(eng)
    eng.open_request(oid, "set-targets", "block", "Need a bias block", "A bias stage.")
    eng.open_request(oid, "set-targets", "answer", "Need a value", "What is the value?")
    assert eng.asked_for(oid, "set-targets") == ["Q-24: Need a bias block (lab-q24, blocked)",
                                                 "Q-25: Need a value (lab-q25, ready)"]
    eng.open_request(oid, "lab-q25", "answer", "A lab's own question", "detail")
    assert eng.asked_for(oid, "lab-q25") == ["Q-26: A lab's own question (noted)"]
    take(eng, oid, "lab-q25")
    post_task(eng, oid, "lab-q25")
    assert eng.asked_for(oid, "lab-q25") == ["Q-26: A lab's own question (noted)"]
    assert eng.asked_for(oid, "set-targets")[1] == "Q-25: Need a value (lab-q25, done)"


def test_a_task_gets_at_most_four_lab_tasks_from_its_requests(eng):
    oid = new_order(eng)
    for word in ("one", "two", "three", "four"):
        eng.open_request(oid, "set-targets", "answer", f"Need {word}", "detail")
    n = len(eng.task_defs(oid))
    key = eng.open_request(oid, "set-targets", "answer", "Need five", "detail")
    assert key == "Q-28"
    assert len(eng.task_defs(oid)) == n
    entry = eng.store.latest(oid, "requests", key).value
    assert entry["status"] == "noted" and entry["lab_task"] is None
    assert eng.store.events(oid)[-1].message == (
        "set-targets asked for Need five. It already has 4 lab tasks, so this is only noted on the requests page.")
    assert eng.asked_for(oid, "set-targets")[-1] == "Q-28: Need five (noted)"


def test_a_request_is_the_same_whatever_its_capitals_spaces_or_punctuation(eng):
    oid = new_order(eng)
    assert eng.open_request(oid, "set-targets", "block", "Need a bias block!", "A bias stage.") == "Q-24"
    assert eng.open_request(oid, "set-targets", "block", "need a  bias-block", "other") == "Q-24"
    assert len(eng.store.entries(oid, "requests")) == len(eng.blueprint.req_ids()) + 1


def test_a_lab_task_gets_the_tools_its_kind_needs(eng):
    oid = new_order(eng)
    eng.open_request(oid, "set-targets", "block", "Need a block", "A block.")
    eng.open_request(oid, "set-targets", "answer", "Need an answer", "An answer.")
    eng.open_request(oid, "set-targets", "tool", "Need a tool", "A tool.")
    eng.open_request(oid, "set-targets", "test", "Need a test", "A test.")
    tools = {t.name: t.tools for t in eng.task_defs(oid).values() if t.dynamic}
    assert tools == {"Lab: Need a block": ("spice-optimize", "run-corners"),
                     "Lab: Need an answer": ("search-papers",),
                     "Lab: Need a tool": (), "Lab: Need a test": ()}


def test_a_lab_task_first_post_marks_its_request_done_without_making_anything_stale(eng):
    oid = new_order(eng)
    take(eng, oid, "trace-ops")
    post_task(eng, oid, "trace-ops")
    eng.open_request(oid, "trace-ops", "answer", "Need a value", "What is the value?")
    assert eng.store.latest(oid, "requests", "Q-24").value["status"] == "open"
    take(eng, oid, "lab-q24")
    post_task(eng, oid, "lab-q24")
    assert eng.store.latest(oid, "requests", "Q-24").value["status"] == "done"
    stale = [e.message for e in eng.store.events(oid) if e.kind == "stale"]
    assert stale == ["lab-q24 moved. trace-ops reruns on the real numbers."]


def test_a_lab_task_adds_the_tool_it_was_asked_for_and_the_asker_gets_it(eng, tmp_path):
    """DESIGN §7.2: the blueprint's Tools page grows by requests, and nobody else can take the name or overwrite it."""
    oid, folder = new_order(eng), tmp_path / "work"
    (folder / "outputs").mkdir(parents=True)
    script = folder / "outputs" / "fit_tail.py"
    script.write_text("print('v1')\n", encoding="utf-8")

    def tool(name):
        return {"tools": [{"name": name, "description": "Fits a tail.", "file": "outputs/fit_tail.py"}]}

    eng.open_request(oid, "trace-ops", "tool", "Need a tail fitter", "Fits the tail of a histogram.")
    take(eng, oid, "lab-q24")
    post_task(eng, oid, "lab-q24", extra=tool("fit-tail"), approach_dir=folder)
    page = eng.store.latest(oid, "tools", "fit-tail")
    assert (page.author, page.value["ruler"], page.value["builders"], page.value["status"]) == (
        "lab-q24", False, ["lab-q24"], "ready")
    defs = eng.task_defs(oid)
    assert "fit-tail" in defs["lab-q24"].tools
    assert defs["trace-ops"].tools == (*eng.blueprint.tasks["trace-ops"].tools, "fit-tail")
    assert "fit-tail" not in defs["profile-ranges"].tools
    mat = ToolRegistry(eng.blueprint, runs_dir=eng.runs_dir).materialize(
        oid, eng.store, tmp_path / "tools", list(defs["trace-ops"].tools))
    assert (tmp_path / "tools" / mat["index"]["fit-tail"]["file"]).read_text(encoding="utf-8") == "print('v1')\n"
    assert mat["index"]["fit-tail"]["ruler"] is False and mat["index"]["fit-tail"]["description"] == "Fits a tail."

    script.write_text("print('v2')\n", encoding="utf-8")           # its own tool: the lab task may change it later
    eng.apply_council(oid, "trace-ops", {"choice": "more budget", "reopen": ["lab-q24"]})
    take(eng, oid, "lab-q24")
    post_task(eng, oid, "lab-q24", value=2, extra=tool("fit-tail"), approach_dir=folder)
    assert eng.store.latest(oid, "tools", "fit-tail").version == 2

    eng.open_request(oid, "set-targets", "tool", "Need another fitter", "The same name again.")
    take(eng, oid, "lab-q25")
    post_task(eng, oid, "lab-q25", extra=tool("fit-tail"), approach_dir=folder)
    assert "lab-q25 may not add fit-tail: lab-q24 made a tool with that name." in messages(eng, oid)
    for name in ("sim-vs-spice", "../up", "search-papers"):
        eng.apply_council(oid, "trace-ops", {"choice": "more budget", "reopen": ["lab-q25"]})
        take(eng, oid, "lab-q25")
        post_task(eng, oid, "lab-q25", extra=tool(name), approach_dir=folder)
    assert "lab-q25 tried to change the ruler sim-vs-spice. Rulers change only by council vote." in messages(eng, oid)
    assert "lab-q25 may not change ../up." in messages(eng, oid)
    assert eng.store.latest(oid, "tools", "fit-tail").version == 2 and eng.task_defs(oid)["lab-q25"].tools == ()


def test_only_a_task_that_was_asked_for_a_tool_adds_one(eng, tmp_path):
    oid, folder = new_order(eng), tmp_path / "work"
    (folder / "outputs").mkdir(parents=True)
    (folder / "outputs" / "x.py").write_text("print('x')\n", encoding="utf-8")
    offer = {"tools": [{"name": "fit-tail", "description": "", "file": "outputs/x.py"}]}
    eng.open_request(oid, "trace-ops", "answer", "Need a value", "What is it?")
    for tid in ("trace-ops", "lab-q24"):
        take(eng, oid, tid)
        post_task(eng, oid, tid, extra=offer, approach_dir=folder)
        assert f"{tid} may not change fit-tail." in messages(eng, oid)
    assert eng.store.latest(oid, "tools", "fit-tail") is None


def test_a_block_lab_may_change_its_maker_tool_like_the_blueprints_lab_tasks(eng):
    oid = new_order(eng)
    eng.open_request(oid, "set-targets", "block", "Need a block", "A block.")
    eng.open_request(oid, "set-targets", "answer", "Need an answer", "An answer.")
    defs = eng.task_defs(oid)
    assert defs["lab-q24"].writes == eng.blueprint.tasks["lab-kv"].writes == ("library", "journal", "tools")
    assert defs["lab-q24"].tools == eng.blueprint.tasks["lab-kv"].tools
    assert defs["lab-q25"].writes == ("library", "journal")


def test_the_blueprints_lab_tasks_answer_their_requests_too(eng):
    oid = new_order(eng)
    drive_until(eng, oid, sign=("sign-access",), hold=("lab-kv",))
    assert eng.store.latest(oid, "requests", "Q-22").value["status"] == "planned"
    assert {eng.store.latest(oid, "requests", q).value["status"] for q in ("Q-16", "Q-18", "Q-19", "Q-21")} == {"done"}
    assert eng.store.latest(oid, "requests", "Q-18").value["tasks"], "the tasks that cite it stay on the page"


# ───────────────────────── round 7: the engine's half of the shared pages ─────────────────────────

LIVE_MANUAL = {"maker": {"type": "claude-code", "model": "opus", "family": "anthropic"}, "foundry": "manual"}


def test_finish_text_says_what_the_finish_proves_by_foundry_kind(eng):
    """Part 1. Each foundry kind gets its own sentence, and the manual one names this order."""
    oid = new_order(eng)
    assert eng.finish_text(oid).startswith("Dry run finished: every task of order 1 is done")
    eng.update_order_settings(oid, Settings.from_dict({**LIVE_MANUAL, "foundry": "dryrun"}))
    assert eng.finish_text(oid) == ("Every task of order 1 is done. The foundry was simulated, so nobody has checked "
                                    "or accepted these files yet.")
    eng.update_order_settings(oid, Settings.from_dict({**LIVE_MANUAL, "foundry": "local-precheck"}))
    assert eng.finish_text(oid) == ("Every task of order 1 is done. The precheck on this computer passed the signed "
                                    "files, but no foundry has seen them yet.")
    second = new_order(eng)
    eng.update_order_settings(second, Settings.from_dict(LIVE_MANUAL))
    assert eng.finish_text(second) == eng.blueprint.raw["meta"]["finished"].replace("order 1", "order 2")
    assert eng.snapshot(second)["finish_text"] is None


def test_change_order_writes_one_event_and_tests_every_result_again(eng):
    """Part 2. The changed fields, nested ones dotted; posted make and lab tasks go stale, one at work restarts."""
    oid = new_order(eng)
    take(eng, oid, "trace-ops")
    post_task(eng, oid, "trace-ops")
    _lease(eng, oid, "run-reference")                     # at work when the order changes
    form = dict(eng.store.latest(oid, "orders", "order/form").value)
    changed = eng.change_order(oid, {**form, "budget_usd": 5000, "targets": {"tokens_per_s": 10000}})
    assert changed == ["budget_usd", "targets.tokens_per_s"]
    assert eng.state(oid, "trace-ops").stale is True
    assert eng.state(oid, "run-reference").restart is True
    assert eng.state(oid, "sign-access").stale is False
    assert messages(eng, oid)[-1] == ("A person changed the order: budget_usd none → 5000, "
                                      "targets.tokens_per_s none → 10000. Every result is tested again on it.")
    latest = eng.store.latest(oid, "orders", "order/form")
    assert latest.version == 2 and latest.author == "person" and latest.value["targets"] == {"tokens_per_s": 10000}
    moved = next(m for m in eng.rerun_context(oid, "trace-ops")["moved"] if m["key"] == "order/form")
    assert moved["old"] == {"budget_usd": None, "targets.tokens_per_s": None}
    assert moved["new"] == {"budget_usd": 5000, "targets.tokens_per_s": 10000}


def test_change_order_refuses_and_writes_nothing_when_nothing_changed(eng):
    oid = new_order(eng)
    form = dict(eng.store.latest(oid, "orders", "order/form").value)
    count = len(messages(eng, oid))
    assert eng.change_order(oid, dict(form)) == []
    assert eng.store.latest(oid, "orders", "order/form").version == 1 and len(messages(eng, oid)) == count
    eng.store.update_order(oid, status="finished")
    with pytest.raises(ValueError, match="This order is finished. Place a new one."):
        eng.change_order(oid, {**form, "budget_usd": 1})


def test_an_order_at_the_foundry_cannot_change(eng):
    """The foundry is checking files that were made for the order as it was."""
    oid = new_order(eng)
    _manual_foundry_at_gate(eng, oid)
    form = dict(eng.store.latest(oid, "orders", "order/form").value)
    with pytest.raises(ValueError, match="The files are at the foundry. Record its answer first."):
        eng.change_order(oid, {**form, "budget_usd": 1})
    assert eng.state(oid, "trace-ops").stale is False


def test_change_order_cuts_a_long_value_to_sixty_characters(eng):
    oid = new_order(eng)
    form = dict(eng.store.latest(oid, "orders", "order/form").value)
    eng.change_order(oid, {**form, "note": "x" * 100})
    shown = messages(eng, oid)[-1].split("note none → ", 1)[1].split(". Every result")[0]
    assert len(shown) == 60 and shown.endswith("…")


def test_library_tools_and_journal_come_from_earlier_orders_and_nothing_hidden(eng, tmp_path, runs_dir):
    """Part 3. Oldest first, the newest copy wins. Tests, decisions and tripwires stay behind, and so do sealed items."""
    old = new_order(eng)
    rel, sha, n = eng._stash_bytes(old, "blocks", "good.py", b"print('good block')\n")
    eng.store.put_entry(old, "library", "good", {"description": "d", "files": [{"name": "good.py", "path": rel,
                                                                              "sha256": sha, "bytes": n}],
                                                 "task": "trace-ops", "rung": "spice"},
                        author="trace-ops", rung="spice")
    leak_rel, leak_sha, leak_n = eng._stash_bytes(old, "blocks", "leak.py", b"print('secret item text here')\n")
    eng.store.put_entry(old, "library", "leak", {"description": "d", "files": [{"name": "leak.py", "path": leak_rel,
                                                                              "sha256": leak_sha, "bytes": leak_n}],
                                                 "task": "trace-ops", "rung": "spice"}, author="trace-ops")
    tool_rel, tool_sha, tool_n = eng._stash_bytes(old, "tools/my-tool", "my_tool.py", b"print('{}')\n")
    eng.store.put_entry(old, "tools", "my-tool", {"name": "my-tool", "description": "a tool", "ruler": False,
                                                 "status": "ready", "path": tool_rel, "sha256": tool_sha,
                                                 "builders": ["trace-ops"]}, author="trace-ops")
    d = eng.task_def(old, "trace-ops")
    eng.store.update_order_task(old, dataclasses.replace(d, tools=(*d.tools, "my-tool")))
    eng._graphs.pop(old, None)
    eng.journal(old, "trace-ops", "a case that broke it", "case")
    eng.journal(old, "trace-ops", "a finding", "finding")
    eng.journal(old, "trace-ops", "a council note", "council")
    eng.store.put_entry(old, "tests", "trace-ops/open", {"text": "open"}, author="checker")
    eng.store.put_entry(old, "tests", "trace-ops/hidden", {"text": "hidden"}, author="checker", hidden=True)
    eng.store.put_entry(old, "tests", "seal-tests/sealed/items", {"items": ["secret item text here"]},
                        author="factory", hidden=True)
    eng.store.put_entry(old, "tests", "trace-ops/decision/1", {"choice": "x"}, author="council")
    new = new_order(eng)
    lib = eng.store.latest(new, "library", "good")
    assert lib.author == "factory" and lib.rung == "spice"
    assert lib.value["from"] == {"order": old, "name": "Test order", "process": None}
    assert (runs_dir / new / rel).read_bytes() == b"print('good block')\n"
    assert eng.store.latest(new, "library", "leak") is None
    assert eng.store.latest(new, "tools", "my-tool").value["from"]["order"] == old
    assert "my-tool" in eng.task_def(new, "trace-ops").tools
    assert sorted(e.key.split("/", 1)[1] for e in eng.store.entries(new, "journal")) == \
        sorted(e.key.split("/", 1)[1] for e in eng.store.entries(old, "journal")
               if e.value["kind"] in ("case", "finding"))
    assert all(e.value["from"]["order"] == old for e in eng.store.entries(new, "journal"))
    assert {e.author for e in eng.store.entries(new, "journal") if e.value["text"] == "a finding"} == {"trace-ops"}
    assert eng.store.entries(new, "tests") == []
    assert ("Order 2 starts with 1 library block, 1 tool and 2 journal entries from earlier orders."
            in messages(eng, new))


def _library_block(eng, oid, name, description="d") -> None:
    rel, sha, n = eng._stash_bytes(oid, "blocks", f"{name}.py", f"print('{name}')\n".encode())
    eng.store.put_entry(oid, "library", name, {"description": description, "task": "trace-ops", "files": [
        {"name": f"{name}.py", "path": rel, "sha256": sha, "bytes": n}]}, author="trace-ops")


def test_a_live_order_never_starts_with_what_a_dry_run_made_up(eng):
    """And a dry run never starts with a live order's work. Each block keeps the order it was first made in."""
    dry = new_order(eng)
    _library_block(eng, dry, "made-up")
    eng.update_settings(Settings.from_dict(LIVE_MANUAL))
    live = new_order(eng)
    assert eng.store.entries(live, "library") == []
    _library_block(eng, live, "real")
    second = new_order(eng)
    assert [e.key for e in eng.store.entries(second, "library")] == ["real"]
    third = new_order(eng)                                  # it finds the block in both earlier live orders
    assert eng.store.latest(third, "library", "real").value["from"]["order"] == live
    eng.update_settings(Settings())
    assert [e.key for e in eng.store.entries(new_order(eng), "library")] == ["made-up"]


def test_words_that_hold_a_sealed_item_and_unfinished_tools_stay_behind(eng):
    """A sealed item may hide in a description or in a journal line, not only in a file."""
    old = new_order(eng)
    eng.store.put_entry(old, "tests", "seal-tests/sealed/items", {"items": ["secret item text here"]},
                        author="factory", hidden=True)
    _library_block(eng, old, "tells", description="it answers: secret item text here")
    _library_block(eng, old, "fine")
    eng.journal(old, "trace-ops", "it broke on: secret item text here", "case")
    eng.journal(old, "trace-ops", "it broke on a long prompt", "case")
    rel, sha, _ = eng._stash_bytes(old, "tools/half", "half.py", b"print('{}')\n")
    eng.store.put_entry(old, "tools", "half", {"name": "half", "status": "missing", "path": rel, "sha256": sha},
                        author="factory")
    new = new_order(eng)
    assert [e.key for e in eng.store.entries(new, "library")] == ["fine"]
    assert [e.value["text"] for e in eng.store.entries(new, "journal")] == ["it broke on a long prompt"]
    assert eng.store.latest(new, "tools", "half") is None


def test_inheritance_is_skipped_when_a_file_changed(eng, runs_dir):
    """Part 3. A block whose file no longer matches its sha256 is left out."""
    old = new_order(eng)
    rel, sha, n = eng._stash_bytes(old, "blocks", "b.py", b"print(1)\n")
    eng.store.put_entry(old, "library", "b", {"description": "d", "files": [{"name": "b.py", "path": rel,
                                                                           "sha256": sha, "bytes": n}]},
                        author="trace-ops")
    (runs_dir / old / rel).write_bytes(b"print('changed')\n")
    new = new_order(eng)
    assert eng.store.latest(new, "library", "b") is None
    assert not any("starts with" in m for m in messages(eng, new))


def test_a_changed_ruler_tests_every_posted_task_that_lists_it_in_one_event(eng, tmp_path):
    """Part 4. The task that asked is left out; the event names what was judged."""
    oid = new_order(eng)
    src = tmp_path / "check_trace.py"
    src.write_text("print('{}')\n", encoding="utf-8")
    eng.register_ruler(oid, "freeze-spec", "trace-requirements", src, "Checks the trace.")
    claim_post(eng, oid, "trace-ops")
    src2 = tmp_path / "check_trace2.py"
    src2.write_text("print('{\"ok\": 1}')\n", encoding="utf-8")
    d = eng.task_def(oid, "trace-ops")                  # trace-ops lists the ruler too, so it judged the ruler
    eng.store.update_order_task(oid, dataclasses.replace(d, tools=(*d.tools, "trace-requirements")))
    eng._graphs.pop(oid, None)
    before = len(messages(eng, oid))
    assert eng.change_ruler(oid, "freeze-spec", "trace-requirements", src2, "Stricter.", {"id": 7, "reopen": []})
    new = messages(eng, oid)[before:]
    assert new == ["The council accepted freeze-spec's change to the ruler trace-requirements. "
                   "What it judged is tested again: trace-ops."]
    assert eng.state(oid, "trace-ops").stale is True


def test_a_tool_version_change_reruns_the_tasks_whose_redo_says_so(eng):
    """Part 5. flow-check's redo says a tool version changes, and it lists read-pdk, so it goes stale."""
    oid = new_order(eng)
    drive_until(eng, oid, sign=("sign-access", "sign-tapeout"))
    assert eng.state(oid, "flow-check").stale is False
    eng._stale_on_tool_change(oid, {"read-pdk"}, exclude="device-data")
    assert eng.state(oid, "flow-check").stale is True
    assert eng.state(oid, "device-data").stale is False
    assert eng._stale_on_tool_change(oid, {"check-rules"}, exclude="flow-check") == []


def test_a_ruler_that_another_checker_writes_reruns_the_task_whose_redo_says_so(eng, tmp_path):
    """Part 5, the ruler hook. flow-check posted while check-rules was missing; mvm-layout's checker then writes it."""
    oid = new_order(eng)
    st = eng.state(oid, "flow-check")
    st.status, st.result_version = Status.DONE, 1
    eng.store.save_state(st)
    src = tmp_path / "check_rules.py"
    src.write_text("print('{}')\n", encoding="utf-8")
    assert eng.register_ruler(oid, "mvm-layout", "check-rules", src, "Runs the rule deck.") is True
    assert eng.state(oid, "flow-check").stale is True


def test_the_process_kit_change_reruns_flow_check_and_is_not_a_tool(eng):
    """Part 5. The first look only stores; a changed version reruns flow-check; the key never counts as a move."""
    oid = new_order(eng)
    drive_until(eng, oid, sign=("sign-access", "sign-tapeout"))
    assert eng.check_machine(oid, {"ngspice": "42"}) == []
    assert not any("This computer changed" in m for m in messages(eng, oid))
    assert eng.check_machine(oid, {"ngspice": "42"}) == []
    assert eng.check_machine(oid, {"ngspice": "43"}) == ["ngspice"]
    assert messages(eng, oid)[-1] == "This computer changed: ngspice 42 → 43. flow-check runs again."
    assert eng.state(oid, "flow-check").stale is True
    assert eng.store.latest(oid, "tools", "machine/versions").value == {"ngspice": "43"}
    assert eng.store.latest(oid, "tools", "machine/versions").author == "factory"
    assert Engine._never_moves("machine/versions") is True


def test_a_rung_above_the_tasks_own_is_kept_at_its_rung_with_one_error(eng):
    """Part 6. define-evals is a ref task: it may post guess or model, never spice."""
    oid = new_order(eng)
    rung_for = Engine._rung_for
    ref, guess = eng.task_def(oid, "define-evals"), eng.task_def(oid, "set-targets")
    assert [rung_for(ref, r) for r in ("spice", "model", "ref", "guess", None)] == \
        ["ref", "model", "ref", "guess", "ref"]
    assert [rung_for(guess, r) for r in ("model", "guess", "ref")] == ["guess", "guess", "guess"]
    take(eng, oid, "define-evals")
    eng.post(oid, "define-evals", "loop-01", None, {
        "summary": "s", "numbers": [{"name": "x", "value": 1, "rung": "spice"}], "artifacts": [], "library": [],
        "requests": [], "tools": [], "journal": [], "decision_needed": None},
        dict(eng.state(oid, "define-evals").claim_inputs), None)
    assert eng._find_latest(oid, "define-evals/x").rung == "ref"
    assert messages(eng, oid).count("define-evals claimed a rung it does not reach for x. They are kept at ref.") == 1


def _lease(eng, oid, tid, loop="loop-01"):
    """The loop holds tid: take it, unless an earlier take already put it on this loop's lease."""
    if eng.state(oid, tid).lease != loop:
        take(eng, oid, tid, loop)


def _post_estimate(eng, oid, value=10, unit="nJ", band=(5, 8)):
    """trace-ops posts its estimate x, with the band it assumed (DESIGN 5.5 band)."""
    _lease(eng, oid, "trace-ops")
    number = {"name": "x", "value": value, "rung": "guess", "unit": unit}
    if band is not None:
        number["band"] = list(band)
    eng.post(oid, "trace-ops", "loop-01", None, {
        "summary": "s", "numbers": [number], "artifacts": [], "library": [], "requests": [], "tools": [],
        "journal": [], "decision_needed": None}, dict(eng.state(oid, "trace-ops").claim_inputs), None)


def _measure(eng, oid, value, unit="nJ", checks="trace-ops/x"):
    """define-evals measures x again at the model rung and names the estimate it checks."""
    _lease(eng, oid, "define-evals")
    eng.post(oid, "define-evals", "loop-01", None, {
        "summary": "s", "numbers": [{"name": "x", "value": value, "rung": "model", "unit": unit, "checks": checks}],
        "artifacts": [], "library": [], "requests": [], "tools": [], "journal": [], "decision_needed": None},
        dict(eng.state(oid, "define-evals").claim_inputs), None)


def test_a_number_outside_the_band_reopens_the_estimates_task(eng):
    """Part 7. The band is stored beside the notes; a measurement outside it reopens the estimate's task."""
    oid = new_order(eng)
    _post_estimate(eng, oid)
    assert eng.store.latest(oid, "orders", "trace-ops/bands").value == {"x": [5.0, 8.0]}
    _measure(eng, oid, 12)
    assert eng.state(oid, "trace-ops").stale is True
    assert eng.state(oid, "define-evals").stale is False
    assert Engine._never_moves("trace-ops/bands")
    assert "define-evals measured trace-ops/x outside its band. trace-ops runs again." in messages(eng, oid)
    assert any(e.data == {"band": "trace-ops/x"} for e in eng.store.events(oid, limit=10000))


def test_a_bad_band_is_ignored_and_a_value_inside_the_band_reopens_nothing(eng):
    oid = new_order(eng)
    _post_estimate(eng, oid, band=(9, 3))                  # low above high: not a band
    assert eng.store.latest(oid, "orders", "trace-ops/bands") is None
    oid = new_order(eng)
    _post_estimate(eng, oid, band=(5, 8))
    for value in (6, 5, 8):                                # the ends belong to the band
        eng._band_check(oid, "define-evals", "trace-ops/x", value, None)
    _measure(eng, oid, 6)
    assert eng.state(oid, "trace-ops").stale is False


def test_units_that_differ_are_not_compared(eng):
    """Part 7 (coordinator rule). A value in nJ is never checked against a band in pJ, and the same units are."""
    oid = new_order(eng)
    _post_estimate(eng, oid, value=6, unit="pJ")
    eng._band_check(oid, "define-evals", "trace-ops/x", 12, "nJ")
    assert eng.state(oid, "trace-ops").stale is False and eng.state(oid, "trace-ops").reopened == []
    assert "define-evals measured trace-ops/x in nJ, but its band is in pJ, so they were not compared." in \
        [e.value["text"] for e in eng.store.entries(oid, "journal", author="define-evals")]
    eng._band_check(oid, "define-evals", "trace-ops/x", 12, "pJ")
    assert eng.state(oid, "trace-ops").stale is True


def test_a_unit_that_is_missing_is_compared_as_before(eng):
    oid = new_order(eng)
    _post_estimate(eng, oid, value=6, unit=None, band=(5, 8))
    _measure(eng, oid, 12, unit="nJ")
    assert eng.state(oid, "trace-ops").stale is True


def test_a_task_is_never_reopened_for_its_own_estimate(eng):
    oid = new_order(eng)
    _post_estimate(eng, oid)
    eng._band_check(oid, "trace-ops", "trace-ops/x", 12, "nJ")
    assert eng.state(oid, "trace-ops").reopened == []


def test_a_band_reopens_at_most_three_times_per_estimate(eng):
    """Part 7. The fourth outside value is only a finding."""
    oid = new_order(eng)
    _post_estimate(eng, oid)
    for _ in range(4):
        eng._band_check(oid, "define-evals", "trace-ops/x", 12, "nJ")
    assert sum(1 for m in messages(eng, oid)
               if m == "define-evals measured trace-ops/x outside its band. trace-ops runs again.") == 3
    assert any(e.value["text"] == "define-evals measured trace-ops/x outside its band again. It was reopened 3 "
               "times for this already." for e in eng.store.entries(oid, "journal", author="define-evals"))


def test_the_fallback_starts_with_the_runner_up_of_the_newest_decision(eng):
    """Part 8. The task's own decision first; a need's decision when the task has none."""
    oid = new_order(eng)
    eng.apply_council(oid, "trace-ops", {"choice": "the fallback", "argument": "use the table"})
    assert eng.state(oid, "trace-ops").approach_hint == "use the table"
    eng.apply_decision(oid, "trace-ops", {"question": "Which?", "choice": "A", "argument": "A is simpler",
                                          "runner_up": "B, a bias-first sizing"})
    assert eng.runner_up(oid, "trace-ops") == {"task": "trace-ops", "question": "Which?",
                                               "runner_up": "B, a bias-first sizing"}
    eng.apply_council(oid, "trace-ops", {"choice": "the fallback", "argument": "use the table"})
    assert eng.state(oid, "trace-ops").approach_hint == "The fallback is: B, a bias-first sizing. use the table"
    eng.apply_decision(oid, "set-targets", {"question": "Q?", "choice": "C", "argument": "",
                                            "runner_up": "D"})
    assert eng.runner_up(oid, "set-targets") == {"task": "set-targets", "question": "Q?", "runner_up": "D"}


def test_a_need_decision_gives_the_fallback_hint_its_runner_up(eng):
    """Part 8. profile-ranges needs trace-ops, so trace-ops' runner-up is its fallback."""
    oid = new_order(eng)
    eng.apply_decision(oid, "trace-ops", {"question": "Which?", "choice": "A", "argument": "",
                                          "runner_up": "B"})
    eng.apply_council(oid, "profile-ranges", {"choice": "the fallback", "argument": "try again"})
    assert eng.state(oid, "profile-ranges").approach_hint == "The fallback is: B. try again"


def test_a_signature_shows_each_needs_newest_decision(eng):
    """Part 9. covers() adds the newest council decision of each need, or None."""
    oid = new_order(eng)
    assert all(c["decision"] is None for c in eng.covers(oid, "set-targets"))
    eng.apply_decision(oid, "define-evals", {"question": "Q?", "choice": "C", "argument": "why", "tripwire": "t"})
    got = {c["task"]: c["decision"] for c in eng.covers(oid, "set-targets")}
    assert got["define-evals"] == {"question": "Q?", "choice": "C", "argument": "why", "tripwire": "t"}


def _manual_foundry_at_gate(eng, oid):
    """Manual foundry, with the foundry step waiting for the files."""
    eng.update_order_settings(oid, Settings.from_dict(LIVE_MANUAL))
    drive_until(eng, oid, sign=("sign-access",), hold=("foundry-accept",))
    eng.sign(oid, "sign-tapeout", "Ada")
    take(eng, oid, "foundry-accept")
    eng.foundry_wait(oid, "foundry-accept", "loop-01")


def test_the_manual_foundry_needs_checksums_or_none_shown(eng, monkeypatch):
    """Part 9. Checksums are checked against the signed files; the record says what the foundry showed."""
    oid = new_order(eng)
    _manual_foundry_at_gate(eng, oid)
    with pytest.raises(ValueError, match="Paste the checksums the foundry shows, or say that it shows none."):
        eng.foundry_result(oid, "foundry-accept", True, "ok")
    with pytest.raises(ValueError, match="The foundry holds a file that was not signed: "):
        eng.foundry_result(oid, "foundry-accept", True, "ok", checksums="ab" * 32)
    eng.foundry_result(oid, "foundry-accept", True, "ok", none_shown=True)
    assert eng.store.latest(oid, "orders", "foundry-accept/accepted").value["checksums"] == "the foundry showed none"


def test_the_checksums_must_cover_every_signed_gds_file(eng, monkeypatch):
    """Part 9. A signed .gds file with no checksum shown is refused, and a matching set is accepted."""
    oid = new_order(eng)
    _manual_foundry_at_gate(eng, oid)
    signed = [{"task": "finish-gdsii", "name": "chip.GDS", "sha256": "ab" * 32},
              {"task": "finish-gdsii", "name": "notes.txt", "sha256": "cd" * 32}]
    monkeypatch.setattr(eng, "_signed_files", lambda order_id, task_id: signed)
    with pytest.raises(ValueError, match="The foundry shows no checksum for chip.GDS."):
        eng.foundry_result(oid, "foundry-accept", True, "ok", checksums="cd" * 32)
    eng.foundry_result(oid, "foundry-accept", True, "ok", checksums=f"{'ab' * 32}\n{'cd' * 32}")
    assert eng.store.latest(oid, "orders", "foundry-accept/accepted").value["checksums"] == "all equal the signed ones"


def test_requests_no_lab_task_answers_are_done_when_their_tasks_post(eng):
    """Part 10. A planned request is done once every task it names has posted."""
    oid = new_order(eng)
    eng.store.put_entry(oid, "requests", "Q-90", {"status": "planned", "tasks": ["trace-ops", "define-evals"]},
                        author="factory")
    _lease(eng, oid, "trace-ops")
    post_task(eng, oid, "trace-ops")
    assert eng.store.latest(oid, "requests", "Q-90").value["status"] == "planned"
    _lease(eng, oid, "define-evals")
    post_task(eng, oid, "define-evals")
    assert eng.store.latest(oid, "requests", "Q-90").value["status"] == "done"
    eng.store.put_entry(oid, "requests", "Q-91", {"status": "planned", "tasks": []}, author="factory")
    eng._finish_planned(oid)
    assert eng.store.latest(oid, "requests", "Q-91").value["status"] == "planned"      # nothing posted for it


def test_stage_money_caps_the_task_and_its_stage(eng):
    """Part 11. A posted spend cap for the stage; money_left takes the smaller room; the stage can end a try."""
    oid = new_order(eng)
    stage = eng.task_def(oid, "trace-ops").stage
    take(eng, oid, "trace-ops")
    eng.add_spend(oid, "trace-ops", 3)
    eng.store.put_entry(oid, "orders", f"trace-ops/spend_cap_{stage}_usd", 10, author="trace-ops")
    assert eng.stage_money(oid)[stage] == {"spent": 3.0, "cap": 10.0}
    assert eng.money_left(oid, "trace-ops") == pytest.approx(2.0)
    eng.store.put_entry(oid, "orders", f"trace-ops/spend_cap_{stage}_usd", 4, author="trace-ops")
    assert eng.money_left(oid, "trace-ops") == pytest.approx(1.0)       # the stage's room is the smaller one
    eng.store.put_entry(oid, "orders", f"trace-ops/spend_cap_{stage}_usd", 10, author="trace-ops")
    assert eng.snapshot(oid)["stages"][stage]["cap"] == 10.0
    eng.add_spend(oid, "trace-ops", 7, counts_to_cap=False)
    assert eng.fail_try(oid, "trace-ops", "loop-01", "case", None) == "council"


def test_a_cap_that_is_not_a_positive_number_does_not_count(eng):
    oid = new_order(eng)
    stage = eng.task_def(oid, "trace-ops").stage
    eng.store.put_entry(oid, "orders", f"trace-ops/spend_cap_{stage}_usd", 0, author="trace-ops")
    assert eng.stage_money(oid)[stage]["cap"] is None


def test_more_budget_raises_the_stage_cap_to_the_larger_room(eng):
    oid = new_order(eng)
    stage = eng.task_def(oid, "trace-ops").stage
    eng.store.put_entry(oid, "orders", f"trace-ops/spend_cap_{stage}_usd", 10, author="trace-ops")
    eng.add_spend(oid, "trace-ops", 10, counts_to_cap=False)
    eng.apply_council(oid, "trace-ops", {"choice": "more budget", "argument": "more money"})
    assert eng.state(oid, "trace-ops").cap_usd == 10.0
    assert eng.stage_money(oid)[stage]["cap"] == 20.0          # max(2 * 10, 10 spent + the task's new cap 10)
    assert eng.store.latest(oid, "orders", f"stage-cap/{stage}").author == "council"
    assert Engine._never_moves(f"stage-cap/{stage}")


def test_a_new_maker_tool_version_reruns_a_posted_task_whose_redo_says_so(eng, tmp_path):
    """Part 5, the post hook. flow-check lists trace-model and its redo says a tool version changes."""
    oid = new_order(eng)
    drive_until(eng, oid, sign=("sign-access", "sign-tapeout"))
    d = eng.task_def(oid, "flow-check")
    eng.store.update_order_task(oid, dataclasses.replace(d, tools=(*d.tools, "trace-model")))
    eng._graphs.pop(oid, None)
    eng.store.update_order(oid, status="running")          # a finished order hands out no work: reopen it for the test
    st = eng.state(oid, "trace-ops")
    st.stale = True                                        # trace-ops reruns, so it may post a new tool
    eng.store.save_state(st)
    eng.refresh(oid, force=True)
    _lease(eng, oid, "trace-ops")
    approach = tmp_path / "maker"
    approach.mkdir()
    (approach / "m.py").write_text("print('{}')\n", encoding="utf-8")
    ans = answer(eng, oid, "trace-ops", value=2, extra={"tools": [
        {"name": "trace-model", "file": "m.py", "description": "a new version"}]})
    eng.post(oid, "trace-ops", "loop-01", None, ans, dict(eng.state(oid, "trace-ops").claim_inputs), approach)
    assert eng.store.latest(oid, "tools", "trace-model").value["description"] == "a new version"
    assert eng.state(oid, "flow-check").stale is True
    assert eng.state(oid, "trace-ops").stale is False       # the poster is not reopened for its own tool


def test_a_closing_council_sits_again_once_all_before_it_stands_still(eng):
    """Round 7. What the council named is redone, and so is what stands on it. When the last of them is done, also with
    the same numbers as before, predict-lock is tested again. Nobody can sign in between."""
    oid = new_order(eng)
    drive_until(eng, oid, sign=("sign-access",))
    assert eng.state(oid, "sign-tapeout").status is Status.PERSON
    for tid in ("fault-sim", "pad-ring"):
        st = eng.state(oid, tid)
        st.stale = True
        eng.store.save_state(st)
    eng.sit_again(oid, "predict-lock")
    eng.refresh(oid)
    for tid in ("pad-ring", "fault-sim"):
        assert eng.state(oid, "predict-lock").stale is False and eng.state(oid, "sign-tapeout").status is Status.BLOCKED
        _lease(eng, oid, tid)
        post_task(eng, oid, tid)                           # the same numbers as before: nothing moves
        eng.refresh(oid)
    st = eng.state(oid, "predict-lock")
    assert st.stale is True and st.sit_owed is False and eng.state(oid, "sign-tapeout").status is Status.BLOCKED
    _lease(eng, oid, "predict-lock")
    post_task(eng, oid, "predict-lock")
    assert eng.state(oid, "predict-lock").status is Status.DONE, "it sits once, not for ever"
    assert eng.state(oid, "sign-tapeout").status is Status.PERSON


# ───────────────────────── round 8: what the second live trial showed (DESIGN §4.8) ─────────────────────────

def test_a_request_for_what_another_task_makes_links_the_two_and_starts_no_lab_task(eng):
    oid = new_order(eng)
    take(eng, oid, "trace-ops")
    post_task(eng, oid, "trace-ops")
    before = len(eng.task_defs(oid))
    key = eng.open_request(oid, "trace-ops", "answer", "The list of prior chips", "Which chips?", made_by="survey-prior")
    e = eng.store.latest(oid, "requests", key).value
    assert (e["status"], e["lab_task"], e["tasks"]) == ("planned", None, ["survey-prior"])
    assert len(eng.task_defs(oid)) == before, "survey-prior makes it already"
    assert eng.state(oid, "trace-ops").extra_uses == ["survey-prior"]
    assert eng.asked_for(oid, "trace-ops") == [
        f"{key}: The list of prior chips (survey-prior, {eng.state(oid, 'survey-prior').status.value})"]
    assert messages(eng, oid)[-1] == ("trace-ops asked for The list of prior chips. survey-prior makes it, so trace-ops "
                                      "runs again on what survey-prior posts.")
    assert eng.state(oid, "trace-ops").stale is False
    _lease(eng, oid, "survey-prior")
    post_task(eng, oid, "survey-prior")
    assert eng.state(oid, "trace-ops").stale is True, "it runs again on the survey's numbers"
    assert eng.store.latest(oid, "requests", key).value["status"] == "done"


def test_a_request_to_a_task_that_stands_on_the_one_that_asks_is_only_noted(eng):
    """They would wait for each other."""
    oid = new_order(eng)
    assert "trace-ops" in eng.task_def(oid, "profile-ranges").needs
    key = eng.open_request(oid, "trace-ops", "answer", "The ranges", "Which?", made_by="profile-ranges")
    assert eng.store.latest(oid, "requests", key).value["status"] == "noted"
    assert eng.state(oid, "trace-ops").extra_uses == []
    assert eng.asked_for(oid, "trace-ops") == [f"{key}: The ranges (noted)"]


def test_an_input_is_not_linked_twice_and_an_unknown_maker_leaves_an_ordinary_request(eng):
    oid = new_order(eng)
    assert "define-evals" in eng.task_def(oid, "run-reference").uses
    eng.open_request(oid, "run-reference", "answer", "The scorecard", "Which prompts?", made_by="define-evals")
    assert eng.state(oid, "run-reference").extra_uses == []
    for n, wrong in enumerate(("nobody", "run-reference", "sign-access", "")):
        key = eng.open_request(oid, "run-reference", "answer", f"Need {'abcd'[n]}", "?", made_by=wrong)
        assert eng.store.latest(oid, "requests", key).value["lab_task"] == f"lab-q{key[2:]}", wrong


def test_the_council_can_let_a_requested_lab_task_go_and_the_order_goes_on(eng):
    """A request for something this computer lacks must not stop the order: no request goes to a person."""
    oid = new_order(eng)
    take(eng, oid, "trace-ops")
    post_task(eng, oid, "trace-ops", extra={"requests": [
        {"kind": "tool", "title": "A GPU", "detail": "To measure tokens/J."}]})
    assert eng.state(oid, "trace-ops").extra_uses == ["lab-q24"]
    assert eng.optional(oid, "lab-q24") and not eng.optional(oid, "trace-ops")
    take(eng, oid, "lab-q24", loop="loop-02")
    eng.apply_council(oid, "lab-q24", {"choice": "the fallback", "argument": "There is no GPU here."})
    st = eng.state(oid, "lab-q24")
    assert st.status is Status.DONE and st.lease is None and st.max_tries == 3
    assert messages(eng, oid)[-1] == "The council let lab-q24 go. The order goes on without it."
    assert eng.state(oid, "trace-ops").extra_uses == [] and eng.state(oid, "trace-ops").stale is False
    e = eng.store.latest(oid, "requests", "Q-24").value
    assert e["status"] == "noted" and e["let_go"] == "There is no GPU here."
    assert eng.asked_for(oid, "trace-ops") == ["Q-24: A GPU (the council let it go: There is no GPU here.)"]
    assert eng.store.latest(oid, "library", "lab-q24/summary").value == \
        "Not made. The council let this request go: There is no GPU here."
    for tid in eng.task_defs(oid):                        # what the loops took on the way to these two
        if (lease := eng.state(oid, tid).lease) is not None:
            eng.release(oid, tid, lease, "not now")
    drive_until(eng, oid, sign=("sign-access", "sign-tapeout"))
    assert order_status(eng, oid) == "finished"


def test_only_a_lab_task_that_never_posted_can_be_let_go(eng):
    oid = new_order(eng)
    take(eng, oid, "trace-ops")
    eng.apply_council(oid, "trace-ops", {"choice": "the fallback", "argument": "Take the plain way."})
    st = eng.state(oid, "trace-ops")
    assert st.status is Status.ACTIVE and st.max_tries == 5 and st.approach_hint == "Take the plain way."
    post_task(eng, oid, "trace-ops", extra={"requests": [{"kind": "answer", "title": "A value", "detail": "Which?"}]})
    take(eng, oid, "lab-q24", loop="loop-02")
    post_task(eng, oid, "lab-q24", loop="loop-02")
    assert not eng.optional(oid, "lab-q24"), "trace-ops may stand on it now"


def test_a_makers_request_keeps_who_makes_it_and_an_empty_unit_is_none(eng):
    oid = new_order(eng)
    take(eng, oid, "trace-ops")
    post_task(eng, oid, "trace-ops", extra={
        "numbers": [{"name": "count", "value": 3, "unit": "", "rung": None, "page": None, "note": ""}],
        "requests": [{"kind": "answer", "title": "Prior chips", "detail": "Which?", "made_by": "survey-prior"}]})
    assert eng.state(oid, "trace-ops").extra_uses == ["survey-prior"]
    page = eng.home_page(oid, "trace-ops")
    assert eng.store.latest(oid, page, "trace-ops/count").unit is None


def test_a_lab_tasks_own_numbers_stay_with_its_order_and_its_block_goes_along(eng):
    """Lab tasks write their numbers and summary on the library page too. A second order crashed on them."""
    old = new_order(eng)
    _library_block(eng, old, "lab-kv-block")
    eng.store.put_entry(old, "library", "lab-kv/gain", 3, author="lab-kv", rung="spice")
    eng.store.put_entry(old, "library", "lab-kv/summary", "Made it.", author="lab-kv")
    eng.store.put_entry(old, "library", "lab-kv/artifacts", {"files": []}, author="lab-kv")
    new = new_order(eng)
    assert [e.key for e in eng.store.entries(new, "library")] == ["lab-kv-block"]


# ───────────────────────── round 9: the review of rounds 6 to 8 ─────────────────────────

def test_an_order_with_work_in_it_never_turns_from_dry_to_live_or_back(eng):
    """Else made-up results end as "a printable chip" and reach the library of live orders."""
    oid = new_order(eng)
    eng.update_order_settings(oid, Settings.from_dict(LIVE_MANUAL))       # nothing is made yet: any change is fine
    eng.update_order_settings(oid, Settings())
    take(eng, oid, "trace-ops")
    post_task(eng, oid, "trace-ops")
    with pytest.raises(ValueError, match="already holds the work of a dry run. Place a new order for a live run"):
        eng.update_order_settings(oid, Settings.from_dict(LIVE_MANUAL))
    eng.update_order_settings(oid, Settings.from_dict({"max_tries": 4}))
    assert eng.order_settings(oid).max_tries == 4 and not eng.order_settings(oid).live()
    live = new_order(eng)
    eng.update_order_settings(live, Settings.from_dict(LIVE_MANUAL))
    eng.store.start_attempt(Attempt(live, "trace-ops", 1, 0, "checker", ""))
    with pytest.raises(ValueError, match="work of a live run"):
        eng.update_order_settings(live, Settings())


def test_a_newer_council_decision_than_the_one_shown_stops_the_signature(eng):
    oid = new_order(eng)
    drive_until(eng, oid, sign=("sign-access",))
    shown = eng.covers(oid, "sign-tapeout")
    seen, decided = {c["task"]: c["version"] for c in shown}, {c["task"]: c["decisions"] for c in shown}
    eng.apply_decision(oid, "predict-lock", {"question": "Q", "choice": "change something first", "argument": "a"})
    with pytest.raises(ValueError, match="The council decided again about predict-lock"):
        eng.sign(oid, "sign-tapeout", "Ada", seen=seen, seen_decisions=decided)
    decided = {c["task"]: c["decisions"] for c in eng.covers(oid, "sign-tapeout")}
    eng.sign(oid, "sign-tapeout", "Ada", seen=seen, seen_decisions=decided)


def test_resuming_an_order_parked_at_a_stage_limit_doubles_that_limit(eng):
    oid = new_order(eng)
    stage = eng.task_def(oid, "trace-ops").stage
    eng.store.put_entry(oid, "orders", f"stage-cap/{stage}", 2.0, author="factory")
    eng.add_spend(oid, "trace-ops", 5.0)
    eng.set_order_status(oid, "parked", "look")
    eng.set_order_status(oid, "running")
    assert eng.stage_money(oid)[stage]["cap"] == 8.0


def test_a_run_that_starts_once_all_is_still_is_the_sitting_that_was_owed(eng):
    """predict-lock was stale anyway, because a number moved. Its council then sits once, not twice."""
    oid = new_order(eng)
    drive_until(eng, oid, sign=("sign-access",))
    st = eng.state(oid, "predict-lock")
    st.stale = True
    eng.store.save_state(st)
    eng.sit_again(oid, "predict-lock")
    take(eng, oid, "predict-lock")
    post_task(eng, oid, "predict-lock")
    assert eng.state(oid, "predict-lock").status is Status.DONE and not eng.state(oid, "predict-lock").sit_owed
