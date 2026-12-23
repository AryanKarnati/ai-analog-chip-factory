//! What this computer gives the agents (DESIGN.md §7.4): programs, the lab Python, model folders, the sandbox and the
//! pre-flight check for a live order.
#![allow(unused_variables, dead_code)] // SKELETON: remove when every todo!() is gone

use factory_core::contracts::Settings;
use indexmap::IndexMap;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The computer as the factory sees it. Everything it reads from the outside is in here, so a test can hand in its own.
pub struct Machine {
    /// the repository
    pub root: PathBuf,
    pub home: PathBuf,
    /// the environment of this process
    pub env: BTreeMap<String, String>,
    // plus caches (lab packages, sandbox check): the builder of this module adds them
}

impl Machine {
    /// This computer, looked at once and then kept.
    pub fn here() -> Arc<Machine> { todo!() }
    pub fn new(root: impl Into<PathBuf>, home: impl Into<PathBuf>, env: BTreeMap<String, String>) -> Machine { todo!() }

    /// Programs unpacked without root (bubblewrap, socat).
    pub fn tools_dir(&self) -> PathBuf { self.root.join(".tools") }
    /// The Python that agents and tests use (numpy, torch, ...).
    pub fn lab_dir(&self) -> PathBuf { self.root.join(".lab") }
    /// Model weights, one folder per model.
    pub fn models_dir(&self) -> PathBuf { self.root.join("models") }
    /// Launchers that come first on an agent's PATH.
    pub fn agent_bin(&self) -> PathBuf { self.root.join("assets/bin") }

    pub fn search_path(&self) -> String { todo!() }
    pub fn which(&self, name: &str) -> Option<String> { todo!() }
    /// $FACTORY_PYTHON, else the lab's, else python3 on the PATH.
    pub fn lab_python(&self) -> String { todo!() }
    /// {"numpy": "2.1.0" or null, …}. One subprocess, kept.
    pub fn lab_packages(&self) -> Value { todo!() }
    /// The environment for an agent's commands: login-looking variables dropped, the lab on PATH, models offline.
    pub fn agent_env(&self) -> BTreeMap<String, String> { todo!() }
    /// The environment for tests and rulers: only the names an allow-list lists, the lab on PATH.
    pub fn test_env(&self) -> BTreeMap<String, String> { todo!() }
    /// The bubblewrap prefix that runs one test (DESIGN.md §5.5 R).
    pub fn jail(&self, root: &Path, hide: &[PathBuf], shown: &IndexMap<String, PathBuf>, needs: &[String]) -> Vec<String> { todo!() }
    /// The bubblewrap prefix that runs a program a maker made, inside a test's jail (DESIGN.md §5.5 Y).
    pub fn inner_jail(&self, root: &Path, shown: &[String]) -> Vec<String> { todo!() }
    pub fn test_needs(&self, form: Option<&Value>) -> Vec<String> { todo!() }
    pub fn secret_paths(&self) -> Vec<String> { todo!() }
    pub fn model_folder(&self, model_id: &str) -> PathBuf { todo!() }
    pub fn find_model(&self, form: &Value) -> Option<String> { todo!() }
    pub fn sandbox_available(&self) -> bool { todo!() }
    pub fn versions(&self) -> Value { todo!() }
    /// What the prompts tell the agents about this machine.
    pub fn facts(&self) -> Value { todo!() }
    /// Is this machine ready for this order? Empty when the settings run no real agent. Never fails.
    pub fn preflight(&self, settings: &Settings, form: Option<&Value>) -> Vec<Value> { todo!() }
    /// Which programs, process kits and sandbox tools this machine has (Python: ToolRegistry.health).
    pub fn health(&self) -> Value { todo!() }
}
