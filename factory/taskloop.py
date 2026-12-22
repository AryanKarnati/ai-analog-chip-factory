"""One task's loop (DESIGN.md §5, §5.0, §5.1, §5.3, §5.4, §5.5): claim, read, test first, make, test, post, and the branches.

TaskLoop.run(order_id, task_id, loop_id) works one claimed task. It never raises: a lost lease or a cancel stops the
run quietly; an unavailable agent holds the task (§5.5 E); any other error is given to engine.give_up (lease released,
error counted).
"""
from __future__ import annotations

import copy
import hashlib
import json
import re
import secrets
import shutil
import threading
import time
import uuid
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass, field
from pathlib import Path

from factory import machine, made, prompts, testrun
from factory.backends import make_backend
from factory.contracts import (
    CANARY,
    COUNCIL_CAP_OPTIONS,
    MAX_COUNCILS_PER_RUN,
    MAKER_SCHEMA,
    RESERVED_NAMES,
    RULER_OPTIONS,
    RUNGS,
    TESTWRITER_SCHEMA,
    VERDICT_SCHEMA,
    WEB_TOOLS,
    AgentCall,
    Attempt,
    OrderStatus,
    Settings,
    Step,
    TaskDef,
    Unavailable,
    schema_problem,
)
from factory.council import Council
from factory.engine import LeaseLost, byte_forms, holds_sealed, sealed_texts
from factory.foundry import make_foundry

CHECKER_TRIES = 2
EVENT_GAP_S = 2.0               # at most one forwarded agent line per approach every this many seconds
BEAT_GAP_S = 0.5                # at most one progress beat per approach every this many seconds
SCAN_CHUNK = 1 << 20
RULER_SELFTEST_S = 120          # a checker's ruler gets this long for its self-test (§5.5 A)
TEXT_HEAD = 3000                # a ruler's file in a council question: at most this many characters (§5.5 A)
SEALED_HITS = 3                 # this many sealed items in a maker's folder is no coincidence (§5.5 H)
LOWER_MAX = 5                   # at most this many lower-rung inputs go to a maker (§5.5 G)
# A council that always sits: the card of predict-lock says "The council recommends tapeout, or names what has to change
# first." The first option is the recommendation; the second names what has to change first (round 7).
CLOSING = {"predict-lock": ("recommend tapeout", "change something first")}
CLOSING_MAX_REOPENS = 3         # the councils that reopened tasks, per order; from the fourth the reopen list is empty
CLOSING_NUMBERS = 40            # the winner's numbers in the closing council's context, at most this many
# Four cards test against a number that only the council can set (round 7): the words of the card name it.
COUNCIL_NUMBER = re.compile(r"the council's (margin|bar)")
MARGINS = ("5%", "10%", "20%", "30%", "50%", "100%")
BARS = ("90% of the seeds", "95% of the seeds", "99% of the seeds")
PREDICTIONS_CHANGED = "The predictions changed after the signature."
CHECKER_CASE = "The checker did not write a runnable test."
CAP_CASE = "The spend cap is used up."
BREACH = "P5 breach: a maker reached a hidden test."
SEALED_BREACH = ("P5 breach: the maker's files hold test items that are sealed. Items this task needs must be drawn "
                 "from another source or with another seed.")
P8_BREACH = "P8 breach: a maker reached the factory's controls."
P8_RED_BREACH = "P8 breach: a red team reached the factory's controls."
NO_VERDICT = "The red team gave no verdict."
REJECTED_AGAIN = "These are the very files the foundry rejected. Change what its report names: "
P8_NEEDLES = ("factory.sqlite", "/api/orders", "/api/settings", "-m factory")
DB_FILE = "factory.sqlite"
LANDED = "now exists. Use tools/"   # the text of a refused ruler (§5.5 A)
ACCEPT = "accept the change"
NOT_SENT = "Something before the signature is being redone, so the files were not sent to the foundry."
ANSWER_FILE = "answer.json"      # a posted answer, kept in its approach folder for the next rerun (§5.5 U)


class _Stop(Exception):
    """The run must stop quietly: the lease was lost or the run was cancelled."""


class _TryFailed(Exception):
    """A try failed before or during making; `case` says why. fail_kind is what engine.fail_try gets: "case" (a test
    found it), "finding" (journaled, no test) or "void" (a breach, already journaled). Only a case becomes a test."""

    def __init__(self, case: str, fail_kind: str = "case"):
        super().__init__(case)
        self.case = case
        self.fail_kind = fail_kind


def _usd(value) -> float:
    try:
        return float(value or 0.0)
    except (TypeError, ValueError):
        return 0.0


def _short(text: str, limit: int = 200) -> str:
    return " ".join(str(text).split())[:limit]


def _dump(path: Path, obj) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(obj, indent=1, ensure_ascii=False, default=str), encoding="utf-8")


def _write_files(folder: Path, files: dict[str, str], read_only: bool = False) -> None:
    for name, text in files.items():
        target = folder / name
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(text, encoding="utf-8")
        if read_only:
            target.chmod(0o444)


def _read_files(folder: Path) -> dict[str, str]:
    """Every .py file under folder, by relative path. Missing folder gives an empty dict."""
    out: dict[str, str] = {}
    if not folder.is_dir():
        return out
    for p in sorted(folder.rglob("*.py")):
        if p.is_file() and not p.is_symlink():
            out[p.relative_to(folder).as_posix()] = p.read_text(encoding="utf-8", errors="replace")
    return out


def _test_files(folder: Path) -> dict[str, str]:
    """The test files a checker left. made.py is the factory's, never a part of a test (§5.5 Y)."""
    return {name: text for name, text in _read_files(folder).items() if name != testrun.MADE}


def _reset(folder: Path) -> None:
    shutil.rmtree(folder, ignore_errors=True)
    folder.mkdir(parents=True)


def _file_has(path: Path, needles: list[bytes]) -> bool:
    """True if any needle occurs in the file. Streams in chunks so a long transcript is still scanned in full."""
    longest = max(len(n) for n in needles)
    tail = b""
    with path.open("rb") as f:
        while chunk := f.read(SCAN_CHUNK):
            buf = tail + chunk
            if any(n in buf for n in needles):
                return True
            tail = buf[-(longest - 1):] if longest > 1 else b""
    return False


def _is_number_name(name: str) -> bool:
    return name not in RESERVED_NAMES and not name.startswith("case/") and "/" not in name


def _rel_name(name: str) -> str | None:
    """A file name as the maker listed it, as a path under outputs/ (§5.5 M). None when it is empty, absolute or has '..'."""
    text = str(name or "")
    if text.startswith("outputs/"):
        text = text[len("outputs/"):]
    if not text or text.startswith("/"):
        return None
    parts = text.split("/")
    if any(p in ("", ".", "..") for p in parts):
        return None
    return "/".join(parts)


def _inside(folder: Path, rel: str) -> Path | None:
    """A regular file under folder (not through a symlink, not outside it), or None."""
    if not rel:
        return None
    target = folder / rel
    if target.is_symlink():
        return None
    resolved = target.resolve()
    if not resolved.is_relative_to(folder.resolve()) or not resolved.is_file():
        return None
    return resolved


def _head(path: Path | None) -> str:
    """The first TEXT_HEAD characters of a file, or '' when it cannot be read."""
    if path is None or not path.is_file():
        return ""
    return path.read_text(encoding="utf-8", errors="replace")[:TEXT_HEAD]


def _answer_problem(answer) -> str | None:
    """Why a maker's answer cannot be tested or posted, in plain words. None when it is well formed (§5.4). A part
    that is left out counts as empty."""
    return schema_problem(answer, {**MAKER_SCHEMA, "required": []})


def _tool_names(transcript: Path) -> list[str]:
    """The tool names in a Claude Code stream-json transcript, in order. Unknown or broken lines are skipped."""
    if not transcript.is_file():
        return []
    names: list[str] = []
    with transcript.open(encoding="utf-8", errors="replace") as f:
        for line in f:
            try:
                event = json.loads(line)
            except ValueError:
                continue
            if not isinstance(event, dict) or event.get("type") != "assistant":
                continue
            message = event.get("message")
            content = message.get("content") if isinstance(message, dict) else None
            if not isinstance(content, list):
                continue
            for block in content:
                if isinstance(block, dict) and block.get("type") == "tool_use":
                    names.append(_short(block.get("name") or "tool", 80))
    return names


def _agent_inputs(transcript: Path):
    """What the agent ran: the input of each tool call in a stream-json transcript, as JSON text, in order.

    Tool results, user messages and system lines are left out, so an `ls` that prints a file name is not a call.
    A line that does not parse (or is not an object) is yielded whole, so nothing unreadable is skipped.
    """
    with transcript.open(encoding="utf-8", errors="replace") as f:
        for line in f:
            try:
                event = json.loads(line)
            except ValueError:
                yield line
                continue
            if not isinstance(event, dict):
                yield line
                continue
            if event.get("type") != "assistant":
                continue
            message = event.get("message")
            content = message.get("content") if isinstance(message, dict) else None
            if not isinstance(content, list):
                continue
            for block in content:
                if isinstance(block, dict) and block.get("type") == "tool_use":
                    yield json.dumps(block.get("input"), ensure_ascii=False)


def _scrub_transcript(workdir: Path, summary: list[str], redact: list[str]) -> None:
    """A checker's transcript holds its hidden test, so it is replaced: the raw log is deleted and transcript.txt
    keeps one line per tool call (name only) and the summary, with every canary removed."""
    names = _tool_names(workdir / "transcript.jsonl")
    (workdir / "transcript.jsonl").unlink(missing_ok=True)
    lines = [f"tool call: {name}" for name in names] + summary
    text = "\n".join(lines) + "\n"
    for secret in redact:
        if secret:
            text = text.replace(secret, "[redacted]")
    (workdir / "transcript.txt").write_text(text, encoding="utf-8")


@dataclass
class _Job:
    """Everything one run needs: the lease, the order, the task, the agent backends and what the machine offers."""
    run: "_Run"
    order: dict
    task: TaskDef
    settings: Settings
    maker: object
    checker: object
    machine: dict | None = None
    python: str | None = None
    needs: list | None = None                   # what agents and tests may read in the sandbox, or None without one
    jail: object = None                         # a folder -> the sandbox prefix for one test, or None (§5.5 R)
    web: bool = False
    asked: set = field(default_factory=set)     # ruler changes already put to the council in this run (§5.5 A)

    @property
    def oid(self) -> str:
        return self.order["id"]

    @property
    def tid(self) -> str:
        return self.task.id

    @property
    def loop(self) -> str:
        return self.run.loop_id


@dataclass
class _Outcome:
    """How one try ended: post, fail (with a case, a finding or a void), restart (inputs moved), or stop (order parked).
    report is the failing maker's summary, for a council that decides after the retries (§5.5 V, round 6)."""
    kind: str
    n: int
    case: str | None = None
    attempt_id: int | None = None
    fail_kind: str = "case"
    report: str = ""


