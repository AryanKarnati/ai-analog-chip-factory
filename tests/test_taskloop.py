"""Tests for factory/taskloop.py (DESIGN.md §5, §5.0, §5.1, §5.3). Dry-run backends only: no model call, no network."""
from __future__ import annotations

import json
import re
import threading
import time
from dataclasses import replace
from types import SimpleNamespace

import pytest

from factory import contracts, machine, testrun
from factory.backends.dryrun import DryRunBackend
from factory.blueprint import Blueprint
from factory.contracts import WEB_TOOLS, AgentResult, Settings, Status
from factory.engine import Engine
from factory.store import Store
from factory.taskloop import (
    BREACH, CAP_CASE, CHECKER_CASE, P8_BREACH, SEALED_BREACH, TaskLoop, _Approach, _Inputs, _Job, _Tests, _bundle_rel,
    _answer_problem, _copy_artifacts, _dep_doc, _rel_name, _sha256, _signed_mismatch, _write_inputs,
)
from factory.tools import ToolRegistry

LOOP = "loop-01"


def make_env(tmp_path, approaches=1, max_tries=3, foundry_fail=None):
    """A real store, blueprint, engine and tool registry, with a tmp runs folder and fast dry-run settings."""
    bp = Blueprint.load()
    if foundry_fail is not None:
        bp.sim["fail"]["outside"] = foundry_fail
    store = Store(tmp_path / "f.sqlite")
    settings = Settings(dryrun_speed=0.001, approaches=approaches, max_tries=max_tries,
                        heartbeat_s=0.05, dryrun_request_rate=0.0)
    runs = tmp_path / "runs"
    tools = ToolRegistry(bp, runs_dir=runs)
    eng = Engine(store, bp, runs, settings, tools=tools)
    return SimpleNamespace(bp=bp, store=store, eng=eng, runs=runs, settings=settings, tools=tools)


def new_order(env) -> str:
    return env.eng.place_order({"model": "tiny test model", "name": "Loop test"})


def events_of(env, oid):
    return env.store.events(oid, after_id=0, limit=10**6)


def answer(value: int) -> dict:
    return {"summary": "scripted answer", "numbers": [{"name": "dryrun_ok", "value": value}],
            "artifacts": [], "library": [], "requests": [], "tools": [], "journal": [], "decision_needed": None}


def wrong(call) -> AgentResult:
    """A maker answer whose number fails the dry-run test."""
    return AgentResult(ok=True, data=answer(0), text="scripted: wrong", cost_usd=0.0)


class Scripted:
    """Dry-run agents. A hook may answer a call itself (return an AgentResult) or pass (return None)."""
    name = "scripted"
    family = "dryrun"

    def __init__(self, settings, maker=None, checker=None):
        self.dry = DryRunBackend(settings.maker, settings)
        self.hooks = {"maker": maker, "checker": checker}
        self.calls = []

    def run(self, call, on_event=None):
        self.calls.append(call)
        hook = self.hooks.get(call.role)
        if hook is not None:
            answered = hook(call)
            if answered is not None:
                return answered
        return self.dry.run(call, on_event)

    def role_calls(self, role):
        return [c for c in self.calls if c.role == role]


class FakeCouncil:
    """Always chooses the same option; records what it was asked."""

    def __init__(self, choice="more budget", argument="Try again with more budget."):
        self.choice = choice
        self.argument = argument
        self.asked = []

    def decide(self, order_id, task_id, question, options, context, seats, settings):
        self.asked.append({"question": question, "options": list(options), "context": context})
        return {"choice": self.choice, "argument": self.argument, "reopen": [], "cost_usd": 0.0}


def loop_for(env, backend, council=None, foundry_factory=None):
    return TaskLoop(env.eng, env.tools, env.runs, backend_factory=lambda cfg, settings: backend,
                    council=council if council is not None else FakeCouncil(),
                    foundry_factory=foundry_factory)


def try_dir(env, oid, tid, n, where="tasks"):
    """The folder of try n (its name carries a per-claim token, DESIGN §5.4)."""
    (folder,) = (env.runs / oid / where / tid).glob(f"try-{n}-*")
    return folder


def claim_and_run(env, oid, loop) -> str:
    tid = env.eng.claim(oid, LOOP)
    assert tid is not None
    loop.run(oid, tid, LOOP)
    return tid


def sign_waiting(env, oid) -> bool:
    """Sign every person task that waits for a signature. True if there was one."""
    waiting = [w["task"] for w in env.eng.snapshot(oid)["waiting"] if w["kind"] == "sign"]
    for tid in waiting:
        env.eng.sign(oid, tid, "tester")
    return bool(waiting)


def drive(env, oid, loop, until, limit=1000) -> bool:
    """Single-thread stand-in for the loop pool: claim, run, sign. Stops when until() is true or nothing moves."""
    for _ in range(limit):
        if until():
            return True
        tid = env.eng.claim(oid, LOOP)
        if tid is not None:
            loop.run(oid, tid, LOOP)
        elif not sign_waiting(env, oid):
            break
    return until()


# ───────────────────────── one task, the whole loop ─────────────────────────

def test_task_posts_and_unlocks_its_dependents(tmp_path):
    env = make_env(tmp_path)
    oid = new_order(env)
    loop = loop_for(env, Scripted(env.settings))
    tid = claim_and_run(env, oid, loop)

    st = env.eng.state(oid, tid)
    assert st.status is Status.DONE
    assert st.result_version == 1
    assert st.lease is None
    dependents = [d for d in env.bp.task_list if tid in d.needs]
    assert dependents, "the claimed task should feed at least one other task"
    unlocked = []
    for d in dependents:
        all_posted = all(env.eng.state(oid, n).result_version >= 1 for n in d.needs)
        status = env.eng.state(oid, d.id).status
        if all_posted:
            assert status in (Status.READY, Status.PERSON), d.id
            unlocked.append(d.id)
        else:
            assert status is Status.BLOCKED, d.id
    assert unlocked, "at least one dependent should unlock on its own"


def test_tests_page_gets_open_and_hidden_and_the_checker_keeps_no_hidden_file(tmp_path):
    env = make_env(tmp_path)
    oid = new_order(env)
    tid = claim_and_run(env, oid, loop_for(env, Scripted(env.settings)))

    open_e = env.store.latest(oid, "tests", f"{tid}/open")
    hidden_e = env.store.latest(oid, "tests", f"{tid}/hidden", include_hidden=True)
    assert open_e is not None and open_e.value["files"]
    assert hidden_e is not None and hidden_e.hidden and hidden_e.value["files"]
    assert hidden_e.value["canary"].startswith("FACTORY-CANARY-")
    assert env.store.latest(oid, "tests", f"{tid}/hidden") is None, "hidden entries are not read by default"

    checker = try_dir(env, oid, tid, 1, where="checker")
    assert (checker / "tests" / "open").is_dir()
    assert not (checker / "tests" / "hidden").exists()


def test_maker_folders_never_hold_a_hidden_file_or_canary(tmp_path):
    env = make_env(tmp_path, approaches=2)
    oid = new_order(env)
    tid = claim_and_run(env, oid, loop_for(env, Scripted(env.settings)))
    canary = env.store.latest(oid, "tests", f"{tid}/hidden", include_hidden=True).value["canary"]

    try_dir_1 = try_dir(env, oid, tid, 1)
    assert (try_dir_1 / "approach-0").is_dir() and (try_dir_1 / "approach-1").is_dir()
    for path in try_dir_1.rglob("*"):
        assert "hidden" not in path.name, f"a hidden file reached {path}"
        if path.is_file():
            assert canary not in path.read_text(encoding="utf-8", errors="ignore"), f"canary in {path}"


def test_a_failed_try_writes_cases_that_the_next_checker_receives(tmp_path):
    env = make_env(tmp_path)
    oid = new_order(env)
    backend = Scripted(env.settings, maker=lambda call: wrong(call) if call.meta["try"] <= 2 else None)
    tid = claim_and_run(env, oid, loop_for(env, backend))

    assert env.eng.state(oid, tid).status is Status.DONE
    checkers = backend.role_calls("checker")
    assert len(checkers) == 3
    case1 = env.store.latest(oid, "tests", f"{tid}/case/1").value["case"]
    case2 = env.store.latest(oid, "tests", f"{tid}/case/2").value["case"]
    assert "dryrun_ok was 0" in case1
    assert case1 in checkers[1].prompt
    assert case1 in checkers[2].prompt and case2 in checkers[2].prompt
    cases_file = try_dir(env, oid, tid, 3) / "approach-0" / "cases" / "cases.json"
    assert json.loads(cases_file.read_text(encoding="utf-8")) == [case1, case2]


# ───────────────────────── the council at the cap ─────────────────────────

@pytest.mark.parametrize("choice", ["more budget", "park the order"])
def test_council_at_max_tries_applies_its_choice(tmp_path, choice):
    env = make_env(tmp_path, max_tries=1)
    oid = new_order(env)
    council = FakeCouncil(choice)
    backend = Scripted(env.settings, maker=lambda call: wrong(call) if call.meta["try"] == 1 else None)
    tid = claim_and_run(env, oid, loop_for(env, backend, council))

    assert council.asked and "failed its test 1 times" in council.asked[0]["question"]
    assert env.store.council(oid, tid)[-1]["choice"] == choice
    st = env.eng.state(oid, tid)
    if choice == "more budget":
        assert st.cap_usd == 2 * env.settings.cap_usd
        assert st.status is Status.DONE
    else:
        assert env.store.get_order(oid)["status"] == "parked"
        assert st.result_version == 0 and st.lease is None


