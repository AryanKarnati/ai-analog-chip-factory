"""Shared types for every module of the factory.

This file is the contract between modules. Builders import from it and never redefine these types.
Changes go through the orchestrator and DESIGN.md.
"""
from __future__ import annotations

import time
from dataclasses import asdict, dataclass, field, fields
from enum import Enum
from functools import lru_cache
from pathlib import Path
from typing import Any, Callable, Protocol, runtime_checkable

# ───────────────────────── names from the blueprint ─────────────────────────

PAGES = ("orders", "tests", "library", "requests", "journal", "tools")
RUNGS = ("ref", "guess", "model", "spice", "layout")          # R G M S L, lowest to highest
KINDS = ("make", "lab", "person", "outside")
ORACLES = ("exact", "rule deck", "inside a band", "share that passes", "judgment")
COUNCIL_CAP_OPTIONS = ("more budget", "another approach", "the fallback", "park the order")
FOUNDRY_LEASE = "foundry"                                     # lease name while the files sit at the foundry


class Status(str, Enum):
    """A task's place on the work graph (the blueprint's five statuses)."""
    BLOCKED = "blocked"   # a task it needs has never posted
    READY = "ready"       # everything it needs is on the pages; waiting for a free loop
    ACTIVE = "active"     # on a lease
    DONE = "done"         # posted, and nothing it stands on has moved since
    PERSON = "person"     # a person task waiting for its signature


class Step(str, Enum):
    """Where a task is inside its loop (the blueprint's Task loop steps, plus the branches)."""
    LOCKED = "locked"
    READY = "ready"
    CLAIM = "claim"
    READ = "read"
    TESTFIRST = "testfirst"
    MAKE = "make"
    TEST = "test"
    POST = "post"
    UNLOCK = "unlock"
    DONE = "done"
    JOURNAL = "journal"     # a failed try is being written up
    COUNCIL = "council"     # the council is deciding
    FOUNDRY = "foundry"     # outside: the files are with the foundry
    SIGN = "sign"           # person: waiting for a signature


class OrderStatus(str, Enum):
    RUNNING = "running"
    PAUSED = "paused"
    PARKED = "parked"       # the council parked it; a person may resume it
    FINISHED = "finished"


# ───────────────────────── blueprint tasks ─────────────────────────

@lru_cache(maxsize=None)
def _names(cls) -> frozenset[str]:
    """The field names of a dataclass. Kept, because the engine reads every task's state many times a second."""
    return frozenset(f.name for f in fields(cls))


@dataclass(frozen=True)
class TaskDef:
    """One task exactly as the blueprint (parallel/src/data.json) defines it, or a dynamic lab task."""
    id: str
    name: str
    stage: str
    lane: str
    flow: tuple[int, int]
    kind: str
    needs: tuple[str, ...] = ()
    uses: tuple[str, ...] = ()
    rung: str | None = None
    oracle: tuple[str, ...] = ()
    makes: str = ""
    test: str | None = None
    reads: tuple[str, ...] = ()
    writes: tuple[str, ...] = ()
    tools: tuple[str, ...] = ()
    was: str = ""
    req: tuple[str, ...] = ()
    who: str | None = None
    council: str | None = None
    redo: str | None = None
    guess: str | None = None
    sign: str | None = None
    dynamic: bool = False       # True for lab tasks the factory created from a request

    @classmethod
    def from_dict(cls, d: dict) -> "TaskDef":
        names = _names(cls)
        kw = {k: v for k, v in d.items() if k in names}
        for k in ("flow", "needs", "uses", "oracle", "reads", "writes", "tools", "req"):
            if k in kw and kw[k] is not None:
                kw[k] = tuple(kw[k])
        return cls(**kw)

    def to_dict(self) -> dict:
        d = asdict(self)
        for k, v in d.items():
            if isinstance(v, tuple):
                d[k] = list(v)
        return d


# ───────────────────────── runtime state ─────────────────────────

