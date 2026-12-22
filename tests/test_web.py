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


def page(expr: str, dom: bool = False, **state):
    """The value of expr inside app.js, with the page's state ST holding `state`. The page itself is not started: every
    element it looks for is EL. With dom=True, each selector has its own element in EL, keyed by the selector."""
    src, boot = APP_JS.read_text(encoding="utf-8"), "  boot().catch(fail);\n"
    assert src.count(boot) == 1
    src = src.replace(boot, "  Object.assign(ST, STATE);\n  console.log(JSON.stringify(eval(EXPR)));\n")
    head = (f"const STATE = {json.dumps(state)}, EXPR = {json.dumps(expr)}, EL = {{}}, DOM = {json.dumps(dom)};\n"
            "globalThis.document = { querySelector: s => (DOM ? (EL[s] = EL[s] || {}) : EL),"
            " querySelectorAll: () => [] };\n")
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


def words(html: str) -> str:
    return " ".join(re.sub(r"<[^>]+>", " ", html).split())


def test_the_finish_line_says_what_the_engine_says_and_offers_files_only_for_a_live_order():
    dry = page("overBanner({finished: true, finish_text: 'The foundry accepted the files.', live: false},"
               " {status: 'finished'})", orderId="o")
    assert "Finished. The foundry accepted the files." in words(dry)
    assert "Download the signed files" not in dry and "/bundle" not in dry
    live = page("overBanner({finished: true, finish_text: 'Done.', live: true}, {status: 'finished'})", orderId="o")
    assert 'href="/api/orders/o/bundle"' in live and "Download the signed files" in live


def test_a_step_reads_by_its_blueprint_name_and_a_redo_says_so(client):
    bp = client.get("/api/blueprint").json()
    assert page("[stepName('testfirst'), stepName('unlock'), stepName('no-such')]", bp=bp) == [
        "Write the test", "Unlock", "no-such"]
    chips = page("[redoChip({result_version: 1, status: 'ready'}),"
                 " redoChip({result_version: 1, status: 'done'}),"
                 " redoChip({result_version: 0, status: 'ready'})]")
    assert "redo" in chips[0] and "It posted before. Something it stands on moved" in chips[0]
    assert chips[1:] == ["", ""]


def test_the_task_table_names_the_step_and_marks_a_redo(client, oid):
    spec = client.get(f"/api/orders/{oid}/spec").json()
    snap = client.get(f"/api/orders/{oid}/snapshot").json()
    tid = spec["tasks"][0]["id"]
    snap["tasks"][tid].update(status="ready", step="testfirst", result_version=1)
    bp = client.get("/api/blueprint").json()
    html = page(f"(updateTaskRows(), EL['#t-body'].innerHTML)", dom=True, bp=bp, spec=spec, snap=snap)
    row = next(r for r in html.split("</tr>") if f">{tid}</button>" in r)
    assert "Write the test" in words(row) and "redo" in row and "testfirst" not in row
    snap["tasks"][tid].update(status="done")
    html = page(f"(updateTaskRows(), EL['#t-body'].innerHTML)", dom=True, bp=bp, spec=spec, snap=snap)
    assert "redo" not in html


def test_the_start_box_says_loops_approaches_and_the_limits_and_when_they_are_below_the_blueprint(client):
    bp = client.get("/api/blueprint").json()
    below = page("startLines({pool_size: 3, approaches: 1, cap_usd: 5, order_cap_usd: 50})", bp=bp)
    assert below[0] == "Loops working at once: 3. Approaches each try makes: 1."
    assert below[1].startswith("The blueprint's factory runs 10 loops with several approaches at once.")
    assert below[1].endswith("Change this in Settings.")
    assert below[2] == "Each task run may spend $5.00. The whole order may spend $50.00."
    full = page("startLines({pool_size: 10, approaches: 3, cap_usd: 5, order_cap_usd: 0})", bp=bp)
    assert full == ["Loops working at once: 10. Approaches each try makes: 3.",
                    "Each task run may spend $5.00. The whole order may spend no limit (none is set)."]


