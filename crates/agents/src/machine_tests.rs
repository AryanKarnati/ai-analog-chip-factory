//! Tests for machine.rs (DESIGN.md §7.4). No network, no model calls. Every test builds its own machine: its own folders,
//! its own home and its own environment. Where the sandbox (bubblewrap) is missing, the tests that need it return early.

use super::*;
use factory_core::contracts::AgentConfig;
use serde_json::json;
use std::collections::BTreeSet;
use std::fs;
use std::net::{TcpListener, TcpStream};
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{PermissionsExt, symlink};

/// A folder of the test's own, as its real path (links resolved), and the guard that removes it.
fn tmp() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("a temporary folder");
    let base = fs::canonicalize(dir.path()).expect("a real path");
    (dir, base)
}

fn make(root: &Path, home: &Path, env: &[(&str, &str)]) -> Machine {
    let env = env.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    Machine::new(root, home, env)
}

fn s(path: impl AsRef<Path>) -> String {
    path.as_ref().to_string_lossy().into_owned()
}

/// Writes a shell script at `dir/name` (executable), and returns its path.
fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
    fs::create_dir_all(dir).expect("a folder");
    let path = dir.join(name);
    fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("a script");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("a mode");
    path
}

fn mkdirs(path: &Path) -> PathBuf {
    fs::create_dir_all(path).expect("a folder");
    path.to_path_buf()
}

/// Where the items come one after the other in argv.
fn find(argv: &[String], items: &[&str]) -> Option<usize> {
    argv.windows(items.len()).position(|w| w.iter().zip(items).all(|(a, b)| a == b))
}

/// The host's PATH, and the Python 3 that it finds.
fn host_path() -> String {
    std::env::var("PATH").unwrap_or_default()
}

fn host_python() -> Option<String> {
    which_in("python3", &host_path())
}

/// The folders that the sandbox hides or shows, as the test sees them (no link is followed).
fn private_root_set() -> BTreeSet<String> {
    real_private_roots().into_iter().collect()
}

fn lab_packages_none() -> Value {
    Value::Object(LAB_PACKAGES.iter().map(|n| (n.to_string(), Value::Null)).collect())
}

/// Runs a shell script inside a prefix (a jail), and returns (success, stdout).
fn sh_in(argv: &[String], script: &str) -> (bool, String) {
    let out = Command::new(&argv[0])
        .args(&argv[1..])
        .args(["/bin/sh", "-c", script])
        .stdin(Stdio::null())
        .output()
        .expect("the prefix runs");
    (out.status.success(), String::from_utf8_lossy(&out.stdout).into_owned())
}

/// A shell word for a path or argument, single quotes and all.
fn quote(arg: &str) -> String {
    format!("'{}'", arg.replace('\'', "'\\''"))
}

#[test]
fn the_folders_of_windows_are_not_searched() {
    let path = "/home/u/bin:/mnt/c/Windows/system32:/usr/bin:/mnt/c/Program Files/x::/mnt/d:/mnt/data/bin:/mnt/wsl/bin:/mnt/";
    assert_eq!(without_windows(path), "/home/u/bin:/usr/bin::/mnt/data/bin:/mnt/wsl/bin:/mnt/");
    assert_eq!(without_windows(""), "");
}

#[test]
fn test_a_tool_beside_the_process_kits_is_found_and_shown_to_the_agents() {
    let (_guard, base) = tmp();
    let home = base.join("home");
    let magic = script(&home.join("pdk/tools/magic/bin"), "magic", "echo 8.3.617");
    let lib = mkdirs(&home.join("pdk/tools/magic/lib"));
    let m = make(&base.join("root"), &home, &[("PATH", "/usr/bin:/bin")]);
    assert_eq!(m.which("magic"), Some(s(&magic)));
    mkdirs(&home.join("pdk/tools/dl"));
    let needs = m.test_needs(None);
    assert!(needs.iter().any(|n| lib.starts_with(n)), "its libraries are shown too: {needs:?}");
    let own = home.join("pdk/tools/magic");
    assert!(needs.iter().filter(|n| Path::new(n).starts_with(&home)).all(|n| Path::new(n).starts_with(&own)), "{needs:?}");
}

#[test]
fn test_search_path_puts_the_lab_and_tools_first_when_they_exist() {
    let (_dir, base) = tmp();
    let m = make(&base, &base, &[("PATH", "/usr/bin:/bin")]);
    assert_eq!(m.search_path(), "/usr/bin:/bin");
    fs::create_dir_all(m.lab_dir().join("bin")).unwrap();
    fs::create_dir_all(m.tools_dir().join("bin")).unwrap();
    let parts: Vec<String> = m.search_path().split(':').take(2).map(String::from).collect();
    assert_eq!(parts, [s(m.lab_dir().join("bin")), s(m.tools_dir().join("bin"))]);
}

#[test]
fn test_lab_python_prefers_factory_python_then_the_lab() {
    let (_dir, base) = tmp();
    let m = make(&base, &base, &[("PATH", &host_path())]);
    assert_eq!(m.lab_python(), m.which("python3").unwrap_or_else(|| "python3".into()));
    let lab_python = base.join(".lab/bin/python");
    mkdirs(lab_python.parent().unwrap());
    fs::write(&lab_python, "").unwrap();
    assert_eq!(make(&base, &base, &[("PATH", &host_path())]).lab_python(), s(&lab_python));
    let pinned = make(&base, &base, &[("FACTORY_PYTHON", "/opt/py")]);
    assert_eq!(pinned.lab_python(), "/opt/py");
}

/// An agent's sandbox shows a linked folder where it really is, so the link's own name leads nowhere in it.
#[test]
fn a_linked_lab_is_named_by_the_folder_it_leads_to() {
    let (_guard, base) = tmp();
    let root = mkdirs(&base.join("root"));
    let lab = mkdirs(&base.join("other-disk/lab"));
    script(&lab.join("bin"), "python", "exit 0");
    symlink("../other-disk/lab", root.join(".lab")).unwrap();
    let m = make(&root, &base, &[]);
    assert_eq!(m.lab_dir(), lab);
    assert_eq!(m.lab_python(), s(lab.join("bin/python")));
    assert_eq!(m.models_dir(), root.join("models"), "a folder that is not there yet keeps its name");
}

#[test]
fn test_lab_packages_reads_versions_without_importing_them() {
    let Some(python) = host_python() else { return };
    let (_dir, base) = tmp();
    let m = make(&base, &base, &[("FACTORY_PYTHON", &python)]);
    let pk = m.lab_packages();
    let keys: BTreeSet<String> = pk.as_object().unwrap().keys().cloned().collect();
    let want: BTreeSet<String> = LAB_PACKAGES.iter().map(|n| n.to_string()).collect();
    assert_eq!(keys, want);
    assert!(pk["numpy"].is_null() || pk["numpy"].is_string());
}

