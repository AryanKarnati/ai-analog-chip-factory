//! The dashboard's own functions (web/app.js), run under node on what the real engine and server give them.
//! Each test needs node on the PATH; without it the test prints one line and returns.

use crate::server::testkit::{Site, site};
use factory_core::store::Put;
use serde_json::{Value, json};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn app_js() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../web/app.js")
}

fn node_ready() -> bool {
    let found = Command::new("node").arg("--version").stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok();
    if !found {
        eprintln!("node is not installed: the dashboard tests are skipped");
    }
    found
}

/// The value of `expr` inside app.js, with the page's state ST holding `state` (an object). The page itself is not started:
/// every element it looks for is EL. With `dom`, each selector has its own element in EL, keyed by the selector.
fn page_run(expr: &str, dom: bool, state: Value) -> Value {
    let src = std::fs::read_to_string(app_js()).unwrap();
    let boot = "  boot().catch(fail);\n";
    assert_eq!(src.matches(boot).count(), 1);
    let src = src.replace(boot, "  Object.assign(ST, STATE);\n  console.log(JSON.stringify(eval(EXPR)));\n");
    let head = format!(
        "const STATE = {state}, EXPR = {expr}, EL = {{}}, DOM = {dom};\n\
         globalThis.document = {{ querySelector: s => (DOM ? (EL[s] = EL[s] || {{}}) : EL),\
         querySelectorAll: () => [] }};\n",
        expr = serde_json::to_string(expr).unwrap(),
    );
    let mut child = Command::new("node").arg("-").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped())
        .spawn().unwrap();
    child.stdin.take().unwrap().write_all((head + &src).as_bytes()).unwrap();
    let done = child.wait_with_output().unwrap();
    assert!(done.status.success(), "{}", String::from_utf8_lossy(&done.stderr));
    serde_json::from_slice(&done.stdout)
        .unwrap_or_else(|e| panic!("no JSON from app.js ({e}): {}", String::from_utf8_lossy(&done.stdout)))
}
fn page(expr: &str, state: Value) -> Value {
    page_run(expr, false, state)
}
fn page_dom(expr: &str, state: Value) -> Value {
    page_run(expr, true, state)
}
fn page_str(expr: &str, state: Value) -> String {
    page(expr, state).as_str().unwrap().to_string()
}

