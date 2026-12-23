//! The prompts (DESIGN.md §6.2): plain functions that return text.
#![allow(unused_variables, dead_code)] // SKELETON: remove when every todo!() is gone

use factory_core::contracts::{Entry, InputsInfo, OrderRow, RESERVED_NAMES, TaskDef};
use factory_core::presets::order1;
use factory_core::py::{dumps_pretty, dumps_text, head, str_of, truthy};
use factory_core::util;
use indexmap::IndexMap;
use serde_json::Value;
use std::path::Path;
use std::sync::LazyLock;

/// What the maker's prompt is built from. Fill the first eight, leave the rest at `..MakerPrompt::new(...)`.
#[derive(Clone)]
pub struct MakerPrompt<'a> {
    pub task: &'a TaskDef,
    pub order: &'a OrderRow,
    pub info: &'a InputsInfo,
    /// tools.json as `ToolRegistry::materialize` wrote it
    pub tools_index: &'a Value,
    pub cases: &'a [String],
    /// the 0-based index among the unlike approaches
    pub approach: usize,
    pub approach_hint: Option<&'a str>,
    pub decisions: &'a [Value],
    pub rerun: Option<&'a Value>,
    pub open_description: &'a str,
    /// `Machine::facts()` with the model folder and the memory limit added
    pub machine: Option<&'a Value>,
    pub web: bool,
    pub approaches: usize,
    pub minutes: Option<f64>,
    pub budget_usd: Option<f64>,
    pub blueprint_raw: Option<&'a Value>,
    pub stopped: &'a [String],
    pub asked: &'a [String],
    pub tasks: &'a [TaskDef],
}
impl<'a> MakerPrompt<'a> {
    pub fn new(task: &'a TaskDef, order: &'a OrderRow, info: &'a InputsInfo, tools_index: &'a Value) -> MakerPrompt<'a> {
        MakerPrompt { task, order, info, tools_index, cases: &[], approach: 0, approach_hint: None, decisions: &[], rerun: None,
                      open_description: "", machine: None, web: false, approaches: 1, minutes: None, budget_usd: None,
                      blueprint_raw: None, stopped: &[], asked: &[], tasks: &[] }
    }
}

#[derive(Clone)]
pub struct CheckerPrompt<'a> {
    pub task: &'a TaskDef,
    pub order: &'a OrderRow,
    pub info: &'a InputsInfo,
    pub cases: &'a [String],
    pub canary: &'a str,
    pub tools_index: Option<&'a Value>,
    pub decisions: &'a [Value],
    pub problems: &'a [String],
    pub rerun: Option<&'a Value>,
    pub machine: Option<&'a Value>,
    pub web: bool,
    /// the names of the sealed files a hidden test may read
    pub sealed: &'a [String],
    pub earlier: bool,
    pub minutes: Option<f64>,
    pub budget_usd: Option<f64>,
    pub blueprint_raw: Option<&'a Value>,
}
impl<'a> CheckerPrompt<'a> {
    pub fn new(task: &'a TaskDef, order: &'a OrderRow, info: &'a InputsInfo, canary: &'a str) -> CheckerPrompt<'a> {
        CheckerPrompt { task, order, info, cases: &[], canary, tools_index: None, decisions: &[], problems: &[], rerun: None,
                        machine: None, web: false, sealed: &[], earlier: false, minutes: None, budget_usd: None, blueprint_raw: None }
    }
}

#[derive(Clone)]
pub struct RedteamPrompt<'a> {
    pub task: &'a TaskDef,
    pub order: &'a OrderRow,
    pub answer: &'a Value,
    pub decisions: &'a [Value],
    pub machine: Option<&'a Value>,
    pub web: bool,
    pub blueprint_raw: Option<&'a Value>,
}

