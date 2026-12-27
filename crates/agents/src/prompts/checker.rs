//! The checker's prompt, which writes the test, and the red team's prompt, which tries to break the maker's claim.
use super::parts::*;
use super::{CheckerPrompt, RedteamPrompt};
use factory_core::contracts::RUNGS;
use factory_core::py::{dumps_pretty, fmt_g};
use serde_json::Value;

pub fn checker_prompt(p: &CheckerPrompt) -> String {
    let bp = blueprint(p.blueprint_raw);
    let null = Value::Null;
    let mut parts: Vec<String> = vec![
        "You are a checker from another model family in the Analog Chip Factory. A maker loop will build this task after you. \
         You write its test BEFORE the maker starts, and you run it afterwards. The maker never sees the hidden part of the \
         test."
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
        parts.push(WEB_QUOTES.to_string());
    }
    push_block(&mut parts, limit_lines(p.minutes, p.budget_usd));
    parts.push(String::new());
    parts.push(match nonempty(p.task.test.as_deref()) {
        Some(test) => format!("THE TEST (the blueprint's words): \"{test}\""),
        None => "THE TEST: none in the blueprint; write it from what to make and the rung.".to_string(),
    });
    push_block(&mut parts, tools_lines(p.task, p.tools_index.unwrap_or(&null), false));
    if !p.decisions.is_empty() {
        parts.push(String::new());
        parts.push(decision_lines(p.decisions).join("\n"));
        parts.push(
            "The test must agree with these decisions. Only the council changes a pass band: loosen one only when a decision \
             says so."
                .to_string(),
        );
    }
    if let Some(rerun) = p.rerun {
        parts.push(String::new());
        parts.push(rerun_lines(rerun, false).join("\n"));
    }
    if p.task.has_tool(SEAL_TOOL) {
        parts.push(String::new());
        parts.push(SEAL_TEXT.to_string());
    }
    if !p.sealed.is_empty() {
        parts.push(String::new());
        parts.push(format!(
            "SEALED ITEMS: {}. Hidden tests find them in the folder named by FACTORY_SEALED. Never copy a sealed item into the \
             open part.",
            p.sealed.join(", ")
        ));
    }
    if p.earlier {
        parts.push(String::new());
        parts.push(
            "YOUR EARLIER TEST is already in tests/open/ and tests/hidden/. Keep every part that is still right, so that the \
             work is always judged by the same ruler. Change or add only what a moved input, a new journal case, a council \
             decision or a problem listed below asks for. If you leave every file as it is, say in unchanged_because why it \
             already covers what is new."
                .to_string(),
        );
    }
    if !p.problems.is_empty() {
        parts.push(String::new());
        parts.push("WHAT WAS WRONG WITH YOUR LAST TEST".to_string());
        parts.extend(p.problems.iter().map(|problem| format!("- {problem}")));
    }
    parts.extend(checker_rules(p));
    if !p.cases.is_empty() {
        parts.push("Journal cases:".to_string());
        parts.extend(numbered(p.cases));
    }
    parts.push(String::new());
    parts.push(
        "End with the JSON answer the schema describes: open_description, hidden_description, rulers, and unchanged_because \
         when you left every file as it was."
            .to_string(),
    );
    parts.join("\n")
}

