"""One task's loop (DESIGN.md §5, §5.0, §5.1, §5.3, §5.4): claim, read, test first, make, test, post, and the branches.

TaskLoop.run(order_id, task_id, loop_id) works one claimed task. It never raises: a lost lease or a cancel stops the
run quietly; any other error is given to engine.give_up (lease released, error counted).
"""
from __future__ import annotations

import hashlib
import json
import re
import secrets
import shutil
import threading
import time
import uuid
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass
from pathlib import Path

from factory.backends import make_backend
from factory.contracts import (
    COUNCIL_CAP_OPTIONS,
    MAX_COUNCILS_PER_RUN,
    MAKER_SCHEMA,
    RESERVED_NAMES,
    TESTWRITER_SCHEMA,
    VERDICT_SCHEMA,
    AgentCall,
    Attempt,
    OrderStatus,
    Settings,
    Step,
    TaskDef,
)
from factory.council import Council
from factory.engine import LeaseLost
from factory.foundry import make_foundry
from factory.prompts import checker_prompt, maker_prompt, redteam_prompt
from factory.testrun import run_tests

CHECKER_TRIES = 2
EVENT_GAP_S = 2.0               # at most one forwarded agent line per approach every this many seconds
SCAN_CHUNK = 1 << 20
CHECKER_CASE = "The checker did not write a runnable test."
CAP_CASE = "The spend cap is used up."
BREACH = "P5 breach: a maker reached a hidden test."
P8_BREACH = "P8 breach: a maker reached the factory's controls."
P8_NEEDLES = ("factory.sqlite", "/api/orders", "/api/settings", "-m factory")
DB_FILE = "factory.sqlite"


class _Stop(Exception):
    """The run must stop quietly: the lease was lost or the run was cancelled."""


class _TryFailed(Exception):
    """A try failed before or during making; `case` says why. A finding is journaled but is not a case."""

    def __init__(self, case: str, finding: bool = False):
        super().__init__(case)
        self.case = case
        self.finding = finding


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
    return name not in RESERVED_NAMES and not name.startswith("case/")


def _answer_problem(answer) -> str | None:
    """Why a maker's answer cannot be tested or posted, in plain words. None when it is well formed (§5.4)."""
    if not isinstance(answer, dict):
        return "the answer is not an object"
    numbers = answer.get("numbers") or []
    if not isinstance(numbers, list):
        return "numbers must be a list"
    for i, number in enumerate(numbers, 1):
        if not isinstance(number, dict):
            return f"number {i} is not an object"
        name = number.get("name")
        if not isinstance(name, str):
            return f"number {i} has no name"
        if "value" not in number:
            return f"number {name!r} has no value"
        page = number.get("page")
        if page is not None and not isinstance(page, str):
            return f"number {name!r} has a page that is not text"
    artifacts = answer.get("artifacts") or []
    if not isinstance(artifacts, list) or not all(isinstance(a, str) for a in artifacts):
        return "artifacts must be a list of file names"
    return None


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
    """Everything one run needs: the lease, the order, the task and the agent backends."""
    run: "_Run"
    order: dict
    task: TaskDef
    settings: Settings
    maker: object
    checker: object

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
    """How one try ended: post, fail (with a case, or a finding), restart (inputs moved), or stop (order parked)."""
    kind: str
    n: int
    case: str | None = None
    attempt_id: int | None = None
    finding: bool = False


@dataclass
class _Inputs:
    """What one try read: its number, its folder, the input provenance, the tools, the cases and the approach hint."""
    n: int
    folder: Path
    info: dict
    tools_index: dict
    expected: dict
    cases: list[str]
    hint: str | None = None


