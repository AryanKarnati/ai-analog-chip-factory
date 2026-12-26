//! Failed tries, spend, and what a council decision changes (DESIGN §4.7, 5.5 B and V).

use crate::Engine;
use crate::core::{NO_QUORUM, task_of};
use crate::requests::Journal;
use factory_core::contracts::{COUNCIL_CAP_OPTIONS, Entry, OrderStatus, PARK_OPTION, Status, Step, TaskState};
use factory_core::blueprint::Graph;
use factory_core::store::{Find, OrderUpdate, Put};
use factory_core::{Error, Result, py};
use indexmap::{IndexMap, IndexSet};
use serde_json::{Value, json};

/// A whole try costs this many times its make: the test before it and the red team after it cost too.
const CHECKED_MAKE: f64 = 1.5;

/// `str(record.get(key) or "")`: a field as text, empty when it is missing or falsy.
pub(crate) fn text_of(record: &Value, key: &str) -> String {
    match record.get(key) {
        Some(v) if py::truthy(v) => py::str_of(v),
        _ => String::new(),
    }
}

/// Why a task was reopened: who asked, and the council's question, choice and argument.
pub(crate) fn reason_of(task_id: &str, record: &Value, ruler: Option<&str>) -> Value {
    json!({
        "by": task_id,
        "ruler": ruler,
        "question": text_of(record, "question"),
        "choice": text_of(record, "choice"),
        "argument": text_of(record, "argument"),
    })
}

impl Engine {
    /// Add a call's cost to the task's spend. Needs no lease: council and checker calls can finish after a release.
    ///
    /// counts_to_cap False (council calls): the cost goes into the task's and the order's totals but not into this
    /// run's spend, so a council can never use up the budget it just granted (DESIGN §5.4).
    pub fn add_spend(&self, order_id: &str, task_id: &str, usd: f64, counts_to_cap: bool) -> Result<()> {
        self.change(order_id, || {
            let mut st = self.store.get_state(order_id, task_id)?;
            if counts_to_cap {
                st.spent_usd += usd;
            }
            st.spent_total_usd += usd;
            self.store.save_state(&st)
        })
    }

    /// How many foundry submissions this order has had so far (attempts with role 'foundry').
    pub fn foundry_attempts(&self, order_id: &str) -> Result<usize> {
        let _lock = self.store.lock();
        Ok(self.store.attempts(order_id, None)?.iter().filter(|a| a.role == "foundry").count())
    }

    /// A try failed. kind 'case' (a failed test): journal the case and make it a tests case entry.
    /// kind 'finding' (the checker could not write a runnable test): journal a finding only, no tests entry.
    /// kind 'void' (a maker broke a rule, P5 or P8): nothing is journaled and no test is written, because the
    /// task loop journaled the breach when it found it. The try still counts. The case is not used.
    /// Every kind counts the try. Returns 'retry' or 'council'.
    pub fn fail_try(&self, order_id: &str, task_id: &str, loop_id: &str, case: &str, attempt_id: Option<i64>, kind: &str)
        -> Result<String> {
        if !matches!(kind, "case" | "finding" | "void") {
            return Err(Error::invalid(format!("Unknown failure kind {}.", py::repr_str(kind))));
        }
        self.change(order_id, || {
            self.refresh(order_id)?;
            self.require_lease(order_id, task_id, loop_id)?;
            let mut st = self.store.get_state(order_id, task_id)?;
            let n = st.tries;
            if kind != "void" {
                self.write_journal(order_id, task_id, case, Journal { kind, ..Default::default() })?;
            }
            let msg = if kind == "case" {
                self.store.put_entry(
                    order_id,
                    "tests",
                    &format!("{task_id}/case/{n}"),
                    &json!({"case": case, "try": n}),
                    Put { author: "factory", attempt_id, ..Default::default() },
                )?;
                format!(
                    "{task_id} failed its test on try {n}. The case that broke it goes to the journal and becomes a test."
                )
            } else if kind == "finding" {
                format!("{task_id} failed on try {n}. The finding goes to the journal.")
            } else {
                format!("{task_id} broke a rule on try {n}, so the try was voided.")
            };
            self.note_with(order_id, "fail", msg, Some(task_id), Some(loop_id), json!({"try": n}))?;
            st.tries = n + 1;
            st.last_outcome = Some("fail".into());
            let council = self.used_up(order_id, &st)?;
            st.step = if council { Step::Council } else { Step::Journal };
            self.store.save_state(&st)?;
            self.mark(order_id);
            Ok(if council { "council" } else { "retry" }.to_string())
        })
    }

