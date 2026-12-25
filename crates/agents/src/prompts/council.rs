//! The council's prompts: the context of a question, and the answer, rank and vote prompts (DESIGN.md §5.5).
use super::CouncilContext;
use super::parts::*;
use factory_core::py::{head, str_of, strip, truthy};
use indexmap::IndexMap;
use serde_json::Value;

/// Each choice of the council, and what it does (DESIGN.md §5.5).
pub(super) const CHOICE_LINES: [&str; 5] = [
    "WHAT EACH CHOICE DOES",
    "- more budget: the task's spend cap doubles, and it gets two more tries.",
    "- another approach: two more tries, with the money for them. The next maker reads your argument as its direction. It \
     finds what the last try left in its folder, so say what to keep of it and what to do another way.",
    "- the fallback: two more tries, with the money for them, for the runner-up that an earlier decision kept or, when there is none, for the \
     plainest known way to do this task. The next maker reads your argument, so name what the fallback is.",
    "- park the order: everything stops until a person resumes it.",
];
/// For a lab task that a request made: nothing stands on it yet (§4.8).
pub(super) const WITHOUT_IT: &str = "- the fallback: the order goes on without this lab task. It ends here, and the task that \
         asked for it keeps \
     the result it has. Choose this when it cannot be done on this computer.";

/// Plain text for the CONTEXT part of a council question: the task card, the council rule, what broke each try,
/// earlier decisions with their tripwires, spend and tries, and the maker's report. At most COUNCIL_CONTEXT_MAX
/// characters: the oldest cases are cut first, and the cut is marked.
pub fn council_context(p: &CouncilContext) -> String {
    let bp = blueprint(p.blueprint_raw);
    let head_parts = [
        order_lines(p.order).join("\n"),
        String::new(),
        task_card(p.task, bp).join("\n"),
        String::new(),
        format!("HOW THE COUNCIL WORKS (the blueprint's words): \"{}\"", council_how(bp)),
    ];
    let mut tail: Vec<String> = Vec::new();
    if !p.decisions.is_empty() {
        tail.push(String::new());
        tail.push(decision_lines(p.decisions).join("\n"));
    }
    if p.spent.is_some() || p.tries.is_some() {
        let mut bits = Vec::new();
        if let Some(spent) = p.spent {
            let of_cap = match p.cap.filter(|c| *c != 0.0) {
                Some(cap) => format!(" of its ${cap:.2} cap"),
                None => String::new(),
            };
            bits.push(format!("this task's run has spent ${spent:.2} on AI agents{of_cap}"));
        }
        if let Some(tries) = p.tries {
            bits.push(format!("it is on try {tries}"));
        }
        tail.push(String::new());
        tail.push(format!("SPEND AND TRIES: {}.", bits.join("; ")));
    }
    if !p.stage_line.is_empty() {
        // the task's stage, when the stage has a cap (round 7)
        tail.push(String::new());
        tail.push(p.stage_line.to_string());
    }
    if p.choices {
        // only the council after the retries or the spend cap (§5.5, round 6)
        let lines: Vec<String> = if p.optional {
            CHOICE_LINES
                .iter()
                .map(|l| {
                    if l.starts_with("- the fallback") {
                        WITHOUT_IT.to_string()
                    } else {
                        l.to_string()
                    }
                })
                .collect()
        } else {
            let kept = match p.runner_up.filter(|r| truthy(r)) {
                Some(ru) => format!(
                    "The runner-up kept earlier: {} (for {}: {}).",
                    str_of(&ru["runner_up"]),
                    str_of(&ru["task"]),
                    str_of(&ru["question"])
                ),
                None => "No earlier decision kept a runner-up.".to_string(),
            };
            CHOICE_LINES
                .iter()
                .map(|l| l.to_string())
                .chain(std::iter::once(kept))
                .collect()
        };
        tail.push(String::new());
        tail.push(lines.join("\n"));
    }
    let report = strip(p.report);
    tail.push(String::new());
    tail.push("THE MAKER'S REPORT".to_string());
    tail.push(if report.is_empty() {
        "(no report)".to_string()
    } else {
        report.to_string()
    });
    if !p.note.is_empty() {
        tail.push(String::new());
        tail.push(format!("NOTE: {}", p.note));
    }

    let build = |kept: &[String], cut: usize| -> String {
        let mut block = vec![String::new(), "WHAT BROKE EACH TRY".to_string()];
        if cut > 0 {
            let plural = if cut == 1 { "" } else { "s" };
            block.push(format!("({cut} older case{plural} cut to fit)"));
        }
        if kept.is_empty() {
            block.push("(none)".to_string());
        } else {
            block.extend(kept.iter().enumerate().map(|(i, case)| format!("{}. {case}", i + cut + 1)));
        }
        head_parts
            .iter()
            .chain(block.iter())
            .chain(tail.iter())
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join("\n")
    };
    let mut cut = 0;
    let mut text = build(p.cases, cut);
    while text.chars().count() > COUNCIL_CONTEXT_MAX && cut < p.cases.len() {
        cut += 1;
        text = build(&p.cases[cut..], cut);
    }
    if text.chars().count() > COUNCIL_CONTEXT_MAX {
        let marker = "\n(cut to fit)";
        text = format!("{}{marker}", head(&text, COUNCIL_CONTEXT_MAX - marker.chars().count()));
    }
    text
}

