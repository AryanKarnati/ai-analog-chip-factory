//! What this computer gives the agents (DESIGN.md §7.4): programs, the lab Python, model folders, the sandbox and the
//! pre-flight check for a live order.

use factory_core::contracts::Settings;
use factory_core::util::{plain_path, realpath};
use indexmap::IndexMap;
use parking_lot::Mutex;
use regex::Regex;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashMap};
use std::ffi::OsString;
use std::fs;
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, LazyLock, OnceLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const LAB_PACKAGES: &[&str] = &["numpy", "scipy", "matplotlib", "torch", "transformers", "safetensors", "gdstk", "klayout"];
static SECRET_NAME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(token|secret|password|passwd|api_?key|credential|private_?key|_pat$)").expect("a fixed pattern")
});
static URL_LOGIN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"://[^/\s:@]+:[^/\s@]+@").expect("a fixed pattern")); // https://name:password@host
static NUMBER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\d+(?:\.\d+)*").expect("a fixed pattern"));
const KEEP_PREFIXES: &[&str] = &["ANTHROPIC_", "CLAUDE_"];
const OFFLINE_VARS: &[(&str, &str)] =
    &[("HF_HUB_OFFLINE", "1"), ("TRANSFORMERS_OFFLINE", "1"), ("MPLBACKEND", "Agg"), ("PYTHONDONTWRITEBYTECODE", "1")];
const SECRET_HOME_PATHS: &[&str] = &[
    ".ssh", ".gnupg", ".aws", ".azure", ".kube", ".docker", ".netrc", ".git-credentials", ".npmrc", ".pypirc",
    ".config/gcloud", ".config/gh", ".config/google-chrome", ".config/chromium", ".mozilla", ".gemini",
    ".password-store", ".local/share/keyrings", ".bash_history", ".zsh_history", ".python_history",
    ".claude/projects", ".claude/history.jsonl", ".claude/.credentials.json", ".claude.json",
];
pub const PROGRAMS: &[&str] = &["ngspice", "klayout", "magic", "netgen", "yosys", "openroad", "iverilog"];
/// What makes each program print its version and stop. Seen on this computer: all but netgen, which is from its
/// documentation; a program that answers in another way is left out.
const VERSION_ARGS: &[(&str, &[&str])] = &[
    ("ngspice", &["-v"]),
    ("klayout", &["-v"]),
    ("magic", &["--version"]),
    ("netgen", &["-batch", "quit"]),
    ("yosys", &["-V"]),
    ("openroad", &["-version"]),
    ("iverilog", &["-V"]),
];
/// The longest a version call may take (DESIGN 7.4).
const VERSION_CALL: Duration = Duration::from_secs(10);
const LAB_CALL: Duration = Duration::from_secs(30);
const SANDBOX_CALL: Duration = Duration::from_secs(5);
/// The command that the fixes name.
const SETUP: &str = "./run.sh setup";
const SANDBOX_START: &[&str] = &["--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc", "--unshare-net", "--unshare-pid"];
/// Folders a test cannot see at all (§5.5 R). /tmp is always emptied too.
const PRIVATE_ROOTS: &[&str] = &["/home", "/root", "/mnt", "/media", "/run", "/srv", "/var/tmp"];
/// What a test's environment may hold: a name in the list, a prefix, or a suffix. Nothing else gets through.
const TEST_ENV_NAMES: &[&str] =
    &["PATH", "HOME", "LANG", "LANGUAGE", "TZ", "TERM", "USER", "LOGNAME", "PDK", "PDK_ROOT", "PDKPATH"];
