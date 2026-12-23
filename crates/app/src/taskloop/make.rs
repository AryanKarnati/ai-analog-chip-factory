//! MAKE: the unlike approaches, each in its own folder (DESIGN §5.1, §5.5 D, L), all at once or one after another.
#![allow(unused_variables, dead_code, unused_imports)] // SKELETON: remove when every todo!() is gone

use super::{Approach, Flow, Inputs, Job, TaskLoop, Tests};

impl TaskLoop {
    /// Makes the approaches. Halt::TryFailed when the money is used up. One after another
    /// (`Settings::approaches_in_turn`): only the first is made here, the others are Mark::Waiting.
    pub(crate) fn make(&self, job: &Job, inp: &Inputs, tests: &Tests) -> Flow<Vec<Approach>> { todo!() }
    /// Makes one waiting approach, with its share of the money that is left (`left`: how many are still to be made, this one
    /// too). False when there is no money for it: then it stays waiting.
    pub(crate) fn make_next(&self, job: &Job, inp: &Inputs, tests: &Tests, ap: &mut Approach, left: usize) -> Flow<bool> { todo!() }
    /// The approach folder: inputs/, tools/, the open tests, the cases, outputs/ and the previous run's files.
    pub(crate) fn prepare(&self, job: &Job, ap: &Approach, inp: &Inputs, tests: &Tests) -> Flow<()> { todo!() }
    /// One maker call. Sets the approach's answer or its failure. An unavailable agent closes the attempt and halts.
    pub(crate) fn make_one(&self, job: &Job, inp: &Inputs, ap: &mut Approach, tests: &Tests, budget: f64) -> Flow<()> { todo!() }
    /// The task's tools that are still missing: the rulers its checker writes (ruler), or what its maker builds.
    pub(crate) fn missing(&self, job: &Job, inp: &Inputs, ruler: bool) -> Vec<String> { todo!() }
    /// What one call may still spend: never less than a cent.
    pub(crate) fn budget(&self, job: &Job) -> Flow<f64> { todo!() }
}
