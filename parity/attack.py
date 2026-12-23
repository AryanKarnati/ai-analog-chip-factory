"""Attacks on a running factory with dry-run orders only (CLAUDE_CODE_BIN=/bin/false).
Run:  .venv/bin/python parity/attack.py WORK_DIR rs|py NAME... [--wait-folder DIR]
NAMEs: pollers stalled body slow placing signers buttons pool"""
import asyncio, json, os, random, shutil, signal, socket, sqlite3, statistics, subprocess, sys, threading, time
import urllib.error, urllib.request
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
work, kind = Path(sys.argv[1]).resolve(), sys.argv[2]
names = sys.argv[3:]
wait_folder = None
if "--wait-folder" in names:
    i = names.index("--wait-folder"); wait_folder = Path(names[i + 1]).resolve(); del names[i:i + 2]
PORT = 18180 if kind == "rs" else 18181
B = f"http://127.0.0.1:{PORT}"
CMD = {"rs": [str(ROOT / "target/debug/factory")], "py": ["/home/aryan/analog-chip-factory/.venv/bin/python", "-m", "factory"]}


class Server:
    def __init__(self, name, source=None):
        self.runs = work / f"{kind}_{name}"
        shutil.rmtree(self.runs, ignore_errors=True)
        if source:
            shutil.copytree(source, self.runs, symlinks=True, ignore=shutil.ignore_patterns("factory.lock"))
            db = sqlite3.connect(self.runs / "factory.sqlite")
            db.execute("update orders set status='paused' where status!='finished'")
            for (t,) in db.execute("select name from sqlite_master where type='table'").fetchall():
                for c in [r[1] for r in db.execute(f"pragma table_info({t})") if r[2] == "TEXT"]:
                    db.execute(f"update {t} set {c}=replace({c},?,?)", (str(source), str(self.runs)))
            db.commit(); db.close()
        self.log = work / f"{kind}_{name}.log"
        work.mkdir(parents=True, exist_ok=True)
        self.p = subprocess.Popen([*CMD[kind], "serve", "--port", str(PORT), "--runs", str(self.runs)], cwd=ROOT,
                                  env=dict(os.environ, CLAUDE_CODE_BIN="/bin/false"), stdout=open(self.log, "wb"),
                                  stderr=subprocess.STDOUT)
        for _ in range(150):
            try:
                call("GET", "/api/loops", timeout=1); return
            except OSError:
                time.sleep(0.1)
        raise SystemExit("did not start")

    def mem(self):
        d = dict(l.split(":", 1) for l in open(f"/proc/{self.p.pid}/status"))
        return f"rss {d['VmRSS'].split()[0]} kB, peak {d['VmHWM'].split()[0]} kB, threads {d['Threads'].strip()}, " \
               f"fds {len(os.listdir(f'/proc/{self.p.pid}/fd'))}"

    def stop(self):
        t = time.time(); self.p.send_signal(signal.SIGINT)
        try:
            code = self.p.wait(30)
        except subprocess.TimeoutExpired:
            self.p.kill(); code = "HUNG"
        text = self.log.read_text(errors="replace")
        print(f"  stop: exit {code} after {time.time() - t:.2f} s; panics in log: {text.count('panicked')}")


def call(method, path, body=None, timeout=30, raw=None, headers=None):
    data = raw if raw is not None else None if body is None else json.dumps(body).encode()
    req = urllib.request.Request(B + path, method=method, data=data,
                                 headers={"Content-Type": "application/json", **(headers or {})})
    try:
        with urllib.request.urlopen(req, timeout=timeout) as r:
            return r.status, json.loads(r.read())
    except urllib.error.HTTPError as e:
        text = e.read()
        try:
            return e.code, json.loads(text)
        except ValueError:
            return e.code, text[:200]


def snap(oid, after=999999999):
    return call("GET", f"/api/orders/{oid}/snapshot?after={after}")[1]


def timed(path="/api/settings"):
    t = time.time()
    try:
        status = call("GET", path, timeout=15)[0]
    except OSError as e:
        status = repr(e)[:60]
    return status, round(time.time() - t, 3)


