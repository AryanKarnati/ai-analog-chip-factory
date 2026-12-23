//! Tests for the outside adapters (foundry.rs).

use super::*;
use factory_core::util::{repo_root, sha256_hex};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};

/// The Python of this computer, by its absolute path, so a machine with an empty PATH still finds it.
fn python3() -> String {
    let path = std::env::var("PATH").unwrap_or_default();
    path.split(':')
        .map(|dir| Path::new(dir).join("python3"))
        .find(|p| p.is_file())
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| "/usr/bin/python3".into())
}

fn machine_at(root: &Path, path_var: &str) -> Arc<Machine> {
    let mut env = BTreeMap::new();
    env.insert("PATH".to_string(), path_var.to_string());
    env.insert("FACTORY_PYTHON".to_string(), python3());
    Arc::new(Machine::new(root, root, env))
}

fn machine() -> Arc<Machine> {
    machine_at(repo_root(), &std::env::var("PATH").unwrap_or_default())
}

fn klayout_here() -> bool {
    machine().which("klayout").is_some()
}

fn sha(data: &[u8]) -> String {
    sha256_hex(data)
}

fn make_bundle(folder: &Path, files: &[(&str, &[u8])]) -> PathBuf {
    fs::create_dir_all(folder).expect("the folder");
    let mut manifest = Map::new();
    for (rel, data) in files {
        let p = folder.join(rel);
        fs::create_dir_all(p.parent().unwrap_or(folder)).expect("the folder");
        fs::write(&p, data).expect("the file");
        manifest.insert(rel.to_string(), json!(sha(data)));
    }
    fs::write(
        folder.join("manifest.json"),
        serde_json::to_string_pretty(&manifest).unwrap_or_default(),
    )
    .expect("the manifest");
    folder.to_path_buf()
}

