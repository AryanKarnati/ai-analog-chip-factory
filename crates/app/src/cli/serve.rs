//! `serve`: the web server, the dashboard and the loops.

use super::{Console, Serve, open_with_agents};
use crate::server::{self, App};
use factory_core::{Error, Result};
use factory_guard::Place;
use factory_guard::Limits;
use factory_guard::crash::RunLock;
use std::net::TcpListener;
use std::sync::Arc;
use std::time::Duration;

const LOCAL_HOSTS: [&str; 2] = ["127.0.0.1", "localhost"];
const ANY_ADDRESS: &str = "0.0.0.0";
const OPEN_WARNING: &str = "Anyone who can reach this address can use the factory: it has no login.";
/// How often the lock file is told that the factory still runs.
const BEAT_EVERY: Duration = Duration::from_secs(60);

/// Runs the factory until the person stops it. True when it stopped as it should.
pub fn serve(args: &Serve, place: Place, con: &mut Console) -> Result<bool> {
    let hosts = allowed_hosts(args)?;
    if !hosts.is_empty() {
        con.say(OPEN_WARNING);
    }
    let address = format!("http://{}:{}/", args.host, args.port);
    // Everything after the lock may fail, and then the lock file would say that all ended well. So what a crash asks for (the
    // pause) comes first.
    let (lock, last) = RunLock::take(&args.runs.dir(), &address, &place)?;
    let lock = Arc::new(lock);
    let factory = open_with_agents(&args.runs, place, con)?;
    let paused = factory.pause_after_crash(last)?;
    lock.started();
    // Said before the port is opened, so that they are seen also when the port is taken.
    for id in &paused {
        con.say(waiting_line(id));
    }
    let listener = TcpListener::bind((args.host.as_str(), args.port)).map_err(|e| bind_error(args, &address, &e))?;
    let limits = factory.guard.limits();
    let app = App::new(factory, &hosts);
    app.start(true)?;
    keep_beating(&lock);
    con.say(format!("The factory is on {address}"));
    con.say(if factory_core::util::outlives_terminal() {
        "Open this address in your browser. The factory goes on when this window is closed. Ctrl+C here stops it, or \
         ./run.sh stop in any window."
    } else {
        "Open this address in your browser. Ctrl+C here stops the factory."
    });
    con.say(memory_line(limits));
    server::serve(&app, listener)?;
    con.say("The factory has stopped.");
    Ok(true)
}

/// The names the dashboard may be reached by besides this computer's own. Empty for this computer only.
fn allowed_hosts(args: &Serve) -> Result<Vec<String>> {
    if !args.allow_host.is_empty() && args.host != ANY_ADDRESS {
        return Err(Error::invalid("--allow-host only works with --host 0.0.0.0."));
    }
    if LOCAL_HOSTS.contains(&args.host.as_str()) {
        return Ok(Vec::new());
    }
    Ok([vec![args.host.clone()], args.allow_host.clone()].concat())
}

/// Tells the lock file once a minute that the factory still runs, for as long as the lock is held.
pub(super) fn keep_beating(lock: &Arc<RunLock>) {
    let lock = Arc::downgrade(lock);
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(BEAT_EVERY);
            let Some(lock) = lock.upgrade() else { return };
            lock.beat();
        }
    });
}

pub(super) fn gb(bytes: u64) -> f64 {
    bytes as f64 / factory_guard::GB as f64
}

/// The memory line of a start: what all agents may use together, and what each may use.
pub(super) fn memory_line(limits: Limits) -> String {
    format!("Memory: all agents together may use {:.1} GB, and each agent {:.1} GB. A program that takes more is stopped alone.",
            gb(limits.total), gb(limits.per_job))
}

/// What a person reads about an order that waits because the last factory did not end by itself.
pub(super) fn waiting_line(id: &str) -> String {
    format!("{id} waits for you. Its page says why; press Start there to go on.")
}

/// The same, for `run`, which has no website: the person starts the website to see the order.
pub(super) fn waiting_for_start(id: &str) -> String {
    format!("{id} waits for you. Start the website with ./run.sh: its page says why; press Start there to go on.")
}