/// What the CONTEXT part of a council question is built from.
#[derive(Clone)]
pub struct CouncilContext<'a> {
    pub task: &'a TaskDef,
    pub order: &'a OrderRow,
    pub cases: &'a [String],
    pub decisions: &'a [Value],
    pub report: &'a str,
    pub spent: Option<f64>,
    pub cap: Option<f64>,
    pub tries: Option<i64>,
    pub note: &'a str,
    pub choices: bool,
    pub runner_up: Option<&'a Value>,
    pub stage_line: &'a str,
    pub optional: bool,
    pub blueprint_raw: Option<&'a Value>,
}
impl<'a> CouncilContext<'a> {
    pub fn new(task: &'a TaskDef, order: &'a OrderRow) -> CouncilContext<'a> {
        CouncilContext { task, order, cases: &[], decisions: &[], report: "", spent: None, cap: None, tries: None, note: "",
                         choices: false, runner_up: None, stage_line: "", optional: false, blueprint_raw: None }
    }
}

// ───────────────────────── shared texts and helpers ─────────────────────────

const FORM_VALUE_MAX: usize = 200;
const VALUE_MAX: usize = 200; // long numbers and values in a rerun are shortened to this many characters
const COUNCIL_CONTEXT_MAX: usize = 8000;
const SEAL_TOOL: &str = "seal-tests";

/// The cards speak of the blueprint's example order. On any other order its numbers stand for that order's own (§6.2).
const OTHER_ORDER: &str = "The blueprint's words below were written for its example order, Llama 3.1 8B at 20,000 tokens/s: 32 \
    layers, 4,096 values per token, 128,256 tokens, a 128K context and 50 µs per token. Where they name these, use what \
    this order and its model have instead. When that leaves this task nothing to do, such as layers the model does not \
    have, the answer is one number named nothing_to_do with the value 1 and the reason in its note. The test checks that \
    the reason is true, and passes nothing_to_do only then.";

/// The four steers of unlike approaches (DESIGN.md §5.5 L). Approach n of a try gets APPROACHES[n].
pub const APPROACHES: [&str; 4] = [
    "Take the most direct route that is already proven: the one the blueprint and the library point to first.",
    "Take a different topology, algorithm or source than the obvious one, so your result does not share the blind spots \
     of the first route.",
    "Use a search or an optimizer to find the values, then check them against the test.",
    "Work backwards from the test: start from what the test checks and build the smallest thing that passes it.",
];

/// The blueprint loaded once. A missing or broken file reads as nothing, so every lookup falls back to its default.
static DEFAULT_BLUEPRINT: LazyLock<Value> = LazyLock::new(|| {
    std::fs::read_to_string(util::blueprint_json())
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or(Value::Null)
});

/// The blueprint dict: the given one, or the blueprint file loaded once.
fn blueprint(raw: Option<&Value>) -> &Value {
    raw.unwrap_or(&DEFAULT_BLUEPRINT)
}

/// The item of a blueprint list whose `id` is `wanted`.
fn by_id<'v>(items: Option<&'v Value>, wanted: &str) -> Option<&'v Value> {
    items?.as_array()?.iter().find(|item| item.get("id").and_then(Value::as_str) == Some(wanted))
}

/// `d.get(key, default)` as text: `str()` of the value, or the default when the key is missing.
fn text_or(value: Option<&Value>, default: &str) -> String {
    value.map_or_else(|| default.to_string(), str_of)
}

/// The text of a value that is shown only when it is truthy.
fn shown(value: Option<&Value>) -> Option<String> {
    value.filter(|v| truthy(v)).map(str_of)
}

fn nonempty(text: Option<&str>) -> Option<&str> {
    text.filter(|t| !t.is_empty())
}

/// A value as a prompt shows it: a string as it is, anything else as JSON.
fn as_text(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        other => dumps_text(other),
    }
}

/// At most `limit` characters; a longer text is cut and marked with an ellipsis.
fn cut(text: String, limit: usize) -> String {
    if text.chars().count() <= limit { text } else { format!("{}…", head(&text, limit)) }
}

