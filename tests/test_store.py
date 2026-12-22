"""Tests for factory/store.py (DESIGN.md §3.2). No network, no model calls."""
import threading

import pytest

from factory.contracts import Attempt, Event, OrderStatus, Status, Step, TaskDef, TaskState
from factory.store import Store


def make_task(tid: str, **kw) -> TaskDef:
    base = dict(id=tid, name=f"Task {tid}", stage="s", lane="l", flow=(0, 1), kind="make")
    base.update(kw)
    return TaskDef(**base)


@pytest.fixture
def store(tmp_path):
    s = Store(tmp_path / "sub" / "factory.sqlite")
    yield s
    s.close()


def new_order(store, oid="o1", tasks=None):
    tasks = tasks if tasks is not None else [make_task("a"), make_task("b", needs=("a",))]
    store.create_order(oid, "Order one", {"spec": 1}, {"pool_size": 3}, tasks)
    return oid


# ───────────────────────── orders ─────────────────────────

def test_order_create_get_update(store):
    new_order(store)
    o = store.get_order("o1")
    assert o["id"] == "o1"
    assert o["name"] == "Order one"
    assert o["status"] == OrderStatus.RUNNING.value
    assert o["form"] == {"spec": 1}
    assert o["settings"] == {"pool_size": 3}
    assert o["finished_at"] is None
    assert store.get_order("missing") is None

    store.update_order("o1", status="paused", note="waiting", settings={"pool_size": 5})
    store.update_order("o1", finished_at=123.5)
    o = store.get_order("o1")
    assert (o["status"], o["note"], o["settings"], o["finished_at"]) == ("paused", "waiting", {"pool_size": 5}, 123.5)

    store.update_order("o1", name="Renamed", form={"spec": 2})     # a person changes the order (DESIGN 5.5 D)
    o = store.get_order("o1")
    assert (o["name"], o["form"]) == ("Renamed", {"spec": 2})
    with pytest.raises(ValueError):
        store.update_order("o1", id="nope")
    with pytest.raises(KeyError):
        store.update_order("missing", note="x")


def test_list_orders_newest_first_and_next_number(store):
    assert store.next_order_number() == 1
    new_order(store, "first")
    new_order(store, "second")
    new_order(store, "third")
    assert [o["id"] for o in store.list_orders()] == ["third", "second", "first"]
    assert store.next_order_number() == 4


def test_duplicate_order_rolls_back(store):
    new_order(store, "dup", tasks=[make_task("a")])
    with pytest.raises(Exception):
        new_order(store, "dup", tasks=[make_task("x"), make_task("y")])
    assert [t.id for t in store.order_tasks("dup")] == ["a"]


# ───────────────────────── order tasks ─────────────────────────

def test_order_tasks_in_seq_order_and_add_dynamic(store):
    tasks = [make_task("c"), make_task("a", needs=("c",)), make_task("b", uses=("a",), flow=(2, 3))]
    new_order(store, tasks=tasks)
    got = store.order_tasks("o1")
    assert [t.id for t in got] == ["c", "a", "b"]
    assert got[1].needs == ("c",)
    assert got[2].uses == ("a",)
    assert got[2].flow == (2, 3)
    assert all(t.dynamic is False for t in got)

    store.add_order_task("o1", make_task("lab-1", kind="lab", dynamic=True))
    store.add_order_task("o1", make_task("lab-2", kind="lab", dynamic=True))
    got = store.order_tasks("o1")
    assert [t.id for t in got] == ["c", "a", "b", "lab-1", "lab-2"]
    assert got[3].dynamic is True
    assert isinstance(got[3], TaskDef)


# ───────────────────────── task states ─────────────────────────

def test_state_round_trip_keeps_enums(store):
    new_order(store)
    st = TaskState(order_id="o1", task_id="a", status=Status.ACTIVE, step=Step.MAKE, tries=2,
                   progress=0.4, lease="loop-3", lease_expires=1000.0, inputs={"x": 2},
                   extra_uses=["lab-1"], note="making it")
    store.save_state(st)
    got = store.get_state("o1", "a")
    assert got.status is Status.ACTIVE
    assert got.step is Step.MAKE
    assert got.tries == 2
    assert got.progress == 0.4
    assert got.inputs == {"x": 2}
    assert got.extra_uses == ["lab-1"]
    assert got.updated_at > 0

    store.save_state(TaskState(order_id="o1", task_id="b"))
    states = store.list_states("o1")
    assert [s.task_id for s in states] == ["a", "b"]
    assert states[1].status is Status.BLOCKED
    assert states[1].step is Step.LOCKED

    with pytest.raises(KeyError):
        store.get_state("o1", "nope")