    /// What one make of this task has cost so far, on average: only makes that ended with something to judge. 0 before the
    /// first one.
    pub fn make_cost(&self, order_id: &str, task_id: &str) -> Result<f64> {
        let costs: Vec<f64> = self.store.attempts(order_id, Some(task_id))?.iter()
            .filter(|a| a.role == "maker" && (a.outcome == "pass" || a.outcome == "fail")).map(|a| a.cost_usd).collect();
        Ok(if costs.is_empty() { 0.0 } else { costs.iter().sum::<f64>() / costs.len() as f64 })
    }

    /// Whether the council decides what comes next: the retries are used up, or the money that is left (the task's or its
    /// stage's) would not pay for half a make such as the ones before: a new try repairs the last one, which costs less than
    /// the first make did. A try that starts with too little money dies in the middle and counts as a failure of the work,
    /// which it is not (PILOT-LOG.md, F1 and F10).
    pub fn used_up(&self, order_id: &str, st: &TaskState) -> Result<bool> {
        if st.tries > st.max_tries {
            return Ok(true);
        }
        let left = st.cap_usd - st.spent_usd;
        let left = match self.stage_rest(order_id, &st.task_id)? {
            Some(rest) => left.min(rest),
            None => left,
        };
        Ok(left <= 0.0 || left < self.make_cost(order_id, &st.task_id)? / 2.0)
    }

    /// The two tries that a decision promises need money too: raises the task's cap, and its stage's, when what is left would
    /// not pay for them.
    fn pay_for_two(&self, order_id: &str, st: &mut TaskState) -> Result<()> {
        let need = 2.0 * CHECKED_MAKE * self.make_cost(order_id, &st.task_id)?;
        self.pay_for(order_id, st, need)
    }

    /// A maker's own question is decided in the middle of its try, and it makes the work again with the answer. That make
    /// needs money too, or it dies at once and the council sits a second time (PILOT-LOG.md, F26). `made` is what the make
    /// that asked has cost.
    pub fn pay_for_decision(&self, order_id: &str, task_id: &str, made: f64) -> Result<()> {
        self.change(order_id, || {
            let mut st = self.store.get_state(order_id, task_id)?;
            let need = CHECKED_MAKE * self.make_cost(order_id, task_id)?.max(made);
            self.pay_for(order_id, &mut st, need)?;
            self.store.save_state(&st)?;
            self.mark(order_id);
            Ok(())
        })
    }

    /// Raises the task's cap, and its stage's, when less than `need` is left.
    fn pay_for(&self, order_id: &str, st: &mut TaskState, need: f64) -> Result<()> {
        if st.cap_usd - st.spent_usd < need {
            st.cap_usd = st.spent_usd + need;
        }
        if self.stage_rest(order_id, &st.task_id)?.is_some_and(|rest| rest < need) {
            self.raise_stage_cap(order_id, &st.task_id, st.cap_usd)?;
        }
        Ok(())
    }

    /// Put a posted task back to work with the reason. A run in progress starts over, so that it reads the reason.
    /// False when there is nothing to reopen: it never posted, or it is the task that decides, at work right now.
    pub(crate) fn reopen_one(&self, _order_id: &str, st: &mut TaskState, why: &Value) -> Result<bool> {
        let busy = st.status == Status::Active;
        let by = why.get("by").and_then(Value::as_str);
        if st.result_version < 1 || (busy && by == Some(st.task_id.as_str())) {
            return Ok(false);
        }
        st.reopened.push(why.clone());
        if busy {
            st.restart = true;
        } else {
            st.stale = true;
        }
        self.store.save_state(st)?;
        Ok(true)
    }

    /// This task's closing council wants something changed first, so it is owed another sitting. refresh() calls it
    /// as soon as nothing before the task is changing any more, also when no number moved (DESIGN 5.6).
    pub fn sit_again(&self, order_id: &str, task_id: &str) -> Result<()> {
        self.change(order_id, || {
            let mut st = self.store.get_state(order_id, task_id)?;
            st.sit_owed = true;
            self.store.save_state(&st)?;
            self.mark(order_id);
            Ok(())
        })
    }

