//! Shared types for every module of the factory.
//!
//! This file is the contract between modules. Builders use these types and never redefine them. The JSON of each type is
//! the JSON the Python factory stored, so an order made there goes on here.

use indexmap::IndexMap;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value, json};
use std::path::PathBuf;
use std::sync::{Arc, LazyLock};

use crate::util::{Signal, now};

// ───────────────────────── names from the blueprint ─────────────────────────

pub const PAGES: [&str; 6] = ["orders", "tests", "library", "requests", "journal", "tools"];
pub const RUNGS: [&str; 5] = ["ref", "guess", "model", "spice", "layout"]; // R G M S L, lowest to highest
pub const KINDS: [&str; 4] = ["make", "lab", "person", "outside"];
pub const ORACLES: [&str; 5] = ["exact", "rule deck", "inside a band", "share that passes", "judgment"];
/// The council's choice that stops the order for a person.
pub const PARK_OPTION: &str = "park the order";
/// The argument written when a council could not reach a quorum.
pub const NO_QUORUM: &str = "The council could not reach a quorum.";
pub const COUNCIL_CAP_OPTIONS: [&str; 4] = ["more budget", "another approach", "the fallback", PARK_OPTION];
pub const FOUNDRY_LEASE: &str = "foundry"; // lease name while the files sit at the foundry

/// An enum whose values are stored and shown as one word each.
macro_rules! words {
    ($(#[$meta:meta])* $name:ident { $($(#[$vmeta:meta])* $var:ident = $text:literal),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum $name { $($(#[$vmeta])* $var),+ }

        impl $name {
            pub const ALL: &'static [$name] = &[$($name::$var),+];
            pub fn as_str(self) -> &'static str {
                match self { $($name::$var => $text),+ }
            }
            pub fn parse(text: &str) -> Option<$name> {
                match text { $($text => Some($name::$var),)+ _ => None }
            }
        }
        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str(self.as_str()) }
        }
        impl Serialize for $name {
            fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> { s.serialize_str(self.as_str()) }
        }
        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(d: D) -> Result<$name, D::Error> {
                let text = String::deserialize(d)?;
                $name::parse(&text).ok_or_else(|| serde::de::Error::custom(format!("{text} is not a {}", stringify!($name))))
            }
        }
    };
}

words! {
    /// A task's place on the work graph (the blueprint's five statuses).
    Status {
        /// a task it needs has never posted
        Blocked = "blocked",
        /// everything it needs is on the pages; waiting for a free loop
        Ready = "ready",
        /// on a lease
        Active = "active",
        /// posted, and nothing it stands on has moved since
        Done = "done",
        /// a person task waiting for its signature
        Person = "person",
    }
}

words! {
    /// Where a task is inside its loop (the blueprint's Task loop steps, plus the branches).
    Step {
        Locked = "locked",
        Ready = "ready",
        Claim = "claim",
        Read = "read",
        Testfirst = "testfirst",
        Make = "make",
        Test = "test",
        Post = "post",
        Unlock = "unlock",
        Done = "done",
        /// a failed try is being written up
        Journal = "journal",
        /// the council is deciding
        Council = "council",
        /// outside: the files are with the foundry
        Foundry = "foundry",
        /// person: waiting for a signature
        Sign = "sign",
    }
}

words! {
    OrderStatus {
        Running = "running",
        Paused = "paused",
        /// the council parked it; a person may resume it
        Parked = "parked",
        Finished = "finished",
    }
}

/// A missing part and a part set to null both read as empty.
fn null_is_empty<'de, D: Deserializer<'de>, T: Default + Deserialize<'de>>(d: D) -> Result<T, D::Error> {
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

/// A whole number that JSON may hold as 3 or as 3.0.
fn whole<'de, D: Deserializer<'de>>(d: D) -> Result<i64, D::Error> {
    let n = serde_json::Number::deserialize(d)?;
    n.as_i64()
        .or_else(|| n.as_f64().filter(|f| f.fract() == 0.0 && f.abs() < 9e15).map(|f| f as i64))
        .ok_or_else(|| serde::de::Error::custom(format!("{n} is not a whole number")))
}

// ───────────────────────── blueprint tasks ─────────────────────────