#[test]
fn test_lab_packages_cached_per_python_and_mtime() {
    let Some(python) = host_python() else { return };
    let (_dir, base) = tmp();
    let m = make(&base, &base, &[("FACTORY_PYTHON", &python)]);
    let cached = json!({"numpy": "cached"});
    let mtime = m.site_packages_mtime(&python);
    m.fill_lab_cache(&python, mtime, cached.clone());
    assert_eq!(m.lab_packages(), cached, "the second call is kept: no subprocess");
    m.fill_lab_cache(&python, mtime + Duration::from_secs(1), cached.clone());
    assert_ne!(m.lab_packages(), cached, "a changed site-packages time is read again");
    m.fill_lab_cache("/other/python", mtime, cached.clone());
    assert_ne!(m.lab_packages(), cached, "another Python is read again");
}

#[test]
fn test_lab_packages_all_missing_when_the_python_fails() {
    let (_dir, base) = tmp();
    let m = make(&base, &base, &[("FACTORY_PYTHON", "/no/such/python")]);
    assert_eq!(m.lab_packages(), lab_packages_none());
}

#[test]
fn test_agent_env_drops_secrets_but_keeps_claude_and_anthropic() {
    let (_dir, base) = tmp();
    let m = make(&base, &base, &[
        ("PATH", "/usr/bin:/bin"), ("GITHUB_TOKEN", "x"), ("MY_SECRET", "x"), ("DB_PASSWORD", "x"),
        ("OPENAI_API_KEY", "x"), ("APIKEY", "x"), ("SOME_PAT", "x"), ("ANTHROPIC_API_KEY", "keep"),
        ("CLAUDE_CODE_OAUTH_TOKEN", "keep"), ("HOME_DIR", "keep"),
    ]);
    let env = m.agent_env();
    for name in ["GITHUB_TOKEN", "MY_SECRET", "DB_PASSWORD", "OPENAI_API_KEY", "APIKEY", "SOME_PAT"] {
        assert!(!env.contains_key(name), "{name}");
    }
    assert_eq!(env["ANTHROPIC_API_KEY"], "keep");
    assert_eq!(env["CLAUDE_CODE_OAUTH_TOKEN"], "keep");
    assert_eq!(env["HOME_DIR"], "keep");
    assert!(env["HF_HUB_OFFLINE"] == "1" && env["TRANSFORMERS_OFFLINE"] == "1");
    assert!(env["MPLBACKEND"] == "Agg" && env["PYTHONDONTWRITEBYTECODE"] == "1");
    assert_eq!(env["PATH"], [s(m.agent_bin()), m.search_path()].join(":"));
    assert_eq!(env["MALLOC_ARENA_MAX"], "2");
    assert!(!m.test_env()["PATH"].contains(&s(m.agent_bin())), "a test has a /tmp of its own");
}

#[test]
fn test_agent_env_drops_more_logins_and_keeps_proxies() {
    let (_dir, base) = tmp();
    let m = make(&base, &base, &[
        ("AWS_ACCESS_KEY_ID", "x"), ("MY_ACCESSKEY", "x"), ("SSH_KEY_PASSPHRASE", "x"), ("SSH_AUTH_SOCK", "x"),
        ("GPG_AGENT_INFO", "x"), ("DBUS_SESSION_BUS_ADDRESS", "x"), ("WSL_INTEROP", "x"),
        ("DATABASE_URL", "postgres://dbuser:pw@db.local/app"),
        ("HTTPS_PROXY", "http://user:pw@proxy.local:3128"), ("http_proxy", "http://user:pw@proxy.local:3128"),
        ("SITE_URL", "https://example.com/docs"), ("EDITOR", "vim"), ("FACTORY_OWN_PLACE", "1"),
    ]);
    let env = m.agent_env();
    for name in ["AWS_ACCESS_KEY_ID", "MY_ACCESSKEY", "SSH_KEY_PASSPHRASE", "SSH_AUTH_SOCK", "GPG_AGENT_INFO",
        "DBUS_SESSION_BUS_ADDRESS", "WSL_INTEROP", "DATABASE_URL", "FACTORY_OWN_PLACE"] {
        assert!(!env.contains_key(name), "{name}");
    }
    assert_eq!(env["HTTPS_PROXY"], "http://user:pw@proxy.local:3128");
    assert_eq!(env["http_proxy"], "http://user:pw@proxy.local:3128");
    assert!(env["SITE_URL"] == "https://example.com/docs" && env["EDITOR"] == "vim");
}

#[test]
fn test_agent_env_asks_claude_code_to_scrub_only_when_a_key_is_set() {
    let (_dir, base) = tmp();
    let plain = make(&base, &base, &[("PATH", "/bin")]);
    assert!(!plain.agent_env().contains_key("CLAUDE_CODE_SUBPROCESS_ENV_SCRUB"));
    for name in CLAUDE_LOGIN_VARS {
        let m = make(&base, &base, &[("PATH", "/bin"), (name, "k")]);
        assert_eq!(m.agent_env()["CLAUDE_CODE_SUBPROCESS_ENV_SCRUB"], "1", "{name}");
    }
}

#[test]
fn test_test_env_is_an_allow_list() {
    let (_dir, base) = tmp();
    let m = make(&base, &base, &[
        ("PATH", "/usr/bin"), ("HOME", "/home/x"), ("LANG", "C.UTF-8"), ("LC_ALL", "C"), ("TZ", "UTC"),
        ("TERM", "xterm"), ("USER", "x"), ("LOGNAME", "x"), ("PDK", "p"), ("PDK_ROOT", "/pdk"), ("PDKPATH", "/pdk2"),
        ("OMP_NUM_THREADS", "4"), ("MKL_NUM_THREADS", "4"), ("KLAYOUT_PATH", "/k"), ("NGSPICE_HOME", "/n"),
        ("SPICE_LIB", "/s"), ("ANTHROPIC_API_KEY", "a"), ("CLAUDE_CODE_OAUTH_TOKEN", "b"), ("GITHUB_TOKEN", "c"),
        ("RANDOM_VAR", "d"), ("PYTHONPATH", "/x"), ("LD_PRELOAD", "/y"), ("AWS_ACCESS_KEY_ID", "e"),
    ]);
    let env = m.test_env();
    let mut kept: BTreeSet<&str> = [
        "PATH", "HOME", "LANG", "LC_ALL", "TZ", "TERM", "USER", "LOGNAME", "PDK", "PDK_ROOT", "PDKPATH",
        "OMP_NUM_THREADS", "MKL_NUM_THREADS", "KLAYOUT_PATH", "NGSPICE_HOME", "SPICE_LIB",
    ].into_iter().collect();
    kept.extend(OFFLINE_VARS.iter().map(|(k, _)| *k));
    kept.insert("MALLOC_ARENA_MAX");
    let got: BTreeSet<&str> = env.keys().map(String::as_str).collect();
    assert_eq!(got, kept);
    assert_eq!(env["PATH"], m.search_path());
    assert!(env["HOME"] == "/home/x" && env["LC_ALL"] == "C");
}

