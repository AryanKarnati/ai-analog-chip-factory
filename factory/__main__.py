"""The command line (DESIGN.md §8.3): `python -m factory <command>`.

serve, order, run, status, sign, foundry, doctor. Each command opens the same SQLite file under --runs.
"""
from __future__ import annotations

import argparse
import copy
import json
import os
import subprocess
import sys
import time
from pathlib import Path

from factory import contracts, machine, presets
from factory import setup as factory_setup
from factory.blueprint import Blueprint
from factory.contracts import FOUNDRY_LEASE, PAGES, RESERVED_NAMES, Settings, Status
from factory.engine import Engine
from factory.store import Store
from factory.tools import ToolRegistry

FOUNDRY_NONE = "Nothing is waiting for the foundry."
AUTO_SIGNER = "cli --auto-sign"
AUTO_SIGN_LIVE = "A person signs a live order: python -m factory sign {oid} TASK --as NAME"
STATUS_WORDS = {"person": "needs a person"}


def _open(runs: str | None):
    """Open the store, blueprint, tools and engine under the runs folder."""
    root = Path(runs) if runs else contracts.RUNS_DIR
    root.mkdir(parents=True, exist_ok=True)
    store = Store(root / "factory.sqlite")
    bp = Blueprint.load()
    tools = ToolRegistry(bp, runs_dir=root)      # maker-built tools resolve under this runs folder
    engine = Engine(store, bp, root, tools=tools)
    return store, engine, tools, root


def _line(ev: dict) -> str:
    clock = time.strftime("%H:%M:%S", time.localtime(ev.get("ts") or time.time()))
    where = f" [{ev['task_id']}]" if ev.get("task_id") else ""
    return f"{clock} {ev.get('kind', ''):<8}{where} {ev.get('message', '')}"


def _need_order(store, oid: str) -> dict | None:
    o = store.get_order(oid)
    if o is None:
        print(f"There is no order named {oid}.", file=sys.stderr)
    return o


def _check_machine(engine, oid: str) -> None:
    """Checks this computer once when an order starts. An error here never stops the start."""
    try:
        engine.check_machine(oid, machine.versions())
    except Exception:
        pass          # the check is information for the person; the order runs without it


def _live_start_ok(args, order: dict, settings: Settings) -> bool:
    """Prints the checks and the limits of a live order, and says whether the run may go on. Real agents cost money."""
    items = machine.preflight(settings, order["form"])
    for item in items:
        if item["ok"]:
            print(f"Ready: {item['name']}.")
        else:
            print(f"Not ready: {item['name']}. {item['why']} Fix: {item['fix']}")
    for line in presets.start_lines(settings):
        print(line)
    if not all(item["ok"] for item in items) and not args.anyway:
        print("Not every check is ready. Fix the lines above, or give --anyway to start anyway.", file=sys.stderr)
        return False
    if not args.yes:
        print("This starts real agents that cost money and run commands on this computer. Give --yes to start.",
              file=sys.stderr)
        return False
    return True


# ───────────────────────── commands ─────────────────────────

LOCAL_HOSTS = ("127.0.0.1", "localhost")
OPEN_WARNING = "Anyone who can reach this address can use the factory: it has no login."


def cmd_serve(args) -> int:
    import uvicorn
    from factory.server import create_app

    if args.allow_host and args.host != "0.0.0.0":
        print("--allow-host only works with --host 0.0.0.0.", file=sys.stderr)
        return 1
    kwargs = {}
    if args.host not in LOCAL_HOSTS:
        hosts = [args.host, *args.allow_host] if args.host == "0.0.0.0" else [args.host]
        kwargs["allowed_hosts"] = tuple(hosts)
        print(OPEN_WARNING, flush=True)
    app = create_app(runs_dir=Path(args.runs) if args.runs else None, **kwargs)
    print(f"The factory is on http://{args.host}:{args.port}/", flush=True)
    uvicorn.run(app, host=args.host, port=args.port, log_level="warning")
    return 0


def cmd_order(args) -> int:
    store, engine, _, _ = _open(args.runs)
    try:
        form = presets.order_form({"preset": args.preset, "name": args.name, "model_path": args.model_path})
        if args.live:
            old = engine.settings
            engine.update_settings(Settings.from_dict(presets.SETTINGS_PRESETS["live"]))
            try:
                oid = engine.place_order(form)
            finally:
                engine.update_settings(old)
        else:
            oid = engine.place_order(form)
        print(oid)
        return 0
    except ValueError as e:
        print(str(e), file=sys.stderr)
        return 1
    finally:
        store.close()


