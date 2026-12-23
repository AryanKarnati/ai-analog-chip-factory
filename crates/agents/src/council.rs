//! The council (DESIGN.md §6.3): an odd number of model seats decides what no number can.
//!
//! Step 1: every seat answers alone (parallel). Step 2: answers get labels A, B, C... in a shuffled order and each seat
//! ranks the OTHER seats' answers without knowing who wrote them. Step 3: every seat votes.
//! Decision: most votes; ties go to the choice whose backing answers have the most Borda points; then option order.
//! Argument: the best-ranked answer backing the winner. Tripwire: the best-ranked answer backing a losing choice; when no
//! answer backs a losing choice, the "against" of the best-ranked answer backing the winner that has one (round 7).
//! Runner-up: the losing option with the most votes, then the most points, then the first in the list; when no option
//! lost a vote or an answer, the "second" of the best-ranked answer backing the winner (round 7).
//!
//! Quorum (DESIGN.md §5.0): only seats whose call returned ok with a valid answer count. A seat whose answer failed or
//! names no option is recorded with "failed": true and takes no part in ranking, voting, Borda points or the tripwire.
//! Quorum is more than half of the seats used; without it after the answer step or after the vote step, the record has
//! choice None and the argument NO_QUORUM.
//!
//! Service out (DESIGN.md §5.5 E): a seat whose call came back with result.unavailable (usage limit, login, outage) is
//! not a failed answer. When the good answers or votes make no quorum and such a seat is among the missing, decide
//! returns Error::Unavailable (the first such seat's reason, the latest retry_at, the spend so far) and stores nothing.

use crate::prompts::{council_answer_prompt, council_rank_prompt, council_vote_prompt};
use factory_core::contracts::{
    AgentCall, AgentConfig, AgentResult, BackendFactory, COUNCIL_ANSWER_SCHEMA, COUNCIL_RANK_SCHEMA, COUNCIL_VOTE_SCHEMA,
    Settings,
};
use factory_core::py;
use factory_core::pyrandom::Random;
use factory_core::store::Store;
use factory_core::util::Signal;
use factory_core::{Error, Result};
use indexmap::IndexMap;
use serde_json::{Map, Value, json};
use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub const NO_ANSWER: &str = "(no answer: error)";
pub use factory_core::contracts::NO_QUORUM;
const NO_SERVICE: &str = "The council's agent service is unavailable.";

/// One question for the council.
#[derive(Debug, Clone)]
pub struct Question<'a> {
    pub order_id: &'a str,
    pub task_id: &'a str,
    pub question: &'a str,
    pub options: &'a [String],
    pub context: &'a str,
    pub seats: &'a [AgentConfig],
    pub settings: &'a Settings,
    /// set by the lease keeper when the run is cancelled or its lease is lost: the council stops and records nothing
    pub cancel: Option<Arc<Signal>>,
}

/// What the task loop needs from a council. Tests hand in their own.
pub trait Decide: Send + Sync {
    /// The decision record (with its id). Error::Unavailable when too few seats could work to make a quorum.
    fn decide(&self, q: &Question) -> Result<Value>;
}

pub struct Council {
    store: Arc<Store>,
    runs_dir: PathBuf,
    backends: BackendFactory,
}

impl Council {
    pub fn new(store: Arc<Store>, runs_dir: &Path, backends: BackendFactory) -> Council {
        Council {
            store,
            runs_dir: runs_dir.to_path_buf(),
            backends,
        }
    }
}

/// One seat's answer. `label` is set once the answers are shuffled.
#[derive(Clone)]
struct Answer {
    label: String,
    seat: usize,
    family: String,
    choice: Option<String>,
    argument: String,
    second: String,
    against: String,
    failed: bool,
    /// of a failed answer: what went wrong, for the person who reads the record
    why: Option<String>,
}

impl Answer {
    fn json(&self) -> Value {
        let mut out = json!({"label": self.label, "seat": self.seat, "family": self.family, "choice": self.choice,
                             "argument": self.argument, "second": self.second, "against": self.against, "failed": self.failed});
        if let Some(why) = &self.why {
            out["why"] = json!(why);
        }
        out
    }
}

/// One seat's vote.
struct Vote {
    seat: usize,
    choice: String,
    reopen: Vec<String>,
}