def place(speed=0.3, **settings):
    call("PUT", "/api/settings", {"dryrun_speed": speed, **settings})
    return call("POST", "/api/orders", {"preset": "pilot"})[1]["id"]


def person(oid, seconds):
    """Signs what waits until the order is finished; says how far it got."""
    end = time.time() + seconds
    while time.time() < end:
        s = snap(oid)
        if s["finished"]:
            break
        for w in s["waiting"]:
            if w["kind"] == "sign":
                call("POST", f"/api/orders/{oid}/sign/{w['task']}", {"signer": "a"})
        time.sleep(0.5)
    s = snap(oid)
    return s["finished"], s["counts"], s["order"]["status"]


# ───────────────────────── 200 browsers ─────────────────────────
async def browser(oid, stop_at, times, errors):
    after = 0
    reader = writer = None
    await asyncio.sleep(random.random())
    while time.time() < stop_at:
        t = time.time()
        try:
            if writer is None:
                reader, writer = await asyncio.open_connection("127.0.0.1", PORT)
            writer.write(f"GET /api/orders/{oid}/snapshot?after={after} HTTP/1.1\r\nHost: localhost\r\n\r\n".encode())
            await writer.drain()
            head = await asyncio.wait_for(reader.readuntil(b"\r\n\r\n"), 30)
            n = int([l for l in head.split(b"\r\n") if l.lower().startswith(b"content-length")][0].split(b":")[1])
            body = await asyncio.wait_for(reader.readexactly(n), 30)
            if b" 200 " not in head.split(b"\r\n")[0]:
                errors.append(head[:40])
            after = max(after, json.loads(body).get("last_event") or 0)
            times.append(time.time() - t)
        except Exception as e:
            errors.append(repr(e)[:60])
            writer = None
        await asyncio.sleep(max(0.0, 1 - (time.time() - t)))


def pollers():
    for n in (0, 200):
        s = Server(f"pollers{n}")
        oid = place(0.3)
        times, errors, marks = [], [], []
        stop_at = time.time() + 60

        def watch():
            start = time.time()
            while time.time() < stop_at:
                t = time.time()
                c = person_step(oid)
                marks.append((round(time.time() - start), c, round(time.time() - t, 2), s.mem()))
                time.sleep(10)

        def person_step(o):
            sn = snap(o)
            for w in sn["waiting"]:
                if w["kind"] == "sign":
                    call("POST", f"/api/orders/{o}/sign/{w['task']}", {"signer": "a"}, timeout=60)
            return sn["counts"]["done"]

        th = threading.Thread(target=watch); th.start()

        async def all_browsers():
            await asyncio.gather(*[browser(oid, stop_at, times, errors) for _ in range(n)])

        asyncio.run(all_browsers()); th.join()
        print(f"[pollers] {n} browsers for 60 s")
        for m in marks:
            print("   t=%ss done=%s probe=%ss %s" % m)
        if times:
            q = sorted(times)
            print(f"   answers {len(q)} (asked once a second each: {n * 60}), p50 {q[len(q) // 2]:.2f} s, "
                  f"p95 {q[int(len(q) * .95)]:.2f} s, max {q[-1]:.2f} s, errors {len(errors)} {errors[:2]}")
        print("   then:", person(oid, 120), s.mem())
        s.stop()


def stalled():
    s = Server("stalled", wait_folder)
    oid = "order-1"
    (s.runs / oid / "pages").mkdir(parents=True, exist_ok=True)
    (s.runs / oid / "pages" / "big.bin").write_bytes(os.urandom(1 << 20) * 100)
    socks = []
    for _ in range(40):
        c = socket.socket(); c.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 4096); c.connect(("127.0.0.1", PORT))
        c.sendall(f"GET /api/orders/{oid}/files/big.bin HTTP/1.1\r\nHost: localhost\r\n\r\n".encode()); socks.append(c)
    time.sleep(2)
    print("[stalled] 40 stalled downloads of 100 MB:", s.mem())
    task = snap(oid)["waiting"][0]["task"]
    t = time.time(); got = call("POST", f"/api/orders/{oid}/sign/{task}", {"signer": "a"}); print(
        "   sign:", got, f"{time.time() - t:.2f} s")
    print("   start:", call("POST", f"/api/orders/{oid}/start")[0], "settings", timed(), "static", end=" ")
    t = time.time(); urllib.request.urlopen(B + "/web/app.js", timeout=15).read(); print(f"{time.time() - t:.3f} s")
    print("   order goes on:", person(oid, 60))
    s.stop()