/// `_short`: a value as the rerun lines show it. A missing value reads as JSON null.
fn short(value: Option<&Value>) -> String {
    cut(value.map_or_else(|| "null".to_string(), as_text), VALUE_MAX)
}

/// Python's `==` for two JSON values: 20000 and 20000.0 are equal.
fn same_value(a: Option<&Value>, b: Option<&Value>) -> bool {
    match (a.and_then(Value::as_f64), b.and_then(Value::as_f64)) {
        (Some(x), Some(y)) => x == y,
        _ => a == b,
    }
}

fn order_lines(order: &OrderRow) -> Vec<String> {
    let title = format!("Order {} — {}", order.id, order.name);
    let mut lines = vec![title.trim_end_matches(|c: char| c == ' ' || c == '—').to_string()];
    if let Some(form) = order.form.as_object() {
        for (key, value) in form {
            if value.is_null() || value.as_str() == Some("") || value.as_array().is_some_and(|a| a.is_empty()) {
                continue;
            }
            lines.push(format!("- {key}: {}", cut(as_text(value), FORM_VALUE_MAX)));
        }
    }
    if !is_example(&order.form) {
        lines.push(OTHER_ORDER.to_string());
    }
    lines
}

/// True for the blueprint's own example order: its model, its speed and its context length.
fn is_example(form: &Value) -> bool {
    let example = order1();
    let asked = form.get("targets");
    form.get("model") == example.get("model")
        && ["tokens_per_s", "context_len"]
            .iter()
            .all(|key| same_value(asked.and_then(|a| a.get(*key)), example["targets"].get(*key)))
}

/// Does a step of the blueprint's flow lie in the task's flow range?
fn in_flow(step: &Value, flow: (i64, i64)) -> bool {
    let n = step.get("n").and_then(Value::as_f64).unwrap_or(-1.0);
    flow.0 as f64 <= n && n <= flow.1 as f64
}

fn task_card(task: &TaskDef, bp: &Value) -> Vec<String> {
    let stage = by_id(bp.get("stages"), &task.stage);
    let lane = stage.and_then(|s| by_id(s.get("lanes"), &task.lane));
    let steps: Vec<&Value> = bp
        .get("flow")
        .and_then(Value::as_array)
        .map(|flow| flow.iter().filter(|s| in_flow(s, task.flow)).collect())
        .unwrap_or_default();
    let step_names = if steps.is_empty() {
        "(none)".to_string()
    } else {
        steps.iter().map(|s| format!("{} {}", str_of(&s["n"]), str_of(&s["name"]))).collect::<Vec<_>>().join("; ")
    };
    let mut lines = vec![
        "TASK CARD".to_string(),
        format!("Task: {} — {}", task.id, task.name),
        format!("Stage: {}", text_or(stage.and_then(|s| s.get("name")), &task.stage)),
        format!("Lane: {}", text_or(lane.and_then(|l| l.get("name")), &task.lane)),
        format!("Flow steps: {step_names}"),
        format!("Kind: {}", task.kind),
        format!("What to make (the blueprint's words): \"{}\"", task.makes),
    ];
    match nonempty(task.test.as_deref()) {
        Some(test) => lines.push(format!("Its test (the blueprint's words): \"{test}\"")),
        None => lines.push("Its test: none in the blueprint; write it from what to make and the rung.".to_string()),
    }
    if let Some(rung) = nonempty(task.rung.as_deref()) {
        match by_id(bp.get("rungs"), rung) {
            // the word that answers use, not the badge
            Some(def) => lines.push(format!("Rung: {rung} — \"{}\"", text_or(def.get("text"), ""))),
            None => lines.push(format!("Rung: {rung}")),
        }
    }
    if !task.oracle.is_empty() {
        lines.push("Oracles:".to_string());
        for oid in &task.oracle {
            let text = text_or(by_id(bp.get("oracles"), oid).and_then(|o| o.get("text")), "");
            lines.push(format!("- {oid}: \"{text}\""));
        }
    }
    if let Some(redo) = nonempty(task.redo.as_deref()) {
        lines.push(format!("Redo: \"{redo}\""));
    }
    if let Some(council) = nonempty(task.council.as_deref()) {
        lines.push(format!("Council rule: \"{council}\""));
    }
    lines
}