impl Vote {
    fn json(&self) -> Value {
        json!({"seat": self.seat, "choice": self.choice, "reopen": self.reopen})
    }
}

/// A seat that said its service was out: the reason it gave and when it can work again.
#[derive(Clone)]
struct Outage {
    reason: Option<String>,
    retry_at: Option<f64>,
}

/// What every step of one decision shares.
struct Round<'q, 'a> {
    q: &'q Question<'a>,
    seats: Vec<AgentConfig>,
    folder: PathBuf,
    round: usize,
}

/// `str(value or "")` for a value read from JSON.
fn text_of(value: Option<&Value>) -> String {
    match value {
        Some(v) if py::truthy(v) => py::str_of(v),
        _ => String::new(),
    }
}

/// Error::LeaseLost when the run was cancelled: a council stops between its steps and records no decision.
fn check_cancel(q: &Question) -> Result<()> {
    match &q.cancel {
        Some(signal) if signal.is_set() => Err(Error::LeaseLost("the council was cancelled".into())),
        _ => Ok(()),
    }
}

/// The data of a call that returned ok with an object answer.
fn usable_data(res: Option<&AgentResult>) -> Option<&Map<String, Value>> {
    res.filter(|r| r.ok).and_then(|r| r.data.as_ref()).and_then(Value::as_object)
}

fn outage_of(res: Option<&AgentResult>) -> Option<Outage> {
    res.filter(|r| r.unavailable).map(|r| Outage {
        reason: r.error.clone(),
        retry_at: r.retry_at,
    })
}

fn quorum(count: usize, seats: usize) -> bool {
    count * 2 > seats
}

fn meta(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

/// 0 -> A, 25 -> Z, 26 -> AA.
fn label(index: usize) -> String {
    let mut letters = Vec::new();
    let mut n = index + 1;
    while n > 0 {
        letters.push(char::from(b'A' + ((n - 1) % 26) as u8));
        n = (n - 1) / 26;
    }
    letters.iter().rev().collect()
}

/// Maps a seat's choice onto one of the options: exact (case-insensitive), then the longest option named inside the
/// choice, then the first option that contains the choice. None when no option matches.
fn pick_option(choice: &str, options: &[String]) -> Option<String> {
    let c = py::strip(choice).to_lowercase();
    if c.is_empty() {
        return None;
    }
    if let Some(o) = options.iter().find(|o| o.to_lowercase() == c) {
        return Some(o.clone());
    }
    // the first of the longest options named inside the choice
    let mut longest: Option<&String> = None;
    for o in options {
        if !o.is_empty() && c.contains(&o.to_lowercase()) {
            let better = match longest {
                None => true,
                Some(best) => o.chars().count() > best.chars().count(),
            };
            if better {
                longest = Some(o);
            }
        }
    }
    if let Some(o) = longest {
        return Some(o.clone());
    }
    options.iter().find(|o| o.to_lowercase().contains(&c)).cloned()
}

/// The option a seat would fall back on: one of the options and never its own choice. "" when there is none.
fn second_of(raw: Option<&Value>, options: &[String], choice: &str) -> String {
    match pick_option(&text_of(raw), options) {
        Some(option) if option != choice => option,
        _ => String::new(),
    }
}

/// The best-ranked answer of a list, by Borda points: the first of the equal ones, or None when the list is empty.
fn best<'a>(answers: &[&'a Answer], points: &HashMap<String, i64>) -> Option<&'a Answer> {
    let mut best: Option<(&Answer, i64)> = None;
    for a in answers {
        let p = points.get(&a.label).copied().unwrap_or(0);
        if best.is_none_or(|(_, b)| p > b) {
            best = Some((a, p));
        }
    }
    best.map(|(a, _)| a)
}

/// The option with the most votes, then the most backing points, then the earliest option.
fn top_option(options: &[String], candidates: &[usize], votes: &HashMap<String, usize>, backing: &HashMap<String, i64>) -> usize {
    let key = |i: usize| {
        let o = &options[i];
        (
            votes.get(o).copied().unwrap_or(0),
            backing.get(o).copied().unwrap_or(0),
            Reverse(i),
        )
    };
    let mut top = candidates.first().copied().unwrap_or(0);
    for &i in candidates.iter().skip(1) {
        if key(i) > key(top) {
            top = i;
        }
    }
    top
}