    /// Apply the council's choice: more budget, another approach, the fallback, or park; reopen what it lists.
    /// For a lab task that a request made, the fallback is to go on without it (DESIGN §4.8).
    ///
    /// choice None means the council had no quorum (DESIGN §5.0): the order is parked with the argument as its note.
    /// A decision that already has an "id" was stored by the council, so it is not stored again.
    pub fn apply_council(&self, order_id: &str, task_id: &str, decision: &Value) -> Result<()> {
        let choice: Option<&str> = match decision.get("choice") {
            None | Some(Value::Null) => None,
            Some(c) => match c.as_str().filter(|s| COUNCIL_CAP_OPTIONS.contains(s)) {
                Some(s) => Some(s),
                None => return Err(Error::invalid(format!("Unknown council choice {}.", py::repr(c)))),
            },
        };
        let no_quorum = choice.is_none();
        let mut argument = text_of(decision, "argument");
        if no_quorum && argument.is_empty() {
            argument = NO_QUORUM.to_string();
        }
        let tripwire = text_of(decision, "tripwire").trim().to_string();
        self.change(order_id, || {
            self.refresh(order_id)?;
            let reopen = self.reopen(order_id, task_id, decision, None)?;
            let let_go = choice == Some("the fallback") && self.optional(order_id, task_id)?;
            let mut st = self.store.get_state(order_id, task_id)?;
            st.councils += 1;
            if !let_go {
                match choice {
                    Some("more budget") => {
                        st.cap_usd *= 2.0;
                        st.max_tries += 2;
                        self.raise_stage_cap(order_id, task_id, st.cap_usd)?;
                        self.pay_for_two(order_id, &mut st)?;
                    }
                    Some("the fallback") => {
                        st.max_tries += 2;
                        st.approach_hint = Some(self.fallback_hint(order_id, task_id, decision, &argument)?);
                        self.pay_for_two(order_id, &mut st)?;
                    }
                    Some("another approach") => {
                        st.max_tries += 2;
                        st.approach_hint = Some(argument.clone());
                        self.pay_for_two(order_id, &mut st)?;
                    }
                    _ => {}
                }
            }
            self.store.save_state(&st)?;
            if decision.get("id").is_none() {
                let record = json!({"choice": choice, "argument": &argument, "reopen": reopen});
                self.store.add_council(order_id, task_id, &record)?;
            }
            self.mark(order_id);
            let journal = Journal { kind: "council", ..Default::default() };
            if no_quorum {
                self.write_journal(order_id, task_id, &argument, journal)?;
                let text = format!(
                    "The council could not reach a quorum on {task_id}. The order is parked until a person resumes it."
                );
                self.note_with(order_id, "council", text, Some(task_id), None, json!({"choice": null, "argument": &argument}))?;
            } else {
                let chosen = choice.unwrap_or_default();
                let text = format!("Council chose {chosen}. {argument}");
                self.write_journal(order_id, task_id, text.trim(), journal)?;
                let text = if let_go {
                    format!("The council let {task_id} go. The order goes on without it.")
                } else {
                    format!("The council chose {chosen} for {task_id}.")
                };
                self.note_with(order_id, "council", text, Some(task_id), None, json!({"choice": choice, "argument": &argument}))?;
            }
            if !tripwire.is_empty() {
                self.journal_tripwire(order_id, task_id, &tripwire)?;
            }
            if let_go {
                let graph = self.graph(order_id)?;
                self.end_lab(order_id, task_of(&graph, task_id)?, &argument)?;
            }
            if no_quorum || choice == Some(PARK_OPTION) {
                let update = OrderUpdate {
                    status: Some(OrderStatus::Parked),
                    note: Some(argument.clone()),
                    ..Default::default()
                };
                self.store.update_order(order_id, update)?;
                let mut st = self.store.get_state(order_id, task_id)?;
                if st.status == Status::Active {
                    st.lease = None;
                    st.lease_expires = None;
                    st.progress = None;
                    st.status = Status::Ready;
                    st.step = Step::Ready;
                    self.store.save_state(&st)?;
                }
                if !no_quorum {
                    self.note(order_id, "council", format!("The council parked the order. {argument}").trim(), None)?;
                }
            }
            self.refresh(order_id)
        })
    }