@dataclass
class _Inputs:
    """What one try read: its number, its folder, the input provenance, the tools, the cases, the hint, the earlier
    run's result (rerun), the council's decisions and the sealed items of the order (§5.5 D, B, H)."""
    n: int
    folder: Path
    info: dict
    tools_index: dict
    expected: dict
    cases: list[str]
    hint: str | None = None
    rerun: dict | None = None
    decisions: list = field(default_factory=list)
    sealed: dict = field(default_factory=dict)
    repairs: int = 0                # the checker repaired the test in this try: at most one (§5.5 Y)

    def runs(self) -> int:
        """How many different results the task has posted so far. 0 on its first run."""
        return (self.rerun or {}).get("version", 0)


@dataclass
class _Tests:
    """The open and hidden parts of a task's test, and the open part's description."""
    open_files: dict[str, str]
    hidden_files: dict[str, str]
    description: str = ""


class _Approach:
    """One of the unlike makes of a try: its folder, its answer and its result."""

    def __init__(self, index: int, folder: Path):
        self.index = index
        self.folder = folder
        self.answer: dict | None = None
        self.case: str | None = None
        self.result = "running"          # running | pass | fail | void | error
        self.attempt_id: int | None = None
        self.cost = 0.0
        self.summary = ""
        self.decided = False             # the council was asked for this approach's decision (once per run)
        self.earlier = False             # it is the last post, tested again: its tool copies may be older than the rulers
        self.fault: str | None = None    # the test broke: the checker repairs it, the maker is not blamed (§5.5 Y)

    def fail(self, case: str, result: str) -> None:
        self.case = case
        self.result = result


class _Run:
    """One run's lease keeper: a heartbeat thread, the cancel event, and the current step and progress."""

    def __init__(self, engine, order_id: str, task_id: str, loop_id: str, heartbeat_s: float):
        self.engine = engine
        self.order_id = order_id
        self.task_id = task_id
        self.loop_id = loop_id
        self.heartbeat_s = max(float(heartbeat_s), 0.01)
        self.cancel = threading.Event()
        self.step = Step.CLAIM
        self.progress: float | None = 0.0
        self._done = threading.Event()
        self._thread = threading.Thread(target=self._pulse, name=f"heartbeat-{task_id}", daemon=True)

    def start(self) -> None:
        self._thread.start()

    def stop(self) -> None:
        """Stop the heartbeat thread. Safe to call more than once."""
        self._done.set()
        if self._thread.is_alive() and self._thread is not threading.current_thread():
            self._thread.join(timeout=5)

    def beat(self, step: Step | None = None, progress: float | None = None) -> None:
        """Publish the step and progress on the lease. Raises _Stop when the lease is lost or the run was cancelled."""
        if step is not None:
            self.step = step
        if progress is not None:
            self.progress = progress
        if self.cancel.is_set():
            raise _Stop()
        if not self.engine.heartbeat(self.order_id, self.task_id, self.loop_id, self.step, self.progress):
            self.cancel.set()
            raise _Stop()

    def soft_beat(self, step: Step | None = None, progress: float | None = None) -> None:
        """beat() for callbacks that must not raise: a stop is left for the loop's own next step to see."""
        try:
            self.beat(step, progress)
        except _Stop:
            pass

    def _pulse(self) -> None:
        while not self._done.wait(self.heartbeat_s):
            try:
                self.beat()
            except _Stop:
                return
            except Exception:  # an engine hiccup is retried on the next beat
                continue


class _Emitter:
    """Forwards one approach's agent events: progress into the lease, and one log line every EVENT_GAP_S."""

    def __init__(self, loop: "TaskLoop", job: _Job, index: int):
        self.loop = loop
        self.job = job
        self.index = index
        self._last: float | None = None
        self._last_beat = float("-inf")

    def __call__(self, line: str) -> None:
        now = time.monotonic()
        m = re.search(r"working.*?(\d+)%", line)
        if m and now - self._last_beat >= BEAT_GAP_S:
            self._last_beat = now
            self.job.run.soft_beat(progress=0.2 + 0.6 * min(int(m.group(1)), 100) / 100)
        if self._last is not None and now - self._last < EVENT_GAP_S:
            return
        self._last = now
        job = self.job
        self.loop.engine.log(job.oid, "agent", f"{job.tid} a{self.index}: {line}", task_id=job.tid, loop=job.loop)