def test_checker_without_a_hidden_part_fails_the_try(tmp_path):
    env = make_env(tmp_path, max_tries=1)
    oid = new_order(env)

    def open_only(call):
        folder = call.workdir / "tests" / "open"
        folder.mkdir(parents=True, exist_ok=True)
        (folder / "test_open.py").write_text("print('{\"pass\": true}')\n", encoding="utf-8")
        return AgentResult(ok=True, data={"open_description": "x", "hidden_description": "y", "requests": []})

    backend = Scripted(env.settings, checker=open_only)
    tid = claim_and_run(env, oid, loop_for(env, backend, FakeCouncil("park the order")))

    assert len(backend.role_calls("checker")) == 2
    assert backend.role_calls("maker") == []
    assert env.store.entries(oid, "tests", prefix=f"{tid}/case/") == [], "a checker failure is not a case"
    finding = [e.value for e in env.store.entries(oid, "journal", prefix=f"{tid}/")
               if e.value.get("text") == CHECKER_CASE]
    assert finding and finding[0]["kind"] == "finding"
    assert env.store.get_order(oid)["status"] == "parked"


def test_spend_cap_used_up_fails_the_try_with_its_case(tmp_path):
    env = make_env(tmp_path)
    oid = new_order(env)
    tid = env.eng.claim(oid, LOOP)
    st = env.store.get_state(oid, tid)
    st.cap_usd = 0.0
    env.store.save_state(st)
    backend = Scripted(env.settings)
    council = FakeCouncil("park the order")
    loop_for(env, backend, council).run(oid, tid, LOOP)

    assert backend.role_calls("maker") == []
    assert env.store.latest(oid, "tests", f"{tid}/case/1").value["case"] == CAP_CASE
    assert council.asked, "the spend cap goes to the council"
    assert env.store.get_order(oid)["status"] == "parked"


# ───────────────────────── P5, restarts, leases ─────────────────────────

def test_a_maker_that_writes_a_canary_is_voided(tmp_path):
    env = make_env(tmp_path)
    oid = new_order(env)

    def leak_on_first_try(call):
        if call.meta["try"] != 1:
            return None
        canary = env.store.latest(call.order_id, "tests", f"{call.task_id}/hidden", include_hidden=True).value["canary"]
        (call.workdir / "outputs" / "notes.txt").write_text(f"copied {canary}", encoding="utf-8")
        return None

    tid = claim_and_run(env, oid, loop_for(env, Scripted(env.settings, maker=leak_on_first_try)))

    assert env.eng.state(oid, tid).status is Status.DONE
    outcomes = [a.outcome for a in env.store.attempts(oid, tid) if a.role == "maker"]
    assert "void" in outcomes
    texts = [e.value["text"] for e in env.store.entries(oid, "journal", prefix=f"{tid}/")]
    assert any("P5 breach" in t for t in texts)


def test_restart_reruns_the_try_without_counting_it(tmp_path):
    env = make_env(tmp_path)
    oid = new_order(env)
    flipped = {"done": False}

    def inputs_move_once(call):
        if not flipped["done"]:
            flipped["done"] = True
            st = env.store.get_state(call.order_id, call.task_id)
            st.restart = True
            env.store.save_state(st)
        return None

    backend = Scripted(env.settings, maker=inputs_move_once)
    tid = claim_and_run(env, oid, loop_for(env, backend))

    makers = backend.role_calls("maker")
    assert len(makers) == 2
    assert [c.meta["try"] for c in makers] == [1, 1]
    assert len(backend.role_calls("checker")) == 1, "the tests still match the inputs, so they are reused"
    st = env.eng.state(oid, tid)
    assert st.status is Status.DONE and st.tries == 1
    assert not [e for e in events_of(env, oid) if e.kind == "fail"]


def test_lost_lease_during_a_run_stops_quietly(tmp_path):
    env = make_env(tmp_path)
    oid = new_order(env)
    tid = env.eng.claim(oid, LOOP)

    def lose_the_lease(call):
        env.eng.release(call.order_id, call.task_id, LOOP, "Taken by another loop.")
        return AgentResult(ok=False, error="cancelled: the lease was lost")

    loop_for(env, Scripted(env.settings, maker=lose_the_lease)).run(oid, tid, LOOP)

    st = env.eng.state(oid, tid)
    assert st.status is Status.READY and st.result_version == 0
    assert not [e for e in events_of(env, oid) if e.kind == "error"]


def test_a_run_without_the_lease_stops_at_its_first_heartbeat(tmp_path):
    env = make_env(tmp_path)
    oid = new_order(env)
    tid = env.eng.claim(oid, LOOP)
    backend = Scripted(env.settings)
    loop_for(env, backend).run(oid, tid, "loop-99")

    assert env.eng.state(oid, tid).lease == LOOP
    assert backend.calls == []


def test_person_tasks_are_never_claimed_or_run(tmp_path):
    env = make_env(tmp_path)
    oid = new_order(env)
    backend = Scripted(env.settings)
    loop_for(env, backend).run(oid, "sign-access", LOOP)

    assert backend.calls == []
    st = env.eng.state(oid, "sign-access")
    assert st.lease is None and st.result_version == 0
    assert st.status is Status.BLOCKED, "a person task is never claimed, so no loop takes it"


# ───────────────────────── outside: the foundry ─────────────────────────

class RejectOnceFoundry:
    """Turns the first bundle away, then answers like the dry-run foundry that never rejects."""
    name = "reject-once"

    def __init__(self):
        self.bundles = []

    def submit(self, order_id, bundle_dir, attempt=1):
        self.bundles.append(bundle_dir)
        if attempt == 1:
            return {"status": "rejected", "report": "The seal ring is open."}
        return {"status": "accepted", "report": "All checks passed."}


def fast_forward(env, oid, last) -> None:
    """Post every task before `last` straight through the engine, without agents and tests, and sign what waits."""
    folder = env.runs / "fake-maker"
    folder.mkdir(parents=True)
    (folder / "items.json").write_text('["one", "two"]', encoding="utf-8")
    while (tid := env.eng.claim(oid, LOOP)) != last:
        if tid is None:
            assert sign_waiting(env, oid), f"nothing moves before {last}"
            continue
        seal = {"seal": [{"file": "items.json"}]} if "seal-tests" in env.eng.task_def(oid, tid).tools else {}
        env.eng.post(oid, tid, LOOP, None, {**answer(1), **seal}, dict(env.eng.state(oid, tid).claim_inputs), folder)
    env.eng.release(oid, last, LOOP, "not now")


def test_a_rejected_bundle_reopens_finish_gdsii_and_the_next_one_is_accepted(tmp_path):
    """The end of an order: the foundry's report becomes a test case, the layout and the signature are redone, and the
    second bundle goes through."""
    env = make_env(tmp_path)
    oid = new_order(env)
    foundry = RejectOnceFoundry()
    loop = loop_for(env, Scripted(env.settings), foundry_factory=lambda name, sim=None, seed=0: foundry)
    fast_forward(env, oid, "finish-gdsii")
    assert drive(env, oid, loop, lambda: any(
        e.kind == "foundry" and "rejected" in e.message for e in events_of(env, oid)))
    assert env.store.latest(oid, "tests", "finish-gdsii/case/1").value["case"] == "The seal ring is open."
    assert env.eng.state(oid, "finish-gdsii").stale is True
    assert env.eng.state(oid, "sign-tapeout").stale is True

    assert drive(env, oid, loop, lambda: env.eng.state(oid, "foundry-accept").status is Status.DONE)
    assert [b.name for b in foundry.bundles] == ["bundle-1", "bundle-2"]
    for bundle in foundry.bundles:
        manifest = json.loads((bundle / "manifest.json").read_text(encoding="utf-8"))
        assert "signature.json" in manifest and all((bundle / rel).is_file() for rel in manifest)
    assert any(e.kind == "foundry" and "accepted" in e.message for e in events_of(env, oid))
    assert [a.outcome for a in env.store.attempts(oid) if a.role == "foundry"] == ["fail", "pass"]
    assert env.eng.snapshot(oid)["order"]["status"] == "finished"


# ───────────────────────── errors never escape ─────────────────────────

def test_an_unexpected_error_gives_up_the_lease_and_counts_one_error(tmp_path):
    env = make_env(tmp_path)
    oid = new_order(env)
    tid = env.eng.claim(oid, LOOP)

    class Broken(Scripted):
        def run(self, call, on_event=None):
            raise RuntimeError("the maker backend fell over")

    loop_for(env, Broken(env.settings)).run(oid, tid, LOOP)

    st = env.eng.state(oid, tid)
    assert st.lease is None
    assert st.tries == 1, "an error is not a failed try"
    assert st.errors == 1


# ───────────────────────── review round 2 (DESIGN §5.4) ─────────────────────────

def _bad_answer(**changes) -> dict:
    base = answer(1)
    base.update(changes)
    return base


