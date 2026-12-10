"""Tests for factory/prompts.py (DESIGN.md §6.2)."""
import json

from factory.contracts import BLUEPRINT_JSON, TaskDef
from factory.prompts import (
    checker_prompt, council_answer_prompt, council_rank_prompt, council_vote_prompt,
    maker_prompt, redteam_prompt,
)

BLUEPRINT = json.loads(BLUEPRINT_JSON.read_text(encoding="utf-8"))

MAKES = "MAKES: a fast fit of the error model, quoted exactly."
TEST = "TEST: replay every layer and compare bit for bit, exactly as written."
GUESS = "GUESS: start on the published datasheet numbers."
CANARY = "canary-7f3a9c-do-not-show"


def _task(**over) -> TaskDef:
    base = {
        "id": "fit-test-block", "name": "Fit the test block", "stage": "spec", "lane": "model",
        "flow": [1, 2], "kind": "make", "needs": ["trace-ops"], "uses": ["physics-budget"],
        "rung": "guess", "oracle": ["exact", "inside a band"], "makes": MAKES, "test": TEST,
        "tools": ["trace-model"], "guess": GUESS, "redo": "The order changes.",
        "council": "If nothing fits, the council decides.",
    }
    base.update(over)
    return TaskDef(**base)


ORDER = {"id": "order-1", "name": "Test order", "form": {"model": "Llama 3.1 8B", "tokens_per_s": 20000, "blank": ""}}
INFO = {"versions": {"trace-ops": 3, "physics-budget": 0}, "entries": [], "guessed": ["physics-budget"]}
CASES = ["the first broken case", "the second broken case"]


def _maker(**over) -> str:
    args = dict(task=_task(), order=ORDER, info=INFO, tools_index={"trace-model": {"description": "traces", "ruler": False}},
                cases=CASES, approach=1, approach_hint=None)
    args.update(over)
    return maker_prompt(**args)


def test_maker_prompt_quotes_makes_and_test_verbatim():
    text = _maker()
    assert MAKES in text
    assert TEST in text


def test_maker_prompt_has_rung_oracles_and_stage_names():
    text = _maker()
    assert "An estimate: a datasheet, a calculation, a trial layout." in text
    assert "Replaced as soon as anything better exists." in text
    assert "- inside a band:" in text and "Every number inside its spec, with margin." in text
    assert "- exact:" in text and "Bit for bit" in text
    assert "Specification" in text  # stage name from the blueprint
    assert "Model and targets" in text  # lane name
    assert "Architecture" in text  # flow step 2 is in the task's flow range


def test_maker_prompt_lists_inputs_and_guessed_deps_with_guess_text():
    text = _maker()
    assert "trace-ops: result_version 3" in text
    assert "physics-budget: not on the pages yet — use an estimate" in text
    assert GUESS in text


def test_maker_prompt_has_cases_numbered_and_the_tools():
    text = _maker()
    assert "1. the first broken case" in text
    assert "2. the second broken case" in text
    assert "trace-model — traces" in text


def test_maker_prompt_has_folder_rules_and_ending():
    text = _maker()
    for fragment in ("inputs/", "tools/", "tests/open/", "cases/", "outputs/",
                     "Work only in this folder.", "Never look for the hidden test.",
                     "Never edit tests/ or tools/ files", "decision_needed",
                     "End with the JSON answer the schema describes."):
        assert fragment in text
    assert text.index("Never look for the hidden test.") < text.index("End with the JSON answer")


def test_maker_prompt_approach_hint_and_decision():
    text = _maker(approach_hint="try a time-domain plan", decision={"choice": "more budget", "argument": "it is close"})
    assert "The council asked for: try a time-domain plan" in text
    assert "The council decided: more budget — it is close. Finish your result on that basis; do not ask again." in text


def test_maker_prompt_without_hint_or_decision_has_no_council_lines():
    text = _maker()
    assert "The council asked for" not in text
    assert "The council decided" not in text


