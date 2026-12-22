"""The dashboard's own functions (web/app.js), run under node on what the real engine and server give them."""
import json
import re
import shutil
import subprocess
from pathlib import Path

import pytest
from fastapi.testclient import TestClient

from factory.server import create_app

APP_JS = Path(__file__).resolve().parents[1] / "web" / "app.js"
pytestmark = pytest.mark.skipif(shutil.which("node") is None, reason="node is not installed")


def page(expr: str, **state):
    """The value of expr inside app.js, with the page's state ST holding `state`. The page itself is not started: every
    element it looks for is EL."""
    src, boot = APP_JS.read_text(encoding="utf-8"), "  boot().catch(fail);\n"
    assert src.count(boot) == 1
    src = src.replace(boot, "  Object.assign(ST, STATE);\n  console.log(JSON.stringify(eval(EXPR)));\n")
    head = (f"const STATE = {json.dumps(state)}, EXPR = {json.dumps(expr)}, EL = {{}};\n"
            "globalThis.document = { querySelector: () => EL, querySelectorAll: () => [] };\n")
    done = subprocess.run(["node", "-"], input=head + src, capture_output=True, text=True, timeout=60)
    assert done.returncode == 0, done.stderr
    return json.loads(done.stdout)


@pytest.fixture
def client(runs_dir):
    with TestClient(create_app(runs_dir, start_loops=False)) as c:
        yield c


@pytest.fixture
def oid(client):
    return client.post("/api/orders", json={"preset": "pilot", "name": "Test order"}).json()["id"]


def make(eng, oid: str, folder: Path) -> str:
    """Post one task with a file whose name needs care in a link."""
    tid = eng.claim(oid, "loop-01")
    (folder / "outputs").mkdir(parents=True)
    (folder / "outputs" / "top cell #1.gds").write_bytes(b"GDS" * 700)
    number = {"name": "ops", "value": 42, "unit": "ops", "note": "Counted <twice>.", "page": eng.home_page(oid, tid)}
    answer = {"summary": "<b>made</b>", "numbers": [number], "library": [], "requests": [], "tools": [], "journal": [],
              "artifacts": ["outputs/top cell #1.gds"], "decision_needed": None}
    if "seal-tests" in eng.task_def(oid, tid).tools:
        (folder / "items.json").write_text('["one", "two"]', encoding="utf-8")
        answer["seal"] = [{"file": "items.json"}]
    eng.post(oid, tid, "loop-01", None, answer, dict(eng.state(oid, tid).claim_inputs), folder)
    return tid


def test_every_posted_file_opens_from_the_drawer_and_from_the_pages(client, oid, tmp_path):
    tid = make(client.app.state.engine, oid, tmp_path / "maker")
    record = client.get(f"/api/orders/{oid}/tasks/{tid}").json()
    entry = next(e for e in record["entries"] if e["key"].endswith("/artifacts"))
    for html in (page(f"fileLinks('{oid}', {json.dumps(entry['value'])})"),
                 page(f"valueCell({json.dumps(entry)})", orderId=oid)):
        (link,) = re.findall(r'href="([^"]+)"', html)
        got = client.get(link)
        assert got.status_code == 200 and got.content == b"GDS" * 700
        assert "top cell #1.gds" in html and "2.1 kB" in html


def test_a_sealed_or_plain_value_makes_no_link():
    assert page("[fileLinks('o', {sealed: true, files: [{path: 'x'}]}), fileLinks('o', 3), fileLinks('o', null)]") == ["", "", ""]
    assert page("valueCell({key: 't/hidden', hidden: true, value: {sealed: true}})").count("sealed") >= 1


def test_why_a_task_was_reopened_reads_as_sentences():
    html = page("reopenedHTML([{by: 'foundry-accept', question: 'The foundry rejected the files.', choice: '',"
                " argument: 'Die 1 is open <now>'}, {by: 'plan-time', question: 'Is the cell in the family?',"
                " choice: 'switch', argument: 'It fits'}, {ruler: 'run-drc'}])")
    text = re.sub(r"<[^>]+>", " ", html)
    assert "Reopened by foundry-accept. The foundry rejected the files. Die 1 is open &lt;now&gt;." in " ".join(text.split())
    assert "Is the cell in the family? The council chose: switch. It fits." in " ".join(text.split())
    assert "changed the ruler run-drc" in text