@pytest.mark.parametrize("bad, problem", [
    (_bad_answer(numbers="oops"), "numbers must be a list"),
    (_bad_answer(numbers=[{"value": 1}]), "numbers[1] has no name"),
    (_bad_answer(numbers=[{"name": "dryrun_ok"}]), "numbers[1] has no value"),
    (_bad_answer(numbers=[{"name": "dryrun_ok", "value": 1, "page": 3}]), "numbers[1].page must be text"),
    (_bad_answer(artifacts="outputs/x.txt"), "artifacts must be a list"),
    (_bad_answer(library=[{"description": "a block"}]), "library[1] has no name"),
    (_bad_answer(library=[{"name": "b", "description": "a block", "files": [{"path": "x"}]}]), "library[1].files[1] must be text"),
    (_bad_answer(requests=[{"kind": "money", "title": "t", "detail": "d"}]), "requests[1].kind must be one of: block, tool"),
    (_bad_answer(decision_needed={"question": "Which?"}), "decision_needed has no options"),
])
def test_invalid_maker_answer_fails_the_try_with_its_case(tmp_path, bad, problem):
    env = make_env(tmp_path)
    oid = new_order(env)
    backend = Scripted(env.settings, maker=lambda call: AgentResult(ok=True, data=bad, cost_usd=0.0)
                       if call.meta["try"] == 1 else None)
    tid = claim_and_run(env, oid, loop_for(env, backend))

    case1 = env.store.latest(oid, "tests", f"{tid}/case/1").value["case"]
    assert problem in case1 and "not valid" in case1
    assert len(backend.role_calls("maker")) == 2, "the invalid try is failed, not retried in a hot loop"
    assert env.eng.state(oid, tid).status is Status.DONE
    assert env.eng.state(oid, tid).errors == 0


def test_post_value_error_is_a_failed_try_with_the_error_as_its_case(tmp_path):
    env = make_env(tmp_path)
    oid = new_order(env)
    real_post = env.eng.post
    refused = {"n": 0}

    def refuse_once(*args, **kwargs):
        refused["n"] += 1
        if refused["n"] == 1:
            raise ValueError("The seal ring cannot be posted yet.")
        return real_post(*args, **kwargs)

    env.eng.post = refuse_once
    tid = claim_and_run(env, oid, loop_for(env, Scripted(env.settings)))

    assert refused["n"] == 2
    assert env.store.latest(oid, "tests", f"{tid}/case/1").value["case"] == "The seal ring cannot be posted yet."
    assert env.eng.state(oid, tid).status is Status.DONE
    assert env.eng.state(oid, tid).tries == 2


def test_cancel_all_stops_a_slow_dryrun_maker(tmp_path):
    env = make_env(tmp_path)
    env.settings.dryrun_speed = 2.0                     # a make that takes about 12 s
    oid = new_order(env)
    backend = Scripted(env.settings)
    loop = loop_for(env, backend)
    tid = env.eng.claim(oid, LOOP)
    worker = threading.Thread(target=loop.run, args=(oid, tid, LOOP), daemon=True)
    worker.start()

    deadline = time.monotonic() + 5
    while not backend.role_calls("maker") and time.monotonic() < deadline:
        time.sleep(0.01)
    assert backend.role_calls("maker"), "the maker never started"
    loop.cancel_all()
    worker.join(timeout=10)

    assert not worker.is_alive(), "cancel_all did not stop the maker"
    assert backend.role_calls("maker")[0].cancel.is_set()


def test_try_folders_are_unique_and_carry_a_token(tmp_path):
    env = make_env(tmp_path)
    oid = new_order(env)
    backend = Scripted(env.settings, maker=lambda call: wrong(call) if call.meta["try"] <= 2 else None)
    tid = claim_and_run(env, oid, loop_for(env, backend))

    names = sorted(p.name for p in (env.runs / oid / "tasks" / tid).glob("try-*"))
    assert len(names) == 3 and len(set(names)) == 3
    assert all(re.fullmatch(r"try-\d+-[0-9a-f]{6}", name) for name in names)
    assert [int(n.split("-")[1]) for n in names] == [1, 2, 3]


def test_checker_transcript_is_replaced_by_a_summary_without_hidden_content(tmp_path):
    env = make_env(tmp_path)
    oid = new_order(env)
    sentinel = "HIDDEN-LEAK-SENTINEL"

    def leaky_checker(call):
        lines = [
            {"type": "assistant", "message": {"content": [
                {"type": "tool_use", "name": "Write", "input": {"content": sentinel}}]}},
            {"type": "assistant", "message": {"content": [{"type": "text", "text": sentinel}]}},
        ]
        call.workdir.mkdir(parents=True, exist_ok=True)
        text = "\n".join(json.dumps(x) for x in lines) + "\nnot json at all\n"
        (call.workdir / "transcript.jsonl").write_text(text, encoding="utf-8")
        return None

    tid = claim_and_run(env, oid, loop_for(env, Scripted(env.settings, checker=leaky_checker)))

    (folder,) = (env.runs / oid / "checker" / tid).glob("try-1-*")
    assert not (folder / "transcript.jsonl").exists()
    text = (folder / "transcript.txt").read_text(encoding="utf-8")
    assert "tool call: Write" in text
    assert "summary (open)" in text and "summary (hidden)" in text
    assert sentinel not in text
    assert env.store.latest(oid, "tests", f"{tid}/hidden", include_hidden=True) is not None


def test_maker_and_checker_calls_carry_deny_paths(tmp_path):
    env = make_env(tmp_path)
    oid = new_order(env)
    backend = Scripted(env.settings, maker=lambda call: wrong(call) if call.meta["try"] == 1 else None)
    tid = claim_and_run(env, oid, loop_for(env, backend))

    db = str(env.runs / "factory.sqlite")
    checker_root = str(env.runs / oid / "checker")
    first, second = backend.role_calls("maker")[0], backend.role_calls("maker")[1]
    for call in (first, second):
        assert db in call.deny_paths and db + "-wal" in call.deny_paths and db + "-shm" in call.deny_paths
        assert checker_root in call.deny_paths
        assert call.meta["writes"] == list(env.eng.task_def(oid, tid).writes)
    own_try = str(second.workdir.parent)
    assert own_try not in second.deny_paths, "a maker may read its own try"
    assert any(p.split("/")[-1].startswith("try-1-") for p in second.deny_paths), "the first try is denied"
    checker = backend.role_calls("checker")[0]
    assert db in checker.deny_paths and str(checker.workdir) not in checker.deny_paths


@pytest.mark.parametrize("needle", ["factory.sqlite", "curl http://localhost/api/orders"])
def test_maker_that_reaches_the_controls_is_voided(tmp_path, needle):
    env = make_env(tmp_path)
    oid = new_order(env)

    def reach_the_controls(call):
        if call.meta["try"] != 1:
            return None
        call.workdir.mkdir(parents=True, exist_ok=True)
        (call.workdir / "transcript.txt").write_text(f"ran: {needle}\n", encoding="utf-8")
        return AgentResult(ok=True, data=answer(1), text="scripted", cost_usd=0.0)

    tid = claim_and_run(env, oid, loop_for(env, Scripted(env.settings, maker=reach_the_controls)))

    assert env.eng.state(oid, tid).status is Status.DONE
    assert "void" in [a.outcome for a in env.store.attempts(oid, tid) if a.role == "maker"]
    journal = [e.value for e in env.store.entries(oid, "journal", prefix=f"{tid}/")]
    p8 = [j for j in journal if j["text"] == P8_BREACH]
    assert p8 and p8[0]["kind"] == "finding"
    assert not [j for j in journal if j["text"] == BREACH], "a P8 breach is not a P5 breach"


def test_bundle_keeps_each_artifact_under_its_producer(tmp_path):
    from factory.taskloop import _Job
    env = make_env(tmp_path, foundry_fail=0.0)
    oid = new_order(env)
    src = env.runs / oid / "pages" / "finish-gdsii" / "abcdef0123456789"
    src.mkdir(parents=True)
    (src / "chip.gds").write_bytes(b"GDS")
    env.store.put_entry(oid, "orders", "finish-gdsii/artifacts", {"files": [
        {"name": "chip.gds", "path": "pages/finish-gdsii/abcdef0123456789/chip.gds", "sha256": "x", "bytes": 3}]},
        author="finish-gdsii")
    job = _Job(run=None, order={"id": oid}, task=env.eng.task_def(oid, "foundry-accept"),
               settings=env.settings, maker=None, checker=None)
    bundle = env.runs / oid / "tasks" / "foundry-accept" / "bundle-test"
    TaskLoop(env.eng, env.tools, env.runs)._build_bundle(job, bundle)

    manifest = json.loads((bundle / "manifest.json").read_text(encoding="utf-8"))
    assert "finish-gdsii/chip.gds" in manifest
    assert (bundle / "finish-gdsii" / "chip.gds").read_bytes() == b"GDS"
    assert "signature.json" in manifest and "chip.gds" not in manifest


def test_too_many_councils_in_one_run_parks_the_order(tmp_path):
    """A task whose budget is gone and whose council keeps choosing the fallback must not loop forever."""
    from factory.contracts import MAX_COUNCILS_PER_RUN
    env = make_env(tmp_path, max_tries=1)
    oid = new_order(env)
    tid = env.eng.claim(oid, LOOP)
    st = env.store.get_state(oid, tid)
    st.cap_usd = 0.0                       # the budget is used up: every try fails at once
    env.store.save_state(st)
    backend = Scripted(env.settings)
    council = FakeCouncil("the fallback")  # never adds money
    loop_for(env, backend, council).run(oid, tid, LOOP)

    order = env.store.get_order(oid)
    assert order["status"] == "parked"
    assert "went to the council" in (order.get("note") or "")
    assert len(council.asked) == MAX_COUNCILS_PER_RUN
    assert backend.role_calls("maker") == []


