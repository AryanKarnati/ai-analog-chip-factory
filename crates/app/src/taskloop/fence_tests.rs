use super::*;
use crate::taskloop::testkit::*;
use std::fs;
use std::sync::Arc;

const TASK: &str = "trace-ops";
const SEALER: &str = "seal-tests";
const OTHER: &str = "define-evals";

/// The text of a folder path as a deny entry writes it.
fn deny_text(path: &Path) -> String {
    path.display().to_string()
}

#[test]
fn test_checker_deny_denies_the_other_tasks_checker_folders() {
    let env = env();
    let oid = new_order(&env);
    let tl = loop_for(&env, &Arc::new(Scripted::new(&env)));
    let job = job_for(&tl, &oid, TASK);
    let checker = env.runs.join(&oid).join("checker");
    let own = checker.join(TASK).join("try-2-aaaaaa");
    let earlier = checker.join(TASK).join("try-1-bbbbbb");
    let other = checker.join(OTHER);
    for folder in [&own, &earlier, &other] {
        fs::create_dir_all(folder).unwrap();
    }
    let deny = ok(tl.checker_deny(&job, &own));

    assert!(deny.contains(&deny_text(&other)), "the other task's checker folder is denied");
    assert!(deny.contains(&deny_text(&earlier)), "the task's earlier try is denied");
    assert!(!deny.contains(&deny_text(&own)), "a checker may read its own folder");
    let db = deny_text(&env.runs.join(DB_FILE));
    assert!(deny.contains(&db) && deny.contains(&format!("{db}-wal")) && deny.contains(&format!("{db}-shm")));
}

#[test]
fn test_off_limits_denies_the_work_folders_of_the_tasks_that_seal_items() {
    let env = env();
    let oid = new_order(&env);
    let other_order = env.runs.join("order-other");
    fs::create_dir_all(&other_order).unwrap();
    let tl = loop_for(&env, &Arc::new(Scripted::new(&env)));
    let job = job_for(&tl, &oid, TASK);
    let deny = ok(tl.off_limits(&job));

    let sealer = env.runs.join(&oid).join("tasks").join(SEALER);
    assert!(deny.contains(&deny_text(&sealer)), "the work folder of the task that seals items is denied");
    assert!(deny.contains(&deny_text(&other_order)), "another order's folder is denied");
    assert!(!deny.contains(&deny_text(&env.runs.join(&oid).join("tasks").join(TASK))), "a task may read its own folder");
    assert!(!deny.contains(&deny_text(&env.runs.join(&oid).join("tasks").join(OTHER))), "a task that seals nothing is not denied");

    let sealing = ok(tl.off_limits(&job_for(&tl, &oid, SEALER)));
    assert!(!sealing.contains(&deny_text(&sealer)), "the sealing task may read its own folder");
}

#[test]
fn test_a_folder_that_cannot_be_read_is_an_error_and_a_missing_one_is_empty() {
    let env = env();
    let file = env.runs.join("a-file");
    fs::write(&file, "not a folder").unwrap();
    assert!(subentries(&file).is_err(), "a file is not a folder that can be listed");
    assert!(folders_named(&file, "try-").unwrap().is_empty(), "glob finds nothing in a file");
    let missing = env.runs.join("no-such-folder");
    assert!(subentries(&missing).unwrap().is_empty());
    assert!(subfolders(&missing).unwrap().is_empty());
}

#[test]
fn test_a_transcript_that_runs_a_command_for_a_person_is_a_breach() {
    let env = env();
    let oid = new_order(&env);
    let tl = loop_for(&env, &Arc::new(Scripted::new(&env)));
    let job = job_for(&tl, &oid, TASK);
    let folder = env.runs.join("try-1");
    fs::create_dir_all(&folder).unwrap();
    for (command, breach) in [("./run.sh sign order-1 --person ana", true), ("./run.sh change order-1 budget_usd=5", true),
                              ("./run.sh foundry order-1 --accepted", true), ("./run.sh order --name x", false),
                              ("./run.sh run order-1", false), ("./run.sh status order-1", false)] {
        fs::write(folder.join("transcript.txt"), format!("$ {command}\n")).unwrap();
        assert_eq!(ok(tl.p8_hit(&job, &folder)), breach, "{command}");
    }
}