    /// Apply a council decision that is not the spend cap (DESIGN 5.5 B).
    ///
    /// Stores it as the tests entry <task>/decision/<n>, journals the choice and the tripwire, reopens what the
    /// decision lists, and logs it. The task's own state does not change.
    pub fn apply_decision(&self, order_id: &str, task_id: &str, record: &Value) -> Result<()> {
        let choice = text_of(record, "choice").trim().to_string();
        if choice.is_empty() {
            return Err(Error::invalid("A decision needs a choice."));
        }
        let argument = text_of(record, "argument");
        let question = text_of(record, "question");
        let tripwire = text_of(record, "tripwire").trim().to_string();
        self.change(order_id, || {
            self.refresh(order_id)?;
            let prefix = format!("{task_id}/decision/");
            let n = self.store.entries(order_id, "tests", Find { prefix: Some(&prefix), ..Default::default() })?.len() + 1;
            let value = json!({
                "question": &question,
                "choice": &choice,
                "argument": &argument,
                "tripwire": &tripwire,
                "council": record.get("id").cloned().unwrap_or(Value::Null),
                "runner_up": text_of(record, "runner_up").trim(),
            });
            self.store.put_entry(order_id, "tests", &format!("{prefix}{n}"), &value, Put::by("council"))?;
            let text = format!("Council chose {choice}. {argument}");
            self.write_journal(order_id, task_id, text.trim(), Journal { kind: "council", ..Default::default() })?;
            if !tripwire.is_empty() {
                self.journal_tripwire(order_id, task_id, &tripwire)?;
            }
            self.reopen(order_id, task_id, record, None)?;
            self.mark(order_id);
            let text = format!("The council decided for {task_id}: {choice}.");
            self.note_with(order_id, "council", text, Some(task_id), None, json!({"choice": &choice, "argument": &argument}))?;
            self.refresh(order_id)
        })
    }

    /// Every council decision of a task so far, in order.
    pub fn decisions(&self, order_id: &str, task_id: &str) -> Result<Vec<Value>> {
        let _lock = self.store.lock();
        let prefix = format!("{task_id}/decision/");
        let mut rows = self.store.entries(order_id, "tests", Find { prefix: Some(&prefix), ..Default::default() })?;
        rows.sort_by_key(|e| e.key.rsplit('/').next().and_then(|n| n.parse::<i64>().ok()).unwrap_or(0));
        Ok(rows.into_iter().filter(|e| e.value.is_object()).map(|e| e.value).collect())
    }

    /// task id -> its tripwire texts, newest last
    pub fn tripwires(&self, order_id: &str, task_ids: &[String]) -> Result<IndexMap<String, Vec<String>>> {
        let _lock = self.store.lock();
        let mut out = IndexMap::new();
        for tid in task_ids {
            // (entry number, text) from the decisions and from the tripwire journal entries
            let mut found: Vec<(Option<i64>, String)> = vec![];
            let prefix = format!("{tid}/decision/");
            for e in self.store.entries(order_id, "tests", Find { prefix: Some(&prefix), ..Default::default() })? {
                if let Some(text) = tripwire_text(&e.value) {
                    found.push((e.id, text));
                }
            }
            let prefix = format!("{tid}/");
            for e in self.store.entries(order_id, "journal", Find { prefix: Some(&prefix), ..Default::default() })? {
                if e.value.get("kind").and_then(Value::as_str) == Some("tripwire") {
                    if let Some(text) = tripwire_text(&e.value) {
                        found.push((e.id, text));
                    }
                }
            }
            found.sort_by_key(|(id, _)| *id);
            let mut texts: Vec<String> = vec![];
            for (_, text) in found {
                texts.retain(|t| *t != text);
                texts.push(text);
            }
            out.insert(tid.clone(), texts);
        }
        Ok(out)
    }

    /// The runner-up of a task's newest decision: {"task", "question", "runner_up"}, or None.
    pub fn runner_up(&self, order_id: &str, task_id: &str) -> Result<Option<Value>> {
        let _lock = self.store.lock();
        let Some((tid, value)) = self.runner_up_decision(order_id, task_id)? else { return Ok(None) };
        let question = value.get("question").cloned().unwrap_or_else(|| json!(""));
        Ok(Some(json!({"task": tid, "question": question, "runner_up": value["runner_up"]})))
    }