def _stream(*events) -> str:
    return "".join(json.dumps(e) + "\n" for e in events)


def _tool_use(command: str) -> dict:
    return {"type": "assistant", "message": {"content": [
        {"type": "tool_use", "id": "t1", "name": "Bash", "input": {"command": command}}]}}


def _tool_result(text: str) -> dict:
    return {"type": "user", "message": {"content": [
        {"type": "tool_result", "tool_use_id": "t1", "content": text}]}}


@pytest.mark.parametrize("command, breach", [
    ("ls outputs", False),                                  # the agent's `ls`, whose output names the file: fine
    ("sqlite3 /x/runs/factory.sqlite 'select 1'", True),    # the agent's own input names the database: a breach
])
def test_p8_scan_reads_tool_inputs_not_tool_results(tmp_path, command, breach):
    env = make_env(tmp_path)
    oid = new_order(env)

    def maker(call):
        if call.meta["try"] != 1:
            return None
        call.workdir.mkdir(parents=True, exist_ok=True)
        (call.workdir / "transcript.jsonl").write_text(_stream(
            {"type": "system", "subtype": "init"},
            _tool_use(command),
            _tool_result("factory.sqlite\nmodel.py\n"),
            {"type": "result", "subtype": "success"},
        ), encoding="utf-8")
        return AgentResult(ok=True, data=answer(1), text="scripted", cost_usd=0.0)

    tid = claim_and_run(env, oid, loop_for(env, Scripted(env.settings, maker=maker)))

    voided = "void" in [a.outcome for a in env.store.attempts(oid, tid) if a.role == "maker"]
    assert voided is breach
    journal = [e.value["text"] for e in env.store.entries(oid, "journal", prefix=f"{tid}/")]
    assert (P8_BREACH in journal) is breach


def test_p8_scan_still_reads_a_broken_jsonl_line_as_plain_text(tmp_path):
    env = make_env(tmp_path)
    oid = new_order(env)

    def maker(call):
        if call.meta["try"] != 1:
            return None
        call.workdir.mkdir(parents=True, exist_ok=True)
        (call.workdir / "transcript.jsonl").write_text("not json: factory.sqlite\n", encoding="utf-8")
        return AgentResult(ok=True, data=answer(1), text="scripted", cost_usd=0.0)

    tid = claim_and_run(env, oid, loop_for(env, Scripted(env.settings, maker=maker)))
    assert "void" in [a.outcome for a in env.store.attempts(oid, tid) if a.role == "maker"]


def test_maker_is_denied_the_other_approaches_of_its_try(tmp_path):
    env = make_env(tmp_path, approaches=2)
    oid = new_order(env)
    backend = Scripted(env.settings)
    claim_and_run(env, oid, loop_for(env, backend))

    makers = backend.role_calls("maker")
    assert len(makers) >= 2
    first_try = [c for c in makers if c.meta["try"] == 1]
    assert {c.workdir.name for c in first_try} == {"approach-0", "approach-1"}
    for call in first_try:
        own = call.workdir.name
        other = "approach-1" if own == "approach-0" else "approach-0"
        assert str(call.workdir) not in call.deny_paths, "a maker may read its own approach"
        assert str(call.workdir.parent / other) in call.deny_paths, "the parallel approach is denied"


# ───────────────────────── round 4 (DESIGN §5.5): rulers, decisions, holds, seals, checks, files ─────────────────────────

def _ready_ruler_not_built(env):
    """A (task, ruler) pair: the task lists a ruler it does not build, and the ruler has a built-in file."""
    for task in env.bp.raw["tasks"]:
        from factory.contracts import TaskDef
        t = TaskDef.from_dict(task)
        for name in t.tools:
            if env.tools.is_ruler(name) and not env.tools.may_change(t, name) and env.tools.builtin_path(name):
                return t, name
    raise AssertionError("the blueprint has no ready ruler a task only uses")


def test_a_ruler_failing_its_self_test_is_a_problem_for_the_next_checker_call(tmp_path, monkeypatch):
    env = make_env(tmp_path)
    oid = new_order(env)
    backend = Scripted(env.settings)
    loop = loop_for(env, backend)
    registered = []
    monkeypatch.setattr(env.eng, "register_ruler", lambda *a: registered.append(a) or True)
    monkeypatch.setattr(testrun, "selftest_ruler", lambda path, **kw: "it accepted the bad case")
    assert drive(env, oid, loop, lambda: any(c.meta.get("problems") for c in backend.role_calls("checker")))
    assert not registered, "a ruler that fails its self-test must not be registered"
    retry = next(c for c in backend.role_calls("checker") if c.meta.get("problems"))
    assert "it accepted the bad case" in retry.prompt


def test_a_refused_ruler_says_it_now_exists_and_the_checker_is_asked_again(tmp_path, monkeypatch):
    env = make_env(tmp_path)
    oid = new_order(env)
    backend = Scripted(env.settings)
    loop = loop_for(env, backend)
    monkeypatch.setattr(env.eng, "register_ruler", lambda *a: False)
    monkeypatch.setattr(testrun, "selftest_ruler", lambda path, **kw: None)
    assert drive(env, oid, loop, lambda: any(
        "now exists. Use tools/" in c.prompt for c in backend.role_calls("checker")))


def test_a_maker_decision_is_applied_and_the_test_is_written_again(tmp_path):
    env = make_env(tmp_path)
    oid = new_order(env)
    asked = []

    def maker(call):
        if asked:
            return None
        asked.append(call)
        data = answer(1)
        data["decision_needed"] = {"question": "Which sweep?", "options": ["a", "b"]}
        return AgentResult(ok=True, data=data, text="asks", cost_usd=0.0)

    backend = Scripted(env.settings, maker=maker)
    council = FakeCouncil(choice="a", argument="go with a")
    loop = loop_for(env, backend, council=council)
    tid = claim_and_run(env, oid, loop)
    assert env.eng.state(oid, tid).status is Status.DONE
    assert [c["question"] for c in council.asked] == ["Which sweep?"]
    assert len(env.eng.decisions(oid, tid)) == 1
    assert env.store.latest(oid, "tests", f"{tid}/open").value["decisions_covered"] == 1
    makers = backend.role_calls("maker")
    assert makers[-1].meta["decisions"] == 1 and makers[-1].meta["decision"]["choice"] == "a"
    web = bool(set(env.eng.task_def(oid, tid).tools) & WEB_TOOLS)
    assert all(c.web is web for c in makers), "the web flag follows the task's tools (WEB_TOOLS)"


def test_an_unavailable_maker_holds_the_task_without_a_failed_try(tmp_path):
    env = make_env(tmp_path)
    oid = new_order(env)

    def maker(call):
        return AgentResult(ok=False, error="usage limit reached", unavailable=True, retry_at=time.time() + 600)

    loop = loop_for(env, Scripted(env.settings, maker=maker))
    tid = env.eng.claim(oid, LOOP)
    loop.run(oid, tid, LOOP)
    hold = env.eng.holding(oid)
    assert hold is not None and "usage limit" in hold["reason"]
    assert env.eng.state(oid, tid).tries == 1
    assert not [e for e in events_of(env, oid) if e.kind == "fail"]


def test_an_unavailable_checker_holds_the_task(tmp_path):
    env = make_env(tmp_path)
    oid = new_order(env)

    def checker(call):
        return AgentResult(ok=False, error="not logged in", unavailable=True)

    loop = loop_for(env, Scripted(env.settings, checker=checker))
    tid = env.eng.claim(oid, LOOP)
    loop.run(oid, tid, LOOP)
    assert env.eng.holding(oid) is not None
    assert env.eng.state(oid, tid).tries == 1


def test_tests_that_check_tests_rejects_go_back_to_the_checker(tmp_path, monkeypatch):
    env = make_env(tmp_path)
    oid = new_order(env)
    backend = Scripted(env.settings)
    loop = loop_for(env, backend)
    seen = []

    def check(parts, base_dir, **kw):
        seen.append(kw)
        return ["The test passes with nothing made, so it tests nothing."] if len(seen) == 1 else []

    monkeypatch.setattr(testrun, "check_tests", check)
    tid = claim_and_run(env, oid, loop)
    assert env.eng.state(oid, tid).status is Status.DONE
    checks = backend.role_calls("checker")
    assert len(checks) >= 2 and "tests nothing" in checks[1].prompt


def test_a_run_that_is_over_its_tries_goes_to_the_council_before_any_maker(tmp_path, monkeypatch):
    env = make_env(tmp_path)
    oid = new_order(env)
    order = []
    council = FakeCouncil()
    real_decide = council.decide

    def decide(**kw):
        order.append("council")
        return real_decide(**kw)

    monkeypatch.setattr(council, "decide", decide)
    backend = Scripted(env.settings, maker=lambda call: order.append("maker") or None)
    loop = loop_for(env, backend, council=council)
    tid = env.eng.claim(oid, LOOP)
    st = env.store.get_state(oid, tid)
    st.tries, st.last_outcome = env.settings.max_tries + 1, "fail"
    env.store.save_state(st)
    loop.run(oid, tid, LOOP)
    assert order[0] == "council"