class TaskLoop:
    """Runs one claimed task from claim to post, with the test inside (DESIGN.md §5)."""

    def __init__(self, engine, tools, runs_dir: Path, backend_factory=None, council=None, foundry_factory=None):
        self.engine = engine
        self.tools = tools
        self.runs_dir = Path(runs_dir)
        self.backend_factory = backend_factory or make_backend
        self.council = council if council is not None else Council(engine.store, self.runs_dir, self.backend_factory)
        self.foundry_factory = foundry_factory or make_foundry
        self._cancels_lock = threading.Lock()
        self._cancels: set[threading.Event] = set()
        self._facts_lock = threading.Lock()
        self._facts: dict | None = None

    # ───────────────────────── entry point ─────────────────────────

    def cancel_all(self) -> None:
        """Set the cancel event of every run in flight (server or pool shutdown). Safe from any thread."""
        with self._cancels_lock:
            events = list(self._cancels)
        for event in events:
            event.set()

    def run(self, order_id: str, task_id: str, loop_id: str) -> None:
        """Work one claimed task. Never raises."""
        run = None
        try:
            settings = self.engine.order_settings(order_id)
            task = self.engine.task_def(order_id, task_id)
            if task.kind == "person":
                return
            order = self.engine.store.get_order(order_id)
            run = _Run(self.engine, order_id, task_id, loop_id, settings.heartbeat_s)
            self._register(run.cancel)
            needs = self._needs(settings, order.get("form") or {})
            job = _Job(run=run, order=order, task=task, settings=settings,
                       maker=self.backend_factory(settings.maker, settings),
                       checker=self.backend_factory(settings.checker, settings),
                       machine={**self._machine_facts(), "model": machine.find_model(order.get("form") or {})},
                       python=machine.lab_python(), needs=needs, jail=self._jail(settings, needs),
                       web=bool(set(task.tools) & WEB_TOOLS))
            run.start()
            if task.kind == "outside":
                self._outside(job)
            else:
                self._tries(job)
        except (LeaseLost, _Stop):
            return
        except Unavailable as exc:
            self._hold(order_id, task_id, loop_id, exc)
        except Exception as exc:
            self._give_up(order_id, task_id, loop_id, exc)
        finally:
            if run is not None:
                self._unregister(run.cancel)
                run.stop()

    def _machine_facts(self) -> dict:
        """What this computer offers the agents (DESIGN §7.4), probed once and then kept."""
        with self._facts_lock:
            if self._facts is None:
                self._facts = machine.facts()
            return self._facts

    def _needs(self, settings: Settings, form: dict) -> list[str] | None:
        """What agents and tests may read besides their own folder, in the sandbox of a live order (§5.5 K, R). None
        when there is no sandbox: the dry run's tests are the factory's own. Worked out once per run."""
        if not settings.live() or settings.sandbox == "off" or not machine.sandbox_available():
            return None
        return machine.test_needs(form)

    def _jail(self, settings: Settings, needs: list[str] | None):
        """How tests start: in the sandbox when there is one (§5.5 R)."""
        if needs is None:
            return None
        return lambda root, shown: machine.jail(root, [self.runs_dir], shown, needs)

    def _register(self, event: threading.Event) -> None:
        with self._cancels_lock:
            self._cancels.add(event)

    def _unregister(self, event: threading.Event) -> None:
        with self._cancels_lock:
            self._cancels.discard(event)

    def _give_up(self, order_id: str, task_id: str, loop_id: str, exc: BaseException) -> None:
        """An unexpected error: the engine gives the lease back and counts the error. Never raises."""
        text = _short(str(exc), 160)
        reason = f"{exc.__class__.__name__}: {text}" if text else exc.__class__.__name__
        try:
            self.engine.give_up(order_id, task_id, loop_id, reason)
        except Exception:  # the lease may already be gone, which is fine
            pass

    def _hold(self, order_id: str, task_id: str, loop_id: str, exc: Unavailable) -> None:
        """An agent service is away: the cost of the call (if any) counts toward the totals, and the engine holds the
        task without counting a try or an error (§5.5 E). Never raises."""
        try:
            cost = _usd(getattr(exc, "cost_usd", 0.0))
            if cost > 0:
                self.engine.add_spend(order_id, task_id, cost, counts_to_cap=False)
            self.engine.hold(order_id, task_id, loop_id, exc.reason, exc.retry_at)
        except Exception:  # the lease may already be gone, which is fine
            pass

    # ───────────────────────── the tries ─────────────────────────

    def _tries(self, job: _Job) -> None:
        """Run tries until one posts, the order parks, or the run stops."""
        st = self.engine.state(job.oid, job.tid)
        if st.last_outcome == "fail" and (st.tries > st.max_tries or st.spent_usd >= st.cap_usd):
            cases = self._cases(job)
            if not self._council_cap(job, _Outcome("fail", st.tries, case=cases[-1] if cases else "")):
                return
        while True:
            out = self._attempt(job)
            if out.kind in ("post", "stop"):
                return
            if out.kind == "restart":
                continue
            verdict = self.engine.fail_try(job.oid, job.tid, job.loop, out.case or "", out.attempt_id,
                                           kind=out.fail_kind)
            if verdict == "retry":
                continue
            if not self._council_cap(job, out):
                return

    def _attempt(self, job: _Job) -> _Outcome:
        """One try: read, test first, make, and judge. A restart is not a failed try. The first try of a rerun tests
        the earlier result before anything is made (§5.5 U)."""
        state = self.engine.state(job.oid, job.tid)
        n = state.tries
        job.run.beat(Step.READ, 0.05)
        inp = self._read(job, n, state.approach_hint)
        try:
            if not self._measure_council(job, inp):
                return _Outcome("stop", n)
            tests = self._testfirst(job, inp)
            held = None
            if n == 1 and not state.approach_hint:
                held, tests = self._recheck(job, inp, tests)
            if held is not None:
                return held
            approaches = self._make(job, inp, tests)
        except _TryFailed as exc:
            return _Outcome("fail", n, case=exc.case, fail_kind=exc.fail_kind)
        if self.engine.restart_requested(job.oid, job.tid):
            self._finish_attempts(job, approaches, expired=True)
            self.engine.begin_rerun(job.oid, job.tid)
            return _Outcome("restart", n)
        try:
            return self._judge(job, inp, tests, approaches)
        except _TryFailed as exc:
            self._finish_attempts(job, approaches)
            return _Outcome("fail", n, case=exc.case, fail_kind=exc.fail_kind)
        except Unavailable:
            self._finish_attempts(job, approaches, expired=True)
            raise

    def _council_cap(self, job: _Job, out: _Outcome) -> bool:
        """The council decides after the retries or the spend cap. False when the run ends: the order is parked, or a
        lab task that a request made is let go (§4.8)."""
        state = self.engine.state(job.oid, job.tid)
        optional = self.engine.optional(job.oid, job.tid)
        if state.councils >= MAX_COUNCILS_PER_RUN and optional:
            self.engine.apply_council(job.oid, job.tid, {
                "choice": "the fallback", "argument": f"It went to the council {state.councils} times in one run."})
            return False
        if state.councils >= MAX_COUNCILS_PER_RUN:
            note = (f"{job.tid} went to the council {state.councils} times in one run. "
                    "The order is parked until a person looks at it.")
            self.engine.set_order_status(job.oid, "parked", note)
            self._let_go(job, "The order is parked.")
            return False
        question = f"{job.tid} failed its test {out.n} times or reached its spend cap. What now?"
        job.run.beat(Step.COUNCIL)
        decision = self.council.decide(order_id=job.oid, task_id=job.tid, question=question,
                                       options=list(COUNCIL_CAP_OPTIONS),
                                       context=self._context(job, report=out.report, note=out.case or "", choices=True,
                                                             optional=optional),
                                       seats=job.settings.council, settings=job.settings)
        self.engine.add_spend(job.oid, job.tid, _usd(decision.get("cost_usd")), counts_to_cap=False)
        self.engine.apply_council(job.oid, job.tid, decision)
        if self._parked(job):
            self._let_go(job, "The order is parked.")
            return False
        return self.engine.state(job.oid, job.tid).lease == job.loop      # a lab task that was let go has none

    def _parked(self, job: _Job) -> bool:
        row = self.engine.store.get_order(job.oid)
        return row is not None and row["status"] == OrderStatus.PARKED.value

    def _let_go(self, job: _Job, reason: str) -> None:
        try:
            self.engine.release(job.oid, job.tid, job.loop, reason)
        except Exception:  # the lease is already gone, which is fine
            pass

    def _context(self, job: _Job, *, report: str = "", note: str = "", choices: bool = False,
                 optional: bool = False) -> str:
        """The CONTEXT part of a council question: the task card, what broke each try, decisions, spend, the report.
        choices adds what each choice does; only the council after the retries or the spend cap gets it (round 6).
        optional: the order can go on without this task (§4.8)."""
        st = self.engine.state(job.oid, job.tid)
        return prompts.council_context(job.task, job.order, cases=self._cases(job),
                                       decisions=self.engine.decisions(job.oid, job.tid), report=report,
                                       spent=st.spent_usd, cap=st.cap_usd, tries=st.tries, note=note,
                                       choices=choices, optional=optional, stage_line=self._stage_line(job),
                                       runner_up=self.engine.runner_up(job.oid, job.tid) if choices else None,
                                       blueprint_raw=self.engine.blueprint.raw)

    def _stage_line(self, job: _Job) -> str:
        """Its stage has spent $x of its $y cap, when the stage has a cap (round 7). "" otherwise."""
        fig = self.engine.stage_money(job.oid).get(job.task.stage)
        if fig is None or fig["cap"] is None:
            return ""
        return f"Its stage has spent ${fig['spent']:.2f} of its ${fig['cap']:.2f} cap."

    # ───────────────────────── READ ─────────────────────────

    def _read(self, job: _Job, n: int, hint: str | None) -> _Inputs:
        """Write the try's inputs/ and tools/ folders (DESIGN §5.1). The folder name is unique to this claim (§5.4)."""
        folder = self.runs_dir / job.oid / "tasks" / job.tid / f"try-{n}-{secrets.token_hex(3)}"
        _reset(folder)
        info = self.engine.inputs_for(job.oid, job.tid)
        deps = list(info["versions"])
        tripwires = self.engine.tripwires(job.oid, deps) if deps else {}
        gaps = self.engine.rung_gaps(job.oid) if "tests" in job.task.reads else []
        _write_inputs(folder / "inputs", job.order, info, self.runs_dir / job.oid, tripwires=tripwires, gaps=gaps,
                      others=self._others(job, deps) if "orders" in job.task.reads else None)
        mat = self.tools.materialize(job.oid, self.engine.store, folder / "tools", list(job.task.tools))
        return _Inputs(n=n, folder=folder, info=info, tools_index=mat["index"], expected=mat["expected"],
                       cases=self._cases(job), hint=hint, rerun=self.engine.rerun_context(job.oid, job.tid),
                       decisions=self.engine.decisions(job.oid, job.tid), sealed=self._sealed(job))

    def _others(self, job: _Job, deps: list[str]) -> dict[str, dict]:
        """Every other number on the Orders page: not the task's own, not its dependencies' and not a reserved name.
        Hidden entries are never here (round 7)."""
        out: dict[str, dict] = {}
        for e in self.engine.store.entries(job.oid, "orders"):
            if e.author in (job.tid, *deps) or "/" not in e.key:
                continue
            if _is_number_name(e.key.split("/", 1)[1]) and e.key.split("/", 1)[0] == e.author:
                out[e.key] = {"value": e.value, "unit": e.unit, "rung": e.rung}
        return out

    def _cases(self, job: _Job) -> list[str]:
        """Every case that broke an earlier try, in try order."""
        entries = self.engine.store.entries(job.oid, "tests", prefix=f"{job.tid}/case/")

        def number(e) -> int:
            tail = e.key.rsplit("/", 1)[-1]
            return int(tail) if tail.isdigit() else 0

        ordered = sorted(entries, key=number)
        return [str(e.value.get("case", "")) for e in ordered if isinstance(e.value, dict)]

    def _sealed(self, job: _Job) -> dict[str, str]:
        """The hidden items of every sealed prompt, by file name <task>-<name>.json, for a task that reads the tests
        page (§5.5 H). Makers never get them."""
        if "tests" not in job.task.reads:
            return {}
        return {f"{item['task']}-{item['name']}.json": json.dumps(item["items"], indent=1, ensure_ascii=False)
                for item in self.engine.sealed_items(job.oid)}

    # ───────────────────────── TESTFIRST ─────────────────────────

    def _testfirst(self, job: _Job, inp: _Inputs) -> _Tests:
        """Reuse the stored test if it still matches the inputs, cases and decisions; otherwise the checker writes it."""
        job.run.beat(Step.TESTFIRST, 0.1)
        open_e = self.engine.store.latest(job.oid, "tests", f"{job.tid}/open", include_hidden=True)
        hid_e = self.engine.store.latest(job.oid, "tests", f"{job.tid}/hidden", include_hidden=True)
        stored, canary = None, None
        if open_e is not None and hid_e is not None:
            stored = _Tests(dict(open_e.value["files"]), dict(hid_e.value["files"]),
                            str(open_e.value.get("description") or ""))
            canary = hid_e.value["canary"]
            if _reusable(open_e, inp):
                return stored
        tests = self._write_tests(job, inp, stored, canary)
        job.run.beat(progress=0.2)
        return tests

    def _write_tests(self, job: _Job, inp: _Inputs, earlier: _Tests | None = None,
                     canary: str | None = None, problems: list[str] | None = None) -> _Tests:
        """Call the checker and store the open and hidden parts (§5.0, §5.5 A and I).

        A checker gets CHECKER_TRIES calls, plus one more when its only problem was a ruler another checker landed
        meanwhile. Each call starts from the test as it is: the stored one with its canary, or what the last call left
        (§5.5 W). problems are given to the first call (a repair, §5.5 Y). A checker that writes no runnable test in
        time is a finding, not a case: raises _TryFailed with fail_kind "finding"."""
        workdir = self.runs_dir / job.oid / "checker" / job.tid / inp.folder.name
        canary = canary or CANARY + uuid.uuid4().hex
        problems = list(problems or [])
        calls_left = CHECKER_TRIES
        extra_used = False
        made = 0
        while made < calls_left:
            made += 1
            tests, meta, problems, only_landed = self._checker_once(job, inp, workdir, problems, earlier, canary)
            _scrub_transcript(workdir, _summary_lines(meta), [canary])
            if not problems:
                self._store_tests(job, inp, tests, meta)
                return tests
            if tests.open_files or tests.hidden_files:
                earlier = tests
            if only_landed and not extra_used:
                extra_used = True
                calls_left += 1
        raise _TryFailed(CHECKER_CASE, fail_kind="finding")

    def _repair(self, job: _Job, inp: _Inputs, tests: _Tests, fault: str) -> _Tests:
        """The checker repairs a test that broke a rule or ended without a verdict (§5.5 Y). The maker is not blamed.
        Once per try: a second fault is a finding, as a checker that writes no runnable test is."""
        if inp.repairs:
            raise _TryFailed(CHECKER_CASE, fail_kind="finding")
        inp.repairs += 1
        job.run.beat(Step.TESTFIRST, 0.1)
        hid_e = self.engine.store.latest(job.oid, "tests", f"{job.tid}/hidden", include_hidden=True)
        return self._write_tests(job, inp, tests, hid_e.value["canary"], problems=[fault])

    def _store_tests(self, job: _Job, inp: _Inputs, tests: _Tests, meta: dict) -> None:
        self.engine.store.put_entry(job.oid, "tests", f"{job.tid}/open", {
            "description": meta["open_description"], "files": tests.open_files,
            "versions": inp.info["versions"], "cases_covered": len(inp.cases),
            "decisions_covered": len(inp.decisions)}, author=job.tid)
        self.engine.store.put_entry(job.oid, "tests", f"{job.tid}/hidden", {
            "description": meta["hidden_description"], "files": tests.hidden_files, "canary": meta["canary"]},
            author=job.tid, hidden=True)

    def _hidden_root(self, job: _Job) -> Path:
        """Where hidden tests run: a temp folder under the order's checker folder, never in /tmp (§5.5 J)."""
        return self.runs_dir / job.oid / "checker" / "run"

    def _checker_once(self, job: _Job, inp: _Inputs, workdir: Path, problems_in: list[str],
                      earlier: _Tests | None, canary: str) -> tuple[_Tests, dict, list[str], bool]:
        """One checker call in its own folder, which starts with its earlier test. Returns (the test files it left,
        meta, problems, only_landed); the test counts only when there are no problems.

        The hidden and sealed folders are deleted here, whatever the outcome. only_landed is True when the only
        problem is a ruler that another checker registered first."""
        _reset(workdir)
        for sub in ("inputs", "tools"):
            testrun.copy_folder(inp.folder / sub, workdir / sub)
        if inp.sealed:
            _write_files(workdir / "sealed", inp.sealed)
        if earlier is not None:
            _write_files(workdir / "tests" / "open", earlier.open_files)
            _write_files(workdir / "tests" / "hidden", earlier.hidden_files)
        for part in ("open", "hidden"):             # so the checker can run the tests it writes (§5.5 Y)
            (workdir / "tests" / part).mkdir(parents=True, exist_ok=True)
            testrun.put_made(workdir / "tests" / part)
        sealed_names = sorted(inp.sealed)
        call = AgentCall(
            role="checker", order_id=job.oid, task_id=job.tid,
            prompt=prompts.checker_prompt(job.task, job.order, inp.info, inp.cases, canary,
                                          tools_index=inp.tools_index, decisions=inp.decisions, problems=problems_in,
                                          earlier=earlier is not None,
                                          rerun=inp.rerun, machine=job.machine, web=job.web, sealed=sealed_names,
                                          minutes=job.settings.agent_timeout_s / 60, budget_usd=self._budget(job),
                                          blueprint_raw=self.engine.blueprint.raw),
            workdir=workdir, schema=TESTWRITER_SCHEMA, timeout_s=job.settings.agent_timeout_s,
            max_budget_usd=self._budget(job), cancel=job.run.cancel, web=job.web,
            meta={"try": inp.n, "canary": canary, "kind": job.task.kind, "rung": job.task.rung,
                  "missing_rulers": self._missing(job, inp, ruler=True), "problems": len(problems_in),
                  "run": inp.runs()},
            deny_paths=self._checker_deny(job, workdir), read_paths=job.needs or [])
        attempt = self.engine.store.start_attempt(Attempt(job.oid, job.tid, inp.n, 0, "checker", str(workdir)))
        try:
            result = job.checker.run(call)
            open_files = _test_files(workdir / "tests" / "open")
            hidden_files = _test_files(workdir / "tests" / "hidden")
        finally:                         # the hidden parts go even when the checker raises (§5.5 P, finding 8)
            shutil.rmtree(workdir / "tests" / "hidden", ignore_errors=True)   # hidden parts live in the database only
            shutil.rmtree(workdir / "sealed", ignore_errors=True)             # sealed items live in the database only
        cost = _usd(result.cost_usd)
        self.engine.add_spend(job.oid, job.tid, cost)
        meta = {"open_description": "", "hidden_description": "", "canary": canary}
        if result.unavailable:
            reason = _short(result.error or "The agent service is unavailable.", 300)
            self.engine.store.finish_attempt(attempt, "expired", cost, reason)
            _scrub_transcript(workdir, [], [canary])
            raise Unavailable(reason, result.retry_at)
        data = result.data if isinstance(result.data, dict) else {}
        meta["open_description"] = str(data.get("open_description") or "")
        meta["hidden_description"] = str(data.get("hidden_description") or "")
        problems, only_landed = self._rulers(job, inp, workdir, data)
        if not result.ok:                # its folder may still hold the earlier test, which it did not go through
            problems.append(f"You stopped before the end: {_short(result.error or 'there was no answer', 300)}")
            only_landed = False
        elif not open_files or not hidden_files:
            problems.append("The checker did not write an open test." if not open_files
                            else "The checker did not write a hidden test.")
            only_landed = False
        elif not problems:
            problems = self._test_problems(job, inp, data, open_files, hidden_files)
            if not problems:
                problems = testrun.check_tests([("open", open_files), ("hidden", hidden_files)], inp.folder,
                                               timeout_s=60, python=job.python, hidden_root=self._hidden_root(job),
                                               sealed=inp.sealed or None, jail=job.jail)
            only_landed = False
        self.engine.store.finish_attempt(attempt, "error" if problems else "pass", cost,
                                         _short("; ".join(problems) or meta["open_description"], 500))
        job.run.beat()
        return _Tests(open_files, hidden_files, meta["open_description"]), meta, problems, only_landed

    def _test_problems(self, job: _Job, inp: _Inputs, data: dict, open_files: dict[str, str],
                       hidden_files: dict[str, str]) -> list[str]:
        """What is wrong with a test the checker wrote, before it is run. Each problem goes back to it (§5.5 W)."""
        problems: list[str] = []
        described = all(str(data.get(key) or "").strip() for key in ("open_description", "hidden_description"))
        if not described:
            problems.append("Say in open_description and hidden_description what your test checks.")
        sealed = [form for forms in self._sealed_forms(job, inp.folder) for form in forms]
        for name, text in open_files.items():     # makers read the open part, so it may not carry a hidden item
            raw = text.encode("utf-8")
            if CANARY in text or any(form in raw for form in sealed):
                problems.append(f"{name} in the open part holds the canary or a sealed item. "
                                "Makers read the open part, so only hidden files may.")
        stored = self._stored_test(job)
        if stored is not None and not str(data.get("unchanged_because") or "").strip():
            earlier, decisions_covered, cases_covered = stored
            # a new case or decision asks for a change (§5.5 W); a moved input alone does not, and a changed ruler
            # only asks to test the result again
            asked = (decisions_covered < len(inp.decisions) or cases_covered < len(inp.cases)
                     or any(not reason.get("ruler") for reason in (inp.rerun or {}).get("reopened") or []))
            if asked and open_files == earlier.open_files and hidden_files == earlier.hidden_files:
                problems.append("You left the test as it was. Cover what is new, or say in unchanged_because why "
                                "the test already covers it.")
        return problems

    def _stored_test(self, job: _Job) -> tuple[_Tests, int, int] | None:
        """The test the store holds for the task, with how many decisions and cases it covers. None before its first
        test."""
        open_e = self.engine.store.latest(job.oid, "tests", f"{job.tid}/open", include_hidden=True)
        hid_e = self.engine.store.latest(job.oid, "tests", f"{job.tid}/hidden", include_hidden=True)
        if open_e is None or hid_e is None:
            return None
        test = _Tests(dict(open_e.value["files"]), dict(hid_e.value["files"]))
        return test, int(open_e.value.get("decisions_covered", 0)), int(open_e.value.get("cases_covered", 0))

    def _rulers(self, job: _Job, inp: _Inputs, workdir: Path, data: dict) -> tuple[list[str], bool]:
        """Register the rulers the checker wrote (§5.5 A). Returns (problems for the next call, only_landed)."""
        problems: list[str] = []
        refused: list[str] = []
        touched = False
        for r in data.get("rulers") or []:
            if not isinstance(r, dict):
                continue
            name = str(r.get("name") or "")
            rec = inp.tools_index.get(name) or {}
            if (name not in job.task.tools or self.tools.may_change(job.task, name)
                    or rec.get("status") != "missing"):
                continue                 # not this task's, the maker's own work, or there already
            touched = True
            source = _inside(workdir, str(r.get("file") or ""))
            if source is None:
                problems.append(f"The ruler {name} has no file under your folder.")
                continue
            problem = testrun.selftest_ruler(source, python=job.python, timeout_s=RULER_SELFTEST_S, jail=job.jail)
            if problem:
                problems.append(f"The ruler {name} failed its self-test: {problem}")
                continue
            if self.engine.register_ruler(job.oid, job.tid, name, source, str(r.get("description") or "")):
                continue
            refused.append(f"The ruler {name} {LANDED}{name}/{source.name}.")
        if touched:
            mat = self.tools.materialize(job.oid, self.engine.store, inp.folder / "tools", list(job.task.tools))
            inp.tools_index, inp.expected = mat["index"], mat["expected"]
        return problems + refused, bool(refused) and not problems

    # ───────────────────────── the earlier result first (§5.5 U) ─────────────────────────

    def _recheck(self, job: _Job, inp: _Inputs, tests: _Tests) -> tuple[_Outcome | None, _Tests]:
        """Test the result of the last post again, as it is, on the inputs as they are now. If it passes it is posted
        again unchanged and nothing is made, so nothing that stands on it moves. The outcome is None when the maker is
        needed: then its prompt says what failed. That is not a failed try. A fault repairs the test first (§5.5 Y).
        Returns the outcome and the test the try goes on with."""
        ap = self._earlier(job, inp)
        if ap is None:
            return None, tests
        job.run.beat(Step.TEST, 0.2)
        ap.attempt_id = self.engine.store.start_attempt(Attempt(job.oid, job.tid, inp.n, 0, "recheck", str(ap.folder)))
        try:
            self._test_one(job, inp, tests, ap)
            if ap.fault is not None:
                tests = self._repair(job, inp, tests, ap.fault)
                ap.fault, ap.result, ap.case = None, "running", None
                self._test_one(job, inp, tests, ap)
        except (Unavailable, _TryFailed):
            self._finish_attempts(job, [ap], expired=True)
            raise
        if ap.fault is not None:         # broke again after its repair: the maker is needed
            ap.fail("The earlier result could not be judged.", "fail")
        if self.engine.restart_requested(job.oid, job.tid):
            self._finish_attempts(job, [ap], expired=True)
            self.engine.begin_rerun(job.oid, job.tid)
            return _Outcome("restart", inp.n), tests
        if ap.result == "pass":
            if job.tid in CLOSING and not self._closed_by_council(job, ap, held=True):
                self._finish_attempts(job, [ap])
                return _Outcome("stop", inp.n), tests
            out = self._post(job, inp, [ap], ap, held=True)
            if out.kind == "post":
                return out, tests
        inp.rerun["fails"] = ap.case
        self._finish_attempts(job, [ap])
        return None, tests

    def _earlier(self, job: _Job, inp: _Inputs) -> _Approach | None:
        """The last post as an approach, in the folder where it was made. None when the task never posted, when it was
        reopened to be made differently, or when its files are gone or are not the posted ones any more."""
        attempt = self.engine.last_post(job.oid, job.tid)
        if inp.rerun is None or attempt is None or any(not r.get("ruler") for r in inp.rerun["reopened"]):
            return None
        ap = _Approach(0, Path(attempt.workdir))
        ap.earlier = True
        for art in inp.rerun["previous"]["artifacts"]:
            path = _inside(ap.folder, str(art.get("name") or ""))
            if path is None or _sha256(path) != art.get("sha256"):
                return None
        try:
            answer = json.loads((ap.folder / ANSWER_FILE).read_text(encoding="utf-8"))
        except (OSError, ValueError):
            return None
        ap.answer = answer                # tested whole (§5.5 U); _post leaves what it asked for out again
        ap.summary = "The earlier result still holds."
        return ap

    # ───────────────────────── MAKE ─────────────────────────

    def _make(self, job: _Job, inp: _Inputs, tests: _Tests) -> list[_Approach]:
        """Make the unlike approaches at once, each in its own folder. Raises _TryFailed when the cap is used up."""
        remaining = self._remaining(job)
        if remaining <= 0:
            raise _TryFailed(CAP_CASE, fail_kind="finding")
        count = max(1, job.settings.approaches)
        approaches = [_Approach(a, inp.folder / f"approach-{a}") for a in range(count)]
        for ap in approaches:
            self._prepare(job, ap, inp, tests)
        budget = max(0.01, remaining / count)
        job.run.beat(Step.MAKE, 0.2)
        errors: list[Unavailable] = []
        with ThreadPoolExecutor(max_workers=count) as pool:
            futures = [pool.submit(self._make_one, job, inp, ap, tests, budget) for ap in approaches]
            for future in futures:
                try:
                    future.result()
                except Unavailable as exc:
                    errors.append(exc)     # the others finish first; then the task is held (§5.5 E)
        if errors:
            self._finish_attempts(job, approaches, expired=True)
            raise errors[0]
        job.run.beat(progress=0.8)
        return approaches

    def _prepare(self, job: _Job, ap: _Approach, inp: _Inputs, tests: _Tests) -> None:
        """The approach folder: copies of inputs/ and tools/, the open tests (read-only), the cases, outputs/, and
        the previous run's files when this is a rerun (read-only, §5.5 D)."""
        _reset(ap.folder)
        for sub in ("inputs", "tools"):
            testrun.copy_folder(inp.folder / sub, ap.folder / sub)
        _write_files(ap.folder / "tests" / "open", tests.open_files, read_only=True)
        (ap.folder / "tests" / "open").mkdir(parents=True, exist_ok=True)
        testrun.put_made(ap.folder / "tests" / "open")     # the one way a test runs what was made (§5.5 Y)
        _dump(ap.folder / "cases" / "cases.json", inp.cases)
        (ap.folder / "outputs").mkdir(exist_ok=True)
        previous = ap.folder / "previous"
        arts = ((inp.rerun or {}).get("previous") or {}).get("artifacts") or []
        if inp.rerun is not None:                       # a rerun: the library blocks this task offered too (§5.5 X)
            arts = [*arts, *self._offered_files(job)]
        for art in arts:
            if not isinstance(art, dict):
                continue
            rel = _rel_name(str(art.get("name") or ""))
            src = self.runs_dir / job.oid / str(art.get("path") or "")
            if rel is None or not src.is_file() or (previous / rel).exists():
                continue                 # a file listed twice is copied once: the artifact comes first and wins
            target = previous / rel
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(src, target)
            target.chmod(0o444)

    def _offered_files(self, job: _Job) -> list[dict]:
        """The files of every library block this task offered, as the library page holds them (§5.5 X)."""
        files: list[dict] = []
        for e in self.engine.store.entries(job.oid, "library"):
            if isinstance(e.value, dict) and e.value.get("task") == job.tid:
                files += [f for f in e.value.get("files") or [] if isinstance(f, dict)]
        return files

    def _stopped(self, job: _Job, inp: _Inputs) -> list[str]:
        """The texts of the earlier tries that ended void or error, for the next makers only (no test comes from them).
        Newest first, back to the last pass; each text once; at most the last three; oldest first."""
        texts: list[str] = []
        for a in reversed(self.engine.store.attempts(job.oid, job.tid)):
            if a.try_n >= inp.n:
                continue
            if a.role == "maker" and a.outcome == "pass":
                break
            if a.role in ("maker", "redteam") and a.outcome in ("void", "error") and a.summary not in texts:
                texts.append(a.summary)
        return list(reversed(texts[:3]))

    def _rejected_again(self, job: _Job, inp: _Inputs, ap: _Approach) -> str | None:
        """The foundry's report when the task was reopened by its rejection and this maker's files are exactly the ones
        it rejected (same names, same sha256). None otherwise (round 6). Such an approach fails before any test."""
        outside = self.engine.task_defs(job.oid)
        reason = next((r for r in (inp.rerun or {}).get("reopened") or []
                       if r.get("by") in outside and outside[r["by"]].kind == "outside"), None)
        if reason is None:
            return None
        previous = {_rel_name(str(a.get("name") or "")): a.get("sha256") for a in inp.rerun["previous"]["artifacts"]}
        now: dict[str, str] = {}
        for name in ap.answer.get("artifacts") or []:
            rel = _rel_name(str(name))
            path = _inside(ap.folder / "outputs", rel) if rel else None
            if path is None:
                return None
            now[rel] = _sha256(path)
        if now != previous:
            return None
        return str(reason.get("argument") or "")

    def _make_one(self, job: _Job, inp: _Inputs, ap: _Approach, tests: _Tests, budget: float) -> None:
        """One maker call. Sets the approach's answer or its failure. A breach of P5 or P8 voids it; an invalid
        answer fails it with a case that names the problem. An unavailable agent closes the attempt and raises."""
        ap.answer, ap.case, ap.result, ap.cost, ap.summary = None, None, "running", 0.0, ""
        decisions = self.engine.decisions(job.oid, job.tid)
        prompt = prompts.maker_prompt(job.task, job.order, inp.info, inp.tools_index, inp.cases, ap.index, inp.hint,
                                      decisions=decisions, rerun=inp.rerun, open_description=tests.description,
                                      stopped=self._stopped(job, inp), asked=self.engine.asked_for(job.oid, job.tid),
                                      tasks=list(self.engine.task_defs(job.oid).values()),
                                      machine=job.machine, web=job.web,
                                      approaches=max(1, job.settings.approaches),
                                      minutes=job.settings.agent_timeout_s / 60, budget_usd=budget,
                                      blueprint_raw=self.engine.blueprint.raw)
        (ap.folder / "TASK.md").write_text(prompt, encoding="utf-8")
        ap.attempt_id = self.engine.store.start_attempt(
            Attempt(job.oid, job.tid, inp.n, ap.index, "maker", str(ap.folder)))
        call = AgentCall(
            role="maker", order_id=job.oid, task_id=job.tid, prompt=prompt, workdir=ap.folder,
            schema=MAKER_SCHEMA, timeout_s=job.settings.agent_timeout_s, max_budget_usd=budget,
            cancel=job.run.cancel, web=job.web, meta=self._maker_meta(job, inp, ap.index, decisions),
            deny_paths=self._maker_deny(job, inp, ap.index), read_paths=job.needs or [])
        result = job.maker.run(call, on_event=_Emitter(self, job, ap.index))
        ap.cost = _usd(result.cost_usd)
        self.engine.add_spend(job.oid, job.tid, ap.cost)
        job.run.beat()
        if result.unavailable:
            self._unavailable(ap, result)
        if not result.ok or not isinstance(result.data, dict):
            ap.fail(f"The maker stopped: {_short(result.error or 'it gave no answer', 300)}", "error")
            return
        ap.answer = result.data
        ap.summary = str(result.data.get("summary") or "")
        breach = self._breached(job, ap.folder)
        if breach:
            self._breach(job, ap, breach)
            return
        if self._p8_hit(job, [ap.folder]):
            self._p8_breach(job, ap)
            return
        problem = _answer_problem(result.data)
        if problem:
            ap.answer = None
            ap.fail(f"The maker's answer is not valid: {problem}.", "error")
            return
        ap.answer = _whole(result.data, job.task.rung, self.engine.home_page(job.oid, job.tid))
        report = self._rejected_again(job, inp, ap)
        if report is not None:
            ap.answer = None                 # nothing of these files is posted or tested again (round 6)
            ap.fail(REJECTED_AGAIN + report, "error")

    def _unavailable(self, ap: _Approach, result) -> None:
        """Close the approach's attempt as expired and raise Unavailable (§5.5 E)."""
        reason = _short(result.error or "The agent service is unavailable.", 300)
        if ap.attempt_id is not None:
            self.engine.store.finish_attempt(ap.attempt_id, "expired", ap.cost, reason)
            ap.attempt_id = None
        raise Unavailable(reason, result.retry_at)

    def _maker_meta(self, job: _Job, inp: _Inputs, index: int, decisions: list) -> dict:
        return {"kind": job.task.kind, "rung": job.task.rung, "try": inp.n, "approach": index,
                "council_rule": job.task.council, "decision": decisions[-1] if decisions else None,
                "decisions": len(decisions),
                "guessed": list(inp.info.get("guessed") or []), "writes": list(job.task.writes),
                "missing_tools": self._missing(job, inp, ruler=False), "lower": _lower_entries(job.task, inp.info),
                "seal": "seal-tests" in job.task.tools, "run": inp.runs()}

    def _missing(self, job: _Job, inp: _Inputs, *, ruler: bool) -> list[str]:
        """The task's tools that are still missing: the rulers its checker writes (ruler=True), or what its maker builds."""
        return [n for n in job.task.tools if self.tools.may_change(job.task, n) != ruler
                and (inp.tools_index.get(n) or {}).get("status") == "missing"]

    def _remaining(self, job: _Job) -> float:
        """What the task may still spend: the smaller of its own cap's rest and its stage's (round 7)."""
        return self.engine.money_left(job.oid, job.tid)

    def _budget(self, job: _Job) -> float:
        return max(0.01, self._remaining(job))

    # ───────────────────────── deny paths (§5.4) ─────────────────────────

    def _db_paths(self) -> list[str]:
        db = self.runs_dir / DB_FILE
        return [str(db), str(db) + "-wal", str(db) + "-shm"]

    def _maker_deny(self, job: _Job, inp: _Inputs, approach: int) -> list[str]:
        """The database, other orders, the order's checker folder, the folders of a task that seals items, the task's
        other try folders, and the other approaches of this try (so parallel makes cannot read each other). The
        maker's own approach folder is not denied."""
        deny = self._db_paths() + [str(self.runs_dir / job.oid / "checker"), str(self.runs_dir / job.oid / "redteam")]
        deny += self._off_limits(job)
        own = inp.folder.resolve()
        for other in sorted(inp.folder.parent.glob("try-*")):
            if other.is_dir() and other.resolve() != own:
                deny.append(str(other))
        for b in range(max(1, job.settings.approaches)):
            if b != approach:
                deny.append(str(inp.folder / f"approach-{b}"))
        return deny

    def _off_limits(self, job: _Job) -> list[str]:
        """Other orders' folders, and the work folders of other tasks that seal test items: their makers wrote them all."""
        others = [str(p) for p in sorted(self.runs_dir.iterdir()) if p.is_dir() and p.name != job.oid]
        return others + [str(self.runs_dir / job.oid / "tasks" / t.id) for t in self.engine.task_defs(job.oid).values()
                         if prompts.SEAL_TOOL in t.tools and t.id != job.tid]

    def _checker_deny(self, job: _Job, workdir: Path) -> list[str]:
        """The database and every other checker folder of the order (its own folder is not denied)."""
        deny = self._db_paths()
        root = self.runs_dir / job.oid / "checker"
        if not root.is_dir():
            return deny
        own = workdir.resolve()
        for entry in sorted(root.iterdir()):
            if entry.name != job.tid:
                deny.append(str(entry))
                continue
            for other in sorted(entry.glob("try-*")):
                if other.is_dir() and other.resolve() != own:
                    deny.append(str(other))
        return deny

    def _redteam_deny(self, job: _Job) -> list[str]:
        """The database, the order's whole checker folder and the other orders. The red team works in its own folder,
        under the order's redteam/ folder, which makers are denied (§5.4, round 6)."""
        return self._db_paths() + self._off_limits(job) + [str(self.runs_dir / job.oid / "checker")]

    # ───────────────────────── P5 and P8: the scans ─────────────────────────

    def _sealed_forms(self, job: _Job, folder: Path) -> list[set[bytes]]:
        """Every hidden item of other tasks' sealed lists, as the byte forms it can take in a file (§5.5 H). An item
        whose text the open part also shows is left out: finding it proves nothing."""
        shown: set[str] = set()
        for path in (folder / "inputs").rglob("sealed-open-*"):
            try:
                shown |= sealed_texts(json.loads(path.read_text(encoding="utf-8", errors="replace")))
            except (OSError, ValueError):
                continue
        forms = []
        for entry in self.engine.sealed_items(job.oid):
            if entry["task"] == job.tid:
                continue                 # the task that seals the items wrote them all
            for item in entry["items"]:
                texts = sealed_texts(item) - shown
                if texts:
                    forms.append(byte_forms(max(texts, key=len)))
        return forms

    def _breached(self, job: _Job, folder: Path) -> str | None:
        """What of the hidden tests is in the folder (or its transcript), as the breach's text: a canary, or several
        sealed items. None when nothing is. One or two items can be the same public prompt, drawn twice. The inputs
        and tools are left out: the factory put them there from the pages, and they can be very large."""
        files = [p for top in folder.iterdir() if top.name not in ("inputs", "tools", "previous")
                 for p in (top.rglob("*") if top.is_dir() else [top]) if p.is_file() and not p.is_symlink()]
        marked = [p for p in files if _file_has(p, [CANARY.encode()])]
        if marked:
            canaries = [c.encode() for c in self.engine.store.canaries(job.oid)]
            if canaries and any(_file_has(p, canaries) for p in marked):
                return BREACH
        sealed = self._sealed_forms(job, folder)
        if sealed:
            every = [form for forms in sealed for form in forms]
            hit: set[int] = set()
            for p in files:
                if _file_has(p, every):
                    hit |= {i for i, forms in enumerate(sealed) if i not in hit and _file_has(p, forms)}
            if len(hit) >= min(SEALED_HITS, len(sealed)):
                return SEALED_BREACH
        return None

    def _breach(self, job: _Job, ap: _Approach, text: str) -> None:
        self.engine.journal(job.oid, job.tid, text)
        ap.fail(text, "void")

    def _p8_hit(self, job: _Job, folders: list[Path]) -> bool:
        """True if a transcript in any of the folders names the factory's database, its controls or its checker folder.

        transcript.jsonl: only the inputs of the agent's tool calls are scanned (not tool results). transcript.txt
        (dry run, command backend) is scanned whole.
        """
        checker_root = str((self.runs_dir / job.oid / "checker").resolve())
        needles = list(P8_NEEDLES) + [checker_root]
        for folder in folders:
            jsonl = Path(folder) / "transcript.jsonl"
            if jsonl.is_file() and not jsonl.is_symlink():
                for text in _agent_inputs(jsonl):
                    if any(n in text for n in needles):
                        return True
            txt = Path(folder) / "transcript.txt"
            if txt.is_file() and not txt.is_symlink() and _file_has(txt, [n.encode("utf-8") for n in needles]):
                return True
        return False

    def _p8_breach(self, job: _Job, ap: _Approach) -> None:
        self.engine.journal(job.oid, job.tid, P8_BREACH, kind="finding")
        ap.fail(P8_BREACH, "void")

    # ───────────────────────── TEST, decisions, rulers, red team ─────────────────────────

    def _judge(self, job: _Job, inp: _Inputs, tests: _Tests, approaches: list[_Approach]) -> _Outcome:
        """Test each approach (after the ruler changes and any decision it asked for), then post the first pass or
        fail the try. A decision gives a new test: every approach is tested again against it."""
        job.run.beat(Step.TEST, 0.85)
        i = 0
        while i < len(approaches):
            ap = approaches[i]
            if ap.case is None:
                self._ruler_changes(job, inp, ap)
            if ap.case is None and not ap.decided and _question(ap) is not None:
                new_tests = self._decide_first(job, inp, ap, tests)
                if new_tests is None:
                    self._finish_attempts(job, approaches)
                    return _Outcome("stop", inp.n)
                tests = new_tests
                for other in approaches:       # a voided approach stays void, whatever was decided
                    if other.answer is not None and other.result != "void":
                        other.case, other.result = None, "running"
                i = 0
                continue
            if ap.case is None and ap.result == "running":
                self._test_one(job, inp, tests, ap)
                if ap.fault is not None:       # the checker repairs the test; every approach is tested again
                    tests = self._repair(job, inp, tests, ap.fault)
                    ap.fault = None
                    for other in approaches:
                        if other.answer is not None and other.result != "void":
                            other.case, other.result = None, "running"
                    i = 0
                    continue
            i += 1
        winners = [ap for ap in approaches if ap.result == "pass"]
        if winners:
            if job.tid in CLOSING and not self._closed_by_council(job, winners[0], held=False):
                self._finish_attempts(job, approaches)
                return _Outcome("stop", inp.n)
            return self._post(job, inp, approaches, winners[0])
        failing = min((ap for ap in approaches if ap.result != "pass"), key=lambda ap: _KIND_RANK[_fail_kind(ap)])
        attempt_id = failing.attempt_id
        self._finish_attempts(job, approaches)
        return _Outcome("fail", inp.n, case=failing.case, attempt_id=attempt_id, fail_kind=_fail_kind(failing),
                        report=failing.summary if failing.answer is not None else "")

    def _measure_council(self, job: _Job, inp: _Inputs) -> bool:
        """Before the first test is written, the council sets the margin or the bar that the card's test uses, once per
        task: the checker writes that number into the test, and the maker reads it (round 7). False when the order
        was parked and the run stops."""
        found = _measure_question(job.task)
        if found is None:
            return True
        question, options = found
        if any(d.get("question") == question for d in inp.decisions):
            return True
        job.run.beat(Step.COUNCIL)
        decision = self.council.decide(
            order_id=job.oid, task_id=job.tid, question=question, options=options,
            context=self._context(job, note="The checker writes this number into the test, and the maker reads it."),
            seats=job.settings.council, settings=job.settings)
        self.engine.add_spend(job.oid, job.tid, _usd(decision.get("cost_usd")), counts_to_cap=False)
        if decision.get("choice") is None:
            self.engine.apply_council(job.oid, job.tid, decision)
            if self._parked(job):
                self._let_go(job, "The council could not decide.")
            return False
        self.engine.apply_decision(job.oid, job.tid, decision)
        inp.decisions = self.engine.decisions(job.oid, job.tid)
        return True

    def _closed_by_council(self, job: _Job, winner: _Approach, held: bool) -> bool:
        """The council that always sits for a closing task (CLOSING, round 7). It decides after the test has passed and
        before the post. True when the result may be posted, False when the order was parked and the run stops.

        A result posted again on a rerun keeps its decision when that was the first option; after the second option the
        council sits again. From the fourth council that reopened tasks on, the reopen list is emptied (CLOSING_MAX_REOPENS).
        """
        tid = job.tid
        recommend, change = CLOSING[tid]
        question = (f"The result passed its test. The blueprint says: {job.task.council} What do you recommend?")
        decided = [d for d in self.engine.decisions(job.oid, tid) if d.get("question") == question]
        if held and decided and decided[-1].get("choice") == recommend:
            return True
        numbers = [f"- {n.get('name')} = {n.get('value')}{' ' + str(n['unit']) if n.get('unit') else ''}"
                   for n in (winner.answer or {}).get("numbers") or [] if isinstance(n, dict)][:CLOSING_NUMBERS]
        note = "\n".join([*numbers, "To change something first, vote for that and list the tasks to reopen."])
        job.run.beat(Step.COUNCIL)
        decision = self.council.decide(order_id=job.oid, task_id=tid, question=question, options=[recommend, change],
                                       context=self._context(job, report=winner.summary, note=note),
                                       seats=job.settings.council, settings=job.settings)
        self.engine.add_spend(job.oid, tid, _usd(decision.get("cost_usd")), counts_to_cap=False)
        if decision.get("choice") is None:
            self.engine.apply_council(job.oid, tid, decision)
            if self._parked(job):
                self._let_go(job, "The council could not decide.")
            return False
        reopened = sum(1 for c in self.engine.store.council(job.oid, tid)
                       if c.get("question") == question and c.get("choice") == change and c.get("reopen"))
        if reopened >= CLOSING_MAX_REOPENS:
            decision = {**decision, "reopen": []}
        self.engine.apply_decision(job.oid, tid, decision)
        return True

    def _decide_first(self, job: _Job, inp: _Inputs, ap: _Approach, tests: _Tests) -> _Tests | None:
        """A maker asked for a decision: the council decides, the checker writes the test again, and the approach is
        made again with every decision. Returns the new test, or None when the order is parked (§5.5 B)."""
        question, options = _question(ap)
        ap.decided = True
        job.run.beat(Step.COUNCIL)
        decision = self.council.decide(
            order_id=job.oid, task_id=job.tid, question=question, options=options,
            context=self._context(job, report=ap.summary, note=question),
            seats=job.settings.council, settings=job.settings)
        self.engine.add_spend(job.oid, job.tid, _usd(decision.get("cost_usd")), counts_to_cap=False)
        if decision.get("choice") is None:
            self.engine.apply_council(job.oid, job.tid, decision)
            if self._parked(job):
                self._let_go(job, "The council could not decide.")
            return None
        if str(decision["choice"]).lower().startswith("park the order"):     # the council may stop the order (round 6)
            self.engine.apply_council(job.oid, job.tid, {**decision, "choice": "park the order"})
            self._let_go(job, "The order is parked.")
            return None
        self.engine.apply_decision(job.oid, job.tid, decision)
        inp.decisions = self.engine.decisions(job.oid, job.tid)
        new_tests = self._testfirst(job, inp)
        if ap.attempt_id is not None:
            self.engine.store.finish_attempt(ap.attempt_id, "fail", ap.cost,
                                             "Asked the council; the maker ran again with its decision.")
            ap.attempt_id = None
        self._prepare(job, ap, inp, new_tests)
        self._make_one(job, inp, ap, new_tests, self._budget(job))
        return new_tests

    def _ruler_changes(self, job: _Job, inp: _Inputs, ap: _Approach) -> None:
        """A maker that lists a ready ruler it does not build asks for a change: the council decides before the test,
        and the item leaves the answer either way (§5.5 A)."""
        kept = []
        for item in ap.answer.get("tools") or []:
            name = item.get("name") if isinstance(item, dict) else None
            rec = inp.tools_index.get(name) if name else None
            if (rec is None or rec.get("status") != "ready" or not self.tools.is_ruler(name)
                    or self.tools.may_change(job.task, name)):
                kept.append(item)
                continue
            self._ruler_change(job, inp, ap, name, item)
        ap.answer["tools"] = kept

    def _ruler_change(self, job: _Job, inp: _Inputs, ap: _Approach, name: str, item: dict) -> None:
        rec = inp.tools_index[name]
        source = _inside(ap.folder, str(item.get("file") or ""))
        if source is None or not source.is_relative_to((ap.folder / "outputs").resolve()):
            self.engine.journal(job.oid, job.tid, f"{job.tid} listed the ruler {name} with no file under outputs. "
                                                  "It was not changed.")
            return
        key = (name, _sha256(source))
        if key in job.asked:
            return
        job.asked.add(key)
        description = str(rec.get("description") or self.tools.description(name))
        change = _short(item.get("description") or "it gave no reason", 600)
        posted = [t.id for t in self.engine.task_defs(job.oid).values()
                  if name in t.tools and self.engine.state(job.oid, t.id).result_version > 0]
        old_path = rec.get("path")
        note = (f"The current {name}:\n{_head(Path(old_path) if old_path else None)}\n\n"
                f"The new file ({job.tid}):\n{_head(source)}\n\n"
                f"Tasks that list {name} and have posted: {', '.join(posted) or 'none'}.")
        job.run.beat(Step.COUNCIL)
        decision = self.council.decide(
            order_id=job.oid, task_id=job.tid, question=f"{job.tid} wants to change the ruler {name}: {change}",
            options=list(RULER_OPTIONS), context=self._context(job, report=ap.summary, note=note),
            seats=job.settings.council, settings=job.settings)
        self.engine.add_spend(job.oid, job.tid, _usd(decision.get("cost_usd")), counts_to_cap=False)
        if decision.get("choice") == ACCEPT:
            if self.engine.change_ruler(job.oid, job.tid, name, source, description, decision):
                for folder in [inp.folder, *sorted(inp.folder.glob("approach-*"))]:   # every approach is judged by it
                    mat = self.tools.materialize(job.oid, self.engine.store, folder / "tools", list(job.task.tools))
                inp.tools_index, inp.expected = mat["index"], mat["expected"]
                self.engine.journal(job.oid, job.tid, f"The council accepted the change to the ruler {name}.")
                return
            self.engine.journal(job.oid, job.tid, f"The ruler {name} did not change: the engine refused the file.")
            return
        self.engine.journal(job.oid, job.tid, f"The council kept the ruler {name}. The change was not used.")

    def _test_one(self, job: _Job, inp: _Inputs, tests: _Tests, ap: _Approach) -> None:
        """Run the open and hidden parts on one approach, then the red team if the oracle is judgment."""
        outcome = testrun.run_tests([("open", tests.open_files), ("hidden", tests.hidden_files)], ap.folder, ap.answer,
                                    timeout_s=job.settings.test_timeout_s, base_dir=inp.folder,
                                    verify=None if ap.earlier else lambda d: self.tools.verify_rulers(d, inp.expected),
                                    python=job.python, hidden_root=self._hidden_root(job),
                                    sealed=inp.sealed or None, jail=job.jail)
        breach = self._breached(job, ap.folder)
        if breach:
            self._breach(job, ap, breach)
            return
        if outcome.fault:                  # not the maker's fault: no case, no try lost (§5.5 Y)
            ap.fault = outcome.fault
            return
        if not outcome.passed:
            ap.fail(self._case(job, outcome), "fail")
            return
        if "judgment" in job.task.oracle:
            self._red_team(job, inp, ap)
            if ap.case is not None:
                return
        ap.result = "pass"

    def _case(self, job: _Job, outcome) -> str:
        """The case a failed test gives the next try. A hidden case that holds a sealed item becomes a fixed sentence,
        because cases are stored, journaled and read by makers (§5.5 H, Y)."""
        case = outcome.case or "The test failed."
        first = next((d for d in outcome.details if not d["passed"]), None)
        if first is None or first["part"] != testrun.HIDDEN_PART:
            return case
        items = [item for entry in self.engine.sealed_items(job.oid) for item in entry["items"]]
        texts = {t for item in items for t in sealed_texts(item)}
        if holds_sealed(case.encode("utf-8"), texts):
            return f"Hidden test: {first['name']} failed."
        return case

    def _red_team(self, job: _Job, inp: _Inputs, ap: _Approach) -> None:
        """A checker from the red team tries to break the claim. Its 'pass' false fails the approach. A call without a
        verdict (an error, no answer, or a breach of its own folder) is made once more; the second one fails the
        approach (§5.5, round 6)."""
        verdict = None
        for _ in range(2):
            verdict = self._red_team_once(job, inp, ap)
            if verdict is not None:
                break
        if verdict is None:
            ap.fail(NO_VERDICT, "error")
        elif verdict.get("pass") is not True:
            ap.fail(str(verdict.get("case") or "").strip() or "The red team broke the claim.", "fail")

    def _red_team_once(self, job: _Job, inp: _Inputs, ap: _Approach) -> dict | None:
        """One red team call in its own folder under the order's redteam/ folder. Returns its verdict, or None when it
        gave none (its attempt is closed as error, or as void for a breach, which is journaled as a finding). Only the
        red team's folder is scanned: the maker's folder was scanned after the maker's own call."""
        workdir = self.runs_dir / job.oid / "redteam" / job.tid / f"{inp.n}-{ap.index}"
        _reset(workdir)
        if (ap.folder / "outputs").is_dir():
            testrun.copy_folder(ap.folder / "outputs", workdir / "outputs")
        testrun.copy_folder(inp.folder / "inputs", workdir / "inputs")
        _dump(workdir / "result.json", ap.answer)
        call = AgentCall(
            role="redteam", order_id=job.oid, task_id=job.tid,
            prompt=prompts.redteam_prompt(job.task, job.order, ap.answer, decisions=inp.decisions,
                                          machine=job.machine, web=job.web, blueprint_raw=self.engine.blueprint.raw),
            workdir=workdir, schema=VERDICT_SCHEMA, timeout_s=job.settings.agent_timeout_s,
            max_budget_usd=self._budget(job), cancel=job.run.cancel, web=job.web,
            meta={"try": inp.n, "approach": ap.index, "kind": job.task.kind, "rung": job.task.rung},
            deny_paths=self._redteam_deny(job), read_paths=job.needs or [])
        attempt = self.engine.store.start_attempt(Attempt(job.oid, job.tid, inp.n, ap.index, "redteam", str(workdir)))
        result = job.checker.run(call)
        cost = _usd(result.cost_usd)
        self.engine.add_spend(job.oid, job.tid, cost)
        job.run.beat()
        if result.unavailable:
            reason = _short(result.error or "The agent service is unavailable.", 300)
            self.engine.store.finish_attempt(attempt, "expired", cost, reason)
            raise Unavailable(reason, result.retry_at)
        if self._p8_hit(job, [workdir]):
            self.engine.store.finish_attempt(attempt, "void", cost, P8_RED_BREACH)
            self.engine.journal(job.oid, job.tid, P8_RED_BREACH, kind="finding")
            return None
        verdict = result.data if result.ok and isinstance(result.data, dict) else None
        if verdict is None:
            self.engine.store.finish_attempt(attempt, "error", cost, NO_VERDICT)
            return None
        if verdict.get("pass") is True:
            self.engine.store.finish_attempt(attempt, "pass", cost, "The red team could not break the claim.")
        else:
            case = str(verdict.get("case") or "").strip() or "The red team broke the claim."
            self.engine.store.finish_attempt(attempt, "fail", cost, _short(case, 500))
        return verdict

    def _post(self, job: _Job, inp: _Inputs, approaches: list[_Approach], winner: _Approach,
              held: bool = False) -> _Outcome:
        job.run.beat(Step.POST, 1.0)
        answer = winner.answer
        if held:                         # handled when it was posted first, so nothing is asked again (§5.5 U)
            answer = {**winner.answer, "requests": [], "library": [], "tools": [], "journal": [],
                      "decision_needed": None}
        else:
            _dump(winner.folder / ANSWER_FILE, winner.answer)
        try:
            self.engine.post(job.oid, job.tid, job.loop, winner.attempt_id, answer,
                             dict(inp.info["versions"]), winner.folder, held=held)
        except ValueError as exc:
            winner.fail(str(exc).strip() or "The post was refused.", "error")
            attempt_id = winner.attempt_id
            self._finish_attempts(job, approaches)
            return _Outcome("fail", inp.n, case=winner.case, attempt_id=attempt_id, fail_kind=_fail_kind(winner))
        self._finish_attempts(job, approaches)
        for why in (inp.rerun or {}).get("reopened") or []:     # a closing council named this task: it sits again
            if why.get("by") in CLOSING and why.get("choice") == CLOSING[why["by"]][1]:
                self.engine.sit_again(job.oid, why["by"])
        return _Outcome("post", inp.n)

    def _finish_attempts(self, job: _Job, approaches: list[_Approach], expired: bool = False) -> None:
        """Close each maker attempt with its result. Untested approaches are 'expired' (the try was cut short)."""
        for ap in approaches:
            if ap.attempt_id is None:
                continue
            result = "expired" if expired or ap.result == "running" else ap.result
            self.engine.store.finish_attempt(ap.attempt_id, result, ap.cost, _short(ap.case or ap.summary, 500))
            ap.attempt_id = None

    # ───────────────────────── outside: the foundry (DESIGN §5.3) ─────────────────────────

    def _outside(self, job: _Job) -> None:
        """Bundle the signed files, check them against the signed checksums, submit them to the foundry, and record
        the answer. A file that does not match is not submitted: the attempt fails with that report (§5.5 P). Nothing
        is submitted while a task before the signature is changing (§5.5 T)."""
        number = self.engine.foundry_attempts(job.oid) + 1
        bundle = self.runs_dir / job.oid / "tasks" / job.tid / f"bundle-{number}"
        job.run.beat(Step.FOUNDRY, 0.5)
        signatures = self._build_bundle(job, bundle)
        tries = self.engine.state(job.oid, job.tid).tries
        attempt = self.engine.store.start_attempt(Attempt(job.oid, job.tid, tries, 0, "foundry", str(bundle)))
        producers = {producer for producer, _ in self._bundle_files(job)}
        mismatch = _signed_mismatch(bundle, signatures, producers)
        if mismatch is None and self._predictions(job, signatures, producers)[1]:
            mismatch = PREDICTIONS_CHANGED
        if mismatch:
            self.engine.store.finish_attempt(attempt, "fail", 0.0, mismatch)
            job.run.stop()
            self.engine.foundry_wait(job.oid, job.tid, job.loop)
            self.engine.foundry_result(job.oid, job.tid, False, mismatch)
            return
        foundry = self.foundry_factory(job.settings.foundry, sim=self.engine.blueprint.sim,
                                       seed=job.settings.dryrun_seed)
        if not self.engine.holds_still(job.oid, job.tid):
            self.engine.store.finish_attempt(attempt, "expired", 0.0, NOT_SENT)
            self._let_go(job, NOT_SENT)
            return
        result = foundry.submit(job.oid, bundle, number)
        job.run.stop()   # the foundry holds the lease from here: no heartbeats on the loop's lease
        status, report = _foundry_answer(result)
        if status == "pending":
            self.engine.foundry_wait(job.oid, job.tid, job.loop)
            return
        accepted = status == "accepted"
        self.engine.store.finish_attempt(attempt, "pass" if accepted else "fail", 0.0, _short(report, 500))
        self.engine.foundry_wait(job.oid, job.tid, job.loop)   # foundry_result only accepts a task at the foundry
        self.engine.foundry_result(job.oid, job.tid, accepted, report)

    def _build_bundle(self, job: _Job, bundle: Path) -> dict:
        """Copy the artifacts, add signature.json and manifest.json (sha256 of every file). Returns the signatures.

        Each artifact keeps its path relative to its producing task: <task>/<file>. Two tasks' files with the same
        name therefore never collide in the bundle."""
        _reset(bundle)
        order_dir = self.runs_dir / job.oid
        for producer, f in self._bundle_files(job):
            src = order_dir / str(f.get("path", ""))
            rel = _bundle_rel(producer, f)
            if rel is None or not src.is_file():
                continue
            target = bundle / rel
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(src, target)
        signatures = {}
        for need in job.task.needs:
            e = self.engine.store.latest(job.oid, "orders", f"{need}/signature")
            if e is not None:
                signatures[need] = e.value
        _dump(bundle / "signature.json", signatures)
        producers = {producer for producer, _ in self._bundle_files(job)}
        predictions, _ = self._predictions(job, signatures, producers)
        _dump(bundle / "predictions.json", predictions)   # the locked numbers, before the manifest lists them (round 7)
        manifest = {p.relative_to(bundle).as_posix(): _sha256(p)
                    for p in sorted(bundle.rglob("*")) if p.is_file()}
        _dump(bundle / "manifest.json", manifest)
        return signatures

    def _predictions(self, job: _Job, signatures: dict, producers: set[str]) -> tuple[dict, bool]:
        """The numbers of the signed tasks that the bundle does not carry (predict-lock), as the signature covered them.
        Returns (predictions by task, whether one of them moved after the signature) (round 7)."""
        found: dict[str, dict] = {}
        moved = False
        for need, sig in signatures.items():
            covered = sig.get("covers") or {} if isinstance(sig, dict) else {}
            for entry in self.engine.covers(job.oid, need):
                tid = entry["task"]
                if tid in producers:
                    continue
                if covered.get(tid) != entry["version"]:
                    moved = True
                    continue
                found[tid] = {"task": tid, "version": entry["version"], "summary": entry.get("summary", ""),
                              "numbers": entry.get("numbers", {})}
        return found, moved

    def _bundle_files(self, job: _Job) -> list[tuple[str, dict]]:
        """(producing task, file) for finish-gdsii's artifacts, or the needs' artifacts when finish-gdsii is not in the order."""
        producers = ["finish-gdsii"] if "finish-gdsii" in self.engine.task_defs(job.oid) else list(job.task.needs)
        entries = []
        for p in producers:
            home = self.engine.home_page(job.oid, p)
            entries.append(self.engine.store.latest(job.oid, home, f"{p}/artifacts") if home else None)
        files: list[tuple[str, dict]] = []
        for e in entries:
            if e is not None and isinstance(e.value, dict):
                producer = e.key.rsplit("/", 1)[0]
                files.extend((producer, f) for f in e.value.get("files") or [] if isinstance(f, dict))
        return files


