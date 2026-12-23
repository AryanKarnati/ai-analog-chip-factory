//! The command line (DESIGN.md §8.3): `./run.sh <command>`, or `factory <command>`.
//!
//! serve, order, run, status, sign, foundry, change, show, setup, doctor. Each command opens the same database under --runs.
//! `main` is the program. `execute` is everything after the factory has its place on this computer: tests call it with a console
//! of their own.

mod doctor;
mod orders;
mod run;
mod serve;
mod setup;

#[cfg(test)]
pub(crate) mod testkit;

use crate::factory::{Factory, new_guard};
use clap::{Args, CommandFactory, Parser, Subcommand};
use factory_agents::machine::Machine;
use factory_core::store::Store;
use factory_core::util::default_runs_dir;
use factory_core::{Error, Result};
use factory_guard::{Guard, Place, place};
use std::ffi::OsString;
use std::fmt::Display;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

#[derive(Parser, Debug)]
#[command(name = "factory", about = "The Analog Chip Factory.", disable_help_subcommand = true)]
struct Line {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand, Debug, Clone)]
pub enum Command {
    /// run the web server and the dashboard
    Serve(Serve),
    /// place an order and print its id
    Order(Order),
    /// run an order headlessly until it finishes
    Run(Run),
    /// counts, what waits for a person, and the last events
    Status { order: String, #[command(flatten)] runs: Runs },
    /// sign a person task
    Sign(Sign),
    /// record the foundry's answer
    Foundry(Foundry),
    /// change an order's fields; every task reads the change again
    Change(Change),
    /// the summaries of the done tasks, or one task's numbers and files
    Show { order: String, task: Option<String>, #[command(flatten)] runs: Runs },
    /// prepare the sandbox, the lab Python and a model's files (no root)
    Setup(Setup),
    /// check the programs, the process kits, the memory and the P5 setting
    Doctor {
        /// also make one tiny `claude -p` call
        #[arg(long)]
        ping: bool,
        #[command(flatten)]
        runs: Runs,
    },
}

#[derive(Args, Debug, Clone, Default)]
pub struct Runs {
    /// the runs folder (default: ./runs)
    #[arg(long, value_name = "DIR", overrides_with = "runs", value_parser = runs_folder)]
    runs: Option<PathBuf>,
}
impl Runs {
    /// The runs folder; an empty name means the default one.
    pub fn dir(&self) -> PathBuf {
        self.runs.clone().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(default_runs_dir)
    }
}

/// A folder name as typed, an empty one included (it means the default folder).
fn runs_folder(text: &str) -> std::result::Result<PathBuf, String> {
    Ok(PathBuf::from(text))
}

/// A time limit in seconds. 0 means no limit; nan is no time at all.
fn parse_timeout(text: &str) -> std::result::Result<f64, String> {
    let seconds: f64 = text.parse().map_err(|_| format!("`{text}` is not a number of seconds, such as 200"))?;
    if seconds.is_nan() {
        return Err("--timeout needs a number of seconds, such as 200 (0 means no limit); nan is not a time".into());
    }
    Ok(seconds)
}

#[derive(Args, Debug, Clone)]
pub struct Serve {
    /// the address to open (127.0.0.1 is this computer only; 0.0.0.0 is every address)
    #[arg(long, default_value = "127.0.0.1")]
    pub host: String,
    /// the port of the web address
    #[arg(long, default_value_t = 8765)]
    pub port: u16,
    /// another host name the dashboard may be reached by (with --host 0.0.0.0; repeatable)
    #[arg(long, value_name = "NAME")]
    pub allow_host: Vec<String>,
    #[command(flatten)]
    pub runs: Runs,
}

#[derive(Args, Debug, Clone)]
pub struct Order {
    #[arg(long, value_parser = ["order1", "pilot"], default_value = "order1")]
    pub preset: String,
    /// use the live settings for this order
    #[arg(long)]
    pub live: bool,
    /// the order's name
    #[arg(long, value_name = "TEXT", allow_hyphen_values = true, overrides_with = "name")]
    pub name: Option<String>,
    /// a folder with the model's files (default: models/<id> when it exists)
    #[arg(long, value_name = "DIR", overrides_with = "model_path")]
    pub model_path: Option<String>,
    #[command(flatten)]
    pub runs: Runs,
}

#[derive(Args, Debug, Clone)]
pub struct Run {
    pub order: String,
    /// sign the person tasks as they appear (dry run only: a person signs a live order)
    #[arg(long)]
    pub auto_sign: bool,
    /// give up after S seconds
    #[arg(long, value_name = "S", allow_hyphen_values = true, overrides_with = "timeout", value_parser = parse_timeout)]
    pub timeout: Option<f64>,
    /// start a live order: its real agents cost money
    #[arg(long)]
    pub yes: bool,
    /// start a live order even when a check is not ready
    #[arg(long)]
    pub anyway: bool,
    #[command(flatten)]
    pub runs: Runs,
}

#[derive(Args, Debug, Clone)]
pub struct Sign {
    pub order: String,
    pub task: String,
    /// who signs
    /// the name of the person who signs
    #[arg(long = "as", value_name = "NAME", allow_hyphen_values = true, overrides_with = "name")]
    pub name: String,
    #[arg(long, default_value = "", allow_hyphen_values = true, overrides_with = "note")]
    pub note: String,
    #[command(flatten)]
    pub runs: Runs,
}

#[derive(Args, Debug, Clone)]
#[command(group = clap::ArgGroup::new("answer").required(true).args(["accept", "reject"]))]
#[command(group = clap::ArgGroup::new("sums").args(["checksums", "no_checksums"]))]
pub struct Foundry {
    pub order: String,
    /// the foundry accepted the files
    #[arg(long)]
    pub accept: bool,
    /// the foundry rejected the files
    #[arg(long)]
    pub reject: bool,
    #[arg(long, value_name = "TEXT", default_value = "", allow_hyphen_values = true, overrides_with = "report")]
    pub report: String,
    /// a text file with the SHA-256 checksums the foundry shows, one per file
    #[arg(long, value_name = "FILE", overrides_with = "checksums")]
    pub checksums: Option<PathBuf>,
    /// the foundry shows no checksums
    #[arg(long)]
    pub no_checksums: bool,
    #[command(flatten)]
    pub runs: Runs,
}

#[derive(Args, Debug, Clone)]
pub struct Change {
    pub order: String,
    /// a field to change, e.g. budget_usd=5000 or targets.tokens_per_s=10000 (repeatable)
    #[arg(long, value_name = "FIELD=VALUE", required = true)]
    pub set: Vec<String>,
    #[command(flatten)]
    pub runs: Runs,
}

#[derive(Args, Debug, Clone)]
pub struct Setup {
    /// bubblewrap and socat for agents' shell commands
    #[arg(long)]
    pub sandbox: bool,
    /// the lab Python with numpy, scipy, torch and more (about 2 GB)
    #[arg(long)]
    pub lab: bool,
    /// fetch a Hugging Face model into models/
    #[arg(long, value_name = "HF_ID", overrides_with = "model")]
    pub model: Option<String>,
}

/// Where a command prints, and the computer it works on.
pub struct Console<'a> {
    pub out: &'a mut (dyn Write + 'a),
    pub err: &'a mut (dyn Write + 'a),
    pub machine: Arc<Machine>,
}
impl Console<'_> {
    /// One line for the person, shown at once. A closed output (`| head`) is no error.
    pub fn say(&mut self, line: impl Display) {
        let _ = writeln!(self.out, "{line}").and_then(|()| self.out.flush());
    }
    /// One line that says what went wrong.
    pub fn complain(&mut self, line: impl Display) {
        let _ = writeln!(self.err, "{line}").and_then(|()| self.err.flush());
    }
}