/// Runs `work` for each index at once, one thread per index. A thread that panics is an error, not a crash.
fn in_parallel<T: Send>(n: usize, work: impl Fn(usize) -> Result<T> + Sync) -> Vec<Result<T>> {
    std::thread::scope(|scope| {
        let work = &work;
        let handles: Vec<_> = (0..n).map(|i| scope.spawn(move || work(i))).collect();
        handles
            .into_iter()
            .map(|h| {
                h.join()
                    .unwrap_or_else(|_| Err(Error::other("a council seat stopped unexpectedly")))
            })
            .collect()
    })
}

/// The answers in label order, the order the record and the prompts show them.
fn sorted_by_label(answers: &[Answer]) -> Vec<&Answer> {
    let mut sorted: Vec<&Answer> = answers.iter().collect();
    sorted.sort_by(|a, b| a.label.cmp(&b.label));
    sorted
}

impl Council {
    /// One seat's call. Returns (the result, the cost). The result is None when the backend could not be made or the
    /// call panicked: a failing seat is handled, never fatal.
    fn call(&self, cfg: &AgentConfig, settings: &Settings, call: &AgentCall) -> (Option<AgentResult>, f64) {
        let run = panic::catch_unwind(AssertUnwindSafe(|| (self.backends)(cfg, settings).map(|b| b.run(call, None))));
        match run {
            Ok(Ok(result)) => {
                let cost = result.cost_usd;
                (Some(result), cost)
            }
            _ => (None, 0.0),
        }
    }

    fn finish(&self, order_id: &str, task_id: &str, record: Map<String, Value>) -> Result<Value> {
        let id = self.store.add_council(order_id, task_id, &Value::Object(record.clone()))?;
        let mut out = record;
        out.insert("id".into(), json!(id));
        Ok(Value::Object(out))
    }

    /// The first folder `{task}-{n}` of this order's council that does not exist yet.
    fn new_folder(&self, order_id: &str, task_id: &str) -> (PathBuf, usize) {
        let base = self.runs_dir.join(order_id).join("council");
        let mut n = 1;
        while base.join(format!("{task_id}-{n}")).exists() {
            n += 1;
        }
        (base.join(format!("{task_id}-{n}")), n)
    }

    fn seat_workdir(round: &Round, seat: usize, step: &str) -> Result<PathBuf> {
        let workdir = round.folder.join(format!("seat-{}", seat + 1)).join(step);
        fs::create_dir_all(&workdir)?;
        Ok(workdir)
    }

    /// Step 1 for one seat: its answer, alone.
    fn answer_seat(&self, round: &Round, i: usize) -> Result<(Answer, f64, Option<AgentResult>)> {
        let q = round.q;
        let workdir = Self::seat_workdir(round, i, "answer")?;
        let mut call = AgentCall::new(
            "council",
            q.order_id,
            q.task_id,
            council_answer_prompt(q.question, q.options, q.context),
            workdir,
        );
        call.schema = Some((*COUNCIL_ANSWER_SCHEMA).clone());
        call.timeout_s = q.settings.agent_timeout_s;
        call.cancel = q.cancel.clone();
        call.meta = meta(json!({"council_step": "answer", "options": q.options, "seat": i + 1, "round": round.round}));
        let (res, cost) = self.call(&round.seats[i], q.settings, &call);
        let mut answer = Answer {
            label: String::new(),
            seat: i + 1,
            family: round.seats[i].family.clone(),
            choice: None,
            argument: String::new(),
            second: String::new(),
            against: String::new(),
            failed: true,
            why: None,
        };
        if let Some(data) = usable_data(res.as_ref()) {
            if let Some(choice) = pick_option(&text_of(data.get("choice")), q.options) {
                answer.second = second_of(data.get("second"), q.options, &choice);
                answer.argument = text_of(data.get("argument"));
                answer.against = py::strip(&text_of(data.get("against"))).to_string();
                answer.choice = Some(choice);
                answer.failed = false;
            }
        }
        if answer.failed {
            answer.argument = NO_ANSWER.into();
            answer.why = Some(match &res {
                None => "The call broke off.".into(),
                Some(r) if r.ok => "It named none of the options.".into(),
                Some(r) => r.error.clone().filter(|e| !e.is_empty()).unwrap_or_else(|| "It gave no reason.".into()),
            });
        }
        Ok((answer, cost, res))
    }

