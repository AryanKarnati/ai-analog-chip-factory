"""The HTTP server (DESIGN.md §8.2): the JSON API the dashboard calls, plus the static pages.

`create_app()` builds the store, the blueprint, the tool registry, the engine, the task loop, the loop pool and the
supervisor, and starts the pool and supervisor in a lifespan handler (unless start_loops is False, for tests).
"""
from __future__ import annotations

import json
import logging
from contextlib import asynccontextmanager
from dataclasses import asdict, fields
from pathlib import Path

from fastapi import Body, FastAPI, HTTPException
from fastapi.responses import FileResponse, PlainTextResponse
from fastapi.staticfiles import StaticFiles

from factory import contracts, presets
from factory.blueprint import Blueprint
from factory.contracts import FOUNDRY_LEASE, PAGES, SANDBOX_MODES, Settings, Status
from factory.engine import Engine
from factory.loops import LoopPool, Supervisor
from factory.store import Store
from factory.tools import ToolRegistry

log = logging.getLogger("factory.server")

WEB = contracts.REPO_ROOT / "web"
BLUEPRINT_DIR = contracts.REPO_ROOT / "parallel"
SETTINGS_NOTE = ("The new settings apply to orders placed from now on. Running orders keep the settings "
                 "they were placed with. The number of loops changes now.")
FOUNDRY_NONE = "Nothing is waiting for the foundry."
TAIL_DEFAULT = 200
TRANSCRIPT_FILES = ("transcript.jsonl", "transcript.txt")
AGENT_TYPES = ("dryrun", "claude-code", "command")
FOUNDRIES = ("dryrun", "local-precheck", "manual")
POOL_MIN, POOL_MAX = 1, 32
CHECKER_TRANSCRIPT = "Checker transcripts are not shown: they hold the sealed test."


class _MissingTaskLoop:
    """Used only while factory/taskloop.py is not there: each claimed task is logged as an error, not run."""

    def run(self, order_id: str, task_id: str, loop_id: str) -> None:
        raise RuntimeError("The task loop is not installed yet (factory/taskloop.py is missing).")


def _make_taskloop(engine, tools, runs: Path):
    try:
        from factory.taskloop import TaskLoop  # lazy: the task loop is built separately
    except ImportError as e:
        if getattr(e, "name", None) != "factory.taskloop":
            raise
        log.warning("factory/taskloop.py is missing; loops will log errors instead of running tasks")
        return _MissingTaskLoop()
    return TaskLoop(engine, tools, runs)


def _settings_view(settings: Settings) -> dict:
    d = settings.to_dict()
    d["p5_ok"] = settings.p5_ok()
    return d


def _render_jsonl(lines: list[str]) -> list[str]:
    """Stream-json lines from Claude Code, as plain readable lines."""
    out: list[str] = []

    def short(v, n=200) -> str:
        s = v if isinstance(v, str) else json.dumps(v, ensure_ascii=False)
        return s if len(s) <= n else s[: n - 1] + "…"

    for raw in lines:
        raw = raw.strip()
        if not raw:
            continue
        try:
            ev = json.loads(raw)
        except ValueError:
            out.append(raw)
            continue
        kind = ev.get("type")
        content = (ev.get("message") or {}).get("content")
        if kind == "assistant":
            for block in content if isinstance(content, list) else []:
                if block.get("type") == "text" and block.get("text"):
                    out.append(block["text"])
                elif block.get("type") == "tool_use":
                    out.append(f"tool: {block.get('name')} {short(block.get('input'))}")
        elif kind == "user":
            for block in content if isinstance(content, list) else []:
                if block.get("type") == "tool_result":
                    out.append(f"result: {short(block.get('content', ''))}")
        elif kind == "result":
            state = "error" if ev.get("is_error") else "done"
            out.append(f"result ({state}): {short(ev.get('result', ''), 1000)}")
    return out


def _attempt_folder(workdir: str, runs: Path, oid: str) -> Path | None:
    """The attempt's folder. Stored paths may be absolute or relative to the repo root or the runs folder."""
    p = Path(workdir)
    candidates = [p] if p.is_absolute() else [contracts.REPO_ROOT / p, runs.parent / p, runs / oid / p]
    for c in candidates:
        if any((c / name).is_file() for name in TRANSCRIPT_FILES):
            return c
    return None


