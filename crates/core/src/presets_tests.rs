//! Tests for presets.rs. There is no Python test file for these: the expected texts and values were printed by
//! factory/presets.py itself (`python3 -c`, the same inputs) and are copied here, so each message and each branch of
//! order_form, _number, _split_candidates and start_lines is checked against the Python code.

use super::*;

/// (input, low, high, whole, expected): the expected text is json.dumps of the result, or "ERR: " and the error text.
const NUMBER_CASES: &[(&str, f64, Option<f64>, bool, &str)] = &[
    (r##"null"##, 0.0, None, false, r##"null"##),
    (r##""x""##, 0.0, Some(1.0), false, r##"ERR: field must be a number above 0 and at most 1."##),
    (r##""""##, 0.0, None, false, r##"null"##),
    (r##"0"##, 0.0, None, false, r##"ERR: field must be a number above 0."##),
    (r##"5"##, 0.0, None, false, r##"5"##),
    (r##"2.5"##, 0.0, None, false, r##"2.5"##),
    (r##"5.0"##, 0.0, None, true, r##"5"##),
    (r##"2.5"##, 0.0, None, true, r##"ERR: field must be a whole number above 0."##),
    (r##"true"##, 0.0, None, false, r##"ERR: field must be a number above 0."##),
    (r##""5""##, 0.0, None, false, r##"ERR: field must be a number above 0."##),
    (r##"1"##, 0.0, Some(1.0), false, r##"1"##),
    (r##"1.5"##, 0.0, Some(1.0), false, r##"ERR: field must be a number above 0 and at most 1."##),
    (r##"2"##, 0.0, Some(1.0), false, r##"ERR: field must be a number above 0 and at most 1."##),
    (r##"3.0"##, 0.0, None, false, r##"3.0"##),
    (r##"[]"##, 0.0, None, false, r##"ERR: field must be a number above 0."##),
    (r##"{}"##, 0.0, None, false, r##"ERR: field must be a number above 0."##),
    (r##"1e+300"##, 0.0, None, false, r##"1e+300"##),
    (r##"0.5"##, 0.5, None, false, r##"ERR: field must be a number above 0.5."##),
    (r##"0.5"##, 0.5, None, true, r##"ERR: field must be a whole number above 0.5."##),
    (r##"0.5"##, 0.0, Some(0.5), false, r##"0.5"##),
    (r##"1.0"##, 0.0, Some(1.0), true, r##"1"##),
    (r##"0"##, 0.0, None, true, r##"ERR: field must be a whole number above 0."##),
    (r##"-1"##, -2.0, None, true, r##"-1"##),
    (r##"-1"##, 0.0, None, false, r##"ERR: field must be a number above 0."##),
    (r##"3"##, 0.0, None, true, r##"3"##),
    (r##""""##, 0.0, Some(1.0), true, r##"null"##),
    (r##"null"##, 0.0, Some(1.0), true, r##"null"##),
    (r##"7"##, 0.0, Some(0.5), false, r##"ERR: field must be a number above 0 and at most 0.5."##),
    (r##"2.0"##, 1.0, None, false, r##"2.0"##),
];

/// (input, expected lines of _split_candidates as json.dumps, or the error text).
const SPLIT_CASES: &[(&str, &str)] = &[
    (r##"null"##, r##"[]"##),
    (r##""a, b""##, r##"["a", "b"]"##),
    (r##""a\nb""##, r##"["a", "b"]"##),
    (r##"" , a ,, ""##, r##"["a"]"##),
    (r##""x,\ny""##, r##"["x", "y"]"##),
    (r##""""##, r##"[]"##),
    (r##""   ""##, r##"[]"##),
    (r##"["x", " y ", "", 5, null, true, 1.5, ["q"], {"k": 1}]"##,
        r##"["x", "y", "5", "None", "True", "1.5", "['q']", "{'k': 1}"]"##),
    (r##"[]"##, r##"[]"##),
    (r##"{"a": 1, "b": 2}"##, r##"["a", "b"]"##),
    (r##"5"##, r##"ERR: 'int' object is not iterable"##),
    (r##"true"##, r##"ERR: 'bool' object is not iterable"##),
    (r##"1.5"##, r##"ERR: 'float' object is not iterable"##),
    (r##"[" ", "\n"]"##, r##"[]"##),
];

/// (loops, approaches, order cap, task cap, the lines of start_lines).
const START_CASES: &[(i64, i64, f64, f64, &[&str])] = &[
    (3, 1, 50.0, 5.0, &[r##"Loops working at once: 3. Approaches each try makes: 1."##, concat!(
        r##"The blueprint's factory runs 10 loops with several approaches at once. Fewer cost less and"##,
        r##" take longer. Change this in Settings."##
    ), r##"Each task run may spend $5.00. The whole order may spend $50.00."##]),
    (10, 3, 0.0, 5.0, &[r##"Loops working at once: 10. Approaches each try makes: 3."##,
        r##"Each task run may spend $5.00. The whole order may spend no limit (none is set)."##]),
    (10, 2, 0.0, 5.0, &[r##"Loops working at once: 10. Approaches each try makes: 2."##, concat!(
        r##"The blueprint's factory runs 10 loops with several approaches at once. Fewer cost less and"##,
        r##" take longer. Change this in Settings."##
    ), r##"Each task run may spend $5.00. The whole order may spend no limit (none is set)."##]),
    (9, 3, 0.0, 5.0, &[r##"Loops working at once: 9. Approaches each try makes: 3."##, concat!(
        r##"The blueprint's factory runs 10 loops with several approaches at once. Fewer cost less and"##,
        r##" take longer. Change this in Settings."##
    ), r##"Each task run may spend $5.00. The whole order may spend no limit (none is set)."##]),
    (10, 3, 0.125, 0.375, &[r##"Loops working at once: 10. Approaches each try makes: 3."##,
        r##"Each task run may spend $0.38. The whole order may spend $0.12."##]),
    (10, 3, 2.675, 2.5, &[r##"Loops working at once: 10. Approaches each try makes: 3."##,
        r##"Each task run may spend $2.50. The whole order may spend $2.67."##]),
    (10, 3, -1.0, -1.0, &[r##"Loops working at once: 10. Approaches each try makes: 3."##,
        r##"Each task run may spend $-1.00. The whole order may spend no limit (none is set)."##]),
    (10, 4, 0.005, 0.0, &[r##"Loops working at once: 10. Approaches each try makes: 4."##,
        r##"Each task run may spend $0.00. The whole order may spend $0.01."##]),
    (1, 1, 1000000.0, 0.001, &[r##"Loops working at once: 1. Approaches each try makes: 1."##, concat!(
        r##"The blueprint's factory runs 10 loops with several approaches at once. Fewer cost less and"##,
        r##" take longer. Change this in Settings."##
    ), r##"Each task run may spend $0.00. The whole order may spend $1000000.00."##]),
    (12, 3, 0.0, 1234.5678, &[r##"Loops working at once: 12. Approaches each try makes: 3."##,
        r##"Each task run may spend $1234.57. The whole order may spend no limit (none is set)."##]),
];

/// (body, expected json.dumps of the form, or the error text as "ERR: " and the error).
const ORDER_CASES: &[(&str, &str)] = &[
    (r##"{}"##, concat!(
        r##"{"name": "Order 1 \u2014 Llama 3.1 8B", "model": "meta-llama/Llama-3.1-8B", "decoding": "g"##,
        r##"reedy", "budget_usd": null, "adapters_allowed": false, "notes": "", "preset": "order1", "t"##,
        r##"argets": {"tokens_per_s": 20000, "context_len": 131072, "users_per_chip": 1, "tokens_per_j"##,
        r##"": null, "accuracy_floor": 0.99}, "process_candidates": [], "give_up_first": ["users per c"##,
        r##"hip", "tokens/J", "context length", "tokens/s"], "model_path": null}"##
    )),
    (r##"null"##, concat!(
        r##"{"name": "Order 1 \u2014 Llama 3.1 8B", "model": "meta-llama/Llama-3.1-8B", "decoding": "g"##,
        r##"reedy", "budget_usd": null, "adapters_allowed": false, "notes": "", "preset": "order1", "t"##,
        r##"argets": {"tokens_per_s": 20000, "context_len": 131072, "users_per_chip": 1, "tokens_per_j"##,
        r##"": null, "accuracy_floor": 0.99}, "process_candidates": [], "give_up_first": ["users per c"##,
        r##"hip", "tokens/J", "context length", "tokens/s"], "model_path": null}"##
    )),
    (r##"{"preset": "pilot"}"##, concat!(
        r##"{"name": "Pilot \u2014 tiny model on IHP SG13G2", "model": "roneneldan/TinyStories-1M", "d"##,
        r##"ecoding": "greedy", "budget_usd": null, "adapters_allowed": false, "notes": "", "preset": "##,
        r##""pilot", "targets": {"tokens_per_s": 1000, "context_len": 256, "users_per_chip": 1, "token"##,
        r##"s_per_j": null, "accuracy_floor": 0.99}, "process_candidates": ["IHP SG13G2 (open PDK)"], "##,
        r##""give_up_first": ["tokens/s", "context length"], "model_path": null}"##
    )),
    (r##"{"preset": "nope"}"##, r##"ERR: There is no preset named 'nope'. Use order1 or pilot."##),
    (r##"{"preset": ""}"##, concat!(
        r##"{"name": "Order 1 \u2014 Llama 3.1 8B", "model": "meta-llama/Llama-3.1-8B", "decoding": "g"##,
        r##"reedy", "budget_usd": null, "adapters_allowed": false, "notes": "", "preset": "order1", "t"##,
        r##"argets": {"tokens_per_s": 20000, "context_len": 131072, "users_per_chip": 1, "tokens_per_j"##,
        r##"": null, "accuracy_floor": 0.99}, "process_candidates": [], "give_up_first": ["users per c"##,
        r##"hip", "tokens/J", "context length", "tokens/s"], "model_path": null}"##
    )),
    (r##"{"preset": 5}"##, r##"ERR: There is no preset named 5. Use order1 or pilot."##),
    (r##"{"preset": null}"##, concat!(
        r##"{"name": "Order 1 \u2014 Llama 3.1 8B", "model": "meta-llama/Llama-3.1-8B", "decoding": "g"##,
        r##"reedy", "budget_usd": null, "adapters_allowed": false, "notes": "", "preset": "order1", "t"##,
        r##"argets": {"tokens_per_s": 20000, "context_len": 131072, "users_per_chip": 1, "tokens_per_j"##,
        r##"": null, "accuracy_floor": 0.99}, "process_candidates": [], "give_up_first": ["users per c"##,
        r##"hip", "tokens/J", "context length", "tokens/s"], "model_path": null}"##
    )),
    (r##"{"preset": "pilot", "targets": {"tokens_per_s": "x"}}"##, r##"ERR: targets.tokens_per_s must be a number above 0."##),
    (r##"{"preset": "pilot", "targets": {"accuracy_floor": 1}}"##, concat!(
        r##"{"name": "Pilot \u2014 tiny model on IHP SG13G2", "model": "roneneldan/TinyStories-1M", "d"##,
        r##"ecoding": "greedy", "budget_usd": null, "adapters_allowed": false, "notes": "", "preset": "##,
        r##""pilot", "targets": {"tokens_per_s": 1000, "context_len": 256, "users_per_chip": 1, "token"##,
        r##"s_per_j": null, "accuracy_floor": 1}, "process_candidates": ["IHP SG13G2 (open PDK)"], "gi"##,
        r##"ve_up_first": ["tokens/s", "context length"], "model_path": null}"##
    )),
    (r##"{"preset": "pilot", "targets": {"context_len": 2.0}}"##, concat!(
        r##"{"name": "Pilot \u2014 tiny model on IHP SG13G2", "model": "roneneldan/TinyStories-1M", "d"##,
        r##"ecoding": "greedy", "budget_usd": null, "adapters_allowed": false, "notes": "", "preset": "##,
        r##""pilot", "targets": {"tokens_per_s": 1000, "context_len": 2, "users_per_chip": 1, "tokens_"##,
        r##"per_j": null, "accuracy_floor": 0.99}, "process_candidates": ["IHP SG13G2 (open PDK)"], "g"##,
        r##"ive_up_first": ["tokens/s", "context length"], "model_path": null}"##
    )),
    (r##"{"preset": "pilot", "targets": {"tokens_per_j": null}}"##, concat!(
        r##"{"name": "Pilot \u2014 tiny model on IHP SG13G2", "model": "roneneldan/TinyStories-1M", "d"##,
        r##"ecoding": "greedy", "budget_usd": null, "adapters_allowed": false, "notes": "", "preset": "##,
        r##""pilot", "targets": {"tokens_per_s": 1000, "context_len": 256, "users_per_chip": 1, "token"##,
        r##"s_per_j": null, "accuracy_floor": 0.99}, "process_candidates": ["IHP SG13G2 (open PDK)"], "##,
        r##""give_up_first": ["tokens/s", "context length"], "model_path": null}"##
    )),
    (r##"{"preset": "pilot", "targets": {"extra": "keep", "users_per_chip": 2}}"##, concat!(
        r##"{"name": "Pilot \u2014 tiny model on IHP SG13G2", "model": "roneneldan/TinyStories-1M", "d"##,
        r##"ecoding": "greedy", "budget_usd": null, "adapters_allowed": false, "notes": "", "preset": "##,
        r##""pilot", "targets": {"tokens_per_s": 1000, "context_len": 256, "users_per_chip": 2, "token"##,
        r##"s_per_j": null, "accuracy_floor": 0.99, "extra": "keep"}, "process_candidates": ["IHP SG13"##,
        r##"G2 (open PDK)"], "give_up_first": ["tokens/s", "context length"], "model_path": null}"##
    )),
    (r##"{"preset": "pilot", "targets": null}"##, concat!(
        r##"{"name": "Pilot \u2014 tiny model on IHP SG13G2", "model": "roneneldan/TinyStories-1M", "d"##,
        r##"ecoding": "greedy", "budget_usd": null, "adapters_allowed": false, "notes": "", "preset": "##,
        r##""pilot", "targets": {"tokens_per_s": 1000, "context_len": 256, "users_per_chip": 1, "token"##,
        r##"s_per_j": null, "accuracy_floor": 0.99}, "process_candidates": ["IHP SG13G2 (open PDK)"], "##,
        r##""give_up_first": ["tokens/s", "context length"], "model_path": null}"##
    )),
    (r##"{"preset": "pilot", "targets": {"accuracy_floor": 2}}"##,
        r##"ERR: targets.accuracy_floor must be a number above 0 and at most 1."##),
    (r##"{"preset": "pilot", "budget_usd": 0}"##, r##"ERR: budget_usd must be a number above 0."##),
    (r##"{"preset": "pilot", "budget_usd": 2.5}"##, concat!(
        r##"{"name": "Pilot \u2014 tiny model on IHP SG13G2", "model": "roneneldan/TinyStories-1M", "d"##,
        r##"ecoding": "greedy", "budget_usd": 2.5, "adapters_allowed": false, "notes": "", "preset": ""##,
        r##"pilot", "targets": {"tokens_per_s": 1000, "context_len": 256, "users_per_chip": 1, "tokens"##,
        r##"_per_j": null, "accuracy_floor": 0.99}, "process_candidates": ["IHP SG13G2 (open PDK)"], ""##,
        r##"give_up_first": ["tokens/s", "context length"], "model_path": null}"##
    )),
    (r##"{"preset": "pilot", "budget_usd": ""}"##, concat!(
        r##"{"name": "Pilot \u2014 tiny model on IHP SG13G2", "model": "roneneldan/TinyStories-1M", "d"##,
        r##"ecoding": "greedy", "budget_usd": null, "adapters_allowed": false, "notes": "", "preset": "##,
        r##""pilot", "targets": {"tokens_per_s": 1000, "context_len": 256, "users_per_chip": 1, "token"##,
        r##"s_per_j": null, "accuracy_floor": 0.99}, "process_candidates": ["IHP SG13G2 (open PDK)"], "##,
        r##""give_up_first": ["tokens/s", "context length"], "model_path": null}"##
    )),
    (r##"{"preset": "pilot", "budget_usd": "lots"}"##, r##"ERR: budget_usd must be a number above 0."##),
    (r##"{"preset": "pilot", "process_candidates": "a, b\nc"}"##, concat!(
        r##"{"name": "Pilot \u2014 tiny model on IHP SG13G2", "model": "roneneldan/TinyStories-1M", "d"##,
        r##"ecoding": "greedy", "budget_usd": null, "adapters_allowed": false, "notes": "", "preset": "##,
        r##""pilot", "targets": {"tokens_per_s": 1000, "context_len": 256, "users_per_chip": 1, "token"##,
        r##"s_per_j": null, "accuracy_floor": 0.99}, "process_candidates": ["a", "b", "c"], "give_up_f"##,
        r##"irst": ["tokens/s", "context length"], "model_path": null}"##
    )),
    (r##"{"preset": "pilot", "process_candidates": null}"##, concat!(
        r##"{"name": "Pilot \u2014 tiny model on IHP SG13G2", "model": "roneneldan/TinyStories-1M", "d"##,
        r##"ecoding": "greedy", "budget_usd": null, "adapters_allowed": false, "notes": "", "preset": "##,
        r##""pilot", "targets": {"tokens_per_s": 1000, "context_len": 256, "users_per_chip": 1, "token"##,
        r##"s_per_j": null, "accuracy_floor": 0.99}, "process_candidates": ["IHP SG13G2 (open PDK)"], "##,
        r##""give_up_first": ["tokens/s", "context length"], "model_path": null}"##
    )),
    (r##"{"preset": "pilot", "process_candidates": []}"##, concat!(
        r##"{"name": "Pilot \u2014 tiny model on IHP SG13G2", "model": "roneneldan/TinyStories-1M", "d"##,
        r##"ecoding": "greedy", "budget_usd": null, "adapters_allowed": false, "notes": "", "preset": "##,
        r##""pilot", "targets": {"tokens_per_s": 1000, "context_len": 256, "users_per_chip": 1, "token"##,
        r##"s_per_j": null, "accuracy_floor": 0.99}, "process_candidates": [], "give_up_first": ["toke"##,
        r##"ns/s", "context length"], "model_path": null}"##
    )),
    (r##"{"preset": "pilot", "give_up_first": true}"##, concat!(
        r##"{"name": "Pilot \u2014 tiny model on IHP SG13G2", "model": "roneneldan/TinyStories-1M", "d"##,
        r##"ecoding": "greedy", "budget_usd": null, "adapters_allowed": false, "notes": "", "preset": "##,
        r##""pilot", "targets": {"tokens_per_s": 1000, "context_len": 256, "users_per_chip": 1, "token"##,
        r##"s_per_j": null, "accuracy_floor": 0.99}, "process_candidates": ["IHP SG13G2 (open PDK)"], "##,
        r##""give_up_first": ["users per chip", "tokens/J", "context length", "tokens/s"], "model_path"##,
        r##"": null}"##
    )),
    (r##"{"preset": "pilot", "give_up_first": false}"##, concat!(
        r##"{"name": "Pilot \u2014 tiny model on IHP SG13G2", "model": "roneneldan/TinyStories-1M", "d"##,
        r##"ecoding": "greedy", "budget_usd": null, "adapters_allowed": false, "notes": "", "preset": "##,
        r##""pilot", "targets": {"tokens_per_s": 1000, "context_len": 256, "users_per_chip": 1, "token"##,
        r##"s_per_j": null, "accuracy_floor": 0.99}, "process_candidates": ["IHP SG13G2 (open PDK)"], "##,
        r##""give_up_first": [], "model_path": null}"##
    )),
    (r##"{"preset": "order1", "give_up_first": true}"##, concat!(
        r##"{"name": "Order 1 \u2014 Llama 3.1 8B", "model": "meta-llama/Llama-3.1-8B", "decoding": "g"##,
        r##"reedy", "budget_usd": null, "adapters_allowed": false, "notes": "", "preset": "order1", "t"##,
        r##"argets": {"tokens_per_s": 20000, "context_len": 131072, "users_per_chip": 1, "tokens_per_j"##,
        r##"": null, "accuracy_floor": 0.99}, "process_candidates": [], "give_up_first": ["users per c"##,
        r##"hip", "tokens/J", "context length", "tokens/s"], "model_path": null}"##
    )),
    (r##"{"preset": "pilot", "give_up_first": "a, ,b"}"##, concat!(
        r##"{"name": "Pilot \u2014 tiny model on IHP SG13G2", "model": "roneneldan/TinyStories-1M", "d"##,
        r##"ecoding": "greedy", "budget_usd": null, "adapters_allowed": false, "notes": "", "preset": "##,
        r##""pilot", "targets": {"tokens_per_s": 1000, "context_len": 256, "users_per_chip": 1, "token"##,
        r##"s_per_j": null, "accuracy_floor": 0.99}, "process_candidates": ["IHP SG13G2 (open PDK)"], "##,
        r##""give_up_first": ["a", "b"], "model_path": null}"##
    )),
    (r##"{"preset": "pilot", "give_up_first": ["x", 1]}"##, concat!(
        r##"{"name": "Pilot \u2014 tiny model on IHP SG13G2", "model": "roneneldan/TinyStories-1M", "d"##,
        r##"ecoding": "greedy", "budget_usd": null, "adapters_allowed": false, "notes": "", "preset": "##,
        r##""pilot", "targets": {"tokens_per_s": 1000, "context_len": 256, "users_per_chip": 1, "token"##,
        r##"s_per_j": null, "accuracy_floor": 0.99}, "process_candidates": ["IHP SG13G2 (open PDK)"], "##,
        r##""give_up_first": ["x", "1"], "model_path": null}"##
    )),
    (r##"{"preset": "pilot", "give_up_first": null}"##, concat!(
        r##"{"name": "Pilot \u2014 tiny model on IHP SG13G2", "model": "roneneldan/TinyStories-1M", "d"##,
        r##"ecoding": "greedy", "budget_usd": null, "adapters_allowed": false, "notes": "", "preset": "##,
        r##""pilot", "targets": {"tokens_per_s": 1000, "context_len": 256, "users_per_chip": 1, "token"##,
        r##"s_per_j": null, "accuracy_floor": 0.99}, "process_candidates": ["IHP SG13G2 (open PDK)"], "##,
        r##""give_up_first": ["tokens/s", "context length"], "model_path": null}"##
    )),
    (r##"{"preset": "pilot", "model_path": ""}"##, concat!(
        r##"{"name": "Pilot \u2014 tiny model on IHP SG13G2", "model": "roneneldan/TinyStories-1M", "d"##,
        r##"ecoding": "greedy", "budget_usd": null, "adapters_allowed": false, "notes": "", "preset": "##,
        r##""pilot", "targets": {"tokens_per_s": 1000, "context_len": 256, "users_per_chip": 1, "token"##,
        r##"s_per_j": null, "accuracy_floor": 0.99}, "process_candidates": ["IHP SG13G2 (open PDK)"], "##,
        r##""give_up_first": ["tokens/s", "context length"], "model_path": null}"##
    )),
    (r##"{"preset": "pilot", "model_path": "   "}"##, concat!(
        r##"{"name": "Pilot \u2014 tiny model on IHP SG13G2", "model": "roneneldan/TinyStories-1M", "d"##,
        r##"ecoding": "greedy", "budget_usd": null, "adapters_allowed": false, "notes": "", "preset": "##,
        r##""pilot", "targets": {"tokens_per_s": 1000, "context_len": 256, "users_per_chip": 1, "token"##,
        r##"s_per_j": null, "accuracy_floor": 0.99}, "process_candidates": ["IHP SG13G2 (open PDK)"], "##,
        r##""give_up_first": ["tokens/s", "context length"], "model_path": null}"##
    )),
    (r##"{"preset": "pilot", "model_path": 5}"##, concat!(
        r##"{"name": "Pilot \u2014 tiny model on IHP SG13G2", "model": "roneneldan/TinyStories-1M", "d"##,
        r##"ecoding": "greedy", "budget_usd": null, "adapters_allowed": false, "notes": "", "preset": "##,
        r##""pilot", "targets": {"tokens_per_s": 1000, "context_len": 256, "users_per_chip": 1, "token"##,
        r##"s_per_j": null, "accuracy_floor": 0.99}, "process_candidates": ["IHP SG13G2 (open PDK)"], "##,
        r##""give_up_first": ["tokens/s", "context length"], "model_path": null}"##
    )),
    (r##"{"preset": "pilot", "adapters_allowed": "yes"}"##, concat!(
        r##"{"name": "Pilot \u2014 tiny model on IHP SG13G2", "model": "roneneldan/TinyStories-1M", "d"##,
        r##"ecoding": "greedy", "budget_usd": null, "adapters_allowed": true, "notes": "", "preset": ""##,
        r##"pilot", "targets": {"tokens_per_s": 1000, "context_len": 256, "users_per_chip": 1, "tokens"##,
        r##"_per_j": null, "accuracy_floor": 0.99}, "process_candidates": ["IHP SG13G2 (open PDK)"], ""##,
        r##"give_up_first": ["tokens/s", "context length"], "model_path": null}"##
    )),
    (r##"{"preset": "pilot", "adapters_allowed": 0}"##, concat!(
        r##"{"name": "Pilot \u2014 tiny model on IHP SG13G2", "model": "roneneldan/TinyStories-1M", "d"##,
        r##"ecoding": "greedy", "budget_usd": null, "adapters_allowed": false, "notes": "", "preset": "##,
        r##""pilot", "targets": {"tokens_per_s": 1000, "context_len": 256, "users_per_chip": 1, "token"##,
        r##"s_per_j": null, "accuracy_floor": 0.99}, "process_candidates": ["IHP SG13G2 (open PDK)"], "##,
        r##""give_up_first": ["tokens/s", "context length"], "model_path": null}"##
    )),
    (r##"{"preset": "pilot", "name": ""}"##, concat!(
        r##"{"name": "Pilot \u2014 tiny model on IHP SG13G2", "model": "roneneldan/TinyStories-1M", "d"##,
        r##"ecoding": "greedy", "budget_usd": null, "adapters_allowed": false, "notes": "", "preset": "##,
        r##""pilot", "targets": {"tokens_per_s": 1000, "context_len": 256, "users_per_chip": 1, "token"##,
        r##"s_per_j": null, "accuracy_floor": 0.99}, "process_candidates": ["IHP SG13G2 (open PDK)"], "##,
        r##""give_up_first": ["tokens/s", "context length"], "model_path": null}"##
    )),
    (r##"{"preset": "pilot", "name": null}"##, concat!(
        r##"{"name": "Pilot \u2014 tiny model on IHP SG13G2", "model": "roneneldan/TinyStories-1M", "d"##,
        r##"ecoding": "greedy", "budget_usd": null, "adapters_allowed": false, "notes": "", "preset": "##,
        r##""pilot", "targets": {"tokens_per_s": 1000, "context_len": 256, "users_per_chip": 1, "token"##,
        r##"s_per_j": null, "accuracy_floor": 0.99}, "process_candidates": ["IHP SG13G2 (open PDK)"], "##,
        r##""give_up_first": ["tokens/s", "context length"], "model_path": null}"##
    )),
    (r##"{"preset": "pilot", "notes": null}"##, concat!(
        r##"{"name": "Pilot \u2014 tiny model on IHP SG13G2", "model": "roneneldan/TinyStories-1M", "d"##,
        r##"ecoding": "greedy", "budget_usd": null, "adapters_allowed": false, "notes": "", "preset": "##,
        r##""pilot", "targets": {"tokens_per_s": 1000, "context_len": 256, "users_per_chip": 1, "token"##,
        r##"s_per_j": null, "accuracy_floor": 0.99}, "process_candidates": ["IHP SG13G2 (open PDK)"], "##,
        r##""give_up_first": ["tokens/s", "context length"], "model_path": null}"##
    )),
    (r##"{"preset": "pilot", "notes": 0}"##, concat!(
        r##"{"name": "Pilot \u2014 tiny model on IHP SG13G2", "model": "roneneldan/TinyStories-1M", "d"##,
        r##"ecoding": "greedy", "budget_usd": null, "adapters_allowed": false, "notes": "", "preset": "##,
        r##""pilot", "targets": {"tokens_per_s": 1000, "context_len": 256, "users_per_chip": 1, "token"##,
        r##"s_per_j": null, "accuracy_floor": 0.99}, "process_candidates": ["IHP SG13G2 (open PDK)"], "##,
        r##""give_up_first": ["tokens/s", "context length"], "model_path": null}"##
    )),
    (r##"{"preset": "pilot", "notes": "x"}"##, concat!(
        r##"{"name": "Pilot \u2014 tiny model on IHP SG13G2", "model": "roneneldan/TinyStories-1M", "d"##,
        r##"ecoding": "greedy", "budget_usd": null, "adapters_allowed": false, "notes": "x", "preset":"##,
        r##" "pilot", "targets": {"tokens_per_s": 1000, "context_len": 256, "users_per_chip": 1, "toke"##,
        r##"ns_per_j": null, "accuracy_floor": 0.99}, "process_candidates": ["IHP SG13G2 (open PDK)"],"##,
        r##" "give_up_first": ["tokens/s", "context length"], "model_path": null}"##
    )),
    (r##"{"preset": "pilot", "model": ""}"##, concat!(
        r##"{"name": "Pilot \u2014 tiny model on IHP SG13G2", "model": "", "decoding": "greedy", "budg"##,
        r##"et_usd": null, "adapters_allowed": false, "notes": "", "preset": "pilot", "targets": {"tok"##,
        r##"ens_per_s": 1000, "context_len": 256, "users_per_chip": 1, "tokens_per_j": null, "accuracy"##,
        r##"_floor": 0.99}, "process_candidates": ["IHP SG13G2 (open PDK)"], "give_up_first": ["tokens"##,
        r##"/s", "context length"], "model_path": null}"##
    )),
    (r##"{"preset": "pilot", "decoding": "sample", "name": "Mine"}"##, concat!(
        r##"{"name": "Mine", "model": "roneneldan/TinyStories-1M", "decoding": "sample", "budget_usd":"##,
        r##" null, "adapters_allowed": false, "notes": "", "preset": "pilot", "targets": {"tokens_per_"##,
        r##"s": 1000, "context_len": 256, "users_per_chip": 1, "tokens_per_j": null, "accuracy_floor":"##,
        r##" 0.99}, "process_candidates": ["IHP SG13G2 (open PDK)"], "give_up_first": ["tokens/s", "co"##,
        r##"ntext length"], "model_path": null}"##
    )),
    (r##"{"preset": "pilot", "targets": {"tokens_per_s": 0}}"##, r##"ERR: targets.tokens_per_s must be a number above 0."##),
    (r##"{"preset": "pilot", "targets": {"tokens_per_s": 12.5}}"##, concat!(
        r##"{"name": "Pilot \u2014 tiny model on IHP SG13G2", "model": "roneneldan/TinyStories-1M", "d"##,
        r##"ecoding": "greedy", "budget_usd": null, "adapters_allowed": false, "notes": "", "preset": "##,
        r##""pilot", "targets": {"tokens_per_s": 12.5, "context_len": 256, "users_per_chip": 1, "token"##,
        r##"s_per_j": null, "accuracy_floor": 0.99}, "process_candidates": ["IHP SG13G2 (open PDK)"], "##,
        r##""give_up_first": ["tokens/s", "context length"], "model_path": null}"##
    )),
    (r##"{"preset": "pilot", "budget_usd": 0.0001}"##, concat!(
        r##"{"name": "Pilot \u2014 tiny model on IHP SG13G2", "model": "roneneldan/TinyStories-1M", "d"##,
        r##"ecoding": "greedy", "budget_usd": 0.0001, "adapters_allowed": false, "notes": "", "preset""##,
        r##": "pilot", "targets": {"tokens_per_s": 1000, "context_len": 256, "users_per_chip": 1, "tok"##,
        r##"ens_per_j": null, "accuracy_floor": 0.99}, "process_candidates": ["IHP SG13G2 (open PDK)"]"##,
        r##", "give_up_first": ["tokens/s", "context length"], "model_path": null}"##
    )),
    (r##"{"preset": "pilot", "budget_usd": true}"##, r##"ERR: budget_usd must be a number above 0."##),
    (r##"{"preset": "pilot", "budget_usd": [1]}"##, r##"ERR: budget_usd must be a number above 0."##),
    (r##"{"preset": "pilot", "process_candidates": 5}"##, r##"ERR: 'int' object is not iterable"##),
    (r##"{"preset": "pilot", "give_up_first": 5}"##, r##"ERR: 'int' object is not iterable"##),
    (r##"{"preset": "pilot", "give_up_first": {"a": 1}}"##, concat!(
        r##"{"name": "Pilot \u2014 tiny model on IHP SG13G2", "model": "roneneldan/TinyStories-1M", "d"##,
        r##"ecoding": "greedy", "budget_usd": null, "adapters_allowed": false, "notes": "", "preset": "##,
        r##""pilot", "targets": {"tokens_per_s": 1000, "context_len": 256, "users_per_chip": 1, "token"##,
        r##"s_per_j": null, "accuracy_floor": 0.99}, "process_candidates": ["IHP SG13G2 (open PDK)"], "##,
        r##""give_up_first": ["a"], "model_path": null}"##
    )),
    (r##"{"preset": "order1"}"##, concat!(
        r##"{"name": "Order 1 \u2014 Llama 3.1 8B", "model": "meta-llama/Llama-3.1-8B", "decoding": "g"##,
        r##"reedy", "budget_usd": null, "adapters_allowed": false, "notes": "", "preset": "order1", "t"##,
        r##"argets": {"tokens_per_s": 20000, "context_len": 131072, "users_per_chip": 1, "tokens_per_j"##,
        r##"": null, "accuracy_floor": 0.99}, "process_candidates": [], "give_up_first": ["users per c"##,
        r##"hip", "tokens/J", "context length", "tokens/s"], "model_path": null}"##
    )),
];

const EXPECTED_FEWER_NOTE: &str = concat!(
    r##"The blueprint's factory runs 10 loops with several approaches at once. Fewer cost less and"##,
    r##" take longer. Change this in Settings."##
);
const EXPECTED_GIVE_UP: [&str; 4] = ["users per chip", "tokens/J", "context length", "tokens/s"];


/// order1() and pilot() as json.dumps printed them in factory/presets.py.
const ORDER1_JSON: &str = concat!(
    r##"{"name": "Order 1 \u2014 Llama 3.1 8B", "preset": "order1", "model": "meta-llama/Llama-3.1"##,
    r##"-8B", "decoding": "greedy", "targets": {"tokens_per_s": 20000, "context_len": 131072, "use"##,
    r##"rs_per_chip": 1, "tokens_per_j": null, "accuracy_floor": 0.99}, "budget_usd": null, "proce"##,
    r##"ss_candidates": [], "adapters_allowed": false, "give_up_first": ["users per chip", "tokens"##,
    r##"/J", "context length", "tokens/s"], "notes": ""}"##
);
const PILOT_JSON: &str = concat!(
    r##"{"name": "Pilot \u2014 tiny model on IHP SG13G2", "preset": "pilot", "model": "roneneldan/"##,
    r##"TinyStories-1M", "decoding": "greedy", "targets": {"tokens_per_s": 1000, "context_len": 25"##,
    r##"6, "users_per_chip": 1, "tokens_per_j": null, "accuracy_floor": 0.99}, "budget_usd": null,"##,
    r##" "process_candidates": ["IHP SG13G2 (open PDK)"], "adapters_allowed": false, "give_up_firs"##,
    r##"t": ["tokens/s", "context length"], "notes": ""}"##
);

/// The live settings preset, as factory/presets.py has it.
fn live_settings() -> Settings {
    settings_preset("live").expect("live is a preset")
}

#[test]
fn test_fewer_note_and_give_up_order_match_python() {
    assert_eq!(FEWER_NOTE, EXPECTED_FEWER_NOTE);
    assert_eq!(GIVE_UP_ORDER, EXPECTED_GIVE_UP);
}

#[test]
fn test_number_branches_match_python() {
    for (input, low, high, whole, expected) in NUMBER_CASES {
        let value: Value = serde_json::from_str(input).unwrap();
        let got = number("field", &value, *low, *high, *whole);
        match (got, expected.strip_prefix("ERR: ")) {
            (Ok(v), None) => assert_eq!(py::dumps(&v), *expected, "number({input}, {low}, {high:?}, {whole})"),
            (Err(e), Some(text)) => assert_eq!(e.to_string(), text, "number({input}, {low}, {high:?}, {whole})"),
            (got, _) => panic!("number({input}, {low}, {high:?}, {whole}) gave {got:?}, Python gave {expected}"),
        }
    }
}

#[test]
fn test_split_candidates_match_python() {
    for (input, expected) in SPLIT_CASES {
        let value: Value = serde_json::from_str(input).unwrap();
        match (split_candidates(&value), expected.strip_prefix("ERR: ")) {
            (Ok(list), None) => assert_eq!(py::dumps(&json!(list)), *expected, "split_candidates({input})"),
            (Err(e), Some(text)) => assert_eq!(e.to_string(), text, "split_candidates({input})"),
            (got, _) => panic!("split_candidates({input}) gave {got:?}, Python gave {expected}"),
        }
    }
}

#[test]
fn test_start_lines_match_python() {
    for (pool, approaches, order_cap, cap, expected) in START_CASES {
        let mut settings = Settings::default();
        settings.pool_size = *pool;
        settings.approaches = *approaches;
        settings.order_cap_usd = *order_cap;
        settings.cap_usd = *cap;
        assert_eq!(start_lines(&settings), expected.to_vec(), "start_lines({pool}, {approaches}, {order_cap}, {cap})");
    }
}

#[test]
fn test_start_lines_say_one_after_another_only_for_several_approaches_in_turn() {
    let mut settings = Settings::default();
    settings.pool_size = 10;
    settings.approaches = 3;
    settings.cap_usd = 5.0;
    settings.approaches_in_turn = true;
    assert_eq!(start_lines(&settings)[0], "Loops working at once: 10. Approaches each try makes: 3, one after another.");
    settings.approaches = 1;
    assert_eq!(start_lines(&settings)[0], "Loops working at once: 10. Approaches each try makes: 1.");
    settings.approaches = 3;
    settings.approaches_in_turn = false;
    assert_eq!(start_lines(&settings)[0], "Loops working at once: 10. Approaches each try makes: 3.");
}

#[test]
fn test_order_form_matches_python() {
    for (body, expected) in ORDER_CASES {
        let value: Value = serde_json::from_str(body).unwrap();
        match (order_form(&value), expected.strip_prefix("ERR: ")) {
            (Ok(form), None) => assert_eq!(py::dumps(&form), *expected, "order_form({body})"),
            (Err(e), Some(text)) => assert_eq!(e.to_string(), text, "order_form({body})"),
            (got, _) => panic!("order_form({body}) gave {got:?}, Python gave {expected}"),
        }
    }
}

#[test]
fn test_order_form_error_kinds() {
    let no_preset = order_form(&json!({"preset": "nope"})).unwrap_err();
    assert_eq!(no_preset.kind(), "ValueError");
    let not_iterable = order_form(&json!({"preset": "pilot", "give_up_first": 5})).unwrap_err();
    assert_eq!(not_iterable.kind(), "Error");
    assert_eq!(not_iterable.to_string(), "'int' object is not iterable");
}

#[test]
fn test_settings_presets() {
    assert_eq!(settings_preset("dryrun").unwrap(), Settings::default());
    assert!(settings_preset("moon").is_none());
    let live = live_settings();
    assert_eq!(live.pool_size, 3);
    assert_eq!(live.approaches, 1);
    assert_eq!(live.cap_usd, 5.0);
    assert_eq!(live.order_cap_usd, 50.0);
    assert_eq!(live.foundry, "manual");
    assert!(!live.autostart);
    assert!(live.approaches_in_turn);
    assert_eq!(live.maker.model.as_deref(), Some("opus"));
    assert_eq!(live.council.len(), 3);
}

#[test]
fn test_order1_and_pilot_are_the_python_presets() {
    let want_order1: Value = serde_json::from_str(ORDER1_JSON).unwrap();
    let want_pilot: Value = serde_json::from_str(PILOT_JSON).unwrap();
    assert_eq!(order1(), want_order1);
    assert_eq!(pilot(), want_pilot);
}

#[test]
fn test_presets_model_path_and_give_up_string() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().to_string_lossy().to_string();
    let none = order_form(&json!({"preset": "pilot"})).unwrap();
    assert!(none["model_path"].is_null());
    let form = order_form(&json!({"preset": "pilot", "model_path": format!("  {folder}  "), "give_up_first": "tokens/s, notes"}))
        .unwrap();
    assert_eq!(form["model_path"], folder.as_str());
    assert_eq!(form["give_up_first"], json!(["tokens/s", "notes"]));
    let missing = dir.path().join("missing");
    let err = order_form(&json!({"preset": "pilot", "model_path": missing.to_string_lossy()})).unwrap_err();
    assert_eq!(err.kind(), "ValueError");
    assert!(err.to_string().starts_with("There is no folder at "));
}

