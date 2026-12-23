//! The simulated agent: no model is called. It is free and gives the same result for the same order, task and try.
#![allow(unused_variables, dead_code)] // SKELETON: remove when every todo!() is gone

use factory_core::contracts::{AgentBackend, AgentCall, AgentConfig, AgentResult, Settings};
use serde_json::Value;

pub struct DryRunBackend {
    cfg: AgentConfig,
    settings: Settings,
    sim: Value,
}

impl DryRunBackend {
    /// sim None: the blueprint's own `sim` part.
    pub fn new(cfg: &AgentConfig, settings: &Settings, sim: Option<Value>) -> DryRunBackend { todo!() }
}

impl AgentBackend for DryRunBackend {
    fn name(&self) -> &str { "dryrun" }
    fn family(&self) -> &str { &self.cfg.family }
    fn run(&self, call: &AgentCall, on_event: Option<&(dyn Fn(&str) + Sync)>) -> AgentResult { todo!() }
}
