#!/usr/bin/env python3
"""Source of truth for the Parallel Analog Chip Factory page.

Writes data.json next to this file and checks it: every need exists, the hard needs form no cycle,
the example snapshot is consistent (a blocked task has an unfinished need, a ready or active task has none),
and the counts the page shows add up.

usage: python3 make_data.py [--quiet]
"""
import json, os, sys
from collections import defaultdict

HERE = os.path.dirname(os.path.abspath(__file__))

meta = {
    "name": "Parallel Analog Chip Factory",
    "version": "parallel draft 0.2",
    "date": "2026-12-07",
    "basedOn": "Analog Chip Factory, shape draft 0.8",
    "thesis": "The same factory, regrouped so work runs side by side. A trained PyTorch model such as Llama 3.1 8B goes in and is never retrained. One GDSII file per die comes out, for a fully analog, clockless chip. The factory ends when the foundry accepts those files: fabrication and everything after it are out of scope.",
    "output": {"name": "GDSII", "text": "One signed file per die, accepted by the foundry's tapeout check. The finish line."},
    "finished": "Every task is done. The foundry accepted the signed GDSII files, so order 1 is a printable chip.",
    "how": "The 12 stations become 4 stages that follow the analog design flow up to tape-out. Every task is one loop with its test inside it. A task starts the moment what it needs is on the shared pages, so most of the factory runs at once.",
    "example": "Example run of order 1: Llama 3.1 8B at 20,000 tokens/s per user. The task states and timings are an example, not a real run.",
    "graphNote": "Lanes: one workstream each. Columns: dependency step. Hover or focus a task to see its links; click it for focus mode.",
    "views": {
        "graph": {"eyebrow": "Work graph · example run of order 1", "title": "Every task, and what it waits for",
                  "lede": "{tasks} tasks in {stages} stages, {steps} dependency steps deep, with up to {widest} able to run at once. A lock means a task needs another task's result before it can start. Every other task starts the minute a loop is free. Hover a task to see where its result goes."},
        "factory": {"eyebrow": "Factory", "title": "Four stages on six shared pages",
                    "lede": "The 12 stations regrouped by what can run at once, in the order of the analog design flow, ending at the signed file the foundry accepts. Tasks read and write the shared pages. The work graph watches the pages, opens locks and hands ready tasks to free loops."},
        "loop": {"eyebrow": "Task loop", "title": "How every task runs, test included",
                 "lede": "Every task, from tracing the model to handing the signed files to the foundry, is the same loop. A checker writes the test before the maker starts, and a task posts its result only once its own test passes."},
        "pages": {"eyebrow": "Shared pages", "title": "Six pages are the only wires",
                  "lede": "Tasks never call each other. Each one reads what it needs from the pages and writes its results back, and a new number on a page is what opens the next lock."},
    },
}

# The analog design flow from the Analog IC Design Flow page: its first 12 stages in 3 phases, ending at tape-out.
# Its last phase (fabrication, packaging, silicon validation, qualification) is out of scope.
phases = [
    {"id": "circuit", "name": "Circuit design", "flow": [1, 4], "desc": "Decide what to build and prove it in simulation"},
    {"id": "physical", "name": "Physical design", "flow": [5, 8], "desc": "Draw the mask shapes and prove they still work"},
    {"id": "assembly", "name": "Chip assembly and tape-out", "flow": [9, 12], "desc": "Assemble the dies, verify them, hand the files to the foundry"},
]
flow = [
    {"n": 1, "name": "Specification", "phase": "circuit"},
    {"n": 2, "name": "Architecture", "phase": "circuit"},
    {"n": 3, "name": "Schematic design", "phase": "circuit"},
    {"n": 4, "name": "Pre-layout simulation", "phase": "circuit"},
    {"n": 5, "name": "Layout", "phase": "physical"},
    {"n": 6, "name": "DRC and LVS", "phase": "physical"},
    {"n": 7, "name": "Parasitic extraction", "phase": "physical"},
    {"n": 8, "name": "Post-layout simulation", "phase": "physical"},
    {"n": 9, "name": "Chip integration", "phase": "assembly"},
    {"n": 10, "name": "Full-chip verification", "phase": "assembly"},
    {"n": 11, "name": "Sign-off", "phase": "assembly"},
    {"n": 12, "name": "Tape-out", "phase": "assembly"},
]

stages = [
    {"id": "spec", "n": 1, "name": "Specification", "short": "Spec", "flow": [1, 1], "phases": ["circuit"],
     "question": "What must the chip reproduce, on which process, and does physics allow it?",
     "was": ["reference"],
     "why": "Reference stays one stage, and it now also asks whether the order is possible before any circuit is drawn: how fidelity is scored, whether the untouched model bears analog noise, which process and mask-set weight cell, the operating envelope, test access and yield, cost and rights. The whole tool flow is proven on the chosen kit before any block is drawn. Most tasks need only the order, so they start together. The spec is frozen with a change rule before the plan is picked, and Architecture's sweeps start as soon as the trace and the scorecard pass.",
     "lanes": [{"id": "model", "name": "Model and targets"}, {"id": "tests", "name": "Reference and tests"},
               {"id": "process", "name": "Process and physics"}, {"id": "program", "name": "Program and risk"}]},
    {"id": "arch", "n": 2, "name": "Architecture", "short": "Architecture", "flow": [2, 2], "phases": ["circuit"],
     "question": "Which chip, and how much error, power, area and time does each block get?",
     "was": ["tolerance", "mapping", "timing"],
     "why": "Tolerance, Mapping and Timing all split one budget: error, power, area and time per block. As three stations each waited on the others and redid work when one moved. As one stage, five layer sweeps and three chip plans run side by side, and the plan is picked once the allowances land.",
     "lanes": [{"id": "error", "name": "Error budget"}, {"id": "plan", "name": "Chip plan"}, {"id": "time", "name": "Time and events"}]},
    {"id": "blocks", "n": 3, "name": "Block design", "short": "Blocks", "flow": [3, 8], "phases": ["circuit", "physical"],
     "question": "Does every block meet its spec once it is drawn?",
     "was": ["circuits", "layout", "lab"],
     "why": "Each block runs its own chain from schematic to extracted layout, so no block waits for every schematic to freeze. Circuits and Layout become two tasks in the same lane. The lab benches become lab tasks that start as soon as the process kits arrive, on the blocks no library entry covers. Every layout passes DRC, LVS, electromigration and aging on its extracted netlist, and refits the fast model the chip simulator is built from.",
     "lanes": [{"id": "arrays", "name": "Weight arrays"}, {"id": "attn", "name": "Attention and KV memory"},
               {"id": "elem", "name": "Norm, SiLU and RoPE"}, {"id": "tokenio", "name": "Token in and out"},
               {"id": "restore", "name": "Signal restore"}, {"id": "timing", "name": "Timing circuits"},
               {"id": "bias", "name": "Bias, references and power"}, {"id": "link", "name": "Links between dies"},
               {"id": "dft", "name": "Test access and trims"}]},
    {"id": "chip", "n": 4, "name": "Chip assembly and tape-out", "short": "Chip", "flow": [9, 12], "phases": ["assembly"],
     "question": "Do the dies work together, and is each GDSII ready for the foundry?",
     "was": ["pins", "chip", "signoff", "proof", "handoff", "silicon"],
     "why": "Pins, Chip, Signoff, Proof and Handoff all work on the same assembled dies. The pad ring starts once the tool flow is proven on the kit. Full-chip verification runs inside the assembly task's own test, and defect simulation runs beside it block by block. Only the final prediction remains its own task, the tapeout signature sits between it and the files, and the foundry's acceptance is the finish line.",
     "lanes": [{"id": "pins", "name": "Pins and package"}, {"id": "assembly", "name": "Assembly"}, {"id": "tapeout", "name": "Tape-out"}]},
]