# ───────────────────────── entries (pages) ─────────────────────────

def test_put_entry_versions(store):
    new_order(store)
    e1, new1 = store.put_entry("o1", "orders", "a/tokens", 10, author="a", rung="model", unit="tok/s")
    assert new1 is True and e1.version == 1 and e1.value == 10

    same, new2 = store.put_entry("o1", "orders", "a/tokens", 10, author="a", rung="model", unit="tok/s")
    assert new2 is False
    assert same.version == 1
    assert len(store.history("o1", "orders", "a/tokens")) == 1

    e2, new3 = store.put_entry("o1", "orders", "a/tokens", 12, author="a", inputs=[{"page": "orders", "key": "x", "version": 1}])
    assert new3 is True and e2.version == 2
    assert e2.inputs == [{"page": "orders", "key": "x", "version": 1}]

    hist = store.history("o1", "orders", "a/tokens")
    assert [h.version for h in hist] == [1, 2]
    assert [h.value for h in hist] == [10, 12]
    assert store.latest("o1", "orders", "a/tokens").version == 2
    assert store.latest("o1", "orders", "none") is None


def test_same_value_at_a_higher_rung_is_a_new_version(store):
    new_order(store)
    store.put_entry("o1", "orders", "a/gain", 4.2, author="a", rung="model", unit="dB")
    proven, wrote = store.put_entry("o1", "orders", "a/gain", 4.2, author="a", rung="spice", unit="dB")
    assert wrote is True
    assert proven.version == 2 and proven.rung == "spice"
    latest = store.latest("o1", "orders", "a/gain")
    assert (latest.version, latest.value, latest.rung) == (2, 4.2, "spice")
    assert [h.rung for h in store.history("o1", "orders", "a/gain")] == ["model", "spice"]

    _, again = store.put_entry("o1", "orders", "a/gain", 4.2, author="a", rung="spice", unit="dB")
    assert again is False


def test_same_value_with_a_new_unit_is_a_new_version(store):
    new_order(store)
    store.put_entry("o1", "orders", "a/power", 3, author="a", rung="spice", unit="mW")
    relabelled, wrote = store.put_entry("o1", "orders", "a/power", 3, author="a", rung="spice", unit="uW")
    assert wrote is True and relabelled.version == 2 and relabelled.unit == "uW"
    assert store.latest("o1", "orders", "a/power").unit == "uW"


def test_rung_and_unit_none_are_compared_as_values(store):
    new_order(store)
    store.put_entry("o1", "orders", "a/n", 1, author="a")
    _, same = store.put_entry("o1", "orders", "a/n", 1, author="a")
    assert same is False
    _, rung_added = store.put_entry("o1", "orders", "a/n", 1, author="a", rung="model")
    assert rung_added is True


def test_latest_and_history_hide_hidden_entries_by_default(store):
    new_order(store)
    store.put_entry("o1", "tests", "a/case", "public", author="checker")
    store.put_entry("o1", "tests", "a/case", "secret-v2", author="checker", hidden=True)
    store.put_entry("o1", "tests", "b/case", "secret", author="checker", hidden=True)

    # newest version of a/case is hidden: the default latest() sees nothing, not the older public one
    assert store.latest("o1", "tests", "a/case") is None
    assert store.latest("o1", "tests", "a/case", include_hidden=False) is None
    assert store.latest("o1", "tests", "b/case") is None
    assert store.latest("o1", "tests", "a/case", include_hidden=True).value == "secret-v2"
    assert store.latest("o1", "tests", "b/case", include_hidden=True).hidden is True

    assert [h.value for h in store.history("o1", "tests", "a/case")] == ["public"]
    assert [h.value for h in store.history("o1", "tests", "a/case", include_hidden=True)] == [
        "public", "secret-v2"]
    assert store.history("o1", "tests", "b/case") == []
    assert [h.version for h in store.history("o1", "tests", "b/case", include_hidden=True)] == [1]


def test_latest_visible_when_newest_is_visible_even_if_older_is_hidden(store):
    new_order(store)
    store.put_entry("o1", "tests", "a/case", "secret", author="checker", hidden=True)
    store.put_entry("o1", "tests", "a/case", "open", author="checker")
    assert store.latest("o1", "tests", "a/case").value == "open"
    assert [h.value for h in store.history("o1", "tests", "a/case")] == ["open"]