def body():
    s = Server("body")
    call("PUT", "/api/settings", {"autostart": False})
    oid = call("POST", "/api/orders", {"preset": "pilot"})[1]["id"]
    print("[body] before", s.mem())
    big = b'{"notes":"' + b"a" * 50_000_000 + b'"}'
    for method, path in [("PUT", "/api/settings"), ("POST", "/api/orders"), ("PUT", f"/api/orders/{oid}/form"),
                         ("POST", f"/api/orders/{oid}/sign/sign-access"), ("POST", f"/api/orders/{oid}/foundry"),
                         ("GET", "/api/settings"), ("POST", f"/api/orders/{oid}/pause")]:
        c = socket.create_connection(("127.0.0.1", PORT), 30)
        t = time.time(); sent = True
        try:
            c.sendall(f"{method} {path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\n"
                      f"Content-Length: {len(big)}\r\n\r\n".encode() + big)
        except OSError as e:
            sent = type(e).__name__
        try:
            answer = c.recv(300).split(b"\r\n")
            answer = (answer[0], answer[-1][:100])
        except OSError as e:
            answer = type(e).__name__
        c.close()
        print(f"   {method} {path}: all sent {sent}, answer {answer}, {time.time() - t:.2f} s")
    print("   after", s.mem(), timed())
    s.stop()


def slow():
    s = Server("slow")
    socks = []
    for i in range(600):
        c = socket.create_connection(("127.0.0.1", PORT), 10)
        head = "PUT /api/settings HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: 1000\r\n\r\n{"
        c.sendall((head if i % 2 else head[:30]).encode()); socks.append(c)
    print("[slow] 300 half bodies and 300 half headers:", s.mem())
    for _ in range(20):
        for c in socks:
            try:
                c.sendall(b" ")
            except OSError:
                pass
        time.sleep(1)
    print("   after 20 s:", s.mem(), "settings", timed())
    time.sleep(20)
    alive = 0
    for c in socks:
        c.setblocking(False)
        try:
            alive += c.recv(100) != b""
        except BlockingIOError:
            alive += 1
        except OSError:
            pass
    print("   still open after 20 more silent seconds:", alive)
    s.stop()


def placing():
    s = Server("placing")
    call("PUT", "/api/settings", {"autostart": False})
    seen = {}
    bad = []
    done = threading.Event()

    def look():
        while not done.is_set():
            n = len(call("GET", "/api/orders")[1]) + 1
            for path in (f"/api/orders/order-{n}/snapshot", f"/api/orders/order-{n}", f"/api/orders/order-{n}/spec",
                         f"/api/orders/order-{n}/tasks", "/api/orders"):
                status, got = call("GET", path)
                seen[status] = seen.get(status, 0) + 1
                if status == 200:
                    if path.endswith("snapshot") and (len(got["tasks"]) != 65 or not got["events"]):
                        bad.append((path, len(got["tasks"]), len(got["events"])))
                    if path.endswith("orders"):
                        bad.extend((path, o["id"], o["tasks"]) for o in got if o["tasks"] != 65)
                elif status != 404:
                    bad.append((path, status, got))

    threads = [threading.Thread(target=look) for _ in range(8)]
    for t in threads:
        t.start()
    for _ in range(15):
        call("POST", "/api/orders", {"preset": "pilot"})
    done.set()
    for t in threads:
        t.join()
    print("[placing] answers by status", seen, "| half-made answers:", len(bad), bad[:4])
    s.stop()