def create_app(runs_dir: Path | None = None, start_loops: bool = True, settings: Settings | None = None) -> FastAPI:
    runs = Path(runs_dir) if runs_dir is not None else contracts.RUNS_DIR
    runs.mkdir(parents=True, exist_ok=True)
    store = Store(runs / "factory.sqlite")
    blueprint = Blueprint.load()
    tools = ToolRegistry(blueprint, runs_dir=runs)
    engine = Engine(store, blueprint, runs, settings=settings, tools=tools)
    taskloop = _make_taskloop(engine, tools, runs)
    pool = LoopPool(engine, taskloop, size=engine.settings.pool_size)
    supervisor = Supervisor(engine)

    @asynccontextmanager
    async def lifespan(app: FastAPI):
        if hasattr(engine, "recover"):
            engine.recover()          # leases held by a previous run go back to the ready list
        if start_loops:
            pool.start()
            supervisor.start()
        yield
        supervisor.stop()
        pool.stop(timeout=10)         # also cancels the agents in flight

    app = FastAPI(title="Analog Chip Factory", lifespan=lifespan)
    app.state.runs_dir = runs
    app.state.store = store
    app.state.blueprint = blueprint
    app.state.tools = tools
    app.state.engine = engine
    app.state.taskloop = taskloop
    app.state.pool = pool
    app.state.supervisor = supervisor

    # ───────────────────────── helpers ─────────────────────────

    def need_order(oid: str) -> dict:
        o = store.get_order(oid)
        if o is None:
            raise HTTPException(404, f"There is no order named {oid}.")
        return o

    def need_task(oid: str, tid: str) -> None:
        need_order(oid)
        if tid not in engine.task_defs(oid):
            raise HTTPException(404, f"There is no task named {tid} in order {oid}.")

    def need_page(page: str) -> None:
        if page not in PAGES:
            raise HTTPException(404, f"There is no page named {page}. The pages are: {', '.join(PAGES)}.")

    def counts(oid: str) -> dict:
        return engine.snapshot(oid, after_event=2 ** 62)["counts"]

    def check_settings(raw: dict) -> None:
        """Plain sentences for the settings a person can get wrong. Raises 422 on the first problem."""
        for label, cfg in [("The maker", raw.get("maker")), ("The checker", raw.get("checker"))] + \
                [("A council member", c) for c in (raw.get("council") or [])]:
            kind = cfg.get("type") if isinstance(cfg, dict) else None
            if kind not in AGENT_TYPES:
                raise HTTPException(422, f"{label} uses an agent type that is not known: {kind}. "
                                         f"The agent types are: {', '.join(AGENT_TYPES)}.")
        if raw.get("foundry") not in FOUNDRIES:
            raise HTTPException(422, f"The foundry {raw.get('foundry')} is not known. "
                                     f"The foundries are: {', '.join(FOUNDRIES)}.")
        if raw.get("sandbox") not in SANDBOX_MODES:
            raise HTTPException(422, f"The sandbox mode {raw.get('sandbox')} is not known. "
                                     f"The sandbox modes are: {', '.join(SANDBOX_MODES)}.")
        try:
            loops = int(raw.get("pool_size"))
        except (TypeError, ValueError):
            loops = None
        if loops is None or not POOL_MIN <= loops <= POOL_MAX:
            raise HTTPException(422, f"The number of loops must be from {POOL_MIN} to {POOL_MAX}.")

    def order_view(oid: str) -> dict:
        o = need_order(oid)
        s = engine.order_settings(oid)
        return {"id": o["id"], "name": o["name"], "status": o["status"], "note": o["note"],
                "created_at": o["created_at"], "finished_at": o["finished_at"], "form": o["form"],
                "counts": counts(oid), "spent_usd": engine.spent(oid),
                "settings": _settings_view(s)}

    def public_entries(entries) -> list[dict]:
        return [e.to_dict(redact_hidden=True) for e in entries if not e.hidden]

    # ───────────────────────── health, blueprint, settings ─────────────────────────

    @app.get("/api/health")
    def health():
        return {**tools.health(), "ok": True}

    @app.get("/api/blueprint")
    def get_blueprint():
        return blueprint.raw

    @app.get("/api/settings")
    def get_settings():
        return _settings_view(engine.settings)

    @app.put("/api/settings")
    def put_settings(body: dict = Body(...)):
        current = engine.settings.to_dict()
        names = {f.name for f in fields(Settings)}
        for k, v in body.items():
            if k in names:
                current[k] = v            # maker, checker and council are replaced whole when given
        check_settings(current)
        try:
            new = Settings.from_dict(current)
            new.pool_size = int(new.pool_size)
            new.approaches = int(new.approaches)
            new.max_tries = int(new.max_tries)
            new.cap_usd = float(new.cap_usd)
        except (TypeError, ValueError) as e:
            raise HTTPException(422, f"The settings could not be read: {e}")
        if new.approaches < 1 or new.max_tries < 1 or new.cap_usd <= 0:
            raise HTTPException(422, "Loops, approaches and max tries must be 1 or more, and the spend cap above zero.")
        engine.update_settings(new)
        pool.resize(new.pool_size)
        return {**_settings_view(new), "note": SETTINGS_NOTE}

    @app.post("/api/settings/preset/{mode}")
    def apply_settings_preset(mode: str):
        if mode not in presets.SETTINGS_PRESETS:
            raise HTTPException(404, f"There is no settings preset named {mode}. Use dryrun or live.")
        new = Settings.from_dict(presets.SETTINGS_PRESETS[mode])
        engine.update_settings(new)
        pool.resize(new.pool_size)
        return {**_settings_view(new), "note": SETTINGS_NOTE}

    # ───────────────────────── orders ─────────────────────────

    @app.get("/api/orders")
    def list_orders():
        out = []
        for o in store.list_orders():
            out.append({"id": o["id"], "name": o["name"], "status": o["status"], "created_at": o["created_at"],
                        "counts": counts(o["id"]), "tasks": len(engine.task_defs(o["id"]))})
        return out

    @app.post("/api/orders")
    def create_order(body: dict = Body(...)):
        try:
            form = presets.order_form(body)
        except ValueError as e:
            raise HTTPException(400, str(e))
        try:
            oid = engine.place_order(form)
        except ValueError as e:
            raise HTTPException(400, str(e))
        return {"id": oid}

    @app.get("/api/orders/{oid}")
    def get_order(oid: str):
        return order_view(oid)

    def set_status(oid: str, status: str) -> dict:
        o = need_order(oid)
        if o["status"] != status:
            try:
                engine.set_order_status(oid, status)
            except ValueError as e:
                raise HTTPException(409, str(e))
        return {"id": oid, "status": store.get_order(oid)["status"]}

    @app.post("/api/orders/{oid}/start")
    def start_order(oid: str):
        return set_status(oid, "running")

    @app.post("/api/orders/{oid}/resume")
    def resume_order(oid: str):
        return set_status(oid, "running")

    @app.post("/api/orders/{oid}/pause")
    def pause_order(oid: str):
        return set_status(oid, "paused")

    @app.get("/api/orders/{oid}/spec")
    def order_spec(oid: str):
        need_order(oid)
        return engine.order_spec(oid)

    @app.get("/api/orders/{oid}/snapshot")
    def snapshot(oid: str, after: int = 0):
        need_order(oid)
        snap = engine.snapshot(oid, after_event=after)
        snap["spent_usd"] = engine.spent(oid)     # the total over every run, not this run's
        return snap

    @app.get("/api/orders/{oid}/tasks")
    def list_tasks(oid: str):
        need_order(oid)
        return [{"def": d.to_dict(), "state": engine.state(oid, tid).to_dict()}
                for tid, d in engine.task_defs(oid).items()]

    @app.get("/api/orders/{oid}/tasks/{tid}")
    def task_detail(oid: str, tid: str):
        need_task(oid, tid)
        entries = []
        for page in PAGES:
            entries.extend(store.entries(oid, page, author=tid, include_hidden=True))
        return {
            "def": engine.task_def(oid, tid).to_dict(),
            "state": engine.state(oid, tid).to_dict(),
            "attempts": [asdict(a) for a in store.attempts(oid, tid)],
            "entries": [e.to_dict(redact_hidden=True) for e in entries],
            "tests": [e.to_dict(redact_hidden=True)
                      for e in store.entries(oid, "tests", prefix=f"{tid}/", include_hidden=True)],
            "journal": [e.to_dict(redact_hidden=True)
                        for e in store.entries(oid, "journal", prefix=f"{tid}/", include_hidden=True)],
            "council": store.council(oid, tid),
            "inputs": engine.state(oid, tid).inputs,
        }

    @app.get("/api/orders/{oid}/attempts/{aid}/transcript", response_class=PlainTextResponse)
    def transcript(oid: str, aid: int, tail: int = TAIL_DEFAULT):
        need_order(oid)
        a = store.get_attempt(aid)
        if a is None or a.order_id != oid:
            raise HTTPException(404, f"There is no try {aid} in order {oid}.")
        if a.role == "checker":
            raise HTTPException(403, CHECKER_TRANSCRIPT)
        folder = _attempt_folder(a.workdir, runs, oid)
        if folder is None:
            raise HTTPException(404, "There is no transcript for this try yet.")
        tail = max(1, min(int(tail), 100000))
        if (folder / "transcript.jsonl").is_file():
            lines = (folder / "transcript.jsonl").read_text(encoding="utf-8", errors="replace").splitlines()
            text = "\n".join(_render_jsonl(lines)[-tail:])
        else:
            lines = (folder / "transcript.txt").read_text(encoding="utf-8", errors="replace").splitlines()
            text = "\n".join(lines[-tail:])
        return PlainTextResponse(text + ("\n" if text else ""))

    # ───────────────────────── pages ─────────────────────────

    @app.get("/api/orders/{oid}/pages/{page}")
    def page_entries(oid: str, page: str, prefix: str = "", versions: int = 0):
        need_order(oid)
        need_page(page)
        rows = store.entries(oid, page, prefix=prefix or None, latest_only=not versions, include_hidden=False)
        return public_entries(rows)

    @app.get("/api/orders/{oid}/pages/{page}/history")
    def page_history(oid: str, page: str, key: str = ""):
        need_order(oid)
        need_page(page)
        return public_entries(store.history(oid, page, key))

    @app.get("/api/orders/{oid}/files/{path:path}")
    def order_file(oid: str, path: str):
        need_order(oid)
        root = (runs / oid / "pages").resolve()
        if ".." in Path(path).parts or Path(path).is_absolute():
            raise HTTPException(403, "Only files inside the order's pages folder can be read.")
        target = (root / path).resolve()
        if root not in target.parents:
            raise HTTPException(403, "Only files inside the order's pages folder can be read.")
        if not target.is_file():
            raise HTTPException(404, f"There is no file at {path}.")
        return FileResponse(target)

    # ───────────────────────── people, the foundry, council, loops ─────────────────────────

    @app.post("/api/orders/{oid}/sign/{tid}")
    def sign(oid: str, tid: str, body: dict | None = Body(default=None)):
        need_task(oid, tid)
        body = body or {}
        signer = str(body.get("signer") or "person").strip() or "person"
        try:
            engine.sign(oid, tid, signer, str(body.get("note") or ""))
        except ValueError as e:
            raise HTTPException(409, str(e))
        return {"ok": True, "task": tid}

    @app.post("/api/orders/{oid}/foundry")
    def foundry(oid: str, body: dict = Body(...)):
        need_order(oid)
        if not isinstance(body.get("accepted"), bool):
            raise HTTPException(422, "Say whether the foundry accepted the files (true or false).")
        waiting = [s.task_id for s in store.list_states(oid)
                   if s.status is Status.ACTIVE and s.lease == FOUNDRY_LEASE]
        if not waiting:
            raise HTTPException(409, FOUNDRY_NONE)
        try:
            engine.foundry_result(oid, waiting[0], body["accepted"], str(body.get("report") or ""))
        except ValueError as e:
            raise HTTPException(409, str(e))
        return {"ok": True, "task": waiting[0]}

    @app.get("/api/orders/{oid}/council")
    def council(oid: str):
        need_order(oid)
        return store.council(oid)

    @app.get("/api/loops")
    def loops():
        return pool.status()

    # ───────────────────────── static pages ─────────────────────────

    @app.get("/")
    def index():
        return FileResponse(WEB / "index.html")

    @app.get("/live/graph.html")
    def live_graph():
        return FileResponse(WEB / "graph.html")

    @app.get("/blueprint/")
    def blueprint_page():
        return FileResponse(BLUEPRINT_DIR / "index.html")

    app.mount("/web", StaticFiles(directory=WEB), name="web")
    app.mount("/blueprint-src", StaticFiles(directory=BLUEPRINT_DIR / "src"), name="blueprint-src")
    return app
