//! `setup` (DESIGN.md §7.4): prepares this computer without root, inside the repository.
//!
//! Sandbox: bubblewrap and socat unpacked from the Debian/Ubuntu archive into .tools/. Lab: a virtual environment in .lab/ with
//! the lab packages (torch from the CPU index). Model: a Hugging Face model's files in models/<id>/.

use super::{Console, Setup};
use factory_agents::machine::Machine;
use factory_core::Result;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

/// How a program ended: its exit code (None when it could not be started).
pub type Exit = Option<i32>;
/// Starts a program and waits for it: the words of the command, and the folder it runs in. Tests put a recorder here, so that they
/// need no network.
pub type RunProgram<'a> = dyn FnMut(&[String], Option<&Path>) -> Exit + 'a;

const SANDBOX_HINT: &str = "sudo apt install bubblewrap socat";
/// The same as in machine.rs: what bubblewrap is given to start a sandbox.
const SANDBOX_START: &[&str] = &["--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc", "--unshare-net", "--unshare-pid"];
const TORCH_INDEX: &str = "https://download.pytorch.org/whl/cpu";
const LAB_PIP: [&str; 8] = ["numpy", "scipy", "matplotlib", "transformers", "safetensors", "gdstk", "klayout", "huggingface_hub"];

// The model download runs inside the lab Python (it has huggingface_hub). Exit codes say what went wrong.
const MODEL_SCRIPT: &str = r#"
import sys
from huggingface_hub import list_repo_files, hf_hub_download
from huggingface_hub.utils import GatedRepoError, RepositoryNotFoundError
repo, dest = sys.argv[1], sys.argv[2]
try:
    files = list_repo_files(repo)
except GatedRepoError:
    sys.exit(3)
except RepositoryNotFoundError:
    sys.exit(4)
weights = [f for f in files if f.endswith(".safetensors")] or [f for f in files if f.endswith(".bin")]
if not weights:
    sys.exit(5)
extra = [f for f in files if f.endswith((".json", ".txt", ".model")) or "tokenizer" in f.lower()]
for f in dict.fromkeys(weights + extra):
    hf_hub_download(repo, f, local_dir=dest)
"#;

/// Runs the chosen steps in order (sandbox and lab when none was chosen). True when all of them worked.
pub fn setup(args: &Setup, machine: &Machine, run: &mut RunProgram, con: &mut Console) -> bool {
    let model = args.model.as_deref().filter(|m| !m.is_empty());
    let nothing_chosen = !(args.sandbox || args.lab || model.is_some());
    let mut ok = true;
    if args.sandbox || nothing_chosen {
        let done = step(setup_sandbox(machine, run, con), con);
        ok = done && ok;
    }
    if args.lab || nothing_chosen {
        let done = step(setup_lab(machine, run, con), con);
        ok = done && ok;
    }
    if let Some(model) = model {
        let done = step(setup_model(model, machine, run, con), con);
        ok = done && ok;
    }
    ok
}

/// A step that fails with an error (a folder that cannot be made) says what went wrong and counts as failed.
fn step(result: Result<bool>, con: &mut Console) -> bool {
    result.unwrap_or_else(|e| {
        con.complain(e);
        false
    })
}