# The 12 stations of the Analog Chip Factory (shape draft 0.8) and where each one went.
old = [
    {"id": "reference", "n": 1, "name": "Reference", "to": "spec", "also": [], "how": "Its four steps become four tasks, joined by new ones that check the order is possible before any circuit."},
    {"id": "tolerance", "n": 2, "name": "Tolerance", "to": "arch", "also": [], "how": "Five layer sweeps in parallel, then allowances and rounding."},
    {"id": "mapping", "n": 3, "name": "Mapping", "to": "arch", "also": [], "how": "Three unlike chip plans in parallel, then one pick."},
    {"id": "timing", "n": 4, "name": "Timing", "to": "arch", "also": ["blocks"], "how": "The time split joins the plan pick; its circuits join Block design."},
    {"id": "circuits", "n": 5, "name": "Circuits", "to": "blocks", "also": [], "how": "One circuit task per block family, all at once."},
    {"id": "layout", "n": 6, "name": "Layout", "to": "blocks", "also": [], "how": "Each block's layout follows its own circuit, not every circuit."},
    {"id": "pins", "n": 7, "name": "Pins", "to": "chip", "also": [], "how": "The pad ring starts once the kit is up; the package plan follows the plan."},
    {"id": "chip", "n": 8, "name": "Chip", "to": "chip", "also": ["blocks"], "how": "Floorplan starts on estimates; bias, reset and power circuits move to the start of Block design."},
    {"id": "signoff", "n": 9, "name": "Signoff", "to": "chip", "also": [], "how": "Fill, seal and the foundry deck run beside the prediction."},
    {"id": "proof", "n": 10, "name": "Proof", "to": "chip", "also": ["spec", "arch", "blocks"], "how": "Its checks move inside every loop; the locked prediction stays."},
    {"id": "handoff", "n": 11, "name": "Handoff", "to": "chip", "also": [], "how": "The upload follows the signature, and the foundry's acceptance is the finish line."},
    {"id": "silicon", "n": 12, "name": "Silicon", "to": "chip", "also": [], "how": "Fab, packaging and measurement are out of scope. Its test plan stays, as test access in the dies proven by defect simulation."},
]
old_lab = {"id": "lab", "n": None, "name": "Lab benches", "to": "blocks", "also": [], "how": "One bench per station becomes a lab task in the lane that needs it."}

pages = [
    {"id": "orders", "name": "Orders", "holds": "One page per order: every number in the design, the rung under it, and what it was built on. Plans, budgets, block specs, layouts and GDSII checksums live here.",
     "rule": "A task writes its own numbers and reads everyone else's. A new number is what opens a lock."},
    {"id": "tests", "name": "Tests", "holds": "What every task's test runs: reference outputs, hidden prompts, testbenches, locked predictions, and how far each rung has been off.",
     "rule": "Checkers write a test before the maker starts. Makers run tests and never read the hidden part. Only the council changes a pass band."},
    {"id": "library", "name": "Library", "holds": "Validated blocks, each at the rung it was proven at and nothing higher.",
     "rule": "A block that passes its task's test is offered here. One check decides."},
    {"id": "requests", "name": "Requests", "holds": "What the factory is missing: a block, a tool, an answer or a test.",
     "rule": "Any task may open one. A request becomes a lab task. No request goes to a person."},
    {"id": "journal", "name": "Journal", "holds": "Findings that can be rerun, and every case that broke a test.",
     "rule": "A failed try writes the case that broke it, and that case becomes a test. Duplicates merge."},
    {"id": "tools", "name": "Tools", "holds": "The scripts and wrappers tasks run, from trace-model to submit-tapeout.",
     "rule": "A task may change a tool it uses, except the rulers that judge it. Rulers change only by council vote."},
]

coordination = [
    {"id": "unlock", "name": "Unlock", "text": "A task's lock opens when every input it needs is on the pages. Nobody hands it over."},
    {"id": "claim", "name": "Claim", "text": "A free loop takes the top task on the ready list on a lease. If the loop dies, the lease runs out and another loop takes it."},
    {"id": "stale", "name": "Stale", "text": "Every result lists the numbers it stands on. When one of them moves, the result reruns."},
    {"id": "decide", "name": "Decide", "text": "A number decides if one exists. Otherwise the council votes and keeps the dissent as a tripwire."},
    {"id": "cap", "name": "Cap", "text": "Every task carries a spend cap. When it runs out, the council chooses more budget, another approach, the fallback, or parking the order."},
]

rules = [
    {"id": "P1", "title": "One task, one loop", "text": "Every task is one loop that writes its test first, makes, tests and posts. Testing happens inside the loop, so no later stage waits to check it."},
    {"id": "P2", "title": "A lock means a real input", "text": "A task waits only for the results it cannot start without. Everything else starts the minute it can."},
    {"id": "P3", "title": "Start on a guess where you can", "text": "A dashed input is used when it lands. Until then the task runs on an estimate and reruns when the real number arrives."},
    {"id": "P4", "title": "Pages are the only wires", "text": "Tasks never call each other. They read and write six shared pages, and the work graph watches the pages to open locks."},
    {"id": "P5", "title": "The maker never holds the ruler", "text": "A checker from another model family writes each test, with a hidden part, and runs it with tools the maker cannot change."},
    {"id": "P6", "title": "When a number moves, what stands on it reruns", "text": "Results list their inputs, so rework finds its own way back."},
    {"id": "P7", "title": "A number decides, then the council", "text": "Where no number can decide, the council votes and keeps the strongest losing argument as a tripwire."},
    {"id": "P8", "title": "Two signatures", "text": "A person places the order, signs for the process kits and tools, and signs the tapeout. Nothing else waits for anyone."},
    {"id": "P9", "title": "The model is never retrained", "text": "Only folds that keep the function, and rounding inside the allowance. Noise, mismatch and defects are met with circuits, trims and spare copies."},
]

rungs = [
    {"id": "ref", "badge": "R", "name": "reference", "text": "The model in PyTorch. Exact, and the answer key for everything else."},
    {"id": "guess", "badge": "G", "name": "guess", "text": "An estimate: a datasheet, a calculation, a trial layout. Replaced as soon as anything better exists."},
    {"id": "model", "badge": "M", "name": "model", "text": "A fast model of the chip's errors or of the whole chip, built from fitted block models."},
    {"id": "spice", "badge": "S", "name": "SPICE", "text": "Transistor-level simulation across corners, mismatch and noise."},
    {"id": "layout", "badge": "L", "name": "layout", "text": "SPICE again, on netlists extracted from the drawn layout. The highest rung before silicon, which is out of scope."},
]

oracles = [
    {"id": "exact", "text": "Bit for bit, or reruns exactly from its seed."},
    {"id": "rule deck", "text": "The foundry's or package maker's rules. Zero violations."},
    {"id": "inside a band", "text": "Every number inside its spec, with margin."},
    {"id": "share that passes", "text": "Over many seeds or dies, enough of them clear the floor."},
    {"id": "judgment", "text": "A red team from another model family tries to break the claim."},
]

kinds = [
    {"id": "make", "name": "make", "text": "A maker loop builds it and a checker tests it, inside the same loop."},
    {"id": "lab", "name": "lab", "text": "Research on a block no library entry covers yet. Starts as soon as the process kits arrive and offers what passes to the library."},
    {"id": "outside", "name": "outside", "text": "Done by the foundry, which reruns its own checks on the signed files and decides nothing about the design. Its acceptance ends the order."},
    {"id": "person", "name": "person", "text": "Waits for a person. Only two signatures hold anything up: access to the process kits early, and the tapeout late."},
]

statuses = [
    {"id": "done", "name": "done"},
    {"id": "active", "name": "active", "text": "On a lease: a loop is making it or testing it."},
    {"id": "ready", "name": "ready", "text": "Every input it needs is on the pages. Waiting for a free loop."},
    {"id": "blocked", "name": "blocked", "text": "Locked until the tasks it needs are done."},
    {"id": "person", "name": "needs a person"},
]

loop = {
    "steps": [
        {"id": "locked", "name": "Locked", "box": "Waits for its inputs", "text": "Waits for every input it needs.", "role": "graph"},
        {"id": "ready", "name": "Ready", "box": "Lock open, ranked", "text": "Lock open. Ranked by how long a chain still hangs on it.", "role": "graph"},
        {"id": "claim", "name": "Claim", "box": "A free loop takes a lease", "text": "A free loop takes it on a lease.", "role": "maker"},
        {"id": "read", "name": "Read", "box": "Inputs from the pages", "text": "Its inputs from the pages.", "role": "maker"},
        {"id": "testfirst", "name": "Write the test", "box": "A checker writes it first", "text": "A checker from another model family writes it first, hidden part included.", "role": "checker"},
        {"id": "make", "name": "Make", "box": "Unlike approaches at once", "text": "Several unlike approaches at once, each in its own worktree.", "role": "maker"},
        {"id": "test", "name": "Test", "box": "Open and hidden parts", "text": "Open and hidden parts, at the task's rung. The checker runs it.", "role": "checker"},
        {"id": "post", "name": "Post", "box": "Result and rung to pages", "text": "Result, rung and inputs go to the pages.", "role": "maker"},
        {"id": "unlock", "name": "Unlock", "box": "Dependents open locks", "text": "The tasks that need it open their locks.", "role": "graph"},
    ],
    "branches": [
        {"id": "journal", "name": "Journal", "short": "the case that broke it", "from": "test", "to": "make", "text": "A failed try writes the case that broke it. That case becomes a test, and the loop tries again with a fresh context."},
        {"id": "council", "name": "Council", "short": "at the spend cap", "from": "journal", "text": "At the spend cap: more budget, another approach, the fallback, or park the order."},
        {"id": "request", "name": "Request", "short": "a missing block or tool", "from": "make", "text": "A missing block or tool becomes a lab task."},
        {"id": "stale", "name": "Stale", "short": "an input moved", "from": "pages", "to": "ready", "text": "An input it stands on moved. The task goes back on the ready list."},
    ],
    "roles": [
        {"id": "graph", "name": "Work graph", "text": "Watches the pages, opens locks, ranks the ready list. It holds no opinions."},
        {"id": "maker", "name": "Maker loop", "text": "Takes one task on a lease and builds it."},
        {"id": "checker", "name": "Checker", "text": "Another model family. Writes and runs the test; the maker cannot change it."},
        {"id": "council", "name": "Council", "text": "An odd number of loops from different model families. Decides what no number can."},
        {"id": "person", "name": "Person", "text": "Places the order and signs for the process kits and the tapeout."},
    ],
}