def test_maker_prompt_loads_blueprint_when_not_given():
    text = _maker(task=_task(stage="spec", lane="model"))
    assert "Stage: Specification" in text


def test_maker_prompt_accepts_blueprint_raw():
    raw = dict(BLUEPRINT)
    raw["stages"] = [{"id": "spec", "name": "CUSTOM STAGE NAME", "lanes": [{"id": "model", "name": "L"}]}]
    assert "Stage: CUSTOM STAGE NAME" in _maker(blueprint_raw=raw)


def test_checker_prompt_has_canary_and_test_but_maker_does_not():
    checker = checker_prompt(_task(), ORDER, INFO, CASES, CANARY)
    assert CANARY in checker
    assert TEST in checker
    assert MAKES in checker
    assert "tests/open/test_*.py" in checker and "tests/hidden/test_*.py" in checker
    assert "FACTORY_RESULT" in checker and "FACTORY_OUTPUTS" in checker
    assert "FACTORY_INPUTS" in checker and "FACTORY_TOOLS" in checker
    assert "1. the first broken case" in checker
    assert "End with the JSON answer" in checker
    assert CANARY not in _maker()


def test_checker_prompt_without_cases_or_test():
    text = checker_prompt(_task(test=None), ORDER, INFO, [], CANARY)
    assert "none in the blueprint" in text
    assert "Journal cases" not in text


def test_redteam_prompt_has_claim_and_verdict_fields():
    answer = {"summary": "made it", "numbers": [{"name": "gain", "value": 2.5, "rung": "guess"}]}
    text = redteam_prompt(_task(), ORDER, answer)
    assert MAKES in text
    assert '"gain"' in text and "2.5" in text
    for field in ("pass", "findings", "case"):
        assert field in text
    assert "Try to break the claim" in text


def test_council_answer_prompt_has_question_options_and_how():
    text = council_answer_prompt("Which plan?", ["plan A", "plan B"], "the numbers so far")
    assert "Which plan?" in text
    assert "- plan A" in text and "- plan B" in text
    assert "the numbers so far" in text
    assert BLUEPRINT["council"]["how"] in text


def test_council_rank_prompt_shows_labels_only_and_no_seat():
    answers = {
        "A": {"choice": "plan A", "argument": "argument one", "seat": 2, "family": "family-secret-x"},
        "B": {"choice": "plan B", "argument": "argument two", "seat": 3, "family": "family-secret-y"},
    }
    text = council_rank_prompt("Which plan?", answers)
    assert "Answer A:" in text and "Answer B:" in text
    assert "argument one" in text and "argument two" in text
    assert "family-secret" not in text
    assert '"seat"' not in text and "seat:" not in text and "seat 2" not in text and "seat 3" not in text
    assert "ranking" in text


def test_council_vote_prompt_has_options_answers_and_rankings():
    answers = {"A": {"choice": "plan A", "argument": "argument one"},
               "B": {"choice": "plan B", "argument": "argument two"}}
    text = council_vote_prompt("Which plan?", ["plan A", "plan B"], answers,
                               {"A": ["B"], "B": ["A"]})
    assert "- plan A" in text and "- plan B" in text
    assert "argument one" in text
    assert "Ranking 1: B" in text or "Ranking 1: A" in text
    assert "reopen" in text


def test_maker_prompt_lists_writable_pages_and_the_number_rules():
    text = _maker(task=_task(writes=("library", "orders")))
    assert "PAGES YOU MAY WRITE: library, orders." in text
    assert "A number with no page goes to orders." in text
    assert "letters, digits, _ . - only (no slashes)" in text
    for reserved in ("summary", "artifacts", "signature", "accepted", "open", "hidden", "case", "form", "tools"):
        assert reserved in text.split("NUMBER NAMES")[1]


def test_maker_prompt_without_writes_posts_no_numbers():
    assert "PAGES YOU MAY WRITE: none. Post no numbers." in _maker(task=_task(writes=()))