/// One task exactly as the blueprint (parallel/src/data.json) defines it, or a dynamic lab task.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct TaskDef {
    pub id: String,
    pub name: String,
    pub stage: String,
    pub lane: String,
    pub flow: (i64, i64),
    pub kind: String,
    #[serde(default, deserialize_with = "null_is_empty")]
    pub needs: Vec<String>,
    #[serde(default, deserialize_with = "null_is_empty")]
    pub uses: Vec<String>,
    #[serde(default)]
    pub rung: Option<String>,
    #[serde(default, deserialize_with = "null_is_empty")]
    pub oracle: Vec<String>,
    #[serde(default, deserialize_with = "null_is_empty")]
    pub makes: String,
    #[serde(default)]
    pub test: Option<String>,
    #[serde(default, deserialize_with = "null_is_empty")]
    pub reads: Vec<String>,
    #[serde(default, deserialize_with = "null_is_empty")]
    pub writes: Vec<String>,
    #[serde(default, deserialize_with = "null_is_empty")]
    pub tools: Vec<String>,
    #[serde(default, deserialize_with = "null_is_empty")]
    pub was: String,
    #[serde(default, deserialize_with = "null_is_empty")]
    pub req: Vec<String>,
    #[serde(default)]
    pub who: Option<String>,
    #[serde(default)]
    pub council: Option<String>,
    #[serde(default)]
    pub redo: Option<String>,
    #[serde(default)]
    pub guess: Option<String>,
    #[serde(default)]
    pub sign: Option<String>,
    /// True for lab tasks the factory created from a request.
    #[serde(default, deserialize_with = "null_is_empty")]
    pub dynamic: bool,
}

impl TaskDef {
    /// The agents of this task may search and read the web: it has a tool for that, or its card asks for published figures.
    pub fn needs_web(&self) -> bool {
        self.tools.iter().any(|t| WEB_TOOLS.contains(&t.as_str()))
            || WEB_WORDS.iter().any(|w| self.makes.contains(w) || self.test.as_deref().is_some_and(|t| t.contains(w)))
    }

    /// Unknown keys are left out, as the blueprint also holds the fields of its own page (state, tries, lease ...).
    pub fn from_value(v: &Value) -> crate::Result<TaskDef> {
        TaskDef::deserialize(v).map_err(|e| crate::Error::invalid(format!("a task cannot be read: {e}")))
    }
    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).expect("a task is plain JSON")
    }
    pub fn writes_to(&self, page: &str) -> bool {
        self.writes.iter().any(|p| p == page)
    }
    pub fn reads_from(&self, page: &str) -> bool {
        self.reads.iter().any(|p| p == page)
    }
    pub fn has_tool(&self, name: &str) -> bool {
        self.tools.iter().any(|t| t == name)
    }
}

// ───────────────────────── runtime state ─────────────────────────

/// The live state of one task in one order. Stored by the store, changed only by the engine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TaskState {
    pub order_id: String,
    pub task_id: String,
    pub status: Status,
    pub step: Step,
    /// try number of the current or last run (×N in the UI)
    pub tries: i64,
    /// 0..1 while active, else None
    pub progress: Option<f64>,
    /// loop id, or FOUNDRY_LEASE
    pub lease: Option<String>,
    /// unix time; None for the foundry lease
    pub lease_expires: Option<f64>,
    /// goes up each time a post changes what is on the pages; 0 = never posted
    pub result_version: i64,
    /// something it stands on moved since it posted
    pub stale: bool,
    /// an input moved while it was active
    pub restart: bool,
    /// its closing council sits again once nothing before it is changing
    pub sit_owed: bool,
    /// a run (one or more tries) is in progress
    pub run_open: bool,
    /// 'pass' | 'fail' | 'error' | 'void' | 'expired' | None
    pub last_outcome: Option<String>,
    /// spend of the current run; reset when a new run opens (cap_usd is per run)
    pub spent_usd: f64,
    /// spend of every run of this task in this order
    pub spent_total_usd: f64,
    /// runs in a row that ended in an error (not a failed test); 3 parks the order
    pub errors: i64,
    /// council decisions in this run; MAX_COUNCILS_PER_RUN parks the order
    pub councils: i64,
    pub cap_usd: f64,
    pub max_tries: i64,
    /// dep task id -> result_version the last post stood on
    pub inputs: IndexMap<String, i64>,
    /// dep task id -> result_version when this run read its inputs
    pub claim_inputs: IndexMap<String, i64>,
    /// soft links added at run time (dynamic lab tasks)
    pub extra_uses: Vec<String>,
    /// from the council: another approach / the fallback
    pub approach_hint: Option<String>,
    /// who reopened it and why: [{by, question, choice, argument, ruler}]
    pub reopened: Vec<Value>,
    /// how many of these the current run has read
    pub reopened_read: usize,
    /// the attempt whose folder holds the result of the last post
    pub post_attempt: Option<i64>,
    /// one plain line for the UI
    pub note: String,
    pub updated_at: f64,
}