const TEST_ENV_PREFIXES: &[&str] = &["LC_", "KLAYOUT", "NGSPICE", "SPICE"];
const TEST_ENV_SUFFIXES: &[&str] = &["_NUM_THREADS"];
/// Names an agent's programs must not get, besides the secret-looking ones.
const AGENT_DROP_NAMES: &[&str] = &["SSH_AUTH_SOCK", "GPG_AGENT_INFO", "DBUS_SESSION_BUS_ADDRESS", "WSL_INTEROP"];
const CLAUDE_LOGIN_VARS: &[&str] = &["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "CLAUDE_CODE_OAUTH_TOKEN"];
/// The Python that prints the version of each package by metadata only, so torch is never imported.
const PACKAGE_SCRIPT: &str = r#"import importlib.metadata as m, json, sys
out = {}
for n in sys.argv[1:]:
    try:
        out[n] = m.version(n)
    except m.PackageNotFoundError:
        out[n] = None
print(json.dumps(out))
"#;

/// The computer as the factory sees it. Everything it reads from the outside is in here, so a test can hand in its own.
pub struct Machine {
    /// the repository
    pub root: PathBuf,
    pub home: PathBuf,
    /// the environment of this process
    pub env: BTreeMap<String, String>,
    lab: PathBuf,
    tools: PathBuf,
    models: PathBuf,
    /// the longest a version call may take (VERSION_CALL, unless a test shortens it)
    version_call: Duration,
    /// the lab's package versions: the Python they came from, its site-packages time, and the versions
    lab_cache: Mutex<Option<LabCache>>,
    /// whether a sandbox started, per bwrap path
    sandbox_cache: Mutex<HashMap<String, bool>>,
}

struct LabCache {
    python: String,
    mtime: SystemTime,
    packages: Value,
}

impl Machine {
    /// This computer, looked at once and then kept.
    pub fn here() -> Arc<Machine> {
        static HERE: OnceLock<Arc<Machine>> = OnceLock::new();
        HERE.get_or_init(|| {
            let root = factory_core::util::repo_root().to_path_buf();
            let home = std::env::home_dir().unwrap_or_else(|| root.join(".no-home"));
            Arc::new(Machine::new(root, home, utf8_env(std::env::vars_os())))
        })
        .clone()
    }

    pub fn new(root: impl Into<PathBuf>, home: impl Into<PathBuf>, env: BTreeMap<String, String>) -> Machine {
        let root = root.into();
        // A person may keep these large folders on another disk and leave a link here. An agent's sandbox shows the folder
        // where it really is and not the link, so the link is followed before anybody hears of the path.
        let folder = |name: &str| realpath(&root.join(name));
        Machine {
            lab: folder(".lab"),
            tools: folder(".tools"),
            models: folder("models"),
            home: home.into(),
            env,
            version_call: VERSION_CALL,
            lab_cache: Mutex::new(None),
            sandbox_cache: Mutex::new(HashMap::new()),
            root,
        }
    }

    /// Programs unpacked without root (bubblewrap, socat).
    pub fn tools_dir(&self) -> PathBuf {
        self.tools.clone()
    }
    /// The Python that agents and tests use (numpy, torch, ...).
    pub fn lab_dir(&self) -> PathBuf {
        self.lab.clone()
    }
    /// Model weights, one folder per model.
    pub fn models_dir(&self) -> PathBuf {
        self.models.clone()
    }
    /// Launchers that come first on an agent's PATH.
    pub fn agent_bin(&self) -> PathBuf {
        self.root.join("assets/bin")
    }

    /// PATH with the bin folders of the lab, the unpacked tools and the kits' tools first (only the folders that exist), and
    /// without the folders of Windows.
    pub fn search_path(&self) -> String {
        let mut own = vec![self.lab.join("bin"), self.tools.join("bin")];
        own.extend(self.kit_tools());
        let mut parts: Vec<String> = own.iter().filter(|p| p.is_dir()).map(|p| text(p)).collect();
        parts.push(self.path_var());
        parts.retain(|p| !p.is_empty());
        parts.join(":")
    }

    /// The bin folders of the chip tools that lie beside the process kits: ~/pdk/tools/<tool>/bin, sorted.
    fn kit_tools(&self) -> Vec<PathBuf> {
        let Ok(found) = fs::read_dir(self.home.join("pdk").join("tools")) else { return Vec::new() };
        let mut bins: Vec<PathBuf> = found.flatten().map(|e| e.path().join("bin")).collect();
        bins.sort();
        bins
    }

    /// The whole folder ~/pdk/tools/<tool> of a program that lies in one. It holds that chip tool and nothing private, so
    /// a test may see all of it: some tools keep their files in places that prefix_needs does not know.
    fn kit_tool_of(&self, program: &str) -> Option<String> {
        let tools = self.home.join("pdk").join("tools");
        let tool = Path::new(program).strip_prefix(&tools).ok()?.components().next()?;
        Some(text(&tools.join(tool)))
    }

    /// The kit's logic cells in a form that Icarus Verilog can run, kept beside the program (PILOT-LOG.md, F19).
    fn icarus_cells(&self) -> Option<String> {
        let program = self.which("iverilog")?;
        let file = Path::new(&program).parent()?.parent()?.join("share").join("sg13g2_stdcell_iverilog.v");
        file.is_file().then(|| text(&file))
    }

    /// Where a program is, looking in search_path() first.
    pub fn which(&self, name: &str) -> Option<String> {
        which_in(name, &self.search_path())
    }

    /// $FACTORY_PYTHON, else the lab's, else python3 on the search path, else "python3".
    pub fn lab_python(&self) -> String {
        if let Some(python) = self.env.get("FACTORY_PYTHON").filter(|p| !p.is_empty()) {
            return python.clone();
        }
        let lab = self.lab.join("bin").join("python");
        if lab.exists() {
            return text(&lab);
        }
        self.which("python3").unwrap_or_else(|| "python3".to_string())
    }

    /// {"numpy": "2.1.0" or null, ...} for each LAB_PACKAGES in the lab Python. One subprocess, kept per Python and
    /// site-packages time.
    pub fn lab_packages(&self) -> Value {
        let python = self.lab_python();
        let mtime = self.site_packages_mtime(&python);
        let hit = {
            let cache = self.lab_cache.lock();
            cache.as_ref().filter(|c| c.python == python && c.mtime == mtime).map(|c| c.packages.clone())
        };
        if let Some(packages) = hit {
            return packages;
        }
        let none = || Value::Object(LAB_PACKAGES.iter().map(|n| (n.to_string(), Value::Null)).collect());
        let mut argv = vec![python.clone(), "-c".to_string(), PACKAGE_SCRIPT.to_string()];
        argv.extend(LAB_PACKAGES.iter().map(|n| n.to_string()));
        let Some(ran) = run_timed(&argv, LAB_CALL) else { return none() };
        let last = ran.stdout.trim().lines().last().unwrap_or_default();
        let packages = match (ran.success, serde_json::from_str::<Value>(last)) {
            (true, Ok(v @ Value::Object(_))) if !ran.stdout.trim().is_empty() => v,
            _ => return none(),
        };
        *self.lab_cache.lock() = Some(LabCache { python, mtime, packages: packages.clone() });
        packages
    }

    /// mtime of the lab's site-packages folder (pip changes it), else of the Python file.
    fn site_packages_mtime(&self, python: &str) -> SystemTime {
        let py = Path::new(python);
        let lib = py.parent().and_then(Path::parent).map(|p| p.join("lib"));
        let mut folders: Vec<PathBuf> = lib
            .and_then(|lib| fs::read_dir(lib).ok())
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().starts_with("python"))
            .map(|e| e.path().join("site-packages"))
            .filter(|p| p.is_dir())
            .collect();
        folders.sort();
        if let Some(sp) = folders.first() {
            return mtime_of(sp);
        }
        mtime_of(py)
    }

    /// Test hook: fills the lab cache as if lab_packages had read these.
    #[cfg(test)]
    pub(crate) fn fill_lab_cache(&self, python: &str, mtime: SystemTime, packages: Value) {
        *self.lab_cache.lock() = Some(LabCache { python: python.to_string(), mtime, packages });
    }

    /// The environment for an agent's commands: login-looking variables dropped, the lab on PATH, models offline.
    /// Claude Code keeps its key from its own shell commands only when it is told to (§5.5 R).
    pub fn agent_env(&self) -> BTreeMap<String, String> {
        let mut env: BTreeMap<String, String> =
            self.env.iter().filter(|(k, v)| !agent_drops(k, v)).map(|(k, v)| (k.clone(), v.clone())).collect();
        env.remove("FACTORY_OWN_PLACE");
        env.insert("PATH".into(), [text(&self.agent_bin()), self.search_path()].join(":"));
        self.offline(&mut env);
        if CLAUDE_LOGIN_VARS.iter().any(|name| self.env.contains_key(*name)) {
            env.insert("CLAUDE_CODE_SUBPROCESS_ENV_SCRUB".into(), "1".into());
        }
        env
    }

    /// The environment for tests and rulers (§5.5 R): only the names an allow-list lists, the lab on PATH.
    pub fn test_env(&self) -> BTreeMap<String, String> {
        let mut env: BTreeMap<String, String> = self
            .env
            .iter()
            .filter(|(k, _)| {
                TEST_ENV_NAMES.contains(&k.as_str())
                    || TEST_ENV_PREFIXES.iter().any(|p| k.starts_with(p))
                    || TEST_ENV_SUFFIXES.iter().any(|s| k.ends_with(s))
            })
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        env.insert("PATH".into(), self.search_path());
        self.offline(&mut env);
        env
    }

    /// The offline settings, and a few threads' memory (MALLOC_ARENA_MAX) when nothing else set it.
    fn offline(&self, env: &mut BTreeMap<String, String>) {
        for (k, v) in OFFLINE_VARS {
            env.insert(k.to_string(), v.to_string());
        }
        env.entry("MALLOC_ARENA_MAX".into()).or_insert_with(|| "2".into());
    }

    /// The person's private files and folders (under the home folder) that exist here.
    pub fn secret_paths(&self) -> Vec<String> {
        SECRET_HOME_PATHS.iter().map(|p| self.home.join(p)).filter(|p| p.exists()).map(|p| text(&p)).collect()
    }

    /// Where a model's files live: models/<id with / as __>. Only the normal parts of the id count, so the folder stays
    /// inside models/ whatever the id says. find_model refuses such an id.
    pub fn model_folder(&self, model_id: &str) -> PathBuf {
        let parts: Vec<&str> = model_id.split('/').filter(|p| !matches!(*p, "" | "." | "..")).collect();
        self.models.join(parts.join("__"))
    }

    /// An order's model folder: its model_path when that is a folder, as the person typed it; else the model's own
    /// folder when it exists. An id that is empty, absolute, or has a "." or ".." part never names a folder.
    pub fn find_model(&self, form: &Value) -> Option<String> {
        if let Some(path) = form.get("model_path").filter(|v| factory_core::py::truthy(v)).and_then(Value::as_str) {
            if plain_path(Path::new(path)).is_dir() {
                return Some(path.to_string());
            }
        }
        let model = form.get("model").and_then(Value::as_str).filter(|m| valid_model_id(m))?;
        let own = self.model_folder(model);
        own.is_dir().then(|| text(&own))
    }

    /// True when bubblewrap and socat are found and a sandbox really starts, also inside another one: a test runs what
    /// a maker made that way (§5.5 Y). Checked once per bwrap path.
    pub fn sandbox_available(&self) -> bool {
        let (Some(bwrap), Some(_socat)) = (self.which("bwrap"), self.which("socat")) else { return false };
        if let Some(ok) = self.sandbox_cache.lock().get(&bwrap) {
            return *ok;
        }
        let mut argv = vec![bwrap.clone()];
        argv.extend(SANDBOX_START.iter().map(|s| s.to_string()));
        argv.push(bwrap.clone());
        argv.extend(SANDBOX_START.iter().map(|s| s.to_string()));
        argv.push("true".into());
        let ok = run_timed(&argv, SANDBOX_CALL).is_some_and(|r| r.success);
        self.sandbox_cache.lock().insert(bwrap, ok);
        ok
    }

    /// What this computer runs, to notice when it changes (DESIGN 7.4): each installed program's version number, and
    /// each installed process kit's real path (with its git commit when it has one). Never raises.
    ///
    /// Every program is asked with its own VERSION_ARGS, so none opens a window. Each call has the version timeout; one
    /// that is too slow or fails is left out.
    pub fn versions(&self) -> Value {
        let mut out = Map::new();
        for name in PROGRAMS {
            let Some(path) = self.which(name) else { continue };
            let mut argv = vec![path];
            argv.extend(version_args(name).iter().map(|a| a.to_string()));
            if let Some(found) = NUMBER.find(&run_text(&argv, self.version_call)) {
                out.insert(name.to_string(), json!(found.as_str()));
            }
        }
        for (name, path) in self.pdks() {
            if let Some(path) = path {
                out.insert(name.to_string(), json!(self.kit_version(&path)));
            }
        }
        Value::Object(out)
    }

    /// A process kit's real path, and its git commit when the kit is a git checkout.
    fn kit_version(&self, path: &str) -> String {
        let real = text(&realpath(Path::new(path)));
        let argv: Vec<String> = ["git", "-C", &real, "rev-parse", "HEAD"].iter().map(|s| s.to_string()).collect();
        let commit = run_text(&argv, self.version_call);
        let commit = commit.trim();
        if commit.len() == 40 && commit.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
            format!("{real} (git {commit})")
        } else {
            real
        }
    }

    /// What the prompts tell the agents about this machine.
    pub fn facts(&self) -> Value {
        let programs: Map<String, Value> = PROGRAMS.iter().map(|n| (n.to_string(), json!(self.which(n)))).collect();
        let pdks: Map<String, Value> = self.pdks().into_iter().map(|(k, v)| (k.to_string(), json!(v))).collect();
        json!({
            "python": self.lab_python(),
            "packages": self.lab_packages(),
            "programs": programs,
            "icarus_cells": self.icarus_cells(),
            "pdks": pdks,
            "cpus": std::thread::available_parallelism().ok().map(|n| n.get()),
            "memory_gb": memory_gb(),
            "sandbox": self.sandbox_available(),
        })
    }

    /// Is this machine ready for this order? Empty when the settings run no real agent. Never fails: the checks
    /// report a problem, they do not stop a run.
    pub fn preflight(&self, settings: &Settings, form: Option<&Value>) -> Vec<Value> {
        if !settings.live() {
            return Vec::new();
        }
        let mut items = Vec::new();
        let agents = [&settings.maker, &settings.checker].into_iter().chain(&settings.council);
        if agents.clone().any(|a| a.kind == "claude-code") {
            let claude = self.env.get("CLAUDE_CODE_BIN").filter(|c| !c.is_empty()).map_or("claude", String::as_str);
            items.push(item(
                "claude",
                self.which(claude).is_some(),
                "Claude Code",
                "The agents are Claude Code, which must be installed and logged in.",
                "Install Claude Code from https://claude.com/claude-code, then log in with `claude`.",
            ));
        }
        let sb_ok = self.sandbox_available();
        let sb_why = if settings.sandbox == "off" {
            "The sandbox is off, so agents' commands and the tests they wrote are not isolated."
        } else if sb_ok {
            "Agents' commands and tests run in a sandbox that cannot reach other folders or the network."
        } else {
            "The sandbox is missing, so agents' commands and the tests they wrote are not isolated."
        };
        items.push(item(
            "sandbox",
            sb_ok || settings.sandbox == "off",
            "Sandbox",
            sb_why,
            &format!("{SETUP} --sandbox (or: sudo apt install bubblewrap socat)"),
        ));
        let pk = self.lab_packages();
        let lab_ok = ["numpy", "scipy", "torch"].iter().all(|n| pk.get(*n).is_some_and(factory_core::py::truthy));
        items.push(item(
            "lab",
            lab_ok,
            "Lab Python",
            "The agents' scripts need numpy, scipy and torch in the lab Python.",
            &format!("{SETUP} --lab"),
        ));
        if let Some(form) = form {
            let model = form
                .get("model")
                .filter(|m| factory_core::py::truthy(m))
                .map_or("MODEL_ID".to_string(), factory_core::py::str_of);
            items.push(item(
                "model",
                self.find_model(form).is_some(),
                "Model files",
                "The model's files must be on this computer, because the order runs offline.",
                &format!("{SETUP} --model {model} (or give the model's folder when you place the order)"),
            ));
        }
        items.push(item(
            "spice",
            self.which("ngspice").is_some(),
            "ngspice",
            "ngspice runs the circuit simulations.",
            "sudo apt install ngspice",
        ));
        if sb_ok && settings.sandbox != "off" && self.which("ngspice").is_some() {
            items.push(item(
                "cc",
                which_in("cc", &self.path_var()).is_some(),
                "C compiler",
                "In the sandbox, ngspice needs a small helper that is built on this computer (assets/bin/tmpfile.c).",
                "sudo apt install gcc libc6-dev",
            ));
        }
        items.push(item(
            "layout",
            self.which("klayout").is_some(),
            "KLayout",
            "KLayout checks the chip layout design rules.",
            "sudo apt install klayout",
        ));
        let pdks = self.pdks();
        let kit_ok = [pdks.get("sky130A"), pdks.get("ihp-sg13g2")].into_iter().flatten().any(|p| p.is_some());
        items.push(item(
            "kit",
            kit_ok,
            "Process kit",
            "A process kit is the foundry's description of the chip technology. Without one, nothing can be laid out.",
            "Install the open IHP SG13G2 kit under ~/pdk/IHP-Open-PDK, or sky130A with volare.",
        ));
        items.push(item(
            "p5",
            settings.p5_ok(),
            "Checker from another family",
            "The checker must come from another model family than the maker, so a mistake is less likely to repeat.",
            "Pick a checker from a different model family than the maker in the settings.",
        ));
        items
    }

    /// Which programs, process kits and sandbox tools this machine has. A missing one is null.
    pub fn health(&self) -> Value {
        let claude = self.env.get("CLAUDE_CODE_BIN").filter(|c| !c.is_empty()).map_or("claude", String::as_str);
        let programs = json!({
            "ngspice": self.which("ngspice"),
            "klayout": self.which("klayout"),
            "magic": self.which("magic"),
            "netgen": self.which("netgen"),
            "yosys": self.which("yosys"),
            "openroad": self.which("openroad"),
            "iverilog": self.which("iverilog"),
            "claude": self.which(claude),
            "gemini": self.which("gemini"),
        });
        let pdks: Map<String, Value> = self.kit_paths().into_iter().map(|(k, v)| (k.to_string(), json!(v))).collect();
        json!({
            "programs": programs,
            "pdks": pdks,
            "sandbox": {
                "bwrap": self.which("bwrap"),
                "socat": self.which("socat"),
                "available": self.sandbox_available(),
            },
        })
    }

    /// The kits as health() finds them, each as the path it was found at. PDK_ROOT is listed only when it is set.
    fn kit_paths(&self) -> IndexMap<&'static str, Option<String>> {
        let pdk_root = self.env.get("PDK_ROOT").filter(|p| !p.is_empty());
        let sky = pdk_root
            .map(|root| pystr_path(root).join("sky130A"))
            .into_iter()
            .chain([self.home.join(".volare").join("sky130A")])
            .find(|p| p.is_dir());
        let ihp = self.home.join("pdk").join("IHP-Open-PDK").join("ihp-sg13g2");
        IndexMap::from([
            ("sky130A", sky.map(|p| text(&p))),
            ("ihp-sg13g2", ihp.is_dir().then(|| text(&ihp))),
            ("PDK_ROOT", pdk_root.cloned()),
        ])
    }

    /// PDK folders as health() finds them (not copied here). Each is the real folder: volare gives a link, and the
    /// agents' sandbox shows only what the link points to. PDK_ROOT is listed only when it is set.
    fn pdks(&self) -> IndexMap<&'static str, Option<String>> {
        self.kit_paths()
            .into_iter()
            .filter(|(name, path)| path.is_some() || *name != "PDK_ROOT")
            .map(|(name, path)| (name, path.map(|p| text(&realpath(Path::new(&p))))))
            .collect()
    }

    /// The PATH of this process's environment (not the search path): what shutil.which() looks in without a path.
    fn path_var(&self) -> String {
        let path = self.env.get("PATH").map_or("", String::as_str);
        if under_wsl() { without_windows(path) } else { path.to_string() }
    }

    /// The folders outside the system's own that a test and an agent's shell may read (§5.5 K, R), as existing absolute
    /// paths: the lab Python, the programs, the process kits, the unpacked tools and the order's model. Only what a
    /// hidden folder covers is listed: the rest is visible anyway. Never a hidden root, the home folder, or a folder
    /// that contains the home folder.
    pub fn test_needs(&self, form: Option<&Value>) -> Vec<String> {
        let py = self.lab_python();
        let py_path = Path::new(&py);
        let mut found: Vec<String> = Vec::new();
        if let Some(env) = py_path.parent().and_then(Path::parent) {
            if env.join("pyvenv.cfg").is_file() {
                found.push(text(env));
            }
        }
        found.extend(prefix_needs(&py, &file_name(py_path)));
        for name in PROGRAMS.iter().copied().chain(["bwrap"]) {
            if let Some(program) = self.which(name) {
                found.extend(prefix_needs(&program, name));
                found.extend(self.kit_tool_of(&program));
            }
        }
        found.push(text(&self.tools));
        found.extend(self.pdks().into_values().flatten());
        if let Some(model) = form.and_then(|f| self.find_model(f)) {
            found.push(model);
        }
        let home = realpath(&self.home);
        let hidden = self.hidden_roots();
        let mut out: Vec<String> = Vec::new();
        for raw in found {
            if !Path::new(&raw).exists() {
                continue;
            }
            let path = text(&plain_path(Path::new(&raw)));
            let real = text(&realpath(Path::new(&path)));
            if hidden.contains(&path) || hidden.contains(&real) || inside(&text(&home), &real) || !covered(&path, &hidden) {
                continue;
            }
            if !out.contains(&path) {
                out.push(path);
            }
        }
        // a folder that is shown whole already shows what lies under it
        out.iter().filter(|p| !out.iter().any(|q| q != *p && inside(p, q))).cloned().collect()
    }

    /// The real private roots, and the home folder and /tmp: what a test cannot see unless it is shown again.
    fn hidden_roots(&self) -> Vec<String> {
        let mut roots = real_private_roots();
        roots.push(text(&realpath(&self.home)));
        roots.push("/tmp".into());
        roots
    }

    /// The bubblewrap prefix that runs one test (DESIGN.md §5.5 R). The test sees an allow-list: the system's own
    /// folders read-only, an empty /tmp, no private folders, no network, its own processes, and only `root` writable.
    /// needs: folders shown read-only again (test_needs). hide: folders and files kept out of sight. shown:
    /// {folder in root: folder it shows, read-only}, which may lie in a hidden place. Later mounts cover earlier.
    pub fn jail(&self, root: &Path, hide: &[PathBuf], shown: &IndexMap<String, PathBuf>, needs: &[String]) -> Vec<String> {
        let root = realpath(root);
        let mut argv = self.bwrap_base();
        let roots = real_private_roots();
        for folder in &roots {
            argv.extend(["--tmpfs".into(), folder.clone()]);
        }
        let home = realpath(&self.home);
        if home.is_dir() && !roots.iter().any(|r| inside(&text(&home), r)) {
            argv.extend(["--tmpfs".into(), text(&home)]);
        }
        for raw in needs {
            if Path::new(raw).exists() {
                for path in spellings(Path::new(raw)) {
                    argv.extend(["--ro-bind".into(), path.clone(), path]);
                }
            }
        }
        for raw in hide {
            let path = text(&realpath(raw));
            if Path::new(&path).is_dir() {
                argv.extend(["--tmpfs".into(), path]);
            } else if Path::new(&path).exists() {
                argv.extend(["--ro-bind".into(), "/dev/null".into(), path]);
            }
        }
        argv.extend(["--bind".into(), text(&root), text(&root)]);
        for (inside_name, source) in shown {
            argv.extend(["--ro-bind".into(), text(&realpath(source)), text(&root.join(inside_name))]);
        }
        argv.extend(["--setenv".into(), "HOME".into(), "/tmp".into(), "--chdir".into(), text(&root)]);
        argv
    }

    /// The bubblewrap prefix that runs a program a maker made, inside a test's jail (DESIGN.md §5.5 Y). Everything
    /// under root is hidden, and the names in `shown` that exist in root are shown read-only (outputs, inputs, tools,
    /// result.json, made.py). Nothing is writable: the caller adds the one folder that may be written, with a bind
    /// and a chdir. No test file, no sealed item and no process of the outer jail.
    pub fn inner_jail(&self, root: &Path, shown: &[String]) -> Vec<String> {
        let root = realpath(root);
        let mut argv = self.bwrap_base();
        for folder in [&self.lab, &self.tools, &self.models] {
            for path in spellings(folder) {
                // this repo lies in /tmp: show again what the outer jail shows
                if inside(&path, "/tmp") {
                    argv.extend(["--ro-bind-try".into(), path.clone(), path]);
                }
            }
        }
        argv.extend(["--tmpfs".into(), text(&root)]);
        for name in shown {
            let path = text(&root.join(name));
            if Path::new(&path).exists() {
                argv.extend(["--ro-bind".into(), path.clone(), path]);
            }
        }
        argv
    }

    /// The start of every bubblewrap prefix: a new process, network, process ids and IPC, the system read-only, an
    /// empty /tmp.
    fn bwrap_base(&self) -> Vec<String> {
        let bwrap = self.which("bwrap").unwrap_or_else(|| "bwrap".into());
        [
            bwrap.as_str(),
            "--die-with-parent",
            "--unshare-net",
            "--unshare-pid",
            "--unshare-ipc",
            "--ro-bind",
            "/",
            "/",
            "--dev",
            "/dev",
            "--proc",
            "/proc",
            "--tmpfs",
            "/tmp",
        ]
        .map(String::from)
        .to_vec()
    }
}