fn write_gds(path: &Path) -> PathBuf {
    let script = path.with_extension("make.py");
    let text = format!(
        "import pya\n\
         lay = pya.Layout()\n\
         top = lay.create_cell('TOP')\n\
         li = lay.insert_layer(pya.LayerInfo(1, 0))\n\
         top.shapes(li).insert(pya.Box(0, 0, 500, 10000))\n\
         lay.write('{}')\n",
        path.display()
    );
    fs::write(&script, text).expect("the script");
    let out = Command::new("klayout")
        .args(["-b", "-r"])
        .arg(&script)
        .output()
        .expect("klayout runs");
    assert!(
        out.status.success() && path.exists(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    path.to_path_buf()
}

/// minimal valid GDSII stream: HEADER then ENDLIB (no cells, so only the stream check can pass)
const MINIMAL_GDS: &[u8] = b"\x00\x06\x00\x02\x00\x07\x00\x04\x04\x00";

fn dryrun(sim: Option<Value>, seed: i64) -> Box<dyn Foundry> {
    make_foundry("dryrun", sim.as_ref(), seed, &machine()).expect("the dry run")
}

fn local() -> Box<dyn Foundry> {
    make_foundry("local-precheck", None, 2026, &machine()).expect("the local precheck")
}

#[test]
fn test_dryrun_is_deterministic() {
    let dir = tempfile::tempdir().unwrap();
    let bundle = make_bundle(&dir.path().join("bundle"), &[("chip.txt", b"chip")]);
    let f1 = dryrun(Some(json!({"fail": {"outside": 0.5}})), 11);
    let f2 = dryrun(Some(json!({"fail": {"outside": 0.5}})), 11);
    let orders: Vec<String> = (0..40).map(|i| format!("order-{i}")).collect();
    let first: Vec<String> = orders.iter().map(|o| f1.submit(o, &bundle, 1).unwrap().status).collect();
    let second: Vec<String> = orders.iter().map(|o| f2.submit(o, &bundle, 1).unwrap().status).collect();
    assert_eq!(first, second);
    let kinds: BTreeSet<&str> = first.iter().map(String::as_str).collect();
    assert_eq!(kinds, BTreeSet::from(["accepted", "rejected"])); // p = 0.5 over 40 orders gives both outcomes
    let pos = first.iter().position(|s| s == "rejected").expect("one rejection");
    let result = f1.submit(&orders[pos], &bundle, 1).unwrap();
    assert!(result.report.starts_with("The foundry's precheck found"));
}

#[test]
fn test_dryrun_second_attempt_is_accepted() {
    let dir = tempfile::tempdir().unwrap();
    let bundle = make_bundle(&dir.path().join("bundle"), &[("chip.txt", b"chip")]);
    let always_reject = dryrun(Some(json!({"fail": {"outside": 1.0}})), 2026);
    assert_eq!(always_reject.submit("order-1", &bundle, 1).unwrap().status, "rejected");
    assert_eq!(always_reject.submit("order-1", &bundle, 2).unwrap().status, "accepted");
}

#[test]
fn test_dryrun_never_rejects_when_probability_is_zero() {
    let dir = tempfile::tempdir().unwrap();
    let bundle = make_bundle(&dir.path().join("bundle"), &[("chip.txt", b"chip")]);
    let never = dryrun(Some(json!({"fail": {"outside": 0.0}})), 2026);
    for i in 0..20 {
        assert_eq!(never.submit(&format!("order-{i}"), &bundle, 1).unwrap().status, "accepted");
    }
}

#[test]
fn test_dryrun_rejects_a_checksum_mismatch() {
    let dir = tempfile::tempdir().unwrap();
    let bundle = make_bundle(&dir.path().join("bundle"), &[("chip.txt", b"chip"), ("more/x.txt", b"x")]);
    fs::write(bundle.join("more").join("x.txt"), b"tampered").unwrap();
    let result = dryrun(Some(json!({"fail": {"outside": 0.0}})), 2026)
        .submit("order-1", &bundle, 1)
        .unwrap();
    assert_eq!(result.status, "rejected");
    assert!(result.report.contains("more/x.txt"));
}

#[test]
fn test_dryrun_rejects_a_missing_manifest() {
    let dir = tempfile::tempdir().unwrap();
    let bundle = dir.path().join("empty");
    fs::create_dir_all(&bundle).unwrap();
    let result = dryrun(None, 2026).submit("order-1", &bundle, 1).unwrap();
    assert_eq!(result.status, "rejected");
    assert!(result.report.contains("manifest.json"));
}

#[test]
fn test_local_precheck_accepts_a_valid_gds() {
    if !klayout_here() {
        eprintln!("skipped: klayout is not installed");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let bundle = dir.path().join("bundle");
    fs::create_dir_all(&bundle).unwrap();
    // build outside the bundle: write_gds leaves its generator script beside the file
    let src = dir.path().join("src");
    fs::create_dir_all(&src).unwrap();
    let gds = write_gds(&src.join("chip.gds"));
    fs::copy(&gds, bundle.join("chip.gds")).unwrap();
    let data = fs::read(bundle.join("chip.gds")).unwrap();
    fs::write(bundle.join("manifest.json"), json!({"chip.gds": sha(&data)}).to_string()).unwrap();
    let result = local().submit("order-1", &bundle, 1).unwrap();
    assert_eq!(result.status, "accepted", "{}", result.report);
}

#[test]
fn test_local_precheck_rejects_a_broken_gds() {
    if !klayout_here() {
        eprintln!("skipped: klayout is not installed");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let bundle = make_bundle(&dir.path().join("bundle"), &[("chip.gds", b"this is not GDSII")]);
    let result = local().submit("order-1", &bundle, 1).unwrap();
    assert_eq!(result.status, "rejected");
    assert!(result.report.contains("chip.gds"));
}

#[test]
fn test_manual_is_pending() {
    let dir = tempfile::tempdir().unwrap();
    let result = make_foundry("manual", None, 2026, &machine())
        .unwrap()
        .submit("order-1", dir.path(), 1)
        .unwrap();
    assert_eq!(
        result,
        FoundryAnswer {
            status: "pending".into(),
            report: "The bundle is ready to upload. Record the foundry's answer when it arrives.".into(),
        }
    );
}

#[test]
fn test_names_and_unknown_adapter() {
    assert_eq!(dryrun(None, 2026).name(), "dryrun");
    assert_eq!(local().name(), "local-precheck");
    assert_eq!(make_foundry("manual", None, 2026, &machine()).unwrap().name(), "manual");
    assert!(matches!(make_foundry("nope", None, 2026, &machine()), Err(Error::Invalid(_))));
}

#[test]
fn test_local_precheck_rejects_a_bundle_without_gds() {
    let dir = tempfile::tempdir().unwrap();
    let bundle = make_bundle(&dir.path().join("bundle"), &[("notes.txt", b"no layout here")]);
    let result = local().submit("order-1", &bundle, 1).unwrap();
    assert_eq!(
        result,
        FoundryAnswer {
            status: "rejected".into(),
            report: "The bundle has no GDSII file.".into()
        }
    );
}

#[test]
fn test_local_precheck_rejects_a_dotdot_manifest_key() {
    let dir = tempfile::tempdir().unwrap();
    let bundle = make_bundle(&dir.path().join("bundle"), &[("chip.gds", MINIMAL_GDS)]);
    let outside = dir.path().join("secret.txt");
    fs::write(&outside, b"outside the bundle").unwrap();
    let mut manifest: Map<String, Value> =
        serde_json::from_str(&fs::read_to_string(bundle.join("manifest.json")).unwrap()).unwrap();
    manifest.insert("../secret.txt".into(), json!(sha(b"outside the bundle")));
    fs::write(bundle.join("manifest.json"), Value::Object(manifest).to_string()).unwrap();
    let result = local().submit("order-1", &bundle, 1).unwrap();
    assert_eq!(result.status, "rejected");
    assert!(result.report.contains("../secret.txt contains '..'"), "{}", result.report);
}

#[test]
fn test_local_precheck_rejects_an_absolute_manifest_key() {
    let dir = tempfile::tempdir().unwrap();
    let bundle = make_bundle(&dir.path().join("bundle"), &[("chip.gds", MINIMAL_GDS)]);
    let mut manifest: Map<String, Value> =
        serde_json::from_str(&fs::read_to_string(bundle.join("manifest.json")).unwrap()).unwrap();
    manifest.insert("/etc/hostname".into(), json!(sha(b"x")));
    fs::write(bundle.join("manifest.json"), Value::Object(manifest).to_string()).unwrap();
    let result = local().submit("order-1", &bundle, 1).unwrap();
    assert_eq!(result.status, "rejected");
    assert!(
        result.report.contains("/etc/hostname is an absolute path"),
        "{}",
        result.report
    );
}

#[test]
fn test_local_precheck_rejects_an_unlisted_extra_file() {
    let dir = tempfile::tempdir().unwrap();
    let bundle = make_bundle(&dir.path().join("bundle"), &[("chip.gds", MINIMAL_GDS)]);
    fs::write(bundle.join("extra.txt"), "not in the manifest").unwrap();
    let result = local().submit("order-1", &bundle, 1).unwrap();
    assert_eq!(result.status, "rejected");
    assert!(
        result
            .report
            .contains("extra.txt is in the bundle but not listed in the manifest"),
        "{}",
        result.report
    );
}

#[test]
fn test_manifest_and_signature_may_be_unlisted() {
    let dir = tempfile::tempdir().unwrap();
    let bundle = make_bundle(&dir.path().join("bundle"), &[("chip.gds", MINIMAL_GDS)]);
    fs::write(bundle.join("signature.json"), "{}").unwrap();
    assert!(manifest_findings(&bundle).is_empty());
}

#[test]
fn test_local_precheck_reports_skipped_checks() {
    // no klayout on PATH: the top-cell check is skipped and the report must say so
    let dir = tempfile::tempdir().unwrap();
    let empty = dir.path().join("empty");
    fs::create_dir_all(&empty).unwrap();
    let bundle = make_bundle(&dir.path().join("bundle"), &[("chip.gds", MINIMAL_GDS)]);
    let foundry = LocalPrecheckFoundry {
        machine: machine_at(repo_root(), &empty.to_string_lossy()),
        timeout: PRECHECK_TIMEOUT,
    };
    let result = foundry.submit("order-1", &bundle, 1).unwrap();
    assert_eq!(result.status, "accepted", "{}", result.report);
    assert!(result.report.contains("some checks were skipped"), "{}", result.report);
    assert!(result.report.contains("top cell"), "{}", result.report);
    assert!(!result.report.contains("passed every file"), "{}", result.report);
}

#[test]
fn test_local_precheck_timeout_is_a_rejection() {
    // a precheck script that never ends: the time limit stops it and its process group
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root");
    fs::create_dir_all(root.join("assets").join("tools")).unwrap();
    fs::write(root.join(PRECHECK_SCRIPT), "import time\ntime.sleep(60)\n").unwrap();
    let bundle = make_bundle(&dir.path().join("bundle"), &[("chip.gds", MINIMAL_GDS)]);
    let foundry = LocalPrecheckFoundry {
        machine: machine_at(&root, &std::env::var("PATH").unwrap_or_default()),
        timeout: Duration::from_secs(1),
    };
    let result = foundry.submit("order-1", &bundle, 1).unwrap();
    assert_eq!(result.status, "rejected");
    assert!(
        result.report.contains("chip.gds: the precheck timed out"),
        "{}",
        result.report
    );
}