def test_rule_p5_names_the_checker_or_the_council_in_plain_words():
    checker = page("[checkerProblem({p5_ok: false}), checkerProblem({p5_ok: true})]")
    assert "same model family as the maker" in checker[0] and checker[1] == ""
    seats = page("[councilProblem({council: [{}, {}], council_families: 1}),"
                 " councilProblem({council: [{}], council_families: 1}),"
                 " councilProblem({council: [{}, {}], council_families: 2})]")
    assert "one model family" in seats[0] and seats[1:] == ["", ""]
    both = page("familyNote({p5_ok: false, council: [{}, {}], council_families: 1})")
    assert "same model family" in both and "one model family" in both
    fine = page("familyNote({p5_ok: true, council: [{}, {}], council_families: 2})")
    assert fine == ("The checker comes from another model family than the maker. "
                    "The council seats come from more than one model family.")


def test_the_p5_badge_is_for_live_orders_only_and_its_title_says_which_problem():
    live = {"maker": {"type": "claude-code"}, "checker": {"type": "claude-code"},
            "council": [{"type": "claude-code"}] * 2}
    good = {**live, "p5_ok": True, "council_families": 2}
    checker_case = json.dumps({**live, "p5_ok": False, "council_families": 2})
    council_case = json.dumps({**live, "p5_ok": True, "council_families": 1})
    dry = {"maker": {"type": "dryrun"}, "checker": {"type": "dryrun"}, "council": [], "p5_ok": False,
           "council_families": 1}
    shown = page("[{p5: 'checker', s: %s}, {p5: 'council', s: %s}, {p5: 'dry', s: %s}, {p5: 'fine', s: %s}]"
                 ".map(x => { ST.order = {status: 'running', settings: x.s}; renderTop();"
                 " return [x.p5, EL['#p5-badge'].hidden, EL['#p5-badge'].title]; })"
                 % (checker_case, council_case, json.dumps(dry), json.dumps(good)), dom=True)
    assert shown[0][0] == "checker" and shown[0][1] is False
    assert "checker comes from the same model family" in shown[0][2]
    assert shown[1][0] == "council" and shown[1][1] is False
    assert "Every council seat comes from one model family" in shown[1][2]
    assert shown[2][1] is True and shown[3][1] is True


def test_the_foundry_answer_has_three_steps_the_checksum_fields_and_keeps_what_was_typed(client, oid):
    snap = client.get(f"/api/orders/{oid}/snapshot").json()
    snap["waiting"] = [{"task": "finish-gdsii", "kind": "foundry", "label": "Record the foundry's answer"}]
    state = {"orderId": oid, "spec": {"tasks": [], "stages": []}, "snap": snap,
             "foundryDraft": {"report": "Die 1 open", "checksums": "ab12", "none_shown": True},
             "foundryErr": "The checksums do not match the signed files."}
    html = page("peopleHTML()", **state)
    text = words(html)
    assert '<ol class="d-steps">' in html and f'href="/api/orders/{oid}/bundle" download>Download the files</a>' in html
    assert "Upload them to the foundry or the shuttle yourself: the factory sends nothing." in text
    assert "Record the answer here." in text
    assert "Checksums the foundry shows (SHA-256, one per file)" in text
    assert 'id="fd-sums" rows="3">ab12</textarea>' in html and ">Die 1 open</textarea>" in html
    assert 'id="fd-none" checked' in html and "The foundry shows no checksums" in text
    assert "The checksums do not match the signed files." in text