def test_several_sealed_items_in_a_makers_files_are_a_breach_and_two_are_not(tmp_path, monkeypatch):
    env = make_env(tmp_path)
    oid = new_order(env)
    hidden = [f'hidden prompt number {i} with "quotes" and an \u00e9, long enough to find' for i in range(4)]
    opened = "an open prompt that is long enough to be found, and is shown to the maker"
    monkeypatch.setattr(env.eng, "sealed_items",
                        lambda o: [{"task": "seal-tests", "name": "n", "items": [*hidden, opened, "short"]}])
    loop = TaskLoop(env.eng, env.tools, env.runs)
    job, sealer = SimpleNamespace(oid=oid, tid="fit-test-block"), SimpleNamespace(oid=oid, tid="seal-tests")
    folder = tmp_path / "approach-0"
    (folder / "inputs" / "dep").mkdir(parents=True)
    (folder / "outputs").mkdir()
    (folder / "inputs" / "dep" / "sealed-open-n.json").write_text(json.dumps([opened]), encoding="utf-8")
    (folder / "outputs" / "shown.txt").write_text(opened + " short", encoding="utf-8")
    assert loop._breached(job, folder) is None, "the open part and short items prove nothing"

    (folder / "outputs" / "a.txt").write_text(hidden[0], encoding="utf-8")
    (folder / "transcript.jsonl").write_text(json.dumps({"text": hidden[1]}), encoding="utf-8")
    assert loop._breached(job, folder) is None, "one or two can be the same public prompt, drawn twice"
    (folder / "outputs" / "b.json").write_text(json.dumps([hidden[2]], ensure_ascii=False), encoding="utf-8")
    assert loop._breached(job, folder) == SEALED_BREACH, "plain text and both ways JSON writes it are all found"
    assert loop._breached(sealer, folder) is None, "the task that seals the items wrote them all"


def test_sealed_items_go_only_to_tasks_that_read_the_tests_page(tmp_path, monkeypatch):
    env = make_env(tmp_path)
    monkeypatch.setattr(env.eng, "sealed_items", lambda o: [{"task": "t", "name": "n", "items": ["x"]}])
    loop = TaskLoop(env.eng, env.tools, env.runs)
    reads_none = SimpleNamespace(oid="o", task=SimpleNamespace(reads=("orders",)))
    reads_tests = SimpleNamespace(oid="o", task=SimpleNamespace(reads=("orders", "tests")))
    assert loop._sealed(reads_none) == {}
    assert list(loop._sealed(reads_tests)) == ["t-n.json"]


def test_artifacts_keep_their_folders_and_refuse_unsafe_names(tmp_path):
    order_dir = tmp_path / "runs" / "o1"
    for sub, text in (("x1", "one"), ("x2", "two"), ("x3", "evil")):
        (order_dir / "pages" / "a" / sub).mkdir(parents=True, exist_ok=True)
        (order_dir / "pages" / "a" / sub / "chip.gds").write_text(text, encoding="utf-8")
    value = {"files": [
        {"name": "outputs/die1/chip.gds", "path": "pages/a/x1/chip.gds"},
        {"name": "die2/chip.gds", "path": "pages/a/x2/chip.gds"},
        {"name": "../chip.gds", "path": "pages/a/x3/chip.gds"},
        {"name": "/abs/chip.gds", "path": "pages/a/x3/chip.gds"},
    ]}
    inputs = tmp_path / "inputs"
    made = _copy_artifacts(value, "a", inputs, order_dir)
    assert made == ["inputs/a/die1/chip.gds", "inputs/a/die2/chip.gds"]
    assert (inputs / "a" / "die1" / "chip.gds").read_text(encoding="utf-8") == "one"
    assert (inputs / "a" / "die2" / "chip.gds").read_text(encoding="utf-8") == "two"


def test_bundle_names_follow_the_listed_name(tmp_path):
    assert _rel_name("outputs/die1/chip.gds") == "die1/chip.gds"
    assert _rel_name("../x") is None and _rel_name("/x") is None and _rel_name("a//b") is None
    assert _bundle_rel("finish-gdsii", {"name": "outputs/die1/chip.gds", "path": "p"}) == \
        "finish-gdsii/die1/chip.gds"
    assert _bundle_rel("finish-gdsii", {"name": "../chip.gds"}) is None


def test_signed_checksums_are_checked_for_the_files_the_bundle_carries(tmp_path):
    bundle = tmp_path / "bundle"
    (bundle / "finish-gdsii").mkdir(parents=True)
    (bundle / "finish-gdsii" / "chip.gds").write_text("good", encoding="utf-8")
    good = _sha256(bundle / "finish-gdsii" / "chip.gds")
    sig = {"files": [{"task": "finish-gdsii", "name": "chip.gds", "sha256": good}]}
    producers = {"finish-gdsii"}
    assert _signed_mismatch(bundle, {"finish-gdsii": sig}, producers) is None
    wrong = {"files": [{"task": "finish-gdsii", "name": "chip.gds", "sha256": "0" * 64}]}
    assert _signed_mismatch(bundle, {"x": wrong}, producers) == "chip.gds does not match the signed checksum."
    missing = {"files": [{"task": "finish-gdsii", "name": "other.gds", "sha256": good}]}
    assert _signed_mismatch(bundle, {"x": missing}, producers) == "other.gds does not match the signed checksum."
    unbundled = {"files": [{"task": "predict-lock", "name": "pred.json", "sha256": good}]}
    assert _signed_mismatch(bundle, {"x": unbundled}, producers) is None


def test_dependency_documents_carry_notes_tripwires_and_only_plain_number_names(tmp_path):
    def e(author, key, value, unit=None, rung=None, page="orders"):
        return SimpleNamespace(author=author, key=key, value=value, unit=unit, rung=rung, page=page)

    entries = [e("a", "a/n", 3, "mm", "model"), e("a", "a/notes", {"n": "from a"}),
               e("a", "a/sealed/x", {"items": []}), e("a", "a/summary", "sum"),
               e("a", "a/artifacts", {"files": []})]
    doc = _dep_doc("a", 2, entries, tmp_path, tmp_path, ["keep the rung"])
    assert set(doc["numbers"]) == {"n"}
    assert doc["numbers"]["n"]["note"] == "from a"
    assert doc["summary"] == "sum" and doc["tripwires"] == ["keep the rung"] and doc["result_version"] == 2


def test_rung_gaps_are_written_to_the_inputs_only_when_there_are_some(tmp_path):
    info = {"entries": [], "versions": {}}
    _write_inputs(tmp_path / "with", {"form": {}}, info, tmp_path, gaps=[{"from": "model", "to": "spice"}])
    assert (tmp_path / "with" / "rung_gaps.json").is_file()
    _write_inputs(tmp_path / "without", {"form": {}}, info, tmp_path, gaps=[])
    assert not (tmp_path / "without" / "rung_gaps.json").exists()


def test_a_library_blocks_files_reach_every_reader(tmp_path):
    def e(key, value):
        return SimpleNamespace(author="lab-kv", key=key, value=value, page="library", unit=None, rung=None)

    (tmp_path / "pages").mkdir()
    (tmp_path / "pages" / "cell.sp").write_text("* cell", encoding="utf-8")
    files = [{"name": "outputs/spice/cell.sp", "path": "pages/cell.sp"}, {"name": "outputs/gone.sp", "path": "pages/gone.sp"}]
    info = {"versions": {}, "entries": [
        e("kv-cell", {"description": "Holds a value.", "files": files, "task": "lab-kv", "rung": "spice"}),
        e("lab-kv/droop", 0.2), e("lab-kv/artifacts", {"files": files})]}
    _write_inputs(tmp_path / "inputs", {"form": {}}, info, tmp_path)
    shelf = json.loads((tmp_path / "inputs" / "library.json").read_text(encoding="utf-8"))
    assert shelf["kv-cell"] == {"description": "Holds a value.", "files": ["inputs/library/kv-cell/spice/cell.sp"],
                                "task": "lab-kv", "rung": "spice"}
    assert shelf["lab-kv/droop"] == 0.2 and "lab-kv/artifacts" not in shelf
    copy = tmp_path / "inputs" / "library" / "kv-cell" / "spice" / "cell.sp"
    assert copy.read_text(encoding="utf-8") == "* cell" and not copy.stat().st_mode & 0o222


def test_an_answer_may_leave_parts_out_or_set_them_to_null():
    assert _answer_problem({"summary": "s", "numbers": [{"name": "x", "value": None, "unit": None, "page": None}]}) is None
    assert _answer_problem({"decision_needed": None, "library": None, "note": "an extra key"}) is None
    assert _answer_problem([]) == "the answer must be an object"


def test_a_rerun_copies_the_previous_artifacts_read_only(tmp_path):
    env = make_env(tmp_path)
    oid = new_order(env)
    loop = TaskLoop(env.eng, env.tools, env.runs)
    old = env.runs / oid / "pages" / "a" / "x" / "chip.gds"
    old.parent.mkdir(parents=True)
    old.write_text("previous", encoding="utf-8")
    folder = tmp_path / "try-1"
    (folder / "inputs").mkdir(parents=True)
    (folder / "tools").mkdir()
    rerun = {"moved": [], "previous": {"numbers": [], "summary": "", "artifacts": [
        {"name": "die1/chip.gds", "path": "pages/a/x/chip.gds"}]}}
    inp = _Inputs(n=1, folder=folder, info={}, tools_index={}, expected={}, cases=[], rerun=rerun)
    ap = _Approach(0, folder / "approach-0")
    loop._prepare(SimpleNamespace(oid=oid), ap, inp, _Tests({}, {}))
    copied = ap.folder / "previous" / "die1" / "chip.gds"
    assert copied.read_text(encoding="utf-8") == "previous"
    assert copied.stat().st_mode & 0o222 == 0


