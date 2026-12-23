//! Runs a task's tests against one maker approach (DESIGN.md §5.2), checks that a test can fail (§5.5 I) and self-tests
//! a ruler (§5.5 A).
#![allow(unused_variables, dead_code)] // SKELETON: remove when every todo!() is gone

use crate::machine::Machine;
use factory_core::contracts::TestOutcome;
use factory_core::util::Signal;
use factory_guard::Guard;
use indexmap::IndexMap;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// File name -> text.
pub type Files = IndexMap<String, String>;
/// ("open" or "hidden", its files)
pub type Part = (String, Files);
/// (a folder, {folder in it: folder it shows read-only}) -> the command prefix that runs a program with only it writable
pub type Jail = Arc<dyn Fn(&Path, &IndexMap<String, PathBuf>) -> Vec<String> + Send + Sync>;

/// Where and how tests run: the same for every call of one task run.
#[derive(Clone)]
pub struct Bench {
    pub machine: Arc<Machine>,
    pub guard: Arc<Guard>,
    /// the task the tests are for (what the dashboard calls the job)
    pub label: String,
    pub python: Option<String>,
    pub hidden_root: Option<PathBuf>,
    /// the hidden items of sealed prompts, by file name
    pub sealed: Files,
    pub jail: Option<Jail>,
    pub timeout_s: f64,
    /// stops a wait for memory
    pub cancel: Option<Arc<Signal>>,
}

/// Runs every test file of every part on what lies in approach_dir. `verify` looks at the rulers before and after.
/// base_dir holds the factory's own inputs/ and tools/.
pub fn run_tests(bench: &Bench, parts: &[Part], approach_dir: &Path, answer: &Value, base_dir: Option<&Path>,
                 verify: Option<&dyn Fn(&Path) -> Vec<String>>) -> TestOutcome { todo!() }
/// What is wrong with a test, before it is used: it must run, follow the rules and fail when nothing was made.
pub fn check_tests(bench: &Bench, parts: &[Part], base_dir: &Path) -> Vec<String> { todo!() }
/// Runs a ruler's --help and --selftest. None when both exit 0, else one plain sentence.
pub fn selftest_ruler(bench: &Bench, path: &Path) -> Option<String> { todo!() }
/// Copies what is in src into dst (made if missing); links stay links.
pub fn copy_folder(src: &Path, dst: &Path) -> std::io::Result<()> { todo!() }
/// Puts made.py beside the tests in this folder. The factory's own always replaces one that is there.
pub fn put_made(folder: &Path) -> std::io::Result<()> { todo!() }