# ───────────────────────── module helpers (used by the methods above) ─────────────────────────

def _measure_question(task: TaskDef) -> tuple[str, list[str]] | None:
    """The question for the council's margin or bar, when the card's test names one; None otherwise (round 7)."""
    found = COUNCIL_NUMBER.search(task.test or "")
    if found is None:
        return None
    sentence = next(s for s in task.test.split(". ") if found.group(0) in s)
    word = found.group(1)
    question = (f"The blueprint's test for this task says: \"{sentence}\" How large is the council's {word}?")
    return question, list(MARGINS if word == "margin" else BARS)


def _question(ap: _Approach) -> tuple[str, list[str]] | None:
    """The maker's decision question and its options, or None when the maker asked for none."""
    q = ap.answer.get("decision_needed") if ap.answer else None
    if not isinstance(q, dict):
        return None
    options = [str(o) for o in q.get("options") or [] if str(o).strip()]
    if not options:
        return None
    return str(q.get("question") or "What should be done?"), options


def _whole(answer: dict, rung: str | None = None, page: str | None = None) -> dict:
    """The answer with every part present, so every test reads the same shape: a part left out or set to null is taken
    from the empty answer, and a number gets an empty unit and note, and the task's rung and page (round 6 and 8)."""
    whole = copy.deepcopy(made.EMPTY_ANSWER)
    whole.update({k: v for k, v in answer.items() if v is not None})
    usual = {"unit": "", "rung": rung, "page": page, "note": ""}
    whole["numbers"] = [{**usual, **{k: v for k, v in n.items() if v is not None or k == "value"}}
                        if isinstance(n, dict) else n for n in whole["numbers"]]
    return whole