def cmd_run(args) -> int:
    from factory.loops import LoopPool, Supervisor
    from factory.taskloop import TaskLoop

    store, engine, tools, root = _open(args.runs)
    pool = sup = None
    try:
        if hasattr(engine, "recover"):
            engine.recover()          # leases left by a run that stopped early go back to the ready list
        oid = args.order
        o = _need_order(store, oid)
        if o is None:
            return 1
        if o["status"] == "finished":
            print(f"{oid} is already finished.")
            return 0
        settings = Settings.from_dict(o.get("settings"))
        if settings.live():
            if args.auto_sign:
                print(AUTO_SIGN_LIVE.format(oid=oid), file=sys.stderr)
                return 1
            if not _live_start_ok(args, o, settings):
                return 1
        last = store.last_event_id(oid)
        try:
            engine.set_order_status(oid, "running")
        except ValueError as e:
            print(str(e), file=sys.stderr)
            return 1
        if o["status"] != "running":
            _check_machine(engine, oid)
        pool = LoopPool(engine, TaskLoop(engine, tools, root), size=engine.settings.pool_size)
        sup = Supervisor(engine, interval=0.5)
        pool.start()
        sup.start()
        deadline = time.monotonic() + args.timeout if args.timeout else None
        code = 1
        shown_hold = None
        while True:
            snap = engine.snapshot(oid, after_event=last)
            hold = snap.get("hold")
            if not hold:
                shown_hold = None
            elif hold != shown_hold:
                shown_hold = hold
                print(f"Waiting: {hold.get('reason', hold) if isinstance(hold, dict) else hold}", flush=True)
            for ev in snap["events"]:
                print(_line(ev), flush=True)
                last = max(last, ev["id"])
            if args.auto_sign:
                for w in snap["waiting"]:
                    if w["kind"] == "sign":
                        try:
                            engine.sign(oid, w["task"], AUTO_SIGNER)
                        except ValueError:
                            pass  # not yet signable (an input is rerunning); tried again next tick
            if snap["finished"]:
                print(snap["finish_text"], flush=True)
                code = 0
                break
            if engine.store.get_order(oid)["status"] == "parked":
                print(f"{oid} is parked: the council could not finish it. Run it again to try once more.",
                      file=sys.stderr)
                break
            if deadline is not None and time.monotonic() > deadline:
                print(f"Timed out after {args.timeout:g} seconds. The order is still open.", file=sys.stderr)
                break
            if len(snap["events"]) < 200:
                time.sleep(0.5)
        return code
    except KeyboardInterrupt:
        print("Stopped. The order stays open; run it again to continue.", file=sys.stderr)
        return 1
    finally:
        if sup is not None:
            sup.stop()
        if pool is not None:
            pool.stop(timeout=10)
        store.close()


def cmd_status(args) -> int:
    store, engine, _, _ = _open(args.runs)
    try:
        o = _need_order(store, args.order)
        if o is None:
            return 1
        snap = engine.snapshot(args.order, after_event=2 ** 62)
        c = snap["counts"]
        print(f"{o['name']} ({o['id']}): {o['status']}")
        if o.get("note"):
            print(o["note"])
        print(f"done {c['done']} · active {c['active']} · ready {c['ready']} · blocked {c['blocked']} · "
              f"person {c['person']}")
        print(f"Spent ${engine.spent(args.order):.2f}")
        for w in snap["waiting"]:
            if w["kind"] == "sign":
                print(f"Waiting for a signature: {w['task']} ({w['label']})")
            else:
                print(f"Waiting for the foundry: {w['task']}")
        events = store.events(args.order, limit=10, newest=True)
        print("Last events:")
        for e in events:
            print("  " + _line({"ts": e.ts, "kind": e.kind, "task_id": e.task_id, "message": e.message}))
        return 0
    finally:
        store.close()


