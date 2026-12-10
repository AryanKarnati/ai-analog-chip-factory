"""Tests for factory/server.py (DESIGN.md §8.2). Uses TestClient with start_loops=False. No model calls."""
import json

import pytest
from fastapi.testclient import TestClient

from factory.contracts import Attempt, Settings
from factory.server import create_app


@pytest.fixture
def app(runs_dir):
    return create_app(runs_dir, start_loops=False)


@pytest.fixture
def client(app):
    with TestClient(app) as c:
        yield c


@pytest.fixture
def oid(client):
    r = client.post("/api/orders", json={"preset": "pilot", "name": "Test order"})
    assert r.status_code == 200, r.text
    return r.json()["id"]


def test_health_has_programs_and_pdks(client):
    body = client.get("/api/health").json()
    assert body["ok"] is True
    assert "programs" in body and "pdks" in body


def test_place_order_list_and_get(client, oid):
    assert oid == "order-1"
    listed = client.get("/api/orders").json()
    assert [o["id"] for o in listed] == [oid]
    assert listed[0]["tasks"] == 65
    assert listed[0]["counts"]["ready"] == 7

    detail = client.get(f"/api/orders/{oid}").json()
    assert detail["status"] == "running"
    assert detail["form"]["preset"] == "pilot"
    assert detail["form"]["process_candidates"] == ["IHP SG13G2 (open PDK)"]
    assert detail["settings"]["p5_ok"] is True


def test_bad_preset_is_refused(client):
    r = client.post("/api/orders", json={"preset": "nope"})
    assert r.status_code == 400
    assert "nope" in r.json()["detail"]


def test_snapshot_shape(client, oid):
    snap = client.get(f"/api/orders/{oid}/snapshot").json()
    assert len(snap["tasks"]) == 65
    assert len(snap["ready"]) == 7
    assert snap["counts"]["ready"] == 7
    for key in ("order", "counts", "tasks", "ready", "leases", "waiting", "events", "last_event",
                "spent_usd", "p5_ok", "finished", "running"):
        assert key in snap
    assert snap["events"], "placing an order logs events"
    later = client.get(f"/api/orders/{oid}/snapshot", params={"after": snap["last_event"]}).json()
    assert later["events"] == []


def test_spec_and_task_list(client, oid):
    spec = client.get(f"/api/orders/{oid}/spec").json()
    assert len(spec["tasks"]) == 65
    assert all("state" in t for t in spec["tasks"])
    rows = client.get(f"/api/orders/{oid}/tasks").json()
    assert len(rows) == 65
    assert {"def", "state"} <= set(rows[0])


def test_task_detail(client, oid):
    d = client.get(f"/api/orders/{oid}/tasks/trace-ops").json()
    assert d["def"]["id"] == "trace-ops"
    assert d["state"]["status"] == "ready"
    assert d["attempts"] == []
    assert d["entries"] == []
    assert d["tests"] == []
    assert d["journal"] == []
    assert d["council"] == []
    assert d["inputs"] == {}


def test_unknown_order_and_task_are_404_with_sentences(client, oid):
    r = client.get("/api/orders/order-99")
    assert r.status_code == 404 and "order-99" in r.json()["detail"]
    r = client.get(f"/api/orders/{oid}/tasks/not-a-task")
    assert r.status_code == 404 and "not-a-task" in r.json()["detail"]
    r = client.get(f"/api/orders/{oid}/pages/nowhere")
    assert r.status_code == 404


def test_pages(client, oid):
    tools = client.get(f"/api/orders/{oid}/pages/tools").json()
    assert len(tools) == 40
    reqs = client.get(f"/api/orders/{oid}/pages/requests").json()
    keys = [e["key"] for e in reqs]
    assert keys and all(k.startswith("Q-") for k in keys)
    assert client.get(f"/api/orders/{oid}/pages/tools", params={"prefix": "run-"}).json()
    assert client.get(f"/api/orders/{oid}/pages/requests/history", params={"key": "Q-01"}).json()[0]["version"] == 1


def test_hidden_entries_are_never_returned_on_pages(app, client, oid):
    store = app.state.store
    store.put_entry(oid, "tests", "trace-ops/hidden", {"secret": 4242}, author="checker", hidden=True)
    store.put_entry(oid, "tests", "trace-ops/open", {"description": "open part"}, author="checker")

    pages = client.get(f"/api/orders/{oid}/pages/tests").text
    assert "4242" not in pages and "secret" not in pages
    assert "trace-ops/open" in pages
    assert "trace-ops/hidden" not in pages

    hist = client.get(f"/api/orders/{oid}/pages/tests/history", params={"key": "trace-ops/hidden"})
    assert hist.status_code == 200 and "4242" not in hist.text and hist.json() == []

    detail = client.get(f"/api/orders/{oid}/tasks/trace-ops")
    assert "4242" not in detail.text and "secret" not in detail.text
    sealed = [e for e in detail.json()["tests"] if e["key"] == "trace-ops/hidden"]
    assert sealed and sealed[0]["value"] == {"sealed": True}