def signers():
    results = []
    for round_ in range(5):
        s = Server("signers", wait_folder)
        oid = "order-1"
        task = snap(oid)["waiting"][0]["task"]
        gate = threading.Barrier(16)

        def sign(i):
            gate.wait()
            return call("POST", f"/api/orders/{oid}/sign/{task}", {"signer": f"p{i}"})

        with ThreadPoolExecutor(16) as ex:
            got = list(ex.map(sign, range(16)))
        codes = [g[0] for g in got]
        events = call("GET", f"/api/orders/{oid}/snapshot?after=0")[1]["events"]
        signs = [e["message"] for e in events if e.get("task_id") == task and e["kind"] in ("sign", "pass", "post")]
        entries = call("GET", f"/api/orders/{oid}/tasks/{task}")[1]
        results.append(({c: codes.count(c) for c in set(codes)}, signs, len(entries["entries"]),
                        sorted({str(g[1].get("detail")) for g in got if g[0] != 200})))
        s.stop()
    print(f"[signers] 16 at once on one signature ({kind}):")
    for r in results:
        print("  ", r)


def buttons():
    s = Server("buttons")
    oid = place(0.15)
    codes, odd = {}, []

    def press(i):
        rnd = random.Random(i)
        for _ in range(40):
            what = rnd.choice(["pause", "start", "resume", "start", "order-settings", "settings", "preset", "retry"])
            if what == "order-settings":
                got = call("PUT", f"/api/orders/{oid}/settings", {"cap_usd": rnd.choice([4, 5, 6])})
            elif what == "settings":
                got = call("PUT", "/api/settings", {"pool_size": rnd.choice([1, 3, 10, 32]), "dryrun_speed": 0.15})
            elif what == "preset":
                got = call("POST", "/api/settings/preset/dryrun")
            else:
                got = call("POST", f"/api/orders/{oid}/{what}")
            codes[got[0]] = codes.get(got[0], 0) + 1
            if got[0] != 200:
                odd.append((what, got))
            time.sleep(rnd.random() * 0.1)

    with ThreadPoolExecutor(6) as ex:
        list(ex.map(press, range(6)))
    call("POST", "/api/settings/preset/dryrun")
    call("PUT", "/api/settings", {"dryrun_speed": 0.05})
    call("POST", f"/api/orders/{oid}/start")
    print("[buttons] answers", codes, sorted({str(o) for o in odd})[:4])
    time.sleep(2)
    print("   loops", [l["loop"] for l in call("GET", "/api/loops")[1]])
    print("   the order afterwards:", person(oid, 200), s.mem())
    events = call("GET", f"/api/orders/{oid}/snapshot?after=0")[1]["events"]
    print("   errors in its log:", sorted({e["message"][:120] for e in events if e["kind"] == "error"})[:5])
    s.stop()


def pool():
    s = Server("pool")
    oid = place(1.0, pool_size=10)
    end = time.time() + 120
    while time.time() < end and sum(1 for l in call("GET", "/api/loops")[1] if l["task"]) < 4:
        person_once(oid); time.sleep(0.2)

    def state(label):
        loops = call("GET", "/api/loops")[1]
        c = snap(oid)["counts"]
        print(f"   {label}: loops {len(loops)} busy {sum(1 for l in loops if l['task'])}, order active {c['active']} "
              f"ready {c['ready']} done {c['done']}; {s.mem().split(', fds')[0]}")

    print("[pool] resize while tasks run")
    state("before")
    call("PUT", "/api/settings", {"pool_size": 1}); state("at once after pool_size 1")
    call("PUT", "/api/settings", {"pool_size": 10}); state("back to 10")
    call("PUT", "/api/settings", {"pool_size": 1}); state("1 again")
    for i in range(6):
        time.sleep(5); person_once(oid); state(f"+{5 * (i + 1)} s")
    call("PUT", "/api/settings", {"pool_size": 10, "dryrun_speed": 0.05})
    print("   finishes:", person(oid, 250))
    events = call("GET", f"/api/orders/{oid}/snapshot?after=0")[1]["events"]
    print("   errors/lease events:", sorted({e["message"][:120] for e in events if e["kind"] in ("error", "lease")})[:5])
    s.stop()


def person_once(oid):
    for w in snap(oid)["waiting"]:
        if w["kind"] == "sign":
            call("POST", f"/api/orders/{oid}/sign/{w['task']}", {"signer": "a"})


for name in names:
    try:
        globals()[name]()
    except Exception as e:
        import traceback; traceback.print_exc()