def cmd_sign(args) -> int:
    store, engine, _, _ = _open(args.runs)
    try:
        if _need_order(store, args.order) is None:
            return 1
        if args.task not in engine.task_defs(args.order):
            print(f"There is no task named {args.task} in order {args.order}.", file=sys.stderr)
            return 1
        # show what is signed, then sign exactly those versions: a need posted again in between is refused
        covers = engine.covers(args.order, args.task)
        for c in covers:
            files = len(c["files"])
            print(f"{c['name']}: version {c['version']}, {files} file{'' if files == 1 else 's'}")
        try:
            engine.sign(args.order, args.task, args.as_name, args.note or "",
                        {c["task"]: c["version"] for c in covers},
                        {c["task"]: c.get("decisions", 0) for c in covers})
        except ValueError as e:
            print(str(e), file=sys.stderr)
            return 1
        print(f"{args.task} is signed by {args.as_name}.")
        return 0
    finally:
        store.close()


def cmd_foundry(args) -> int:
    store, engine, _, _ = _open(args.runs)
    try:
        if _need_order(store, args.order) is None:
            return 1
        waiting = [s.task_id for s in store.list_states(args.order)
                   if s.status.value == "active" and s.lease == FOUNDRY_LEASE]
        if not waiting:
            print(FOUNDRY_NONE, file=sys.stderr)
            return 1
        accepted = bool(args.accept)
        checksums = None
        if args.checksums:
            try:
                checksums = Path(args.checksums).read_text(encoding="utf-8")
            except OSError:
                print(f"There is no readable checksums file at {args.checksums}.", file=sys.stderr)
                return 1
        try:
            engine.foundry_result(args.order, waiting[0], accepted, args.report or "",
                                  checksums=checksums, none_shown=bool(args.no_checksums))
        except ValueError as e:
            print(str(e), file=sys.stderr)
            return 1
        print(f"The foundry {'accepted' if accepted else 'rejected'} the files for {waiting[0]}.")
        return 0
    finally:
        store.close()


def _field_names(form: dict) -> list[str]:
    names = []
    for key, value in form.items():
        if key == "targets":
            names.extend(f"targets.{t}" for t in value)
        else:
            names.append(key)
    return names


def _set_field(form: dict, dotted: str, value) -> None:
    """Sets one field of an order form. A target is named with its dot: targets.tokens_per_s."""
    parts = dotted.split(".")
    box = form
    for part in parts[:-1]:
        box = box.get(part) if isinstance(box, dict) else None
    if not isinstance(box, dict) or parts[-1] not in box or isinstance(box[parts[-1]], dict):
        raise ValueError(f"There is no field named {dotted} in an order. "
                         f"The fields are: {', '.join(_field_names(form))}.")
    box[parts[-1]] = value


def _json_or_text(raw: str):
    """A number, true or false and a list are read as JSON; anything else stays text."""
    try:
        return json.loads(raw)
    except ValueError:
        return raw


def cmd_change(args) -> int:
    store, engine, _, _ = _open(args.runs)
    try:
        o = _need_order(store, args.order)
        if o is None:
            return 1
        form = copy.deepcopy(o["form"])
        try:
            for item in args.set:
                if "=" not in item:
                    raise ValueError(f"--set needs FIELD=VALUE, for example targets.tokens_per_s=10000. Got: {item}")
                name, raw = item.split("=", 1)
                _set_field(form, name.strip(), _json_or_text(raw))
            changed = engine.change_order(args.order, presets.order_form(form))
        except ValueError as e:
            print(str(e), file=sys.stderr)
            return 1
        print(f"Changed: {', '.join(changed)}." if changed else "Nothing was changed.")
        return 0
    finally:
        store.close()


def _own_entries(store, oid: str, tid: str) -> list:
    """The public entries a task wrote, on every page."""
    out = []
    for page in PAGES:
        out.extend(store.entries(oid, page, author=tid))
    return out


def _summary(engine, store, oid: str, tid: str) -> str:
    home = engine.home_page(oid, tid)
    row = store.latest(oid, home, f"{tid}/summary") if home else None
    return str(row.value) if row is not None and row.value else ""


def _show_done(engine, store, oid: str) -> int:
    done = [tid for tid in engine.task_defs(oid) if engine.state(oid, tid).status is Status.DONE]
    if not done:
        print("No task is done yet.")
        return 0
    for tid in done:
        print(f"{engine.task_def(oid, tid).name} ({tid})")
        print(f"  {_summary(engine, store, oid, tid) or 'No summary.'}")
    return 0