@dataclass
class TaskState:
    """The live state of one task in one order. Stored by store.py, changed only by engine.py."""
    order_id: str
    task_id: str
    status: Status = Status.BLOCKED
    step: Step = Step.LOCKED
    tries: int = 1                      # try number of the current or last run (×N in the UI)
    progress: float | None = None       # 0..1 while active, else None
    lease: str | None = None            # loop id, or FOUNDRY_LEASE
    lease_expires: float | None = None  # unix time; None for the foundry lease
    result_version: int = 0             # bumps each time a post changes what is on the pages; 0 = never posted
    stale: bool = False                 # something it stands on moved since it posted
    restart: bool = False               # an input moved while it was active
    sit_owed: bool = False              # its closing council sits again once nothing before it is changing
    run_open: bool = False              # a run (one or more tries) is in progress
    last_outcome: str | None = None     # 'pass' | 'fail' | 'error' | 'void' | 'expired' | None
    spent_usd: float = 0.0              # spend of the current run; reset when a new run opens (cap_usd is per run)
    spent_total_usd: float = 0.0        # spend of every run of this task in this order
    errors: int = 0                     # consecutive runs that ended in an error (not a failed test); 3 parks the order
    councils: int = 0                   # council decisions in this run; MAX_COUNCILS_PER_RUN parks the order
    cap_usd: float = 5.0
    max_tries: int = 3
    inputs: dict[str, int] = field(default_factory=dict)        # dep task id -> result_version the last post stood on
    claim_inputs: dict[str, int] = field(default_factory=dict)  # dep task id -> result_version when this run read its inputs
    extra_uses: list[str] = field(default_factory=list)         # soft links added at run time (dynamic lab tasks)
    approach_hint: str | None = None    # from the council: another approach / the fallback
    reopened: list[dict] = field(default_factory=list)   # who reopened it and why: [{by, question, choice, argument, ruler}]
    reopened_read: int = 0              # how many of these the current run has read
    post_attempt: int | None = None     # the attempt whose folder holds the result of the last post
    note: str = ""                      # one plain line for the UI
    updated_at: float = field(default_factory=time.time)

    def to_dict(self) -> dict:
        d = asdict(self)
        d["status"] = self.status.value
        d["step"] = self.step.value
        return d

    @classmethod
    def from_dict(cls, d: dict) -> "TaskState":
        names = _names(cls)
        kw = {k: v for k, v in d.items() if k in names}
        kw["status"] = Status(kw.get("status", "blocked"))
        kw["step"] = Step(kw.get("step", "locked"))
        return cls(**kw)


@dataclass
class Entry:
    """One versioned item on one of the six shared pages."""
    order_id: str
    page: str                     # one of PAGES
    key: str                      # e.g. "set-targets/tokens_per_s", "trace-ops/open", "Q-24", "chip-sim"
    version: int                  # 1, 2, 3 ... per (order, page, key)
    value: Any                    # JSON-serialisable
    author: str                   # task id, "person", or "factory"
    rung: str | None = None       # one of RUNGS, for numbers
    unit: str | None = None
    attempt_id: int | None = None
    inputs: list[dict] = field(default_factory=list)   # provenance: [{"page","key","version"}] it stood on
    hidden: bool = False          # tests page only: the hidden part no maker may read
    created_at: float = field(default_factory=time.time)
    id: int | None = None

    def to_dict(self, redact_hidden: bool = True) -> dict:
        d = asdict(self)
        if self.hidden and redact_hidden:
            d["value"] = {"sealed": True}
        return d


@dataclass
class Attempt:
    """One try of one approach of one task (or one checker / council call)."""
    order_id: str
    task_id: str
    try_n: int
    approach: int                 # 0, 1, ... (the unlike approaches made at once)
    role: str                     # 'maker' | 'checker' | 'redteam' | 'council' | 'foundry' | 'recheck' (no agent)
    workdir: str
    started_at: float = field(default_factory=time.time)
    ended_at: float | None = None
    outcome: str = "running"      # 'running' | 'pass' | 'fail' | 'error' | 'void' | 'expired'
    cost_usd: float = 0.0
    summary: str = ""
    id: int | None = None