/// Why the web address could not be opened: the port is taken, or the host is not an address of this computer.
fn bind_error(args: &Serve, address: &str, e: &std::io::Error) -> Error {
    if e.kind() == std::io::ErrorKind::AddrInUse {
        return Error::other(format!("The factory could not open {address} ({e}). Another program may use port {}: close it, or \
                                     choose another port with --port.", args.port));
    }
    Error::other(format!("The factory could not open {address} ({e}). Check --host: it must be an address of this computer, \
                          such as 127.0.0.1 or 0.0.0.0."))
}

#[cfg(test)]
mod tests {
    use super::super::testkit::{args, shell};
    use super::super::{Command, execute};
    use super::*;

    #[test]
    fn a_host_that_is_not_this_computer_says_so_and_not_the_port() {
        let dir = tempfile::tempdir().unwrap();
        let said = shell(&["serve", "--host", "203.0.113.7", "--port", "0", "--runs", dir.path().to_str().unwrap()]);
        assert_eq!(said.code, 1);
        assert!(said.err.contains("Check --host") && !said.err.contains("Another program"), "{}", said.err);
    }

    fn hosts(line: &[&str]) -> Result<Vec<String>> {
        let Command::Serve(a) = args(line) else { panic!("not serve") };
        allowed_hosts(&a)
    }

    #[test]
    fn test_serve_on_all_addresses_warns_and_passes_the_allowed_hosts() {
        let line = ["serve", "--host", "0.0.0.0", "--allow-host", "box.local", "--allow-host", "10.0.0.5"];
        assert_eq!(hosts(&line).unwrap(), ["0.0.0.0", "box.local", "10.0.0.5"]);
        // the folder is a file, so the command ends right after the warning
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("file");
        std::fs::write(&file, "x").unwrap();
        let said = shell(&["serve", "--host", "0.0.0.0", "--runs", file.to_str().unwrap()]);
        assert_eq!((said.code, said.out.trim_end()), (1, OPEN_WARNING));
    }

    #[test]
    fn test_serve_on_loopback_passes_no_allowed_hosts() {
        assert!(hosts(&["serve"]).unwrap().is_empty() && hosts(&["serve", "--host", "localhost"]).unwrap().is_empty());
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("file");
        std::fs::write(&file, "x").unwrap();
        assert!(!shell(&["serve", "--runs", file.to_str().unwrap()]).out.contains("no login"));
    }

    #[test]
    fn test_allow_host_needs_all_addresses() {
        let said = shell(&["serve", "--allow-host", "box.local"]);
        assert!(said.code == 1 && said.err.contains("--host 0.0.0.0"));
    }

    #[test]
    fn a_second_factory_in_the_same_folder_is_refused_and_says_where_the_first_one_is() {
        let dir = tempfile::tempdir().unwrap();
        let runs = dir.path().join("runs");
        let (_lock, _) = RunLock::take(&runs, "http://127.0.0.1:9999/", &Place::Watch).unwrap();
        let mut con_out = Vec::new();
        let mut con_err = Vec::new();
        let mut con = Console { out: &mut con_out, err: &mut con_err, machine: factory_agents::machine::Machine::here() };
        let command = args(&["serve", "--runs", runs.to_str().unwrap()]);
        assert_eq!(execute(&command, Place::Watch, &mut con), 1);
        assert!(String::from_utf8(con_err).unwrap().contains("http://127.0.0.1:9999/"));
    }