impl Default for TaskState {
    fn default() -> Self {
        TaskState {
            order_id: String::new(),
            task_id: String::new(),
            status: Status::Blocked,
            step: Step::Locked,
            tries: 1,
            progress: None,
            lease: None,
            lease_expires: None,
            result_version: 0,
            stale: false,
            restart: false,
            sit_owed: false,
            run_open: false,
            last_outcome: None,
            spent_usd: 0.0,
            spent_total_usd: 0.0,
            errors: 0,
            councils: 0,
            cap_usd: 5.0,
            max_tries: 3,
            inputs: IndexMap::new(),
            claim_inputs: IndexMap::new(),
            extra_uses: Vec::new(),
            approach_hint: None,
            reopened: Vec::new(),
            reopened_read: 0,
            post_attempt: None,
            note: String::new(),
            updated_at: now(),
        }
    }
}

impl TaskState {
    pub fn new(order_id: &str, task_id: &str) -> TaskState {
        TaskState { order_id: order_id.into(), task_id: task_id.into(), ..TaskState::default() }
    }
    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).expect("a state is plain JSON")
    }
}

/// One versioned item on one of the six shared pages.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Entry {
    pub order_id: String,
    /// one of PAGES
    pub page: String,
    /// e.g. "set-targets/tokens_per_s", "trace-ops/open", "Q-24", "chip-sim"
    pub key: String,
    /// 1, 2, 3 ... per (order, page, key)
    pub version: i64,
    pub value: Value,
    /// task id, "person", or "factory"
    pub author: String,
    /// one of RUNGS, for numbers
    pub rung: Option<String>,
    pub unit: Option<String>,
    pub attempt_id: Option<i64>,
    /// what it stood on: [{"page","key","version"}]
    pub inputs: Vec<Value>,
    /// tests page only: the hidden part no maker may read
    pub hidden: bool,
    pub created_at: f64,
    pub id: Option<i64>,
}

impl Entry {
    /// True when this entry was written after the other one. Entries written together (at one time) are a tie. The number
    /// tells the order, not the time: the clock of a virtual machine (WSL) steps back by a second now and then.
    pub fn newer_than(&self, other: &Entry) -> bool {
        self.created_at != other.created_at && self.id > other.id
    }

    /// The entry as JSON. `redact_hidden`: a hidden value becomes {"sealed": true}.
    pub fn to_value(&self, redact_hidden: bool) -> Value {
        let mut v = serde_json::to_value(self).expect("an entry is plain JSON");
        if self.hidden && redact_hidden {
            v["value"] = json!({"sealed": true});
        }
        v
    }
}

/// One try of one approach of one task (or one checker / council call).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Attempt {
    pub order_id: String,
    pub task_id: String,
    pub try_n: i64,
    /// 0, 1, ... (the unlike approaches made at once)
    pub approach: i64,
    /// 'maker' | 'checker' | 'redteam' | 'council' | 'foundry' | 'recheck' (no agent)
    pub role: String,
    pub workdir: String,
    pub started_at: f64,
    pub ended_at: Option<f64>,
    /// 'running' | 'pass' | 'fail' | 'error' | 'void' | 'expired'
    pub outcome: String,
    pub cost_usd: f64,
    pub summary: String,
    pub id: Option<i64>,
}

impl Attempt {
    pub fn new(order_id: &str, task_id: &str, try_n: i64, approach: i64, role: &str, workdir: impl Into<String>) -> Attempt {
        Attempt {
            order_id: order_id.into(),
            task_id: task_id.into(),
            try_n,
            approach,
            role: role.into(),
            workdir: workdir.into(),
            started_at: now(),
            ended_at: None,
            outcome: "running".into(),
            cost_usd: 0.0,
            summary: String::new(),
            id: None,
        }
    }
}

/// One line of the factory's running log (what the UI's journal feed shows).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Event {
    pub order_id: String,
    /// 'order' | 'unlock' | 'claim' | 'pass' | 'fail' | 'stale' | 'lease' | 'sign' | 'hold' | 'council' | 'request'
    /// | 'foundry' | 'agent' | 'error' | 'finish' | 'person' | 'tool' | 'memory'
    pub kind: String,
    /// one plain-language sentence
    pub message: String,
    pub task_id: Option<String>,
    #[serde(rename = "loop")]
    pub loop_id: Option<String>,
    pub data: Value,
    pub ts: f64,
    pub id: Option<i64>,
}