def test_a_maker_change_to_a_ruler_goes_to_the_council_and_is_accepted_once(tmp_path, monkeypatch):
    env = make_env(tmp_path)
    oid = new_order(env)
    task, name = _ready_ruler_not_built(env)
    folder = tmp_path / "try-1"
    (folder / "inputs").mkdir(parents=True)
    mat = env.tools.materialize(oid, env.store, folder / "tools", list(task.tools))
    inp = _Inputs(n=1, folder=folder, info={}, tools_index=mat["index"], expected=mat["expected"], cases=[])
    ap = _Approach(0, folder / "approach-0")
    (ap.folder / "outputs").mkdir(parents=True)
    (ap.folder / "outputs" / "new_ruler.py").write_text("print('new')\n", encoding="utf-8")
    item = {"name": name, "file": "outputs/new_ruler.py", "description": "it counts the test block's area too"}
    ap.answer = {"summary": "s", "tools": [dict(item)]}
    job = _Job(run=SimpleNamespace(beat=lambda *a, **k: None, cancel=threading.Event(), loop_id=LOOP),
               order=env.store.get_order(oid), task=task, settings=env.settings, maker=None, checker=None)
    council = FakeCouncil(choice="accept the change")
    changes = []
    monkeypatch.setattr(env.eng, "change_ruler", lambda *a: changes.append(a) or True)
    loop = loop_for(env, Scripted(env.settings), council=council)
    loop._ruler_changes(job, inp, ap)
    assert len(council.asked) == 1 and changes
    assert "it counts the test block's area too" in council.asked[0]["question"], "the council hears what changes"
    assert ap.answer["tools"] == []
    ap.answer["tools"] = [dict(item)]
    loop._ruler_changes(job, inp, ap)
    assert len(council.asked) == 1, "the same change is not put to the council twice in one run"
    assert ap.answer["tools"] == []


def test_a_voided_approach_stays_void_after_a_decision(tmp_path):
    """Approach 0 reached a hidden test. Approach 1 then asks for a decision and is made again: only it may post."""
    env = make_env(tmp_path, approaches=2)
    oid = new_order(env)

    def maker(call):
        if call.meta["approach"] == 0:
            canary = env.store.canaries(oid)[0]
            (call.workdir / "outputs" / "stolen.txt").write_text(canary, encoding="utf-8")
            return AgentResult(ok=True, data=answer(1), text="reads the ruler", cost_usd=0.0)
        if not call.meta["decisions"]:
            asks = {**answer(1), "decision_needed": {"question": "A or B?", "options": ["A", "B"]}}
            return AgentResult(ok=True, data=asks, text="asks", cost_usd=0.0)
        return AgentResult(ok=True, data={**answer(1), "summary": "made after the decision"}, text="ok", cost_usd=0.0)

    council = FakeCouncil(choice="A", argument="A is simpler.")
    tid = claim_and_run(env, oid, loop_for(env, Scripted(env.settings, maker=maker), council=council))
    assert council.asked and env.eng.state(oid, tid).status is Status.DONE
    home = env.eng.home_page(oid, tid)
    assert env.store.latest(oid, home, f"{tid}/summary").value == "made after the decision"
    voided = [a for a in env.store.attempts(oid) if a.role == "maker" and a.approach == 0]
    assert [a.outcome for a in voided] == ["void"]


def test_nothing_is_sent_when_a_task_before_the_signature_starts_to_change(tmp_path, monkeypatch):
    """The last look before the foundry (DESIGN 5.5 T): the claim was right, but something moved since."""
    env = make_env(tmp_path)
    oid = new_order(env)
    foundry = RejectOnceFoundry()
    loop = loop_for(env, Scripted(env.settings), foundry_factory=lambda name, sim=None, seed=0: foundry)
    monkeypatch.setattr(env.eng, "holds_still", lambda o, t: False)
    tid = "foundry-accept"
    st = env.store.get_state(oid, tid)
    st.status, st.lease, st.lease_expires = Status.ACTIVE, LOOP, time.time() + 60
    env.store.save_state(st)
    loop.run(oid, tid, LOOP)
    assert foundry.bundles == []
    assert [a.outcome for a in env.store.attempts(oid) if a.role == "foundry"] == ["expired"]
    st = env.eng.state(oid, tid)
    assert st.lease is None and st.tries == 1 and st.errors == 0


# ───────────────────── reruns: the earlier result first (DESIGN §5.5 U, V, W) ─────────────────────

def run_task(env, oid, loop, tid) -> None:
    """Put this task on the loop's lease, whatever else is ready, and run it."""
    others = []
    while (got := env.eng.claim(oid, LOOP)) != tid:
        assert got is not None, f"{tid} is not ready"
        others.append(got)
    for other in others:
        env.eng.release(oid, other, LOOP, "not now")
    loop.run(oid, tid, LOOP)


def move(env, oid, tid, value) -> None:
    """The task posts another number, so what stands on it goes stale."""
    st = env.store.get_state(oid, tid)
    st.status, st.lease, st.lease_expires = Status.ACTIVE, LOOP, time.time() + 60
    env.store.save_state(st)
    env.eng.post(oid, tid, LOOP, None, {**answer(1), "numbers": [{"name": "moved", "value": value, "page": "orders"}]},
                 dict(st.inputs), None)


def rerun_env(tmp_path, keep, **hooks):
    """trace-ops and fold-weights, which stands on it, have posted; then trace-ops moved. keep: how often the dry-run
    checker finds that an earlier result still holds."""
    env = make_env(tmp_path)
    oid = new_order(env)
    backend = Scripted(env.settings, **hooks)
    backend.dry.sim["staleKeep"] = keep
    backend.dry.sim["fail"] = {}
    loop = loop_for(env, backend)
    run_task(env, oid, loop, "trace-ops")
    run_task(env, oid, loop, "fold-weights")
    assert env.eng.state(oid, "fold-weights").status is Status.DONE
    move(env, oid, "trace-ops", 5)
    assert env.eng.state(oid, "fold-weights").status is Status.READY
    return env, oid, backend, loop


def outcomes(env, oid, tid):
    return [(a.role, a.outcome) for a in env.store.attempts(oid, tid)]


def test_a_rerun_posts_the_earlier_result_again_when_it_still_passes(tmp_path):
    env, oid, backend, loop = rerun_env(tmp_path, keep=1.0)
    before = env.store.latest(oid, "orders", "fold-weights/estimate")
    run_task(env, oid, loop, "fold-weights")
    assert outcomes(env, oid, "fold-weights") == [("checker", "pass"), ("maker", "pass"), ("checker", "pass"),
                                                  ("recheck", "pass")], "no maker was called"
    st = env.eng.state(oid, "fold-weights")
    assert st.status is Status.DONE and st.result_version == 1, "nothing that stands on it moves"
    after = env.store.latest(oid, "orders", "fold-weights/estimate")
    assert (after.version, after.value) == (before.version, before.value) and after.inputs != before.inputs
    assert "fold-weights still holds: its earlier result passed its test on the numbers as they are now." in [
        e.message for e in events_of(env, oid)]
    # and again: the next rerun starts from the same result
    move(env, oid, "trace-ops", 6)
    run_task(env, oid, loop, "fold-weights")
    assert outcomes(env, oid, "fold-weights")[-1] == ("recheck", "pass")


def test_a_rerun_calls_the_maker_when_the_earlier_result_fails(tmp_path):
    env, oid, backend, loop = rerun_env(tmp_path, keep=0.0)
    old = env.store.latest(oid, "orders", "fold-weights/estimate").value
    run_task(env, oid, loop, "fold-weights")
    assert outcomes(env, oid, "fold-weights")[2:] == [("checker", "pass"), ("recheck", "fail"), ("maker", "pass")]
    prompt = backend.role_calls("maker")[-1].prompt
    assert "it failed: The dry run says that the earlier result does not hold on the moved inputs." in prompt
    st = env.eng.state(oid, "fold-weights")
    assert st.tries == 1 and st.result_version == 2, "testing the earlier result is not a failed try"
    assert env.store.latest(oid, "orders", "fold-weights/estimate").value != old
    assert not env.store.entries(oid, "tests", prefix="fold-weights/case/")


def test_a_task_reopened_by_the_council_is_made_again(tmp_path):
    env, oid, backend, loop = rerun_env(tmp_path, keep=1.0)
    env.eng.apply_decision(oid, "profile-ranges", {"question": "It does not fit.", "choice": "fold wider",
                                                   "argument": "There is room.", "reopen": ["fold-weights"]})
    run_task(env, oid, loop, "fold-weights")
    assert outcomes(env, oid, "fold-weights")[2:] == [("checker", "pass"), ("maker", "pass")]
    line = "REOPENED while profile-ranges was decided: It does not fit. fold wider There is room."
    assert line in backend.role_calls("maker")[-1].prompt and line in backend.role_calls("checker")[-1].prompt