fn inputs_lines(task: &TaskDef, info: &InputsInfo) -> Vec<String> {
    let mut deps: Vec<&str> = Vec::new();
    let names = task.needs.iter().chain(&task.uses).map(String::as_str).chain(info.versions.keys().map(String::as_str));
    for dep in names {
        if !deps.contains(&dep) {
            deps.push(dep);
        }
    }
    let mut lines = vec!["INPUTS (also copied into inputs/)".to_string()];
    if deps.is_empty() {
        lines.push("- none".to_string());
    }
    for dep in deps {
        if info.guessed.iter().any(|g| g == dep) {
            lines.push(format!(
                "- {dep}: not on the pages yet. That task makes it now, and this one runs again when it posts. Use an estimate"
            ));
        } else if let Some(version) = info.versions.get(dep).filter(|v| **v != 0) {
            lines.push(format!("- {dep}: result_version {version}"));
        } else {
            lines.push(format!("- {dep}: not on the pages yet"));
        }
    }
    if !info.guessed.is_empty() {
        if let Some(guess) = nonempty(task.guess.as_deref()) {
            lines.push(format!("Estimate to start from (the blueprint's words): \"{guess}\""));
        }
    }
    lines
}

fn decision_lines(decisions: &[Value]) -> Vec<String> {
    let mut lines = vec!["COUNCIL DECISIONS SO FAR (do not ask these again)".to_string()];
    for d in decisions {
        lines.push(format!(
            "- {}: {} — {}",
            text_or(d.get("question"), ""),
            text_or(d.get("choice"), ""),
            text_or(d.get("argument"), "")
        ));
        if let Some(tripwire) = shown(d.get("tripwire")) {
            lines.push(format!("  Tripwire: {tripwire}"));
        }
        if let Some(runner_up) = shown(d.get("runner_up")) {
            lines.push(format!("  Runner-up, kept as the fallback: {runner_up}"));
        }
    }
    lines
}

fn council_how(bp: &Value) -> String {
    text_or(bp.get("council").filter(|c| truthy(c)).and_then(|c| c.get("how")), "")
}

// ───────────────────────── council ─────────────────────────

/// Each choice of the council, and what it does (DESIGN.md §5.5).
const CHOICE_LINES: [&str; 5] = [
    "WHAT EACH CHOICE DOES",
    "- more budget: the task's spend cap doubles, and it gets two more tries.",
    "- another approach: two more tries. The next maker starts afresh and reads your argument as its direction.",
    "- the fallback: two more tries with the runner-up that an earlier decision kept or, when there is none, with the \
     plainest known way to do this task. The next maker reads your argument, so name what the fallback is.",
    "- park the order: everything stops until a person resumes it.",
];
/// For a lab task that a request made: nothing stands on it yet (§4.8).
const WITHOUT_IT: &str = "- the fallback: the order goes on without this lab task. It ends here, and the task that asked for it keeps \
     the result it has. Choose this when it cannot be done on this computer.";

