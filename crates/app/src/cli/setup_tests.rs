//! Tests for setup.rs (DESIGN.md §7.4). No network and nothing is installed: the programs are a recorder, and the machine's
//! programs are fakes in a folder of the test's own.

use super::*;
use super::super::testkit::{fake_computer, with_console};
use super::super::Setup;
use std::fs;
use std::os::unix::fs::PermissionsExt;

/// A fake `subprocess.run`: records each argv, answers with the code for the first word it finds in an argument (default 0),
/// and may do something on each call (to make files, as a real program would).
#[derive(Default)]
struct Recorder {
    calls: Vec<Vec<String>>,
    codes: Vec<(&'static str, Exit)>,
    on_call: Option<Box<dyn Fn(&[String])>>,
}

impl Recorder {
    fn call(&mut self, words: &[String], _folder: Option<&Path>) -> Exit {
        self.calls.push(words.to_vec());
        if let Some(on_call) = &self.on_call {
            on_call(words);
        }
        for (word, code) in &self.codes {
            if words.iter().any(|a| a.contains(word)) {
                return *code;
            }
        }
        Some(0)
    }
}

fn setup_args(sandbox: bool, lab: bool, model: Option<&str>) -> Setup {
    Setup { sandbox, lab, model: model.map(str::to_string) }
}

/// The lab folder of a computer, and the Python in it (which exists when `with_python`).
fn lab_python(machine: &Machine, with_python: bool) -> PathBuf {
    let py = machine.lab_dir().join("bin/python");
    if with_python {
        fs::create_dir_all(py.parent().unwrap()).unwrap();
        fs::write(&py, "").unwrap();
    }
    py
}

/// The programs of a computer that has apt and bwrap and socat in its search path, all of which start.
const WORKING: [(&str, &str); 2] = [("bwrap", "exit 0"), ("socat", "exit 0")];

#[test]
fn test_sandbox_is_skipped_when_it_already_works() {
    let dir = tempfile::tempdir().unwrap();
    let machine = fake_computer(&dir.path().join("pc"), &WORKING, &[]);
    let mut rec = Recorder::default();
    let (ok, out, _) = with_console(&machine, |con| setup_sandbox(&machine, &mut |w, f| rec.call(w, f), con));
    assert!(ok.unwrap());
    assert!(rec.calls.is_empty());
    assert!(out.contains("already available"), "{out}");
}

#[test]
fn test_sandbox_without_apt_says_how_to_install() {
    let dir = tempfile::tempdir().unwrap();
    let machine = fake_computer(&dir.path().join("pc"), &[], &[]);
    let mut rec = Recorder::default();
    let (ok, out, _) = with_console(&machine, |con| setup_sandbox(&machine, &mut |w, f| rec.call(w, f), con));
    assert!(!ok.unwrap());
    assert!(out.lines().last().unwrap().contains("sudo apt install bubblewrap socat"), "{out}");
}

#[test]
fn test_sandbox_unpacks_into_tools_and_links_the_programs() {
    let dir = tempfile::tempdir().unwrap();
    let machine = fake_computer(&dir.path().join("pc"), &[("apt-get", "exit 0"), ("dpkg-deb", "exit 0")], &[]);
    let tools = machine.tools_dir();
    let libdir = tools.join("root/usr/lib/x86_64-linux-gnu");
    let on_call = {
        let tools = tools.clone();
        let libdir = libdir.clone();
        move |words: &[String]| {
            if words[0] == "apt-get" {
                fs::create_dir_all(tools.join("debs")).unwrap();
                fs::write(tools.join("debs/bubblewrap.deb"), "x").unwrap();
            }
            if words[0] == "dpkg-deb" {
                fs::create_dir_all(tools.join("root/usr/bin")).unwrap();
                fs::write(tools.join("root/usr/bin/bwrap"), "").unwrap();
                fs::write(tools.join("root/usr/bin/socat1"), "").unwrap();
                fs::create_dir_all(&libdir).unwrap();
                fs::write(libdir.join("libwrap.so.0"), "").unwrap();
            }
        }
    };
    let mut rec = Recorder { on_call: Some(Box::new(on_call)), ..Recorder::default() };
    let (ok, out, _) = with_console(&machine, |con| setup_sandbox(&machine, &mut |w, f| rec.call(w, f), con));
    assert!(ok.unwrap(), "{out}");
    assert_eq!(rec.calls[0][..3], ["apt-get", "download", "bubblewrap"]);
    let link = tools.join("bin/bwrap");
    assert!(link.is_symlink());
    assert_eq!(link.canonicalize().unwrap(), tools.join("root/usr/bin/bwrap").canonicalize().unwrap());
    let wrapper = fs::read_to_string(tools.join("bin/socat")).unwrap();
    assert!(wrapper.contains("LD_LIBRARY_PATH") && wrapper.contains("usr/lib/x86_64-linux-gnu"), "{wrapper}");
    assert!(wrapper.contains("../root/usr/bin/socat1"), "{wrapper}");
    assert!(fs::metadata(tools.join("bin/socat")).unwrap().permissions().mode() & 0o111 != 0);
    assert!(out.lines().all(|line| !line.is_empty()), "{out}");
}

#[test]
fn test_sandbox_failure_names_the_fallback() {
    let dir = tempfile::tempdir().unwrap();
    let machine = fake_computer(&dir.path().join("pc"), &[("apt-get", "exit 0"), ("dpkg-deb", "exit 0")], &[]);
    let mut rec = Recorder { codes: vec![("download", Some(100))], ..Recorder::default() };
    let (ok, out, _) = with_console(&machine, |con| setup_sandbox(&machine, &mut |w, f| rec.call(w, f), con));
    assert!(!ok.unwrap());
    assert!(out.contains("sudo apt install bubblewrap socat"), "{out}");
}

#[test]
fn test_lab_makes_the_venv_then_installs_torch_from_the_cpu_index() {
    let dir = tempfile::tempdir().unwrap();
    let machine = fake_computer(&dir.path().join("pc"), &[], &[]);
    let py = machine.lab_dir().join("bin/python");
    let py_for_call = py.clone();
    let on_call = move |words: &[String]| {
        if words.iter().any(|w| w == "venv") {
            fs::create_dir_all(py_for_call.parent().unwrap()).unwrap();
            fs::write(&py_for_call, "").unwrap();
        }
    };
    let mut rec = Recorder { on_call: Some(Box::new(on_call)), ..Recorder::default() };
    let (ok, out, _) = with_console(&machine, |con| setup_lab(&machine, &mut |w, f| rec.call(w, f), con));
    assert!(ok.unwrap());
    assert!(out.lines().next().unwrap().contains("2 GB"), "{out}");
    let torch = rec.calls.iter().find(|c| c.iter().any(|w| w == "torch")).unwrap();
    assert_eq!(torch[torch.iter().position(|w| w == "--index-url").unwrap() + 1], "https://download.pytorch.org/whl/cpu");
    let pkgs = rec.calls.iter().find(|c| c.iter().any(|w| w == "numpy")).unwrap();
    for name in ["scipy", "transformers", "gdstk", "klayout", "safetensors", "matplotlib"] {
        assert!(pkgs.iter().any(|w| w == name), "{name} in {pkgs:?}");
    }
}

#[test]
fn test_lab_skips_the_venv_when_it_exists() {
    let dir = tempfile::tempdir().unwrap();
    let machine = fake_computer(&dir.path().join("pc"), &[], &[]);
    lab_python(&machine, true);
    let mut rec = Recorder::default();
    let (ok, _, _) = with_console(&machine, |con| setup_lab(&machine, &mut |w, f| rec.call(w, f), con));
    assert!(ok.unwrap());
    assert!(!rec.calls.iter().any(|c| c.iter().any(|w| w == "venv")));
}

#[test]
fn test_lab_pip_failure_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    let machine = fake_computer(&dir.path().join("pc"), &[], &[]);
    lab_python(&machine, true);
    let mut rec = Recorder { codes: vec![("torch", Some(1))], ..Recorder::default() };
    let (ok, out, _) = with_console(&machine, |con| setup_lab(&machine, &mut |w, f| rec.call(w, f), con));
    assert!(!ok.unwrap());
    assert!(out.contains("Could not install torch"), "{out}");
}