#[test]
fn test_secret_paths_lists_only_existing_ones_under_home() {
    let (_dir, base) = tmp();
    let home = mkdirs(&base.join("home"));
    mkdirs(&home.join(".ssh"));
    mkdirs(&home.join(".config/gh"));
    fs::write(home.join(".claude.json"), "{}").unwrap();
    let m = make(&base, &home, &[]);
    let got = m.secret_paths();
    assert!(got.contains(&s(home.join(".ssh"))));
    assert!(got.contains(&s(home.join(".config/gh"))));
    assert!(got.contains(&s(home.join(".claude.json"))));
    assert!(!got.contains(&s(home.join(".aws"))));
    assert!(got.iter().all(|p| p.starts_with(&s(&home))));
}

#[test]
fn test_model_folder_and_find_model() {
    let (_dir, base) = tmp();
    let m = make(&base, &base, &[]);
    assert_eq!(m.model_folder("meta-llama/Llama-3.1-8B"), m.models_dir().join("meta-llama__Llama-3.1-8B"));
    assert_eq!(m.find_model(&json!({"model": "x/y"})), None);
    let own = m.model_folder("x/y");
    mkdirs(&own);
    assert_eq!(m.find_model(&json!({"model": "x/y"})), Some(s(&own)));
    let given = mkdirs(&base.join("weights"));
    assert_eq!(m.find_model(&json!({"model": "x/y", "model_path": s(&given)})), Some(s(&given)));
    let nope = s(base.join("nope"));
    assert_eq!(m.find_model(&json!({"model": "x/y", "model_path": nope})), Some(s(&own)));
}

#[test]
fn test_sandbox_needs_bwrap_and_socat() {
    let (_dir, base) = tmp();
    let empty = mkdirs(&base.join("empty"));
    let m = make(&base, &base, &[("PATH", &s(&empty))]);
    assert!(!m.sandbox_available());
}

#[test]
fn test_sandbox_checks_a_real_start_once_per_bwrap() {
    let (_dir, base) = tmp();
    let bin = mkdirs(&base.join("bin"));
    let log = base.join("log.txt");
    let bwrap = script(&bin, "bwrap", &format!("echo \"$0 $*\" >> {}", s(&log)));
    script(&bin, "socat", "exit 0");
    let m = make(&base, &base, &[("PATH", &s(&bin))]);
    assert!(m.sandbox_available());
    assert!(m.sandbox_available());
    let lines: Vec<String> = fs::read_to_string(&log).unwrap().lines().map(String::from).collect();
    assert_eq!(lines.len(), 1, "one start, then kept");
    let bwrap = s(&bwrap);
    assert!(lines[0].starts_with(&bwrap));
    assert!(lines[0].contains("--unshare-net"));
    assert_eq!(lines[0].matches(&bwrap).count(), 2, "a test starts a second sandbox inside its own (DESIGN.md §5.5 Y)");
}

#[test]
fn test_sandbox_false_when_bwrap_does_not_start() {
    let (_dir, base) = tmp();
    let bin = mkdirs(&base.join("bin"));
    script(&bin, "bwrap", "exit 3");
    script(&bin, "socat", "exit 0");
    let m = make(&base, &base, &[("PATH", &s(&bin))]);
    assert!(!m.sandbox_available());
}

#[test]
fn test_facts_has_the_keys_the_prompts_use() {
    let (_dir, base) = tmp();
    let m = make(&base, &base, &[("PATH", &s(mkdirs(&base.join("empty")))), ("FACTORY_PYTHON", "/no/such/python")]);
    let f = m.facts();
    let keys: BTreeSet<&str> = f.as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(keys, ["python", "packages", "icarus_cells", "programs", "pdks", "cpus", "memory_gb", "sandbox"].into_iter().collect());
    let programs: BTreeSet<&str> = f["programs"].as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(programs, PROGRAMS.iter().copied().collect());
    assert_eq!(f["sandbox"], json!(false));
}

fn live_settings() -> Settings {
    Settings {
        maker: AgentConfig::new("claude-code", Some("opus"), "anthropic"),
        checker: AgentConfig::new("claude-code", Some("sonnet"), "openai"),
        ..Settings::default()
    }
}

#[test]
fn test_preflight_is_empty_for_the_dry_run() {
    let (_dir, base) = tmp();
    let m = make(&base, &base, &[]);
    assert!(m.preflight(&Settings::default(), None).is_empty());
}