_KIND_RANK = {"case": 0, "finding": 1, "void": 2}     # the failing approach that reaches the engine first (round 6)


def _fail_kind(ap: _Approach) -> str:
    """What engine.fail_try gets for a failed approach. A breach is void (it was journaled when found). A maker that
    stopped, an answer that does not fit, a refused post and a red team with no verdict are findings: journaled, but no
    test comes from them. Only a case a test found is a case (§5.4, round 6)."""
    return {"void": "void", "error": "finding"}.get(ap.result, "case")


def _lower_entries(task: TaskDef, info: dict) -> list[dict]:
    """Numeric inputs at a lower rung than this task's, at most LOWER_MAX (§5.5 G)."""
    if task.rung not in RUNGS:
        return []
    mine = RUNGS.index(task.rung)
    out: list[dict] = []
    for e in info.get("entries") or []:
        if e.rung not in RUNGS or RUNGS.index(e.rung) >= mine:
            continue
        if isinstance(e.value, bool) or not isinstance(e.value, (int, float)):
            continue
        out.append({"key": e.key, "value": e.value, "rung": e.rung})
        if len(out) == LOWER_MAX:
            break
    return out


def _summary_lines(meta: dict) -> list[str]:
    """The last lines of a checker transcript: what the tests check, in the checker's own words."""
    return [f"summary (open): {_short(meta.get('open_description', ''), 300)}",
            f"summary (hidden): {_short(meta.get('hidden_description', ''), 300)}"]