def _show_task(engine, store, root: Path, oid: str, tid: str) -> int:
    d = engine.task_def(oid, tid)
    st = engine.state(oid, tid)
    print(f"{d.name} ({tid}): {STATUS_WORDS.get(st.status.value, st.status.value)}")
    print(f"Summary: {_summary(engine, store, oid, tid) or 'none yet.'}")
    rung_names = {r["id"]: r["name"] for r in Blueprint.load().raw["rungs"]}
    entries = _own_entries(store, oid, tid)
    numbers = [e for e in entries if e.key.startswith(f"{tid}/") and "/" not in e.key[len(tid) + 1:]
               and e.key[len(tid) + 1:] not in RESERVED_NAMES]
    print("Numbers:" if numbers else "Numbers: none posted.")
    for e in numbers:
        unit = f" {e.unit}" if e.unit else ""
        print(f"  {e.key[len(tid) + 1:]} = {e.value}{unit} (rung {rung_names.get(e.rung, e.rung or 'none')})")
    files = [f for e in entries if e.key.endswith("/artifacts") and isinstance(e.value, dict)
             for f in (e.value.get("files") or []) if isinstance(f, dict) and f.get("path")]
    print("Files:" if files else "Files: none posted.")
    for f in files:
        print(f"  {(root / oid / f['path']).resolve()}")
    return 0


def cmd_show(args) -> int:
    store, engine, _, root = _open(args.runs)
    try:
        if _need_order(store, args.order) is None:
            return 1
        if args.task is None:
            return _show_done(engine, store, args.order)
        if args.task not in engine.task_defs(args.order):
            print(f"There is no task named {args.task} in order {args.order}.", file=sys.stderr)
            return 1
        return _show_task(engine, store, root, args.order, args.task)
    finally:
        store.close()


def cmd_setup(args) -> int:
    sandbox, lab = args.sandbox, args.lab
    if not (args.sandbox or args.lab or args.model):
        sandbox = lab = True
    return factory_setup.run_setup(sandbox, lab, args.model)


def cmd_doctor(args) -> int:
    store, engine, tools, _ = _open(args.runs)
    try:
        health = tools.health()
        for group, items in health.items():
            if group == "sandbox":
                continue              # printed on its own line below
            print(f"{group}:")
            for name, path in items.items():
                mark = "found  " if path else "missing"
                print(f"  {mark} {name:<16} {path or ''}")
        if machine.sandbox_available():
            print("sandbox: available (bubblewrap and socat start)")
        elif machine.which("bwrap") and machine.which("socat"):
            print("sandbox: found, but bubblewrap can't start here. Live agents' shell commands are not isolated.")
        else:
            print("sandbox: missing. Live agents' shell commands are not isolated. "
                  f"Install with: {machine.SETUP} --sandbox (or: sudo apt install bubblewrap socat)")
        s = engine.settings
        print(f"sandbox setting: {s.sandbox}")
        print("P5 (the checker is from another model family than the maker):")
        verdict = "ok" if s.p5_ok() else "NOT OK"
        print(f"  {verdict}: maker family {s.maker.family!r}, checker family {s.checker.family!r}")
        print("Ready for live orders:")
        for item in machine.preflight(Settings.from_dict(presets.SETTINGS_PRESETS["live"])):
            print(f"  {'ok ' if item['ok'] else 'NO '} {item['name']}: {item['why']}")
            if not item["ok"]:
                print(f"       fix: {item['fix']}")
        if args.ping:
            claude = os.environ.get("CLAUDE_CODE_BIN") or "claude"
            try:
                res = subprocess.run([claude, "-p", "Reply with the single word OK."],
                                     capture_output=True, text=True, timeout=120)
                answer = (res.stdout or res.stderr).strip().splitlines()
                print(f"claude -p answered (exit {res.returncode}): {answer[0] if answer else 'nothing'}")
            except (OSError, subprocess.SubprocessError) as e:
                print(f"claude -p did not answer: {e}")
        return 0
    finally:
        store.close()


# ───────────────────────── argument parsing ─────────────────────────