/// Plain text for the CONTEXT part of a council question: the task card, the council rule, what broke each try,
/// earlier decisions with their tripwires, spend and tries, and the maker's report. At most COUNCIL_CONTEXT_MAX
/// characters: the oldest cases are cut first, and the cut is marked.
pub fn council_context(p: &CouncilContext) -> String {
    let bp = blueprint(p.blueprint_raw);
    let head_parts = vec![
        order_lines(p.order).join("\n"),
        String::new(),
        task_card(p.task, bp).join("\n"),
        String::new(),
        format!("HOW THE COUNCIL WORKS (the blueprint's words): \"{}\"", council_how(bp)),
    ];
    let mut tail: Vec<String> = Vec::new();
    if !p.decisions.is_empty() {
        tail.push(String::new());
        tail.push(decision_lines(p.decisions).join("\n"));
    }
    if p.spent.is_some() || p.tries.is_some() {
        let mut bits = Vec::new();
        if let Some(spent) = p.spent {
            let of_cap = match p.cap.filter(|c| *c != 0.0) {
                Some(cap) => format!(" of its ${cap:.2} cap"),
                None => String::new(),
            };
            bits.push(format!("this task's run has spent ${spent:.2} on AI agents{of_cap}"));
        }
        if let Some(tries) = p.tries {
            bits.push(format!("it is on try {tries}"));
        }
        tail.push(String::new());
        tail.push(format!("SPEND AND TRIES: {}.", bits.join("; ")));
    }
    if !p.stage_line.is_empty() {
        // the task's stage, when the stage has a cap (round 7)
        tail.push(String::new());
        tail.push(p.stage_line.to_string());
    }
    if p.choices {
        // only the council after the retries or the spend cap (§5.5, round 6)
        let lines: Vec<String> = if p.optional {
            CHOICE_LINES
                .iter()
                .map(|l| if l.starts_with("- the fallback") { WITHOUT_IT.to_string() } else { l.to_string() })
                .collect()
        } else {
            let kept = match p.runner_up.filter(|r| truthy(r)) {
                Some(ru) => format!(
                    "The runner-up kept earlier: {} (for {}: {}).",
                    str_of(&ru["runner_up"]),
                    str_of(&ru["task"]),
                    str_of(&ru["question"])
                ),
                None => "No earlier decision kept a runner-up.".to_string(),
            };
            CHOICE_LINES.iter().map(|l| l.to_string()).chain(std::iter::once(kept)).collect()
        };
        tail.push(String::new());
        tail.push(lines.join("\n"));
    }
    let report = p.report.trim();
    tail.push(String::new());
    tail.push("THE MAKER'S REPORT".to_string());
    tail.push(if report.is_empty() { "(no report)".to_string() } else { report.to_string() });
    if !p.note.is_empty() {
        tail.push(String::new());
        tail.push(format!("NOTE: {}", p.note));
    }

    let build = |kept: &[String], cut: usize| -> String {
        let mut block = vec![String::new(), "WHAT BROKE EACH TRY".to_string()];
        if cut > 0 {
            let plural = if cut == 1 { "" } else { "s" };
            block.push(format!("({cut} older case{plural} cut to fit)"));
        }
        if kept.is_empty() {
            block.push("(none)".to_string());
        } else {
            block.extend(kept.iter().enumerate().map(|(i, case)| format!("{}. {case}", i + cut + 1)));
        }
        head_parts
            .iter()
            .chain(block.iter())
            .chain(tail.iter())
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join("\n")
    };
    let mut cut = 0;
    let mut text = build(p.cases, cut);
    while text.chars().count() > COUNCIL_CONTEXT_MAX && cut < p.cases.len() {
        cut += 1;
        text = build(&p.cases[cut..], cut);
    }
    if text.chars().count() > COUNCIL_CONTEXT_MAX {
        let marker = "\n(cut to fit)";
        text = format!("{}{marker}", head(&text, COUNCIL_CONTEXT_MAX - marker.chars().count()));
    }
    text
}

/// The answers in label order, as the rank and vote prompts show them.
fn answer_lines(answers: &IndexMap<String, Value>) -> Vec<String> {
    let mut labels: Vec<&String> = answers.keys().collect();
    labels.sort();
    let mut lines = Vec::new();
    for label in labels {
        let ans = &answers[label];
        lines.push(format!("Answer {label}:"));
        lines.push(format!("  choice: {}", text_or(ans.get("choice"), "")));
        lines.push(format!("  argument: {}", text_or(ans.get("argument"), "")));
    }
    lines
}

