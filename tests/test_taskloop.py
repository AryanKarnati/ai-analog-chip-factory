"""Tests for factory/taskloop.py (DESIGN.md §5, §5.0, §5.1, §5.3). Dry-run backends only: no model call, no network."""
from __future__ import annotations

import json
import re
import threading
import time
from types import SimpleNamespace

import pytest

from factory.backends.dryrun import DryRunBackend
from factory.blueprint import Blueprint
from factory.contracts import AgentResult, Settings, Status
from factory.engine import Engine
from factory.store import Store
from factory.taskloop import BREACH, CAP_CASE, CHECKER_CASE, P8_BREACH, TaskLoop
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
    tools = ToolRegistry(bp)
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

def test_outside_task_is_accepted_by_the_dryrun_foundry(tmp_path):
    env = make_env(tmp_path, foundry_fail=0.0)
    oid = new_order(env)
    loop = loop_for(env, Scripted(env.settings))
    assert drive(env, oid, loop, lambda: env.eng.state(oid, "foundry-accept").status is Status.DONE)

    bundle = env.runs / oid / "tasks" / "foundry-accept" / "bundle-1"
    manifest = json.loads((bundle / "manifest.json").read_text(encoding="utf-8"))
    assert "signature.json" in manifest
    assert all((bundle / rel).is_file() for rel in manifest)
    assert (bundle / "signature.json").is_file()
    assert any(e.kind == "foundry" and "accepted" in e.message for e in events_of(env, oid))
    assert any(a.role == "foundry" and a.outcome == "pass" for a in env.store.attempts(oid))


class RejectingFoundry:
    name = "reject-once"

    def submit(self, order_id, bundle_dir, attempt=1):
        return {"status": "rejected", "report": "The seal ring is open."}


def test_rejected_bundle_reopens_finish_gdsii_with_the_report(tmp_path):
    env = make_env(tmp_path, foundry_fail=0.0)
    oid = new_order(env)
    loop = loop_for(env, Scripted(env.settings), foundry_factory=lambda name, sim=None, seed=0: RejectingFoundry())
    assert drive(env, oid, loop, lambda: any(
        e.kind == "foundry" and "rejected" in e.message for e in events_of(env, oid)))

    assert env.store.latest(oid, "tests", "finish-gdsii/case/1").value["case"] == "The seal ring is open."
    assert env.eng.state(oid, "finish-gdsii").stale is True
    assert env.eng.state(oid, "sign-tapeout").stale is True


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
    (_bad_answer(numbers=[{"value": 1}]), "has no name"),
    (_bad_answer(numbers=[{"name": "dryrun_ok"}]), "has no value"),
    (_bad_answer(numbers=[{"name": "dryrun_ok", "value": 1, "page": 3}]), "page that is not text"),
    (_bad_answer(artifacts="outputs/x.txt"), "artifacts must be a list"),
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
