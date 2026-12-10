"""Prompts for makers, checkers, red team and council seats (DESIGN.md §6.2).

Each function returns plain text. Blueprint wording (a task's makes, test, rung, oracle and council text) is quoted
verbatim, never paraphrased. Hidden test content never reaches any prompt here: the checker writes it, and the
checker's prompt carries the canary but not the hidden file's text.
"""
from __future__ import annotations

import json
from typing import Any

from factory.contracts import BLUEPRINT_JSON, RESERVED_NAMES, TaskDef

_BLUEPRINT_CACHE: dict | None = None
FORM_VALUE_MAX = 200


def _blueprint(blueprint_raw: dict | None = None) -> dict:
    """The blueprint dict: the given one, or data.json loaded once and cached."""
    global _BLUEPRINT_CACHE
    if blueprint_raw is not None:
        return blueprint_raw
    if _BLUEPRINT_CACHE is None:
        _BLUEPRINT_CACHE = json.loads(BLUEPRINT_JSON.read_text(encoding="utf-8"))
    return _BLUEPRINT_CACHE


def _by_id(items: list[dict], wanted: str | None) -> dict | None:
    for item in items:
        if item.get("id") == wanted:
            return item
    return None


def _order_lines(order: dict) -> list[str]:
    lines = [f"Order {order.get('id', '?')} — {order.get('name', '')}".rstrip(" —")]
    for key, value in (order.get("form") or {}).items():
        if value is None or value == "" or value == []:
            continue
        text = value if isinstance(value, str) else json.dumps(value, ensure_ascii=False)
        if len(text) > FORM_VALUE_MAX:
            text = text[:FORM_VALUE_MAX] + "…"
        lines.append(f"- {key}: {text}")
    return lines


def _task_card(task: TaskDef, bp: dict, tools_index: dict | None = None) -> list[str]:
    stage = _by_id(bp.get("stages", []), task.stage) or {}
    lane = _by_id(stage.get("lanes", []), task.lane) or {}
    steps = [s for s in bp.get("flow", []) if task.flow and task.flow[0] <= s.get("n", -1) <= task.flow[-1]]
    step_names = "; ".join(f"{s['n']} {s['name']}" for s in steps) or "(none)"
    rung = _by_id(bp.get("rungs", []), task.rung) if task.rung else None

    lines = [
        "TASK CARD",
        f"Task: {task.id} — {task.name}",
        f"Stage: {stage.get('name', task.stage)}",
        f"Lane: {lane.get('name', task.lane)}",
        f"Flow steps: {step_names}",
        f"Kind: {task.kind}",
        f'What to make (the blueprint\'s words): "{task.makes}"',
    ]
    if task.test:
        lines.append(f'Its test (the blueprint\'s words): "{task.test}"')
    else:
        lines.append("Its test: none in the blueprint; write it from what to make and the rung.")
    if rung:
        lines.append(f'Rung: {rung.get("name", task.rung)} ({rung.get("badge", "")}) — "{rung.get("text", "")}"')
    elif task.rung:
        lines.append(f"Rung: {task.rung}")
    if task.oracle:
        lines.append("Oracles:")
        for oid in task.oracle:
            text = (_by_id(bp.get("oracles", []), oid) or {}).get("text", "")
            lines.append(f'- {oid}: "{text}"')
    if task.tools:
        lines.append("Tools:")
        for name in task.tools:
            entry = (tools_index or {}).get(name) or {}
            desc = entry.get("description")
            ruler = " (ruler: you cannot change it)" if entry.get("ruler") else ""
            lines.append(f"- {name}" + (f" — {desc}" if desc else "") + ruler)
    if task.redo:
        lines.append(f'Redo: "{task.redo}"')
    if task.council:
        lines.append(f'Council rule: "{task.council}"')
    return lines


def _inputs_lines(task: TaskDef, info: dict) -> list[str]:
    versions = info.get("versions") or {}
    guessed = set(info.get("guessed") or [])
    deps: list[str] = []
    for dep in list(task.needs) + list(task.uses) + list(versions):
        if dep not in deps:
            deps.append(dep)
    lines = ["INPUTS (also copied into inputs/)"]
    if not deps:
        lines.append("- none")
    for dep in deps:
        if dep in guessed:
            lines.append(f"- {dep}: not on the pages yet — use an estimate")
        elif versions.get(dep):
            lines.append(f"- {dep}: result_version {versions[dep]}")
        else:
            lines.append(f"- {dep}: not on the pages yet")
    if guessed and task.guess:
        lines.append(f'Estimate to start from (the blueprint\'s words): "{task.guess}"')
    return lines


