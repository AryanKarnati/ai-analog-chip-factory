//! Tests for council.rs (DESIGN.md §5.0, §6.3). Uses a fake backend and a real store in memory; no model is called.

use super::*;
use factory_core::contracts::AgentBackend;
use factory_core::util::Signal;
use regex::Regex;
use std::collections::HashMap;
use std::sync::Mutex;

const OPTIONS: [&str; 3] = ["z-option", "y-option", "x-option"]; // deliberately not alphabetical

type Calls = Arc<Mutex<Vec<(String, AgentCall)>>>;

/// How one seat behaves. Steps are "answer", "rank", "vote". `prio` ranks answers by the choice they show (lower first).
#[derive(Clone, Default)]
struct Seat {
    choice: String,
    argument: String,
    second: String,
    against: String,
    vote: String,
    reopen: Vec<String>,
    prio: Vec<(String, i64)>,
    fail: Vec<String>,
    raise: Vec<String>,
    unavailable: Vec<String>,
    reason: Option<String>,
    retry_at: Option<f64>,
    cost: f64,
}

fn seat(choice: &str, argument: &str, vote: &str) -> Seat {
    Seat {
        choice: choice.into(),
        argument: argument.into(),
        vote: vote.into(),
        ..Default::default()
    }
}

fn prio(list: &[(&str, i64)]) -> Vec<(String, i64)> {
    list.iter().map(|(o, p)| (o.to_string(), *p)).collect()
}

fn steps(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| s.to_string()).collect()
}

/// Seats by family: "fam-1", "fam-2", ...
type Behaviour = HashMap<String, Seat>;

fn family(i: usize) -> String {
    format!("fam-{i}")
}

fn behaviour(list: Vec<(usize, Seat)>) -> Behaviour {
    list.into_iter().map(|(i, s)| (family(i), s)).collect()
}

struct Fake {
    family: String,
    seat: Seat,
    calls: Calls,
}

