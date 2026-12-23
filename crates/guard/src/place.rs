//! A place of its own: the factory runs in a control group that belongs to it, outside the terminal's.
use crate::Place;
use std::ffi::OsString;

/// Set for the copy of the factory that already runs in its own place.
pub const MARK: &str = "FACTORY_OWN_PLACE";

/// Called first by `factory serve` and by live `factory run`. In its own place already: sets up the groups and returns
/// them. Otherwise it starts the same program again in a place of its own and never returns; where that is impossible
/// it returns `Place::Watch` with one plain sentence that says why.
pub fn settle(args: &[OsString]) -> (Place, Option<String>) { todo!() }