/// The answers in label order, as the rank and vote prompts show them.
pub(super) fn answer_lines(answers: &IndexMap<String, Value>) -> Vec<String> {
    let mut labels: Vec<&String> = answers.keys().collect();
    labels.sort();
    let mut lines = Vec::new();
    for label in labels {
        let ans = &answers[label];
        lines.push(format!("Answer {label}:"));
        lines.push(format!("  choice: {}", text_or(ans.get("choice"), "")));
        lines.push(format!("  argument: {}", text_or(ans.get("argument"), "")));
    }
    lines
}

pub fn council_answer_prompt(question: &str, options: &[String], context: &str) -> String {
    let bp = blueprint(None);
    let mut parts = vec![
        "You are one seat on a council in the Analog Chip Factory. An odd number of seats from different model families \
         decide what no number can. You answer alone."
            .to_string(),
        format!("How the council works (the blueprint's words): \"{}\"", council_how(bp)),
        String::new(),
        format!("QUESTION: {question}"),
        "OPTIONS (choose exactly one, copied word for word):".to_string(),
    ];
    parts.extend(options.iter().map(|o| format!("- {o}")));
    parts.extend([
        String::new(),
        "CONTEXT:".to_string(),
        context.to_string(),
        String::new(),
        "Give your choice and your argument: the strongest reason, in plain words. Then give second: the option to fall \
         back on if your choice fails, copied word for word (empty when there is none). Then give against: the strongest \
         argument against your own choice, in a sentence or two. The factory keeps both: when your choice fails, it turns \
         to second, and against is kept as the tripwire to watch for."
            .to_string(),
        "End with the JSON answer the schema describes: choice, argument, second and against.".to_string(),
    ]);
    parts.join("\n")
}

/// answers: label -> {"choice", "argument"}
pub fn council_rank_prompt(question: &str, answers: &IndexMap<String, Value>) -> String {
    let bp = blueprint(None);
    let mut parts = vec![
        "You are one seat on a council in the Analog Chip Factory. Rank the answers below, best first. You do not know who \
         wrote them, and you must judge the arguments, not the authors."
            .to_string(),
        format!("How the council works (the blueprint's words): \"{}\"", council_how(bp)),
        String::new(),
        format!("QUESTION: {question}"),
        String::new(),
    ];
    parts.extend(answer_lines(answers));
    parts.extend([
        String::new(),
        "Give the ranking: every label above, best first.".to_string(),
        "End with the JSON answer the schema describes: ranking, a list of labels.".to_string(),
    ]);
    parts.join("\n")
}

pub fn council_vote_prompt(
    question: &str,
    options: &[String],
    answers: &IndexMap<String, Value>,
    rankings: &IndexMap<String, Vec<String>>,
) -> String {
    let bp = blueprint(None);
    let mut ranked: Vec<(&String, &Vec<String>)> = rankings.iter().collect();
    ranked.sort_by(|a, b| a.0.cmp(b.0));
    let ranking_lines: Vec<String> = ranked
        .iter()
        .enumerate()
        .map(|(i, (_, order))| format!("Ranking {}: {}", i + 1, order.join(" > ")))
        .collect();
    let mut parts = vec![
        "You are one seat on a council in the Analog Chip Factory. Vote for one option, after reading every answer and the \
         rankings the seats gave them."
            .to_string(),
        format!("How the council works (the blueprint's words): \"{}\"", council_how(bp)),
        String::new(),
        format!("QUESTION: {question}"),
        "OPTIONS (choose exactly one, copied word for word):".to_string(),
    ];
    parts.extend(options.iter().map(|o| format!("- {o}")));
    parts.push(String::new());
    parts.extend(answer_lines(answers));
    parts.push(String::new());
    if ranking_lines.is_empty() {
        parts.push("(no rankings)".to_string());
    } else {
        parts.extend(ranking_lines);
    }
    parts.extend([
        String::new(),
        "Give your choice. Optionally list task ids to reopen, if an answer shows one must be rerun; leave the list empty \
         if none."
            .to_string(),
        "End with the JSON answer the schema describes: choice and reopen.".to_string(),
    ]);
    parts.join("\n")
}