impl Event {
    pub fn new(order_id: &str, kind: &str, message: impl Into<String>) -> Event {
        Event {
            order_id: order_id.into(),
            kind: kind.into(),
            message: message.into(),
            task_id: None,
            loop_id: None,
            data: json!({}),
            ts: now(),
            id: None,
        }
    }
}

/// One row of the orders table.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct OrderRow {
    pub id: String,
    pub name: String,
    pub status: OrderStatus,
    /// the order form, a JSON object (null only in a broken row)
    pub form: Value,
    /// the settings the order was placed with; read them with `Settings::from_value`
    pub settings: Value,
    pub created_at: f64,
    pub finished_at: Option<f64>,
    pub note: Option<String>,
}

/// What a task reads before it starts (`Engine::inputs_for`).
#[derive(Debug, Clone, Default)]
pub struct InputsInfo {
    /// dep task id -> the version of its result
    pub versions: IndexMap<String, i64>,
    /// the readable entries on its pages
    pub entries: Vec<Entry>,
    /// soft links whose task has not posted yet: the task starts from a guess there
    pub guessed: Vec<String>,
}

// ───────────────────────── agent backends ─────────────────────────

/// One request to an AI agent. The agent works inside `workdir` and ends with a JSON object matching `schema`.
#[derive(Debug, Clone)]
pub struct AgentCall {
    /// 'maker' | 'checker' | 'redteam' | 'council'
    pub role: String,
    pub order_id: String,
    pub task_id: String,
    pub prompt: String,
    pub workdir: PathBuf,
    /// JSON schema of the final structured answer
    pub schema: Option<Value>,
    /// overrides the backend's default model
    pub model: Option<String>,
    pub timeout_s: f64,
    pub max_budget_usd: Option<f64>,
    pub seed: i64,
    /// e.g. {"try": 2, "approach": 1, "kind": "make", "canary": "..."}
    pub meta: Map<String, Value>,
    /// when set, the backend stops the agent at once (lease lost)
    pub cancel: Option<Arc<Signal>>,
    /// absolute paths the agent may not read or edit (DB, checker folders)
    pub deny_paths: Vec<String>,
    /// what its shell may read besides its folder (`Machine::test_needs`)
    pub read_paths: Vec<String>,
    /// the agent may search and read the web (tasks that must cite sources, see WEB_TOOLS)
    pub web: bool,
}

