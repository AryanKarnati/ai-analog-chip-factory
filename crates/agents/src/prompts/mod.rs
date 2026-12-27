//! The prompts (DESIGN.md §6.2): plain functions that return text. Every text is the Python text, letter for letter; the
//! tests compare them with it. The lines that every role shares are in parts; each role has a file of its own.
use factory_core::contracts::{InputsInfo, OrderRow, TaskDef};
use serde_json::Value;

mod checker;
mod council;
mod maker;
mod parts;

pub use checker::{checker_prompt, redteam_prompt};
pub use council::{council_answer_prompt, council_context, council_rank_prompt, council_vote_prompt};
pub use maker::maker_prompt;
pub use parts::{APPROACHES, SEAL_TOOL};

#[cfg(test)]
use {council::*, parts::*};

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
    /// the approaches are made one after another; the next one is made only when this one does not pass
    pub in_turn: bool,
    /// how the last try ended, when what it left is in earlier/
    pub earlier: Option<&'a str>,
}
impl<'a> MakerPrompt<'a> {
    pub fn new(task: &'a TaskDef, order: &'a OrderRow, info: &'a InputsInfo, tools_index: &'a Value) -> MakerPrompt<'a> {
        MakerPrompt {
            task,
            order,
            info,
            tools_index,
            cases: &[],
            approach: 0,
            approach_hint: None,
            decisions: &[],
            rerun: None,
            open_description: "",
            machine: None,
            web: false,
            approaches: 1,
            minutes: None,
            budget_usd: None,
            blueprint_raw: None,
            stopped: &[],
            asked: &[],
            tasks: &[],
            in_turn: false,
            earlier: None,
        }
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
    /// the minutes after which the factory stops one test file
    pub test_minutes: Option<f64>,
    pub budget_usd: Option<f64>,
    pub blueprint_raw: Option<&'a Value>,
}
impl<'a> CheckerPrompt<'a> {
    pub fn new(task: &'a TaskDef, order: &'a OrderRow, info: &'a InputsInfo, canary: &'a str) -> CheckerPrompt<'a> {
        CheckerPrompt {
            task,
            order,
            info,
            cases: &[],
            canary,
            tools_index: None,
            decisions: &[],
            problems: &[],
            rerun: None,
            machine: None,
            web: false,
            sealed: &[],
            earlier: false,
            minutes: None,
            test_minutes: None,
            budget_usd: None,
            blueprint_raw: None,
        }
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
    /// what broke the earlier tries
    pub cases: &'a [String],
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
        CouncilContext {
            task,
            order,
            cases: &[],
            decisions: &[],
            report: "",
            spent: None,
            cap: None,
            tries: None,
            note: "",
            choices: false,
            runner_up: None,
            stage_line: "",
            optional: false,
            blueprint_raw: None,
        }
    }
}

#[cfg(test)]
#[path = "../prompts_tests.rs"]
mod tests;