    /// Step 2 for one seat: its ranking of the other answers, or None when it has none to give.
    fn rank_seat(
        &self,
        round: &Round,
        s: usize,
        answers: &[Answer],
        valid_labels: &[String],
        shown: &IndexMap<String, Value>,
    ) -> Result<(Option<String>, Option<Vec<String>>, f64)> {
        let q = round.q;
        if answers[s].failed {
            return Ok((None, None, 0.0));
        }
        let own = answers[s].label.clone();
        let others: IndexMap<String, Value> = valid_labels
            .iter()
            .filter(|lab| **lab != own)
            .filter_map(|lab| shown.get(lab).map(|v| (lab.clone(), v.clone())))
            .collect();
        if others.is_empty() {
            return Ok((None, None, 0.0));
        }
        let other_labels: Vec<String> = others.keys().cloned().collect();
        let workdir = Self::seat_workdir(round, s, "rank")?;
        let mut call = AgentCall::new(
            "council",
            q.order_id,
            q.task_id,
            council_rank_prompt(q.question, &others),
            workdir,
        );
        call.schema = Some((*COUNCIL_RANK_SCHEMA).clone());
        call.timeout_s = q.settings.agent_timeout_s;
        call.cancel = q.cancel.clone();
        call.meta = meta(json!({"council_step": "rank", "labels": other_labels, "seat": s + 1, "round": round.round}));
        let (res, cost) = self.call(&round.seats[s], q.settings, &call);
        let Some(data) = usable_data(res.as_ref()) else {
            return Ok((None, None, cost));
        };
        let given: Vec<String> = match data.get("ranking") {
            Some(Value::Array(items)) => items.iter().map(|x| py::strip(&py::str_of(x)).to_uppercase()).collect(),
            _ => Vec::new(),
        };
        let mut ranking: Vec<String> = Vec::new();
        for lab in given {
            if other_labels.contains(&lab) && !ranking.contains(&lab) {
                ranking.push(lab);
            }
        }
        if ranking.is_empty() {
            return Ok((None, None, cost));
        }
        for lab in &other_labels {
            if !ranking.contains(lab) {
                ranking.push(lab.clone());
            }
        }
        Ok((Some(own), Some(ranking), cost))
    }

    /// Step 3 for one seat: its vote. Also returns the cost and whether the service was out.
    fn vote_seat(
        &self,
        round: &Round,
        s: usize,
        answers: &[Answer],
        shown: &IndexMap<String, Value>,
        rankings: &IndexMap<String, Vec<String>>,
    ) -> Result<(Option<Vote>, f64, Option<Outage>)> {
        let q = round.q;
        if answers[s].failed {
            return Ok((None, 0.0, None));
        }
        let workdir = Self::seat_workdir(round, s, "vote")?;
        let mut call = AgentCall::new(
            "council",
            q.order_id,
            q.task_id,
            council_vote_prompt(q.question, q.options, shown, rankings),
            workdir,
        );
        call.schema = Some((*COUNCIL_VOTE_SCHEMA).clone());
        call.timeout_s = q.settings.agent_timeout_s;
        call.cancel = q.cancel.clone();
        call.meta = meta(json!({"council_step": "vote", "options": q.options, "seat": s + 1, "round": round.round}));
        let (res, cost) = self.call(&round.seats[s], q.settings, &call);
        let outage = outage_of(res.as_ref());
        let Some(data) = usable_data(res.as_ref()) else {
            return Ok((None, cost, outage));
        };
        let Some(choice) = pick_option(&text_of(data.get("choice")), q.options) else {
            return Ok((None, cost, outage));
        };
        let reopen: Vec<String> = match data.get("reopen") {
            Some(Value::Array(items)) => items.iter().filter_map(|x| x.as_str().map(str::to_string)).collect(),
            _ => Vec::new(),
        };
        Ok((
            Some(Vote {
                seat: s + 1,
                choice,
                reopen,
            }),
            cost,
            outage,
        ))
    }
}