def _folder_lines() -> list[str]:
    return [
        "YOUR FOLDER (you work only here)",
        "TASK.md          this prompt",
        "inputs/          order.json; one <dep>.json per input (numbers, summary, artifacts); each dep's files under inputs/<dep>/ (read-only); library.json, requests.json, journal.json",
        "tools/           the current tool scripts and tools.json; anything marked ruler is a ruler",
        "tests/open/      the open part of the test (read-only)",
        "cases/           cases.json: every case that broke an earlier try (each is also an open test)",
        "outputs/         you write here",
    ]


def _writes_lines(task: TaskDef) -> list[str]:
    """The pages this task may write, and the rules for number names and for numbers with no page (DESIGN §5.4)."""
    if task.writes:
        pages = ", ".join(task.writes)
        lines = [f"PAGES YOU MAY WRITE: {pages}. Put each number on one of these pages (its \"page\" field)."]
        first = "orders" if "orders" in task.writes else task.writes[0]
        lines.append(f"A number with no page goes to {first}.")
    else:
        lines = ["PAGES YOU MAY WRITE: none. Post no numbers."]
    reserved = ", ".join(sorted(RESERVED_NAMES))
    lines.append("NUMBER NAMES: letters, digits, _ . - only (no slashes), at most 64 characters. "
                 f"Not one of: {reserved}.")
    return lines


def maker_prompt(task: TaskDef, order: dict, info: dict, tools_index: dict, cases: list[str], approach: int,
                 approach_hint: str | None, decision: dict | None = None,
                 blueprint_raw: dict | None = None) -> str:
    bp = _blueprint(blueprint_raw)
    parts: list[str] = [
        "You are a maker loop in the Analog Chip Factory. The factory turns a trained model into a chip, one task "
        "at a time, and it ends at GDSII files the foundry accepts. You make this one task.",
        "",
        "\n".join(_order_lines(order)),
        "",
        "\n".join(_task_card(task, bp, tools_index)),
        "",
        "\n".join(_inputs_lines(task, info)),
        "",
        "\n".join(_folder_lines()),
        "",
        "\n".join(_writes_lines(task)),
    ]
    if cases:
        parts += ["", "EARLIER TRIES BROKE ON THESE CASES (each is also an open test in tests/open/; make them pass):"]
        parts += [f"{i}. {case}" for i, case in enumerate(cases, 1)]
    parts += ["", "APPROACH",
              f"You are approach {approach}. Other approaches are made at the same time, each in its own folder, "
              "and none of them can see yours."]
    if approach_hint:
        parts.append(f"The council asked for: {approach_hint}")
    if decision:
        parts.append(
            f"The council decided: {decision.get('choice', '')} — {decision.get('argument', '')}. "
            "Finish your result on that basis; do not ask again.")
    parts += [
        "",
        "RULES",
        "- Work only in this folder.",
        "- Never look for the hidden test.",
        "- Never edit tests/ or tools/ files: they are rulers. Put outputs under outputs/.",
        "- List every number you post with its rung.",
        "- Put what is missing into requests instead of guessing silently.",
        "- Use decision_needed only when no number can decide; the council decides.",
        "- A test you cannot pass is better reported honestly than faked.",
        "",
        "End with the JSON answer the schema describes.",
    ]
    return "\n".join(parts)


def checker_prompt(task: TaskDef, order: dict, info: dict, cases: list[str], canary: str,
                   blueprint_raw: dict | None = None) -> str:
    bp = _blueprint(blueprint_raw)
    parts: list[str] = [
        "You are a checker from another model family in the Analog Chip Factory. A maker loop will build this task "
        "after you. You write its test BEFORE the maker starts, and you run it afterwards. The maker never sees the "
        "hidden part of the test.",
        "",
        "\n".join(_order_lines(order)),
        "",
        "\n".join(_task_card(task, bp)),
        "",
        "\n".join(_inputs_lines(task, info)),
        "",
        ("THE TEST (the blueprint's words): \"" + task.test + "\"") if task.test
        else "THE TEST: none in the blueprint; write it from what to make and the rung.",
        "",
        "THE MAKER'S ANSWER (the schema, briefly)",
        "- summary: what was made, in plain sentences.",
        "- numbers: every number posted, each with name, value, unit, rung, page and note. Test these.",
        "- artifacts: the files under outputs/ to keep.",
        "- library, requests, tools, journal: blocks offered, what is missing, tools changed, findings to rerun.",
        "- decision_needed: null, or a question with options when no number can decide.",
        "",
        "HOW YOUR TEST READS THE WORK",
        "- result.json: the maker's answer. Its path is in the environment variable FACTORY_RESULT.",
        "- the maker's files under outputs/. Their folder is FACTORY_OUTPUTS.",
        "- inputs under inputs/. Their folder is FACTORY_INPUTS.",
        "- ruler tools under tools/, listed in tools.json. Their folder is FACTORY_TOOLS. The maker cannot change them.",
        "",
        "WRITE",
        "- tests/open/test_*.py: the open part. The maker can read and run it.",
        "- tests/hidden/test_*.py: the hidden part. Held-out cases (other seeds, prompts, corners) that check the same "
        "claim. Put this canary in a comment in every hidden file: " + canary,
        "- Every test file exits 0 on pass and prints a final JSON line: "
        '{"pass": true or false, "metrics": {...}, "case": "what broke, in plain words"}.',
        "- Test at the task's rung: " + (task.rung or "as the blueprint says") + ".",
        "- Every journal case below becomes an open regression test.",
    ]
    if cases:
        parts.append("Journal cases:")
        parts += [f"{i}. {case}" for i, case in enumerate(cases, 1)]
    parts += [
        "- If a ruler tool you need is missing from tools/, write the test so it fails with a case that names the "
        "tool, and add a request of kind tool.",
        "",
        "End with the JSON answer the schema describes: open_description, hidden_description and requests.",
    ]
    return "\n".join(parts)


