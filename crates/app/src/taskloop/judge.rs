//! TEST, decisions, rulers, the red team, and the post.
#![allow(unused_variables, dead_code, unused_imports)] // SKELETON: remove when every todo!() is gone

use super::{Approach, Flow, Inputs, Job, Outcome, TaskLoop, Tests};
use serde_json::Value;

/// A council that always sits, for the task predict-lock: its card says "The council recommends tapeout, or names what has to
/// change first." The first option is the recommendation; the second names what has to change first.
pub(crate) const CLOSING_TASK: &str = "predict-lock";

impl TaskLoop {
    /// Tests each approach (after the ruler changes and any decision it asked for), then posts the first pass or fails the
    /// try. A decision gives a new test: every approach is tested again against it. A waiting approach is made when its turn
    /// comes and none has passed.
    pub(crate) fn judge(&self, job: &Job, inp: &mut Inputs, tests: Tests, approaches: &mut [Approach]) -> Flow<Outcome> { todo!() }
    /// Before the first test, the council sets the margin or the bar that the card's test uses, once per task. False when the
    /// run stops.
    pub(crate) fn measure_council(&self, job: &Job, inp: &mut Inputs) -> Flow<bool> { todo!() }
    /// The council that always sits for the closing task. True when the result may be posted, False when the run stops.
    pub(crate) fn closed_by_council(&self, job: &Job, winner: &Approach, held: bool) -> Flow<bool> { todo!() }
    /// Runs the open and hidden parts on one approach, then the red team if the oracle is judgment.
    pub(crate) fn test_one(&self, job: &Job, inp: &Inputs, tests: &Tests, ap: &mut Approach) -> Flow<()> { todo!() }
    /// Posts the winner. held: it is the earlier result, posted again as it is.
    pub(crate) fn post(&self, job: &Job, inp: &Inputs, approaches: &mut [Approach], winner: usize, held: bool) -> Flow<Outcome> { todo!() }
}

/// The answer with every part present, so every test reads the same shape.
pub(crate) fn whole(answer: &Value, rung: Option<&str>, page: Option<&str>) -> Value { todo!() }