def test_hidden_version_still_counts_for_numbering(store):
    new_order(store)
    store.put_entry("o1", "tests", "a/case", "secret", author="checker", hidden=True)
    v2, wrote = store.put_entry("o1", "tests", "a/case", "open", author="checker")
    assert wrote is True and v2.version == 2


def test_put_entry_value_comparison_is_canonical(store):
    new_order(store)
    store.put_entry("o1", "journal", "k", {"b": 1, "a": [1, 2]}, author="a")
    _, changed = store.put_entry("o1", "journal", "k", {"a": [1, 2], "b": 1}, author="a")
    assert changed is False


def test_hidden_entries_excluded_unless_asked(store):
    new_order(store)
    store.put_entry("o1", "tests", "a/open", "visible", author="checker")
    store.put_entry("o1", "tests", "a/hidden", "secret", author="checker", hidden=True)
    keys = [e.key for e in store.entries("o1", "tests")]
    assert keys == ["a/open"]
    all_keys = [e.key for e in store.entries("o1", "tests", include_hidden=True)]
    assert all_keys == ["a/hidden", "a/open"]
    hidden = store.entries("o1", "tests", include_hidden=True)[0]
    assert hidden.hidden is True and hidden.value == "secret"


def test_prefix_with_underscore_and_percent_is_literal(store):
    new_order(store)
    store.put_entry("o1", "orders", "my_task/x", 1, author="my_task")
    store.put_entry("o1", "orders", "myXtask/x", 2, author="myXtask")
    store.put_entry("o1", "orders", "my%/y", 3, author="my")
    store.put_entry("o1", "orders", "myZ/y", 4, author="my")

    assert [e.key for e in store.entries("o1", "orders", prefix="my_")] == ["my_task/x"]
    assert [e.key for e in store.entries("o1", "orders", prefix="my%")] == ["my%/y"]
    # plain prefix "my" matches all four; ordered by key (ASCII: % < X < Z < _)
    assert [e.key for e in store.entries("o1", "orders", prefix="my")] == [
        "my%/y", "myXtask/x", "myZ/y", "my_task/x"]


def test_author_filter(store):
    new_order(store)
    store.put_entry("o1", "orders", "a/one", 1, author="a")
    store.put_entry("o1", "orders", "b/one", 2, author="b")
    got = store.entries("o1", "orders", author="b")
    assert [(e.key, e.author) for e in got] == [("b/one", "b")]


def test_latest_only_false_returns_all_versions(store):
    new_order(store)
    store.put_entry("o1", "library", "blk", "v1", author="a")
    store.put_entry("o1", "library", "blk", "v2", author="a")
    store.put_entry("o1", "library", "other", "x", author="a")

    latest = store.entries("o1", "library")
    assert [(e.key, e.version) for e in latest] == [("blk", 2), ("other", 1)]

    every = store.entries("o1", "library", latest_only=False)
    assert [(e.key, e.version, e.value) for e in every] == [
        ("blk", 1, "v1"), ("blk", 2, "v2"), ("other", 1, "x")]


# ───────────────────────── attempts ─────────────────────────

def test_attempts_start_finish(store):
    new_order(store)
    a1 = store.start_attempt(Attempt(order_id="o1", task_id="a", try_n=1, approach=0, role="maker", workdir="/w/1"))
    a2 = store.start_attempt(Attempt(order_id="o1", task_id="a", try_n=2, approach=0, role="maker", workdir="/w/2"))
    b1 = store.start_attempt(Attempt(order_id="o1", task_id="b", try_n=1, approach=0, role="checker", workdir="/w/3"))

    store.finish_attempt(a1, "fail", 0.75, "missed the band")
    got = store.get_attempt(a1)
    assert got.outcome == "fail"
    assert got.cost_usd == 0.75
    assert got.summary == "missed the band"
    assert got.ended_at is not None and got.ended_at >= got.started_at
    assert got.id == a1

    assert store.get_attempt(a2).outcome == "running"
    assert store.get_attempt(a2).ended_at is None
    assert store.get_attempt(9999) is None

    assert [a.id for a in store.attempts("o1", "a")] == [a1, a2]
    assert [a.id for a in store.attempts("o1")] == [a1, a2, b1]
    with pytest.raises(KeyError):
        store.finish_attempt(9999, "pass", 0, "")


# ───────────────────────── events ─────────────────────────