#[test]
fn test_model_needs_the_lab_first() {
    let dir = tempfile::tempdir().unwrap();
    let machine = fake_computer(&dir.path().join("pc"), &[], &[]);
    let mut rec = Recorder::default();
    let (ok, out, _) = with_console(&machine, |con| setup_model("x/y", &machine, &mut |w, f| rec.call(w, f), con));
    assert!(!ok.unwrap());
    assert!(out.lines().last().unwrap().contains("setup --lab"), "{out}");
}

#[test]
fn test_model_gated_gives_a_plain_sentence() {
    let dir = tempfile::tempdir().unwrap();
    let machine = fake_computer(&dir.path().join("pc"), &[], &[]);
    lab_python(&machine, true);
    let mut rec = Recorder { codes: vec![("-c", Some(3))], ..Recorder::default() };
    let model = "meta-llama/Llama-3.1-8B";
    let (ok, out, _) = with_console(&machine, |con| setup_model(model, &machine, &mut |w, f| rec.call(w, f), con));
    assert!(!ok.unwrap());
    assert!(out.lines().any(|x| x.contains("is gated") && x.contains(model)), "{out}");
}

#[test]
fn test_model_goes_into_models_folder() {
    let dir = tempfile::tempdir().unwrap();
    let machine = fake_computer(&dir.path().join("pc"), &[], &[]);
    lab_python(&machine, true);
    let mut rec = Recorder::default();
    let (ok, out, _) = with_console(&machine, |con| setup_model("x/y", &machine, &mut |w, f| rec.call(w, f), con));
    assert!(ok.unwrap());
    let argv = &rec.calls[0];
    let dest = machine.models_dir().join("x__y");
    assert_eq!(argv[argv.len() - 2..], ["x/y".to_string(), dest.to_string_lossy().into_owned()]);
    assert!(out.lines().last().unwrap().contains("models"), "{out}");
}

