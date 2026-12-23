//! `setup` (DESIGN.md §7.4): prepares this computer without root, inside the repository.
//!
//! Sandbox: bubblewrap and socat unpacked from the Debian/Ubuntu archive into .tools/. Lab: a virtual environment in .lab/ with
//! the lab packages (torch from the CPU index). Model: a Hugging Face model's files in models/<id>/.
#![allow(unused_variables, dead_code)] // SKELETON: remove when every todo!() is gone

use super::{Console, Setup};
use factory_agents::machine::Machine;
use std::path::Path;

/// How a program ended: its exit code (None when it could not be started).
pub type Exit = Option<i32>;
/// Starts a program and waits for it: the words of the command, and the folder it runs in. Tests put a recorder here, so that they
/// need no network.
pub type RunProgram<'a> = dyn FnMut(&[String], Option<&Path>) -> Exit + 'a;

/// The real one. What the program prints is read and thrown away, as Python did.
pub fn run_program(words: &[String], folder: Option<&Path>) -> Exit { todo!() }

/// Runs the chosen steps in order (sandbox and lab when none was chosen). True when all of them worked.
pub fn setup(args: &Setup, machine: &Machine, run: &mut RunProgram, con: &mut Console) -> bool { todo!() }
