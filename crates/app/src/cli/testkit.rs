//! What the command line's tests share: a command as text goes in, what it printed comes out.
#![allow(dead_code)]

use super::{Command, Console, Line, execute};
use crate::factory::Factory;
use clap::Parser;
use factory_agents::machine::Machine;
use factory_guard::{Guard, Place};
use std::path::Path;
use std::sync::Arc;

pub struct Said {
    pub code: u8,
    pub out: String,
    pub err: String,
}

/// The command in `line`, for example `["order", "--preset", "pilot"]`.
pub fn args(line: &[&str]) -> Command {
    parse(line).expect("a valid command line").command.expect("a command")
}
/// The same for a line that may be refused.
pub(super) fn parse(line: &[&str]) -> Result<Line, clap::Error> {
    Line::try_parse_from(std::iter::once("factory").chain(line.iter().copied()))
}

/// Runs a command on this computer and gives back what it printed.
pub fn shell(line: &[&str]) -> Said {
    shell_on(Machine::here(), line)
}
/// The same on a computer of the test's own.
pub fn shell_on(machine: Arc<Machine>, line: &[&str]) -> Said {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = execute(&args(line), Place::Watch, &mut Console { out: &mut out, err: &mut err, machine });
    Said { code, out: String::from_utf8(out).unwrap(), err: String::from_utf8(err).unwrap() }
}

/// The same runs folder as an open factory, to prepare or look at what a command works on.
pub fn factory(runs: &Path) -> Factory {
    Factory::open(runs, None, Machine::here(), Guard::off()).unwrap()
}

/// A computer of the test's own in `dir`: its own folders and home, and a PATH that holds only the `programs`, each a script
/// with the body given (`exit 0`, `echo …`). `env` is added to its environment.
pub fn fake_computer(dir: &Path, programs: &[(&str, &str)], env: &[(&str, &str)]) -> Arc<Machine> {
    use std::os::unix::fs::PermissionsExt;
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    for (name, body) in programs {
        let path = bin.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let mut vars: std::collections::BTreeMap<String, String> =
        env.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    vars.insert("PATH".into(), bin.to_string_lossy().into_owned());
    Arc::new(Machine::new(dir.join("repo"), dir.join("home"), vars))
}

/// Runs `f` with a console on `machine`, and gives back what it returned and what was printed (out, err).
pub fn with_console<R>(machine: &Arc<Machine>, f: impl FnOnce(&mut Console) -> R) -> (R, String, String) {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let result = f(&mut Console { out: &mut out, err: &mut err, machine: machine.clone() });
    (result, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
}