/// The text of some HTML: its tags become spaces and its spaces are made single.
fn words(html: &str) -> String {
    let tag = regex::Regex::new(r"<[^>]+>").unwrap();
    tag.replace_all(html, " ").split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Posts one task with a file whose name needs care in a link.
fn make(site: &Site, oid: &str, folder: &Path) -> String {
    let eng = site.eng();
    let tid = eng.claim(oid, "loop-01").unwrap().unwrap();
    std::fs::create_dir_all(folder.join("outputs")).unwrap();
    std::fs::write(folder.join("outputs").join("top cell #1.gds"), "GDS".repeat(700)).unwrap();
    let number = json!({"name": "ops", "value": 42, "unit": "ops", "note": "Counted <twice>.",
                        "page": eng.home_page(oid, &tid).unwrap()});
    let mut answer = json!({"summary": "<b>made</b>", "numbers": [number], "library": [], "requests": [], "tools": [],
                            "journal": [], "artifacts": ["outputs/top cell #1.gds"], "decision_needed": null});
    if eng.task_def(oid, &tid).unwrap().has_tool("seal-tests") {
        std::fs::write(folder.join("items.json"), r#"["one", "two"]"#).unwrap();
        answer["seal"] = json!([{"file": "items.json"}]);
    }
    let inputs = eng.state(oid, &tid).unwrap().claim_inputs;
    eng.post(oid, &tid, "loop-01", None, &answer, &inputs, Some(folder), false).unwrap();
    tid
}

#[test]
fn test_every_posted_file_opens_from_the_drawer_and_from_the_pages() {
    if !node_ready() {
        return;
    }
    let site = site();
    let oid = site.order();
    let dir = tempfile::tempdir().unwrap();
    let tid = make(&site, &oid, &dir.path().join("maker"));
    let record = site.get(&format!("/api/orders/{oid}/tasks/{tid}")).json();
    let entry = record["entries"].as_array().unwrap().iter()
        .find(|e| e["key"].as_str().unwrap_or("").ends_with("/artifacts")).unwrap().clone();
    let by_list = page_str(&format!("fileLinks('{oid}', {})", entry["value"]), json!({}));
    let by_cell = page_str(&format!("valueCell({entry})"), json!({"orderId": oid}));
    let href = regex::Regex::new(r#"href="([^"]+)""#).unwrap();
    for html in [by_list, by_cell] {
        let links: Vec<&str> = href.captures_iter(&html).map(|c| c.get(1).unwrap().as_str()).collect();
        assert_eq!(links.len(), 1, "{html}");
        let got = site.get(links[0]);
        assert_eq!(got.status, 200);
        assert_eq!(got.body, "GDS".repeat(700).into_bytes());
        assert!(html.contains("top cell #1.gds") && html.contains("2.1 kB"), "{html}");
    }
}

#[test]
fn test_a_sealed_or_plain_value_makes_no_link() {
    if !node_ready() {
        return;
    }
    let links = page("[fileLinks('o', {sealed: true, files: [{path: 'x'}]}), fileLinks('o', 3), fileLinks('o', null)]",
                     json!({}));
    assert_eq!(links, json!(["", "", ""]));
    let hidden = page_str("valueCell({key: 't/hidden', hidden: true, value: {sealed: true}})", json!({}));
    assert!(hidden.matches("sealed").count() >= 1);
}

#[test]
fn test_why_a_task_was_reopened_reads_as_sentences() {
    if !node_ready() {
        return;
    }
    let html = page_str(
        "reopenedHTML([{by: 'foundry-accept', question: 'The foundry rejected the files.', choice: '',\
         argument: 'Die 1 is open <now>'}, {by: 'plan-time', question: 'Is the cell in the family?',\
         choice: 'switch', argument: 'It fits'}, {ruler: 'run-drc'}])",
        json!({}),
    );
    let text = words(&html);
    assert!(text.contains("Reopened by foundry-accept. The foundry rejected the files. Die 1 is open &lt;now&gt;."), "{text}");
    assert!(text.contains("Is the cell in the family? The council chose: switch. It fits."), "{text}");
    assert!(text.contains("changed the ruler run-drc"), "{text}");
}

#[test]
fn test_a_signature_says_what_it_waits_for_only_once_its_own_locks_are_open() {
    if !node_ready() {
        return;
    }
    let site = site();
    let oid = site.order();
    let spec = site.get(&format!("/api/orders/{oid}/spec")).json();
    let mut snap = site.get(&format!("/api/orders/{oid}/snapshot")).json();
    let state = |spec: &Value, snap: &Value| json!({"spec": spec, "snap": snap});
    assert_eq!(page("waitsText('sign-tapeout')", state(&spec, &snap)), json!(""));   // plainly blocked: nothing is made yet
    let task = spec["tasks"].as_array().unwrap().iter().find(|t| t["id"] == "sign-tapeout").unwrap();
    for need in task["needs"].as_array().unwrap() {
        snap["tasks"][need.as_str().unwrap()]["result_version"] = json!(1);
    }
    snap["tasks"]["sign-tapeout"]["waits_for"] = json!(["floorplan"]);
    assert_eq!(page("waitsText('sign-tapeout')", state(&spec, &snap)),
               json!("sign-tapeout waits: floorplan is being redone, and what it covers may still change."));
}

#[test]
fn test_the_sign_dialog_sends_back_the_versions_it_showed() {
    if !node_ready() {
        return;
    }
    let listed = "[{task: 'survey-prior', version: 3, name: 'Survey'}, {task: 'trace-ops', version: 0}]";
    assert_eq!(page(&format!("coversVersions({listed})"), json!({})), json!({"survey-prior": 3, "trace-ops": 0}));
    assert_eq!(page("coversVersions([])", json!({})), json!({}));
    assert_eq!(page("coversVersions(null)", json!({})), json!({}));
}

#[test]
fn test_the_drawer_shows_a_tasks_result_once_and_in_plain_words() {
    if !node_ready() {
        return;
    }
    let site = site();
    let oid = site.order();
    let dir = tempfile::tempdir().unwrap();
    let tid = make(&site, &oid, &dir.path().join("maker"));
    let store = site.store();
    store.put_entry(&oid, "tests", &format!("{tid}/open"), &json!({"description": "Counts the ops.", "files": {}}),
                    Put::by(&tid)).unwrap();
    store.put_entry(&oid, "tests", &format!("{tid}/hidden"), &json!({"files": {"x.py": "HIDDEN CODE"}}),
                    Put { hidden: true, ..Put::by(&tid) }).unwrap();
    store.put_entry(&oid, "tests", &format!("{tid}/case/1"), &json!({"case": "An op is missing", "try": 2}),
                    Put::by("factory")).unwrap();
    let record = site.get(&format!("/api/orders/{oid}/tasks/{tid}")).json();
    let state = json!({"orderId": oid, "bp": site.get("/api/blueprint").json(),
                       "spec": site.get(&format!("/api/orders/{oid}/spec")).json(),
                       "snap": site.get(&format!("/api/orders/{oid}/snapshot")).json()});
    let html = page_str(&format!("(renderDrawer('{tid}', {record}), EL.innerHTML)"), state);
    let text = words(&html);
    assert!(text.contains("What it made &lt;b&gt;made&lt;/b&gt;") && text.matches("&lt;b&gt;made").count() == 1, "{text}");
    let numbers = regex::Regex::new(r"Numbers posted ops \w 42 ops Counted &lt;twice&gt;\.").unwrap();
    assert!(numbers.is_match(&text), "{text}");
    assert!(text.contains("A case that broke try 2: An op is missing") && text.contains("Counts the ops."), "{text}");
    assert!(text.contains("sealed: the hidden part is never shown to the maker") && !html.contains("HIDDEN"), "{text}");
    assert!(!html.contains("[object") && !html.contains("undefined") && !html.contains("{&quot;"), "{html}");
}

#[test]
fn test_every_kind_of_entry_reads_as_plain_words() {
    if !node_ready() {
        return;
    }
    let cases = [
        (json!({"count": 3, "kind": "case", "text": "The cell droops.", "try": 1}), "The cell droops. (seen 3 times)"),
        (json!({"case": "Open ring", "from": "foundry-accept"}), "The foundry's report: Open ring"),
        (json!({"question": "Which plan?", "choice": "charge", "tripwire": "leak"}), "Which plan? The council chose: charge."),
        (json!({"status": "planned", "tasks": ["a", "b"], "lab_task": null}), "status: planned · tasks: a, b"),
        (json!({"estimate": {"key": "p/e", "value": 1, "unit": null}, "from": "model",
                "measured": {"key": "c/e", "value": 0.8, "unit": "pJ"}, "to": "spice", "off": 0.25}),
         "p/e = 1 (model) was measured again as c/e = 0.8 pJ (spice): off by 25%"),
        (json!(0), "0"), (json!(null), "—"), (json!([1, 2]), "[1,2]"), (json!({"sealed": true}), "sealed"),
    ];
    for (value, said) in cases {
        let entry = json!({"key": "k", "value": value});
        assert_eq!(page_str(&format!("plain({entry})"), json!({})), said);
    }
}

#[test]
fn test_the_mode_badge_is_about_the_order_and_one_live_agent_is_enough() {
    if !node_ready() {
        return;
    }
    let (dry, claude, other) = (json!({"type": "dryrun"}), json!({"type": "claude-code"}), json!({"type": "command"}));
    let settings: Vec<Value> = [(&dry, &dry, vec![&dry]), (&dry, &claude, vec![&dry]), (&claude, &other, vec![&claude, &claude])]
        .into_iter()
        .map(|(m, c, seats)| json!({"maker": m, "checker": c, "council": seats, "sandbox": "auto"}))
        .collect();
    let modes: Vec<Value> = settings.iter().map(|s| page(&format!("modeText({s})"), json!({}))).collect();
    assert_eq!(modes, vec![json!("Dry run"), json!("Live: Claude Code"), json!("Live: Claude Code + another CLI")]);
    let missing = json!({"sandbox": {"available": false}});
    let warns: Vec<Value> = settings.iter()
        .map(|s| page(&format!("sandboxWarning({s})"), json!({"health": missing}))).collect();
    assert_eq!(warns, vec![json!(false), json!(true), json!(true)]);
}

#[test]
fn test_only_agents_with_a_log_that_may_be_read_offer_one() {
    if !node_ready() {
        return;
    }
    let logs: Vec<String> = serde_json::from_value(page(
        "['maker', 'redteam', 'checker', 'recheck', 'foundry'].map(role => attemptLog({role, id: 7}, 't'))", json!({})),
    ).unwrap();
    let offers: Vec<bool> = logs.iter().map(|x| x.contains("data-aid=")).collect();
    assert_eq!(offers, vec![true, true, false, false, false]);
    assert!(logs[2].contains("sealed"));
    assert!(logs[3].is_empty() && logs[4].is_empty());
}

#[test]
fn test_the_finish_line_says_what_the_engine_says_and_offers_files_only_for_a_live_order() {
    if !node_ready() {
        return;
    }
    let dry = page_str("overBanner({finished: true, finish_text: 'The foundry accepted the files.', live: false},\
                        {status: 'finished'})", json!({"orderId": "o"}));
    assert!(words(&dry).contains("Finished. The foundry accepted the files."), "{dry}");
    assert!(!dry.contains("Download the signed files") && !dry.contains("/bundle"), "{dry}");
    let live = page_str("overBanner({finished: true, finish_text: 'Done.', live: true}, {status: 'finished'})",
                        json!({"orderId": "o"}));
    assert!(live.contains(r#"href="/api/orders/o/bundle""#) && live.contains("Download the signed files"), "{live}");
}

#[test]
fn test_a_step_reads_by_its_blueprint_name_and_a_redo_says_so() {
    if !node_ready() {
        return;
    }
    let site = site();
    let bp = site.get("/api/blueprint").json();
    assert_eq!(page("[stepName('testfirst'), stepName('unlock'), stepName('no-such')]", json!({"bp": bp})),
               json!(["Write the test", "Unlock", "no-such"]));
    let chips = page("[redoChip({result_version: 1, status: 'ready'}), redoChip({result_version: 1, status: 'done'}),\
                      redoChip({result_version: 0, status: 'ready'})]", json!({}));
    let chips: Vec<String> = serde_json::from_value(chips).unwrap();
    assert!(chips[0].contains("redo") && chips[0].contains("It posted before. Something it stands on moved"), "{chips:?}");
    assert!(chips[1].is_empty() && chips[2].is_empty());
}

#[test]
fn test_the_task_table_names_the_step_and_marks_a_redo() {
    if !node_ready() {
        return;
    }
    let site = site();
    let oid = site.order();
    let spec = site.get(&format!("/api/orders/{oid}/spec")).json();
    let mut snap = site.get(&format!("/api/orders/{oid}/snapshot")).json();
    let tid = spec["tasks"][0]["id"].as_str().unwrap().to_string();
    snap["tasks"][tid.as_str()].as_object_mut().unwrap().extend([
        ("status".to_string(), json!("ready")), ("step".to_string(), json!("testfirst")),
        ("result_version".to_string(), json!(1)),
    ]);
    let bp = site.get("/api/blueprint").json();
    let state = json!({"bp": bp, "spec": spec, "snap": snap});
    let html = page_dom("(updateTaskRows(), EL['#t-body'].innerHTML)", state.clone());
    let html = html.as_str().unwrap();
    let row = html.split("</tr>").find(|r| r.contains(&format!(">{tid}</button>"))).unwrap();
    assert!(words(row).contains("Write the test") && row.contains("redo") && !row.contains("testfirst"), "{row}");
    snap["tasks"][tid.as_str()]["status"] = json!("done");
    let state = json!({"bp": bp, "spec": spec, "snap": snap});
    let html = page_dom("(updateTaskRows(), EL['#t-body'].innerHTML)", state);
    assert!(!html.as_str().unwrap().contains("redo"));
}

#[test]
fn test_the_start_box_says_loops_approaches_and_the_limits_and_when_they_are_below_the_blueprint() {
    if !node_ready() {
        return;
    }
    let bp = site().get("/api/blueprint").json();
    let below = page("startLines({pool_size: 3, approaches: 1, cap_usd: 5, order_cap_usd: 50})", json!({"bp": bp}));
    let below: Vec<String> = serde_json::from_value(below).unwrap();
    assert_eq!(below[0], "Loops working at once: 3. Approaches each try makes: 1.");
    assert!(below[1].starts_with("The blueprint's factory runs 10 loops with several approaches at once."));
    assert!(below[1].ends_with("Change this in Settings."));
    assert_eq!(below[2], "Each task run may spend $5.00. The whole order may spend $50.00.");
    let full = page("startLines({pool_size: 10, approaches: 3, cap_usd: 5, order_cap_usd: 0})", json!({"bp": bp}));
    assert_eq!(full, json!(["Loops working at once: 10. Approaches each try makes: 3.",
                            "Each task run may spend $5.00. The whole order may spend no limit (none is set)."]));
}

#[test]
fn test_rule_p5_names_the_checker_or_the_council_in_plain_words() {
    if !node_ready() {
        return;
    }
    let checker: Vec<String> = serde_json::from_value(page(
        "[checkerProblem({p5_ok: false}), checkerProblem({p5_ok: true})]", json!({}))).unwrap();
    assert!(checker[0].contains("same model family as the maker") && checker[1].is_empty());
    let seats: Vec<String> = serde_json::from_value(page(
        "[councilProblem({council: [{}, {}], council_families: 1}), councilProblem({council: [{}], council_families: 1}),\
         councilProblem({council: [{}, {}], council_families: 2})]", json!({}))).unwrap();
    assert!(seats[0].contains("one model family") && seats[1].is_empty() && seats[2].is_empty());
    let both = page_str("familyNote({p5_ok: false, council: [{}, {}], council_families: 1})", json!({}));
    assert!(both.contains("same model family") && both.contains("one model family"));
    let fine = page_str("familyNote({p5_ok: true, council: [{}, {}], council_families: 2})", json!({}));
    assert_eq!(fine, "The checker comes from another model family than the maker. \
                      The council seats come from more than one model family.");
}

#[test]
fn test_the_p5_badge_is_for_live_orders_only_and_its_title_says_which_problem() {
    if !node_ready() {
        return;
    }
    let live = json!({"maker": {"type": "claude-code"}, "checker": {"type": "claude-code"},
                      "council": [{"type": "claude-code"}, {"type": "claude-code"}]});
    let good = json!({"maker": live["maker"], "checker": live["checker"], "council": live["council"],
                      "p5_ok": true, "council_families": 2});
    let checker_case = json!({"maker": live["maker"], "checker": live["checker"], "council": live["council"],
                              "p5_ok": false, "council_families": 2});
    let council_case = json!({"maker": live["maker"], "checker": live["checker"], "council": live["council"],
                              "p5_ok": true, "council_families": 1});
    let dry = json!({"maker": {"type": "dryrun"}, "checker": {"type": "dryrun"}, "council": [], "p5_ok": false,
                     "council_families": 1});
    let expr = format!(
        "[{{p5: 'checker', s: {checker_case}}}, {{p5: 'council', s: {council_case}}}, {{p5: 'dry', s: {dry}}}, {{p5: 'fine', s: {good}}}]\
         .map(x => {{ ST.order = {{status: 'running', settings: x.s}}; renderTop();\
         return [x.p5, EL['#p5-badge'].hidden, EL['#p5-badge'].title]; }})");
    let shown: Vec<(String, bool, String)> = serde_json::from_value::<Vec<Value>>(page_dom(&expr, json!({})))
        .unwrap().iter().map(|x| (x[0].as_str().unwrap().into(), x[1].as_bool().unwrap(), x[2].as_str().unwrap().into()))
        .collect();
    assert_eq!(shown[0].0, "checker");
    assert!(!shown[0].1 && shown[0].2.contains("checker comes from the same model family"), "{shown:?}");
    assert_eq!(shown[1].0, "council");
    assert!(!shown[1].1 && shown[1].2.contains("Every council seat comes from one model family"), "{shown:?}");
    assert!(shown[2].1 && shown[3].1);
}

#[test]
fn test_the_foundry_answer_has_three_steps_the_checksum_fields_and_keeps_what_was_typed() {
    if !node_ready() {
        return;
    }
    let site = site();
    let oid = site.order();
    let mut snap = site.get(&format!("/api/orders/{oid}/snapshot")).json();
    snap["waiting"] = json!([{"task": "finish-gdsii", "kind": "foundry", "label": "Record the foundry's answer"}]);
    let state = json!({"orderId": oid, "spec": {"tasks": [], "stages": []}, "snap": snap,
                       "foundryDraft": {"report": "Die 1 open", "checksums": "ab12", "none_shown": true},
                       "foundryErr": "The checksums do not match the signed files."});
    let html = page_str("peopleHTML()", state);
    let text = words(&html);
    assert!(html.contains(r#"<ol class="d-steps">"#));
    assert!(html.contains(&format!(r#"href="/api/orders/{oid}/bundle" download>Download the files</a>"#)));
    assert!(text.contains("Upload them to the foundry or the shuttle yourself: the factory sends nothing."));
    assert!(text.contains("Record the answer here."));
    assert!(text.contains("Checksums the foundry shows (SHA-256, one per file)"));
    assert!(html.contains(r#"id="fd-sums" rows="3">ab12</textarea>"#) && html.contains(">Die 1 open</textarea>"));
    assert!(html.contains(r#"id="fd-none" checked"#) && text.contains("The foundry shows no checksums"));
    assert!(text.contains("The checksums do not match the signed files."));
}

#[test]
fn test_a_signature_says_what_the_council_chose_and_what_to_watch_for() {
    if !node_ready() {
        return;
    }
    let listed = json!([
        {"task": "survey-prior", "name": "Survey", "version": 2, "summary": "", "numbers": [], "files": [],
         "decision": {"question": "Which plan?", "choice": "charge", "argument": "It fits", "tripwire": "leak"}},
        {"task": "trace-ops", "name": "Trace", "version": 0, "summary": "", "numbers": [], "files": [], "decision": null}
    ]);
    let text = words(&page_str(&format!("coversHTML({listed})"), json!({})));
    assert!(text.contains("Survey · version 2") && !text.contains("survey-prior"), "{text}");
    assert!(text.contains("The council chose: charge. It fits. Watch for: leak."), "{text}");
    assert_eq!(text.matches("The council chose").count(), 1);
    assert!(text.contains("Trace · version 0"));
}

#[test]
fn test_a_stage_says_what_it_spent_against_its_cap() {
    if !node_ready() {
        return;
    }
    assert_eq!(page("[stageSpend({spent: 1.2, cap: 40}), stageSpend({spent: 1.2, cap: null}),\
                     stageSpend({spent: 0, cap: 12.5})]", json!({})),
               json!(["$1.20 of $40", "$1.20", "$0.00 of $12.5"]));
}

#[test]
fn test_the_foundry_holds_its_task_on_its_own_lease_and_reads_as_the_foundry() {
    if !node_ready() {
        return;
    }
    let site = site();
    let oid = site.order();
    let spec = site.get(&format!("/api/orders/{oid}/spec")).json();
    let mut snap = site.get(&format!("/api/orders/{oid}/snapshot")).json();
    snap["leases"] = json!([
        {"loop": "foundry", "task": "finish-gdsii", "step": "foundry", "progress": 0, "since": 0},
        {"loop": "loop-02", "task": "trace-ops", "step": "make", "progress": 0.5, "since": 0}
    ]);
    let state = json!({"bp": site.get("/api/blueprint").json(), "spec": spec, "snap": snap,
                       "order": {"name": "Order", "status": "running", "form": {"targets": {}}},
                       "orderId": oid, "loops": [], "events": []});
    let html = page_dom("(updateOverview(), EL['#ov-loops'].innerHTML)", state);
    let text = words(html.as_str().unwrap());
    assert!(text.contains("the foundry finish-gdsii · waiting for its answer"), "{text}");
    assert!(text.contains("loop-02 trace-ops · Make"), "{text}");
}

#[test]
fn test_a_stage_shows_its_spend_only_for_a_live_order() {
    if !node_ready() {
        return;
    }
    for (live, shown) in [(false, false), (true, true)] {
        let site = site();
        let oid = site.order();
        let spec = site.get(&format!("/api/orders/{oid}/spec")).json();
        let mut snap = site.get(&format!("/api/orders/{oid}/snapshot")).json();
        let mut stages = snap["stages"].as_object().cloned().unwrap_or_default();
        stages.insert("spec".into(), json!({"spent": 1.2, "cap": 40.0}));
        snap["live"] = json!(live);
        snap["stages"] = Value::Object(stages);
        let state = json!({"bp": site.get("/api/blueprint").json(), "spec": spec, "snap": snap,
                           "order": {"name": "Order", "status": "running", "form": {"targets": {}}},
                           "orderId": oid, "loops": [], "events": []});
        let html = page_dom("(updateOverview(), EL['#ov-stages'].innerHTML)", state);
        assert_eq!(words(html.as_str().unwrap()).contains("$1.20 of $40"), shown, "live {live}");
    }
}

#[test]
fn test_the_change_button_is_hidden_once_the_order_is_finished() {
    if !node_ready() {
        return;
    }
    for (status, shown) in [("running", true), ("paused", true), ("finished", false)] {
        let site = site();
        let oid = site.order();
        let state = json!({"bp": site.get("/api/blueprint").json(), "spec": site.get(&format!("/api/orders/{oid}/spec")).json(),
                           "snap": site.get(&format!("/api/orders/{oid}/snapshot")).json(),
                           "order": {"name": "Order", "status": status, "form": {"targets": {}}},
                           "orderId": oid, "loops": [], "events": []});
        let html = page_dom("(updateOverview(), EL['#ov-order'].innerHTML)", state);
        assert_eq!(html.as_str().unwrap().contains(r#"data-act="change""#), shown, "{status}");
    }
}

#[test]
fn test_the_council_tab_shows_the_runner_up_only_when_there_is_one() {
    if !node_ready() {
        return;
    }
    assert_eq!(page_str("runnerUpLine({runner_up: 'the <second> way'})", json!({})),
               "<p><b>Runner-up, kept as the fallback:</b> the &lt;second&gt; way</p>");
    assert_eq!(page_str("runnerUpLine({runner_up: ''})", json!({})), "");
}

#[test]
fn test_the_sign_dialog_sends_back_how_many_decisions_it_showed() {
    if !node_ready() {
        return;
    }
    assert_eq!(page("coversDecisions([{task: 'predict-lock', version: 2, decisions: 3}, {task: 'x', version: 1}])",
                    json!({})), json!({"predict-lock": 3, "x": 0}));
}

// ---------- the additions of this round ----------

/// A small page state: the blueprint, a spec with two named tasks, and the given memory answer (or null).
fn memory_state(memory: Value) -> Value {
    json!({"spec": {"tasks": [{"id": "trace-ops", "name": "Trace operations"}, {"id": "survey-prior", "name": "Survey"}],
                    "stages": []},
           "memory": memory})
}
fn limits(running: Value, waiting: Value, stopped: u64, last: Value) -> Value {
    json!({"mode": "limits", "total_gb": 6.1, "per_agent_gb": 3.0, "used_gb": 1.2, "computer_gb": 7.6, "free_gb": 4.3,
           "running": running, "waiting": waiting, "stopped": stopped, "last_stopped": last})
}

#[test]
fn test_the_memory_card_says_what_the_agents_use_and_what_waits() {
    if !node_ready() {
        return;
    }
    let running = json!([{"label": "trace-ops", "kind": "agent", "used_gb": 1.1, "peak_gb": 2.0, "since": 1797986852.3}]);
    let m = limits(running, json!(["survey-prior"]), 0, Value::Null);
    let text = words(&page_str("memoryHTML(ST.memory, true)", memory_state(m.clone())));
    assert!(text.contains("Agents use 1.2 of 6.1 GB. Each agent may use up to 3.0 GB."), "{text}");
    assert!(text.contains("Trace operations 1.1 GB now, 2.0 GB at most so far"), "{text}");
    assert!(text.contains("Waiting for free memory: Survey. It starts by itself."), "{text}");
    assert!(!text.contains("No agent is running") && !text.contains("stopped"), "{text}");
    let html = page_str("memoryHTML(ST.memory, true)", memory_state(m));
    assert!(html.contains(r#"style="width:20%""#), "the bar: 1.2 of 6.1 GB is about 20%");
    // The seats of one council wait under one name, and a program that uses little does not read as nothing.
    let small = json!([{"label": "trace-ops", "kind": "test", "used_gb": 0.0, "peak_gb": 0.0, "since": 1797986852.3}]);
    let mut m = limits(small, json!(["survey-prior", "survey-prior", "trace-ops", "survey-prior"]), 0, Value::Null);
    m["used_gb"] = json!(0.0);
    let text = words(&page_str("memoryHTML(ST.memory, true)", memory_state(m)));
    assert!(text.contains("Agents use under 0.1 of 6.1 GB."), "{text}");
    assert!(text.contains("Trace operations under 0.1 GB now, under 0.1 GB at most so far"), "{text}");
    assert!(text.contains("Waiting for free memory: Survey, Trace operations. They start by themselves."), "{text}");
    // The same card with nothing in it, and with a program stopped for memory.
    let idle = limits(json!([]), json!([]), 0, Value::Null);
    assert!(words(&page_str("memoryHTML(ST.memory, true)", memory_state(idle))).contains("No agent is running."));
    let at = 1797986852.3;
    let hm = page_str(&format!("hhmm({at})"), json!({}));
    let one = limits(json!([]), json!([]), 1, json!({"label": "trace-ops", "at": at}));
    let text = words(&page_str("memoryHTML(ST.memory, true)", memory_state(one)));
    assert!(text.contains(&format!("1 program was stopped because it used too much memory (Trace operations, {hm}). \
                                    The agent carries on and tries a lighter way.")), "{text}");
    let three = limits(json!([]), json!([]), 3, json!({"label": "survey-prior", "at": at}));
    let text = words(&page_str("memoryHTML(ST.memory, true)", memory_state(three)));
    assert!(text.contains(&format!("3 programs were stopped because they used too much memory (Survey, {hm}).")), "{text}");
}

#[test]
fn test_the_memory_card_is_watching_only_or_hidden() {
    if !node_ready() {
        return;
    }
    let watching = json!({"mode": "watching", "total_gb": 6.1, "per_agent_gb": 3.0, "used_gb": 1.2, "computer_gb": 7.6,
                          "free_gb": 4.3, "running": [], "waiting": [], "stopped": 0, "last_stopped": null});
    let text = words(&page_str("memoryHTML(ST.memory, true)", memory_state(watching.clone())));
    assert!(text.contains("Agents use 1.2 of 6.1 GB. Each agent may use up to 3.0 GB."), "{text}");
    assert!(text.contains("This computer cannot limit a program's memory by itself, so the factory watches the programs \
                           and stops one that takes too much."), "{text}");
    // Hidden: for a dry run, for mode off, for no answer from an older server.
    assert_eq!(page_str("memoryHTML(ST.memory, false)", memory_state(watching)), "");
    let off = json!({"mode": "off"});
    assert_eq!(page_str("memoryHTML(ST.memory, true)", memory_state(off)), "");
    assert_eq!(page_str("memoryHTML(ST.memory, true)", memory_state(Value::Null)), "");
}

#[test]
fn test_the_overview_shows_the_memory_card_only_for_a_live_order() {
    if !node_ready() {
        return;
    }
    let site = site();
    let oid = site.order();
    let spec = site.get(&format!("/api/orders/{oid}/spec")).json();
    let snap = site.get(&format!("/api/orders/{oid}/snapshot")).json();
    let memory = limits(json!([]), json!([]), 0, Value::Null);
    for (live, shown) in [(true, true), (false, false)] {
        let state = json!({"bp": site.get("/api/blueprint").json(), "spec": spec, "snap": snap, "memory": memory,
                           "order": {"name": "Order", "status": "running", "form": {"targets": {}}, "live": live},
                           "orderId": oid, "loops": [], "events": []});
        let card = page_dom("(updateOverview(), EL['#ov-memory-card'].hidden)", state.clone());
        assert_eq!(card, json!(!shown), "live {live}");
        let inside = page_dom("(updateOverview(), EL['#ov-memory'].innerHTML)", state);
        assert_eq!(inside.as_str().unwrap().contains("Agents use 1.2 of 6.1 GB"), shown);
    }
}

#[test]
fn test_the_automatic_memory_sentence_is_shown_only_when_both_fields_are_zero() {
    if !node_ready() {
        return;
    }
    let memory = json!({"total_gb": 6.1, "per_agent_gb": 3.0});
    assert_eq!(page_str("automaticText({memory_limit_gb: 0, agent_memory_gb: 0})", json!({"memory": memory.clone()})),
               "Automatic is 6.1 GB for all and 3.0 GB per agent on this computer.");
    assert_eq!(page_str("automaticText({memory_limit_gb: 4, agent_memory_gb: 0})", json!({"memory": memory.clone()})), "");
    assert_eq!(page_str("automaticText({memory_limit_gb: 0, agent_memory_gb: 0})", json!({"memory": null})), "");
}

#[test]
fn test_the_settings_form_sends_the_memory_fields_and_refuses_a_bad_number() {
    if !node_ready() {
        return;
    }
    // The fields as the form holds them: the key of each is its selector, as readSettingsForm asks for it.
    let fields = |memory: &str, per_agent: &str| json!({
        r#"[name="pool_size"]"#: {"value": "3"}, r#"[name="approaches"]"#: {"value": "2"},
        r#"[name="max_tries"]"#: {"value": "4"}, r#"[name="order_cap_usd"]"#: {"value": "0"},
        r#"[name="cap_usd"]"#: {"value": "2.5"}, r#"[name="foundry"]"#: {"value": "dryrun"},
        r#"[name="memory_limit_gb"]"#: {"value": memory}, r#"[name="agent_memory_gb"]"#: {"value": per_agent},
        r#"[name="approaches_in_turn"]"#: {"checked": true}, r#"[name="autostart"]"#: {"checked": false},
        r#"[name="maker-type"]"#: {"value": "dryrun"}, r#"[name="maker-model"]"#: {"value": ""},
        r#"[name="maker-family"]"#: {"value": ""}, r#"[name="checker-type"]"#: {"value": "dryrun"},
        r#"[name="checker-model"]"#: {"value": ""}, r#"[name="checker-family"]"#: {"value": ""},
    });
    let run = |form: Value| page_dom(
        "(() => { const F = ST.form; EL['#settings-fields'] = {querySelector: s => F[s]};\
         try { return readSettingsForm(); } catch (e) { return 'ERR: ' + e.message; } })()",
        json!({"settings": {"maker": {}, "checker": {}, "council": []}, "form": form}));
    let sent = run(fields("6.5", "0"));
    assert_eq!(sent["memory_limit_gb"], json!(6.5));
    assert_eq!(sent["agent_memory_gb"], json!(0));
    assert_eq!(sent["approaches_in_turn"], json!(true));
    assert_eq!(sent["pool_size"], json!(3));
    assert_eq!(run(fields("-1", "0")), json!("ERR: Memory for all agents together must be a number, 0 or more."));
    assert_eq!(run(fields("6", "")), json!("ERR: Memory per agent must be a number, 0 or more."));
}

#[test]
fn test_the_start_box_says_one_after_another_only_for_several_approaches_in_turn() {
    if !node_ready() {
        return;
    }
    let bp = site().get("/api/blueprint").json();
    let line = |approaches: u64, in_turn: bool| page(
        &format!("startLines({{pool_size: 10, approaches: {approaches}, cap_usd: 5, order_cap_usd: 0, \
                  approaches_in_turn: {in_turn}}})[0]"), json!({"bp": bp}));
    assert_eq!(line(3, true), json!("Loops working at once: 10. Approaches each try makes: 3, one after another."));
    assert_eq!(line(1, true), json!("Loops working at once: 10. Approaches each try makes: 1."));
    assert_eq!(line(3, false), json!("Loops working at once: 10. Approaches each try makes: 3."));
}

#[test]
fn test_a_paused_order_with_a_note_shows_it_as_a_banner() {
    if !node_ready() {
        return;
    }
    let note = "The factory stopped while a live order ran. Press Start to go on.";
    let snap = json!({"finished": false});
    let html = page_str("overBanner(ST.snap, ST.order)", json!({"snap": snap, "order": {"status": "paused", "note": note}}));
    assert!(words(&html).contains(&format!("Paused. {note}")), "{html}");
    let none = page_str("overBanner(ST.snap, ST.order)", json!({"snap": snap, "order": {"status": "paused"}}));
    assert_eq!(none, "");
}

#[test]
fn test_the_not_answering_notice_says_how_to_start_the_factory_again() {
    if !node_ready() {
        return;
    }
    let src = std::fs::read_to_string(app_js()).unwrap();
    assert!(src.contains("The factory is not answering. This page keeps trying every second. \
                          If you closed it, start it again with ./run.sh in the project folder."), "the notice text");
}

#[test]
fn test_the_settings_fields_are_in_four_groups_and_the_automatic_line_sits_in_the_memory_group() {
    if !node_ready() {
        return;
    }
    let settings = json!({"pool_size": 3, "approaches": 3, "max_tries": 4, "order_cap_usd": 0, "cap_usd": 5,
                          "memory_limit_gb": 0, "agent_memory_gb": 0, "approaches_in_turn": true, "autostart": false,
                          "foundry": "dryrun", "sandbox": "auto", "maker": {"type": "dryrun"},
                          "checker": {"type": "dryrun"}, "council": []});
    let html = page_str("settingsFieldsHTML(ST.settings)", json!({"settings": settings}));
    let at = |text: &str| html.find(text).unwrap_or_else(|| panic!("no {text}"));
    let (work, spending) = (at("<legend class=\"d-label\">Work</legend>"), at("<legend class=\"d-label\">Spending</legend>"));
    let memory = at("<legend class=\"d-label\">Memory of this computer</legend>");
    let safety = at("<legend class=\"d-label\">Safety and foundry</legend>");
    let maker = at("Maker (writes the design)");
    assert!(work < spending && spending < memory && memory < safety && safety < maker, "{html}");
    let auto = at(r#"id="memory-auto""#);
    assert!(memory < auto && auto < safety, "the automatic line is in the memory group");
    assert!(words(&html).contains("With a Claude plan you get no bill for the agents. The dollars are an estimate of their \
                                   work, which counts towards your plan's usage limits."));
    assert!(words(&html).contains("Make approaches one after another (uses less money and memory)"));
    for name in ["pool_size", "approaches", "max_tries", "approaches_in_turn", "autostart", "order_cap_usd", "cap_usd",
                 "memory_limit_gb", "agent_memory_gb", "sandbox", "foundry"] {
        assert!(html.contains(&format!(r#"name="{name}""#)), "the field {name}");
    }
}

#[test]
fn test_the_claude_estimate_line_is_for_a_live_order_with_a_claude_agent_only() {
    if !node_ready() {
        return;
    }
    let site = site();
    let oid = site.order();
    let spec = site.get(&format!("/api/orders/{oid}/spec")).json();
    let snap = site.get(&format!("/api/orders/{oid}/snapshot")).json();
    let bp = site.get("/api/blueprint").json();
    let estimate = "An estimate. With a Claude plan you get no bill: it counts towards your plan's usage limits.";
    let cases = [
        (true, json!({"maker": {"type": "claude-code"}, "checker": {"type": "dryrun"}}), true),
        (true, json!({"maker": {"type": "dryrun"}, "checker": {"type": "claude-code"}}), true),
        (true, json!({"maker": {"type": "command"}, "checker": {"type": "command"}}), false),
        (false, json!({"maker": {"type": "claude-code"}, "checker": {"type": "claude-code"}}), false),
    ];
    for (live, settings, shown) in cases {
        let state = json!({"bp": bp, "spec": spec, "snap": snap, "orderId": oid, "loops": [], "events": [],
                           "order": {"name": "Order", "status": "running", "form": {"targets": {}},
                                     "live": live, "settings": settings}});
        let html = page_dom("(updateOverview(), EL['#ov-order'].innerHTML)", state);
        assert_eq!(words(html.as_str().unwrap()).contains(estimate), shown, "live {live}, {settings}");
    }
}

#[test]
fn test_idle_loops_say_what_the_order_is_doing() {
    if !node_ready() {
        return;
    }
    let site = site();
    let oid = site.order();
    let spec = site.get(&format!("/api/orders/{oid}/spec")).json();
    let snap = site.get(&format!("/api/orders/{oid}/snapshot")).json();
    let bp = site.get("/api/blueprint").json();
    for (status, said) in [("running", "idle, waiting for a ready task"), ("paused", "idle: this order is paused"),
                           ("finished", "idle: this order is finished")] {
        let state = json!({"bp": bp, "spec": spec, "snap": snap, "orderId": oid, "loops": [{"loop": "loop-01"}],
                           "events": [], "order": {"name": "Order", "status": status, "form": {"targets": {}}}});
        let html = page_dom("(updateOverview(), EL['#ov-loops'].innerHTML)", state);
        assert!(words(html.as_str().unwrap()).contains(said), "{status}");
    }
}
