//! The maker's prompt (DESIGN.md §6.2, §5.5): what one maker is told to make, and how.
use super::MakerPrompt;
use super::parts::*;
use serde_json::Value;

pub fn maker_prompt(p: &MakerPrompt) -> String {
    let bp = blueprint(p.blueprint_raw);
    let mut parts: Vec<String> = vec![
        "You are a maker loop in the Analog Chip Factory. The factory turns a trained model into a chip, one task at a time, \
         and it ends at GDSII files the foundry accepts. You make this one task."
            .to_string(),
        String::new(),
        order_lines(p.order).join("\n"),
        String::new(),
        task_card(p.task, bp).join("\n"),
        String::new(),
        inputs_lines(p.task, p.info).join("\n"),
    ];
    if let Some(machine) = p.machine {
        parts.push(String::new());
        parts.push(machine_lines(machine).join("\n"));
    }
    if p.web {
        parts.push(String::new());
        parts.push(web_lines().join("\n"));
    }
    push_block(&mut parts, limit_lines(p.minutes, p.budget_usd));
    parts.push(String::new());
    parts.push(folder_lines(p.task.reads_from("orders")).join("\n"));
    parts.push(String::new());
    parts.push(writes_lines(p.task).join("\n"));
    push_block(&mut parts, tools_lines(p.task, p.tools_index, true));
    if !p.cases.is_empty() {
        parts.push(String::new());
        parts.push("EARLIER TRIES BROKE ON THESE CASES (each is also an open test in tests/open/; make them pass):".to_string());
        parts.extend(numbered(p.cases));
    }
    if !p.stopped.is_empty() {
        parts.push(String::new());
        parts.push("WHAT STOPPED EARLIER TRIES (no test comes from these):".to_string());
        parts.extend(p.stopped.iter().map(|text| format!("- {text}")));
    }
    if let Some(ended) = p.earlier {
        parts.push(String::new());
        parts.push("YOUR LAST TRY IS IN earlier/".to_string());
        parts.push(format!(
            "earlier/outputs/ is what it left, and earlier/answer.json is its answer, when it gave one. It ended like this: \
             {ended}"
        ));
        parts.push(
            "Start from it: copy what is right into outputs/ and repair what broke, instead of making everything anew. Look \
             for the same kind of fault in the rest of it too. Leave behind what was wrong as a whole."
                .to_string(),
        );
    }
    let steer = APPROACHES[p.approach % APPROACHES.len()];
    let others = match (p.approaches > 1, p.in_turn) {
        (false, _) => "",
        (true, true) => {
            " The approaches are made one after another, each in its own folder: the next one is made only when this one \
             does not pass its test."
        }
        (true, false) => " Other approaches are made at the same time, each in its own folder, and none of them can see yours.",
    };
    parts.push(String::new());
    parts.push("APPROACH".to_string());
    parts.push(format!("You are approach {} of {}.{others}", p.approach + 1, p.approaches));
    parts.push(format!("Your steer: {steer}"));
    if let Some(hint) = p.approach_hint.filter(|h| !h.is_empty()) {
        parts.push(format!("The council asked for: {hint}"));
    }
    if !p.decisions.is_empty() {
        parts.push(String::new());
        parts.push(decision_lines(p.decisions).join("\n"));
        parts.push("Finish your result on these decisions.".to_string());
    }
    if let Some(rerun) = p.rerun {
        parts.push(String::new());
        parts.push(rerun_lines(rerun, true).join("\n"));
    }
    if !p.open_description.is_empty() {
        parts.push(String::new());
        parts.push(format!("THE OPEN TEST CHECKS: {}", p.open_description));
    }
    if !p.asked.is_empty() {
        parts.push(String::new());
        parts.push("YOU ASKED FOR THESE BEFORE:".to_string());
        parts.extend(p.asked.iter().map(|line| format!("- {line}")));
    }
    let other_tasks: Vec<String> = p
        .tasks
        .iter()
        .filter(|t| (t.kind == "make" || t.kind == "lab") && t.id != p.task.id)
        .map(|t| format!("{} ({})", t.id, t.name))
        .collect();
    if !other_tasks.is_empty() {
        parts.push(String::new());
        parts.push(format!(
            "THE ORDER'S OTHER TASKS, for \"made_by\" in a request: {}.",
            other_tasks.join("; ")
        ));
    }
    parts.push(String::new());
    parts.extend(maker_rules(p, bp));
    if p.task.has_tool(SEAL_TOOL) {
        parts.push(
            "- This task seals test items. Write them all to one JSON list under outputs/ and hand it over under \"seal\" \
                    as {file, hidden_share}. Do not split them yourself and do not list that file under artifacts: when the \
                    task posts, the factory draws a secret seed, seals the hidden part away and posts the open part."
                .to_string(),
        );
    }
    parts.push(String::new());
    parts.push(ANSWER_LAST.to_string());
    parts.join("\n")
}