@dataclass
class Event:
    """One line of the factory's running log (what the UI's journal feed shows)."""
    order_id: str
    kind: str                     # 'order' | 'unlock' | 'claim' | 'pass' | 'fail' | 'stale' | 'lease' | 'sign' | 'hold'
                                  # | 'council' | 'request' | 'foundry' | 'agent' | 'error' | 'finish' | 'person' | 'tool'
    message: str                  # one plain-language sentence
    task_id: str | None = None
    loop: str | None = None
    data: dict = field(default_factory=dict)
    ts: float = field(default_factory=time.time)
    id: int | None = None


# ───────────────────────── agent backends ─────────────────────────

@dataclass
class AgentCall:
    """One request to an AI agent. The agent works inside `workdir` and ends with a JSON object matching `schema`."""
    role: str                     # 'maker' | 'checker' | 'redteam' | 'council'
    order_id: str
    task_id: str
    prompt: str
    workdir: Path
    schema: dict | None = None    # JSON schema of the final structured answer
    model: str | None = None      # overrides the backend's default model
    timeout_s: float = 3600
    max_budget_usd: float | None = None
    seed: int = 0
    meta: dict = field(default_factory=dict)   # e.g. {"try": 2, "approach": 1, "kind": "make", "canary": "..."}
    cancel: Any = None            # a threading.Event; when set, the backend stops the agent at once (lease lost)
    deny_paths: list = field(default_factory=list)  # absolute paths the agent may not read or edit (DB, checker folders)
    read_paths: list = field(default_factory=list)  # what its shell may read besides its folder (machine.test_needs)
    web: bool = False             # the agent may search and read the web (tasks that must cite sources, see WEB_TOOLS)


@dataclass
class AgentResult:
    ok: bool
    data: dict | None = None      # the structured answer, parsed
    text: str = ""                # the final message as text
    cost_usd: float = 0.0
    duration_s: float = 0.0
    error: str | None = None
    transcript_path: str | None = None
    model: str | None = None
    unavailable: bool = False     # the agent service could not work (usage limit, login, outage): never a failed try
    retry_at: float | None = None # unix time when it should work again, when the service says so


class Unavailable(Exception):
    """An agent service could not work (usage limit, not logged in, outage). The task is held, not failed.
    cost_usd: what the calls before it cost (a council whose later seats could not work)."""

    def __init__(self, reason: str, retry_at: float | None = None, cost_usd: float = 0.0):
        super().__init__(reason)
        self.reason = reason
        self.retry_at = retry_at
        self.cost_usd = cost_usd


@runtime_checkable
class AgentBackend(Protocol):
    name: str                     # 'dryrun' | 'claude-code' | 'command'
    family: str                   # model family label; P5 wants the checker's family != the maker's

    def run(self, call: AgentCall, on_event: Callable[[str], None] | None = None) -> AgentResult: ...


# ───────────────────────── structured answers (JSON schemas) ─────────────────────────

_STR = {"type": "string"}
_NUM_OR_ANY = {}  # a number's value may be a number, string, list or object
_JSON_TYPES = {"object": (dict, "an object"), "array": (list, "a list"), "string": (str, "text"),
               "number": ((int, float), "a number"), "boolean": (bool, "true or false"), "null": (type(None), "null")}


def schema_problem(value: Any, schema: dict, where: str = "") -> str | None:
    """Why value does not fit one of the schemas below, in plain words, or None. Claude Code enforces a schema, another
    vendor's CLI may not. An extra key is ignored, and an optional key set to null counts as left out."""
    name = where or "the answer"
    if "anyOf" in schema:
        problems = [schema_problem(value, option, where) for option in schema["anyOf"]]
        return None if None in problems else problems[-1]
    if "type" in schema:
        types, word = _JSON_TYPES[schema["type"]]
        if not isinstance(value, types) or (schema["type"] == "number" and isinstance(value, bool)):
            return f"{name} must be {word}"
    if "enum" in schema and value not in schema["enum"]:
        return f"{name} must be one of: {', '.join(schema['enum'])}"
    if isinstance(value, dict):
        required = schema.get("required") or ()
        for key in required:
            if key not in value:
                return f"{name} has no {key}"
        for key, part in (schema.get("properties") or {}).items():
            if value.get(key) is not None or key in required:
                problem = schema_problem(value[key], part, f"{where}.{key}" if where else key)
                if problem:
                    return problem
    if isinstance(value, list) and "items" in schema:
        for i, item in enumerate(value, 1):
            problem = schema_problem(item, schema["items"], f"{name}[{i}]")
            if problem:
                return problem
    return None