def test_sign_refused_with_a_sentence(client, oid):
    r = client.post(f"/api/orders/{oid}/sign/trace-ops", json={"signer": "Ana"})
    assert r.status_code == 409
    assert "not a person task" in r.json()["detail"]

    r = client.post(f"/api/orders/{oid}/sign/sign-tapeout", json={"signer": "Ana"})
    assert r.status_code == 409
    assert "not waiting for a signature" in r.json()["detail"]

    assert client.post(f"/api/orders/{oid}/sign/no-such-task", json={}).status_code == 404


def test_foundry_with_nothing_waiting(client, oid):
    r = client.post(f"/api/orders/{oid}/foundry", json={"accepted": True, "report": "ok"})
    assert r.status_code == 409
    assert r.json()["detail"] == "Nothing is waiting for the foundry."


def test_start_pause_resume(client, oid):
    assert client.post(f"/api/orders/{oid}/pause").json()["status"] == "paused"
    assert client.post(f"/api/orders/{oid}/pause").json()["status"] == "paused"   # idempotent
    assert client.post(f"/api/orders/{oid}/start").json()["status"] == "running"
    assert client.post(f"/api/orders/{oid}/start").json()["status"] == "running"  # idempotent
    assert client.post(f"/api/orders/{oid}/pause").json()["status"] == "paused"
    assert client.post(f"/api/orders/{oid}/resume").json()["status"] == "running"
    for action in ("start", "pause", "resume"):
        r = client.post(f"/api/orders/order-99/{action}")
        assert r.status_code == 404


def test_settings_get_put_and_presets(client, app):
    s = client.get("/api/settings").json()
    assert s["pool_size"] == 10 and s["p5_ok"] is True

    r = client.put("/api/settings", json={"pool_size": 3, "maker": {"type": "dryrun", "family": "fam-a"},
                                          "checker": {"type": "dryrun", "family": "fam-a"}})
    assert r.status_code == 200
    body = r.json()
    assert "note" in body and "orders placed from now on" in body["note"]
    assert body["pool_size"] == 3
    assert body["p5_ok"] is False            # same family for maker and checker
    assert app.state.engine.settings.pool_size == 3
    assert app.state.pool._size == 3

    assert client.put("/api/settings", json={"pool_size": 0}).status_code == 422

    live = client.post("/api/settings/preset/live").json()
    assert live["pool_size"] == 3 and live["maker"]["type"] == "claude-code"
    dry = client.post("/api/settings/preset/dryrun").json()
    assert dry["pool_size"] == Settings().pool_size and dry["maker"]["type"] == "dryrun"
    assert client.post("/api/settings/preset/moon").status_code == 404


def test_task_transcript_is_readable(app, client, oid, runs_dir):
    folder = runs_dir / oid / "tasks" / "trace-ops" / "try-1"
    folder.mkdir(parents=True)
    lines = [
        {"type": "assistant", "message": {"content": [{"type": "text", "text": "Tracing the model."}]}},
        {"type": "assistant", "message": {"content": [{"type": "tool_use", "name": "trace-model",
                                                         "input": {"model": "tiny"}}]}},
        {"type": "user", "message": {"content": [{"type": "tool_result", "content": "12 ops"}]}},
        {"type": "result", "is_error": False, "result": "Traced 12 ops."},
    ]
    (folder / "transcript.jsonl").write_text("\n".join(json.dumps(x) for x in lines) + "\n")
    aid = app.state.store.start_attempt(Attempt(order_id=oid, task_id="trace-ops", try_n=1, approach=0,
                                                role="maker", workdir=str(folder)))
    r = client.get(f"/api/orders/{oid}/attempts/{aid}/transcript", params={"tail": 200})
    assert r.status_code == 200
    assert r.headers["content-type"].startswith("text/plain")
    assert "Tracing the model." in r.text
    assert "tool: trace-model" in r.text
    assert "12 ops" in r.text
    assert "result (done): Traced 12 ops." in r.text

    empty = app.state.store.start_attempt(Attempt(order_id=oid, task_id="trace-ops", try_n=2, approach=0,
                                                  role="maker", workdir=str(runs_dir / "nowhere")))
    assert client.get(f"/api/orders/{oid}/attempts/{empty}/transcript").status_code == 404
    assert client.get(f"/api/orders/{oid}/attempts/99999/transcript").status_code == 404


