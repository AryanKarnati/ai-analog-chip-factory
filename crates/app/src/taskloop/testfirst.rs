//! TESTFIRST: the test is written before anything is made, checked, and repaired once when it breaks; and the earlier
//! result is tested again before a rerun makes a new one (DESIGN §5.0, §5.5 A, I, U, W, Y).
#![allow(unused_variables, dead_code, unused_imports)] // SKELETON: remove when every todo!() is gone

use super::{Flow, Inputs, Job, Outcome, TaskLoop, Tests};

impl TaskLoop {
    /// Reuses the stored test if it still matches the inputs, cases and decisions; otherwise the checker writes it.
    pub(crate) fn testfirst(&self, job: &Job, inp: &mut Inputs) -> Flow<Tests> { todo!() }
    /// The checker repairs a test that broke a rule or ended without a verdict (§5.5 Y). Once per try.
    pub(crate) fn repair(&self, job: &Job, inp: &mut Inputs, tests: &Tests, fault: &str) -> Flow<Tests> { todo!() }
    /// Tests the result of the last post again on the inputs as they are now (§5.5 U). None when the maker is needed.
    /// `tests` is the test the try goes on with: a repair replaces it.
    pub(crate) fn recheck(&self, job: &Job, inp: &mut Inputs, tests: &mut Tests) -> Flow<Option<Outcome>> { todo!() }
}