impl AgentCall {
    pub fn new(role: &str, order_id: &str, task_id: &str, prompt: impl Into<String>, workdir: impl Into<PathBuf>) -> AgentCall {
        AgentCall {
            role: role.into(),
            order_id: order_id.into(),
            task_id: task_id.into(),
            prompt: prompt.into(),
            workdir: workdir.into(),
            schema: None,
            model: None,
            timeout_s: 3600.0,
            max_budget_usd: None,
            seed: 0,
            meta: Map::new(),
            cancel: None,
            deny_paths: Vec::new(),
            read_paths: Vec::new(),
            web: false,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct AgentResult {
    pub ok: bool,
    /// the structured answer, always a JSON object
    pub data: Option<Value>,
    /// the final message as text
    pub text: String,
    pub cost_usd: f64,
    pub duration_s: f64,
    pub error: Option<String>,
    pub transcript_path: Option<String>,
    pub model: Option<String>,
    /// the agent service could not work (usage limit, login, outage): never a failed try
    pub unavailable: bool,
    /// unix time when it should work again, when the service says so
    pub retry_at: Option<f64>,
    /// how many programs of the agent were stopped for using too much memory
    pub memory_kills: u64,
    /// the most memory the agent and its programs used at once, in bytes (0: not measured)
    pub memory_peak: u64,
}

/// Runs one agent call. Never fails: what goes wrong is in the result.
pub trait AgentBackend: Send + Sync {
    /// 'dryrun' | 'claude-code' | 'command'
    fn name(&self) -> &str;
    /// model family label; P5 wants the checker's family to differ from the maker's
    fn family(&self) -> &str;
    fn run(&self, call: &AgentCall, on_event: Option<&(dyn Fn(&str) + Sync)>) -> AgentResult;
}

/// Makes the backend of one agent config. Tests hand in their own.
pub type BackendFactory = Arc<dyn Fn(&AgentConfig, &Settings) -> crate::Result<Arc<dyn AgentBackend>> + Send + Sync>;

// ───────────────────────── structured answers (JSON schemas) ─────────────────────────

fn type_words(name: &str) -> &'static str {
    match name {
        "object" => "an object",
        "array" => "a list",
        "string" => "text",
        "number" => "a number",
        "boolean" => "true or false",
        _ => "null",
    }
}

fn is_type(value: &Value, name: &str) -> bool {
    match name {
        "object" => value.is_object(),
        "array" => value.is_array(),
        "string" => value.is_string(),
        "number" => value.is_number(),
        "boolean" => value.is_boolean(),
        _ => value.is_null(),
    }
}

/// Why value does not fit one of the schemas below, in plain words, or None. Claude Code enforces a schema, another
/// vendor's CLI may not. An extra key is ignored, and an optional key set to null counts as left out.
pub fn schema_problem(value: &Value, schema: &Value, at: &str) -> Option<String> {
    let name = if at.is_empty() { "the answer" } else { at };
    if let Some(options) = schema.get("anyOf").and_then(Value::as_array) {
        let mut last = None;
        for option in options {
            last = Some(schema_problem(value, option, at)?);
        }
        return last;
    }
    if let Some(kind) = schema.get("type").and_then(Value::as_str)
        && !is_type(value, kind)
    {
        return Some(format!("{name} must be {}", type_words(kind)));
    }
    if let Some(allowed) = schema.get("enum").and_then(Value::as_array)
        && !allowed.contains(value)
    {
        let words: Vec<_> = allowed.iter().filter_map(Value::as_str).collect();
        return Some(format!("{name} must be one of: {}", words.join(", ")));
    }
    if let Value::Object(map) = value {
        let required: Vec<&str> =
            schema.get("required").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).collect();
        if let Some(key) = required.iter().find(|k| !map.contains_key(**k)) {
            return Some(format!("{name} has no {key}"));
        }
        for (key, part) in schema.get("properties").and_then(Value::as_object).into_iter().flatten() {
            let Some(inner) = map.get(key).filter(|v| !v.is_null() || required.contains(&key.as_str())) else { continue };
            let place = if at.is_empty() { key.clone() } else { format!("{at}.{key}") };
            if let Some(problem) = schema_problem(inner, part, &place) {
                return Some(problem);
            }
        }
    }
    if let (Value::Array(items), Some(part)) = (value, schema.get("items")) {
        for (i, item) in items.iter().enumerate() {
            if let Some(problem) = schema_problem(item, part, &format!("{name}[{}]", i + 1)) {
                return Some(problem);
            }
        }
    }
    None
}

fn text() -> Value {
    json!({"type": "string"})
}
fn said(description: &str) -> Value {
    json!({"type": "string", "description": description})
}

pub static MAKER_SCHEMA: LazyLock<Value> = LazyLock::new(|| {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["summary", "numbers", "artifacts", "library", "requests", "tools", "journal", "decision_needed"],
        "properties": {
            "summary": said("What was made, in two or three plain sentences."),
            "numbers": {"type": "array", "description": "Every number this task posts to the pages.", "items": {
                "type": "object", "additionalProperties": false, "required": ["name", "value"],
                "properties": {
                    "name": said("snake_case name, unique within the task"),
                    "value": {},
                    "unit": text(),
                    "rung": {"type": "string", "enum": RUNGS},
                    "page": {"type": "string", "enum": PAGES, "description": "default 'orders'; must be one of the task's writes"},
                    "checks": said("Key of an earlier estimate this number measures again at a higher rung, e.g. 'pick-plan/mvm_energy_pj'."),
                    "band": {"type": "array", "items": {"type": "number"}, "minItems": 2, "maxItems": 2,
                             "description": "For an estimate that a later task will measure: the lowest and the highest value your result can bear. A measured value outside it runs your task again."},
                    "note": text()}}},
            "artifacts": {"type": "array", "items": text(), "description": "Files under outputs/ to keep on the pages. A folder stands for the files in it."},
            "library": {"type": "array", "description": "Blocks offered to the library.", "items": {
                "type": "object", "additionalProperties": false, "required": ["name", "description"],
                "properties": {"name": said("letters, digits, _ . - only"), "description": text(),
                               "files": {"type": "array", "items": text(), "description": "the block's files under outputs/"}}}},
            "requests": {"type": "array", "description": "What the factory is missing: each becomes a lab task.", "items": {
                "type": "object", "additionalProperties": false, "required": ["kind", "title", "detail"],
                "properties": {"kind": {"type": "string", "enum": ["block", "tool", "answer", "test"]}, "title": text(), "detail": text(),
                               "made_by": said("The id of the task of this order that makes it already, when one does. Then no lab task starts, and your task runs again when that one posts.")}}},
            "tools": {"type": "array", "description": "Tools this task built or changed (never a ruler).", "items": {
                "type": "object", "additionalProperties": false, "required": ["name", "file", "description"],
                "properties": {"name": text(), "file": text(), "description": text()}}},
            "journal": {"type": "array", "description": "Findings that can be rerun.", "items": {
                "type": "object", "additionalProperties": false, "required": ["finding"],
                "properties": {"finding": text(), "rerun": text()}}},
            "seal": {"type": "array", "description": "Files of test items the factory splits by a secret draw into an open and a hidden part.",
                     "items": {"type": "object", "additionalProperties": false, "required": ["file"],
                               "properties": {"file": said("a JSON list of items under outputs/"),
                                              "hidden_share": {"type": "number", "description": "share kept hidden, 0.1 to 0.9 (default 0.5)"}}}},
            "decision_needed": {"description": "Set only when no number can decide between options; the council decides.",
                                "anyOf": [{"type": "null"}, {
                                    "type": "object", "additionalProperties": false, "required": ["question", "options"],
                                    "properties": {"question": text(), "options": {"type": "array", "items": text()}}}]}
        }
    })
});