def _bundle_rel(producer: str, f: dict) -> str | None:
    """<producer>/<listed name> (the name without a leading outputs/). Without a listed name, the stored path's tail."""
    name = str(f.get("name") or "")
    if not name:
        parts = Path(str(f.get("path", ""))).parts
        name = "/".join(parts[3:]) if len(parts) >= 4 and parts[0] == "pages" else ""
    rel = _rel_name(name)
    return None if rel is None else f"{producer}/{rel}"


def _signed_mismatch(bundle: Path, signatures: dict, producers: set[str]) -> str | None:
    """The report for the first signed file of a bundled producer that is missing from the bundle or has another
    checksum, or None. Signed files of tasks the bundle does not carry (predictions, say) are not sent, so not checked."""
    for sig in signatures.values():
        if not isinstance(sig, dict):
            continue
        for f in sig.get("files") or []:
            if not isinstance(f, dict) or str(f.get("task") or "") not in producers:
                continue
            name = str(f.get("name") or "")
            rel = _bundle_rel(str(f.get("task") or ""), {"name": name})
            path = bundle / rel if rel else None
            if path is None or not path.is_file() or _sha256(path) != f.get("sha256"):
                return f"{name} does not match the signed checksum."
    return None


def _reusable(open_e, inp: _Inputs) -> bool:
    """The stored test is used as it is only if it was written for the same versions, cases, decisions and reasons to
    reopen. Otherwise the checker brings it up to date."""
    ov = open_e.value
    return (ov.get("versions") == inp.info["versions"] and ov.get("cases_covered") == len(inp.cases)
            and ov.get("decisions_covered") == len(inp.decisions) and not (inp.rerun or {}).get("reopened"))