MAKER_SCHEMA: dict = {
    "type": "object",
    "additionalProperties": False,
    "required": ["summary", "numbers", "artifacts", "library", "requests", "tools", "journal", "decision_needed"],
    "properties": {
        "summary": {"type": "string", "description": "What was made, in two or three plain sentences."},
        "numbers": {"type": "array", "description": "Every number this task posts to the pages.", "items": {
            "type": "object", "additionalProperties": False, "required": ["name", "value"],
            "properties": {
                "name": {"type": "string", "description": "snake_case name, unique within the task"},
                "value": _NUM_OR_ANY,
                "unit": {"type": "string"},
                "rung": {"type": "string", "enum": list(RUNGS)},
                "page": {"type": "string", "enum": list(PAGES), "description": "default 'orders'; must be one of the task's writes"},
                "checks": {"type": "string", "description": "Key of an earlier estimate this number measures again at a higher rung, e.g. 'pick-plan/mvm_energy_pj'."},
                "band": {"type": "array", "items": {"type": "number"}, "minItems": 2, "maxItems": 2,
                         "description": "For an estimate that a later task will measure: the lowest and the highest value "
                         "your result can bear. A measured value outside it runs your task again."},
                "note": {"type": "string"}}}},
        "artifacts": {"type": "array", "items": _STR, "description": "Files under outputs/ to keep on the pages."},
        "library": {"type": "array", "description": "Blocks offered to the library.", "items": {
            "type": "object", "additionalProperties": False, "required": ["name", "description"],
            "properties": {"name": {"type": "string", "description": "letters, digits, _ . - only"}, "description": _STR,
                           "files": {"type": "array", "items": _STR, "description": "the block's files under outputs/"}}}},
        "requests": {"type": "array", "description": "What the factory is missing: each becomes a lab task.", "items": {
            "type": "object", "additionalProperties": False, "required": ["kind", "title", "detail"],
            "properties": {"kind": {"type": "string", "enum": ["block", "tool", "answer", "test"]}, "title": _STR, "detail": _STR,
                           "made_by": {"type": "string", "description": "The id of the task of this order that makes it "
                                       "already, when one does. Then no lab task starts, and your task runs again when "
                                       "that one posts."}}}},
        "tools": {"type": "array", "description": "Tools this task built or changed (never a ruler).", "items": {
            "type": "object", "additionalProperties": False, "required": ["name", "file", "description"],
            "properties": {"name": _STR, "file": _STR, "description": _STR}}},
        "journal": {"type": "array", "description": "Findings that can be rerun.", "items": {
            "type": "object", "additionalProperties": False, "required": ["finding"],
            "properties": {"finding": _STR, "rerun": _STR}}},
        "seal": {"type": "array", "description": "Files of test items the factory splits by a secret draw into an open and a hidden part.",
                 "items": {"type": "object", "additionalProperties": False, "required": ["file"],
                           "properties": {"file": {"type": "string", "description": "a JSON list of items under outputs/"},
                                          "hidden_share": {"type": "number", "description": "share kept hidden, 0.1 to 0.9 (default 0.5)"}}}},
        "decision_needed": {"description": "Set only when no number can decide between options; the council decides.",
                            "anyOf": [{"type": "null"}, {
                                "type": "object", "additionalProperties": False, "required": ["question", "options"],
                                "properties": {"question": _STR, "options": {"type": "array", "items": _STR}}}]},
    },
}

CANARY = "FACTORY-CANARY-"       # every hidden test carries this and a random part (§5.5 A)

