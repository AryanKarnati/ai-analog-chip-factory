//! The council (DESIGN.md §6.3): seats answer alone, rank each other's answers, then vote.
#![allow(unused_variables, dead_code)] // SKELETON: remove when every todo!() is gone

use factory_core::Result;
use factory_core::contracts::{AgentConfig, BackendFactory, Settings};
use factory_core::store::Store;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// One question for the council.
#[derive(Debug, Clone)]
pub struct Question<'a> {
    pub order_id: &'a str,
    pub task_id: &'a str,
    pub question: &'a str,
    pub options: &'a [String],
    pub context: &'a str,
    pub seats: &'a [AgentConfig],
    pub settings: &'a Settings,
}

/// What the task loop needs from a council. Tests hand in their own.
pub trait Decide: Send + Sync {
    /// The decision record (with its id). Error::Unavailable when too few seats could work to make a quorum.
    fn decide(&self, q: &Question) -> Result<Value>;
}

pub struct Council {
    store: Arc<Store>,
    runs_dir: PathBuf,
    backends: BackendFactory,
}

impl Council {
    pub fn new(store: Arc<Store>, runs_dir: &Path, backends: BackendFactory) -> Council {
        Council { store, runs_dir: runs_dir.to_path_buf(), backends }
    }
}

impl Decide for Council {
    fn decide(&self, q: &Question) -> Result<Value> { todo!() }
}