/// Raises Error::Unavailable when `count` good answers or votes make no quorum and some seat said its service was out.
fn wait_if_out_of_service(unavailable: &BTreeMap<usize, Outage>, count: usize, seats: usize, cost_usd: f64) -> Result<()> {
    if unavailable.is_empty() || quorum(count, seats) {
        return Ok(());
    }
    let reason = match unavailable.values().next().and_then(|o| o.reason.clone()) {
        Some(reason) if !reason.is_empty() => reason,
        _ => NO_SERVICE.into(),
    };
    let retry_at = unavailable
        .values()
        .filter_map(|o| o.retry_at)
        .fold(None, |latest: Option<f64>, t| Some(latest.map_or(t, |l| l.max(t))));
    Err(Error::Unavailable {
        reason,
        retry_at,
        cost_usd,
    })
}

impl Council {
    /// The record of a council that could not reach a quorum: stored and returned, with the parts it had.
    fn no_quorum(
        &self,
        q: &Question,
        answers: &[&Answer],
        rankings: &IndexMap<String, Vec<String>>,
        votes: &[Vote],
        cost_usd: f64,
    ) -> Result<Value> {
        let record = json!({
            "question": q.question, "options": q.options,
            "answers": answers.iter().map(|a| a.json()).collect::<Vec<_>>(),
            "rankings": rankings, "votes": votes.iter().map(Vote::json).collect::<Vec<_>>(),
            "choice": Value::Null, "argument": NO_QUORUM, "tripwire": "", "runner_up": "", "reopen": [],
            "cost_usd": cost_usd,
        });
        self.finish(q.order_id, q.task_id, meta(record))
    }
}

