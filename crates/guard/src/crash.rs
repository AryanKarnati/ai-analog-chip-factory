//! One factory per runs folder, and a note when the last one was stopped without warning.
use factory_core::Result;
use std::path::Path;

/// Held while the factory runs. Dropping it says that the factory stopped as it should.
pub struct RunLock {}

/// How the factory before this one ended.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LastEnd {
    /// it stopped as it should, or there was none
    Clean,
    /// it was cut off; `last_seen` is the last time it is known to have run (unix time)
    CutOff { last_seen: f64 },
}

impl RunLock {
    /// Error::Invalid when another factory works in this folder: the text says where its website is.
    pub fn take(runs_dir: &Path, address: &str) -> Result<(RunLock, LastEnd)> { todo!() }
    /// Notes that the factory still runs. Called about once a minute.
    pub fn beat(&self) { todo!() }
}