#[test]
fn test_preflight_lists_each_check_with_why_and_fix() {
    let (_dir, base) = tmp();
    let m = make(&base, &base, &[("PATH", &s(mkdirs(&base.join("empty")))), ("FACTORY_PYTHON", "/no/such/python")]);
    let items = m.preflight(&live_settings(), Some(&json!({"model": "x/y"})));
    let ids: Vec<&str> = items.iter().map(|i| i["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["claude", "sandbox", "lab", "model", "spice", "layout", "kit", "p5"]);
    for item in &items {
        assert!(item["why"].as_str().is_some_and(|w| !w.is_empty()));
        assert!(item["fix"].as_str().is_some_and(|w| !w.is_empty()));
        let keys: BTreeSet<&str> = item.as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(keys, ["id", "ok", "name", "why", "fix"].into_iter().collect());
    }
    let by_id: BTreeMap<&str, &Value> = items.iter().map(|i| (i["id"].as_str().unwrap(), i)).collect();
    assert_eq!(by_id["sandbox"]["ok"], json!(false));
    assert_eq!(by_id["lab"]["ok"], json!(false));
    assert_eq!(by_id["p5"]["ok"], json!(true), "families differ: anthropic and openai");
    assert_eq!(by_id["lab"]["fix"], "./run.sh setup --lab");
}

#[test]
fn test_preflight_sandbox_off_is_ok_but_says_commands_are_not_isolated() {
    let (_dir, base) = tmp();
    let bin = mkdirs(&base.join("bin"));
    for name in ["claude", "ngspice", "klayout", "magic", "netgen"] {
        script(&bin, name, "exit 0");
    }
    let versions: String = LAB_PACKAGES.iter().map(|n| format!("\"{n}\": \"1\"")).collect::<Vec<_>>().join(", ");
    let python = script(&bin, "fakepy", &format!("echo '{{{versions}}}'"));
    mkdirs(&base.join("home/pdk/IHP-Open-PDK/ihp-sg13g2"));
    let home = base.join("home");
    let m = make(&base, &home, &[("PATH", &s(&bin)), ("FACTORY_PYTHON", &s(&python))]);
    let mut settings = live_settings();
    settings.sandbox = "off".into();
    let items = m.preflight(&settings, None);
    let by_id: BTreeMap<&str, &Value> = items.iter().map(|i| (i["id"].as_str().unwrap(), i)).collect();
    assert_eq!(by_id["sandbox"]["ok"], json!(true));
    let why = by_id["sandbox"]["why"].as_str().unwrap();
    assert!(why.contains("not isolated"));
    assert!(why.contains("the tests they wrote"));
    assert!(by_id.contains_key("claude"));
    assert!(!by_id.contains_key("model"));
}

#[test]
fn test_test_env_has_no_agent_login() {
    let (_dir, base) = tmp();
    let m = make(&base, &base, &[("ANTHROPIC_API_KEY", "a"), ("CLAUDE_CODE_OAUTH_TOKEN", "b"), ("GITHUB_TOKEN", "c")]);
    let agent = m.agent_env();
    assert!(agent.contains_key("ANTHROPIC_API_KEY") && agent.contains_key("CLAUDE_CODE_OAUTH_TOKEN"));
    let test = m.test_env();
    for name in ["ANTHROPIC_API_KEY", "CLAUDE_CODE_OAUTH_TOKEN", "GITHUB_TOKEN"] {
        assert!(!test.contains_key(name), "{name}");
    }
}

#[test]
fn test_jail_hides_private_roots_and_home_and_binds_the_root_last() {
    let (_dir, base) = tmp();
    let home = base.join("home");
    let root = base.join("runs/t");
    let runs = base.join("runs");
    let secret = base.join("secret.txt");
    mkdirs(&home.join(".ssh"));
    mkdirs(&root);
    fs::write(&secret, "x").unwrap();
    let m = make(&base, &home, &[]);
    let argv = m.jail(&root, &[runs.clone(), base.join("gone"), secret.clone()], &IndexMap::new(), &[]);
    for folder in private_root_set() {
        assert!(find(&argv, &["--tmpfs", &folder]).is_some(), "{folder}");
    }
    assert!(find(&argv, &["--tmpfs", &s(&home)]).is_some(), "the home folder is under /tmp, not a private root");
    let runs_at = find(&argv, &["--tmpfs", &s(&runs)]).expect("runs is hidden");
    assert!(find(&argv, &["--ro-bind", "/dev/null", &s(&secret)]).is_some());
    assert!(!argv.contains(&s(home.join(".ssh"))), "no mask of its own: the whole home is hidden");
    assert!(!argv.contains(&s(base.join("gone"))));
    let tail: Vec<String> = argv[argv.len() - 8..].to_vec();
    let root_text = s(&root);
    let want = ["--bind", &root_text, &root_text, "--setenv", "HOME", "/tmp", "--chdir", &root_text];
    assert_eq!(tail, want.map(String::from).to_vec());
    assert!(find(&argv, &["--bind"]).unwrap() > runs_at);
}

#[test]
fn test_jail_puts_needs_after_the_private_roots_and_before_hide() {
    let (_dir, base) = tmp();
    let home = base.join("home");
    let root = base.join("run");
    let tool = home.join("tools");
    mkdirs(&root);
    mkdirs(&tool);
    let m = make(&base, &home, &[]);
    let argv = m.jail(&root, &[tool.join("keep")], &IndexMap::new(), &[s(&tool), s(base.join("missing"))]);
    let shown = find(&argv, &["--ro-bind", &s(&tool), &s(&tool)]).expect("the tool is shown");
    let home_hidden = find(&argv, &["--tmpfs", &s(&home)]).expect("home is hidden");
    let bind = find(&argv, &["--bind"]).unwrap();
    assert!(home_hidden < shown && shown < bind);
    assert!(!argv.contains(&s(base.join("missing"))));
}

#[test]
fn test_jail_shows_a_linked_need_under_its_name_and_its_real_path() {
    let (_dir, base) = tmp();
    let real = mkdirs(&base.join("store/py"));
    let link = base.join("lab");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let root = mkdirs(&base.join("run"));
    let m = make(&root, &base.join("home"), &[]);
    let argv = m.jail(&root, &[], &IndexMap::new(), &[s(&link)]);
    assert!(find(&argv, &["--ro-bind", &s(&link), &s(&link)]).is_some());
    assert!(find(&argv, &["--ro-bind", &s(&real), &s(&real)]).is_some());
}

#[test]
fn test_inner_jail_shows_the_named_files_read_only_and_writes_nothing() {
    let (_dir, base) = tmp();
    let root = base.join("run");
    mkdirs(&root.join("outputs"));
    mkdirs(&root.join("inputs"));
    fs::write(root.join("result.json"), "{}").unwrap();
    let m = make(&base, &base, &[]);
    let shown: Vec<String> = ["outputs", "inputs", "result.json", "made.py"].map(String::from).to_vec();
    let argv = m.inner_jail(&root, &shown);
    let hidden = find(&argv, &["--tmpfs", &s(&root)]).expect("the run folder is hidden");
    for name in ["outputs", "inputs", "result.json"] {
        let path = s(root.join(name));
        assert!(find(&argv, &["--ro-bind", &path, &path]).is_some(), "{name}");
    }
    assert!(find(&argv, &["--bind"]).is_none() && !argv.iter().any(|a| a == "--chdir"));
    assert!(!argv.iter().any(|a| a.contains(&s(root.join("made.py")))));
    let outputs = s(root.join("outputs"));
    assert!(hidden < find(&argv, &["--ro-bind", &outputs, &outputs]).unwrap());
}

#[test]
fn test_inner_jail_shows_the_lab_again_when_the_repo_lies_in_tmp() {
    let (_dir, base) = tmp();
    let root = mkdirs(&base.join("run"));
    let mut m = make(&base, &base, &[]);
    m.lab = PathBuf::from("/tmp/a-clone/.lab");
    m.tools = PathBuf::from("/home/someone/repo/.tools");
    let argv = m.inner_jail(&root, &[]);
    let lab = find(&argv, &["--ro-bind-try", "/tmp/a-clone/.lab", "/tmp/a-clone/.lab"]).expect("the lab is shown");
    assert!(find(&argv, &["--tmpfs", "/tmp"]).unwrap() < lab && lab < find(&argv, &["--tmpfs", &s(&root)]).unwrap());
    assert!(!argv.iter().any(|a| a.contains(".tools")), "outside /tmp nothing hides it");
}

#[test]
fn test_test_needs_lists_the_lab_and_a_home_program_but_never_the_home() {
    let (_dir, base) = tmp();
    let home = base.join("home");
    let lab = home.join(".lab");
    let local = home.join(".local");
    mkdirs(&lab.join("bin"));
    fs::write(lab.join("pyvenv.cfg"), "home = /usr/bin\n").unwrap();
    let py = lab.join("bin/python");
    fs::write(&py, "").unwrap();
    mkdirs(&local.join("bin"));
    let ngspice = local.join("bin/ngspice");
    fs::write(&ngspice, "").unwrap();
    fs::set_permissions(&ngspice, fs::Permissions::from_mode(0o755)).unwrap();
    mkdirs(&local.join("lib"));
    mkdirs(&local.join("share/ngspice"));
    mkdirs(&local.join("share/other"));
    mkdirs(&local.join("etc"));
    let model = mkdirs(&home.join("models/x"));
    let ihp = mkdirs(&home.join("pdk/IHP-Open-PDK/ihp-sg13g2"));
    let form = json!({"model_path": s(&model)});
    // PDK_ROOT is the folder above the home folder: it must not be listed
    let m = make(&base, &home, &[("PATH", &s(local.join("bin"))), ("FACTORY_PYTHON", &s(&py)), ("PDK_ROOT", &s(&base))]);
    let needs = m.test_needs(Some(&form));
    assert!(!needs.contains(&s(&base)));
    assert!(needs.contains(&s(&lab)) && !needs.contains(&s(lab.join("bin"))), "shown whole, so its bin is not repeated");
    assert!(needs.contains(&s(local.join("bin"))) && needs.contains(&s(local.join("lib"))));
    assert!(needs.contains(&s(local.join("share/ngspice"))));
    assert!(!needs.contains(&s(local.join("share/other"))) && !needs.contains(&s(local.join("etc"))));
    assert!(!needs.contains(&s(&local)) && !needs.contains(&s(&home)));
    assert!(needs.contains(&s(&model)) && needs.contains(&s(&ihp)));
    assert!(needs.iter().all(|p| Path::new(p).is_absolute() && Path::new(p).exists()));
    let unique: BTreeSet<&String> = needs.iter().collect();
    assert_eq!(unique.len(), needs.len());
    // a folder that is visible anyway is not listed
    let visible = make(&base, &home, &[("PATH", &s(local.join("bin"))), ("FACTORY_PYTHON", &s(&py)), ("PDK_ROOT", "/usr/share")]);
    assert!(!visible.test_needs(None).contains(&"/usr/share".to_string()));
}

#[test]
fn test_test_needs_shows_only_the_prefix_of_a_real_python() {
    let (_dir, base) = tmp();
    let home = base.join("home");
    let lab = home.join(".lab");
    let real = home.join(".local/share/uv/py");
    mkdirs(&lab.join("bin"));
    fs::write(lab.join("pyvenv.cfg"), "home = x\n").unwrap();
    mkdirs(&real.join("bin"));
    mkdirs(&real.join("share/python3.12"));
    fs::write(real.join("bin/python3.12"), "").unwrap();
    std::os::unix::fs::symlink(real.join("bin/python3.12"), lab.join("bin/python")).unwrap();
    mkdirs(&home.join(".local/share/uv/other"));
    let m = make(&base, &home, &[("PATH", ""), ("FACTORY_PYTHON", &s(lab.join("bin/python")))]);
    let needs = m.test_needs(None);
    assert!(needs.contains(&s(real.join("bin"))) && needs.contains(&s(real.join("share/python3.12"))));
    assert!(!needs.contains(&s(home.join(".local/share/uv"))) && !needs.contains(&s(&real)));
    assert!(!needs.contains(&s(home.join(".local/share/uv/other"))));
}

#[test]
fn test_test_needs_never_lists_the_real_home_or_its_parents() {
    let (_dir, base) = tmp();
    let home = mkdirs(&base.join("home"));
    let m = make(&base, &home, &[("PATH", &host_path())]);
    let needs = m.test_needs(None);
    let home_text = s(&home);
    assert!(!needs.contains(&home_text));
    assert!(!needs.iter().any(|p| home_text.starts_with(&format!("{}/", p.trim_end_matches('/')))));
    assert!(!needs.iter().any(|p| p == "/home" || p == "/"));
}

/// The machine of a real-sandbox test: the repository's own tools and lab (.tools, .lab), the home the test gives, and
/// the environment of this process. Its root is the repository, as it is for the factory itself.
fn real_machine(home: &Path) -> Machine {
    let env = std::env::vars().collect();
    Machine::new(factory_core::util::repo_root(), home, env)
}

/// The computer as the factory itself sees it: with the real home, where the chip tools and the process kits lie.
fn this_computer() -> Machine {
    let env: BTreeMap<String, String> = std::env::vars().collect();
    let home = env.get("HOME").cloned().unwrap_or_default();
    Machine::new(factory_core::util::repo_root(), home, env.into_iter().collect())
}

/// A real-sandbox test runs only where the sandbox starts: false (and a line that says so) when it does not.
fn sandbox_here(m: &Machine) -> bool {
    if !m.sandbox_available() {
        eprintln!("NOT RUN: this sandbox test needs bubblewrap (bwrap) and socat, and they do not start on this computer");
        return false;
    }
    true
}

#[test]
fn test_real_jail_hides_private_files_and_shows_only_what_is_needed() {
    let private = tempfile::Builder::new().prefix("factory-home-").tempdir_in("/var/tmp").expect("a folder in /var/tmp");
    let home = fs::canonicalize(private.path()).unwrap();
    let (_dir, base) = tmp();
    let m = real_machine(&home);
    if !sandbox_here(&m) {
        return;
    }
    fs::write(home.join("secret.txt"), "private").unwrap();
    let tool = mkdirs(&home.join("tools"));
    fs::write(tool.join("hello.txt"), "tool-ran").unwrap();
    let root = mkdirs(&base.join("run"));
    let argv = m.jail(&root, &[], &IndexMap::new(), &[s(&tool)]);
    let sh = |script: &str| sh_in(&argv, script);
    assert!(!sh(&format!("cat {}", home.join("secret.txt").display())).0);
    assert!(!sh(&format!("ls {}", home.display())).1.contains("secret.txt"));
    assert!(sh(&format!("cat {}/hello.txt", tool.display())).1.contains("tool-ran"));
    assert!(!sh(&format!("echo x > {}/new.txt", tool.display())).0);
    assert!(sh(&format!("echo ok > {}/made.txt", root.display())).0);
    assert_eq!(fs::read_to_string(root.join("made.txt")).unwrap().trim(), "ok");
    for folder in ["/mnt", "/run", "/media"] {
        assert_eq!(sh(&format!("ls -A {folder} | wc -l")).1.trim(), "0", "{folder}");
    }
}

#[test]
fn test_real_inner_jail_writes_only_its_own_folder() {
    let (_dir, base) = tmp();
    let m = real_machine(&base);
    if !sandbox_here(&m) {
        return;
    }
    let root = mkdirs(&base.join("run"));
    mkdirs(&root.join("outputs"));
    fs::write(root.join("outputs/old.txt"), "old").unwrap();
    mkdirs(&root.join("inputs"));
    fs::write(root.join("inputs/a.json"), "{}").unwrap();
    fs::write(root.join("result.json"), "{}").unwrap();
    fs::write(root.join("test_plan.py"), "print('secret test')").unwrap();
    mkdirs(&root.join("sealed"));
    fs::write(root.join("sealed/hidden.json"), "{}").unwrap();
    let work = mkdirs(&root.join("work"));
    let script = [
        format!("if test -e {0}/test_plan.py; then echo visible-test-file; else echo hidden-test-file; fi", root.display()),
        format!("if test -e {0}/sealed; then echo visible-sealed; else echo hidden-sealed; fi", root.display()),
        format!("test -f {0}/outputs/old.txt && echo outputs-readable", root.display()),
        format!("(echo bad > {0}/outputs/new.txt) 2>/dev/null || echo outputs-read-only", root.display()),
        format!("test -f {0}/inputs/a.json && echo inputs-ok", root.display()),
        format!("test -f {0}/result.json && echo result-ok", root.display()),
        format!("echo made > {0}/out.txt && echo work-writable", work.display()),
        "echo sleeping: $(cat /proc/[0-9]*/cmdline 2>/dev/null | tr '\\0' '\\n' | grep -cx '[s]leep')".to_string(),
    ]
    .join(" ; ");
    // the caller adds the one folder that may be written, as made.py does
    let mut inner = m.inner_jail(&root, &["outputs", "inputs", "result.json"].map(String::from));
    inner.extend(["--bind".into(), s(&work), s(&work), "--chdir".into(), s(&work)]);
    inner.extend(["/bin/sh".into(), "-c".into(), script]);
    // a process of the outer jail, which the inner one must not see
    let outer_script = format!("sleep 30 & {}; kill $!", inner.iter().map(|a| quote(a)).collect::<Vec<_>>().join(" "));
    let mut outer = m.jail(&root, &[], &IndexMap::new(), &m.test_needs(None));
    outer.extend(["/bin/sh".into(), "-c".into(), outer_script]);
    let (_, out) = sh_in(&outer[..outer.len() - 3], &outer[outer.len() - 1]);
    for word in ["hidden-test-file", "hidden-sealed", "outputs-readable", "outputs-read-only", "inputs-ok",
        "result-ok", "work-writable", "sleeping: 0"] {
        assert!(out.contains(word), "{word} missing from {out}");
    }
    assert!(!out.contains("visible"));
    assert_eq!(fs::read_to_string(work.join("out.txt")).unwrap().trim(), "made");
    assert!(!root.join("outputs/new.txt").exists());
}

#[test]
fn test_real_lab_python_imports_json_in_the_jail() {
    let (_dir, base) = tmp();
    let m = real_machine(&base);
    if !sandbox_here(&m) {
        return;
    }
    let root = mkdirs(&base.join("run"));
    let mut argv = m.jail(&root, &[], &IndexMap::new(), &m.test_needs(None));
    argv.extend([m.lab_python(), "-c".into(), "import json; print('json-ok')".into()]);
    let out = Command::new(&argv[0]).args(&argv[1..]).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(String::from_utf8_lossy(&out.stdout).contains("json-ok"));
}

#[test]
fn test_installed_programs_run_in_the_jail() {
    let (_dir, base) = tmp();
    let m = this_computer();
    if !sandbox_here(&m) {
        return;
    }
    for (program, flag) in
        [("ngspice", "--version"), ("klayout", "-v"), ("yosys", "-V"), ("openroad", "-version"), ("iverilog", "-V")]
    {
        let Some(exe) = m.which(program) else {
            eprintln!("skipped: {program} is not on the search path");
            continue;
        };
        let root = mkdirs(&base.join(format!("run-{program}")));
        let mut argv = m.jail(&root, &[], &IndexMap::new(), &m.test_needs(None));
        argv.extend([exe, flag.into()]);
        let out = Command::new(&argv[0]).args(&argv[1..]).env_clear().envs(m.test_env()).output().unwrap();
        assert!(out.status.success(), "{program}: {}", String::from_utf8_lossy(&out.stderr));
    }
}

#[test]
fn test_a_small_digital_block_is_built_and_simulated_in_the_jail() {
    let (_dir, base) = tmp();
    let m = this_computer();
    let facts = m.facts();
    let (Some(kit), Some(cells)) = (facts["pdks"]["ihp-sg13g2"].as_str(), facts["icarus_cells"].as_str()) else {
        eprintln!("skipped: the kit or Icarus Verilog is not on this computer");
        return;
    };
    let lib = format!("{kit}/libs.ref/sg13g2_stdcell/lib/sg13g2_stdcell_typ_1p20V_25C.lib");
    if !sandbox_here(&m) || m.which("yosys").is_none() || !Path::new(&lib).exists() {
        return;
    }
    let root = mkdirs(&base.join("run"));
    let count = "module x(input clk, input rst_n, output reg [3:0] q);\n\
                 always @(posedge clk or negedge rst_n) if (!rst_n) q <= 0; else q <= q + 3;\nendmodule\n";
    let bench = "module tb; reg clk = 0, rst_n = 0; wire [3:0] q; x d(.clk(clk), .rst_n(rst_n), .q(q));\n\
                 initial begin #2 rst_n = 1; repeat (7) begin #5 clk = 1; #5 clk = 0; end\n\
                 $display(\"q=%0d\", q); $finish; end endmodule\n";
    let steps = format!(
        "read_verilog x.v; synth -flatten -top x; dfflibmap -liberty {lib}; abc -liberty {lib}; \
         write_verilog -noattr -noexpr x_net.v"
    );
    fs::write(root.join("x.v"), count).unwrap();
    fs::write(root.join("tb.v"), bench).unwrap();
    let run = format!("yosys -q -p '{steps}' && iverilog -g2012 -o x.vvp tb.v x_net.v {cells} && vvp x.vvp");
    let mut argv = m.jail(&root, &[], &IndexMap::new(), &m.test_needs(None));
    argv.extend(["sh".into(), "-c".into(), run]);
    let out = Command::new(&argv[0]).args(&argv[1..]).env_clear().envs(m.test_env()).current_dir(&root).output().unwrap();
    let said = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(said.contains("q=5"), "7 x 3 = 21 is 5 in four bits: {said} {}", String::from_utf8_lossy(&out.stderr));
}

#[test]
fn test_real_jail_cannot_start_a_windows_program() {
    let windows = Path::new("/mnt/c/Windows/System32/hostname.exe");
    if !windows.exists() {
        return;
    }
    let (_dir, base) = tmp();
    let m = real_machine(&base);
    if !sandbox_here(&m) {
        return;
    }
    let control = Command::new(windows).output();
    if !control.is_ok_and(|o| o.status.success()) {
        return;
    }
    let root = mkdirs(&base.join("run"));
    let copy_dir = mkdirs(&root.join("outputs"));
    let copy = copy_dir.join("hostname.exe");
    fs::copy(windows, &copy).unwrap();
    fs::set_permissions(&copy, fs::Permissions::from_mode(0o755)).unwrap();
    let argv = m.jail(&root, &[], &IndexMap::new(), &m.test_needs(None));
    for exe in [windows.to_path_buf(), copy] {
        let out = Command::new(&argv[0]).args(&argv[1..]).arg(&exe).output().unwrap();
        assert!(!out.status.success(), "a Windows program started in the jail: {}", exe.display());
        assert!(out.stdout.iter().all(|b| b.is_ascii_whitespace()));
    }
}

/// A program that prints `text` and exits 0, after `delay` seconds.
fn fake_program(dir: &Path, name: &str, text: &str, delay: u64) -> PathBuf {
    script(dir, name, &format!("sleep {delay}\necho '{text}'"))
}

#[test]
fn test_versions_reads_each_installed_program_and_kit_with_its_commit() {
    let (_dir, base) = tmp();
    let bin = mkdirs(&base.join("bin"));
    fake_program(&bin, "ngspice", "ngspice-42 : Circuit level simulation", 0);
    fake_program(&bin, "klayout", "KLayout 0.30.5", 0);
    let kit = mkdirs(&base.join("home/.volare/sky130A"));
    let git = |args: &[&str]| {
        let out = Command::new("git").args(args).output().expect("git runs");
        assert!(out.status.success(), "git {args:?}");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    let kit_text = s(&kit);
    git(&["init", "-q", kit_text.as_str()]);
    git(&["-C", kit_text.as_str(), "-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--allow-empty", "-m", "kit"]);
    let commit = git(&["-C", kit_text.as_str(), "rev-parse", "HEAD"]);
    let m = make(&base, &base.join("home"), &[("PATH", &s(&bin))]);
    assert_eq!(m.versions(), json!({
        "ngspice": "42", "klayout": "0.30.5",
        "sky130A": format!("{} (git {commit})", s(&kit)),
    }));
}

#[test]
fn test_pdk_root_is_a_kit_only_when_it_is_set() {
    let (_dir, base) = tmp();
    let m = make(&base, &base, &[]);
    assert!(!m.pdks().contains_key("PDK_ROOT"));
    let with = make(&base, &base, &[("PDK_ROOT", &s(&base))]);
    assert_eq!(with.pdks()["PDK_ROOT"], Some(s(&base)));
}

#[test]
fn test_each_program_is_asked_in_its_own_way() {
    let asked: BTreeSet<&str> = VERSION_ARGS.iter().map(|(n, _)| *n).collect();
    assert_eq!(asked, PROGRAMS.iter().copied().collect());
    let (_dir, base) = tmp();
    let bin = mkdirs(&base.join("bin"));
    script(&bin, "magic", r#"[ "$*" = "--version" ] && echo 8.3.460"#);
    let m = make(&base, &base, &[("PATH", &s(&bin))]);
    assert_eq!(m.versions(), json!({"magic": "8.3.460"}));
}

#[test]
fn test_versions_leaves_out_a_program_that_is_too_slow_and_never_raises() {
    let (_dir, base) = tmp();
    let bin = mkdirs(&base.join("bin"));
    fake_program(&bin, "magic", "8.3", 5);
    let mut m = make(&base, &base, &[("PATH", &s(&bin))]);
    m.version_call = Duration::from_millis(500);
    assert_eq!(m.versions(), json!({}));
}

#[test]
fn test_versions_leaves_out_a_program_that_prints_no_number() {
    let (_dir, base) = tmp();
    let bin = mkdirs(&base.join("bin"));
    fake_program(&bin, "netgen", "no version here", 0);
    let m = make(&base, &base, &[("PATH", &s(&bin))]);
    assert_eq!(m.versions(), json!({}));
}

#[test]
fn test_an_agent_can_simulate_where_tmp_is_read_only() {
    let (_dir, base) = tmp();
    let m = real_machine(&base);
    if !sandbox_here(&m) {
        return;
    }
    let bwrap = m.which("bwrap").expect("bwrap was just started");
    if m.which("ngspice").is_none() || m.which("cc").is_none() {
        eprintln!("skipped: ngspice or the C compiler is not on the search path");
        return;
    }
    // as in the Python test: the test's own folder is the one writable folder, and the agent's own folder lies in it
    fs::write(base.join("t.cir"), "* t\nV1 a 0 1\nR1 a 0 1k\n.op\n.print op i(V1)\n.end\n").unwrap();
    let own = mkdirs(&base.join("own"));
    let own_text = s(&own);
    let simulate = |path: &str| {
        Command::new(&bwrap)
            .args(["--dev-bind", "/", "/", "--ro-bind", "/tmp", "/tmp", "--bind", &s(&base), &s(&base), "--chdir", &s(&base)])
            .args(["ngspice", "-b", "t.cir"])
            .env_clear()
            .envs([("PATH", path), ("TMPDIR", own_text.as_str())])
            .output()
            .unwrap()
    };
    let plain = simulate(&m.search_path());
    assert!(String::from_utf8_lossy(&plain.stderr).contains("tmpfile()"), "the real program alone still needs the launcher");
    for _ in 0..2 {
        let done = simulate(&m.agent_env()["PATH"]);
        let out = String::from_utf8_lossy(&done.stdout).into_owned();
        let err = String::from_utf8_lossy(&done.stderr).into_owned();
        assert!(done.status.success() && out.contains("-1.00000e-03"), "{err}");
    }
    let left: Vec<String> = fs::read_dir(&own).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    assert_eq!(left, ["ngspice-tmpfile.so"], "nothing else is left behind");
}

#[test]
fn test_a_kit_that_is_a_link_is_named_by_its_real_folder() {
    let (_dir, base) = tmp();
    mkdirs(&base.join("versions/sky"));
    std::os::unix::fs::symlink(base.join("versions/sky"), base.join("sky")).unwrap();
    let m = make(&base, &base, &[("PDK_ROOT", &s(base.join("sky")))]);
    assert_eq!(m.pdks()["PDK_ROOT"], Some(s(base.join("versions/sky"))));
}

#[test]
fn test_health_shape() {
    let (_dir, base) = tmp();
    let m = make(&base, &base, &[("PATH", &host_path())]);
    let h = m.health();
    let programs: BTreeSet<&str> = h["programs"].as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(programs, ["ngspice", "klayout", "magic", "netgen", "yosys", "openroad", "iverilog", "claude", "gemini"].into_iter().collect());
    let pdks: BTreeSet<&str> = h["pdks"].as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(pdks, ["sky130A", "ihp-sg13g2", "PDK_ROOT"].into_iter().collect());
    if m.which("ngspice").is_some() {
        assert!(!h["programs"]["ngspice"].is_null());
    }
}

#[test]
fn test_health_reports_the_sandbox_tools() {
    let (_dir, base) = tmp();
    let bin = mkdirs(&base.join("bin"));
    let path = s(&bin);
    let m = make(&base, &base, &[("PATH", &path)]);
    assert_eq!(m.health()["sandbox"], json!({"bwrap": null, "socat": null, "available": false}));
    script(&bin, "bwrap", "exit 0");
    assert_eq!(m.health()["sandbox"], json!({"bwrap": s(bin.join("bwrap")), "socat": null, "available": false}));
    script(&bin, "socat", "exit 0");
    assert_eq!(m.health()["sandbox"], json!({
        "bwrap": s(bin.join("bwrap")), "socat": s(bin.join("socat")), "available": true,
    }));
}

#[test]
fn test_realpath_follows_links_as_python_does() {
    // the expectations are os.path.realpath's on the same layout, run by Python 3
    let (_dir, base) = tmp();
    mkdirs(&base.join("c/d"));
    fs::write(base.join("c/d/f"), "hi").unwrap();
    symlink("c/d", base.join("a")).unwrap();
    symlink("a", base.join("b")).unwrap();
    symlink("nowhere/x", base.join("dangle")).unwrap();
    symlink("loop2", base.join("loop1")).unwrap();
    symlink("loop1", base.join("loop2")).unwrap();
    symlink("self", base.join("self")).unwrap();
    symlink("c/../c/d", base.join("r")).unwrap();
    symlink(base.join("c/d"), base.join("abs")).unwrap();
    let cases = [
        ("a", "c/d"), ("b", "c/d"), ("a/..", "c"), ("b/../c", "c/c"), ("a/f", "c/d/f"), ("dangle", "nowhere/x"),
        ("dangle/y", "nowhere/x/y"), ("dangle/../z", "nowhere/z"), ("loop1", "loop1"), ("loop2", "loop2"),
        ("self", "self"), ("missing/../a", "c/d"), ("r", "c/d"), ("abs", "c/d"), ("r/..", "c"),
        ("abs/../c/d/f", "c/c/d/f"), ("a/../a/f", "c/a/f"), ("c/d/../../c", "c"),
    ];
    for (case, want) in cases {
        assert_eq!(factory_core::util::realpath(&base.join(case)), base.join(want), "{case}");
    }
}

#[test]
fn test_find_model_refuses_ids_that_leave_the_folder() {
    let (_dir, base) = tmp();
    let models = mkdirs(&base.join("models"));
    mkdirs(&base.join("x"));
    let m = make(&base, &base, &[]);
    for id in ["..", "../x", "x/../y", "x/./y", ".", "", "/abs", "/x/y", "x//y"] {
        let form = json!({"model": id});
        assert_eq!(m.find_model(&form), None, "{id:?}");
        assert!(m.model_folder(id).starts_with(&models), "{id:?} must stay in models/");
    }
    let needs = m.test_needs(Some(&json!({"model": ".."})));
    assert!(!needs.contains(&s(&base)) && !needs.contains(&s(&models)), "{needs:?}");
    // a folder the person typed is used as typed, letter by letter
    let typed = mkdirs(&base.join("a b"));
    let typed_text = format!("{}/", s(&typed));
    assert_eq!(m.find_model(&json!({"model_path": typed_text})), Some(typed_text.clone()));
}

/// Whether a process is gone: no entry in /proc, or a zombie that only waits to be reaped.
fn process_gone(pid: i32) -> bool {
    match fs::read_to_string(format!("/proc/{pid}/stat")) {
        Err(_) => true,
        Ok(stat) => stat.rsplit(')').next().is_some_and(|rest| rest.trim_start().starts_with('Z')),
    }
}

#[test]
fn test_run_timed_stops_a_program_whose_child_keeps_the_pipe() {
    let (_dir, base) = tmp();
    let pid_file = base.join("pid");
    let body = format!("echo 8.3.1; sleep 25 & echo $! > {}", s(&pid_file));
    let started = Instant::now();
    let got = run_timed(&["/bin/sh".into(), "-c".into(), body], Duration::from_secs(1));
    assert!(got.is_none(), "a program whose output stays open is left out");
    assert!(started.elapsed() < Duration::from_secs(5), "it ends in time: {:?}", started.elapsed());
    let pid: i32 = fs::read_to_string(&pid_file).unwrap().trim().parse().unwrap();
    // SIGKILL is delivered a moment after killpg returns: the test waits for it, up to two seconds
    let until = Instant::now() + Duration::from_secs(2);
    while !process_gone(pid) && Instant::now() < until {
        thread::sleep(Duration::from_millis(10));
    }
    assert!(process_gone(pid), "the whole group is stopped: {:?}", fs::read_to_string(format!("/proc/{pid}/stat")));
}

#[test]
fn test_run_timed_ends_in_time_when_a_child_called_setsid() {
    let (_dir, base) = tmp();
    let pid_file = base.join("pid");
    let body = format!("setsid sleep 25 & echo $! > {}; echo 8.3.1", s(&pid_file));
    let started = Instant::now();
    let got = run_timed(&["/bin/sh".into(), "-c".into(), body], Duration::from_secs(1));
    assert!(got.is_none(), "a child outside the group that keeps the output open is left out");
    assert!(started.elapsed() < Duration::from_secs(5), "it ends in time: {:?}", started.elapsed());
    // a child in its own session is not in the group: the test stops it itself
    let pid = fs::read_to_string(&pid_file).unwrap().trim().to_string();
    Command::new("kill").args(["-KILL", &pid]).status().unwrap();
}

#[test]
fn test_jail_has_no_network() {
    let (_dir, base) = tmp();
    let m = real_machine(&base);
    if !sandbox_here(&m) {
        return;
    }
    let root = mkdirs(&base.join("run"));
    let argv = m.jail(&root, &[], &IndexMap::new(), &m.test_needs(None));
    assert!(argv.iter().any(|a| a == "--unshare-net"));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    TcpStream::connect(("127.0.0.1", port)).expect("outside the jail the listener is reachable");
    let script = format!("import socket; socket.create_connection(('127.0.0.1', {port}), 3); print('connected')");
    let mut full = argv;
    full.extend([m.lab_python(), "-c".into(), script]);
    let out = Command::new(&full[0]).args(&full[1..]).output().unwrap();
    assert!(!String::from_utf8_lossy(&out.stdout).contains("connected"), "the jail reached the network");
    assert!(!out.status.success());
}

#[test]
fn test_inner_jail_has_no_network() {
    let (_dir, base) = tmp();
    let m = real_machine(&base);
    if !sandbox_here(&m) {
        return;
    }
    let root = mkdirs(&base.join("run"));
    let argv = m.inner_jail(&root, &[]);
    assert!(argv.iter().any(|a| a == "--unshare-net"));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let script = format!("import socket; socket.create_connection(('127.0.0.1', {port}), 3); print('connected')");
    let mut full = argv;
    full.extend([m.lab_python(), "-c".into(), script]);
    let out = Command::new(&full[0]).args(&full[1..]).output().unwrap();
    assert!(!String::from_utf8_lossy(&out.stdout).contains("connected"), "the inner jail reached the network");
    assert!(!out.status.success());
}

#[test]
fn test_relative_paths_are_taken_from_the_current_folder() {
    let cwd = std::env::current_dir().unwrap();
    let got = spellings(Path::new("some/rel"));
    assert_eq!(got[0], s(cwd.join("some/rel")));
    assert!(Path::new(&got[0]).is_absolute());
}

#[test]
fn test_here_leaves_out_what_is_not_utf8() {
    let vars = vec![
        (OsString::from("GOOD"), OsString::from("yes")),
        (OsString::from("BAD"), OsStr::from_bytes(b"\xff").to_os_string()),
        (OsStr::from_bytes(b"\xfe").to_os_string(), OsString::from("x")),
    ];
    assert_eq!(utf8_env(vars.into_iter()), BTreeMap::from([("GOOD".to_string(), "yes".to_string())]));
}

#[test]
fn test_kit_paths_drop_dot_parts() {
    let (_dir, base) = tmp();
    mkdirs(&base.join("kit/sky130A"));
    let root = format!("{}/./kit", s(&base));
    let m = make(&base, &base, &[("PDK_ROOT", &root)]);
    assert_eq!(m.kit_paths()["sky130A"], Some(s(base.join("kit/sky130A"))));
    assert_eq!(m.kit_paths()["PDK_ROOT"], Some(root));
}