/// Every hidden test carries this and a random part (DESIGN §5.5 A).
pub const CANARY: &str = "FACTORY-CANARY-";

pub static TESTWRITER_SCHEMA: LazyLock<Value> = LazyLock::new(|| {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["open_description", "hidden_description"],
        "properties": {
            "open_description": said("What the open part checks, in plain words."),
            "hidden_description": said("What the hidden part checks, without revealing its cases."),
            "unchanged_because": said("Only when you left every file of your earlier test as it was: why it already covers what is new."),
            "rulers": {"type": "array", "description": "Rulers marked missing that this test needs and you wrote.", "items": {
                "type": "object", "additionalProperties": false, "required": ["name", "file", "description"],
                "properties": {"name": text(), "file": said("path under your folder, e.g. rulers/check_em.py"),
                               "description": text()}}}
        }
    })
});

pub static VERDICT_SCHEMA: LazyLock<Value> = LazyLock::new(|| {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["pass", "findings", "case"],
        "properties": {
            "pass": {"anyOf": [{"type": "null"}, {"type": "boolean"}]},
            "findings": {"type": "array", "items": text()},
            "case": said("If it fails: every case that broke the claim, numbered, each written so it can become a test.")
        }
    })
});

pub static COUNCIL_ANSWER_SCHEMA: LazyLock<Value> = LazyLock::new(|| {
    json!({
        "type": "object", "additionalProperties": false, "required": ["choice", "argument", "second", "against"],
        "properties": {"choice": text(), "argument": text(),
                       "second": said("The option to fall back on if your choice fails, copied word for word. Empty when there is none."),
                       "against": said("The strongest argument against your own choice, in a sentence or two.")}
    })
});
pub static COUNCIL_RANK_SCHEMA: LazyLock<Value> = LazyLock::new(|| {
    json!({
        "type": "object", "additionalProperties": false, "required": ["ranking"],
        "properties": {"ranking": {"type": "array", "items": text(), "description": "Answer labels, best first."}}
    })
});
pub static COUNCIL_VOTE_SCHEMA: LazyLock<Value> = LazyLock::new(|| {
    json!({
        "type": "object", "additionalProperties": false, "required": ["choice", "reopen"],
        "properties": {"choice": text(), "reopen": {"type": "array", "items": text(), "description": "Task ids to reopen, if any."}}
    })
});

/// What running a task's test (open part, journal cases and hidden part) found.
#[derive(Debug, Clone, Default)]
pub struct TestOutcome {
    pub passed: bool,
    pub metrics: Map<String, Value>,
    /// the case that broke it, if it failed
    pub case: Option<String>,
    /// what the test itself did wrong: its checker repairs it (DESIGN §5.5 Y)
    pub fault: Option<String>,
    /// one per test file: {"name","part","passed","exit","tail"}
    pub details: Vec<Value>,
}

// ───────────────────────── settings ─────────────────────────

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentConfig {
    /// 'dryrun' | 'claude-code' | 'command'
    #[serde(rename = "type")]
    pub kind: String,
    /// e.g. 'opus', 'sonnet', 'haiku' (Claude Code aliases)
    pub model: Option<String>,
    /// label used for the P5 check
    pub family: String,
    /// 'command' backend: argv template, placeholders {prompt_file} {workdir} {model} {schema_file}
    pub command: Option<Vec<String>>,
    pub effort: Option<String>,
}

impl Default for AgentConfig {
    fn default() -> Self {
        AgentConfig { kind: "dryrun".into(), model: None, family: "dryrun".into(), command: None, effort: None }
    }
}