@dataclass
class _Tests:
    """The open and hidden parts of a task's test."""
    open_files: dict[str, str]
    hidden_files: dict[str, str]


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

    def __call__(self, line: str) -> None:
        if "working" in line:
            m = re.search(r"(\d+)%", line)
            if m:
                self.job.run.soft_beat(progress=0.2 + 0.6 * min(int(m.group(1)), 100) / 100)
        now = time.monotonic()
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
            job = _Job(run=run, order=order, task=task, settings=settings,
                       maker=self.backend_factory(settings.maker, settings),
                       checker=self.backend_factory(settings.checker, settings))
            run.start()
            if task.kind == "outside":
                self._outside(job)
            else:
                self._tries(job)
        except (LeaseLost, _Stop):
            return
        except Exception as exc:
            self._give_up(order_id, task_id, loop_id, exc)
        finally:
            if run is not None:
                self._unregister(run.cancel)
                run.stop()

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

    # ───────────────────────── the tries ─────────────────────────

    def _tries(self, job: _Job) -> None:
        """Run tries until one posts, the order parks, or the run stops."""
        while True:
            out = self._attempt(job)
            if out.kind in ("post", "stop"):
                return
            if out.kind == "restart":
                continue
            verdict = self.engine.fail_try(job.oid, job.tid, job.loop, out.case or "", out.attempt_id,
                                           kind="finding" if out.finding else "case")
            if verdict == "retry":
                continue
            if not self._council_cap(job, out):
                return

    def _attempt(self, job: _Job) -> _Outcome:
        """One try: read, test first, make, and judge. A restart is not a failed try."""
        state = self.engine.state(job.oid, job.tid)
        n = state.tries
        job.run.beat(Step.READ, 0.05)
        inp = self._read(job, n, state.approach_hint)
        try:
            tests = self._testfirst(job, inp)
            approaches = self._make(job, inp, tests)
        except _TryFailed as exc:
            return _Outcome("fail", n, case=exc.case, finding=exc.finding)
        if self.engine.restart_requested(job.oid, job.tid):
            self._finish_attempts(job, approaches, expired=True)
            self.engine.begin_rerun(job.oid, job.tid)
            return _Outcome("restart", n)
        return self._judge(job, inp, tests, approaches)

    def _council_cap(self, job: _Job, out: _Outcome) -> bool:
        """The council decides after the retries or the spend cap. False when the order is parked."""
        state = self.engine.state(job.oid, job.tid)
        if state.councils >= MAX_COUNCILS_PER_RUN:
            note = (f"{job.tid} went to the council {state.councils} times in one run. "
                    "The order is parked until a person looks at it.")
            self.engine.set_order_status(job.oid, "parked", note)
            self._let_go(job, "The order is parked.")
            return False
        question = f"{job.tid} failed its test {out.n} times or reached its spend cap. What now?"
        job.run.beat(Step.COUNCIL)
        decision = self.council.decide(order_id=job.oid, task_id=job.tid, question=question,
                                       options=list(COUNCIL_CAP_OPTIONS), context=out.case or "",
                                       seats=job.settings.council, settings=job.settings)
        self.engine.add_spend(job.oid, job.tid, _usd(decision.get("cost_usd")), counts_to_cap=False)
        self.engine.apply_council(job.oid, job.tid, decision)
        if self._parked(job):
            self._let_go(job, "The order is parked.")
            return False
        return True

    def _parked(self, job: _Job) -> bool:
        row = self.engine.store.get_order(job.oid)
        return row is not None and row["status"] == OrderStatus.PARKED.value

    def _let_go(self, job: _Job, reason: str) -> None:
        try:
            self.engine.release(job.oid, job.tid, job.loop, reason)
        except Exception:  # the lease is already gone, which is fine
            pass

    # ───────────────────────── READ ─────────────────────────

    def _read(self, job: _Job, n: int, hint: str | None) -> _Inputs:
        """Write the try's inputs/ and tools/ folders (DESIGN §5.1). The folder name is unique to this claim (§5.4)."""
        folder = self.runs_dir / job.oid / "tasks" / job.tid / f"try-{n}-{secrets.token_hex(3)}"
        _reset(folder)
        info = self.engine.inputs_for(job.oid, job.tid)
        _write_inputs(folder / "inputs", job.order, info, self.runs_dir / job.oid)
        mat = self.tools.materialize(job.oid, self.engine.store, folder / "tools", list(job.task.tools))
        return _Inputs(n=n, folder=folder, info=info, tools_index=mat["index"], expected=mat["expected"],
                       cases=self._cases(job), hint=hint)

    def _cases(self, job: _Job) -> list[str]:
        """Every case that broke an earlier try, in try order."""
        entries = self.engine.store.entries(job.oid, "tests", prefix=f"{job.tid}/case/")

        def number(e) -> int:
            tail = e.key.rsplit("/", 1)[-1]
            return int(tail) if tail.isdigit() else 0

        ordered = sorted(entries, key=number)
        return [str(e.value.get("case", "")) for e in ordered if isinstance(e.value, dict)]

    # ───────────────────────── TESTFIRST ─────────────────────────

    def _testfirst(self, job: _Job, inp: _Inputs) -> _Tests:
        """Reuse the stored test if it still matches the inputs and cases; otherwise the checker writes it."""
        job.run.beat(Step.TESTFIRST, 0.1)
        open_e = self.engine.store.latest(job.oid, "tests", f"{job.tid}/open", include_hidden=True)
        hid_e = self.engine.store.latest(job.oid, "tests", f"{job.tid}/hidden", include_hidden=True)
        if _reusable(open_e, hid_e, inp):
            return _Tests(dict(open_e.value["files"]), dict(hid_e.value["files"]))
        tests = self._write_tests(job, inp)
        job.run.beat(progress=0.2)
        return tests

    def _write_tests(self, job: _Job, inp: _Inputs) -> _Tests:
        """Call the checker (up to CHECKER_TRIES times) and store the open and hidden parts.

        A checker that writes no runnable test twice is a finding, not a case: raises _TryFailed(finding=True)."""
        workdir = self.runs_dir / job.oid / "checker" / job.tid / inp.folder.name
        for _ in range(CHECKER_TRIES):
            tests, meta = self._checker_once(job, inp, workdir)
            if tests is not None:
                self._store_tests(job, inp, tests, meta)
                _scrub_transcript(workdir, _summary_lines(meta), [meta["canary"]])
                return tests
            _scrub_transcript(workdir, _summary_lines(meta), [meta["canary"]])
        raise _TryFailed(CHECKER_CASE, finding=True)

    def _store_tests(self, job: _Job, inp: _Inputs, tests: _Tests, meta: dict) -> None:
        self.engine.store.put_entry(job.oid, "tests", f"{job.tid}/open", {
            "description": meta["open_description"], "files": tests.open_files,
            "versions": inp.info["versions"], "cases_covered": len(inp.cases)}, author=job.tid)
        self.engine.store.put_entry(job.oid, "tests", f"{job.tid}/hidden", {
            "description": meta["hidden_description"], "files": tests.hidden_files, "canary": meta["canary"]},
            author=job.tid, hidden=True)

    def _checker_once(self, job: _Job, inp: _Inputs, workdir: Path) -> tuple[_Tests | None, dict]:
        """One checker call in its own folder. Returns (tests or None, meta). The hidden folder is deleted here."""
        _reset(workdir)
        shutil.copytree(inp.folder / "inputs", workdir / "inputs")
        shutil.copytree(inp.folder / "tools", workdir / "tools")
        canary = "FACTORY-CANARY-" + uuid.uuid4().hex
        call = AgentCall(
            role="checker", order_id=job.oid, task_id=job.tid,
            prompt=checker_prompt(job.task, job.order, inp.info, inp.cases, canary,
                                  blueprint_raw=self.engine.blueprint.raw),
            workdir=workdir, schema=TESTWRITER_SCHEMA, timeout_s=job.settings.agent_timeout_s,
            max_budget_usd=self._budget(job), cancel=job.run.cancel,
            meta={"try": inp.n, "canary": canary, "kind": job.task.kind, "rung": job.task.rung},
            deny_paths=self._checker_deny(job, workdir))
        attempt = self.engine.store.start_attempt(Attempt(job.oid, job.tid, inp.n, 0, "checker", str(workdir)))
        result = job.checker.run(call)
        cost = _usd(result.cost_usd)
        self.engine.add_spend(job.oid, job.tid, cost)
        data = result.data if isinstance(result.data, dict) else {}
        self._file_requests(job, data)
        open_files = _read_files(workdir / "tests" / "open")
        hidden_files = _read_files(workdir / "tests" / "hidden")
        shutil.rmtree(workdir / "tests" / "hidden", ignore_errors=True)   # hidden parts live in the database only
        self.engine.store.finish_attempt(attempt, "pass" if open_files and hidden_files else "error", cost,
                                         _short(str(data.get("open_description", "")), 500))
        job.run.beat()
        meta = {"open_description": str(data.get("open_description") or ""),
                "hidden_description": str(data.get("hidden_description") or ""), "canary": canary}
        if not open_files or not hidden_files:
            return None, meta
        return _Tests(open_files, hidden_files), meta

    def _file_requests(self, job: _Job, data: dict) -> None:
        for r in data.get("requests") or []:
            if not isinstance(r, dict):
                continue
            try:
                self.engine.open_request(job.oid, job.tid, str(r.get("kind", "")), str(r.get("title", "")),
                                         str(r.get("detail", "")))
            except (KeyError, ValueError, TypeError):
                self.engine.log(job.oid, "error", f"{job.tid} sent a request the factory could not read.",
                                task_id=job.tid, loop=job.loop)

    # ───────────────────────── MAKE ─────────────────────────

    def _make(self, job: _Job, inp: _Inputs, tests: _Tests) -> list[_Approach]:
        """Make the unlike approaches at once, each in its own folder. Raises _TryFailed when the cap is used up."""
        remaining = self._remaining(job)
        if remaining <= 0:
            raise _TryFailed(CAP_CASE)
        count = max(1, job.settings.approaches)
        approaches = [_Approach(a, inp.folder / f"approach-{a}") for a in range(count)]
        for ap in approaches:
            self._prepare(ap, inp, tests)
        budget = max(0.01, remaining / count)
        job.run.beat(Step.MAKE, 0.2)
        with ThreadPoolExecutor(max_workers=count) as pool:
            list(pool.map(lambda ap: self._make_one(job, inp, ap, budget), approaches))
        job.run.beat(progress=0.8)
        return approaches

    def _prepare(self, ap: _Approach, inp: _Inputs, tests: _Tests) -> None:
        """The approach folder: copies of inputs/ and tools/, the open tests (read-only), the cases, outputs/."""
        _reset(ap.folder)
        shutil.copytree(inp.folder / "inputs", ap.folder / "inputs")
        shutil.copytree(inp.folder / "tools", ap.folder / "tools")
        _write_files(ap.folder / "tests" / "open", tests.open_files, read_only=True)
        _dump(ap.folder / "cases" / "cases.json", inp.cases)
        (ap.folder / "outputs").mkdir(exist_ok=True)

    def _make_one(self, job: _Job, inp: _Inputs, ap: _Approach, budget: float, decision: dict | None = None) -> None:
        """One maker call. Sets the approach's answer or its failure. A breach of P5 or P8 voids it; an invalid
        answer fails it with a case that names the problem."""
        ap.answer, ap.case, ap.result, ap.cost, ap.summary = None, None, "running", 0.0, ""
        prompt = maker_prompt(job.task, job.order, inp.info, inp.tools_index, inp.cases, ap.index, inp.hint,
                              decision=decision, blueprint_raw=self.engine.blueprint.raw)
        (ap.folder / "TASK.md").write_text(prompt, encoding="utf-8")
        ap.attempt_id = self.engine.store.start_attempt(
            Attempt(job.oid, job.tid, inp.n, ap.index, "maker", str(ap.folder)))
        call = AgentCall(
            role="maker", order_id=job.oid, task_id=job.tid, prompt=prompt, workdir=ap.folder,
            schema=MAKER_SCHEMA, timeout_s=job.settings.agent_timeout_s, max_budget_usd=budget,
            cancel=job.run.cancel, meta=self._maker_meta(job, inp, ap.index, decision),
            deny_paths=self._maker_deny(job, inp, ap.index))
        result = job.maker.run(call, on_event=_Emitter(self, job, ap.index))
        ap.cost = _usd(result.cost_usd)
        self.engine.add_spend(job.oid, job.tid, ap.cost)
        job.run.beat()
        if not result.ok or not isinstance(result.data, dict):
            ap.fail(f"The maker stopped: {_short(result.error or 'it gave no answer', 300)}", "error")
            return
        ap.answer = result.data
        ap.summary = str(result.data.get("summary") or "")
        if self._breached(job, ap.folder):
            self._breach(job, ap)
            return
        if self._p8_hit(job, [ap.folder]):
            self._p8_breach(job, ap)
            return
        problem = _answer_problem(result.data)
        if problem:
            ap.answer = None
            ap.fail(f"The maker's answer is not valid: {problem}.", "fail")

    def _maker_meta(self, job: _Job, inp: _Inputs, index: int, decision: dict | None) -> dict:
        return {"kind": job.task.kind, "rung": job.task.rung, "try": inp.n, "approach": index,
                "council_rule": job.task.council, "decision": decision,
                "guessed": list(inp.info.get("guessed") or []), "writes": list(job.task.writes)}

    def _remaining(self, job: _Job) -> float:
        st = self.engine.state(job.oid, job.tid)
        return st.cap_usd - st.spent_usd

    def _budget(self, job: _Job) -> float:
        return max(0.01, self._remaining(job))

    # ───────────────────────── deny paths (§5.4) ─────────────────────────

    def _db_paths(self) -> list[str]:
        db = self.runs_dir / DB_FILE
        return [str(db), str(db) + "-wal", str(db) + "-shm"]

    def _maker_deny(self, job: _Job, inp: _Inputs, approach: int) -> list[str]:
        """The database, the order's checker folder, the task's other try folders, and the other approaches of this
        try (so parallel makes cannot read each other). The maker's own approach folder is not denied."""
        deny = self._db_paths() + [str(self.runs_dir / job.oid / "checker")]
        own = inp.folder.resolve()
        for other in sorted(inp.folder.parent.glob("try-*")):
            if other.is_dir() and other.resolve() != own:
                deny.append(str(other))
        for b in range(max(1, job.settings.approaches)):
            if b != approach:
                deny.append(str(inp.folder / f"approach-{b}"))
        return deny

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
        """The database and the checker tries of this task (the red team's own folder is under checker/<task>/)."""
        return self._db_paths() + [str(self.runs_dir / job.oid / "checker" / job.tid / "try-*")]

    # ───────────────────────── P5 and P8: the scans ─────────────────────────

    def _canaries(self, order_id: str) -> list[bytes]:
        """Every hidden canary of the order, including older versions of each hidden part."""
        found = []
        for e in self.engine.store.entries(order_id, "tests", include_hidden=True, latest_only=False):
            if e.hidden and isinstance(e.value, dict) and e.value.get("canary"):
                found.append(str(e.value["canary"]).encode("utf-8"))
        return found

    def _breached(self, job: _Job, folder: Path) -> bool:
        """True if any hidden canary of this order is in a file of the folder (or its transcript)."""
        needles = self._canaries(job.oid)
        if not needles:
            return False
        for path in folder.rglob("*"):
            if path.is_file() and not path.is_symlink() and _file_has(path, needles):
                return True
        return False

    def _breach(self, job: _Job, ap: _Approach) -> None:
        self.engine.journal(job.oid, job.tid, BREACH)
        ap.fail(BREACH, "void")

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

    # ───────────────────────── TEST, decisions, red team ─────────────────────────

    def _judge(self, job: _Job, inp: _Inputs, tests: _Tests, approaches: list[_Approach]) -> _Outcome:
        """Test each approach (deciding first where a maker asked), then post the first pass or fail the try."""
        job.run.beat(Step.TEST, 0.85)
        for ap in approaches:
            if ap.case is None and self._decide_first(job, inp, ap):
                self._finish_attempts(job, approaches)
                return _Outcome("stop", inp.n)
            if ap.case is None:
                self._test_one(job, inp, tests, ap)
        winners = [ap for ap in approaches if ap.result == "pass"]
        if winners:
            return self._post(job, inp, approaches, winners[0])
        failing = next(ap for ap in approaches if ap.result != "pass")
        attempt_id = failing.attempt_id
        self._finish_attempts(job, approaches)
        return _Outcome("fail", inp.n, case=failing.case, attempt_id=attempt_id)

    def _decide_first(self, job: _Job, inp: _Inputs, ap: _Approach) -> bool:
        """A maker asked for a decision: the council decides, then the approach is made again. True if parked."""
        question = ap.answer.get("decision_needed") if ap.answer else None
        if not isinstance(question, dict):
            return False
        options = [str(o) for o in question.get("options") or [] if str(o).strip()]
        if not options:
            return False
        job.run.beat(Step.COUNCIL)
        decision = self.council.decide(
            order_id=job.oid, task_id=job.tid, question=str(question.get("question") or "What should be done?"),
            options=options, context=ap.summary, seats=job.settings.council, settings=job.settings)
        self.engine.add_spend(job.oid, job.tid, _usd(decision.get("cost_usd")), counts_to_cap=False)
        if decision.get("choice") is None:
            self.engine.apply_council(job.oid, job.tid, decision)
            if self._parked(job):
                self._let_go(job, "The council could not decide.")
            return True
        if ap.attempt_id is not None:
            self.engine.store.finish_attempt(ap.attempt_id, "fail", ap.cost,
                                             "Asked the council; the maker ran again with its decision.")
        self._make_one(job, inp, ap, self._budget(job), decision=decision)
        return False

    def _test_one(self, job: _Job, inp: _Inputs, tests: _Tests, ap: _Approach) -> None:
        """Run the open and hidden parts on one approach, then the red team if the oracle is judgment."""
        outcome = run_tests([("open", tests.open_files), ("hidden", tests.hidden_files)], ap.folder, ap.answer,
                            timeout_s=job.settings.test_timeout_s,
                            verify=lambda d: self.tools.verify_rulers(d, inp.expected))
        if self._breached(job, ap.folder):
            self._breach(job, ap)
            return
        if not outcome.passed:
            ap.fail(outcome.case or "The test failed.", "fail")
            return
        if "judgment" in job.task.oracle:
            self._red_team(job, inp, ap)
            if ap.case is not None:
                return
        ap.result = "pass"

    def _red_team(self, job: _Job, inp: _Inputs, ap: _Approach) -> None:
        """A checker from the red team tries to break the claim. Its 'pass' false fails the approach."""
        workdir = self.runs_dir / job.oid / "checker" / job.tid / f"redteam-{inp.n}-{ap.index}"
        _reset(workdir)
        if (ap.folder / "outputs").is_dir():
            shutil.copytree(ap.folder / "outputs", workdir / "outputs", dirs_exist_ok=True)
        _dump(workdir / "result.json", ap.answer)
        call = AgentCall(
            role="redteam", order_id=job.oid, task_id=job.tid,
            prompt=redteam_prompt(job.task, job.order, ap.answer, blueprint_raw=self.engine.blueprint.raw),
            workdir=workdir, schema=VERDICT_SCHEMA, timeout_s=job.settings.agent_timeout_s,
            max_budget_usd=self._budget(job), cancel=job.run.cancel,
            meta={"try": inp.n, "approach": ap.index, "kind": job.task.kind, "rung": job.task.rung},
            deny_paths=self._redteam_deny(job))
        attempt = self.engine.store.start_attempt(Attempt(job.oid, job.tid, inp.n, ap.index, "redteam", str(workdir)))
        result = job.checker.run(call)
        cost = _usd(result.cost_usd)
        self.engine.add_spend(job.oid, job.tid, cost)
        job.run.beat()
        if self._p8_hit(job, [ap.folder, workdir]):
            self.engine.store.finish_attempt(attempt, "void", cost, P8_BREACH)
            self._p8_breach(job, ap)
            return
        verdict = result.data if result.ok and isinstance(result.data, dict) else None
        if verdict is None:
            self.engine.store.finish_attempt(attempt, "error", cost, "The red team gave no verdict.")
            ap.fail("The red team could not give a verdict.", "fail")
        elif verdict.get("pass") is not True:
            case = str(verdict.get("case") or "").strip() or "The red team broke the claim."
            self.engine.store.finish_attempt(attempt, "fail", cost, _short(case, 500))
            ap.fail(case, "fail")
        else:
            self.engine.store.finish_attempt(attempt, "pass", cost, "The red team could not break the claim.")

    def _post(self, job: _Job, inp: _Inputs, approaches: list[_Approach], winner: _Approach) -> _Outcome:
        job.run.beat(Step.POST, 1.0)
        try:
            self.engine.post(job.oid, job.tid, job.loop, winner.attempt_id, winner.answer,
                             dict(inp.info["versions"]), winner.folder)
        except ValueError as exc:
            winner.fail(str(exc).strip() or "The post was refused.", "fail")
            attempt_id = winner.attempt_id
            self._finish_attempts(job, approaches)
            return _Outcome("fail", inp.n, case=winner.case, attempt_id=attempt_id)
        self._finish_attempts(job, approaches)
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
        """Bundle the signed files, submit them to the foundry, and record the answer."""
        number = self.engine.foundry_attempts(job.oid) + 1
        bundle = self.runs_dir / job.oid / "tasks" / job.tid / f"bundle-{number}"
        job.run.beat(Step.FOUNDRY, 0.5)
        self._build_bundle(job, bundle)
        tries = self.engine.state(job.oid, job.tid).tries
        attempt = self.engine.store.start_attempt(Attempt(job.oid, job.tid, tries, 0, "foundry", str(bundle)))
        foundry = self.foundry_factory(job.settings.foundry, sim=self.engine.blueprint.sim,
                                       seed=job.settings.dryrun_seed)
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

    def _build_bundle(self, job: _Job, bundle: Path) -> None:
        """Copy the artifacts, add signature.json and manifest.json (sha256 of every file).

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
        manifest = {p.relative_to(bundle).as_posix(): _sha256(p)
                    for p in sorted(bundle.rglob("*")) if p.is_file()}
        _dump(bundle / "manifest.json", manifest)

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

def _summary_lines(meta: dict) -> list[str]:
    """The last lines of a checker transcript: what the tests check, in the checker's own words."""
    return [f"summary (open): {_short(meta.get('open_description', ''), 300)}",
            f"summary (hidden): {_short(meta.get('hidden_description', ''), 300)}"]