/// The environment as text. A variable whose name or value is not UTF-8 is left out.
fn utf8_env(vars: impl Iterator<Item = (OsString, OsString)>) -> BTreeMap<String, String> {
    vars.filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?))).collect()
}

/// A model id names a folder inside models/: not empty, not absolute, and no part is "." or "..".
fn valid_model_id(id: &str) -> bool {
    !id.is_empty() && !id.starts_with('/') && id.split('/').all(|p| !p.is_empty() && p != "." && p != "..")
}

/// The text of a path, as the factory writes it (lossy for a name that is not UTF-8).
fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// str(Path(x)): the same path without "." parts or a trailing slash.
fn pystr_path(raw: &str) -> PathBuf {
    Path::new(raw).components().filter(|c| !matches!(c, Component::CurDir)).collect()
}

fn file_name(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

fn mtime_of(path: &Path) -> SystemTime {
    fs::metadata(path).and_then(|m| m.modified()).unwrap_or(UNIX_EPOCH)
}

/// The arguments that make a program print its version and stop.
fn version_args(name: &str) -> &'static [&'static str] {
    VERSION_ARGS.iter().find(|(n, _)| *n == name).map_or(&[], |(_, args)| *args)
}

/// True for a Linux that runs inside Windows (WSL).
pub fn under_wsl() -> bool {
    static WSL: OnceLock<bool> = OnceLock::new();
    *WSL.get_or_init(|| fs::read_to_string("/proc/sys/kernel/osrelease").is_ok_and(|r| r.to_lowercase().contains("microsoft")))
}