def redteam_prompt(task: TaskDef, order: dict, answer: dict, blueprint_raw: dict | None = None) -> str:
    bp = _blueprint(blueprint_raw)
    parts = [
        "You are a red team from another model family in the Analog Chip Factory. A maker loop claims its task is "
        "done. Your job is to try to break the claim. The oracle is judgment.",
        "",
        "\n".join(_order_lines(order)),
        "",
        "\n".join(_task_card(task, bp)),
        "",
        "THE MAKER'S ANSWER (also in result.json in your folder)",
        "```json",
        json.dumps(answer, indent=2, ensure_ascii=False),
        "```",
        "",
        "Read outputs/ and result.json. Try to break the claim: find a case where the made thing is wrong, where a "
        "number does not follow from the outputs, or where the rung is overstated. Do not change any file.",
        "- pass: true if the claim holds, false if you broke it.",
        "- findings: what you checked and what you found, one line each.",
        "- case: if it fails, the case that broke the claim, written so it can become a test.",
        "",
        "End with the JSON answer the schema describes.",
    ]
    return "\n".join(parts)


def _council_how(bp: dict) -> str:
    return (bp.get("council") or {}).get("how", "")


def council_answer_prompt(question: str, options: list[str], context: str) -> str:
    bp = _blueprint()
    parts = [
        "You are one seat on a council in the Analog Chip Factory. An odd number of seats from different model "
        "families decide what no number can. You answer alone.",
        f"How the council works (the blueprint's words): \"{_council_how(bp)}\"",
        "",
        f"QUESTION: {question}",
        "OPTIONS (choose exactly one, copied word for word):",
        *[f"- {o}" for o in options],
        "",
        "CONTEXT:",
        context,
        "",
        "Give your choice and your argument: the strongest reason, in plain words.",
        "End with the JSON answer the schema describes: choice and argument.",
    ]
    return "\n".join(parts)


def _answer_lines(answers_by_label: dict[str, dict]) -> list[str]:
    lines: list[str] = []
    for label in sorted(answers_by_label):
        ans = answers_by_label[label]
        lines.append(f"Answer {label}:")
        lines.append(f"  choice: {ans.get('choice', '')}")
        lines.append(f"  argument: {ans.get('argument', '')}")
    return lines


def council_rank_prompt(question: str, answers_by_label: dict[str, dict]) -> str:
    bp = _blueprint()
    parts = [
        "You are one seat on a council in the Analog Chip Factory. Rank the answers below, best first. You do not "
        "know who wrote them, and you must judge the arguments, not the authors.",
        f"How the council works (the blueprint's words): \"{_council_how(bp)}\"",
        "",
        f"QUESTION: {question}",
        "",
        *_answer_lines(answers_by_label),
        "",
        "Give the ranking: every label above, best first.",
        "End with the JSON answer the schema describes: ranking, a list of labels.",
    ]
    return "\n".join(parts)


def council_vote_prompt(question: str, options: list[str], answers_by_label: dict[str, dict],
                        rankings: dict[str, list[str]]) -> str:
    bp = _blueprint()
    ranking_lines = [f"Ranking {i}: {' > '.join(ranked)}"
                     for i, (_, ranked) in enumerate(sorted(rankings.items()), 1)]
    parts = [
        "You are one seat on a council in the Analog Chip Factory. Vote for one option, after reading every answer "
        "and the rankings the seats gave them.",
        f"How the council works (the blueprint's words): \"{_council_how(bp)}\"",
        "",
        f"QUESTION: {question}",
        "OPTIONS (choose exactly one, copied word for word):",
        *[f"- {o}" for o in options],
        "",
        *_answer_lines(answers_by_label),
        "",
        *(ranking_lines or ["(no rankings)"]),
        "",
        "Give your choice. Optionally list task ids to reopen, if an answer shows one must be rerun; leave the list "
        "empty if none.",
        "End with the JSON answer the schema describes: choice and reopen.",
    ]
    return "\n".join(parts)