TESTWRITER_SCHEMA: dict = {
    "type": "object",
    "additionalProperties": False,
    "required": ["open_description", "hidden_description"],
    "properties": {
        "open_description": {"type": "string", "description": "What the open part checks, in plain words."},
        "hidden_description": {"type": "string", "description": "What the hidden part checks, without revealing its cases."},
        "unchanged_because": {"type": "string", "description": "Only when you left every file of your earlier test as it "
                              "was: why it already covers what is new."},
        "rulers": {"type": "array", "description": "Rulers marked missing that this test needs and you wrote.", "items": {
            "type": "object", "additionalProperties": False, "required": ["name", "file", "description"],
            "properties": {"name": _STR, "file": {"type": "string", "description": "path under your folder, e.g. rulers/check_em.py"},
                           "description": _STR}}},
    },
}

VERDICT_SCHEMA: dict = {
    "type": "object",
    "additionalProperties": False,
    "required": ["pass", "findings", "case"],
    "properties": {
        "pass": {"type": "boolean"},
        "findings": {"type": "array", "items": _STR},
        "case": {"type": "string", "description": "If it fails: the case that broke the claim, written so it can become a test."},
    },
}

COUNCIL_ANSWER_SCHEMA: dict = {
    "type": "object", "additionalProperties": False, "required": ["choice", "argument", "second", "against"],
    "properties": {"choice": _STR, "argument": _STR,
                   "second": {"type": "string", "description": "The option to fall back on if your choice fails, copied "
                              "word for word. Empty when there is none."},
                   "against": {"type": "string", "description": "The strongest argument against your own choice, in a "
                               "sentence or two."}},
}
COUNCIL_RANK_SCHEMA: dict = {
    "type": "object", "additionalProperties": False, "required": ["ranking"],
    "properties": {"ranking": {"type": "array", "items": _STR, "description": "Answer labels, best first."}},
}
COUNCIL_VOTE_SCHEMA: dict = {
    "type": "object", "additionalProperties": False, "required": ["choice", "reopen"],
    "properties": {"choice": _STR, "reopen": {"type": "array", "items": _STR, "description": "Task ids to reopen, if any."}},
}


@dataclass
class TestOutcome:
    """What running a task's test (open part, journal cases and hidden part) found."""
    passed: bool
    metrics: dict = field(default_factory=dict)
    case: str | None = None                       # the case that broke it, if it failed
    fault: str | None = None                      # what the test itself did wrong: its checker repairs it (§5.5 Y)
    details: list[dict] = field(default_factory=list)  # one per test file: {"name","part","passed","exit","tail"}


# ───────────────────────── settings ─────────────────────────

@dataclass
class AgentConfig:
    type: str = "dryrun"          # 'dryrun' | 'claude-code' | 'command'
    model: str | None = None      # e.g. 'opus', 'sonnet', 'haiku' (Claude Code aliases)
    family: str = "dryrun"        # label used for the P5 check
    command: list[str] | None = None   # 'command' backend: argv template, placeholders {prompt_file} {workdir} {model} {schema_file}
    effort: str | None = None

    @classmethod
    def from_dict(cls, d: dict | None) -> "AgentConfig":
        d = d or {}
        names = _names(cls)
        return cls(**{k: v for k, v in d.items() if k in names})