/// Makes bubblewrap and socat available to the agents' shell commands.
fn setup_sandbox(machine: &Machine, run: &mut RunProgram, con: &mut Console) -> Result<bool> {
    if machine.sandbox_available() {
        con.say("The sandbox is already available (bubblewrap and socat start).");
        return Ok(true);
    }
    if machine.which("apt-get").is_none() || machine.which("dpkg-deb").is_none() {
        con.say(format!("Starting the sandbox setup, but this system has no apt-get. Install it with: {SANDBOX_HINT}"));
        return Ok(false);
    }
    con.say("Starting the sandbox setup: unpacking bubblewrap and socat into .tools/ (no root needed).");
    let tools = machine.tools_dir();
    let (debs, root, bin) = (tools.join("debs"), tools.join("root"), tools.join("bin"));
    for dir in [&debs, &root, &bin] {
        fs::create_dir_all(dir)?;
    }
    let download = words(&["apt-get", "download", "bubblewrap", "socat", "libwrap0"]);
    if run(&download, Some(&debs)) != Some(0) {
        con.say(format!("Could not download the packages from the archive. Install the sandbox with: {SANDBOX_HINT}"));
        return Ok(false);
    }
    for deb in sorted_debs(&debs)? {
        run(&["dpkg-deb".into(), "-x".into(), path_text(&deb), path_text(&root)], None);
    }
    let bwrap_real = root.join("usr/bin/bwrap");
    let socat_real = [root.join("usr/bin/socat1"), root.join("usr/bin/socat")]
        .into_iter()
        .find(|p| p.exists())
        .unwrap_or_else(|| root.join("usr/bin/socat"));
    if !(bwrap_real.exists() && socat_real.exists()) {
        con.say(format!("The unpacked files are incomplete. Install the sandbox with: {SANDBOX_HINT}"));
        return Ok(false);
    }
    let lib_dir = find_file(&root, "libwrap.so.0")
        .and_then(|lib| lib.parent().map(|dir| dir.strip_prefix(&root).unwrap_or(dir).to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("usr/lib"));
    let link = bin.join("bwrap");
    if link.is_symlink() || link.exists() {
        fs::remove_file(&link)?;
    }
    symlink(relative_path(&bwrap_real, &bin), &link)?;
    let socat = bin.join("socat");
    let script = format!(
        "#!/bin/sh\n\
         here=$(cd \"$(dirname \"$0\")\" && pwd)\n\
         LD_LIBRARY_PATH=\"$here/../root/{}${{LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}}\"\n\
         export LD_LIBRARY_PATH\n\
         exec \"$here/{}\" \"$@\"\n",
        path_text(&lib_dir),
        path_text(&relative_path(&socat_real, &bin)),
    );
    fs::write(&socat, script)?;
    fs::set_permissions(&socat, fs::Permissions::from_mode(0o755))?;
    let mut start_bwrap = vec![path_text(&link)];
    start_bwrap.extend(SANDBOX_START.iter().map(|s| s.to_string()));
    start_bwrap.push("true".into());
    let checks = [("bwrap", start_bwrap), ("socat", vec![path_text(&socat), "-V".into()])];
    for (name, argv) in checks {
        if run(&argv, None) != Some(0) {
            con.say(format!("{name} was unpacked but does not start here. Install the sandbox with: {SANDBOX_HINT}"));
            return Ok(false);
        }
    }
    // Machine keeps no answer about the sandbox that could go stale here: nothing reads one after this point.
    con.say("The sandbox is ready: bubblewrap and socat start from .tools/bin.");
    Ok(true)
}

/// Makes .lab/ with the lab packages. Needs about 2 GB of disk for torch and the rest.
fn setup_lab(machine: &Machine, run: &mut RunProgram, con: &mut Console) -> Result<bool> {
    let lab = machine.lab_dir();
    let py = path_text(&lab.join("bin/python"));
    con.say("The lab needs about 2 GB of disk space for torch and the other packages.");
    if !lab_made(&py, run) {
        con.say("Starting: making the lab Python in .lab/.");
        let python3 = machine.which("python3").unwrap_or_else(|| "python3".into());
        // A lab folder left by a make that stopped or failed is made again. --clear empties only this lab folder.
        let mut venv = vec![python3, "-m".into(), "venv".into()];
        if lab.exists() {
            venv.push("--clear".into());
        }
        venv.push(path_text(&lab));
        let made = run(&venv, None);
        if made != Some(0) || !lab_made(&py, run) {
            con.say("Could not make the lab Python. Check that python3-venv is installed.");
            return Ok(false);
        }
        con.say("The lab Python is made.");
    }
    con.say("Starting: installing torch (CPU build).");
    let torch = [py.as_str(), "-m", "pip", "install", "torch", "--index-url", TORCH_INDEX];
    if run(&words(&torch), None) != Some(0) {
        con.say("Could not install torch. Check the network, then run ./run.sh setup --lab again.");
        return Ok(false);
    }
    con.say("Torch is installed. Starting: installing the other lab packages.");
    let mut pip = words(&[py.as_str(), "-m", "pip", "install"]);
    pip.extend(LAB_PIP.iter().map(|p| p.to_string()));
    if run(&pip, None) != Some(0) {
        con.say("Could not install the lab packages. Check the network, then run ./run.sh setup --lab again.");
        return Ok(false);
    }
    con.say("The lab packages are installed.");
    Ok(true)
}

/// The lab Python counts as made only when pip works in it: venv writes the Python before it finishes.
fn lab_made(py: &str, run: &mut RunProgram) -> bool {
    Path::new(py).exists() && run(&[py.into(), "-m".into(), "pip".into(), "--version".into()], None) == Some(0)
}

/// Fetches a model's weights and small files from Hugging Face into models/<id>/.
fn setup_model(model: &str, machine: &Machine, run: &mut RunProgram, con: &mut Console) -> Result<bool> {
    let py = path_text(&machine.lab_dir().join("bin/python"));
    if !Path::new(&py).exists() {
        con.say("Could not fetch the model: the lab is not set up yet. Run: ./run.sh setup --lab");
        return Ok(false);
    }
    let dest = path_text(&machine.model_folder(model));
    con.say(format!("Starting: fetching {model} into {dest}."));
    let argv = [py.as_str(), "-c", MODEL_SCRIPT, model, dest.as_str()];
    let argv = words(&argv);
    let code = run(&argv, None);
    if code != Some(0) {
        con.say(model_error(code, model, &path_text(&machine.lab_dir().join("bin/hf"))));
        con.say(format!("Failed: the model {model} was not fetched."));
        return Ok(false);
    }
    con.say(format!("The model {model} is in {dest}."));
    Ok(true)
}

/// What a person reads when the model download failed. The exit codes of MODEL_SCRIPT say why. `hf` is the lab's login program.
fn model_error(code: Exit, model: &str, hf: &str) -> String {
    match code {
        Some(3) => format!(
            "The model {model} is gated. Accept its licence on huggingface.co with your account, then run `{hf} auth login`, \
             and then ./run.sh setup --model {model} again."
        ),
        Some(4) => format!("There is no model named {model} on Hugging Face. Check the name, which looks like owner/model."),
        Some(5) => format!("The model {model} has no safetensors or .bin weights, so the factory cannot load it."),
        _ => format!("Could not fetch {model}. Check the network and the name."),
    }
}

/// The real one. What the program prints is read and thrown away, as Python did. Nothing waits for the program to print: its
/// output goes nowhere. A program that is stopped by a signal gives no exit code, so it counts as not started.
pub fn run_program(words: &[String], folder: Option<&Path>) -> Exit {
    let (program, args) = words.split_first()?;
    let mut command = Command::new(program);
    command.args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    if let Some(dir) = folder {
        command.current_dir(dir);
    }
    command.status().ok()?.code()
}

fn words(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|p| p.to_string()).collect()
}

fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// The .deb files in a folder, by name.
fn sorted_debs(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut debs: Vec<PathBuf> = fs::read_dir(dir)?
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|ext| ext == "deb"))
        .collect();
    debs.sort();
    Ok(debs)
}

/// The first file with this name under `dir`, looking into the folders below it (not through links).
fn find_file(dir: &Path, name: &str) -> Option<PathBuf> {
    for entry in fs::read_dir(dir).ok()?.flatten() {
        let path = entry.path();
        if path.is_dir() && !path.is_symlink() {
            if let Some(found) = find_file(&path, name) {
                return Some(found);
            }
        } else if path.file_name().is_some_and(|f| f == name) {
            return Some(path);
        }
    }
    None
}

/// The way from the folder `from` to `to`, as os.path.relpath gives it. Both are absolute.
fn relative_path(to: &Path, from: &Path) -> PathBuf {
    let to: Vec<Component> = to.components().collect();
    let from: Vec<Component> = from.components().collect();
    let common = to.iter().zip(&from).take_while(|(a, b)| a == b).count();
    let mut out = PathBuf::new();
    for _ in common..from.len() {
        out.push("..");
    }
    for part in &to[common..] {
        out.push(part.as_os_str());
    }
    out
}

#[cfg(test)]
#[path = "setup_tests.rs"]
mod tests;