/// The program. Call it before any thread exists: `serve` and a live `run` may start the program again in a place of its own.
pub fn main(args: &[OsString]) -> ExitCode {
    let line = Line::try_parse_from(std::iter::once(OsString::from("factory")).chain(args.iter().cloned()));
    let command = match line {
        Ok(Line { command: Some(command) }) => command,
        Ok(Line { command: None }) => {
            let _ = Line::command().print_help();
            return ExitCode::FAILURE;
        }
        Err(e) => e.exit(),
    };
    let (place, why) = if wants_a_place(&command) { place::settle(args) } else { (Place::Watch, None) };
    let (mut out, mut err) = (std::io::stdout(), std::io::stderr());
    let mut con = Console { out: &mut out, err: &mut err, machine: Machine::here() };
    if let Some(why) = why {
        con.say(why);
    }
    ExitCode::from(execute(&command, place, &mut con))
}

/// Only what starts real agents needs a place of its own.
fn wants_a_place(command: &Command) -> bool {
    match command {
        Command::Serve(_) => true,
        Command::Run(run) => is_live(&run.runs.dir(), &run.order).unwrap_or(false),
        _ => false,
    }
}

/// Looks into the database only: no thread may start before the factory has its place.
fn is_live(runs: &Path, order: &str) -> Result<bool> {
    let file = runs.join("factory.sqlite");
    if !file.is_file() {
        return Ok(false);
    }
    let order = Store::open(&file)?.get_order(order)?;
    Ok(order.is_some_and(|o| factory_core::contracts::Settings::from_value(&o.settings).live()))
}

/// Carries a command out. The exit code: 0 when it worked, 1 when it did not.
pub fn execute(command: &Command, place: Place, con: &mut Console) -> u8 {
    let done = match command {
        Command::Serve(a) => serve::serve(a, place, con),
        Command::Run(a) => run::run(a, place, con),
        Command::Order(a) => open(&a.runs, con).and_then(|f| orders::order(a, &f, con)),
        Command::Status { order, runs } => open(runs, con).and_then(|f| orders::status(order, &f, con)),
        Command::Sign(a) => open(&a.runs, con).and_then(|f| orders::sign(a, &f, con)),
        Command::Foundry(a) => open(&a.runs, con).and_then(|f| orders::foundry(a, &f, con)),
        Command::Change(a) => open(&a.runs, con).and_then(|f| orders::change(a, &f, con)),
        Command::Show { order, task, runs } => open(runs, con).and_then(|f| orders::show(order, task.as_deref(), &f, con)),
        Command::Setup(a) => Ok(setup::setup(a, &con.machine.clone(), &mut setup::run_program, con)),
        Command::Doctor { ping, runs } => open(runs, con).and_then(|f| doctor::doctor(*ping, &f, con)),
    };
    match done {
        Ok(true) => 0,
        Ok(false) => 1,
        Err(e) => {
            con.complain(e);
            1
        }
    }
}

/// The factory for a command that starts no agents.
fn open(runs: &Runs, con: &Console) -> Result<Factory> {
    Factory::open(&runs.dir(), None, con.machine.clone(), Guard::off())
}

/// The factory for a command that does.
pub(crate) fn open_with_agents(runs: &Runs, place: Place, con: &Console) -> Result<Factory> {
    Factory::open(&runs.dir(), None, con.machine.clone(), new_guard(place))
}

/// An error that `execute` prints for the person.
pub(crate) fn no_order(id: &str) -> Error {
    Error::invalid(format!("There is no order named {id}."))
}