council = {
    "name": "Council",
    "who": "An odd number of loops from different model families.",
    "decides": ["the process and weight cell", "ties between chip plans", "waivers at sign-off", "targets past a physical limit", "spend caps"],
    "how": "Each seat answers alone, ranks the others without knowing who wrote them, then they vote. The strongest losing argument is kept as a tripwire.",
}

MAKER_TOOLS = {"trace-model", "run-reference", "inject-error", "fold-and-round", "chip-sim", "fit-block-model", "size-from-tables",
               "spice-optimize", "draw-cell", "compile-weights", "place-chip", "build-padring", "plan-package",
               "finish-chip", "submit-tapeout"}

pool = {"makers": 10, "loops": [f"loop-{i:02d}" for i in range(1, 11)],
        "checkers": "from another model family", "council": "an odd number of loops from different model families"}

checkpoints = [
    {"id": "order", "name": "Order", "who": "A person fills in the order form.", "waits": "Once, at the start."},
    {"id": "access", "name": "Access", "task": "sign-access", "who": "A person signs the foundry agreements and tool licences.", "waits": "Device data waits here. Nothing else in Specification does."},
    {"id": "tapeout", "name": "Tapeout", "task": "sign-tapeout", "who": "A person signs the locked predictions and the GDSII files they cover.", "waits": "The files wait here. Signing commits the mask money."},
]

outside = [
    {"id": "foundry", "name": "Foundry", "does": "Reruns its own sign-off checks on each signed file and accepts it for mask making."},
]
outside_note = "It follows the files and decides nothing. Its acceptance is the factory's finish line; fabrication and everything after it are out of scope."

CIRC_TOOLS = ["size-from-tables", "spice-optimize", "fit-block-model", "run-corners"]
LAY_TOOLS = ["draw-cell", "check-rules", "extract-wiring", "run-corners", "check-em", "fit-block-model"]
LAY_TEST = ("DRC and LVS with zero violations, and current density inside the electromigration limits. Then the block's bench rerun on the extracted netlist, "
            "layout-dependent effects included, as made and after the envelope's lifetime of aging, still inside spec. "
            "The block's fast model, refit on the extracted netlist, matches extracted SPICE on inputs the maker never saw.")
REFIT = " Its fast model is refit on the extracted netlist for the chip simulator."
CIRC_PAGES = (["orders", "library", "tests", "tools"], ["orders", "library", "journal"])
LAY_PAGES = (["orders", "library", "tests", "tools"], ["orders", "journal"])


def T(id, name, stage, lane, flow, needs=(), uses=(), kind="make", rung=None, oracle=(), makes="", test=None,
      reads=(), writes=(), tools=(), was="", req=(), state="blocked", tries=1, progress=None, lease=None,
      who=None, council=None, redo=None, guess=None, sign=None):
    return {"id": id, "name": name, "stage": stage, "lane": lane, "flow": list(flow), "kind": kind,
            "needs": list(needs), "uses": list(uses), "rung": rung, "oracle": list(oracle), "makes": makes,
            "test": test, "reads": list(reads), "writes": list(writes), "tools": list(tools), "was": was,
            "req": list(req), "who": who, "council": council, "redo": redo, "guess": guess, "sign": sign,
            "state": state, "tries": tries, "progress": progress, "lease": lease}


SWEEPS = [("sweep-l01-08", "Error sweep, layers 1–8", "layers 1 to 8"),
          ("sweep-l09-16", "Error sweep, layers 9–16", "layers 9 to 16"),
          ("sweep-l17-24", "Error sweep, layers 17–24", "layers 17 to 24"),
          ("sweep-l25-32", "Error sweep, layers 25–32", "layers 25 to 32"),
          ("sweep-head", "Error sweep, embedding and head", "the embedding table and the output head")]
PLANS = [("plan-current", "Plan A, current-mode", "as currents"),
         ("plan-charge", "Plan B, charge-domain", "as charge on capacitors"),
         ("plan-time", "Plan C, time-domain", "as pulse widths in time")]
LAYOUTS_FOR_FLOORPLAN = ["mvm-layout", "attn-layout", "elem-layout", "tokenio-layout", "restore-layout", "timing-layout", "bias-layout", "link-layout", "dft-layout"]

