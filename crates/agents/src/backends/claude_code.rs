//! Claude Code, through its command line (claude -p).
#![allow(unused_variables, dead_code)] // SKELETON: remove when every todo!() is gone

use crate::machine::Machine;
use factory_core::contracts::{AgentBackend, AgentCall, AgentConfig, AgentResult, Settings};
use factory_guard::Guard;
use std::sync::Arc;

pub struct ClaudeCodeBackend {
    cfg: AgentConfig,
    settings: Settings,
    guard: Arc<Guard>,
    machine: Arc<Machine>,
}

impl ClaudeCodeBackend {
    pub fn new(cfg: &AgentConfig, settings: &Settings, guard: Arc<Guard>, machine: Arc<Machine>) -> ClaudeCodeBackend {
        ClaudeCodeBackend { cfg: cfg.clone(), settings: settings.clone(), guard, machine }
    }
}

impl AgentBackend for ClaudeCodeBackend {
    fn name(&self) -> &str { todo!() }
    fn family(&self) -> &str { &self.cfg.family }
    fn run(&self, call: &AgentCall, on_event: Option<&(dyn Fn(&str) + Sync)>) -> AgentResult { todo!() }
}