    /// The newest decision with a runner-up: of the task, else of its needs, else of their needs (DESIGN 5.5 B).
    fn runner_up_decision(&self, order_id: &str, task_id: &str) -> Result<Option<(String, Value)>> {
        let graph = self.graph(order_id)?;
        let first = task_of(&graph, task_id)?.needs.clone();
        let mut second = vec![];
        for t in &first {
            second.extend(task_of(&graph, t)?.needs.iter().cloned());
        }
        let tiers = [vec![task_id.to_string()], first, second];
        for tier in &tiers {
            let tier: IndexSet<&String> = tier.iter().collect();
            // (task, entry of the decision) with a runner-up, the newest first found on a tie
            let mut best: Option<(String, Entry)> = None;
            for tid in tier {
                let prefix = format!("{tid}/decision/");
                for e in self.store.entries(order_id, "tests", Find { prefix: Some(&prefix), ..Default::default() })? {
                    if !e.value.is_object() || !py::truthy(&e.value["runner_up"]) {
                        continue;
                    }
                    if best.as_ref().is_none_or(|(_, b)| e.newer_than(b)) {
                        best = Some((tid.clone(), e));
                    }
                }
            }
            if let Some((tid, e)) = best {
                return Ok(Some((tid, e.value)));
            }
        }
        Ok(None)
    }

    /// The next maker's hint for "the fallback": it starts with the runner-up when there is one (DESIGN 5.5 B).
    fn fallback_hint(&self, order_id: &str, task_id: &str, decision: &Value, argument: &str) -> Result<String> {
        let mut runner = text_of(decision, "runner_up").trim().to_string();
        if runner.is_empty() {
            if let Some((_, value)) = self.runner_up_decision(order_id, task_id)? {
                runner = py::str_of(&value["runner_up"]);
            }
        }
        Ok(if runner.is_empty() {
            argument.to_string()
        } else {
            format!("The fallback is: {runner}. {argument}").trim_end().to_string()
        })
    }

    /// A tripwire goes to the journal with its raw text kept under "tripwire" (DESIGN 5.5 B).
    fn journal_tripwire(&self, order_id: &str, task_id: &str, tripwire: &str) -> Result<()> {
        let how = Journal { kind: "tripwire", tripwire: Some(tripwire), ..Default::default() };
        self.write_journal(order_id, task_id, &format!("Tripwire on {task_id}: {tripwire}"), how)?;
        Ok(())
    }

    /// Reopen the known tasks in record["reopen"] and tell each one why (DESIGN 5.5 V); journal the unknown ids.
    /// Returns the known ids. Called inside the caller's lock and transaction.
    pub(crate) fn reopen(&self, order_id: &str, task_id: &str, record: &Value, ruler: Option<&str>) -> Result<Vec<String>> {
        let graph = self.graph(order_id)?;
        let why = reason_of(task_id, record, ruler);
        let known = self.known_reopens(order_id, task_id, record, &graph)?;
        for r in &known {
            if task_of(&graph, r)?.kind == "outside" {
                continue;
            }
            let mut st = self.store.get_state(order_id, r)?;
            if self.reopen_one(order_id, &mut st, &why)? {
                let text = format!("The council reopened {r}. It reruns on the real numbers.");
                // the foundry step reopens by itself, when its signature does
                self.note_with(order_id, "council", text, Some(r), None, why.clone())?;
            }
        }
        Ok(known)
    }

    /// The tasks in record["reopen"] that exist in this order. The others are journaled as findings.
    pub(crate) fn known_reopens(&self, order_id: &str, task_id: &str, record: &Value, graph: &Graph) -> Result<Vec<String>> {
        let items = match record.get("reopen") {
            Some(Value::Array(items)) => items.clone(),
            _ => vec![],
        };
        let mut known = vec![];
        for r in items {
            match r.as_str().filter(|name| graph.tasks.contains_key(*name)) {
                Some(name) => known.push(name.to_string()),
                None => {
                    let text = format!("The council asked to reopen {}, which is not a task of this order.", py::str_of(&r));
                    self.write_journal(order_id, task_id, &text, Journal { kind: "finding", ..Default::default() })?;
                }
            }
        }
        Ok(known)
    }
}

/// The text of a tripwire value, when it has one.
fn tripwire_text(value: &Value) -> Option<String> {
    let tripwire = value.get("tripwire")?;
    py::truthy(tripwire).then(|| py::str_of(tripwire))
}