def _bundle_rel(producer: str, f: dict) -> str | None:
    """<producer>/<file name>, where the file name is the stored path after pages/<task>/<sha16>/."""
    parts = Path(str(f.get("path", ""))).parts
    if len(parts) >= 4 and parts[0] == "pages":
        tail = "/".join(parts[3:])
    else:
        tail = Path(str(f.get("name") or "")).name
    if not tail or tail in (".", "..") or ".." in tail.split("/"):
        return None
    return f"{producer}/{tail}"


def _reusable(open_e, hid_e, inp: _Inputs) -> bool:
    """The stored test is reused only if it was written for the same versions and the same number of cases."""
    if open_e is None or hid_e is None:
        return False
    ov, hv = open_e.value, hid_e.value
    if not isinstance(ov, dict) or not isinstance(hv, dict):
        return False
    if ov.get("versions") != inp.info["versions"] or ov.get("cases_covered") != len(inp.cases):
        return False
    return bool(ov.get("files")) and bool(hv.get("files"))


def _write_inputs(inputs: Path, order: dict, info: dict, order_dir: Path) -> None:
    """order.json, one <dep>.json per input, library.json, requests.json and journal.json (DESIGN §5.1)."""
    inputs.mkdir(parents=True, exist_ok=True)
    _dump(inputs / "order.json", order.get("form") or {})
    entries = info["entries"]
    for dep, version in info["versions"].items():
        _dump(inputs / f"{dep}.json", _dep_doc(dep, version, entries, inputs, order_dir))
    _dump(inputs / "library.json", {e.key: e.value for e in entries if e.page == "library"})
    _dump(inputs / "requests.json", {e.key: e.value for e in entries if e.page == "requests"})
    _dump(inputs / "journal.json", {e.key: e.value for e in entries if e.page == "journal"})