    #[test]
    fn a_port_in_use_is_said_plainly_and_a_crash_before_is_not_forgotten() {
        use crate::factory::{CUT_OFF, Factory};
        use factory_core::contracts::OrderStatus;
        let dir = tempfile::tempdir().unwrap();
        let runs = dir.path().join("runs");
        let machine = factory_agents::machine::Machine::here();
        let f = Factory::open(&runs, factory_core::presets::settings_preset("live"), machine, factory_guard::Guard::off()).unwrap();
        let id = f.engine.place_order(&factory_core::presets::order_form(&serde_json::json!({"preset": "pilot"})).unwrap()).unwrap();
        f.start_order(&id).unwrap();
        std::fs::write(runs.join("factory.lock"), r#"{"pid": 1, "address": "x", "started_at": 1.0, "seen_at": 2.0, "clean": false}"#)
            .unwrap();
        let taken = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = taken.local_addr().unwrap().port().to_string();
        let said = shell(&["serve", "--port", &port, "--runs", runs.to_str().unwrap()]);
        assert!(said.code == 1 && said.err.contains(&format!("Another program may use port {port}")), "{}", said.err);
        assert!(said.out.contains(&format!("{id} waits for you")), "the waiting line is said before the port: {}", said.out);
        let order = f.store.get_order(&id).unwrap().unwrap();
        assert!(order.status == OrderStatus::Paused && order.note.unwrap_or_default().starts_with(CUT_OFF));
    }

    /// A runs folder whose last factory was cut off while a live order ran in it. Returns the folder and the order's id.
    fn cut_off_runs(dir: &std::path::Path) -> (std::path::PathBuf, String) {
        use crate::factory::Factory;
        use factory_core::presets::{order_form, settings_preset};
        let runs = dir.join("runs");
        let machine = factory_agents::machine::Machine::here();
        let f = Factory::open(&runs, settings_preset("live"), machine, factory_guard::Guard::off()).unwrap();
        let id = f.engine.place_order(&order_form(&serde_json::json!({"preset": "pilot"})).unwrap()).unwrap();
        f.start_order(&id).unwrap();
        drop(f);
        let note = r#"{"pid": 1, "address": "x", "started_at": 1.0, "seen_at": 2.0, "clean": false}"#;
        std::fs::write(runs.join("factory.lock"), note).unwrap();
        (runs, id)
    }

    /// Puts garbage where the database was, and returns the database's own bytes to put back later.
    fn break_database(runs: &std::path::Path) -> Vec<u8> {
        let db = runs.join("factory.sqlite");
        let good = std::fs::read(&db).unwrap();
        for extra in ["factory.sqlite-wal", "factory.sqlite-shm"] {
            let _ = std::fs::remove_file(runs.join(extra));
        }
        std::fs::write(&db, b"this is not a database").unwrap();
        good
    }

    fn clean_of(runs: &std::path::Path) -> serde_json::Value {
        let text = std::fs::read_to_string(runs.join("factory.lock")).unwrap();
        serde_json::from_str::<serde_json::Value>(&text).unwrap()["clean"].clone()
    }

    #[test]
    fn a_failed_start_forgets_no_crash() {
        use crate::cli::testkit::factory;
        use crate::factory::CUT_OFF;
        use factory_core::contracts::OrderStatus;
        let dir = tempfile::tempdir().unwrap();
        let (runs, id) = cut_off_runs(dir.path());
        // a port of another program: a start that gets past the crash stops at the port, so no test server can hang
        let taken = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = taken.local_addr().unwrap().port().to_string();
        let good = break_database(&runs);

        let said = shell(&["serve", "--port", &port, "--runs", runs.to_str().unwrap()]);
        assert_eq!(said.code, 1);
        assert!(!said.err.contains("Another program may use port"), "{}", said.err);
        assert_eq!(clean_of(&runs), false);

        std::fs::write(runs.join("factory.sqlite"), &good).unwrap();
        let said = shell(&["serve", "--port", &port, "--runs", runs.to_str().unwrap()]);
        assert!(said.err.contains(&format!("Another program may use port {port}")), "{}", said.err);
        let order = factory(&runs).store.get_order(&id).unwrap().unwrap();
        assert!(order.status == OrderStatus::Paused && order.note.unwrap_or_default().starts_with(CUT_OFF));
    }

    #[test]
    fn a_failed_run_start_forgets_no_crash() {
        use crate::cli::testkit::factory;
        use crate::factory::CUT_OFF;
        use factory_core::contracts::OrderStatus;
        let dir = tempfile::tempdir().unwrap();
        let (runs, id) = cut_off_runs(dir.path());
        let good = break_database(&runs);

        let said = shell(&["run", &id, "--runs", runs.to_str().unwrap()]);
        assert_eq!(said.code, 1);
        assert_eq!(clean_of(&runs), false);

        // the database is put right; the next run pauses the live order before it looks at the order it was asked for
        std::fs::write(runs.join("factory.sqlite"), &good).unwrap();
        let said = shell(&["run", "order-99", "--runs", runs.to_str().unwrap()]);
        assert_eq!(said.code, 1);
        assert!(said.err.contains("There is no order named order-99."), "{}", said.err);
        let order = factory(&runs).store.get_order(&id).unwrap().unwrap();
        assert!(order.status == OrderStatus::Paused && order.note.unwrap_or_default().starts_with(CUT_OFF));
    }
}
