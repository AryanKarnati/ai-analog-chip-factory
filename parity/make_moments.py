"""Makes runs folders at several moments of one dry run that the RUST factory works on: start, tasks active, each wait for a
person, tasks being redone after a change, the foundry step, finished.
Run from the repository root:  .venv/bin/python parity/make_moments.py OUT_DIR [PORT]
Then: parity/server_parity.py OUT_DIR/NAME WORK_DIR --only get --restore"""
import json, os, shutil, sqlite3, subprocess, sys, time, urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
out = Path(sys.argv[1]).resolve(); port = int(sys.argv[2]) if len(sys.argv) > 2 else 18160
live = out / "building"; out.mkdir(parents=True, exist_ok=True)
log = open(out / "server.log", "wb")
server = subprocess.Popen([ROOT / "target/debug/factory", "serve", "--port", str(port), "--runs", live], cwd=ROOT,
                          env=dict(os.environ, CLAUDE_CODE_BIN="/bin/false"), stdout=log, stderr=log)


def call(method, path, body=None):
    req = urllib.request.Request(f"http://127.0.0.1:{port}{path}", method=method,
                                 data=None if body is None else json.dumps(body).encode(),
                                 headers={"Content-Type": "application/json"})
    with urllib.request.urlopen(req, timeout=30) as r:
        return json.load(r)


def keep(name):
    dest = out / name
    shutil.rmtree(dest, ignore_errors=True)
    dest.mkdir()
    a, b = sqlite3.connect(live / "factory.sqlite"), sqlite3.connect(dest / "factory.sqlite")
    a.backup(b); a.close()
    # the paths in the rows name the folder that was copied
    for (table,) in b.execute("select name from sqlite_master where type='table'").fetchall():
        for col in [r[1] for r in b.execute(f"pragma table_info({table})") if r[2] == "TEXT"]:
            b.execute(f"update {table} set {col}=replace({col},?,?) where instr({col},?)>0", (str(live), str(dest), str(live)))
    b.commit(); b.close()
    for entry in live.iterdir():
        if entry.is_dir():
            shutil.copytree(entry, dest / entry.name, symlinks=True, ignore_dangling_symlinks=True)
    s = call("GET", f"/api/orders/{oid}/snapshot?after=999999999")
    print("kept", name, s["counts"], [w["task"] for w in s["waiting"]], flush=True)


def wait(what, seconds=300):
    end = time.time() + seconds
    while time.time() < end:
        s = call("GET", f"/api/orders/{oid}/snapshot?after=999999999")
        if what(s):
            return s
        time.sleep(0.2)
    print("gave up", s["counts"], s["waiting"], s["hold"], s["order"])
    raise SystemExit(1)


def settled(s):
    if s["finished"] or any(w["kind"] == "foundry" for w in s["waiting"]):     # the foundry's task stays active
        return True
    return s["waiting"] and not s["counts"].get("active") and not s["counts"].get("ready")


try:
    for _ in range(100):
        try:
            call("GET", "/api/loops"); break
        except OSError:
            time.sleep(0.2)
    call("PUT", "/api/settings", {"foundry": "manual", "dryrun_speed": 0.15, "autostart": False})
    oid = call("POST", "/api/orders", {"preset": "pilot"})["id"]
    keep("start")
    call("POST", f"/api/orders/{oid}/start")
    wait(lambda s: s["counts"].get("done", 0) >= 15 and s["counts"].get("active", 0) >= 3)
    keep("active")
    redone = False
    for n in range(1, 10):
        s = wait(settled)
        if s["finished"]:
            break
        keep(f"wait{n}")
        w = s["waiting"][0]
        if w["task"] == "sign-tapeout" and not redone:
            redone = True
            call("PUT", f"/api/orders/{oid}/form", {"preset": "pilot", "targets": {"tokens_per_s": 4000}})
            wait(lambda s: s["counts"].get("active", 0) >= 2)
            keep("redo")
            continue
        if w["kind"] == "sign":
            call("POST", f"/api/orders/{oid}/sign/{w['task']}", {"signer": "Maker of the folder"})
        else:
            call("POST", f"/api/orders/{oid}/foundry", {"accepted": True, "report": "ok", "none_shown": True})
        wait(lambda s: s["finished"] or all(x["task"] != w["task"] for x in s["waiting"]))
    keep("done")
finally:
    server.terminate(); server.wait(30)