tasks = [
    # ── 1 Specification ──
    # Model and targets
    T("trace-ops", "Trace the model into ops", "spec", "model", [1, 1], rung="ref", oracle=["exact"],
      makes="The op list with tensor shapes, whatever the architecture, and the ops no library block covers yet.",
      test="Replay the traced ops on every layer's saved inputs. Each output equals PyTorch's, bit for bit.",
      reads=["orders", "tools"], writes=["orders"], tools=["trace-model", "compare-to-reference"],
      was="Reference, step 1 and check 1", state="done", redo="The order changes."),
    T("profile-ranges", "Profile the value ranges", "spec", "model", [1, 1], needs=["trace-ops", "run-reference"], rung="ref", oracle=["exact"],
      makes="For every op, the range, spread and outlier channels of its inputs, weights and outputs on the open prompts, at short and at full context. This sets how much range each analog signal must carry, and shows where a few channels carry most of it.",
      test="A fresh seeded draw of prompts gives the same ranges within the stated spread, and every outlier channel named is found in the saved layer outputs.",
      reads=["orders", "tests", "tools"], writes=["orders"], tools=["trace-model", "profile-ranges"],
      was="New: an analog signal has a fixed swing, so the ranges come before any circuit", state="done"),
    T("set-targets", "Set targets and limits", "spec", "model", [1, 1], needs=["trace-ops", "run-reference", "define-evals"], uses=["physics-budget"],
      rung="guess", oracle=["inside a band"],
      makes="Each target on the order as a number with a test: the scorecard's floors, tokens/s and its 50 µs per token, time to first token, context length, decoding, users per chip, tokens/J and mm² per die. Also how many reticles the weights and the key-value memory fill: at the full 128K context, Llama 3.1 8B's key-value memory holds about 8.6 billion values, more than its 8 billion weights.",
      test="Every target clears its physical limit in the physics budget (thermal noise, converter energy, settling, density at the process) by the council's margin.",
      reads=["orders", "tools"], writes=["orders", "tests"], tools=["physics-budget"], was="Reference, step 4 and check 2", state="done",
      council="If a target cannot clear its limit, the council relaxes targets in the order the order form's give-up-first field lists.",
      redo="The order changes, or the physics budget moves a limit.",
      guess="Starts on the physics budget's published-number estimates, and reruns when the process kit's own numbers land."),
    T("system-spec", "Specify the system around the chip", "spec", "model", [1, 1], needs=["set-targets"], uses=["pick-process"], rung="guess", oracle=["inside a band"],
      makes="How tokens get in and out and from what host, how many users share one chip, where the key-value memory lives, whether small adapters load beside the fixed weights, the supply rails and peak current, the heat the package must shed, and the links between dies.",
      test="A system model with these interfaces meets the targets end to end: host latency counted in time to first token, and power at the wall counted in tokens/J.",
      reads=["orders", "tools"], writes=["orders"], tools=["system-model"],
      was="New: interfaces, power and heat are fixed before the plan, not found at assembly", state="done",
      guess="Starts on the leading candidate process and reruns when the pick lands."),
    T("freeze-spec", "Freeze spec 1.0 and its change rule", "spec", "model", [1, 1],
      needs=["set-targets", "profile-ranges", "system-spec", "set-envelope", "plan-test-yield", "pick-process", "clear-rights"], rung="guess", oracle=["exact"],
      makes="One numbered list of every requirement, each with its owner task, its test and the rung that test reaches. A changed requirement gets a new number and marks every result built on it stale, so a change can never slip in unseen. Also the risk list, ranked by cost times likelihood, so the riskiest requirements get the most margin and the deepest tests.",
      test="Every requirement traces to a task and a test, every target on the order traces to a requirement, and the physics budget finds no two requirements that contradict each other.",
      reads=["orders", "tests"], writes=["orders", "tests"], tools=["trace-requirements"],
      was="New: changing and incomplete specs are a recurring cause of silicon respins", state="done",
      redo="Any requirement changes. Only the council can change one."),
    # Reference and tests
    T("define-evals", "Define how fidelity is scored", "spec", "tests", [1, 1], rung="ref", oracle=["exact", "judgment"],
      makes="The scorecard the chip is held to, not one accuracy number: agreement with the reference's top token, divergence of the next-token distribution, the share of answers that flip between right and wrong, task scores, and retrieval from long prompts at the full context. Each metric gets its prompts, decoding settings and seed.",
      test="Scored against itself the reference gets full agreement and zero divergence. Planted copies of the model at 8 bits, at 4 bits and with added noise land in that order on every metric, across seeds.",
      reads=["orders", "tools"], writes=["tests"], tools=["score-hidden-set"],
      was="New: two models can match on accuracy while many single answers flip", state="done", redo="The order changes."),
    T("run-reference", "Run the reference model", "spec", "tests", [1, 1], uses=["define-evals"], rung="ref", oracle=["exact"],
      makes="Every layer's inputs and outputs on the test prompts, long prompts at the full context and the final benchmark, the scores the chip is held to, and a GPU's tokens/s and tokens/J on the same model, for comparison.",
      test="Every saved number reruns exactly from its seed.",
      reads=["orders", "tools"], writes=["tests"], tools=["run-reference"], was="Reference, step 2", state="done",
      guess="Starts on the order's benchmark list, and rescores when the scorecard lands."),
    T("seal-tests", "Seal the hidden prompts", "spec", "tests", [1, 1], rung="ref", oracle=["exact"],
      makes="The test prompts split by a seeded draw into an open part and a hidden part. Only checkers can run the hidden part.",
      test="No maker's context, file or tool log can reach a hidden prompt, and the split replays from its seed.",
      reads=["orders"], writes=["tests"], tools=["seal-tests"], was="Reference, step 3", state="done"),
    T("noise-probe", "Probe the untouched model with analog noise", "spec", "tests", [1, 1], needs=["trace-ops", "run-reference", "define-evals"],
      rung="model", oracle=["share that passes"],
      makes="How the scorecard falls as weight noise, read noise, drift and the input and output bit limits grow, applied to the model as it is, with no retraining. The level each metric can bear, the layers that break first, and a go or no-go for the order as written.",
      test="Each curve repeats across seeds, the hidden prompts agree with the open ones, and the noise model reproduces a published analog chip's measured error at that chip's settings.",
      reads=["orders", "tests", "tools"], writes=["orders", "journal"], tools=["inject-error", "score-hidden-set"],
      was="New: the no-retraining rule is tested before any circuit exists", state="done", tries=2,
      council="If the untouched model cannot bear the noise a real process brings, the council chooses: relax targets, keep the layers that break first at higher precision, add small adapters beside the fixed weights if the order allows them, or park the order."),
    # Process and physics
    T("survey-prior", "Survey prior chips, shortlist processes", "spec", "process", [1, 1], rung="guess", oracle=["judgment"],
      makes="Measured numbers from chips that already run networks in analog or hard-wired form: phase-change, flash, capacitor and hard-wired designs, and published analog attention arrays. For each: process, weight cell, effective bits, energy and area per weight, drift, and what went wrong. Then three to five candidate processes, each with the weight cells it offers and its shuttle dates.",
      test="A red team from another model family checks every number against its source and finds none misquoted, and every candidate process has a shuttle the factory can reach.",
      reads=["orders"], writes=["orders", "journal"], tools=["search-papers"],
      was="New: earlier analog chips already paid for these lessons", state="done"),
    T("device-data", "Gather device data for each process", "spec", "process", [1, 1], needs=["sign-access"], rung="spice", oracle=["inside a band"],
      makes="From each candidate's process kit: transistor and capacitor matching, noise, leakage, drift with temperature, the weight cells on offer and their levels, the reticle size, and gm/ID tables for sizing.",
      test="Every number traces to a model card or a foundry report, and a sample resimulated in SPICE lands inside the kit's stated spread.",
      reads=["orders", "tools"], writes=["orders"], tools=["read-pdk", "size-from-tables"],
      was="New: the process kit's own numbers replace published ones", state="done"),
    T("physics-budget", "Work out the physics budget", "spec", "process", [1, 1], needs=["trace-ops", "survey-prior"], uses=["device-data"], rung="guess", oracle=["inside a band"],
      makes="For each candidate process, a first-principles calculator: area per weight and how many reticles the weights and key-value memory fill, the thermal-noise floor and converter energy at each bit depth, settling against 50 µs per token, and power per die.",
      test="Fed the published settings of three prior chips from the survey, the calculator lands within a factor of two of their measured area and energy.",
      reads=["orders", "tools"], writes=["orders", "tools"], tools=["physics-budget"],
      was="New: a back-of-envelope check that the order is physically possible", state="done",
      guess="Starts on published device numbers, and reruns on each process kit's own."),
    T("pick-process", "Pick the process and weight cell", "spec", "process", [1, 1],
      needs=["set-targets", "physics-budget", "noise-probe", "cost-schedule", "device-data"], rung="guess", oracle=["inside a band", "judgment"],
      makes="One process and one weight-cell family whose levels are set by the mask, so the weights are part of the file. Chosen on the physics budget, the noise probe, cost and shuttle dates, with the runner-up's kit kept open as the fallback.",
      test="On the chosen process the physics budget meets every target with the council's margin, the noise the weight cell brings stays inside what the noise probe says the model can bear, and the cell's levels are set by the mask, with no programming circuit needed.",
      reads=["orders", "tools"], writes=["orders"], tools=["physics-budget"],
      was="New: every later number depends on the process, and nothing chose it", state="done",
      council="If no number separates the candidates, the council picks one and keeps the runner-up as the fallback."),
    T("set-envelope", "Set the operating envelope", "spec", "process", [1, 1], uses=["pick-process"], rung="guess", oracle=["judgment"],
      makes="Temperature range, supply range and noise, how long the key-value memory must hold its values, ESD and latch-up levels, and the mission profile (years at temperature and supply, from the target qualification, such as JEDEC JESD47, or an AEC-Q100 grade) that sign-off checks electromigration and aging against. Each becomes a set of corners every later test runs at.",
      test="Every item cites a standard or a use case, and every corner set is one the simulators and the tester can run.",
      reads=["orders"], writes=["orders", "tests"], tools=[],
      was="New: analog circuits drift with heat and age, so the envelope is fixed first", state="done",
      guess="Starts on a commercial envelope, and tightens when the process and the weight cell are picked."),
    T("flow-check", "Bring up the kit and prove the tool flow", "spec", "process", [1, 1], needs=["pick-process"], rung="layout", oracle=["rule deck", "inside a band"],
      makes="The chosen process kit installed in every tool, and one small cell carried through the whole path: schematic, SPICE, layout, DRC, LVS, extraction, post-layout SPICE, fill, stream-out with a reviewed layer map, and the foundry's precheck.",
      test="The small cell passes the foundry's precheck with zero violations, and its post-layout results match its pre-layout results inside the expected band.",
      reads=["orders", "tools"], writes=["tools", "journal"], tools=["read-pdk", "draw-cell", "check-rules", "extract-wiring", "precheck-gds"],
      was="New: a broken rule deck or layer map found at tapeout costs a shuttle slot", state="done",
      redo="The process kit or a tool version changes."),
    # Program and risk
    T("sign-access", "Sign for the process kits and tools", "spec", "program", [1, 1], needs=["survey-prior"], kind="person",
      makes="A person signs the foundry agreements for each shortlisted process kit, and the licences for the simulators and checkers. Device models, rule decks and pad cells only arrive after this.",
      reads=["orders"], writes=["orders"], was="New: no process kit or rule deck arrives without a signed agreement",
      who="a person", sign="Sign the access agreements", state="done"),
    T("cost-schedule", "Cost and schedule", "spec", "program", [1, 1], needs=["survey-prior"], rung="guess", oracle=["judgment"],
      makes="Masks or a shuttle seat, wafers, packaging, test and tool licences for each candidate process; the cost per good die, which die area, yield, pin count and tester time set; the shuttle cut-off and the tapeout date; and every stage's spend cap. Also how long the model will stay worth running, since a hard-wired chip runs one model.",
      test="Each cost cites a quote or a published range, and the total sits inside the order's budget with the council's margin.",
      reads=["orders"], writes=["orders"], tools=["cost-model"],
      was="New: mask sets cost millions, so cost is checked before the plan", state="done",
      council="If no candidate fits the budget, the council relaxes targets in the give-up-first order or parks the order."),
    T("clear-rights", "Clear licences and patents", "spec", "program", [1, 1], uses=["survey-prior"], rung="guess", oracle=["judgment"],
      makes="The model's licence terms for a chip that carries its weights, a patent search around the weight cell and the hard-wired approach, the process kit's terms of use, and the export rules for the finished chip.",
      test="A red team from another model family finds no licence term the order breaks and no patent claim the design must infringe.",
      reads=["orders"], writes=["orders", "journal"], tools=["search-papers"],
      was="New: rights are cleared before the design depends on them", state="done",
      guess="Starts on the model licence alone, and adds the patents around each candidate weight cell as the survey lands."),
    T("plan-test-yield", "Plan test access, trims and yield", "spec", "program", [1, 1], needs=["set-envelope", "set-targets"], uses=["pick-process"], rung="model", oracle=["share that passes"],
      makes="The share of good dies the order needs, the test escapes it can accept, and what the file must contain to reach them: the test points every block must expose, the trims, the fuses and the spare copies. Also tester time per die.",
      test="On a yield model at the foundry's defect density, the plan meets the good-die share and the escape rate across seeds.",
      reads=["orders", "tools"], writes=["orders", "tests"], tools=["yield-model"],
      was="New: test access, trims and fuses are cheap in the spec and costly after layout", state="done",
      guess="Starts on a generic defect density, and reruns on the chosen process's."),

    # ── 2 Architecture ──
    T("fold-weights", "Fold rotations and scales", "arch", "error", [2, 2], needs=["trace-ops"], uses=["profile-ranges"], rung="ref", oracle=["exact"],
      makes="Weights with rotations and scales folded in, so no channel carries outsized values. The function the model computes does not change.",
      test="The folded model matches the original on the open prompts, within float rounding.",
      reads=["orders", "tools"], writes=["orders"], tools=["fold-and-round"], was="Tolerance, step 2", state="done"),
] + [
    T(sid, sname, "arch", "error", [2, 2], needs=["fold-weights", "run-reference", "define-evals"], rung="model", oracle=["share that passes"],
      makes=f"How far accuracy drops as noise, rounding, clipping and dead cells grow, one layer at a time, for {span}.",
      test="Each layer's curve repeats across seeds, and the hidden prompts agree with the open ones.",
      reads=["orders", "tests", "tools"], writes=["orders"], tools=["inject-error"], was="Tolerance, step 1",
      state="done", tries=2 if sid == "sweep-l17-24" else 1)
    for sid, sname, span in SWEEPS
] + [
    T("allow-round", "Set allowances, round the weights", "arch", "error", [2, 2], needs=[s[0] for s in SWEEPS], rung="model", oracle=["share that passes"],
      makes="An error allowance and a set of weight levels for every layer, spending precision where it buys the most accuracy per joule and mm². Then the rounded weights, corrected on calibration prompts, and the lines that need a spare copy.",
      test="On the hidden prompts, with every allowed error, dead lines at the foundry's defect density and key-value droop at the full context, the share of seeds above the accuracy floor meets the council's bar.",
      reads=["orders", "tests", "library", "tools"], writes=["orders", "journal"], tools=["fold-and-round", "inject-error", "score-hidden-set"],
      was="Tolerance, steps 3 and 4, checks 1 to 3", req=["Q-03", "Q-20"], state="done", tries=2,
      redo="Block models show different errors than the allowance assumed."),
] + [
    T(pid, pname, "arch", "plan", [2, 2], needs=["set-targets"], uses=["allow-round", "pick-process"], rung="model", oracle=["inside a band"],
      makes=f"A whole chip plan with values carried {carry}: the weight cell it assumes from the picked family, how the arrays tile and sleep, where signals are restored, how many dies, and a library block for every op, key-value memory included. A missing block becomes a request and runs on an estimate. Plus a fast simulator of the plan.",
      test="The plan's simulator agrees with SPICE on sampled sub-circuits. On the hidden prompts the plan meets every target with margin, every die fits one reticle, and the plan uses the picked weight-cell family.",
      council="If the best plan needs a weight cell outside the picked family, the council reopens pick-process.",
      reads=["orders", "library", "tests", "tools"], writes=["orders", "requests"], tools=["chip-sim", "sim-vs-spice", "score-hidden-set"],
      was="Mapping, steps 1 to 3 and checks 1 to 3", req=["Q-01", "Q-18", "Q-22"], state="done", tries=3 if pid == "plan-time" else 1,
      guess="Starts on a generic allowance, library datasheets and the leading candidate process, and reruns when the real allowances or the process pick land.")
    for pid, pname, carry in PLANS
] + [
    T("pick-plan", "Pick the plan, split the budgets", "arch", "plan", [2, 2], needs=[p[0] for p in PLANS] + ["allow-round", "freeze-spec"], rung="model", oracle=["share that passes"],
      makes="The plan that scores best on what the order optimizes, with the runner-up kept as the fallback. Then a spec for every block and die: its share of the error, power, area and the 50 µs per token, with spare copies on the lines that need them, and where each block's test points and trims sit.",
      test="With every block at the edge of its spec, the chosen plan still meets every target on the hidden prompts.",
      reads=["orders", "tests", "library", "tools"], writes=["orders", "requests"], tools=["chip-sim", "score-hidden-set"],
      was="Mapping, step 4 and its council; Timing, step 1", state="done",
      council="If the scores do not separate the plans, the council commits to one. The runner-up stays alive as the fallback.",
      redo="An allowance changes, or a block's real numbers leave the band the plan assumed."),
    T("event-chain", "Specify the token event chain", "arch", "time", [2, 2], needs=["pick-plan"], rung="model", oracle=["share that passes", "exact"],
      makes="The completion detector spec, which declares a token once the leading output is ahead by a safe margin, and the event chain: the declared token writes its keys and values, advances the position and starts the next. Prompt tokens follow one layer apart.",
      test="On block models over many noisy runs, no token is declared early or twice, and a long prompt runs to the last position with no stall.",
      reads=["orders", "library", "tools"], writes=["orders"], tools=["chip-sim", "check-settling"],
      was="Timing, steps 2 to 4 and checks 2 and 3", req=["Q-16"], state="done"),

    # ── 3 Block design ──
    T("mvm-circuit", "Weight cell and column", "blocks", "arrays", [3, 4], needs=["pick-plan"], rung="spice", oracle=["inside a band"],
      makes="The multi-level weight cell and the column that sums and reads out, sized from gm/ID tables and then by an optimizer running SPICE, with a fast model for the chip simulator.",
      test="Energy per multiply-accumulate, settling and area per weight inside spec across corners, mismatch and noise, including corners the maker never saw. The cell's spread and its rare outliers, stuck or leaky, are measured into the error model. The column readout passes on its own out to the sigma its instance count, the yield target and the spare copies demand, by high-sigma sampling rather than plain Monte Carlo.",
      reads=CIRC_PAGES[0], writes=CIRC_PAGES[1], tools=CIRC_TOOLS, was="Circuits", state="done"),
    T("mvm-layout", "Weight tile layout", "blocks", "arrays", [5, 8], needs=["mvm-circuit", "flow-check"], uses=["floorplan"], rung="layout", oracle=["rule deck", "inside a band"],
      makes="The weight tile drawn and routed: matched devices, dummies, guard rings, shields on the summing nodes and wire widths sized for current. Its wiring extracted." + REFIT,
      test=LAY_TEST, reads=LAY_PAGES[0], writes=LAY_PAGES[1], tools=LAY_TOOLS, was="Layout", state="done", tries=2),
    T("compile-weights", "Compile the 8.03 B weights", "blocks", "arrays", [5, 6], needs=["mvm-layout", "allow-round"], uses=["floorplan"], rung="layout", oracle=["exact", "rule deck"],
      makes="Weight-array geometry generated straight from the rounded weights, one array set per die, in as few mask layers as the plan allows. Never drawn by hand.",
      test="Every weight read back out of the geometry matches the rounded weights, level for level, and the arrays are DRC clean. Sampled compiled arrays, extracted with their real rounded weights and run on recorded layer inputs, stay inside the layer's allowance, wire voltage drop along the rows and columns included.",
      reads=["orders", "tools"], writes=["orders"], tools=["compile-weights", "read-back-weights", "check-rules"],
      was="Layout, step 3 and check 2", req=["Q-08", "Q-23"], state="active", progress=0.45, lease="loop-03"),

    T("lab-kv", "Lab: hold keys and values with no clock", "blocks", "attn", [3, 4], needs=["sign-access"], uses=["pick-process"], kind="lab", rung="spice", oracle=["inside a band"],
      makes="Candidate memory cells that hold 65,536 values per token until the last token reads them, with no clock to refresh them. A cell that passes goes on the library shelf.",
      test="Droop, kT/C noise and retention at the oldest position, across corners and mismatch, inside the allowance the plan would give, with the cell's spread and its rare leaky cells measured.",
      reads=["requests", "journal", "library", "tools"], writes=["library", "journal"], tools=["spice-optimize", "run-corners"],
      was="Lab bench, request Q-22", req=["Q-22"], state="active", tries=3, progress=0.55, lease="loop-01"),
    T("kv-circuit", "Key-value memory", "blocks", "attn", [3, 4], needs=["pick-plan"], uses=["lab-kv"], rung="spice", oracle=["inside a band"],
      makes="The key-value memory for the full context: each position written once, held, read by every later token, and reset clean for the next prompt.",
      test="Droop and noise at the full context, across corners and mismatch, inside the block's spec, with the cell's spread and rare leaky cells measured into the error model. Every position is written once, in order.",
      reads=CIRC_PAGES[0], writes=CIRC_PAGES[1], tools=CIRC_TOOLS, was="Circuits", req=["Q-22"], state="active", tries=2, progress=0.3, lease="loop-02",
      guess="Starts on the best cell the library holds and reruns when the lab's cell lands."),
    T("attn-circuit", "Attention scores and value mix", "blocks", "attn", [3, 4], needs=["pick-plan"], rung="spice", oracle=["inside a band"],
      makes="Live multipliers for the query-key scores, the softmax, and the mix of values, for 32 query heads that share 8 key-value heads.",
      test="Linearity, bandwidth and energy inside spec at every corner, on loads the maker never saw.",
      reads=CIRC_PAGES[0], writes=CIRC_PAGES[1], tools=CIRC_TOOLS, was="Circuits", req=["Q-02"], state="active", progress=0.7, lease="loop-04"),
    T("attn-layout", "Attention and KV layout", "blocks", "attn", [5, 8], needs=["attn-circuit", "kv-circuit", "flow-check"], uses=["floorplan"], rung="layout", oracle=["rule deck", "inside a band"],
      makes="The attention and key-value cells drawn and routed, matched devices placed symmetrically with dummies and guard rings, and their wiring extracted." + REFIT,
      test=LAY_TEST, reads=LAY_PAGES[0], writes=LAY_PAGES[1], tools=LAY_TOOLS, was="Layout"),

    T("elem-circuit", "RMSNorm, SiLU and RoPE", "blocks", "elem", [3, 4], needs=["pick-plan"], rung="spice", oracle=["inside a band"],
      makes="The normalizer, the SiLU gate of each feed-forward layer, rotary position encoding accurate out to the full context, and the residual summing nodes.",
      test="Shape error, range and angle error inside spec at every corner and across temperature.",
      reads=CIRC_PAGES[0], writes=CIRC_PAGES[1], tools=CIRC_TOOLS, was="Circuits", req=["Q-17"], state="done"),
    T("elem-layout", "Norm, SiLU and RoPE layout", "blocks", "elem", [5, 8], needs=["elem-circuit", "flow-check"], uses=["floorplan"], rung="layout", oracle=["rule deck", "inside a band"],
      makes="The normalizer, gate, rotation and summing cells drawn, routed and extracted." + REFIT,
      test=LAY_TEST, reads=LAY_PAGES[0], writes=LAY_PAGES[1], tools=LAY_TOOLS, was="Layout", state="ready"),

    T("lab-argmax", "Lab: a 128,256-way winner-take-all", "blocks", "tokenio", [3, 4], needs=["sign-access"], uses=["pick-process"], kind="lab", rung="spice", oracle=["share that passes"],
      makes="A winner-take-all over 128,256 scores with a clockless completion detector, and shaped noise on every score so the winner can be a draw at a set temperature.",
      test="It resolves the smallest lead the accuracy floor needs, and with shaped noise the winners' frequencies match the softmax at the set temperature.",
      reads=["requests", "journal", "library", "tools"], writes=["library", "journal"], tools=["spice-optimize", "run-corners"],
      was="Lab bench, requests Q-16 and Q-19", req=["Q-16", "Q-19"], state="done"),
    T("embed-circuit", "Embedding lookup", "blocks", "tokenio", [3, 4], needs=["pick-plan"], rung="spice", oracle=["inside a band"],
      makes="The token-in path: a token id selects its 4,096 values from a 128,256-entry table held in the arrays.",
      test="Every entry reads back inside the error allowance, and the access settles inside its share of the time per token.",
      reads=CIRC_PAGES[0], writes=CIRC_PAGES[1], tools=CIRC_TOOLS, was="Circuits", state="done"),
    T("pick-circuit", "Token pick", "blocks", "tokenio", [3, 4], needs=["pick-plan", "event-chain"], uses=["lab-argmax"], rung="spice", oracle=["exact"],
      makes="The output head's winner-take-all and completion detector, greedy for the first order, which hands the winning token back to the input.",
      test="Wherever the reference's top token leads by more than the chip's noise, the circuit picks it, at every corner. Its input stage passes out to the sigma its 128,256 copies demand, by high-sigma sampling.",
      reads=CIRC_PAGES[0], writes=CIRC_PAGES[1], tools=CIRC_TOOLS, was="Circuits and Timing", req=["Q-16"], state="active", progress=0.6, lease="loop-05"),
    T("tokenio-layout", "Token in and out layout", "blocks", "tokenio", [5, 8], needs=["embed-circuit", "pick-circuit", "flow-check"], uses=["floorplan"], rung="layout", oracle=["rule deck", "inside a band"],
      makes="The lookup and winner-take-all cells drawn, routed and extracted." + REFIT,
      test=LAY_TEST, reads=LAY_PAGES[0], writes=LAY_PAGES[1], tools=LAY_TOOLS, was="Layout"),

    T("lab-restore", "Lab: restore without converting", "blocks", "restore", [3, 4], needs=["sign-access"], uses=["pick-process"], kind="lab", rung="spice", oracle=["inside a band"],
      makes="A count of how much noise a token gathers across 32 layers, and circuits that clean the signal between layers without turning it into digital codes.",
      test="Across a 32-layer cascade on block models, the noise after each restore stays inside the allowance.",
      reads=["requests", "journal", "library", "tools"], writes=["library", "journal"], tools=["spice-optimize", "run-corners"],
      was="Lab bench, request Q-18", req=["Q-18"], state="done", tries=2),
    T("restore-circuit", "Signal restorer", "blocks", "restore", [3, 4], needs=["pick-plan"], uses=["lab-restore"], rung="spice", oracle=["inside a band"],
      makes="The restorer the plan places between layers, sized for the noise the allowance leaves.",
      test="Noise removed, energy and area inside spec at every corner, out to the sigma the restorer's instance count demands, by high-sigma sampling.",
      reads=CIRC_PAGES[0], writes=CIRC_PAGES[1], tools=CIRC_TOOLS, was="Circuits", req=["Q-18"], state="active", progress=0.2, lease="loop-06"),
    T("restore-layout", "Restorer layout", "blocks", "restore", [5, 8], needs=["restore-circuit", "flow-check"], uses=["floorplan"], rung="layout", oracle=["rule deck", "inside a band"],
      makes="The restorer cells drawn, routed and extracted." + REFIT,
      test=LAY_TEST, reads=LAY_PAGES[0], writes=LAY_PAGES[1], tools=LAY_TOOLS, was="Layout"),

    T("timing-circuit", "Detector and event chain", "blocks", "timing", [3, 4], needs=["event-chain"], rung="spice", oracle=["share that passes"],
      makes="The completion detector and the event chain as circuits: declare the token, write its keys and values, advance the position, start the next.",
      test="Over many noisy runs, no early or double fire, and one full token settles inside 50 µs at the full context, across corners. The detector's comparators pass out to the sigma their count demands, by high-sigma sampling.",
      reads=CIRC_PAGES[0], writes=CIRC_PAGES[1], tools=["spice-optimize", "check-settling", "run-corners"], was="Timing and Circuits", req=["Q-16"], state="ready"),
    T("timing-layout", "Timing layout", "blocks", "timing", [5, 8], needs=["timing-circuit", "flow-check"], uses=["floorplan"], rung="layout", oracle=["rule deck", "inside a band"],
      makes="The detector and event-chain cells drawn, routed and extracted." + REFIT,
      test=LAY_TEST + " One full token, rerun on the extracted netlist, still settles inside 50 µs.", reads=LAY_PAGES[0], writes=LAY_PAGES[1], tools=LAY_TOOLS + ["check-settling"], was="Layout"),

    T("bias-circuit", "References, bias, reset and power", "blocks", "bias", [3, 4], needs=["pick-process"], uses=["system-spec", "pick-plan"], rung="spice", oracle=["inside a band"],
      makes="Voltage and current references, bias distribution, start-up circuits, a power-on reset that holds every block until the supplies and references settle, and any on-die regulators the system spec calls for. Designed from the process and the system spec's rails, then sized to the plan's loads, so every block has a known bias before its own circuit starts.",
      test="Every reference starts on its own from zero at every corner and supply ramp and holds its value across temperature, the reset releases only once supplies and references settle, and each regulator holds its rail under the plan's peak load.",
      reads=CIRC_PAGES[0], writes=CIRC_PAGES[1], tools=CIRC_TOOLS, was="Chip, step 2, moved to the start of Block design; adds reset and regulators", state="done",
      guess="Starts on the system spec's rails, and reruns when the plan's loads land."),
    T("bias-layout", "Bias and reference layout", "blocks", "bias", [5, 8], needs=["bias-circuit", "flow-check"], uses=["floorplan"], rung="layout", oracle=["rule deck", "inside a band"],
      makes="The reference, bias, reset and regulator cells drawn, routed and extracted, with guard rings around them." + REFIT,
      test=LAY_TEST, reads=LAY_PAGES[0], writes=LAY_PAGES[1], tools=LAY_TOOLS, was="Layout", state="done"),

    T("lab-link", "Lab: a clockless link between dies", "blocks", "link", [3, 4], needs=["sign-access"], uses=["pick-process"], kind="lab", rung="spice", oracle=["inside a band"],
      makes="Candidate links that carry the residual stream across a die cut with no clock.",
      test="Gain error and added capacitance inside budget across corners, with pads and ESD on both sides.",
      reads=["requests", "journal", "library", "tools"], writes=["library", "journal"], tools=["spice-optimize", "run-corners"],
      was="Lab bench, request Q-21", req=["Q-21"], state="done"),
    T("link-circuit", "Die-to-die links", "blocks", "link", [3, 4], needs=["pick-plan"], uses=["lab-link"], rung="spice", oracle=["inside a band"],
      makes="A link for every signal that crosses the plan's die cuts.",
      test="With pad and ESD capacitance added on both sides, gain error and settling stay inside spec at every corner.",
      reads=CIRC_PAGES[0], writes=CIRC_PAGES[1], tools=CIRC_TOOLS, was="Circuits and Pins", req=["Q-21"], state="done"),
    T("link-layout", "Link layout", "blocks", "link", [5, 8], needs=["link-circuit", "flow-check"], uses=["floorplan"], rung="layout", oracle=["rule deck", "inside a band"],
      makes="The link cells and their pads drawn, routed and extracted." + REFIT,
      test=LAY_TEST, reads=LAY_PAGES[0], writes=LAY_PAGES[1], tools=LAY_TOOLS, was="Layout", state="active", progress=0.15, lease="loop-10"),

    T("dft-circuit", "Test bus, test mode and fuses", "blocks", "dft", [3, 4], needs=["pick-plan"], uses=["bias-circuit"], rung="spice", oracle=["inside a band"],
      makes="The shared test bus that brings any block's test points to the pads, the test-mode entry used only on the tester, and the fuse bank, built from the foundry's eFuse or one-time-programmable cell, that switches in spare copies and holds trims. After the reset releases, the fuses are read once, before the first token, with no clock. Each block's own test switches stay in that block, where the plan puts them.",
      test="Every test point the plan lists is reachable through the bus, every fuse reads back right at every corner after power-up, and in inference the test circuits add less than their allowed load, leakage and noise.",
      reads=CIRC_PAGES[0], writes=CIRC_PAGES[1], tools=CIRC_TOOLS,
      was="New: the plan promises test access, trims and spare-copy fuses, and no task designed them", state="active", progress=0.4, lease="loop-09"),
    T("dft-layout", "Test access and fuse layout", "blocks", "dft", [5, 8], needs=["dft-circuit", "flow-check"], uses=["floorplan"], rung="layout", oracle=["rule deck", "inside a band"],
      makes="The test bus, test-mode entry and fuse bank drawn, routed and extracted, with the bus shielded from quiet nets." + REFIT,
      test=LAY_TEST, reads=LAY_PAGES[0], writes=LAY_PAGES[1], tools=LAY_TOOLS, was="New"),

    # ── 4 Chip assembly and tape-out ──
    T("pad-ring", "Pad ring and ESD", "chip", "pins", [9, 9], needs=["flow-check"], uses=["pick-plan"], rung="layout", oracle=["rule deck", "inside a band"],
      makes="The pad ring from the foundry's analog pad cells, ESD on every pin, and supply and ground pads for the peak current, with noisy supplies kept apart from quiet ones.",
      test="Every pin has a discharge path the foundry's ESD rules accept, and analog inputs loaded with pad and ESD capacitance stay inside spec.",
      reads=["orders", "library", "tests", "tools"], writes=["orders", "requests"], tools=["build-padring", "check-esd"],
      was="Pins, steps 1 to 3 and checks 1 and 3", req=["Q-13"], state="done",
      guess="Starts on a guessed pin list and a stock package, and reruns when the plan's pin list lands."),
    T("package-plan", "Package and bond plan", "chip", "pins", [9, 9], needs=["pad-ring", "pick-plan"], uses=["system-spec"], rung="layout", oracle=["rule deck"],
      makes="A package that holds every die, the bond diagram from pads to package pins, which links join which dies, and an RLC model of every pin, bond wire and link for the full-chip simulation.",
      test="Bond wires meet the package maker's rules for length, angle and crossings, and a system netlist traced from die pads through the bonds and the package back to die pads matches the plan's list of signals that cross a die cut.",
      reads=["orders", "tools"], writes=["orders"], tools=["plan-package"], was="Pins, step 4 and check 2", state="active", progress=0.8, lease="loop-07"),
    T("floorplan", "Floorplan every die", "chip", "assembly", [9, 9], needs=["pick-plan"], uses=LAYOUTS_FOR_FLOORPLAN + ["pad-ring"], rung="guess", oracle=["inside a band"],
      makes="Where each block sits on each die, and the outline, pin sides and power-strap pitch each block's layout is drawn to: short signal paths, noisy circuits away from quiet ones, the test bus reaching every array row and column, and the fuse bank beside the spare copies it switches.",
      test="Every die fits one reticle with margin, and no quiet net runs past a noisy block.",
      reads=["orders", "tools"], writes=["orders"], tools=["place-chip"], was="Chip, steps 1 and 3", state="active", progress=0.35, lease="loop-08",
      guess="Starts on estimated block sizes and reruns each time a real layout lands."),
    T("assemble-chip", "Assemble the dies", "chip", "assembly", [9, 10],
      needs=["floorplan", "compile-weights", "attn-layout", "elem-layout", "tokenio-layout", "restore-layout", "timing-layout", "bias-layout", "link-layout", "dft-layout", "package-plan"],
      rung="layout", oracle=["rule deck", "exact", "inside a band"],
      makes="Every die built from the extracted blocks, with its power, bias and reference wiring, the test bus and the pad ring, and the chip simulator rebuilt from the refit block models and the package's RLC model.",
      test="Full-chip DRC, LVS, ERC, antenna, density and electromigration clean, with LVS run against a top-level netlist generated from the chosen plan, not from the layout. ESD paths and latch-up rules (PERC) clean across the whole chip. With the package's RLC model on every pin, the chip powers up from zero at every corner and supply ramp and waits ready for its first token, and saved prompts give the reference's first tokens wherever it leads by more than the chip's noise. Supply and substrate noise from the busiest blocks, on the extracted top-level routing with coupling between buses, stays inside the quiet blocks' allowance.",
      reads=["orders", "tests", "tools"], writes=["orders"], tools=["place-chip", "chip-sim", "extract-wiring", "check-rules", "check-esd", "compare-to-reference"],
      was="Chip, steps 1 to 4 and checks 1 to 3; Proof's full-chip checks", redo="Any block's layout, the pad ring or the package model changes."),
    T("fault-sim", "Simulate defects through the test access", "chip", "assembly", [10, 10],
      needs=["dft-layout", "mvm-layout", "compile-weights", "attn-layout", "elem-layout", "tokenio-layout", "restore-layout", "timing-layout", "bias-layout", "link-layout"],
      uses=["assemble-chip"], rung="layout", oracle=["share that passes"],
      makes="The defect list for every block family, opens and shorts as IEEE 2427 defines them, sampled where the full list is too big, each simulated on the extracted netlist through the test access. The coverage per block, and the share of array defects the fuses can repair.",
      test="Coverage meets the escape rate the test plan set, and every planted array defect is found and repaired through the fuses.",
      reads=["orders", "tests", "tools"], writes=["orders", "tests", "journal"], tools=["inject-defects", "chip-sim", "run-corners"],
      was="Silicon, steps 1 and 2: the test program's pre-tapeout half", redo="A block layout or the test access changes.",
      guess="Runs block by block, and reruns the paths through the top-level test bus when the assembled dies land."),
    T("predict-lock", "Predict and lock the numbers", "chip", "assembly", [10, 10], needs=["assemble-chip", "fault-sim"], uses=["finish-gdsii"], rung="layout", oracle=["inside a band", "judgment"],
      makes="The final benchmark on the chip simulator over many dies with mismatch and repaired defects: agreement with the reference, task scores, tokens/s, time to first token, tokens/J and the share of good dies, each with an error bar. The numbers are locked into the tapeout bundle, so the chip can be judged against them later.",
      test="Every target is met at the pessimistic end of its error bar, where the bars include model uncertainty for every device whose models no silicon has checked, using the measured spreads from the survey of prior chips. A red team from another model family fails to break the claim.",
      reads=["orders", "tests", "tools"], writes=["orders", "tests"], tools=["chip-sim", "estimate-yield", "score-hidden-set"],
      was="Proof", req=["Q-04", "Q-06"], council="The council recommends tapeout, or names what has to change first.",
      guess="Starts on the assembled chip and reruns if fill moves a number."),
    T("finish-gdsii", "Fill, seal and stream GDSII", "chip", "tapeout", [11, 12], needs=["assemble-chip"], rung="layout", oracle=["rule deck", "inside a band"],
      makes="The seal ring and metal fill on every layer, the foundry's pad cells merged in, one GDSII or OASIS file per die with its reviewed layer map and checksum, and the foundry's tapeout form: mask layer list, die size and the waivers.",
      test="On the final filled file, the foundry's sign-off DRC, DFM and LVS decks find zero violations, and the ESD and latch-up checks pass again. An XOR against the verified database shows only fill and the seal ring changed. Supply drop, current density and heat stay in limits at the hot corner. The filled chip still holds the floor as made and after aging, and the foundry's precheck accepts every file.",
      reads=["orders", "tests", "tools"], writes=["orders", "tests"], tools=["finish-chip", "check-rules", "check-esd", "check-power-grid", "xor-layout", "run-corners", "precheck-gds"],
      was="Signoff", req=["Q-12"], council="A violation is waived only when the foundry allows it and no number stands on it."),
    T("sign-tapeout", "Sign the tapeout", "chip", "tapeout", [11, 11], needs=["predict-lock", "finish-gdsii"], kind="person", oracle=["exact"],
      makes="A person signs the locked predictions and the GDSII files they cover. The order waits here because signing commits the mask money.",
      test="The signed checksums match the files the predictions were made on.",
      reads=["orders", "tests"], writes=["orders"], was="Proof, the tapeout checkpoint", who="a person", sign="Sign the tapeout"),
    T("foundry-accept", "The foundry accepts the files", "chip", "tapeout", [12, 12], needs=["sign-tapeout"], kind="outside", oracle=["exact", "rule deck"],
      makes="The signed bundle uploaded to the foundry or a shuttle. The foundry reruns its own checks on every file and accepts it for mask making. An accepted file is a printable file, and the order is finished.",
      test="Every checksum the foundry holds equals the signed one, and its tapeout check finds no violation that was not waived at sign-off.",
      reads=["orders", "tools"], writes=["orders", "journal"], tools=["submit-tapeout", "compare-checksum"], was="Handoff",
      who="the foundry, once a maker loop uploads the files", redo="A rejection reopens finish-gdsii, with the foundry's report as a new test."),

]

