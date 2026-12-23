//! A place of its own: the factory runs in a control group that belongs to it, outside the terminal's.
use crate::{groups, Place};
use std::ffi::OsString;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Set for the copy of the factory that already runs in its own place.
pub const MARK: &str = "FACTORY_OWN_PLACE";

const SYSTEMD_WAIT: Duration = Duration::from_secs(5);
/// The properties the scope is made with. The probe asks for the same ones, so that a systemd that refuses one of them
/// leads to `Place::Watch` and not to a failed start.
const PROPERTIES: [&str; 4] = ["-p", "Delegate=yes", "-p", "OOMPolicy=continue"];
const NO_SCOPE: &str = "This computer does not give the factory a place of its own (systemd-run --user does not work \
here), so the factory watches the agents' programs itself.";
const WATCHES: &str = "so the factory watches the agents' programs itself.";

/// Called first by `factory serve` and by live `factory run`. In its own place already: sets up the groups and returns
/// them. Otherwise it starts the same program again in a place of its own and never returns; where that is impossible
/// it returns `Place::Watch` with one plain sentence that says why.
pub fn settle(args: &[OsString]) -> (Place, Option<String>) {
    if std::env::var_os(MARK).is_some() {
        // SAFETY: settle is called first thing in main, before any thread exists, so no other thread can read or
        // change the environment at the same time.
        unsafe { std::env::remove_var(MARK) };
        return match own_group().and_then(|base| groups::set_up(&base).map_err(|err| err.to_string())) {
            Ok(jobs) => (Place::Groups(jobs), None),
            Err(why) => {
                (Place::Watch, Some(format!("The factory could not set up its control groups ({why}), {WATCHES}")))
            }
        };
    }
    if !systemd_scope_works() {
        return (Place::Watch, Some(NO_SCOPE.to_string()));
    }
    let exe = match std::env::current_exe() {
        Ok(exe) => exe,
        Err(err) => return (Place::Watch, Some(format!("The factory could not find itself ({err}), {WATCHES}"))),
    };
    let mut command = Command::new("systemd-run");
    command
        .args(["--user", "--scope", "--quiet", "--collect"])
        .arg(format!("--unit=analog-chip-factory-{}", std::process::id()))
        .args(PROPERTIES)
        .arg("--")
        .arg(exe)
        .args(args)
        .env(MARK, "1");
    // exec only returns when it fails.
    let err = command.exec();
    (Place::Watch, Some(format!("The factory could not start in a place of its own ({err}), {WATCHES}")))
}

/// The control group this process is in, from the line `0::<path>` of /proc/self/cgroup.
fn own_group() -> Result<PathBuf, String> {
    let text = std::fs::read_to_string("/proc/self/cgroup").map_err(|err| err.to_string())?;
    let path = text
        .lines()
        .find_map(|line| line.strip_prefix("0::"))
        .ok_or_else(|| "this process has no cgroup v2 path".to_string())?;
    Ok(PathBuf::from("/sys/fs/cgroup").join(path.trim_start_matches('/')))
}

/// True when `systemd-run --user --scope` starts a program here, within 5 seconds.
fn systemd_scope_works() -> bool {
    let spawned = Command::new("systemd-run")
        .args(["--user", "--scope", "--quiet", "--collect"])
        .args(PROPERTIES)
        .args(["--", "true"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    let Ok(mut child) = spawned else { return false };
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) => {}
            Err(_) => return false,
        }
        if started.elapsed() >= SYSTEMD_WAIT {
            let _ = child.kill();
            let _ = child.wait();
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(test)]
#[path = "place_tests.rs"]
mod tests;
