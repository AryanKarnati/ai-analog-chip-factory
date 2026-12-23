//! The prompts (DESIGN.md §6.2): plain functions that return text.
#![allow(unused_variables, dead_code)] // SKELETON: remove when every todo!() is gone

use factory_core::contracts::{InputsInfo, OrderRow, TaskDef};
use indexmap::IndexMap;
use serde_json::Value;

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

pub fn maker_prompt(p: &MakerPrompt) -> String { todo!() }
pub fn checker_prompt(p: &CheckerPrompt) -> String { todo!() }
pub fn redteam_prompt(p: &RedteamPrompt) -> String { todo!() }
pub fn council_context(p: &CouncilContext) -> String { todo!() }
pub fn council_answer_prompt(question: &str, options: &[String], context: &str) -> String { todo!() }
/// answers: label -> {"choice", "argument"}
pub fn council_rank_prompt(question: &str, answers: &IndexMap<String, Value>) -> String { todo!() }
pub fn council_vote_prompt(question: &str, options: &[String], answers: &IndexMap<String, Value>,
                           rankings: &IndexMap<String, Vec<String>>) -> String { todo!() }