impl Decide for Council {
    fn decide(&self, q: &Question) -> Result<Value> {
        if q.options.is_empty() {
            return Err(Error::invalid("a council decision needs at least one option"));
        }
        let mut seats = q.seats.to_vec();
        if seats.len().is_multiple_of(2) {
            seats.pop();
        }
        if seats.is_empty() {
            return Err(Error::invalid("a council needs at least one seat"));
        }
        let n = seats.len();
        let (folder, round_no) = self.new_folder(q.order_id, q.task_id);
        let round = Round {
            q,
            seats,
            folder,
            round: round_no,
        };

        check_cancel(q)?;
        // Step 1: each seat answers alone.
        let replies = in_parallel(n, |i| self.answer_seat(&round, i))
            .into_iter()
            .collect::<Result<Vec<_>>>()?;
        let mut cost_usd = py::sum(replies.iter().map(|(_, cost, _)| *cost));
        let mut unavailable: BTreeMap<usize, Outage> = BTreeMap::new();
        let mut answers: Vec<Answer> = Vec::with_capacity(n);
        for (i, (answer, _, res)) in replies.into_iter().enumerate() {
            if let Some(o) = outage_of(res.as_ref()) {
                unavailable.insert(i, o);
            }
            answers.push(answer);
        }

        // Labels in a shuffled order that depends only on the order, task and question.
        let mut order_of_seats: Vec<usize> = (0..n).collect();
        Random::from_text(&format!("{}|{}|{}", q.order_id, q.task_id, q.question)).shuffle(&mut order_of_seats);
        for (pos, &seat) in order_of_seats.iter().enumerate() {
            if let Some(a) = answers.get_mut(seat) {
                a.label = label(pos);
            }
        }
        let by_label = sorted_by_label(&answers);
        let valid: Vec<&Answer> = by_label.iter().copied().filter(|a| !a.failed).collect();
        let valid_labels: Vec<String> = valid.iter().map(|a| a.label.clone()).collect();
        let shown: IndexMap<String, Value> = valid
            .iter()
            .map(|a| (a.label.clone(), json!({"choice": a.choice, "argument": a.argument})))
            .collect();
        let mut rankings: IndexMap<String, Vec<String>> = IndexMap::new();

        check_cancel(q)?;
        wait_if_out_of_service(&unavailable, valid.len(), n, cost_usd)?;
        if !quorum(valid.len(), n) {
            return self.no_quorum(q, &by_label, &rankings, &[], cost_usd);
        }

        check_cancel(q)?;
        // Step 2: each answering seat ranks the other answering seats' answers.
        let ranked = in_parallel(n, |s| self.rank_seat(&round, s, &answers, &valid_labels, &shown))
            .into_iter()
            .collect::<Result<Vec<_>>>()?;
        for (own, ranking, cost) in ranked {
            cost_usd += cost;
            if let (Some(own), Some(ranking)) = (own, ranking) {
                rankings.insert(own, ranking);
            }
        }

        // Borda points per answer: the best of k ranked labels gets k-1 points, the last gets 0.
        let mut points: HashMap<String, i64> = valid_labels.iter().map(|lab| (lab.clone(), 0)).collect();
        for ranking in rankings.values() {
            let k = ranking.len() as i64;
            for (pos, lab) in ranking.iter().enumerate() {
                *points.entry(lab.clone()).or_insert(0) += k - 1 - pos as i64;
            }
        }

        check_cancel(q)?;
        // Step 3: every answering seat votes.
        let voted = in_parallel(n, |s| self.vote_seat(&round, s, &answers, &shown, &rankings))
            .into_iter()
            .collect::<Result<Vec<_>>>()?;
        let mut votes: Vec<Vote> = Vec::new();
        for (s, (vote, cost, outage)) in voted.into_iter().enumerate() {
            cost_usd += cost;
            if let Some(o) = outage {
                unavailable.insert(s, o);
            }
            votes.extend(vote);
        }
        check_cancel(q)?;
        wait_if_out_of_service(&unavailable, votes.len(), n, cost_usd)?;
        if !quorum(votes.len(), n) {
            return self.no_quorum(q, &by_label, &rankings, &votes, cost_usd);
        }

        // Decision: most votes, then Borda points of the answers backing each choice, then option order.
        let options = q.options;
        let mut vote_count: HashMap<String, usize> = options.iter().map(|o| (o.clone(), 0)).collect();
        for v in &votes {
            *vote_count.entry(v.choice.clone()).or_insert(0) += 1;
        }
        let mut backing: HashMap<String, i64> = options.iter().map(|o| (o.clone(), 0)).collect();
        for a in &valid {
            if let Some(choice) = &a.choice {
                *backing.entry(choice.clone()).or_insert(0) += points.get(&a.label).copied().unwrap_or(0);
            }
        }
        let all: Vec<usize> = (0..options.len()).collect();
        let winner = options[top_option(options, &all, &vote_count, &backing)].clone();

        let backers: Vec<&Answer> = valid
            .iter()
            .copied()
            .filter(|a| a.choice.as_deref() == Some(winner.as_str()))
            .collect();
        let losing: Vec<&Answer> = valid
            .iter()
            .copied()
            .filter(|a| a.choice.as_deref() != Some(winner.as_str()))
            .collect();
        let best_backer = best(&backers, &points);
        let argument = best_backer.map(|a| a.argument.clone()).unwrap_or_default();
        let tripwire = if !losing.is_empty() {
            best(&losing, &points).map(|a| a.argument.clone()).unwrap_or_default()
        } else {
            // no answer backs a losing choice: the strongest objection to the winner
            let objected: Vec<&Answer> = backers.iter().copied().filter(|a| !a.against.is_empty()).collect();
            best(&objected, &points).map(|a| a.against.clone()).unwrap_or_default()
        };
        // the runner-up: the losing option the seats backed most, or what the best backer would fall back on
        let lost: Vec<usize> = (0..options.len())
            .filter(|&i| {
                let o = &options[i];
                *o != winner
                    && (vote_count.get(o).copied().unwrap_or(0) > 0
                        || valid.iter().any(|a| a.choice.as_deref() == Some(o.as_str())))
            })
            .collect();
        let runner_up = if !lost.is_empty() {
            options[top_option(options, &lost, &vote_count, &backing)].clone()
        } else {
            let second = best_backer.map(|a| a.second.clone()).unwrap_or_default();
            if options.contains(&second) && second != winner {
                second
            } else {
                String::new()
            }
        };
        let mut reopen: Vec<String> = Vec::new();
        for v in votes.iter().filter(|v| v.choice == winner) {
            for task in &v.reopen {
                if !reopen.contains(task) {
                    reopen.push(task.clone());
                }
            }
        }

        let record = json!({
            "question": q.question, "options": options,
            "answers": by_label.iter().map(|a| a.json()).collect::<Vec<_>>(),
            "rankings": rankings, "votes": votes.iter().map(Vote::json).collect::<Vec<_>>(),
            "choice": winner, "argument": argument, "tripwire": tripwire, "runner_up": runner_up, "reopen": reopen,
            "cost_usd": cost_usd,
        });
        self.finish(q.order_id, q.task_id, meta(record))
    }
}

#[cfg(test)]
#[path = "council_tests.rs"]
mod tests;
