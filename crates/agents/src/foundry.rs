//! Outside adapters: the foundry that takes the signed bundle (DESIGN.md §5.3).
#![allow(unused_variables, dead_code)] // SKELETON: remove when every todo!() is gone

use crate::machine::Machine;
use factory_core::Result;
use serde_json::Value;
use std::path::Path;
use std::sync::Arc;

pub const LAYOUT_SUFFIXES: [&str; 3] = [".gds", ".gds2", ".oas"];

/// status: "accepted" | "rejected" | "pending"
#[derive(Debug, Clone, PartialEq, Default)]
pub struct FoundryAnswer {
    pub status: String,
    pub report: String,
}

pub trait Foundry: Send + Sync {
    /// 'dryrun' | 'local-precheck' | 'manual'
    fn name(&self) -> &str;
    fn submit(&self, order_id: &str, bundle_dir: &Path, attempt: i64) -> Result<FoundryAnswer>;
}

/// Makes the adapter called name, from the blueprint's sim part and the dry run's seed. Tests hand in their own.
pub type FoundryFactory = Arc<dyn Fn(&str, Option<&Value>, i64) -> Result<Box<dyn Foundry>> + Send + Sync>;

/// Problems with the bundle's manifest, in plain words. Empty when every file matches.
pub fn manifest_findings(bundle_dir: &Path) -> Vec<String> { todo!() }
/// Error::Invalid for an unknown name.
pub fn make_foundry(name: &str, sim: Option<&Value>, seed: i64, machine: &Arc<Machine>) -> Result<Box<dyn Foundry>> { todo!() }