# Rulers and the tasks that build them: only a task that names the tools page itself. Every other task that uses a
# ruler is judged by it and may not change it (rule P5). Worked out before the next step adds the tools page to tasks
# that use maker tools.
tool_builders = {}
for _t in tasks:
    if "tools" in _t["writes"]:
        for _n in _t["tools"]:
            if _n not in MAKER_TOOLS:
                tool_builders.setdefault(_n, []).append(_t["id"])

for _t in tasks:
    if _t["kind"] != "outside" and set(_t["tools"]) & MAKER_TOOLS and "tools" not in _t["writes"]:
        _t["writes"].append("tools")

sim = {
    "seed": 2026,
    "duration": {"make": 6.0, "lab": 9.0, "outside": 4.0},
    "jitter": 0.35,
    "fail": {"make": 0.2, "lab": 0.4, "outside": 0.05},
    "maxTries": 3,
    "staleKeep": 0.5,
    "speeds": [1, 2, 4],
}

spec = {"meta": meta, "phases": phases, "flow": flow, "stages": stages, "old": old + [old_lab], "pages": pages,
        "coordination": coordination, "rules": rules, "rungs": rungs, "oracles": oracles, "kinds": kinds,
        "statuses": statuses, "loop": loop, "pool": pool, "checkpoints": checkpoints, "outside": outside, "council": council,
        "outsideNote": outside_note, "sim": sim, "makerTools": sorted(MAKER_TOOLS), "toolBuilders": tool_builders,
        "tasks": tasks}