#[test]
fn test_model_script_takes_safetensors_else_bin() {
    assert!(MODEL_SCRIPT.contains("safetensors") && MODEL_SCRIPT.contains(".bin"));
}

#[test]
fn test_run_setup_exit_code_is_1_when_any_step_fails() {
    let dir = tempfile::tempdir().unwrap();
    let machine = fake_computer(&dir.path().join("pc"), &WORKING, &[]);
    let mut failing = Recorder { codes: vec![("venv", Some(1))], ..Recorder::default() };
    let (ok, _, _) = with_console(&machine, |con| setup(&setup_args(true, true, None), &machine, &mut |w, f| failing.call(w, f), con));
    assert!(!ok);
    let py = machine.lab_dir().join("bin/python");
    let on_call = move |words: &[String]| {
        if words.iter().any(|w| w == "venv") {
            fs::create_dir_all(py.parent().unwrap()).unwrap();
            fs::write(&py, "").unwrap();
        }
    };
    let mut working = Recorder { on_call: Some(Box::new(on_call)), ..Recorder::default() };
    let (ok, out, _) = with_console(&machine, |con| setup(&setup_args(true, true, None), &machine, &mut |w, f| working.call(w, f), con));
    assert!(ok, "{out}");
}

#[test]
fn test_setup_defaults_to_sandbox_and_lab() {
    let dir = tempfile::tempdir().unwrap();
    let machine = fake_computer(&dir.path().join("pc"), &WORKING, &[]);
    let mut rec = Recorder::default();
    let (_, out, _) = with_console(&machine, |con| setup(&setup_args(false, false, None), &machine, &mut |w, f| rec.call(w, f), con));
    assert!(out.contains("already available"), "the sandbox step ran: {out}");
    assert!(rec.calls.iter().any(|c| c.iter().any(|w| w == "venv")), "the lab step ran");

    let mut rec = Recorder::default();
    let (_, out, _) = with_console(&machine, |con| setup(&setup_args(false, false, Some("x/y")), &machine, &mut |w, f| rec.call(w, f), con));
    assert!(!out.contains("already available") && rec.calls.is_empty(), "only the model step ran: {out}");
    assert!(out.contains("Run: ./run.sh setup --lab"), "{out}");

    let mut rec = Recorder::default();
    let (_, out, _) = with_console(&machine, |con| setup(&setup_args(false, true, None), &machine, &mut |w, f| rec.call(w, f), con));
    assert!(!out.contains("already available"), "only the lab step ran: {out}");
    assert!(rec.calls.iter().any(|c| c.iter().any(|w| w == "venv")));
}

#[test]
fn test_run_program_gives_the_exit_code_and_a_program_that_is_not_there_gives_none() {
    assert_eq!(run_program(&["sh".into(), "-c".into(), "exit 3".into()], None), Some(3));
    assert_eq!(run_program(&["no-such-program-for-a-test".into()], None), None);
}

#[test]
fn test_run_program_does_not_wait_for_a_program_that_prints_a_lot() {
    let words = ["sh".to_string(), "-c".into(), "head -c 5000000 /dev/zero".into()];
    assert_eq!(run_program(&words, None), Some(0));
}

#[test]
fn test_a_lab_whose_make_failed_is_made_again() {
    // The first venv makes bin/python and then fails: pip does not work in such a lab, so the next setup makes it again.
    let dir = tempfile::tempdir().unwrap();
    let machine = fake_computer(&dir.path().join("pc"), &[], &[]);
    let py = machine.lab_dir().join("bin/python");
    let mut venvs = Vec::new();
    let mut program = |words: &[String], _: Option<&Path>| -> Exit {
        if words.iter().any(|w| w == "venv") {
            venvs.push(words.to_vec());
            fs::create_dir_all(py.parent().unwrap()).unwrap();
            fs::write(&py, "").unwrap();
            return if venvs.len() == 1 { Some(1) } else { Some(0) };
        }
        if words.iter().any(|w| w == "--version") {
            return if venvs.len() >= 2 { Some(0) } else { Some(1) };
        }
        Some(0)
    };
    let (first, _, _) = with_console(&machine, |con| setup_lab(&machine, &mut program, con));
    assert!(!first.unwrap());
    let (second, out, _) = with_console(&machine, |con| setup_lab(&machine, &mut program, con));
    assert!(second.unwrap(), "{out}");
    assert_eq!(venvs.len(), 2);
    assert!(venvs[1].iter().any(|w| w == "--clear"), "the lab folder is cleared by venv: {:?}", venvs[1]);
}