def test_a_signature_says_what_it_waits_for_only_once_its_own_locks_are_open(client, oid):
    spec = client.get(f"/api/orders/{oid}/spec").json()
    snap = client.get(f"/api/orders/{oid}/snapshot").json()
    assert page("waitsText('sign-tapeout')", spec=spec, snap=snap) == ""       # plainly blocked: nothing is made yet
    for need in next(t for t in spec["tasks"] if t["id"] == "sign-tapeout")["needs"]:
        snap["tasks"][need]["result_version"] = 1
    snap["tasks"]["sign-tapeout"]["waits_for"] = ["floorplan"]
    said = page("waitsText('sign-tapeout')", spec=spec, snap=snap)
    assert said == "sign-tapeout waits: floorplan is being redone, and what it covers may still change."


def test_the_sign_dialog_sends_back_the_versions_it_showed():
    listed = "[{task: 'survey-prior', version: 3, name: 'Survey'}, {task: 'trace-ops', version: 0}]"
    assert page(f"coversVersions({listed})") == {"survey-prior": 3, "trace-ops": 0}
    assert page("coversVersions([])") == {}
    assert page("coversVersions(null)") == {}


def test_the_drawer_shows_a_tasks_result_once_and_in_plain_words(client, oid, tmp_path):
    eng = client.app.state.engine
    tid = make(eng, oid, tmp_path / "maker")
    eng.store.put_entry(oid, "tests", f"{tid}/open", {"description": "Counts the ops.", "files": {}}, author=tid)
    eng.store.put_entry(oid, "tests", f"{tid}/hidden", {"files": {"x.py": "HIDDEN CODE"}}, author=tid, hidden=True)
    eng.store.put_entry(oid, "tests", f"{tid}/case/1", {"case": "An op is missing", "try": 2}, author="factory")
    record = client.get(f"/api/orders/{oid}/tasks/{tid}").json()
    state = {"orderId": oid, "bp": client.get("/api/blueprint").json(), "spec": client.get(f"/api/orders/{oid}/spec").json(),
             "snap": client.get(f"/api/orders/{oid}/snapshot").json()}
    html = page(f"(renderDrawer('{tid}', {json.dumps(record)}), EL.innerHTML)", **state)
    text = " ".join(re.sub(r"<[^>]+>", " ", html).split())
    assert "What it made &lt;b&gt;made&lt;/b&gt;" in text and text.count("&lt;b&gt;made") == 1
    assert re.search(r"Numbers posted ops \w 42 ops Counted &lt;twice&gt;\.", text), text
    assert "A case that broke try 2: An op is missing" in text and "Counts the ops." in text
    assert "sealed: the hidden part is never shown to the maker" in text and "HIDDEN" not in html
    assert "[object" not in html and "undefined" not in html and "{&quot;" not in html


@pytest.mark.parametrize("value, said", [
    ({"count": 3, "kind": "case", "text": "The cell droops.", "try": 1}, "The cell droops. (seen 3 times)"),
    ({"case": "Open ring", "from": "foundry-accept"}, "The foundry's report: Open ring"),
    ({"question": "Which plan?", "choice": "charge", "tripwire": "leak"}, "Which plan? The council chose: charge."),
    ({"status": "planned", "tasks": ["a", "b"], "lab_task": None}, "status: planned · tasks: a, b"),
    ({"estimate": {"key": "p/e", "value": 1, "unit": None}, "from": "model", "measured": {"key": "c/e", "value": 0.8, "unit": "pJ"},
      "to": "spice", "off": 0.25}, "p/e = 1 (model) was measured again as c/e = 0.8 pJ (spice): off by 25%"),
    (0, "0"), (None, "—"), ([1, 2], "[1,2]"), ({"sealed": True}, "sealed")])
def test_every_kind_of_entry_reads_as_plain_words(value, said):
    assert page(f"plain({json.dumps({'key': 'k', 'value': value})})") == said


def test_the_mode_badge_is_about_the_order_and_one_live_agent_is_enough():
    dry, claude, other = {"type": "dryrun"}, {"type": "claude-code"}, {"type": "command"}
    settings = [{"maker": m, "checker": c, "council": seats, "sandbox": "auto"} for m, c, seats in (
        (dry, dry, [dry]), (dry, claude, [dry]), (claude, other, [claude, claude]))]
    assert [page(f"modeText({json.dumps(s)})") for s in settings] == ["Dry run", "Live: Claude Code", "Live: Claude Code + another CLI"]
    missing = {"sandbox": {"available": False}}
    assert [page(f"sandboxWarning({json.dumps(s)})", health=missing) for s in settings] == [False, True, True]


def test_only_agents_with_a_log_that_may_be_read_offer_one():
    logs = page("['maker', 'redteam', 'checker', 'recheck', 'foundry'].map(role => attemptLog({role, id: 7}, 't'))")
    assert ["data-aid=" in x for x in logs] == [True, True, False, False, False]
    assert "sealed" in logs[2] and logs[3:] == ["", ""]