# ───────── checks ─────────
def check(spec, quiet=False):
    errs = []
    tk = spec["tasks"]
    ids = [t["id"] for t in tk]
    by = {t["id"]: t for t in tk}
    if len(ids) != len(set(ids)):
        errs.append("duplicate task ids")
    stage_ids = {s["id"] for s in spec["stages"]}
    lanes = {(s["id"], l["id"]) for s in spec["stages"] for l in s["lanes"]}
    page_ids = {p["id"] for p in spec["pages"]}
    rung_ids = {r["id"] for r in spec["rungs"]}
    oracle_ids = {o["id"] for o in spec["oracles"]}
    for t in tk:
        if t["stage"] not in stage_ids: errs.append(f"{t['id']}: bad stage")
        if (t["stage"], t["lane"]) not in lanes: errs.append(f"{t['id']}: bad lane {t['lane']}")
        for n in t["needs"] + t["uses"]:
            if n not in by: errs.append(f"{t['id']}: unknown need {n}")
        if set(t["needs"]) & set(t["uses"]): errs.append(f"{t['id']}: need and use overlap")
        for p in t["reads"] + t["writes"]:
            if p not in page_ids: errs.append(f"{t['id']}: unknown page {p}")
        if t["rung"] is not None and t["rung"] not in rung_ids: errs.append(f"{t['id']}: bad rung")
        for o in t["oracle"]:
            if o not in oracle_ids: errs.append(f"{t['id']}: bad oracle {o}")
        if t["kind"] != "person" and not t["test"]: errs.append(f"{t['id']}: no test inside its loop")
        if not (1 <= t["flow"][0] <= t["flow"][1] <= len(spec["flow"])): errs.append(f"{t['id']}: bad flow range")
        st = next(s for s in spec["stages"] if s["id"] == t["stage"])
        if not (st["flow"][0] <= t["flow"][0] and t["flow"][1] <= st["flow"][1]):
            errs.append(f"{t['id']}: flow {t['flow']} outside its stage {st['flow']}")
    # steps from hard needs (longest path), and cycle check
    step, visiting = {}, set()
    def s_of(i):
        if i in step: return step[i]
        if i in visiting: raise ValueError("cycle at " + i)
        visiting.add(i)
        v = 1 + max([s_of(n) for n in by[i]["needs"]], default=0)
        visiting.discard(i); step[i] = v; return v
    try:
        for i in ids: s_of(i)
    except ValueError as e:
        errs.append(str(e))
    # snapshot invariants
    done = {t["id"] for t in tk if t["state"] == "done"}
    for t in tk:
        open_needs = [n for n in t["needs"] if n not in done]
        if t["state"] == "blocked" and not open_needs: errs.append(f"{t['id']}: blocked but every need is done")
        if t["state"] in ("ready", "active", "done", "person") and open_needs: errs.append(f"{t['id']}: {t['state']} with open needs {open_needs}")
        if t["state"] == "active" and (t["progress"] is None or (t["kind"] not in ("outside",) and not t["lease"])): errs.append(f"{t['id']}: active without progress or lease")
        if t["state"] != "active" and (t["lease"] or t["progress"] is not None): errs.append(f"{t['id']}: lease or progress while {t['state']}")
        if t["state"] == "person" and t["kind"] != "person": errs.append(f"{t['id']}: person state on a {t['kind']} task")
    leases = [t["lease"] for t in tk if t["lease"]]
    if len(leases) != len(set(leases)): errs.append("a loop holds two leases")
    if any(l not in spec["pool"]["loops"] for l in leases): errs.append("lease by an unknown loop")
    # every old station maps to a stage
    for o in spec["old"]:
        if o["to"] not in stage_ids or any(a not in stage_ids for a in o["also"]): errs.append(f"old {o['id']}: bad mapping")
    for s in spec["stages"]:
        for w in s["was"]:
            if not any(o["id"] == w and o["to"] == s["id"] for o in spec["old"]): errs.append(f"stage {s['id']}: was {w} does not map back")
        for l in s["lanes"]:
            if not any(t["stage"] == s["id"] and t["lane"] == l["id"] for t in tk): errs.append(f"lane {s['id']}/{l['id']} is empty")
    counts = defaultdict(int)
    for t in tk: counts[t["state"]] += 1
    hard = sum(len(t["needs"]) for t in tk); soft = sum(len(t["uses"]) for t in tk)
    cols = defaultdict(int)
    for i in ids: cols[step[i]] += 1
    summary = {"tasks": len(tk), "hardLinks": hard, "softLinks": soft, "steps": max(step.values()), "perStep": dict(sorted(cols.items())),
               "widest": max(cols.values()), "states": dict(counts), "lanes": len(lanes), "stages": len(spec["stages"])}
    return errs, step, summary


if __name__ == "__main__":
    errs, step, summary = check(spec)
    if errs:
        print("ERRORS:"); [print("  " + e) for e in errs]; sys.exit(1)
    json.dump(spec, open(os.path.join(HERE, "data.json"), "w", encoding="utf-8"), ensure_ascii=False, indent=1)
    json.dump({"step": step, "summary": summary}, open(os.path.join(HERE, "data_derived.json"), "w", encoding="utf-8"), ensure_ascii=False, indent=1)
    if "--quiet" not in sys.argv:
        print(json.dumps(summary, indent=1))