def build_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(prog="python -m factory", description="The Analog Chip Factory.")
    sub = p.add_subparsers(dest="cmd", metavar="command")

    def runs_arg(sp):
        sp.add_argument("--runs", metavar="DIR", default=None, help="the runs folder (default: ./runs)")

    sp = sub.add_parser("serve", help="run the web server and the dashboard")
    sp.add_argument("--host", default="127.0.0.1")
    sp.add_argument("--port", type=int, default=8765)
    sp.add_argument("--allow-host", action="append", default=[], metavar="NAME",
                    help="another host name the dashboard may be reached by (with --host 0.0.0.0; repeatable)")
    runs_arg(sp)
    sp.set_defaults(func=cmd_serve)

    sp = sub.add_parser("order", help="place an order and print its id")
    sp.add_argument("--preset", choices=sorted(presets.PRESETS), default="order1")
    sp.add_argument("--live", action="store_true", help="use the live settings for this order")
    sp.add_argument("--name", default=None, metavar="TEXT", help="the order's name")
    sp.add_argument("--model-path", default=None, metavar="DIR",
                    help="a folder with the model's files (default: models/<id> when it exists)")
    runs_arg(sp)
    sp.set_defaults(func=cmd_order)

    sp = sub.add_parser("run", help="run an order headlessly until it finishes")
    sp.add_argument("order")
    sp.add_argument("--auto-sign", action="store_true",
                    help="sign the person tasks as they appear (dry run only: a person signs a live order)")
    sp.add_argument("--timeout", type=float, default=None, metavar="S", help="give up after S seconds")
    sp.add_argument("--yes", action="store_true", help="start a live order: its real agents cost money")
    sp.add_argument("--anyway", action="store_true", help="start a live order even when a check is not ready")
    runs_arg(sp)
    sp.set_defaults(func=cmd_run)

    sp = sub.add_parser("status", help="counts, what waits for a person, and the last events")
    sp.add_argument("order")
    runs_arg(sp)
    sp.set_defaults(func=cmd_status)

    sp = sub.add_parser("sign", help="sign a person task")
    sp.add_argument("order")
    sp.add_argument("task")
    sp.add_argument("--as", dest="as_name", required=True, metavar="NAME", help="who signs")
    sp.add_argument("--note", default="")
    runs_arg(sp)
    sp.set_defaults(func=cmd_sign)

    sp = sub.add_parser("foundry", help="record the foundry's answer")
    sp.add_argument("order")
    grp = sp.add_mutually_exclusive_group(required=True)
    grp.add_argument("--accept", action="store_true")
    grp.add_argument("--reject", action="store_true")
    sp.add_argument("--report", default="", metavar="TEXT")
    sums = sp.add_mutually_exclusive_group()
    sums.add_argument("--checksums", default=None, metavar="FILE",
                      help="a text file with the SHA-256 checksums the foundry shows, one per file")
    sums.add_argument("--no-checksums", action="store_true", help="the foundry shows no checksums")
    runs_arg(sp)
    sp.set_defaults(func=cmd_foundry)

    sp = sub.add_parser("change", help="change an order's fields; every task reads the change again")
    sp.add_argument("order")
    sp.add_argument("--set", action="append", required=True, metavar="FIELD=VALUE",
                    help="a field to change, e.g. budget_usd=5000 or targets.tokens_per_s=10000 (repeatable)")
    runs_arg(sp)
    sp.set_defaults(func=cmd_change)

    sp = sub.add_parser("show", help="the summaries of the done tasks, or one task's numbers and files")
    sp.add_argument("order")
    sp.add_argument("task", nargs="?", default=None)
    runs_arg(sp)
    sp.set_defaults(func=cmd_show)

    sp = sub.add_parser("setup", help="prepare the sandbox, the lab Python and a model's files (no root)")
    sp.add_argument("--sandbox", action="store_true", help="bubblewrap and socat for agents' shell commands")
    sp.add_argument("--lab", action="store_true", help="the lab Python with numpy, scipy, torch and more (about 2 GB)")
    sp.add_argument("--model", default=None, metavar="HF_ID", help="fetch a Hugging Face model into models/")
    sp.set_defaults(func=cmd_setup)

    sp = sub.add_parser("doctor", help="check the programs, the process kits and the P5 setting")
    sp.add_argument("--ping", action="store_true", help="also make one tiny `claude -p` call")
    runs_arg(sp)
    sp.set_defaults(func=cmd_doctor)
    return p


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    if not getattr(args, "func", None):
        parser.print_help()
        return 1
    return int(args.func(args) or 0)


if __name__ == "__main__":
    raise SystemExit(main())
