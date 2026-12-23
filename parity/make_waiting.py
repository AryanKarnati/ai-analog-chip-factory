"""Makes runs folders with the Python factory, one for each moment an order waits for a person.
Run from the repository root:  PYTHONPATH=. CLAUDE_CODE_BIN=/bin/false .venv/bin/python parity/make_waiting.py OUT_DIR
Then: parity/server_parity.py OUT_DIR/wait1 WORK_DIR --only waiting (and wait2, wait3, done)."""
import shutil, sqlite3, sys, time
from pathlib import Path

from factory import presets
from factory.__main__ import _open
from factory.contracts import Settings
from factory.loops import LoopPool, Supervisor
from factory.taskloop import TaskLoop

out = Path(sys.argv[1]); live = out / "building"
store, engine, tools, root = _open(str(live))
new = Settings.from_dict(presets.SETTINGS_PRESETS["dryrun"]); new.foundry = "manual"; new.dryrun_speed = 0.02
engine.update_settings(new)
oid = engine.place_order(presets.order_form({"preset": "pilot"}))


def keep(name):
    dest = out / name
    shutil.rmtree(dest, ignore_errors=True)
    shutil.copytree(live, dest, symlinks=True, ignore=shutil.ignore_patterns("factory.sqlite*"))
    src, dst = sqlite3.connect(live / "factory.sqlite"), sqlite3.connect(dest / "factory.sqlite")
    src.backup(dst); dst.close(); src.close()
    print("kept", name, engine.snapshot(oid)["waiting"])


pool = LoopPool(engine, TaskLoop(engine, tools, root), size=10); sup = Supervisor(engine, interval=0.2)
pool.start(); sup.start()
for n in range(1, 8):
    end = time.time() + 250
    while True:
        snap = engine.snapshot(oid)
        c = snap["counts"]
        if snap["finished"] or (snap["waiting"] and not c.get("active") and not c.get("ready")) or time.time() > end:
            break
        time.sleep(0.3)
    if snap["finished"] or not snap["waiting"]:
        print("stopped:", c, snap["waiting"]); break
    keep(f"wait{n}")
    w = snap["waiting"][0]
    if w["kind"] == "sign":
        engine.sign(oid, w["task"], "Maker of the folder")
    else:
        engine.foundry_result(oid, w["task"], True, "ok", none_shown=True)
keep("done")
pool.stop(); sup.stop()