/// The fixed part of a checker's prompt: the maker's answer, how the test reads the work, and the rules for the test.
pub(super) fn checker_rules(p: &CheckerPrompt) -> Vec<String> {
    let rungs = RUNGS.join(", ");
    let mut lines: Vec<String> = [
        "",
        "THE MAKER'S ANSWER (the schema, briefly)",
        "- summary: what was made, in plain sentences.",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    lines.push(format!(
        "- numbers: every number posted, each with name, value, unit, rung, page and note. The factory fills in what the \
         maker left out: an empty unit or note, and the task's own rung and page. A rung is one of these words, lowest to \
         highest: {rungs}. Test these numbers. The answer arrives as JSON, where 1.0 may become 1: compare numbers as \
         numbers, never as text."
    ));
    lines.extend(
        [
            "- artifacts: the files under outputs/ to keep.",
            "- library, requests, tools, journal: blocks offered, what is missing, tools changed, findings to rerun.",
            "- seal: items files the factory splits into an open and a hidden part.",
            "- decision_needed: null, or a question with options when no number can decide.",
            "",
            "HOW YOUR TEST READS THE WORK",
            "- result.json: the maker's answer. Its path is in the environment variable FACTORY_RESULT.",
            "- the maker's files under outputs/. Their folder is FACTORY_OUTPUTS.",
            "- inputs under inputs/. Their folder is FACTORY_INPUTS.",
            "- ruler tools under tools/, listed in tools.json. Their folder is FACTORY_TOOLS. The maker cannot change them.",
            "",
        ]
        .map(String::from),
    );
    lines.push(made_lines().join("\n"));
    lines.push(String::new());
    lines.extend(
        [
            "WRITE",
            "- tests/open/test_*.py: the open part. The maker can read and run it.",
        ]
        .map(String::from),
    );
    lines.push(format!(
        "- tests/hidden/test_*.py: the hidden part. Held-out cases (other seeds, prompts, corners) that check the same claim. \
         Put this canary in a comment in every hidden file: {}",
        p.canary
    ));
    lines.push(
        "- Every test file ends with one JSON line: {\"pass\": true or false, \"metrics\": {...}, \"case\": \"what broke, in \
         plain words\"}. It passes only with that line and exit code 0."
            .to_string(),
    );
    lines.extend(
        [
            "- Check everything before you print that line, and put everything that broke into case, not only the first thing: \
             each failed try costs a whole new make.",
            // F33: "noise 0.0048 is above 0.00167" sent a maker after the inputs; it was the corners
            "- The case of a hidden test is read by the makers. Say what kind of case broke, in general words (which kind of \
             corner, temperature, device or input), and by how much: a size alone does not tell them where to look. Never \
             quote a line of the hidden files, a sealed item, or what a program printed or gave back: that can hold the hidden \
             input in other words.",
            "- Makers also read open_description and what you write about a ruler. Never say there what the hidden part checks.",
            "- Do not test the shape of the answer: the factory checks it against the schema before your test runs.",
            "- Everything the maker must hand over goes in the open part, also what lets others check it, such as the address \
             and the quote behind a cited value.",
        ]
        .map(String::from),
    );
    lines.push(format!(
        "- Test at the task's rung: {}.",
        nonempty(p.task.rung.as_deref()).unwrap_or("as the blueprint says")
    ));
    lines.extend(
        [
            "- Every journal case below becomes an open regression test.",
            // F22: a test failed for every note of the council, which had come into the journal after it was written
            "- Never fail for an entry in inputs/ that your test does not know. New ones come in after you wrote it (the council's \
             decisions and tripwires, findings, numbers of other tasks), and the maker may not change its inputs.",
            // F27: a chip plan put a table into ROM that the patent rules forbid, and its test did not look
            "- inputs/design_rules.json, when it is there, holds the patent and licence rules of the whole chip. When this task \
             designs or plans a part of the chip, the open part checks what a program can see of the rules for that part, such \
             as the kind of memory that holds a table. Read the rules from the file when the test runs.",
            "- Every number name, file name, unit and format the hidden part reads must also appear in the open part, so the \
             maker can see the whole interface.",
            "- The test must fail on an empty result: no numbers and no outputs.",
            "- A limit that comes from an input is read from inputs/ when the test runs. Do not copy its value into the test.",
            "- Never loosen a pass band unless a council decision above says so.",
            "- When an input number has a band and this task measures the same thing, the open part checks that the answer's \
             number names it in \"checks\".",
            "- Tests should finish in a few minutes. The maker runs the open part again and again while it works, so keep that \
             part under two minutes on this computer: load a model once, and test on samples. Give a pass band that honest \
             work can meet, and test what the card asks for, not how it is written down.",
            // F34: 8 changed words of 1,536 failed a softmax that may change 0.5%, so 7. Chance decided, not the circuit
            "- A limit on a share or a rate (the same next word on 99.5% of the positions, an error rate) needs enough cases, in \
             the open part and in the hidden part: so many that at the limit itself at least 50 of them go wrong, which is \
             10,000 positions for 0.5%. With 1,500 a design that has a third of the limit to spare still fails more than one \
             time in ten, by chance alone. Run them in batches. When so many cannot be run in the time, test a measure that \
             chance moves less, such as a margin in sigma or a mean, and say in the open part how many cases count.",
            "- To see that your test can pass, try its parts on a small stand-in you make up: a few points, one or two seeds. Do \
             not do the maker's work yourself, and start nothing that takes more than five minutes: the maker waits for you. \
             Where a band must come from a measurement, measure a sample.",
        ]
        .map(String::from),
    );
    if let Some(m) = p.test_minutes.filter(|m| *m > 0.0) {
        // F35: a hidden test gave one simulation 15 minutes, as much as the whole file has. It ended without a verdict
        lines.push(format!(
            "- The factory stops a test file after {} minutes, and then nobody has a verdict. What the maker hands over can be \
             far larger than your stand-in, such as a netlist of 60,000 cells: choose your cases for the largest result the \
             limits allow, and run what can run side by side. Give every program you start its own timeout. Those that run one \
             after another add up to at most {} minutes, because on a busy computer each gets up to twice its time. Then the \
             file still ends with its last line, and its case names the program that was too slow.",
            fmt_g(m), fmt_g(m / 2.0)
        ));
    }
    lines.push(format!("- {}", rulers_rule()));
    lines.push(
        "- Do not write a maker tool yourself. One that is missing from tools/ comes from the maker, under outputs/.".into(),
    );
    if asked_tool(p.task, p.info) {
        lines.push("- The maker's tool is the file its answer lists under \"tools\". Run it with made.run.".into());
    }
    lines.push(
        "- Where the card says \"the council's margin\" or \"the council's bar\", use the number the council decided. Never \
         choose your own."
            .to_string(),
    );
    lines
}

pub fn redteam_prompt(p: &RedteamPrompt) -> String {
    let bp = blueprint(p.blueprint_raw);
    let mut parts: Vec<String> = vec![
        "You are a red team from another model family in the Analog Chip Factory. A maker loop claims its task is done. Your \
         job is to try to break the claim. The oracle is judgment."
            .to_string(),
        String::new(),
        order_lines(p.order).join("\n"),
        String::new(),
        task_card(p.task, bp).join("\n"),
    ];
    if !p.decisions.is_empty() {
        parts.push(String::new());
        parts.push(decision_lines(p.decisions).join("\n"));
    }
    if let Some(machine) = p.machine {
        parts.push(String::new());
        parts.push(machine_lines(machine).join("\n"));
    }
    if p.web {
        parts.push(String::new());
        parts.push(web_lines().join("\n"));
    }
    parts.push(String::new());
    parts.push("THE MAKER'S ANSWER (also in result.json in your folder)".to_string());
    parts.push("```json".to_string());
    parts.push(dumps_pretty(p.answer, false, false));
    parts.push("```".to_string());
    parts.push(String::new());
    parts.push(
        "Read outputs/ (what was made), inputs/ (what it was made from) and result.json. Try to break the claim: find a case \
         where the made thing is wrong, where a number does not follow from the inputs and outputs, or where the rung is \
         overstated. Do not change any file."
            .to_string(),
    );
    parts.push(
        "You read and search files. You have no shell, whatever is said above about one, and need none. Just before you were called, the factory itself ran the \
         checker's open test and its hidden test on this work, with real programs, and both passed. So do not try to reproduce \
         the numbers. Judge what a test cannot see: whether the method measures what the card asks, whether the code does what \
         its text says, whether the numbers fit together, and whether every statement is backed. Follow the code by reading, \
         and check arithmetic by hand."
            .to_string(),
    );
    parts.push(
        "When inputs/design_rules.json is there: anything the maker designs, plans or prices that breaks one of its rules, \
         without saying so, breaks the claim. Name the rule."
            .to_string(),
    );
    if p.web {
        parts.push("With web search: open the sources the maker cites and check the quotes against them.".to_string());
    }
    if !p.cases.is_empty() {
        parts.push("Earlier tries broke on the cases below. Check first that they are repaired, then the rest:".to_string());
        parts.extend(numbered(p.cases));
    }
    parts.push(
        "Go through all of it before you answer, and report every fault in one go: a fault you keep for later costs a whole \
         new try."
            .to_string(),
    );
    parts.push(
        "A fault breaks the claim when it changes a number, a choice or a statement that later work builds on by more than its \
         rung allows. Wording, rounding within the stated precision, and what you would have done another way go into findings \
         only."
            .to_string(),
    );
    parts.push(
        "- pass: true if you could not break the claim, false if you broke it. Never false without a case. null only when you \
         could not open the files or pages that the claim rests on; that you ran nothing is no reason for null."
            .to_string(),
    );
    parts.push("- findings: what you checked and what you found, one line each.".to_string());
    parts.push(
        "- case: if it fails, every case that broke the claim, numbered, each written so it can become a test.".to_string(),
    );
    parts.push(String::new());
    parts.push(ANSWER_LAST.to_string());
    parts.join("\n")
}