/// A PATH without the folders of Windows' drives (/mnt/c/...), which WSL adds. A Windows program can't run in the sandbox or
/// under a memory limit, and looking through those folders takes a second for every missing program.
fn without_windows(path: &str) -> String {
    let windows = |dir: &str| {
        dir.strip_prefix("/mnt/").and_then(|rest| rest.split('/').next()).is_some_and(|d| d.len() == 1 && d.as_bytes()[0].is_ascii_alphabetic())
    };
    path.split(':').filter(|dir| !windows(dir)).collect::<Vec<_>>().join(":")
}

/// Where a program is: a name with a slash is checked as it is, a plain name is looked for in each folder of `search_path`.
fn which_in(name: &str, search_path: &str) -> Option<String> {
    if name.contains('/') {
        return is_executable(Path::new(name)).then(|| name.to_string());
    }
    search_path
        .split(':')
        .filter(|dir| !dir.is_empty())
        .map(|dir| Path::new(dir).join(name))
        .find(|p| is_executable(p))
        .map(|p| text(&p))
}

fn is_executable(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// The memory of this computer in GB (1024 cubed bytes), one decimal. None when it cannot be read.
fn memory_gb() -> Option<f64> {
    let meminfo = fs::read_to_string("/proc/meminfo").ok()?;
    let line = meminfo.lines().find(|l| l.starts_with("MemTotal:"))?;
    let kb: f64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(factory_core::py::round_to(kb / (1024.0 * 1024.0), 1))
}

/// True when an agent's command must not get this variable. A proxy may hold a login: it is kept.
fn agent_drops(name: &str, value: &str) -> bool {
    let lower = name.to_lowercase();
    if !KEEP_PREFIXES.iter().any(|p| name.starts_with(p)) && SECRET_NAME.is_match(name) {
        return true;
    }
    if lower.contains("access_key") || lower.contains("accesskey") || lower.contains("passphrase") {
        return true;
    }
    if AGENT_DROP_NAMES.contains(&name) {
        return true;
    }
    !lower.ends_with("_proxy") && URL_LOGIN.is_match(value)
}

/// A path as given and, when it goes through a link, its real path too.
fn spellings(raw: &Path) -> Vec<String> {
    let path = plain_path(raw);
    let mut out = vec![text(&path)];
    let real = text(&realpath(&path));
    if !out.contains(&real) {
        out.push(real);
    }
    out
}

/// True when path is folder or lies under it.
fn inside(path: &str, folder: &str) -> bool {
    path == folder || path.starts_with(&format!("{}/", folder.trim_end_matches('/')))
}

/// The PRIVATE_ROOTS that are real folders here. A link is not hidden: what it points to is, if it is private.
fn real_private_roots() -> Vec<String> {
    PRIVATE_ROOTS
        .iter()
        .filter(|r| Path::new(r).is_dir() && !Path::new(r).is_symlink())
        .map(|r| r.to_string())
        .collect()
}

/// True when a hidden folder covers the path, so showing it again changes what a test sees.
fn covered(path: &str, hidden: &[String]) -> bool {
    let real = text(&realpath(Path::new(path)));
    [path, real.as_str()].iter().any(|p| hidden.iter().any(|root| inside(p, root)))
}

/// The folders a program needs from its own prefix (the folder above bin): bin, lib, lib64, libexec and share/<name>.
/// Its path and its real path both count. Not the prefix itself: a home folder like ~/.local is never shown.
fn prefix_needs(program: &str, name: &str) -> Vec<String> {
    let mut found: Vec<PathBuf> = Vec::new();
    for spelling in spellings(Path::new(program)) {
        let path = PathBuf::from(&spelling);
        let Some(prefix) = path.parent().and_then(Path::parent) else { continue };
        for sub in ["bin", "lib", "lib64", "libexec"] {
            found.push(prefix.join(sub));
        }
        let mut shares = vec![name.to_string(), file_name(&path)];
        shares.dedup();
        for share in shares {
            found.push(prefix.join("share").join(share));
        }
    }
    found.into_iter().filter(|p| p.is_dir()).map(|p| text(&p)).collect()
}

/// What a program's output was, as far as a caller needs it.
struct Ran {
    success: bool,
    stdout: String,
    stderr: String,
}

/// Runs a program with no shell, in a process group of its own, and reads what it prints as it goes. The whole run has
/// one time limit: when the program has not ended, or a program or a child of it still holds its output open, when the
/// limit passes, the group is killed and the result is None, as Python left such a program out. A child that called
/// setsid is not in the group, so only the program itself is stopped then.
fn run_timed(argv: &[String], timeout: Duration) -> Option<Ran> {
    let (program, args) = argv.split_first()?;
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .ok()?;
    let deadline = Instant::now() + timeout;
    let (tx, rx) = mpsc::channel();
    let mut wanted = 0;
    if let Some(pipe) = child.stdout.take() {
        read_pipe(pipe, 0, tx.clone());
        wanted += 1;
    }
    if let Some(pipe) = child.stderr.take() {
        read_pipe(pipe, 1, tx.clone());
        wanted += 1;
    }
    drop(tx);
    let mut texts: [String; 2] = Default::default();
    let mut got = 0;
    let mut status = None;
    loop {
        if status.is_none() {
            match child.try_wait() {
                Ok(done) => status = done,
                Err(_) => {
                    stop(&mut child);
                    return None;
                }
            }
        }
        if let (Some(status), true) = (status, got == wanted) {
            let [stdout, stderr] = texts;
            return Some(Ran { success: status.success(), stdout, stderr });
        }
        if Instant::now() >= deadline {
            stop(&mut child);
            return None;
        }
        match rx.recv_timeout(Duration::from_millis(5)) {
            Ok((index, text)) => {
                texts[index] = text;
                got += 1;
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => thread::sleep(Duration::from_millis(5)),
        }
    }
}

/// Reads a pipe to its end on a thread of its own, and sends what it read with its index. A thread whose pipe is held
/// open by a child that outlives the run is left to end with that child: nobody waits for it.
fn read_pipe<R: Read + Send + 'static>(mut pipe: R, index: usize, tx: mpsc::Sender<(usize, String)>) {
    thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = pipe.read_to_end(&mut buf);
        let _ = tx.send((index, String::from_utf8_lossy(&buf).into_owned()));
    });
}

/// Kills the program's group and takes the program away.
fn stop(child: &mut Child) {
    kill_group(child);
    let _ = child.wait();
}

/// Stops the program and everything it started (they share its process group).
fn kill_group(child: &std::process::Child) {
    if let Ok(pid) = libc::pid_t::try_from(child.id()) {
        // SAFETY: killpg sends a signal to a process group; the group is the one this child made (process_group(0)).
        unsafe {
            libc::killpg(pid, libc::SIGKILL);
        }
    }
}

/// The text a program prints (stdout then stderr), or "" when it cannot run or does not finish in time.
fn run_text(argv: &[String], timeout: Duration) -> String {
    run_timed(argv, timeout).map(|r| r.stdout + &r.stderr).unwrap_or_default()
}

fn item(id: &str, ok: bool, name: &str, why: &str, fix: &str) -> Value {
    json!({"id": id, "ok": ok, "name": name, "why": why, "fix": fix})
}

#[cfg(test)]
#[path = "machine_tests.rs"]
mod tests;