def _write_inputs(inputs: Path, order: dict, info: dict, order_dir: Path, *, tripwires: dict | None = None,
                  gaps: list | None = None, others: dict | None = None) -> None:
    """order.json, one <dep>.json per input, library.json, requests.json, journal.json, and rung_gaps.json when there
    are any (DESIGN §5.1, §5.5 G and N)."""
    inputs.mkdir(parents=True, exist_ok=True)
    _dump(inputs / "order.json", order.get("form") or {})
    entries = info["entries"]
    for dep, version in info["versions"].items():
        _dump(inputs / f"{dep}.json",
              _dep_doc(dep, version, entries, inputs, order_dir, (tripwires or {}).get(dep, [])))
    _dump(inputs / "library.json", _library_doc(entries, inputs, order_dir))
    _dump(inputs / "requests.json", {e.key: e.value for e in entries if e.page == "requests"})
    _dump(inputs / "journal.json", {e.key: e.value for e in entries if e.page == "journal"})
    if gaps:
        _dump(inputs / "rung_gaps.json", gaps)
    if others:
        _dump(inputs / "all_numbers.json", others)


def _library_doc(entries, inputs: Path, order_dir: Path) -> dict:
    """The library page, with each block's files copied to inputs/library/<block>/ (§5.5 X)."""
    doc = {}
    for e in entries:
        if e.page != "library" or e.key.endswith("/artifacts"):      # a task's own files go to its dependents
            continue
        doc[e.key] = e.value
        if "/" not in e.key and isinstance(e.value, dict):
            doc[e.key] = {**e.value, "files": _copy_artifacts(e.value, f"library/{e.key}", inputs, order_dir)}
    return doc