def _dep_doc(dep: str, version: int, entries, inputs: Path, order_dir: Path) -> dict:
    numbers: dict[str, dict] = {}
    summary = ""
    artifacts: list[str] = []
    for e in entries:
        if e.author != dep or not e.key.startswith(dep + "/"):
            continue
        name = e.key[len(dep) + 1:]
        if name == "summary":            # reserved names: only the engine writes them, on the task's home page
            summary = str(e.value or "")
        elif name == "artifacts":
            artifacts += _copy_artifacts(e.value, dep, inputs, order_dir)
        elif _is_number_name(name):
            numbers[name] = {"value": e.value, "unit": e.unit, "rung": e.rung, "page": e.page}
    return {"task": dep, "result_version": version, "numbers": numbers, "summary": summary, "artifacts": artifacts}


def _copy_artifacts(value, dep: str, inputs: Path, order_dir: Path) -> list[str]:
    """Copy a dependency's artifact files read-only into inputs/<dep>/. Returns their paths under inputs/."""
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
        name = Path(str(f.get("name") or src.name)).name
        dest_dir.mkdir(parents=True, exist_ok=True)
        target = dest_dir / name
        shutil.copyfile(src, target)
        target.chmod(0o444)
        made.append(f"inputs/{dep}/{name}")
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