def test_a_signature_says_what_the_council_chose_and_what_to_watch_for():
    listed = [{"task": "survey-prior", "name": "Survey", "version": 2, "summary": "", "numbers": [], "files": [],
               "decision": {"question": "Which plan?", "choice": "charge", "argument": "It fits", "tripwire": "leak"}},
              {"task": "trace-ops", "name": "Trace", "version": 0, "summary": "", "numbers": [], "files": [],
               "decision": None}]
    text = words(page(f"coversHTML({json.dumps(listed)})"))
    assert "Survey · version 2" in text and "survey-prior" not in text
    assert "The council chose: charge. It fits. Watch for: leak." in text.replace("</p>", " ")
    assert text.count("The council chose") == 1 and "Trace · version 0" in text


def test_a_stage_says_what_it_spent_against_its_cap():
    shown = page("[stageSpend({spent: 1.2, cap: 40}), stageSpend({spent: 1.2, cap: null}),"
                 " stageSpend({spent: 0, cap: 12.5})]")
    assert shown == ["$1.20 of $40", "$1.20", "$0.00 of $12.5"]


def test_the_foundry_holds_its_task_on_its_own_lease_and_reads_as_the_foundry(client, oid):
    spec = client.get(f"/api/orders/{oid}/spec").json()
    snap = client.get(f"/api/orders/{oid}/snapshot").json()
    snap["leases"] = [{"loop": "foundry", "task": "finish-gdsii", "step": "foundry", "progress": 0, "since": 0},
                      {"loop": "loop-02", "task": "trace-ops", "step": "make", "progress": 0.5, "since": 0}]
    order = {"name": "Order", "status": "running", "form": {"targets": {}}}
    html = page("(updateOverview(), EL['#ov-loops'].innerHTML)", dom=True, bp=client.get("/api/blueprint").json(),
                spec=spec, snap=snap, order=order, orderId=oid, loops=[], events=[])
    text = words(html)
    assert "the foundry finish-gdsii · waiting for its answer" in text
    assert "loop-02 trace-ops · Make" in text


@pytest.mark.parametrize("live, shown", [(False, False), (True, True)])
def test_a_stage_shows_its_spend_only_for_a_live_order(client, oid, live, shown):
    spec = client.get(f"/api/orders/{oid}/spec").json()
    snap = client.get(f"/api/orders/{oid}/snapshot").json()
    snap.update(live=live, stages={**snap["stages"], "spec": {"spent": 1.2, "cap": 40.0}})
    order = {"name": "Order", "status": "running", "form": {"targets": {}}}
    html = page("(updateOverview(), EL['#ov-stages'].innerHTML)", dom=True, bp=client.get("/api/blueprint").json(),
                spec=spec, snap=snap, order=order, orderId=oid, loops=[], events=[])
    assert ("$1.20 of $40" in words(html)) is shown


@pytest.mark.parametrize("status, shown", [("running", True), ("paused", True), ("finished", False)])
def test_the_change_button_is_hidden_once_the_order_is_finished(client, oid, status, shown):
    spec = client.get(f"/api/orders/{oid}/spec").json()
    snap = client.get(f"/api/orders/{oid}/snapshot").json()
    order = {"name": "Order", "status": status, "form": {"targets": {}}}
    html = page("(updateOverview(), EL['#ov-order'].innerHTML)", dom=True, bp=client.get("/api/blueprint").json(),
                spec=spec, snap=snap, order=order, orderId=oid, loops=[], events=[])
    assert ('data-act="change"' in html) is shown


def test_the_council_tab_shows_the_runner_up_only_when_there_is_one():
    assert page("runnerUpLine({runner_up: 'the <second> way'})") == \
        "<p><b>Runner-up, kept as the fallback:</b> the &lt;second&gt; way</p>"
    assert page("runnerUpLine({runner_up: ''})") == ""


def test_the_sign_dialog_sends_back_how_many_decisions_it_showed():
    assert page("coversDecisions([{task: 'predict-lock', version: 2, decisions: 3}, {task: 'x', version: 1}])") == \
        {"predict-lock": 3, "x": 0}