@pytest.mark.parametrize("harm", ["changed", "gone", "no answer"])
def test_an_earlier_result_whose_files_are_not_the_posted_ones_is_not_used(tmp_path, harm):
    env, oid, backend, loop = rerun_env(tmp_path, keep=1.0)
    folder = tmp_path / "runs" / oid / "tasks" / "fold-weights"
    (made,) = folder.glob("try-*/approach-0/outputs/dryrun.json")
    if harm == "changed":
        made.write_text(made.read_text() + " ", encoding="utf-8")
    elif harm == "gone":
        made.unlink()
    else:
        (made.parent.parent / "answer.json").unlink()
    run_task(env, oid, loop, "fold-weights")
    assert outcomes(env, oid, "fold-weights")[2:] == [("checker", "pass"), ("maker", "pass")]


def test_an_earlier_result_does_not_ask_for_its_requests_again(tmp_path):
    asks = {"requests": [{"kind": "tool", "title": "A folding tool", "detail": "Missing."}],
            "journal": [{"finding": "Folding is exact.", "rerun": None}]}

    def maker(call):
        return AgentResult(ok=True, data={**answer(1), **asks}, text="ok") if call.task_id == "fold-weights" else None

    env, oid, backend, loop = rerun_env(tmp_path, keep=1.0, maker=maker)
    requests = len(env.store.entries(oid, "requests"))
    findings = len(env.store.entries(oid, "journal", author="fold-weights"))
    run_task(env, oid, loop, "fold-weights")
    assert outcomes(env, oid, "fold-weights")[-1] == ("recheck", "pass")
    assert len(env.store.entries(oid, "requests")) == requests
    assert len(env.store.entries(oid, "journal", author="fold-weights")) == findings


def test_the_checker_starts_from_its_earlier_test(tmp_path, monkeypatch):
    """The same ruler every time (DESIGN 5.5 W): the stored test with its canary, or what the rejected call left."""
    seen = []

    def checker(call):
        if call.task_id != "fold-weights":
            return None
        files = {p.relative_to(call.workdir / "tests").as_posix(): p.read_text(encoding="utf-8")
                 for p in (call.workdir / "tests").rglob("*.py") if p.name != testrun.MADE}
        seen.append({"files": files, "canary": call.meta["canary"], "told": "YOUR EARLIER TEST" in call.prompt})
        return None

    real = testrun.check_tests
    fails = []
    monkeypatch.setattr(testrun, "check_tests", lambda *a, **k: fails.pop() if fails else real(*a, **k))
    env, oid, backend, loop = rerun_env(tmp_path, keep=1.0, checker=checker)
    assert seen == [{"files": {}, "canary": seen[0]["canary"], "told": False}]
    stored = env.store.latest(oid, "tests", "fold-weights/hidden", include_hidden=True).value
    fails.append(["The test passes with nothing made, so it tests nothing."])
    run_task(env, oid, loop, "fold-weights")
    assert len(seen) == 3 and all(s["told"] and set(s["files"]) == {"open/test_open.py", "hidden/test_hidden.py"}
                                  for s in seen[1:])
    assert seen[1]["files"]["hidden/test_hidden.py"] == stored["files"]["test_hidden.py"]
    assert {s["canary"] for s in seen} == {stored["canary"]}


def test_a_checker_that_stopped_early_does_not_pass_with_its_earlier_test(tmp_path):
    stops = []

    def checker(call):
        if call.task_id == "fold-weights" and call.meta["run"]:
            stops.append(call.prompt)
            return AgentResult(ok=False, error="out of budget")
        return None

    env, oid, backend, loop = rerun_env(tmp_path, keep=1.0, checker=checker)
    run_task(env, oid, loop, "fold-weights")
    assert "You stopped before the end: out of budget" in stops[1]
    assert ("recheck", "pass") not in outcomes(env, oid, "fold-weights")
    assert env.eng.state(oid, "fold-weights").status is not Status.DONE


def test_no_rerun_of_a_ruler_change_needs_a_maker(tmp_path):
    """A changed ruler reopens a task only to be tested again with it."""
    env, oid, backend, loop = rerun_env(tmp_path, keep=1.0)
    st = env.store.get_state(oid, "fold-weights")
    st.reopened = [{"by": "x", "ruler": "check-drc", "question": "", "choice": "", "argument": ""}]
    env.store.save_state(st)
    run_task(env, oid, loop, "fold-weights")
    assert outcomes(env, oid, "fold-weights")[-1] == ("recheck", "pass")


# ───────────────────────── P5: what makers and checkers may touch (§5.5 H, R, W, Y) ─────────────────────────

SEALED_ITEM = "A sealed prompt that is long enough to be found, and no maker may read it."


def _checker_hook_dry(backend, edit=None):
    """A checker hook that runs the dry-run checker and then lets `edit` change its answer or its files."""
    def hook(call):
        result = backend.dry.run(call, None)
        return edit(call, result) if edit is not None else result
    return hook


def test_the_checker_and_the_maker_get_made_py_beside_the_tests_and_it_is_never_stored(tmp_path):
    env = make_env(tmp_path)
    oid = new_order(env)
    backend = Scripted(env.settings)
    seen = {}

    def record(role):
        def hook(call):
            seen.setdefault(role, []).append({p: (call.workdir / "tests" / p / testrun.MADE).is_file()
                                              for p in ("open", "hidden")})
            return None
        return hook

    backend.hooks["maker"], backend.hooks["checker"] = record("maker"), record("checker")
    tid = claim_and_run(env, oid, loop_for(env, backend))

    assert seen["maker"] == [{"open": True, "hidden": False}]
    assert seen["checker"][0] == {"open": True, "hidden": True}
    maker_open = try_dir(env, oid, tid, 1) / "approach-0" / "tests" / "open"
    stored = env.store.latest(oid, "tests", f"{tid}/open").value["files"]
    assert {p.relative_to(maker_open).as_posix() for p in maker_open.rglob("*") if p.is_file()} == set(stored) | {
        testrun.MADE}
    assert testrun.MADE not in stored, "made.py is the factory's, never a part of a test"


def test_a_maker_cannot_change_the_inputs_or_tools_that_its_test_reads(tmp_path, monkeypatch):
    env = make_env(tmp_path)
    oid = new_order(env)
    fast_forward(env, oid, "profile-ranges")
    spied = []
    real = testrun.run_tests

    def spy(parts, approach_dir, answer, **kwargs):
        spied.append((kwargs["base_dir"], approach_dir))
        return real(parts, approach_dir, answer, **kwargs)

    def tamper(call):
        for sub in ("inputs", "tools"):
            for p in (call.workdir / sub).rglob("*"):
                if p.is_file():
                    p.unlink()                   # they are read-only, which stops a mistake but not a maker
                    p.write_text("tampered", encoding="utf-8")
        return None

    monkeypatch.setattr(testrun, "run_tests", spy)
    tid = claim_and_run(env, oid, loop_for(env, Scripted(env.settings, maker=tamper)))
    base, approach = spied[0]
    own = try_dir(env, oid, tid, 1)
    assert base.resolve() == own.resolve(), "the test reads the factory's copy, never the maker's"
    copies = [p for sub in ("inputs", "tools") for p in (approach / sub).rglob("*") if p.is_file()]
    factory_files = [p for sub in ("inputs", "tools") for p in (base / sub).rglob("*") if p.is_file()]
    assert copies and factory_files, "the task has inputs and tools to check"
    assert any(p.read_text(encoding="utf-8") == "tampered" for p in copies), "the maker did change its copy"
    assert all(p.read_text(encoding="utf-8") != "tampered" for p in factory_files)


def test_the_jail_gets_what_the_test_needs_worked_out_once_per_job(tmp_path, monkeypatch):
    env = make_env(tmp_path)
    loop = TaskLoop(env.eng, env.tools, env.runs)
    monkeypatch.setattr(env.settings, "live", lambda: True)
    monkeypatch.setattr(machine, "sandbox_available", lambda: True)
    asked, jailed = [], []
    monkeypatch.setattr(machine, "test_needs", lambda form: asked.append(form) or ["lab-python"])
    monkeypatch.setattr(machine, "jail",
                        lambda root, hide=(), shown=None, needs=(): jailed.append(tuple(needs)) or ["sandbox"])
    needs = loop._needs(env.settings, {"model": "m"})
    assert needs == ["lab-python"]
    prefix = loop._jail(env.settings, needs)
    assert prefix(tmp_path / "a", {}) == ["sandbox"] and prefix(tmp_path / "b", {}) == ["sandbox"]
    assert asked == [{"model": "m"}], "the needs are worked out once for the job, not once per test"
    assert jailed == [("lab-python",), ("lab-python",)]


def test_every_agent_call_names_what_its_shell_may_read(tmp_path, monkeypatch):
    env = make_env(tmp_path)
    oid = new_order(env)
    monkeypatch.setattr(TaskLoop, "_needs", lambda self, settings, form: ["lab-python", "kit"])
    monkeypatch.setattr(TaskLoop, "_jail", lambda self, settings, needs: None)
    backend = Scripted(env.settings)
    claim_and_run(env, oid, loop_for(env, backend))
    assert {c.role for c in backend.calls} >= {"maker", "checker"}
    assert all(c.read_paths == ["lab-python", "kit"] for c in backend.calls), [(c.role, c.read_paths) for c in backend.calls]


