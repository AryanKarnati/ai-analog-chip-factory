//! The backends: how an agent call is carried out.
#![allow(unused_variables, dead_code)] // SKELETON: remove when every todo!() is gone

pub mod away;
pub mod claude_code;
pub mod command;
pub mod dryrun;

use crate::machine::Machine;
use factory_core::Result;
use factory_core::contracts::{AgentBackend, AgentConfig, BackendFactory, Settings};
use factory_guard::Guard;
use std::sync::Arc;

/// The backend an agent config names. Error::Invalid for an unknown one.
pub fn make_backend(cfg: &AgentConfig, settings: &Settings, guard: &Arc<Guard>, machine: &Arc<Machine>) -> Result<Arc<dyn AgentBackend>> { todo!() }

/// `make_backend` with the guard and the machine filled in: what the task loop and the council use.
pub fn backend_factory(guard: Arc<Guard>, machine: Arc<Machine>) -> BackendFactory {
    Arc::new(move |cfg, settings| make_backend(cfg, settings, &guard, &machine))
}