pub fn council_answer_prompt(question: &str, options: &[String], context: &str) -> String {
    let bp = blueprint(None);
    let mut parts = vec![
        "You are one seat on a council in the Analog Chip Factory. An odd number of seats from different model families \
         decide what no number can. You answer alone."
            .to_string(),
        format!("How the council works (the blueprint's words): \"{}\"", council_how(bp)),
        String::new(),
        format!("QUESTION: {question}"),
        "OPTIONS (choose exactly one, copied word for word):".to_string(),
    ];
    parts.extend(options.iter().map(|o| format!("- {o}")));
    parts.extend([
        String::new(),
        "CONTEXT:".to_string(),
        context.to_string(),
        String::new(),
        "Give your choice and your argument: the strongest reason, in plain words. Then give second: the option to fall \
         back on if your choice fails, copied word for word (empty when there is none). Then give against: the strongest \
         argument against your own choice, in a sentence or two. The factory keeps both: when your choice fails, it turns \
         to second, and against is kept as the tripwire to watch for."
            .to_string(),
        "End with the JSON answer the schema describes: choice, argument, second and against.".to_string(),
    ]);
    parts.join("\n")
}

/// answers: label -> {"choice", "argument"}
pub fn council_rank_prompt(question: &str, answers: &IndexMap<String, Value>) -> String {
    let bp = blueprint(None);
    let mut parts = vec![
        "You are one seat on a council in the Analog Chip Factory. Rank the answers below, best first. You do not know who \
         wrote them, and you must judge the arguments, not the authors."
            .to_string(),
        format!("How the council works (the blueprint's words): \"{}\"", council_how(bp)),
        String::new(),
        format!("QUESTION: {question}"),
        String::new(),
    ];
    parts.extend(answer_lines(answers));
    parts.extend([
        String::new(),
        "Give the ranking: every label above, best first.".to_string(),
        "End with the JSON answer the schema describes: ranking, a list of labels.".to_string(),
    ]);
    parts.join("\n")
}

pub fn council_vote_prompt(question: &str, options: &[String], answers: &IndexMap<String, Value>,
                           rankings: &IndexMap<String, Vec<String>>) -> String {
    let bp = blueprint(None);
    let mut ranked: Vec<(&String, &Vec<String>)> = rankings.iter().collect();
    ranked.sort_by(|a, b| a.0.cmp(b.0));
    let ranking_lines: Vec<String> = ranked
        .iter()
        .enumerate()
        .map(|(i, (_, order))| format!("Ranking {}: {}", i + 1, order.join(" > ")))
        .collect();
    let mut parts = vec![
        "You are one seat on a council in the Analog Chip Factory. Vote for one option, after reading every answer and the \
         rankings the seats gave them."
            .to_string(),
        format!("How the council works (the blueprint's words): \"{}\"", council_how(bp)),
        String::new(),
        format!("QUESTION: {question}"),
        "OPTIONS (choose exactly one, copied word for word):".to_string(),
    ];
    parts.extend(options.iter().map(|o| format!("- {o}")));
    parts.push(String::new());
    parts.extend(answer_lines(answers));
    parts.push(String::new());
    if ranking_lines.is_empty() {
        parts.push("(no rankings)".to_string());
    } else {
        parts.extend(ranking_lines);
    }
    parts.extend([
        String::new(),
        "Give your choice. Optionally list task ids to reopen, if an answer shows one must be rerun; leave the list empty \
         if none."
            .to_string(),
        "End with the JSON answer the schema describes: choice and reopen.".to_string(),
    ]);
    parts.join("\n")
}

// ───────────────────────── still to port ─────────────────────────

pub fn maker_prompt(p: &MakerPrompt) -> String { todo!() }
pub fn checker_prompt(p: &CheckerPrompt) -> String { todo!() }
pub fn redteam_prompt(p: &RedteamPrompt) -> String { todo!() }