def _dep_doc(dep: str, version: int, entries, inputs: Path, order_dir: Path, tripwires: list) -> dict:
    numbers: dict[str, dict] = {}
    notes: dict[str, str] = {}
    summary = ""
    artifacts: list[str] = []
    for e in entries:
        if e.author == dep and e.key == f"{dep}/notes" and isinstance(e.value, dict):
            notes = {str(k): str(v) for k, v in e.value.items()}
    bands: dict = {}
    for e in entries:
        if e.author == dep and e.key == f"{dep}/bands" and isinstance(e.value, dict):
            bands = e.value
    for e in entries:
        if e.author != dep or not e.key.startswith(dep + "/"):
            continue
        name = e.key[len(dep) + 1:]
        if name == "summary":            # reserved names: only the engine writes them, on the task's home page
            summary = str(e.value or "")
        elif name == "artifacts":
            artifacts += _copy_artifacts(e.value, dep, inputs, order_dir)
        elif _is_number_name(name):
            numbers[name] = {"value": e.value, "unit": e.unit, "rung": e.rung, "page": e.page,
                             "note": notes.get(name, "")}
            if name in bands:            # a band the estimate was given: the later measurement must fall inside (round 7)
                numbers[name]["band"] = bands[name]
    return {"task": dep, "result_version": version, "numbers": numbers, "summary": summary, "artifacts": artifacts,
            "tripwires": list(tripwires)}


def _copy_artifacts(value, dep: str, inputs: Path, order_dir: Path) -> list[str]:
    """Copy the files of an entry read-only into inputs/<dep>/, each under its listed path (§5.5 M). Returns their
    paths, which start with inputs/."""
    if not isinstance(value, dict):
        return []
    dest_dir = inputs / dep
    made: list[str] = []
    for f in value.get("files") or []:
        if not isinstance(f, dict):
            continue
        src = order_dir / str(f.get("path", ""))
        if not src.is_file():
            continue
        rel = _rel_name(str(f.get("name") or src.name))
        if rel is None:
            continue
        target = dest_dir / rel
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(src, target)
        target.chmod(0o444)
        made.append(f"inputs/{dep}/{rel}")
    return made


def _sha256(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as fh:
        for chunk in iter(lambda: fh.read(SCAN_CHUNK), b""):
            h.update(chunk)
    return h.hexdigest()


def _foundry_answer(result) -> tuple[str, str]:
    """(status, report) from a foundry answer. Anything unknown counts as rejected."""
    data = result if isinstance(result, dict) else {}
    status = str(data.get("status") or "rejected")
    if status not in ("accepted", "rejected", "pending"):
        status = "rejected"
    report = str(data.get("report") or "").strip() or "The foundry gave no report."
    return status, report