fn step_of(call: &AgentCall) -> String {
    call.meta
        .get("council_step")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

/// The choice the prompt shows under one label: "Answer B:\n  choice: x-option\n".
fn choice_in_prompt(prompt: &str, label: &str) -> String {
    let re = Regex::new(&format!(r"Answer {label}:\n  choice: (.*)\n")).expect("a valid pattern");
    let caps = re.captures(prompt).unwrap_or_else(|| panic!("label {label} not in prompt"));
    caps[1].trim().to_string()
}

impl AgentBackend for Fake {
    fn name(&self) -> &str {
        "fake"
    }

    fn family(&self) -> &str {
        &self.family
    }

    fn run(&self, call: &AgentCall, _on_event: Option<&(dyn Fn(&str) + Sync)>) -> AgentResult {
        self.calls.lock().unwrap().push((self.family.clone(), call.clone()));
        let step = step_of(call);
        let s = &self.seat;
        if s.raise.contains(&step) {
            panic!("seat exploded");
        }
        if s.fail.contains(&step) {
            return AgentResult {
                ok: false,
                error: Some("seat failed".into()),
                cost_usd: s.cost,
                ..Default::default()
            };
        }
        if s.unavailable.contains(&step) {
            let reason = s.reason.clone().unwrap_or_else(|| "Usage limit reached.".into());
            return AgentResult {
                ok: false,
                error: Some(reason),
                cost_usd: s.cost,
                unavailable: true,
                retry_at: s.retry_at,
                ..Default::default()
            };
        }
        let data = match step.as_str() {
            "answer" => json!({"choice": s.choice, "argument": s.argument, "second": s.second, "against": s.against}),
            "rank" => {
                let labels: Vec<String> = call.meta["labels"]
                    .as_array()
                    .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
                    .unwrap_or_default();
                let rank = |lab: &String| {
                    let choice = choice_in_prompt(&call.prompt, lab);
                    s.prio.iter().find(|(o, _)| *o == choice).map_or(99, |(_, p)| *p)
                };
                let mut ranking = labels.clone();
                ranking.sort_by_key(rank);
                json!({"ranking": ranking})
            }
            "vote" => json!({"choice": s.vote, "reopen": s.reopen}),
            other => panic!("unexpected step {other}"),
        };
        AgentResult {
            ok: true,
            data: Some(data),
            cost_usd: s.cost,
            ..Default::default()
        }
    }
}

struct Harness {
    council: Council,
    store: Arc<Store>,
    calls: Calls,
    _dir: tempfile::TempDir,
}

fn harness(behaviour: Behaviour) -> Harness {
    let calls: Calls = Arc::new(Mutex::new(Vec::new()));
    let store = Arc::new(Store::memory().unwrap());
    let dir = tempfile::tempdir().unwrap();
    let fake_calls = calls.clone();
    let backends: BackendFactory = Arc::new(
        move |cfg: &AgentConfig, _settings: &Settings| -> Result<Arc<dyn AgentBackend>> {
            let seat = behaviour
                .get(&cfg.family)
                .cloned()
                .ok_or_else(|| Error::other("no behaviour for this seat"))?;
            Ok(Arc::new(Fake {
                family: cfg.family.clone(),
                seat,
                calls: fake_calls.clone(),
            }))
        },
    );
    let council = Council::new(store.clone(), dir.path(), backends);
    Harness {
        council,
        store,
        calls,
        _dir: dir,
    }
}

fn seats(n: usize) -> Vec<AgentConfig> {
    (1..=n).map(|i| AgentConfig::new("fake", None, &family(i))).collect()
}

fn options(list: &[&str]) -> Vec<String> {
    list.iter().map(|o| o.to_string()).collect()
}

fn decide_with(h: &Harness, seats: &[AgentConfig], opts: &[String], question: &str, order: &str, task: &str) -> Result<Value> {
    let settings = Settings::default();
    let q = Question {
        order_id: order,
        task_id: task,
        question,
        options: opts,
        context: "some context",
        seats,
        settings: &settings,
        cancel: None,
    };
    h.council.decide(&q)
}

/// A decision that is cancelled: `cancel` is set before the question is put.
fn decide_cancelled(h: &Harness, seats: &[AgentConfig], cancel: Arc<Signal>) -> Result<Value> {
    let settings = Settings::default();
    let opts = options(&OPTIONS);
    let q = Question {
        order_id: "order-1",
        task_id: "task-1",
        question: "Which option?",
        options: &opts,
        context: "some context",
        seats,
        settings: &settings,
        cancel: Some(cancel),
    };
    h.council.decide(&q)
}

fn decide(h: &Harness, seats: &[AgentConfig]) -> Value {
    decide_with(h, seats, &options(&OPTIONS), "Which option?", "order-1", "task-1").expect("the council decides")
}

fn answers(rec: &Value) -> Vec<Value> {
    rec["answers"].as_array().cloned().unwrap_or_default()
}

fn label_of(rec: &Value, seat_no: u64) -> String {
    answers(rec)
        .iter()
        .find(|a| a["seat"] == seat_no)
        .and_then(|a| a["label"].as_str().map(str::to_string))
        .unwrap_or_default()
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-9
}

fn calls_of(h: &Harness) -> Vec<(String, AgentCall)> {
    h.calls.lock().unwrap().clone()
}

#[test]
fn test_majority_wins_and_tripwire_is_a_losing_argument() {
    let h = harness(behaviour(vec![
        (1, seat("y-option", "argument from seat one", "y-option")),
        (2, seat("y-option", "argument from seat two", "y-option")),
        (3, seat("x-option", "argument from seat three", "x-option")),
    ]));
    let rec = decide(&h, &seats(3));
    assert_eq!(rec["choice"], "y-option");
    let argument = rec["argument"].as_str().unwrap_or_default();
    assert!(argument == "argument from seat one" || argument == "argument from seat two");
    assert_eq!(rec["tripwire"], "argument from seat three");
    assert_eq!(rec["reopen"], json!([]));
}

#[test]
fn test_reopen_is_the_union_of_the_winners_lists() {
    let h = harness(behaviour(vec![
        (
            1,
            Seat {
                reopen: steps(&["task-a", "task-b"]),
                ..seat("x-option", "a", "x-option")
            },
        ),
        (
            2,
            Seat {
                reopen: steps(&["task-b"]),
                ..seat("x-option", "b", "x-option")
            },
        ),
        (
            3,
            Seat {
                reopen: steps(&["task-loser"]),
                ..seat("z-option", "c", "z-option")
            },
        ),
    ]));
    let rec = decide(&h, &seats(3));
    assert_eq!(rec["choice"], "x-option");
    assert_eq!(rec["reopen"], json!(["task-a", "task-b"]));
}

#[test]
fn test_tie_is_broken_by_borda_points_not_option_order() {
    // Each seat votes for its own answer, so every option has one vote.
    // Every seat prefers x > y > z. Borda over the others: x gets 2 points, y 1, z 0.
    let p = prio(&[("x-option", 0), ("y-option", 1), ("z-option", 2)]);
    let h = harness(behaviour(vec![
        (
            1,
            Seat {
                prio: p.clone(),
                ..seat("z-option", "argument z", "z-option")
            },
        ),
        (
            2,
            Seat {
                prio: p.clone(),
                ..seat("y-option", "argument y", "y-option")
            },
        ),
        (
            3,
            Seat {
                prio: p.clone(),
                ..seat("x-option", "argument x", "x-option")
            },
        ),
    ]));
    // Option order is z, y, x, so a tie broken by option order would pick z; Borda must pick x.
    let rec = decide_with(
        &h,
        &seats(3),
        &options(&["z-option", "y-option", "x-option"]),
        "Which option?",
        "order-1",
        "task-1",
    )
    .expect("the council decides");
    assert_eq!(rec["choice"], "x-option");
    assert_eq!(rec["argument"], "argument x");
    // The best losing argument is the one ranked higher: y had 1 point, z had 0.
    assert_eq!(rec["tripwire"], "argument y");
}

#[test]
fn test_tripwire_is_the_best_ranked_losing_argument() {
    let p = prio(&[("y-option", 0), ("x-option", 1), ("z-option", 2)]);
    let h = harness(behaviour(vec![
        (
            1,
            Seat {
                prio: p.clone(),
                ..seat("x-option", "the winner", "x-option")
            },
        ),
        (
            2,
            Seat {
                prio: p.clone(),
                ..seat("x-option", "also the winner", "x-option")
            },
        ),
        (
            3,
            Seat {
                prio: p.clone(),
                ..seat("y-option", "best losing argument", "y-option")
            },
        ),
    ]));
    let rec = decide(&h, &seats(3));
    assert_eq!(rec["choice"], "x-option");
    assert_eq!(rec["tripwire"], "best losing argument");
}

#[test]
fn test_even_seats_are_dropped_to_odd() {
    let h = harness(behaviour(
        (1..=4)
            .map(|i| (i, seat("x-option", &format!("arg {i}"), "x-option")))
            .collect(),
    ));
    let rec = decide(&h, &seats(4));
    let families: std::collections::BTreeSet<String> = calls_of(&h).into_iter().map(|(fam, _)| fam).collect();
    let expected: std::collections::BTreeSet<String> = ["fam-1", "fam-2", "fam-3"].iter().map(|s| s.to_string()).collect();
    assert!(!families.contains("fam-4"));
    assert_eq!(families, expected);
    assert_eq!(answers(&rec).len(), 3);
    assert_eq!(rec["votes"].as_array().map(Vec::len), Some(3));
}

#[test]
fn test_one_failed_seat_is_excluded_and_the_others_decide() {
    for failure in ["result", "raise", "no-option"] {
        let failed_seat = match failure {
            "result" => Seat {
                fail: steps(&["answer"]),
                ..seat("y-option", "failed loser", "y-option")
            },
            "raise" => Seat {
                raise: steps(&["answer"]),
                ..seat("y-option", "failed loser", "y-option")
            },
            _ => seat("banana", "failed loser", "y-option"), // names no option
        };
        let h = harness(behaviour(vec![
            (1, seat("x-option", "argument x", "x-option")),
            (2, failed_seat),
            (3, seat("x-option", "argument x3", "x-option")),
        ]));
        let rec = decide(&h, &seats(3));

        assert_eq!(rec["choice"], "x-option", "{failure}");
        let failed: Vec<Value> = answers(&rec).into_iter().filter(|a| a["failed"] == true).collect();
        assert_eq!(failed.len(), 1, "{failure}");
        assert_eq!(failed[0]["seat"], 2);
        assert!(failed[0]["choice"].is_null());
        assert_eq!(failed[0]["argument"], NO_ANSWER);
        let why = failed[0]["why"].as_str().expect("a reason");
        match failure {
            "raise" => assert_eq!(why, "The call broke off."),
            "no-option" => assert_eq!(why, "It named none of the options."),
            _ => assert!(!why.is_empty() && why != "The call broke off." && why != "It named none of the options.", "{why}"),
        }
        let failed_label = failed[0]["label"].as_str().unwrap_or_default().to_string();
        // The failed seat does not rank, is not ranked, does not vote and cannot be the tripwire.
        let rankings = rec["rankings"].as_object().cloned().unwrap_or_default();
        assert!(!rankings.contains_key(&failed_label));
        assert!(
            rankings
                .values()
                .all(|r| !r.as_array().unwrap_or(&vec![]).iter().any(|l| l == &failed_label))
        );
        let votes = rec["votes"].as_array().cloned().unwrap_or_default();
        assert_eq!(votes.len(), 2);
        assert!(votes.iter().all(|v| v["seat"] != 2));
        assert_eq!(rec["tripwire"], "");
        assert!(
            !calls_of(&h)
                .iter()
                .any(|(_, c)| { (step_of(c) == "rank" || step_of(c) == "vote") && c.meta.get("seat") == Some(&json!(2)) })
        );
    }
}

#[test]
fn test_failed_seat_gets_no_borda_points() {
    // Seat 2 would be the best-ranked loser if it counted. It failed, so the tripwire must be empty.
    let p = prio(&[("y-option", 0), ("x-option", 1), ("z-option", 2)]);
    let h = harness(behaviour(vec![
        (
            1,
            Seat {
                prio: p.clone(),
                ..seat("x-option", "winner one", "x-option")
            },
        ),
        (
            2,
            Seat {
                prio: p.clone(),
                ..seat("banana", "ignored", "y-option")
            },
        ),
        (
            3,
            Seat {
                prio: p.clone(),
                ..seat("x-option", "winner three", "x-option")
            },
        ),
    ]));
    let rec = decide(&h, &seats(3));
    assert_eq!(rec["choice"], "x-option");
    assert_eq!(rec["tripwire"], "");
    let argument = rec["argument"].as_str().unwrap_or_default();
    assert!(argument == "winner one" || argument == "winner three");
}

#[test]
fn test_two_failed_seats_mean_no_quorum() {
    let h = harness(behaviour(vec![
        (
            1,
            Seat {
                fail: steps(&["answer"]),
                ..seat("x-option", "a", "x-option")
            },
        ),
        (
            2,
            Seat {
                raise: steps(&["answer"]),
                ..seat("x-option", "b", "x-option")
            },
        ),
        (3, seat("x-option", "c", "x-option")),
    ]));
    let rec = decide(&h, &seats(3));
    assert!(rec["choice"].is_null());
    assert_eq!(rec["argument"], NO_QUORUM);
    assert_eq!(NO_QUORUM, "The council could not reach a quorum.");
    assert_eq!(rec["tripwire"], "");
    assert_eq!(rec["reopen"], json!([]));
    assert_eq!(rec["votes"], json!([]));
    assert_eq!(rec["rankings"], json!({}));
    assert!(!calls_of(&h).iter().any(|(_, c)| step_of(c) == "rank" || step_of(c) == "vote"));
    assert_eq!(rec["id"], 1);
    let stored = h.store.council("order-1", None).expect("the store reads");
    assert_eq!(stored.len(), 1);
    assert!(stored[0]["choice"].is_null());
}

#[test]
fn test_a_failed_vote_is_dropped_not_counted_for_the_first_option() {
    let h = harness(behaviour(vec![
        (1, seat("x-option", "a", "x-option")),
        (
            2,
            Seat {
                fail: steps(&["vote"]),
                ..seat("x-option", "b", "x-option")
            },
        ),
        (3, seat("x-option", "c", "x-option")),
    ]));
    let rec = decide(&h, &seats(3));
    let votes = rec["votes"].as_array().cloned().unwrap_or_default();
    assert_eq!(votes.len(), 2);
    assert!(votes.iter().all(|v| v["seat"] != 2));
    assert!(votes.iter().all(|v| v["choice"] != OPTIONS[0]));
    assert_eq!(rec["choice"], "x-option");
}

#[test]
fn test_a_vote_naming_no_option_is_dropped() {
    let h = harness(behaviour(vec![
        (1, seat("x-option", "a", "x-option")),
        (2, seat("x-option", "b", "banana")),
        (3, seat("x-option", "c", "x-option")),
    ]));
    let rec = decide(&h, &seats(3));
    let seat_nos: Vec<Value> = rec["votes"]
        .as_array()
        .unwrap_or(&vec![])
        .iter()
        .map(|v| v["seat"].clone())
        .collect();
    assert_eq!(seat_nos, vec![json!(1), json!(3)]);
    assert_eq!(rec["choice"], "x-option");
}

#[test]
fn test_no_quorum_after_the_vote_step() {
    let h = harness(behaviour(vec![
        (
            1,
            Seat {
                fail: steps(&["vote"]),
                ..seat("x-option", "a", "x-option")
            },
        ),
        (
            2,
            Seat {
                fail: steps(&["vote"]),
                ..seat("x-option", "b", "x-option")
            },
        ),
        (3, seat("x-option", "c", "x-option")),
    ]));
    let rec = decide(&h, &seats(3));
    assert!(rec["choice"].is_null());
    assert_eq!(rec["argument"], NO_QUORUM);
    assert_eq!(rec["tripwire"], "");
    assert_eq!(rec["reopen"], json!([]));
    assert_eq!(h.store.council("order-1", None).map(|v| v.len()).unwrap_or(0), 1);
}

#[test]
fn test_one_failed_ranking_leaves_that_seat_out_of_the_points() {
    let h = harness(behaviour(vec![
        (
            1,
            Seat {
                fail: steps(&["rank"]),
                ..seat("x-option", "a", "x-option")
            },
        ),
        (2, seat("x-option", "b", "x-option")),
        (3, seat("y-option", "c", "y-option")),
    ]));
    let rec = decide(&h, &seats(3));
    assert_eq!(rec["rankings"].as_object().map(|m| m.len()), Some(2));
    assert!(
        !rec["rankings"]
            .as_object()
            .unwrap_or(&Map::new())
            .contains_key(&label_of(&rec, 1))
    );
    assert_eq!(rec["choice"], "x-option");
}

#[test]
fn test_cost_usd_is_the_sum_of_every_seat_call() {
    // Seat 1 costs 0.10 a call, seat 2 0.20, seat 3 0.30. Seat 2 fails its answer: one call only.
    let h = harness(behaviour(vec![
        (
            1,
            Seat {
                cost: 0.10,
                ..seat("x-option", "a", "x-option")
            },
        ),
        (
            2,
            Seat {
                cost: 0.20,
                fail: steps(&["answer"]),
                ..seat("x-option", "b", "x-option")
            },
        ),
        (
            3,
            Seat {
                cost: 0.30,
                ..seat("x-option", "c", "x-option")
            },
        ),
    ]));
    let rec = decide(&h, &seats(3));
    let cost = rec["cost_usd"].as_f64().unwrap_or(f64::NAN);
    assert!(close(cost, 3.0 * 0.10 + 0.20 + 3.0 * 0.30), "{cost}");
    let stored = h.store.council("order-1", None).unwrap_or_default();
    assert!(close(stored[0]["cost_usd"].as_f64().unwrap_or(f64::NAN), cost));
}

#[test]
fn test_cost_usd_is_returned_on_no_quorum() {
    let h = harness(behaviour(vec![
        (
            1,
            Seat {
                cost: 0.5,
                fail: steps(&["answer"]),
                ..seat("x-option", "a", "x-option")
            },
        ),
        (
            2,
            Seat {
                cost: 0.25,
                fail: steps(&["answer"]),
                ..seat("x-option", "b", "x-option")
            },
        ),
        (
            3,
            Seat {
                cost: 0.125,
                ..seat("x-option", "c", "x-option")
            },
        ),
    ]));
    let rec = decide(&h, &seats(3));
    assert!(rec["choice"].is_null());
    assert!(close(rec["cost_usd"].as_f64().unwrap_or(f64::NAN), 0.875));
}

#[test]
fn test_rank_prompts_never_reveal_the_seat() {
    let h = harness(behaviour(vec![
        (1, seat("x-option", "a", "x-option")),
        (2, seat("y-option", "b", "y-option")),
        (3, seat("z-option", "c", "z-option")),
    ]));
    decide(&h, &seats(3));
    let calls = calls_of(&h);
    let rank_calls: Vec<&(String, AgentCall)> = calls.iter().filter(|(_, c)| step_of(c) == "rank").collect();
    assert_eq!(rank_calls.len(), 3);
    let shown_re = Regex::new(r"(?m)^Answer ([A-Z]+):").expect("a valid pattern");
    let mut all_labels: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for (fam, call) in rank_calls {
        assert!(!call.prompt.contains(fam.as_str()));
        assert!(!call.prompt.contains("fam-"));
        // Only the other two seats' answers are shown, under letters.
        let mut shown: Vec<String> = shown_re.captures_iter(&call.prompt).map(|c| c[1].to_string()).collect();
        assert_eq!(shown.len(), 2);
        shown.sort();
        let mut labels: Vec<String> = call.meta["labels"]
            .as_array()
            .unwrap_or(&vec![])
            .iter()
            .filter_map(|l| l.as_str().map(str::to_string))
            .collect();
        labels.sort();
        assert_eq!(shown, labels);
        all_labels.extend(labels);
    }
    assert_eq!(all_labels.into_iter().collect::<Vec<_>>(), vec!["A", "B", "C"]);
}

#[test]
fn test_labels_are_shuffled_but_stable_for_the_same_question() {
    let h = harness(behaviour(
        (1..=3)
            .map(|i| (i, seat("x-option", &format!("arg {i}"), "x-option")))
            .collect(),
    ));
    let pairs = |rec: &Value| -> Vec<(String, u64)> {
        answers(rec)
            .iter()
            .map(|a| {
                (
                    a["label"].as_str().unwrap_or_default().to_string(),
                    a["seat"].as_u64().unwrap_or(0),
                )
            })
            .collect()
    };
    let first =
        decide_with(&h, &seats(3), &options(&OPTIONS), "Which option?", "order-1", "same-task").expect("the council decides");
    let second =
        decide_with(&h, &seats(3), &options(&OPTIONS), "Which option?", "order-1", "same-task").expect("the council decides");
    assert_eq!(pairs(&first), pairs(&second));
}

#[test]
fn test_record_is_stored_and_returned_with_id() {
    let h = harness(behaviour(vec![
        (1, seat("x-option", "a", "x-option")),
        (2, seat("x-option", "b", "x-option")),
        (3, seat("y-option", "c", "y-option")),
    ]));
    let rec = decide_with(&h, &seats(3), &options(&OPTIONS), "Pick?", "order-9", "task-7").expect("decides");
    assert_eq!(rec["id"], 1);
    let stored = h.store.council("order-9", Some("task-7")).unwrap_or_default();
    assert_eq!(stored.len(), 1);
    let stored = &stored[0];
    assert_eq!(stored["question"], "Pick?");
    assert_eq!(stored["options"], json!(OPTIONS));
    for key in [
        "question", "options", "answers", "rankings", "votes", "choice", "argument", "tripwire", "reopen", "cost_usd",
    ] {
        assert!(stored.get(key).is_some(), "{key}");
    }
    let families: std::collections::BTreeSet<String> = answers(stored)
        .iter()
        .filter_map(|a| a["family"].as_str().map(str::to_string))
        .collect();
    assert_eq!(families, ["fam-1", "fam-2", "fam-3"].iter().map(|s| s.to_string()).collect());
    let keys = ["label", "seat", "family", "choice", "argument", "second", "against", "failed"];
    for a in answers(stored) {
        let object = a.as_object().cloned().unwrap_or_default();
        assert_eq!(object.len(), keys.len());
        assert!(keys.iter().all(|k| object.contains_key(*k)));
        assert_eq!(a["failed"], false);
    }
    assert_eq!(stored["rankings"].as_object().map(|m| m.len()), Some(3));
}

#[test]
fn test_pick_option_maps_choices_to_options() {
    let opts = options(&["more budget", "another approach", "park the order"]);
    assert_eq!(pick_option("More Budget", &opts).as_deref(), Some("more budget"));
    assert_eq!(
        pick_option("I would choose another approach, clearly", &opts).as_deref(),
        Some("another approach")
    );
    assert_eq!(pick_option("something else entirely", &opts), None);
    assert_eq!(pick_option("", &opts), None);
}

#[test]
fn test_one_seat_out_of_service_is_excluded_and_the_others_decide() {
    let h = harness(behaviour(vec![
        (1, seat("x-option", "a", "x-option")),
        (
            2,
            Seat {
                unavailable: steps(&["answer"]),
                ..seat("x-option", "b", "x-option")
            },
        ),
        (3, seat("x-option", "c", "x-option")),
    ]));
    let rec = decide(&h, &seats(3));
    assert_eq!(rec["choice"], "x-option");
    let failed_seats: Vec<Value> = answers(&rec)
        .iter()
        .filter(|a| a["failed"] == true)
        .map(|a| a["seat"].clone())
        .collect();
    assert_eq!(failed_seats, vec![json!(2)]);
    assert_eq!(h.store.council("order-1", None).map(|v| v.len()).unwrap_or(0), 1);
}

#[test]
fn test_seats_out_of_service_without_quorum_raise_unavailable_and_store_nothing() {
    let h = harness(behaviour(vec![
        (
            1,
            Seat {
                cost: 0.5,
                unavailable: steps(&["answer"]),
                reason: Some("Usage limit reached.".into()),
                retry_at: Some(1_900_000_000.0),
                ..seat("x-option", "a", "x-option")
            },
        ),
        (
            2,
            Seat {
                cost: 0.25,
                unavailable: steps(&["answer"]),
                reason: Some("Not logged in.".into()),
                retry_at: Some(1_900_000_500.0),
                ..seat("x-option", "b", "x-option")
            },
        ),
        (
            3,
            Seat {
                cost: 0.125,
                ..seat("x-option", "c", "x-option")
            },
        ),
    ]));
    match decide_with(&h, &seats(3), &options(&OPTIONS), "Which option?", "order-1", "task-1") {
        Err(Error::Unavailable {
            reason,
            retry_at,
            cost_usd,
        }) => {
            assert_eq!(reason, "Usage limit reached.");
            assert_eq!(retry_at, Some(1_900_000_500.0));
            assert!(close(cost_usd, 0.875));
        }
        other => panic!("expected Unavailable, got {other:?}"),
    }
    assert_eq!(h.store.council("order-1", None).map(|v| v.len()).unwrap_or(1), 0);
}

#[test]
fn test_vote_step_out_of_service_raises_unavailable() {
    let h = harness(behaviour(vec![
        (
            1,
            Seat {
                unavailable: steps(&["vote"]),
                reason: Some("Outage.".into()),
                retry_at: None,
                ..seat("x-option", "a", "x-option")
            },
        ),
        (
            2,
            Seat {
                unavailable: steps(&["vote"]),
                reason: Some("Outage.".into()),
                retry_at: None,
                ..seat("x-option", "b", "x-option")
            },
        ),
        (3, seat("x-option", "c", "x-option")),
    ]));
    match decide_with(&h, &seats(3), &options(&OPTIONS), "Which option?", "order-1", "task-1") {
        Err(Error::Unavailable { reason, retry_at, .. }) => {
            assert_eq!(reason, "Outage.");
            assert_eq!(retry_at, None);
        }
        other => panic!("expected Unavailable, got {other:?}"),
    }
    assert_eq!(h.store.council("order-1", None).map(|v| v.len()).unwrap_or(1), 0);
}

#[test]
fn test_a_wrong_seat_next_to_an_unavailable_one_waits() {
    // Seat 1 is out of service and seat 2 answers wrongly, so seat 3 is alone. Seat 1 can still make the quorum later.
    let h = harness(behaviour(vec![
        (
            1,
            Seat {
                unavailable: steps(&["answer"]),
                ..seat("x-option", "a", "x-option")
            },
        ),
        (
            2,
            Seat {
                fail: steps(&["answer"]),
                ..seat("x-option", "b", "x-option")
            },
        ),
        (3, seat("x-option", "c", "x-option")),
    ]));
    assert!(matches!(
        decide_with(&h, &seats(3), &options(&OPTIONS), "Which option?", "order-1", "task-1"),
        Err(Error::Unavailable { .. })
    ));
    assert_eq!(h.store.council("order-1", None).map(|v| v.len()).unwrap_or(1), 0);
}

#[test]
fn test_web_is_off_for_every_seat_call() {
    let h = harness(behaviour((1..=3).map(|i| (i, seat("x-option", "a", "x-option"))).collect()));
    decide(&h, &seats(3));
    let calls = calls_of(&h);
    assert!(!calls.is_empty());
    assert!(calls.iter().all(|(_, c)| !c.web));
}

#[test]
fn test_each_answer_keeps_its_second_and_against() {
    let h = harness(behaviour(vec![
        (
            1,
            Seat {
                second: "x-option".into(),
                against: "too slow".into(),
                ..seat("y-option", "a", "y-option")
            },
        ),
        (2, seat("y-option", "b", "y-option")),
        (
            3,
            Seat {
                second: "x-option".into(),
                ..seat("x-option", "c", "x-option")
            },
        ),
    ]));
    let rec = decide(&h, &seats(3));
    let by_seat = |n: u64| answers(&rec).into_iter().find(|a| a["seat"] == n).unwrap_or(Value::Null);
    assert_eq!(by_seat(1)["second"], "x-option");
    assert_eq!(by_seat(1)["against"], "too slow");
    assert_eq!(by_seat(2)["second"], "");
    assert_eq!(by_seat(2)["against"], "");
    assert_eq!(
        by_seat(3)["second"],
        "",
        "a second that is the seat's own choice is no fallback"
    );
}

#[test]
fn test_with_no_losing_answer_the_tripwire_is_the_against_of_a_backer() {
    let h = harness(behaviour(vec![
        (
            1,
            Seat {
                against: "the objection of seat one".into(),
                ..seat("x-option", "a", "x-option")
            },
        ),
        (2, seat("x-option", "b", "x-option")),
        (3, seat("x-option", "c", "x-option")),
    ]));
    let rec = decide(&h, &seats(3));
    assert_eq!(rec["choice"], "x-option");
    assert_eq!(rec["tripwire"], "the objection of seat one");
}

#[test]
fn test_the_runner_up_is_the_losing_option_with_the_most_votes() {
    let mut list: Vec<(usize, Seat)> = (1..=4).map(|i| (i, seat("x-option", &i.to_string(), "x-option"))).collect();
    list.push((5, seat("z-option", "5", "z-option")));
    list.push((6, seat("y-option", "6", "y-option")));
    list.push((7, seat("y-option", "7", "y-option")));
    let h = harness(behaviour(list));
    let rec = decide(&h, &seats(7));
    assert_eq!(rec["choice"], "x-option");
    assert_eq!(rec["runner_up"], "y-option", "two votes beat one");
}

#[test]
fn test_with_no_losing_option_the_runner_up_is_the_second_of_a_backer() {
    let h = harness(behaviour(vec![
        (
            1,
            Seat {
                second: "y-option".into(),
                ..seat("x-option", "a", "x-option")
            },
        ),
        (
            2,
            Seat {
                second: "y-option".into(),
                ..seat("x-option", "b", "x-option")
            },
        ),
        (
            3,
            Seat {
                second: "x-option".into(),
                ..seat("x-option", "c", "x-option")
            },
        ),
    ]));
    assert_eq!(decide(&h, &seats(3))["runner_up"], "y-option");
}

#[test]
fn test_a_second_that_is_the_winner_or_not_an_option_gives_no_runner_up() {
    let h = harness(behaviour(vec![
        (
            1,
            Seat {
                second: "x-option".into(),
                ..seat("x-option", "a", "x-option")
            },
        ),
        (
            2,
            Seat {
                second: "a made-up option".into(),
                ..seat("x-option", "b", "x-option")
            },
        ),
        (3, seat("x-option", "c", "x-option")),
    ]));
    assert_eq!(decide(&h, &seats(3))["runner_up"], "");
}

#[test]
fn test_a_council_without_quorum_has_no_runner_up() {
    let h = harness(behaviour(vec![
        (
            1,
            Seat {
                fail: steps(&["answer"]),
                ..seat("x-option", "a", "x-option")
            },
        ),
        (
            2,
            Seat {
                fail: steps(&["answer"]),
                ..seat("x-option", "b", "x-option")
            },
        ),
        (3, seat("x-option", "c", "x-option")),
    ]));
    let rec = decide(&h, &seats(3));
    assert!(rec["choice"].is_null());
    assert_eq!(rec["runner_up"], "");
}

fn plain_answer(label: &str, choice: &str) -> Answer {
    Answer {
        label: label.into(),
        seat: 1,
        family: "fam-1".into(),
        choice: Some(choice.into()),
        argument: label.into(),
        second: String::new(),
        against: String::new(),
        failed: false,
        why: None,
    }
}

#[test]
fn test_best_takes_the_first_of_equally_ranked_answers() {
    let a = plain_answer("A", "x-option");
    let b = plain_answer("B", "y-option");
    let tied: HashMap<String, i64> = [("A".to_string(), 2), ("B".to_string(), 2)].into_iter().collect();
    assert_eq!(best(&[&a, &b], &tied).map(|x| x.label.as_str()), Some("A"));
    let behind: HashMap<String, i64> = [("A".to_string(), 1), ("B".to_string(), 3)].into_iter().collect();
    assert_eq!(best(&[&a, &b], &behind).map(|x| x.label.as_str()), Some("B"));
}

#[test]
fn test_a_tie_between_options_goes_to_the_earlier_option() {
    // Two valid answers: each ranking holds one other answer, so no answer has Borda points. One vote for each of
    // y and x: the tie goes to the option that comes first in the list, y.
    let h = harness(behaviour(vec![
        (1, seat("x-option", "a", "x-option")),
        (2, seat("y-option", "b", "y-option")),
        (3, seat("banana", "c", "x-option")),
    ]));
    let rec = decide(&h, &seats(3));
    assert_eq!(rec["votes"].as_array().map(Vec::len), Some(2));
    assert_eq!(rec["choice"], "y-option");
}

#[test]
fn test_labels_are_shuffled_in_one_fixed_order_for_one_fixed_question() {
    // Python: random.Random("order-1|task-2|Which option?").shuffle([0, 1, 2]) gives [2, 0, 1]: seat 3 is A,
    // seat 1 is B, seat 2 is C. (task-1 would be the identity, which proves nothing.)
    let h = harness(behaviour(
        (1..=3)
            .map(|i| (i, seat("x-option", &format!("arg {i}"), "x-option")))
            .collect(),
    ));
    let rec = decide_with(&h, &seats(3), &options(&OPTIONS), "Which option?", "order-1", "task-2").expect("the council decides");
    assert_eq!(label_of(&rec, 3), "A");
    assert_eq!(label_of(&rec, 1), "B");
    assert_eq!(label_of(&rec, 2), "C");
}

#[test]
fn test_the_cost_sum_is_exact_as_python_writes_it() {
    // 0.1, 0.2 and 0.3 a call: the answers are python's sum (0.6); the rank and vote calls are added one by one (1.8)
    let h = harness(behaviour(vec![
        (
            1,
            Seat {
                cost: 0.1,
                ..seat("x-option", "a", "x-option")
            },
        ),
        (
            2,
            Seat {
                cost: 0.2,
                ..seat("x-option", "b", "x-option")
            },
        ),
        (
            3,
            Seat {
                cost: 0.3,
                ..seat("x-option", "c", "x-option")
            },
        ),
    ]));
    let rec = decide(&h, &seats(3));
    assert_eq!(rec["cost_usd"].as_f64(), Some(1.8));
}

#[test]
fn test_a_cancelled_council_records_nothing() {
    let h = harness(behaviour((1..=3).map(|i| (i, seat("x-option", "a", "x-option"))).collect()));
    let cancel = Arc::new(Signal::new());
    cancel.set();
    match decide_cancelled(&h, &seats(3), cancel) {
        Err(Error::LeaseLost(_)) => {}
        other => panic!("expected LeaseLost, got {other:?}"),
    }
    assert!(calls_of(&h).is_empty(), "no seat is asked once the run is cancelled");
    assert!(h.store.council("order-1", None).unwrap_or_default().is_empty());
}