/// The RULES of a maker, in order. The last rule about a tool depends on the lab task that was asked for one.
pub(super) fn maker_rules(p: &MakerPrompt, bp: &Value) -> Vec<String> {
    let mut rules: Vec<String> = [
        "RULES",
        "- Work only in this folder.",
        "- Never look for the hidden test.",
        "- Never edit tests/ or tools/ files: they are rulers. Put outputs under outputs/.",
        "- The test gets outputs/ as you leave it, your answer, inputs/ and tools/, and nothing else of your folder. It runs \
         your scripts from a folder that holds just these, without a network. So write paths such as inputs/order.json and \
         outputs/plan.py, and no links that lead out of outputs/.",
        "- Before you answer, write your draft answer to result.json and run `python tests/open/made.py`.",
        "- Checkers will go through everything you claim. Claim what the task asks for and what you can back, and no more.",
        "- List every number you post with its rung. Report each number at the rung that was really reached, never higher.",
        "- A number that measures an earlier estimate again names it in \"checks\", as \"<task>/<name>\". It has to \
         be the same quantity, counted the same way: when it stands on a higher rung and falls outside the band of that \
         estimate, the task that made the estimate runs again.",
        "- Give an estimate that later tasks will measure a \"band\": the lowest and the highest value your result can bear.",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    if p.task.reads_from("library") {
        rules.push(
            "- Look in inputs/library.json before you design a block. A block there is proven at its own rung and nothing \
             higher. A block with \"from\" comes from an earlier order: use it only when it was proven in your process."
                .to_string(),
        );
    }
    if p.task.id == "cost-schedule" {
        let stage_ids = arr(bp.get("stages"))
            .iter()
            .map(|s| text_or(s.get("id"), "None"))
            .collect::<Vec<_>>()
            .join(", ");
        rules.push(format!(
            "- Post each stage's spend cap as a number named spend_cap_<stage>_usd, for these stages: {stage_ids}. It is what \
             the factory's agents may spend in that stage, in US dollars. At the cap the council decides."
        ));
    }
    rules.extend(
        [
            "- What the factory itself is missing (a block, a tool, an answer or a test) goes into requests, not into a silent \
             guess. When another task of this order makes it, name that task in \"made_by\". Otherwise it becomes a lab task \
             with its own cost. Either way this task runs again when it lands. A lab task runs on this same computer: never \
             ask for what the computer lacks, such as a GPU, but say in a note what could not be measured here. Never ask for \
             your own work, and never ask again for something you asked before, also not in other words.",
            "- Use decision_needed only when no number can decide; the council decides. If your result shows that a tripwire in \
             inputs/<dep>.json (\"tripwires\") has come true, say so in decision_needed. To let the council stop everything, \
             offer the option \"park the order\".",
            "- A test you cannot pass is better reported honestly than faked.",
            "- When the open test itself is wrong, such as when it asks for what the card or the answer's schema rules out, do \
             not bend your work to it. Say in decision_needed exactly what is wrong, with the options \"write the test again\" \
             and \"keep the test\". The council decides, and only the checker changes a test.",
        ]
        .map(String::from),
    );
    if asked_tool(p.task, p.info) {
        rules.push(
            "- You were asked for a tool. Write it as outputs/<name>.py: a program that takes its inputs as arguments and \
             prints JSON. List it under \"tools\" with a name of its own, in lower-case words joined by dashes. When it \
             passes, it joins the Tools page, and the task that asked for it gets it."
                .to_string(),
        );
    }
    rules
}