def test_events_after_id_and_limit(store):
    new_order(store)
    ids = [store.add_event(Event(order_id="o1", kind="claim", message=f"step {i}", task_id="a",
                                 loop="loop-1", data={"i": i})) for i in range(5)]
    assert ids == sorted(ids) and len(set(ids)) == 5
    assert store.last_event_id("o1") == ids[-1]
    assert store.last_event_id("nothing") == 0

    all_ev = store.events("o1")
    assert [e.message for e in all_ev] == [f"step {i}" for i in range(5)]
    assert all_ev[0].data == {"i": 0} and all_ev[0].loop == "loop-1"

    after = store.events("o1", after_id=ids[1])
    assert [e.id for e in after] == ids[2:]

    limited = store.events("o1", after_id=ids[0], limit=2)
    assert [e.id for e in limited] == ids[1:3]

    store.add_event(Event(order_id="other", kind="order", message="elsewhere"))
    assert all(e.order_id == "o1" for e in store.events("o1"))


# ───────────────────────── council ─────────────────────────

def test_council_records(store):
    new_order(store)
    store.add_council("o1", "a", {"choice": "more budget", "argument": "close"})
    store.add_council("o1", "b", {"choice": "park the order", "argument": "no path"})
    store.add_council("o1", "a", {"choice": "the fallback", "argument": "try again"})

    everything = store.council("o1")
    assert [r["task_id"] for r in everything] == ["a", "b", "a"]
    assert everything[0]["choice"] == "more budget"
    assert all({"id", "task_id", "created_at"} <= set(r) for r in everything)

    only_a = store.council("o1", "a")
    assert [r["choice"] for r in only_a] == ["more budget", "the fallback"]
    assert store.council("o1", "zzz") == []


# ───────────────────────── settings ─────────────────────────

def test_settings(store):
    assert store.get_settings() is None
    store.put_settings({"pool_size": 10, "autostart": True})
    assert store.get_settings() == {"pool_size": 10, "autostart": True}
    store.put_settings({"pool_size": 4})
    assert store.get_settings() == {"pool_size": 4}


# ───────────────────────── transactions ─────────────────────────

def test_transaction_that_raises_rolls_back_both_writes(store):
    new_order(store)
    with pytest.raises(RuntimeError):
        with store.transaction():
            store.put_entry("o1", "orders", "a/x", 1, author="a")
            store.update_order("o1", note="should vanish")
            raise RuntimeError("boom")
    assert store.latest("o1", "orders", "a/x") is None
    assert store.get_order("o1")["note"] == ""


def test_transaction_commits_on_success(store):
    new_order(store)
    with store.transaction():
        store.put_entry("o1", "orders", "a/x", 1, author="a")
        store.update_order("o1", note="kept")
    assert store.latest("o1", "orders", "a/x").value == 1
    assert store.get_order("o1")["note"] == "kept"


def test_nested_transactions_compose(store):
    new_order(store)
    with store.transaction():
        store.put_entry("o1", "orders", "a/outer", 1, author="a")
        with store.transaction():
            store.put_entry("o1", "orders", "a/inner", 2, author="a")
        store.put_entry("o1", "orders", "a/outer2", 3, author="a")
    assert store.latest("o1", "orders", "a/outer").value == 1
    assert store.latest("o1", "orders", "a/inner").value == 2
    assert store.latest("o1", "orders", "a/outer2").value == 3


def test_failing_nested_write_leaves_outer_work_and_only_its_own_undone(store):
    new_order(store)
    with store.transaction():
        store.put_entry("o1", "orders", "a/outer", 1, author="a")
        with pytest.raises(ValueError):
            with store.transaction():
                store.put_entry("o1", "orders", "a/inner", 2, author="a")
                raise ValueError("inner failed")
        store.put_entry("o1", "orders", "a/after", 3, author="a")
    assert store.latest("o1", "orders", "a/outer").value == 1
    assert store.latest("o1", "orders", "a/inner") is None
    assert store.latest("o1", "orders", "a/after").value == 3


def test_public_write_is_atomic_when_called_inside_outer_transaction(store):
    new_order(store)
    with pytest.raises(TypeError):
        with store.transaction():
            store.put_entry("o1", "orders", "a/x", 1, author="a")
            # not JSON-serialisable: the whole inner write must fail cleanly
            store.put_entry("o1", "orders", "a/y", object(), author="a")
    assert store.latest("o1", "orders", "a/x") is None


# ───────────────────────── threads ─────────────────────────