impl AgentConfig {
    pub fn new(kind: &str, model: Option<&str>, family: &str) -> AgentConfig {
        AgentConfig { kind: kind.into(), model: model.map(Into::into), family: family.into(), ..Default::default() }
    }
    pub fn from_value(v: &Value) -> AgentConfig {
        lenient(v)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// the blueprint's 10 maker loops
    #[serde(deserialize_with = "whole")]
    pub pool_size: i64,
    /// unlike approaches of each try, each in its own folder
    #[serde(deserialize_with = "whole")]
    pub approaches: i64,
    /// the blueprint's maxTries
    #[serde(deserialize_with = "whole")]
    pub max_tries: i64,
    /// spend cap per task run
    pub cap_usd: f64,
    pub lease_ttl_s: f64,
    pub heartbeat_s: f64,
    pub agent_timeout_s: f64,
    pub test_timeout_s: f64,
    pub autostart: bool,
    pub maker: AgentConfig,
    pub checker: AgentConfig,
    pub council: Vec<AgentConfig>,
    /// 'dryrun' | 'local-precheck' | 'manual'
    pub foundry: String,
    /// seconds of wall time per blueprint sim time unit (tests use ~0.01)
    pub dryrun_speed: f64,
    #[serde(deserialize_with = "whole")]
    pub dryrun_seed: i64,
    /// chance a dry-run maker opens a request (becomes a lab task)
    pub dryrun_request_rate: f64,
    /// simulated cost of each dry-run agent call (tests use it to reach the cap)
    pub dryrun_cost_usd: f64,
    /// 'auto' | 'required' | 'off': run live agents' Bash in Claude Code's sandbox
    pub sandbox: String,
    /// extra network domains a sandboxed agent may reach
    pub sandbox_domains: Vec<String>,
    /// AI spend limit of one order; at the limit it parks for a person. 0 = no limit
    pub order_cap_usd: f64,
    /// make the unlike approaches one after another and stop at the first that passes, instead of all at once
    pub approaches_in_turn: bool,
    /// the most memory all agents and tests may use together, in GB. 0 = worked out from this computer
    pub memory_limit_gb: f64,
    /// the most memory one agent (with every program it starts) or one test may use, in GB. 0 = worked out
    pub agent_memory_gb: f64,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            pool_size: 10,
            approaches: 2,
            max_tries: 3,
            cap_usd: 5.0,
            lease_ttl_s: 900.0,
            heartbeat_s: 10.0,
            agent_timeout_s: 3600.0,
            test_timeout_s: 900.0,
            autostart: true,
            maker: AgentConfig::new("dryrun", None, "dryrun-maker"),
            checker: AgentConfig::new("dryrun", None, "dryrun-checker"),
            council: ["dryrun-a", "dryrun-b", "dryrun-c"].map(|f| AgentConfig::new("dryrun", None, f)).to_vec(),
            foundry: "dryrun".into(),
            dryrun_speed: 0.5,
            dryrun_seed: 2026,
            dryrun_request_rate: 0.02,
            dryrun_cost_usd: 0.0,
            sandbox: "auto".into(),
            sandbox_domains: Vec::new(),
            order_cap_usd: 0.0,
            approaches_in_turn: false,
            memory_limit_gb: 0.0,
            agent_memory_gb: 0.0,
        }
    }
}

impl Settings {
    /// Reads stored settings. Unknown keys are ignored, and a part that cannot be read keeps its default.
    pub fn from_value(v: &Value) -> Settings {
        lenient(v)
    }
    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).expect("settings are plain JSON")
    }
    /// True when a real agent (not the dry run) makes or checks: it costs money and runs commands.
    pub fn live(&self) -> bool {
        [&self.maker, &self.checker].into_iter().chain(&self.council).any(|a| a.kind != "dryrun")
    }
    /// P5: the checker comes from another model family than the maker.
    pub fn p5_ok(&self) -> bool {
        self.checker.family != self.maker.family
    }
}

/// Reads what it can: each known key that fits replaces the default, everything else is left as it was.
fn lenient<T: Serialize + DeserializeOwned + Default>(v: &Value) -> T {
    let Ok(Value::Object(mut doc)) = serde_json::to_value(T::default()) else { return T::default() };
    for (key, new) in v.as_object().into_iter().flatten() {
        let Some(old) = doc.get(key).cloned() else { continue };
        doc.insert(key.clone(), new.clone());
        if T::deserialize(&Value::Object(doc.clone())).is_err() {
            doc.insert(key.clone(), old);
        }
    }
    T::deserialize(&Value::Object(doc)).unwrap_or_default()
}