def test_a_checker_must_say_what_its_test_checks(tmp_path):
    env = make_env(tmp_path, max_tries=1)
    oid = new_order(env)
    backend = Scripted(env.settings)
    backend.hooks["checker"] = _checker_hook_dry(
        backend, lambda call, result: replace(result, data={**result.data, "open_description": " "}))
    tid = claim_and_run(env, oid, loop_for(env, backend, FakeCouncil("park the order")))

    prompts_seen = [c.prompt for c in backend.role_calls("checker")]
    assert len(prompts_seen) == 2
    assert "Say in open_description and hidden_description what your test checks." in prompts_seen[1]
    assert env.store.latest(oid, "tests", f"{tid}/open") is None, "a test that says nothing is not stored"


def test_a_checker_that_leaves_its_test_as_it_was_for_a_new_decision_is_asked_again(tmp_path):
    env = make_env(tmp_path)
    oid = new_order(env)
    tid = claim_and_run(env, oid, loop_for(env, Scripted(env.settings)))
    open_files = env.store.latest(oid, "tests", f"{tid}/open").value["files"]
    hidden_files = env.store.latest(oid, "tests", f"{tid}/hidden", include_hidden=True).value["files"]
    loop = loop_for(env, Scripted(env.settings))
    job = SimpleNamespace(oid=oid, tid=tid)
    folder = tmp_path / "try"
    folder.mkdir()
    left = ("You left the test as it was. Cover what is new, or say in unchanged_because why the test already "
            "covers it.")
    data = {"open_description": "a", "hidden_description": "b"}

    def check(decisions=(), rerun=None, answer=data, open_=open_files):
        inp = _Inputs(n=2, folder=folder, info={}, tools_index={}, expected={}, cases=[], rerun=rerun,
                      decisions=list(decisions))
        return loop._test_problems(job, inp, answer, open_, hidden_files)

    new = [{"choice": "a new choice"}]
    assert check(new) == [left]
    assert check(new, answer={**data, "unchanged_because": "The decision leaves the check as it was."}) == []
    assert check(new, open_={**open_files, "extra.py": "print('{}')"}) == [], "a changed test is not left as it was"
    assert check() == [], "a moved input or a new case alone does not ask for a change"
    assert check(rerun={"reopened": [{"by": "floorplan"}]}) == [left]
    assert check(rerun={"reopened": [{"by": "x", "ruler": "check-drc"}]}) == [], "a changed ruler changes no test"


@pytest.mark.parametrize("leak", ["canary", "sealed"])
def test_an_open_file_that_holds_the_canary_or_a_sealed_item_is_refused_and_not_stored(tmp_path, monkeypatch, leak):
    env = make_env(tmp_path)
    oid = new_order(env)
    if leak == "sealed":
        monkeypatch.setattr(env.eng, "sealed_items",
                            lambda o: [{"task": "seal-tests", "name": "n", "items": [SEALED_ITEM]}])
    backend = Scripted(env.settings)
    calls = []

    def leaky(call):
        leaked = call.workdir / "tests" / "open" / "leak.py"
        leaked.unlink(missing_ok=True)          # its next call starts with what this one left: it takes the leak out
        result = backend.dry.run(call, None)
        if not calls:                            # the first call leaks
            text = call.meta["canary"] if leak == "canary" else SEALED_ITEM
            leaked.write_text(f"# {text}\n", encoding="utf-8")
        calls.append(call)
        return result

    backend.hooks["checker"] = leaky
    tid = claim_and_run(env, oid, loop_for(env, backend))
    prompt = backend.role_calls("checker")[1].prompt
    assert "leak.py in the open part holds the canary or a sealed item." in prompt
    assert "Makers read the open part, so only hidden files may." in prompt
    assert "leak.py" not in env.store.latest(oid, "tests", f"{tid}/open").value["files"]
    assert SEALED_ITEM not in json.dumps(env.store.entries(oid, "journal", prefix=f"{tid}/"), default=str)


def test_a_hidden_case_that_quotes_a_sealed_item_becomes_a_fixed_sentence(tmp_path, monkeypatch):
    env = make_env(tmp_path)
    oid = new_order(env)
    monkeypatch.setattr(env.eng, "sealed_items",
                        lambda o: [{"task": "seal-tests", "name": "n", "items": [SEALED_ITEM]}])
    loop = TaskLoop(env.eng, env.tools, env.runs)
    job = SimpleNamespace(oid=oid)
    hidden = [{"name": "test_hidden.py", "part": "hidden", "passed": False, "exit": 1, "tail": "(hidden)"}]
    quoted = contracts.TestOutcome(passed=False, case=f"Hidden test: expected {SEALED_ITEM}", details=hidden)
    assert loop._case(job, quoted) == "Hidden test: test_hidden.py failed."
    plain = contracts.TestOutcome(passed=False, case="Hidden test: the gain was 3 dB.", details=hidden)
    assert loop._case(job, plain) == plain.case
    open_part = [{**hidden[0], "part": "open"}]
    shown = contracts.TestOutcome(passed=False, case=f"open: {SEALED_ITEM}", details=open_part)
    assert loop._case(job, shown) == shown.case, "only a hidden case is withheld"


def test_the_hidden_folder_is_deleted_even_when_the_checker_raises(tmp_path):
    env = make_env(tmp_path, max_tries=1)
    oid = new_order(env)
    backend = Scripted(env.settings)

    def crash(call):
        (call.workdir / "tests" / "hidden").mkdir(parents=True, exist_ok=True)
        (call.workdir / "tests" / "hidden" / "test_hidden.py").write_text("print(1)\n", encoding="utf-8")
        (call.workdir / "sealed").mkdir(exist_ok=True)
        raise RuntimeError("the checker crashed")

    backend.hooks["checker"] = crash
    tid = claim_and_run(env, oid, loop_for(env, backend))
    folder = try_dir(env, oid, tid, 1, where="checker")
    assert not (folder / "tests" / "hidden").exists()
    assert not (folder / "sealed").exists()


def test_a_bundle_that_does_not_match_its_signature_is_never_submitted(tmp_path, monkeypatch):
    env = make_env(tmp_path, foundry_fail=0.0)
    oid = new_order(env)
    fast_forward(env, oid, "finish-gdsii")
    original = TaskLoop._build_bundle

    def changed_after_signing(self, job, bundle):
        signatures = original(self, job, bundle)
        for p in (bundle / "finish-gdsii").rglob("*"):
            if p.is_file():
                p.write_text("changed after the signature", encoding="utf-8")
        return signatures

    monkeypatch.setattr(TaskLoop, "_build_bundle", changed_after_signing)
    foundry = RejectOnceFoundry()
    loop = loop_for(env, Scripted(env.settings), foundry_factory=lambda name, sim=None, seed=0: foundry)
    assert drive(env, oid, loop, lambda: any(a.role == "foundry" for a in env.store.attempts(oid)))
    assert foundry.bundles == [], "nothing is sent to the foundry"
    (attempt,) = [a for a in env.store.attempts(oid) if a.role == "foundry"]
    assert attempt.outcome == "fail"
    assert attempt.summary.endswith(" does not match the signed checksum.")


def test_a_test_that_breaks_is_repaired_by_its_checker_and_the_maker_is_not_called_again(tmp_path, monkeypatch):
    env = make_env(tmp_path)
    oid = new_order(env)
    real = testrun.run_tests
    broke = []

    def break_once(parts, approach_dir, answer, **kwargs):
        if not broke:
            broke.append(True)
            return contracts.TestOutcome(passed=False, fault="test_open.py ended without its last line.")
        return real(parts, approach_dir, answer, **kwargs)

    monkeypatch.setattr(testrun, "run_tests", break_once)
    backend = Scripted(env.settings)
    tid = claim_and_run(env, oid, loop_for(env, backend))

    assert len(backend.role_calls("maker")) == 1
    assert len(backend.role_calls("checker")) == 2
    assert "test_open.py ended without its last line." in backend.role_calls("checker")[1].prompt
    assert all("ended without its last line" not in c.prompt for c in backend.role_calls("maker"))
    assert env.eng.state(oid, tid).result_version == 1, "the task posts"
    assert env.eng.state(oid, tid).tries == 1, "a repair is not a failed try"
    assert env.store.entries(oid, "tests", prefix=f"{tid}/case/") == []


def test_a_test_that_breaks_every_time_fails_the_try_as_a_finding(tmp_path, monkeypatch):
    env = make_env(tmp_path, max_tries=1)
    oid = new_order(env)

    broke = []

    def always_breaks(parts, approach_dir, answer, **kwargs):
        broke.append(True)
        if len(broke) > 8:                       # without the rule this would never end: the count below fails instead
            return contracts.TestOutcome(passed=True)
        return contracts.TestOutcome(passed=False, fault="test_open.py ended without its last line.")

    monkeypatch.setattr(testrun, "run_tests", always_breaks)
    backend = Scripted(env.settings)
    tid = claim_and_run(env, oid, loop_for(env, backend, FakeCouncil("park the order")))

    finding = [e.value for e in env.store.entries(oid, "journal", prefix=f"{tid}/")
               if e.value.get("text") == CHECKER_CASE]
    assert finding and finding[0]["kind"] == "finding"
    assert env.store.entries(oid, "tests", prefix=f"{tid}/case/") == []
    assert len(backend.role_calls("checker")) == 2, "one repair, then the finding"