def test_files_route_serves_only_the_pages_folder(client, oid, runs_dir):
    pages = runs_dir / oid / "pages" / "trace-ops" / "abc"
    pages.mkdir(parents=True)
    (pages / "result.txt").write_text("a result")
    (runs_dir / oid / "tests").mkdir(parents=True)
    (runs_dir / oid / "tests" / "hidden.py").write_text("secret test")
    (runs_dir / "secret.txt").write_text("outside")

    ok = client.get(f"/api/orders/{oid}/files/trace-ops/abc/result.txt")
    assert ok.status_code == 200 and ok.text == "a result"
    assert client.get(f"/api/orders/{oid}/files/..%2F..%2Fsecret.txt").status_code == 403
    assert client.get(f"/api/orders/{oid}/files/..%2Ftests%2Fhidden.py").status_code == 403
    assert client.get(f"/api/orders/{oid}/files/missing.txt").status_code == 404


def test_static_pages(client):
    assert client.get("/").status_code == 200
    assert "<html" in client.get("/").text.lower()
    assert client.get("/live/graph.html").status_code == 200
    assert client.get("/blueprint/").status_code == 200
    assert client.get("/web/app.js").status_code == 200
    assert client.get("/blueprint-src/data.json").status_code == 200


def test_council_and_loops_start_empty(client, oid):
    assert client.get(f"/api/orders/{oid}/council").json() == []
    assert client.get("/api/loops").json() == []


def test_blueprint_and_settings_shape(client):
    bp = client.get("/api/blueprint").json()
    assert len(bp["tasks"]) == 65


# ───────────────────────── hardening: checker transcripts, settings, health, restarts ─────────────────────────

def test_checker_transcript_is_refused_with_403(app, client, oid, runs_dir):
    folder = runs_dir / oid / "tasks" / "trace-ops" / "checker-1"
    folder.mkdir(parents=True)
    (folder / "transcript.txt").write_text("tool: Write\nfinal: wrote the hidden test\n")
    aid = app.state.store.start_attempt(Attempt(order_id=oid, task_id="trace-ops", try_n=1, approach=0,
                                                role="checker", workdir=str(folder)))
    r = client.get(f"/api/orders/{oid}/attempts/{aid}/transcript")
    assert r.status_code == 403
    assert r.json() == {"detail": "Checker transcripts are not shown: they hold the sealed test."}
    assert "final: wrote" not in r.text


@pytest.mark.parametrize("body, phrase", [
    ({"maker": {"type": "telepathy", "family": "x"}}, "telepathy"),
    ({"checker": {"type": "carrier-pigeon", "family": "x"}}, "carrier-pigeon"),
    ({"council": [{"type": "magic", "family": "x"}]}, "magic"),
    ({"foundry": "courier"}, "courier"),
    ({"sandbox": "maybe"}, "maybe"),
    ({"pool_size": 0}, "from 1 to 32"),
    ({"pool_size": 33}, "from 1 to 32"),
])
def test_settings_refusals_are_422_with_a_sentence(client, body, phrase):
    r = client.put("/api/settings", json=body)
    assert r.status_code == 422, r.text
    detail = r.json()["detail"]
    assert phrase in detail
    assert detail.endswith(".")


def test_settings_accept_the_edges(client):
    assert client.put("/api/settings", json={"pool_size": 1, "sandbox": "required"}).status_code == 200
    r = client.put("/api/settings", json={"pool_size": 32, "sandbox": "off", "foundry": "manual"})
    assert r.status_code == 200, r.text
    assert r.json()["pool_size"] == 32 and r.json()["sandbox"] == "off"


def test_health_has_the_sandbox_block(client):
    h = client.get("/api/health").json()
    assert set(h["sandbox"]) == {"bwrap", "socat", "available"}
    assert h["sandbox"]["available"] == bool(h["sandbox"]["bwrap"] and h["sandbox"]["socat"])


def test_startup_recovers_leases_and_shutdown_stops_the_pool(app, runs_dir, monkeypatch):
    calls = []
    monkeypatch.setattr(app.state.engine, "recover", lambda: calls.append("recover") or 0, raising=False)
    real_stop = app.state.pool.stop
    monkeypatch.setattr(app.state.pool, "stop", lambda timeout=10: calls.append("pool.stop") or real_stop(timeout))
    assert app.state.tools._runs == runs_dir
    with TestClient(app):
        assert calls == ["recover"]
    assert calls == ["recover", "pool.stop"]


def test_order_and_snapshot_show_the_total_spend(app, client, oid, monkeypatch):
    monkeypatch.setattr(app.state.engine, "spent", lambda order_id: 2.25)
    assert client.get(f"/api/orders/{oid}").json()["spent_usd"] == 2.25
    assert client.get(f"/api/orders/{oid}/snapshot").json()["spent_usd"] == 2.25