/// What "Use live" changes in the settings. Live orders wait for a person to press Start.
pub static LIVE_PRESET: LazyLock<Value> = LazyLock::new(|| {
    json!({
        "pool_size": 3, "approaches": 1, "cap_usd": 5.0, "foundry": "manual",
        "autostart": false, "order_cap_usd": 50.0, "approaches_in_turn": true,
        "maker": {"type": "claude-code", "model": "opus", "family": "anthropic"},
        "checker": {"type": "claude-code", "model": "sonnet", "family": "anthropic"},
        "council": [{"type": "claude-code", "model": "opus", "family": "anthropic"},
                    {"type": "claude-code", "model": "sonnet", "family": "anthropic"},
                    {"type": "claude-code", "model": "haiku", "family": "anthropic"}],
    })
});

/// Names a maker may give its numbers: no slashes, so a number can never land on a key the engine or checker owns.
pub static NAME_RE: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"^[A-Za-z0-9_][A-Za-z0-9_.-]{0,63}$").expect("a fixed pattern"));
pub const RESERVED_NAMES: [&str; 13] = [
    "summary", "artifacts", "signature", "accepted", "open", "hidden", "case", "form", "tools", "notes", "decision",
    "sealed", "bands",
];
pub const SANDBOX_MODES: [&str; 3] = ["auto", "required", "off"];
/// A task sent to the council this often in one run parks the order for a person; a lab task that a request made is let
/// go instead (DESIGN §4.8).
pub const MAX_COUNCILS_PER_RUN: i64 = 3;
/// A task with one of these tools must cite sources: it gets the web.
pub const WEB_TOOLS: [&str; 2] = ["search-papers", "cost-model"];
/// So does a task whose card asks for figures that only the world outside has: a published chip's measured error, or a
/// foundry's defect density. Its agents have no other way to them (PILOT-LOG.md, F17).
const WEB_WORDS: [&str; 2] = ["published", "defect density"];
/// The council's choices when a maker wants a ruler changed.
pub const RULER_OPTIONS: [&str; 2] = ["keep the ruler", "accept the change"];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_read_what_they_can() {
        let s = Settings::from_value(&json!({"pool_size": 3.0, "cap_usd": 7, "maker": {"type": "claude-code", "model": "opus"},
                                             "approaches": "many", "unknown": 1}));
        assert_eq!((s.pool_size, s.cap_usd, s.approaches), (3, 7.0, 2));
        assert_eq!((s.maker.kind.as_str(), s.maker.model.as_deref(), s.maker.family.as_str()), ("claude-code", Some("opus"), "dryrun"));
        assert!(s.live() && !Settings::default().live() && Settings::default().p5_ok());
        assert_eq!(Settings::from_value(&s.to_value()), s);
    }

    #[test]
    fn a_task_reads_with_nulls_and_extra_keys() {
        let t = TaskDef::from_value(&json!({"id": "a", "name": "A", "stage": "spec", "lane": "x", "flow": [1, 2], "kind": "make",
                                            "needs": null, "uses": ["b"], "state": "ready", "was": null, "rung": null})).unwrap();
        assert_eq!((t.needs.len(), t.uses.as_slice(), t.was.as_str(), t.dynamic), (0, &["b".to_string()][..], "", false));
        assert!(TaskDef::from_value(&json!({"name": "no id"})).is_err());
    }

    #[test]
    fn schema_problems_in_plain_words() {
        let s = json!({"type": "object", "required": ["a"], "properties": {
            "a": {"type": "string"}, "b": {"type": "array", "items": {"type": "number"}},
            "c": {"anyOf": [{"type": "null"}, {"type": "object", "required": ["q"]}]}, "d": {"type": "string", "enum": ["x", "y"]}}});
        let ask = |v: Value| schema_problem(&v, &s, "");
        assert_eq!(ask(json!([])).unwrap(), "the answer must be an object");
        assert_eq!(ask(json!({})).unwrap(), "the answer has no a");
        assert_eq!(ask(json!({"a": null})).unwrap(), "a must be text");
        assert_eq!(ask(json!({"a": "1", "b": [1, true]})).unwrap(), "b[2] must be a number");
        assert_eq!(ask(json!({"a": "1", "c": {}})).unwrap(), "c has no q");
        assert_eq!(ask(json!({"a": "1", "d": "z"})).unwrap(), "d must be one of: x, y");
        assert_eq!(ask(json!({"a": "1", "b": null, "c": null, "extra": 5})), None);
    }
}