def test_eight_threads_writing_concurrently(store):
    new_order(store)
    errors = []

    def writer(t: int):
        try:
            for i in range(50):
                store.put_entry("o1", "orders", f"t{t}/n{i}", i, author=f"t{t}")
                store.put_entry("o1", "journal", "shared", f"{t}-{i}", author=f"t{t}")
        except Exception as exc:  # noqa: BLE001 - collected and asserted below
            errors.append(exc)

    threads = [threading.Thread(target=writer, args=(t,)) for t in range(8)]
    for th in threads:
        th.start()
    for th in threads:
        th.join()
    assert errors == []

    per_key = store.entries("o1", "orders", latest_only=False)
    assert len(per_key) == 8 * 50
    assert all(e.version == 1 for e in per_key)

    shared = store.history("o1", "journal", "shared")
    assert [h.version for h in shared] == list(range(1, 8 * 50 + 1))
    assert len({h.value for h in shared}) == 8 * 50


# ───────────────────────── memory database ─────────────────────────

def test_memory_database_works():
    s = Store(":memory:")
    try:
        s.create_order("m1", "mem", {}, {}, [make_task("a")])
        s.put_entry("m1", "orders", "a/x", 7, author="a")
        assert s.latest("m1", "orders", "a/x").value == 7
        assert [t.id for t in s.order_tasks("m1")] == ["a"]
    finally:
        s.close()


# ───────────────────────── spend and errors on task states (DESIGN §5.4) ─────────────────────────

def test_spend_and_errors_round_trip(store):
    new_order(store)
    store.save_state(TaskState(order_id="o1", task_id="a", spent_usd=0.25, spent_total_usd=1.5, errors=2))
    got = store.get_state("o1", "a")
    assert (got.spent_usd, got.spent_total_usd, got.errors) == (0.25, 1.5, 2)


def test_state_saved_without_the_new_fields_loads_with_defaults(store):
    import json
    new_order(store)
    old = TaskState(order_id="o1", task_id="a").to_dict()
    for k in ("spent_total_usd", "errors"):
        old.pop(k)
    with store.transaction():
        store._conn.execute("INSERT OR REPLACE INTO task_states (order_id, task_id, state) VALUES (?, ?, ?)",
                            ("o1", "a", json.dumps(old)))
    got = store.get_state("o1", "a")
    assert got.spent_total_usd == 0.0 and got.errors == 0


def test_the_same_value_on_newer_inputs_keeps_its_version_and_moves_its_provenance(store):
    one = [{"page": "orders", "key": "a/x", "version": 1}]
    two = [{"page": "orders", "key": "a/x", "version": 2}]
    store.put_entry("order-1", "orders", "b/y", 5, author="b", inputs=one)
    entry, new = store.put_entry("order-1", "orders", "b/y", 5, author="b", inputs=two)
    assert new is False and entry.version == 1 and entry.inputs == two
    assert store.latest("order-1", "orders", "b/y").inputs == two
    store.put_entry("order-1", "orders", "b/y", 5, author="b")          # a writer that names no inputs changes nothing
    assert store.latest("order-1", "orders", "b/y").inputs == two


def test_canaries_lists_every_hidden_tests_marker_once(store):
    for value in ({"canary": "A", "files": {}}, {"canary": "B"}, {"canary": "A", "files": {"x": 1}}, {"items": [1]}):
        store.put_entry("order-1", "tests", "t/hidden", value, author="t", hidden=True)
    store.put_entry("order-1", "tests", "t/open", {"canary": "shown"}, author="t")
    store.put_entry("order-2", "tests", "t/hidden", {"canary": "C"}, author="t", hidden=True)
    assert sorted(store.canaries("order-1")) == ["A", "B"]


def test_events_can_give_the_newest_ones_oldest_first(store):
    for oid in ("order-1", "order-2"):
        store.create_order(oid, oid, {}, {}, [])
    for i in range(12):
        for oid, word in (("order-1", "one"), ("order-2", "two")):
            store.add_event(Event(order_id=oid, ts=float(i), kind="log", message=f"{word} {i}"))
    said = [e.message for e in store.events("order-1", limit=3, newest=True)]
    assert said == ["one 9", "one 10", "one 11"]
    assert [e.message for e in store.events("order-1", limit=2)] == ["one 0", "one 1"]
    last = store.events("order-1", limit=1, newest=True)[0].id
    assert store.events("order-1", after_id=last, newest=True) == []