@dataclass
class Settings:
    pool_size: int = 10                    # the blueprint's 10 maker loops
    approaches: int = 2                    # unlike approaches made at once, each in its own folder
    max_tries: int = 3                     # the blueprint's maxTries
    cap_usd: float = 5.0                   # spend cap per task run
    lease_ttl_s: float = 900.0
    heartbeat_s: float = 10.0
    agent_timeout_s: float = 3600.0
    test_timeout_s: float = 900.0
    autostart: bool = True
    maker: AgentConfig = field(default_factory=lambda: AgentConfig("dryrun", None, "dryrun-maker"))
    checker: AgentConfig = field(default_factory=lambda: AgentConfig("dryrun", None, "dryrun-checker"))
    council: list[AgentConfig] = field(default_factory=lambda: [
        AgentConfig("dryrun", None, "dryrun-a"), AgentConfig("dryrun", None, "dryrun-b"), AgentConfig("dryrun", None, "dryrun-c")])
    foundry: str = "dryrun"                # 'dryrun' | 'local-precheck' | 'manual'
    dryrun_speed: float = 0.5              # seconds of wall time per blueprint sim time unit (tests use ~0.01)
    dryrun_seed: int = 2026
    dryrun_request_rate: float = 0.02      # chance a dry-run maker opens a request (becomes a lab task)
    dryrun_cost_usd: float = 0.0           # simulated cost of each dry-run agent call (tests use it to reach the cap)
    sandbox: str = "auto"                  # 'auto' | 'required' | 'off': run live agents' Bash in Claude Code's sandbox
    sandbox_domains: list[str] = field(default_factory=list)  # extra network domains a sandboxed agent may reach
    order_cap_usd: float = 0.0             # AI spend limit of one order; at the limit it parks for a person. 0 = no limit

    def to_dict(self) -> dict:
        return asdict(self)

    @classmethod
    def from_dict(cls, d: dict | None) -> "Settings":
        d = dict(d or {})
        names = _names(cls)
        kw = {k: v for k, v in d.items() if k in names}
        if "maker" in kw:
            kw["maker"] = AgentConfig.from_dict(kw["maker"])
        if "checker" in kw:
            kw["checker"] = AgentConfig.from_dict(kw["checker"])
        if "council" in kw:
            kw["council"] = [AgentConfig.from_dict(c) for c in kw["council"]]
        return cls(**kw)

    def live(self) -> bool:
        """True when a real agent (not the dry run) makes or checks: it costs money and runs commands."""
        return any(a.type != "dryrun" for a in (self.maker, self.checker, *self.council))

    def p5_ok(self) -> bool:
        """P5: the checker comes from another model family than the maker."""
        return self.checker.family != self.maker.family


LIVE_PRESET: dict = {
    "pool_size": 3, "approaches": 1, "cap_usd": 5.0, "foundry": "manual",
    "autostart": False, "order_cap_usd": 50.0,      # live orders wait for a person to press Start
    "maker": {"type": "claude-code", "model": "opus", "family": "anthropic"},
    "checker": {"type": "claude-code", "model": "sonnet", "family": "anthropic"},
    "council": [{"type": "claude-code", "model": "opus", "family": "anthropic"},
                {"type": "claude-code", "model": "sonnet", "family": "anthropic"},
                {"type": "claude-code", "model": "haiku", "family": "anthropic"}],
}

# Names a maker may give its numbers: no slashes, so a number can never land on a key the engine or checker owns.
NAME_RE = r"^[A-Za-z0-9_][A-Za-z0-9_.-]{0,63}$"
RESERVED_NAMES = frozenset({"summary", "artifacts", "signature", "accepted", "open", "hidden", "case", "form", "tools",
                            "notes", "decision", "sealed", "bands"})
SANDBOX_MODES = ("auto", "required", "off")
MAX_COUNCILS_PER_RUN = 3   # a task sent to the council this often in one run parks the order for a person; a lab task
                           # that a request made is let go instead (DESIGN §4.8)
WEB_TOOLS = frozenset({"search-papers", "cost-model"})   # a task with one of these tools must cite sources: it gets the web
RULER_OPTIONS = ("keep the ruler", "accept the change")  # the council's choices when a maker wants a ruler changed

REPO_ROOT = Path(__file__).resolve().parent.parent
BLUEPRINT_JSON = REPO_ROOT / "parallel" / "src" / "data.json"
RUNS_DIR = REPO_ROOT / "runs"
TOOLS_DIR = REPO_ROOT / ".tools"     # programs unpacked without root (bubblewrap, socat); git-ignored
LAB_DIR = REPO_ROOT / ".lab"         # the Python that agents and tests use (numpy, torch, ...); git-ignored
MODELS_DIR = REPO_ROOT / "models"    # model weights, one folder per model; git-ignored
