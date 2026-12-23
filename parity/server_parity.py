"""Sends the same requests to the Python and the Rust web server, each on its own copy of one runs folder, and prints
every difference. Run:  .venv/bin/python parity/server_parity.py SOURCE_RUNS_DIR WORK_DIR [--port 18100] [--only get,bad,settings,orders,waiting]

SOURCE_RUNS_DIR is only read. Every order in it that is not finished is paused in the copies before a server starts,
and CLAUDE_CODE_BIN=/bin/false, so no agent can start. Never point it at a person's real runs folder: give it a copy.
"""
import argparse, io, json, os, shutil, signal, socket, sqlite3, subprocess, sys, time, urllib.parse, zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PY = "/home/aryan/analog-chip-factory/.venv/bin/python"
RUST = ROOT / "target/debug/factory"
NEW_KEYS = {"memory_limit_gb", "agent_memory_gb", "approaches_in_turn", "memory"}    # wanted differences
HEADERS = ("content-type", "content-disposition", "content-security-policy", "x-content-type-options", "cache-control",
           "allow", "location")

ap = argparse.ArgumentParser()
ap.add_argument("source"); ap.add_argument("work")
ap.add_argument("--port", type=int, default=18100)
ap.add_argument("--only", default="get,bad,settings,orders")
ap.add_argument("--restore", action="store_true", help="after the start, put the source's rows back (recover undoes leases)")
args = ap.parse_args()
T0 = time.time()
src, work = Path(args.source).resolve(), Path(args.work).resolve()


def make_copy(dest):
    if dest.exists():
        shutil.rmtree(dest)
    shutil.copytree(src, dest, symlinks=True, ignore=shutil.ignore_patterns("factory.lock"))
    db = sqlite3.connect(dest / "factory.sqlite")
    db.execute("update orders set status='paused' where status!='finished'")
    for (table,) in db.execute("select name from sqlite_master where type='table'").fetchall():
        for col in [r[1] for r in db.execute(f"pragma table_info({table})") if r[2] == "TEXT"]:
            db.execute(f"update {table} set {col}=replace({col},?,?) where instr({col},?)>0", (str(src), str(dest), str(src)))
    db.commit(); db.close()


def backup(a, b):
    x, y = sqlite3.connect(a), sqlite3.connect(b)
    x.backup(y); x.close(); y.close()


class Server:
    def __init__(self, name, cmd, port):
        self.name, self.port = name, port
        self.runs = work / f"runs_{name}"
        make_copy(self.runs)
        if args.restore:
            # a lease that ran out since the moment was taken would be freed, so each one is given more time
            db = sqlite3.connect(self.runs / "factory.sqlite")
            for rowid, text in db.execute("select rowid, state from task_states").fetchall():
                state = json.loads(text)
                if state.get("lease_expires"):
                    state["lease_expires"] = T0 + 800
                    db.execute("update task_states set state=? where rowid=?", (json.dumps(state), rowid))
            db.commit(); db.close()
            backup(self.runs / "factory.sqlite", self.runs / "moment.sqlite")
        env = dict(os.environ, CLAUDE_CODE_BIN="/bin/false")
        self.log = open(work / f"{name}.log", "wb")
        self.proc = subprocess.Popen([*cmd, "serve", "--port", str(port), "--runs", str(self.runs)], cwd=ROOT, env=env,
                                     stdout=self.log, stderr=subprocess.STDOUT)
        for _ in range(200):
            try:
                socket.create_connection(("127.0.0.1", port), 0.2).close()
                if args.restore:
                    self.req("GET", "/api/loops")      # answered only when the start (and its recover) is over
                    backup(self.runs / "moment.sqlite", self.runs / "factory.sqlite")
                return
            except OSError:
                time.sleep(0.1)
        raise SystemExit(f"{name} did not start")

    def raw(self, payload, timeout=60):
        s = socket.create_connection(("127.0.0.1", self.port), timeout)
        try:
            try:
                s.sendall(payload)
            except OSError:
                pass
            data = b""
            while True:
                try:
                    piece = s.recv(1 << 16)
                except (socket.timeout, ConnectionResetError):
                    break
                if not piece:
                    break
                data += piece
        finally:
            s.close()
        return parse(data)

    def req(self, method, target, body=None, headers=None):
        h = {"Host": f"127.0.0.1:{self.port}", "Connection": "close"}
        if body is not None:
            if not isinstance(body, bytes):
                body = json.dumps(body).encode()
            h["Content-Type"] = "application/json"
        for k, v in (headers or {}).items():
            h[k] = v.replace("{port}", str(self.port)) if v is not None else None
        if body is not None or method in ("POST", "PUT", "PATCH"):
            h["Content-Length"] = str(len(body or b""))
        head = f"{method} {target} HTTP/1.1\r\n" + "".join(f"{k}: {v}\r\n" for k, v in h.items() if v is not None) + "\r\n"
        return self.raw(head.encode("utf-8", "surrogateescape") + (body or b""))

    def stop(self):
        self.proc.send_signal(signal.SIGTERM)
        try:
            self.proc.wait(30)
        except subprocess.TimeoutExpired:
            self.proc.kill()
            print(f"!! {self.name} did not stop on SIGTERM")


def parse(data):
    head, _, body = data.partition(b"\r\n\r\n")
    lines = head.split(b"\r\n")
    try:
        status = int(lines[0].split()[1])
    except (IndexError, ValueError):
        return 0, {}, data
    headers = {}
    for line in lines[1:]:
        k, _, v = line.decode("latin-1").partition(":")
        headers[k.lower().strip()] = v.strip()
    if headers.get("transfer-encoding") == "chunked":
        out, rest = b"", body
        while rest:
            size, _, rest = rest.partition(b"\r\n")
            n = int(size.split(b";")[0] or b"0", 16)
            if not n:
                break
            out, rest = out + rest[:n], rest[n + 2:]
        body = out
    return status, headers, body


def normal(v, server):
    """JSON as comparable values: key order kept, int and float kept apart, new times and the copy's path replaced."""
    if isinstance(v, dict):
        return ("obj",) + tuple((k, normal(x, server)) for k, x in v.items() if k not in NEW_KEYS)
    if isinstance(v, list):
        return ("list",) + tuple(normal(x, server) for x in v)
    if isinstance(v, str):
        return v.replace(str(server.runs), "<RUNS>")
    if isinstance(v, float) and T0 - 1 < v < T0 + 100000:
        return "<now>"
    return (type(v).__name__, v)


def view(server, resp):
    status, headers, body = resp
    heads = {k: headers.get(k) for k in HEADERS}
    ctype = headers.get("content-type", "")
    if ctype.startswith("application/json"):
        try:
            return status, heads, normal(json.loads(body), server)
        except ValueError:
            pass
    if ctype == "application/zip" and body[:4] == b"PK\x03\x04":
        z = zipfile.ZipFile(io.BytesIO(body))
        return status, heads, sorted((i.filename, z.read(i)) for i in z.infolist())
    return status, heads, body.replace(str(server.runs).encode(), b"<RUNS>")


COUNT = [0]
DIFFS = {}


def note(kind, label, text):
    DIFFS.setdefault(kind, []).append((label, text))


def first_difference(a, b, path=""):
    if type(a) is type(b) and isinstance(a, tuple) and a[:1] == b[:1] and a[:1] in (("obj",), ("list",)):
        if a[0] == "obj" and [k for k, _ in a[1:]] != [k for k, _ in b[1:]]:
            return f"{path}: keys {[k for k, _ in a[1:]]} / {[k for k, _ in b[1:]]}"
        if len(a) != len(b):
            return f"{path}: {len(a) - 1} items / {len(b) - 1} items: {str(a)[:200]} / {str(b)[:200]}"
        for i, (x, y) in enumerate(zip(a[1:], b[1:])):
            if x != y:
                return first_difference(x[1], y[1], f"{path}.{x[0]}") if a[0] == "obj" else first_difference(x, y, f"{path}[{i}]")
    return f"{path}: {str(a)[:300]!s}  <>  {str(b)[:300]!s}"


def both(method, target, body=None, headers=None, label=None, show_body=True):
    COUNT[0] += 1
    a = view(PYS, PYS.req(method, target, body, headers))
    b = view(RSS, RSS.req(method, target, body, headers))
    label = label or f"{method} {target} {'' if body is None else str(body)[:120]} {headers or ''}"
    if a[0] != b[0]:
        note("status", label, f"{a[0]} {str(a[2])[:200]}  <>  {b[0]} {str(b[2])[:200]}")
    else:
        if a[2] != b[2] and show_body:
            note(f"body {a[0]}", label, first_difference(a[2], b[2]))
        for k in HEADERS:
            if a[1][k] != b[1][k]:
                note(f"header {k}", label, f"{a[1][k]}  <>  {b[1][k]}")
    return a, b


def plain(server, target):
    return json.loads(server.req("GET", target)[2])


def q(text):
    return urllib.parse.quote(text, safe="")


PAGES = None


def get_walk():
    for t in ([] if args.restore else ["/", "/live/graph.html", "/blueprint/", "/api/health", "/api/blueprint", "/api/settings", "/api/orders",
              "/api/preflight", "/api/preflight?order=", "/api/loops", "/api/memory", "/favicon.ico", "/docs", "/openapi.json",
              "/redoc", "/blueprint", "/web", "/web/", "/blueprint-src/", "/api", "/api/", "/api/orders/", "/api/settings/",
              "/live/graph.html/"]):
        both("GET", t)
    if args.restore:
        for t in ["/api/orders", "/api/settings", "/api/loops", "/api/preflight"]:
            both("GET", t)
    for base, mount in (() if args.restore else ((ROOT / "web", "/web/"), (ROOT / "parallel/src", "/blueprint-src/"))):
        for p in sorted(base.rglob("*")):
            rel = p.relative_to(base).as_posix()
            both("GET", mount + urllib.parse.quote(rel))
    db = sqlite3.connect(PYS.runs / "factory.sqlite")
    orders = [r[0] for r in db.execute("select id from orders order by id")]
    for oid in orders:
        base = f"/api/orders/{oid}"
        for t in ["", "/spec", "/snapshot", "/tasks", "/rungs", "/council", "/bundle"]:
            both("GET", base + t)
        both("GET", f"/api/preflight?order={oid}")
        for after in ["0", "5", "200", "999999"] if args.restore else ["0", "5", "200", "999999", "-1", "-999999999999999999999999", "99999999999999999999999", "abc", "",
                      "1.5", "1.0", "1e3", "%2B5", "%205%20", "1_000", "0x10", "%D9%A5", "007", "-0", "true", "5&after=7"]:
            both("GET", f"{base}/snapshot?after={after}")
        tasks = [t["def"]["id"] for t in plain(PYS, base + "/tasks")]
        for tid in tasks:
            both("GET", f"{base}/tasks/{q(tid)}")
            both("GET", f"{base}/covers/{q(tid)}")
        for page in [r[0] for r in db.execute("select distinct page from entries where order_id=?", (oid,))] + ["nope"]:
            for query in ["", "?versions=1", "?prefix=trace"] if args.restore else ["", "?versions=1", "?versions=0", "?versions=-1", "?versions=true", "?versions=false", "?versions=yes",
                          "?versions=", "?versions=abc", "?versions=2.0", "?prefix=", "?prefix=trace", "?prefix=%25",
                          "?prefix=_", "?prefix=trace-ops%2F&versions=1", "?prefix=TRACE", "?prefix=%E2%9C%93", "?prefix=a+b"]:
                both("GET", f"{base}/pages/{page}{query}")
        for page, key in db.execute("select distinct page, key from entries where order_id=?", (oid,)).fetchall():
            both("GET", f"{base}/pages/{page}/history?key={q(key)}")
        both("GET", f"{base}/pages/results/history")
        ids = [r[0] for r in db.execute("select id from attempts where order_id=?", (oid,))]
        for aid in ids:
            both("GET", f"{base}/attempts/{aid}/transcript")
        for aid in [] if args.restore else ids[:8] + ids[-8:]:
            for tail in ["1", "2", "0", "-5", "100000", "100001", "99999999999999999999999", "abc", "", "1.0", "%2B3", "1_0"]:
                both("GET", f"{base}/attempts/{aid}/transcript?tail={tail}")
        pages = PYS.runs / oid / "pages"
        files = sorted(p for p in pages.rglob("*") if p.is_file() or p.is_symlink())
        for p in files[:400]:
            rel = p.relative_to(pages).as_posix()
            both("GET", f"{base}/files/{urllib.parse.quote(rel)}", show_body=True)
    return orders


ODD_FILES = {"a.html": b"<script>1</script>", "B.SVG": b"<svg/>", "c.js": b"x", "d.mjs": b"x", "e.htm": b"x", "f.xhtml": b"x",
             "g.xml": b"<a/>", "h.json": b"{}", "i.md": b"# x", "j.txt": "é ✓".encode(), "k": b"no suffix", "l.bin": b"\0\1",
             "m.py": b"x=1", "n.gds": b"\0", "o.sp": b"*", "p.csv": b"a,b", "q.png": b"\x89PNG", "r.tar.gz": b"z", "s.log": b"l",
             "t.yaml": b"a: 1", "u.toml": b"a=1", "v.v": b"module", "w.pdf": b"%PDF", "sp ace ü.txt": b"u", 'quo"te.html': b"x",
             "semi;colon.svg": b"x", "sl (1).js": b"x", ".hidden": b"h", ".html": b"x", "x.": b"dot", "per%cent.txt": b"p",
             "hash#.txt": b"h", "what?.txt": b"w", "empty.txt": b"", "UP.TXT": b"x", "y.css": b"a{}", "z.jsonl": b"{}",
             "a.c": b"c", "a.h": b"c", "a.sh": b"c", "a.jpg": b"j", "a.webp": b"w", "a.mp4": b"m", "a.woff2": b"w", "a.wasm": b"w",
             "a.ipynb": b"{}", "a.rst": b"x", "a.tex": b"x", "a.lef": b"x", "a.gif": b"g", "a.ico": b"i", "a.zip": b"z",
             "a.gz": b"z", "a.tar": b"z", "a.npz": b"z", "a.npy": b"z", "a.jsonld": b"z", "a.map": b"z", "a.tsv": b"z"}


def odd_files(oid):
    for server in (PYS, RSS):
        folder = server.runs / oid / "pages" / "odd"
        folder.mkdir(parents=True, exist_ok=True)
        for name, data in ODD_FILES.items():
            (folder / name).write_bytes(data)
        outside = server.runs / "outside.txt"
        outside.write_text("secret")
        for link, to in [("out_link", outside), ("out_dir", server.runs), ("in_link", folder / "j.txt"), ("loop", "loop"),
                         ("root_link", ".."), ("dangling", "nowhere"), ("html_as_txt.txt", "a.html"), ("txt_as_html.html", "j.txt")]:
            os.symlink(to, folder / link)
        os.mkfifo(folder / "fifo")
    base = f"/api/orders/{oid}/files/"
    for name in list(ODD_FILES) + ["out_link", "out_dir/outside.txt", "in_link", "loop", "root_link", "dangling", "fifo",
                                   "html_as_txt.txt", "txt_as_html.html", "../a.html", "a.html/", "a.html/x", "./j.txt"]:
        both("GET", base + "odd/" + urllib.parse.quote(name))
        both("HEAD", base + "odd/" + urllib.parse.quote(name))
    for t in ["", "odd", "odd/", ".", "..", "../", "%2e%2e/%2e%2e/factory.sqlite", "odd/%2e%2e/j.txt", "odd%2Fj.txt",
              "odd/..%2f..%2f..%2ffactory.sqlite", "%2Fetc%2Fpasswd", "/etc/passwd", "odd//j.txt", "odd/%00", "odd/%ff",
              "odd/j.txt%00", "a" * 300, "a/" * 3000, "odd/j.txt?x=1", "odd/j.txt#x", "../../outside.txt", "odd\\j.txt",
              "C:/x", "~/x", "odd/j.txt/.."]:
        both("GET", base + t)
    for h in [{"Range": "bytes=0-2"}, {"If-None-Match": "*"}, {"If-Modified-Since": "Wed, 21 Oct 2099 07:28:00 GMT"}]:
        both("GET", base + "odd/j.txt", headers=h)
        both("GET", "/web/index.html", headers=h)


BAD_BODIES = [None, b"", b" ", b"null", b"[]", b"[1]", b'"x"', b"1", b"true", b"{", b"{}x", b"{'a':1}", b"NaN", b'{"a":NaN}',
              b'{"a":Infinity}', b"\xff\xfe", b"\xef\xbb\xbf{}", b"{}", b'{"a":1,"a":2}', b'{"a":"\\ud800"}',
              b'{"a":1' + b"0" * 5000 + b"}", b"[" * 100000, b'{"a":' * 5000 + b"1" + b"}" * 5000]


def bad(orders):
    finished, paused = "order-1", orders[1]
    for oid in ["order-0", "order-999", "ORDER-1", "order-1 ", "..", ".", "%2e%2e", "a%2Fb", "%00", "%ff", "é", "a" * 4000,
                "order-1;x", "order-1%3F", "*", "%25"]:
        e = q(oid) if "%" not in oid else oid
        for t in ["", "/spec", "/snapshot", "/tasks", "/tasks/trace-ops", "/pages/results", "/files/a", "/council", "/rungs",
                  "/bundle", "/covers/trace-ops", "/attempts/1/transcript", "/pages/results/history"]:
            both("GET", f"/api/orders/{e}{t}")
        for t in ["/start", "/pause", "/resume", "/retry"]:
            if not oid.startswith("order-1"):
                both("POST", f"/api/orders/{e}{t}")
        both("POST", f"/api/orders/{e}/sign/trace-ops", {"signer": "a"})
        both("POST", f"/api/orders/{e}/foundry", {"accepted": True})
        both("PUT", f"/api/orders/{e}/form", {})
        both("PUT", f"/api/orders/{e}/settings", {})
        both("GET", f"/api/preflight?order={e}")
    for tid in ["nope", "..", "%00", "TRACE-OPS", "trace-ops%20", "a%2Fb", "é"]:
        for t in ["/tasks/", "/covers/"]:
            both("GET", f"/api/orders/{finished}{t}{tid if '%' in tid else q(tid)}")
        both("POST", f"/api/orders/{finished}/sign/{tid if '%' in tid else q(tid)}", {"signer": "a"})
    for aid in ["0", "-1", "999999", "99999999999999999999999", "abc", "1.5", "1.0", "%2B1", "%201", "1_0", "007", "", "1e1"]:
        for tail in ["", "?tail=x"]:
            both("GET", f"/api/orders/{finished}/attempts/{aid}/transcript{tail}")
    both("GET", f"/api/orders/{paused}/attempts/1/transcript")           # another order's try
    for page in ["", "Results", "nope", "%00", "results%20", ".."]:
        both("GET", f"/api/orders/{finished}/pages/{page}")
        both("GET", f"/api/orders/{finished}/pages/{page}/history?key=x")
        both("GET", f"/api/orders/nope/pages/{page}?versions=x")
    routes = ["/api/health", "/api/blueprint", "/api/settings", "/api/settings/preset/dryrun", "/api/orders",
              f"/api/orders/{finished}", f"/api/orders/{finished}/form", f"/api/orders/{finished}/settings",
              f"/api/orders/{finished}/retry", f"/api/orders/{finished}/start", f"/api/orders/{finished}/pause",
              f"/api/orders/{finished}/snapshot", f"/api/orders/{finished}/bundle", f"/api/orders/{finished}/files/x",
              f"/api/orders/{finished}/sign/trace-ops", f"/api/orders/{finished}/foundry", "/api/loops", "/api/preflight",
              "/", "/web/index.html", "/blueprint/", "/live/graph.html", "/nothing", f"/api/orders/{finished}/nothing",
              f"/api/orders/{finished}/pages/results", f"/api/orders/{finished}/attempts/1/transcript"]
    real = {("GET", "/api/settings"), ("PUT", "/api/settings"), ("POST", "/api/settings/preset/dryrun"), ("GET", "/api/orders"),
            ("POST", "/api/orders"), ("PUT", f"/api/orders/{finished}/form"), ("PUT", f"/api/orders/{finished}/settings"),
            ("POST", f"/api/orders/{finished}/retry"), ("POST", f"/api/orders/{finished}/start"),
            ("POST", f"/api/orders/{finished}/pause"), ("POST", f"/api/orders/{finished}/sign/trace-ops"),
            ("POST", f"/api/orders/{finished}/foundry")}
    for t in routes:
        for m in ["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE", "OPTIONS", "TRACE", "BREW"]:
            if (m, t) not in real and not (m == "GET"):
                both(m, t)
    targets = [("POST", "/api/orders"), ("PUT", f"/api/orders/{paused}/form"), ("PUT", f"/api/orders/{paused}/settings"),
               ("PUT", "/api/settings"), ("POST", f"/api/orders/{paused}/sign/define-evals"),
               ("POST", f"/api/orders/{paused}/foundry"), ("POST", f"/api/orders/nope/foundry")]
    for m, t in targets:
        for body in BAD_BODIES:
            if body in (b"{}", b'{"a":1,"a":2}', b'{"a":"\\ud800"}', b"\xef\xbb\xbf{}") and t == "/api/orders":
                continue        # would place an order
            if body is not None and b"0" * 5000 in body and t == "/api/orders":
                continue
            if body is not None and body.startswith(b'{"a":') and t == "/api/orders":
                continue
            both(m, t, body)
        for ctype in ["text/plain", "application/x-www-form-urlencoded", "multipart/form-data; boundary=x", "", None,
                      "application/json; charset=latin-1", "application/problem+json", "APPLICATION/JSON"]:
            both(m, t, b"[1]", {"Content-Type": ctype})
            if t != "/api/orders":
                both(m, t, b"{}", {"Content-Type": ctype})
        both(m, t, b'{"x":"' + b"a" * 3_000_000 + b'"}' if t != "/api/orders" else b"[" + b" " * 3_000_000,
             label=f"{m} {t} 3MB body")
    for form in [{"preset": "nope"}, {"preset": 1}, {"preset": None, "name": 3}, {"preset": ["x"]}, {"preset": {}},
                 {"preset": "pilot", "targets": 5}, {"preset": "pilot", "budget_usd": "x"}, {"preset": "pilot", "budget_usd": -1},
                 {"preset": "pilot", "budget_usd": 1e400}, {"preset": "pilot", "process_candidates": "x"},
                 {"preset": "pilot", "targets": {"tokens_per_s": "fast"}}, {"preset": "pilot", "nonsense": 1},
                 {"preset": "pilot", "model": 5}, {"preset": "pilot", "model": {"id": ""}}]:
        both("PUT", f"/api/orders/{paused}/form", form)
    for who in [{}, {"signer": ""}, {"signer": "  "}, {"signer": 0}, {"signer": False}, {"signer": []}, {"signer": "\u00a0\u2028"},
                {"signer": "\x1c"}, {"signer": 5}, {"signer": 5.0}, {"signer": True}, {"signer": ["a", 1.0, None, True]},
                {"signer": {"a": "b'"}}, {"signer": "a", "covers": 1}, {"signer": "a", "covers": []},
                {"signer": "a", "covers": {"x": -1}}, {"signer": "a", "covers": {"x": 1.0}}, {"signer": "a", "covers": {"x": True}},
                {"signer": "a", "covers": {"x": "1"}}, {"signer": "a", "covers": {"x": 10**30}}, {"signer": "a", "decisions": 1},
                {"signer": "a", "decisions": {"x": None}}, {"signer": "a", "covers": {}, "decisions": {}},
                {"signer": "a", "covers": None, "note": 5}]:
        for tid in ["trace-ops", "define-evals"]:
            both("POST", f"/api/orders/{paused}/sign/{tid}", who)
    for body in [{}, {"accepted": 1}, {"accepted": "true"}, {"accepted": None}, {"accepted": True}, {"accepted": False, "report": 4},
                 {"accepted": True, "checksums": 1}, {"accepted": True, "checksums": ""}, {"accepted": True, "none_shown": 1},
                 {"accepted": True, "none_shown": None}]:
        both("POST", f"/api/orders/{paused}/foundry", body)
        both("POST", f"/api/orders/{finished}/foundry", body)


WRONG = [None, True, False, 0, 1, -1, 2, 32, 33, 0.0, 0.5, 1.5, -0.5, 1e308, 10**30, "", "x", "5", " 5 ", "1_0", "1e3", "nan",
         "inf", "-1", "0.0", [], [1], {}, {"type": "x"}]


def settings_walk(orders):
    both("POST", "/api/settings/preset/dryrun")
    now = json.loads(PYS.req("GET", "/api/settings")[2])
    for key in list(now) + ["memory_limit_gb", "agent_memory_gb", "approaches_in_turn", "unknown"]:
        for value in WRONG:
            a, b = both("PUT", "/api/settings", {key: value}, label=f"PUT /api/settings {key}={value!r}")
            if 200 in (a[0], b[0]):
                both("GET", "/api/settings", label=f"GET after {key}={value!r}")
                both("POST", "/api/settings/preset/dryrun")
    for field in ["maker", "checker"]:
        for value in [{"type": "dryrun"}, {"type": "command", "command": "x"}, {"type": "dryrun", "extra": 1},
                      {"type": "claude-code", "model": 5}, {"type": 5}, {"type": True}, {"type": None}, {"type": ["a"]},
                      {"type": "dryrun", "family": None}, {"type": "dryrun", "timeout_s": "x"}]:
            both("PUT", "/api/settings", {field: value}, label=f"PUT {field}={value}")
            both("POST", "/api/settings/preset/dryrun")
    for value in [[{"type": "dryrun"}], [{"type": "dryrun"}, 1], [{"type": "dryrun", "family": "a"}, {"type": "dryrun", "family": "b"}],
                  [{}], "ab"]:
        both("PUT", "/api/settings", {"council": value}, label=f"PUT council={value}")
        both("POST", "/api/settings/preset/dryrun")
    both("PUT", f"/api/orders/{orders[1]}/settings", {"pool_size": 3, "cap_usd": "2", "nonsense": 1})
    both("GET", f"/api/orders/{orders[1]}")
    both("PUT", f"/api/orders/{orders[0]}/settings", {"pool_size": 3})
    for mode in ["nope", "DRYRUN", "%00", "a%2Fb", "live", "dryrun"]:
        both("POST", f"/api/settings/preset/{mode}")
    both("GET", "/api/settings")
    both("GET", "/api/preflight")
    both("POST", "/api/settings/preset/dryrun")


def wait_for(oid, what, seconds=300):
    """Waits on both servers until `what(snapshot)` holds."""
    out = []
    for server in (PYS, RSS):
        end = time.time() + seconds
        while True:
            snap = plain(server, f"/api/orders/{oid}/snapshot?after=999999999")
            if what(snap):
                out.append(snap)
                break
            if time.time() > end:
                note("wait", f"{server.name} {oid}", json.dumps({k: snap.get(k) for k in ("counts", "waiting", "hold")}))
                out.append(snap)
                break
            time.sleep(0.5)
    return out


def orders_walk(orders):
    both("POST", "/api/settings/preset/dryrun")
    a, _ = both("POST", "/api/orders", {"preset": "pilot", "name": "Parity one ✓"})
    oid = dict(a[2][1:])["id"]
    both("POST", f"/api/orders/{oid}/pause")
    both("POST", f"/api/orders/{oid}/pause")
    time.sleep(2)
    both("GET", "/api/orders", show_body=False)
    both("PUT", f"/api/orders/{oid}/form", {"preset": "pilot", "name": "Parity one ✓", "budget_usd": 5000}, show_body=True)
    both("POST", f"/api/orders/{oid}/retry")
    both("POST", f"/api/orders/{oid}/resume")
    both("POST", f"/api/orders/{oid}/start")
    snaps = wait_for(oid, lambda s: s["waiting"] or s["finished"])
    for round_ in range(8):
        waiting = [w for w in snaps[0]["waiting"]]
        if not waiting:
            break
        w = waiting[0]
        print("  waiting:", w.get("kind"), w.get("task"), "/", [x.get("task") for x in snaps[1]["waiting"]])
        if w.get("kind") == "sign":
            both("GET", f"/api/orders/{oid}/covers/{w['task']}", show_body=True)
            both("POST", f"/api/orders/{oid}/sign/{w['task']}", {"signer": "a", "covers": {"trace-ops": 99}})
            both("POST", f"/api/orders/{oid}/sign/{w['task']}", {"signer": " Ada ✓ ", "note": "ok"})
            both("POST", f"/api/orders/{oid}/sign/{w['task']}", {"signer": "a"})
        else:
            both("GET", f"/api/orders/{oid}/bundle")
            both("POST", f"/api/orders/{oid}/foundry", {"accepted": True, "report": "fine", "none_shown": True})
        done = w["task"]
        snaps = wait_for(oid, lambda s: s["finished"] or any(x["task"] != done for x in s["waiting"]))
    wait_for(oid, lambda s: s["finished"])
    both("GET", f"/api/orders/{oid}/bundle", show_body=False)
    for server in (PYS, RSS):
        print(" ", server.name, plain(server, f"/api/orders/{oid}")["counts"], plain(server, f"/api/orders/{oid}")["status"])
    both("POST", f"/api/orders/{oid}/pause")
    both("POST", f"/api/orders/{oid}/start")
    both("GET", "/api/loops", show_body=False)


def waiting_walk(orders):
    """For a folder made by make_waiting.py: the order waits for a signature or for the foundry."""
    oid = orders[0]
    base = f"/api/orders/{oid}"
    both("GET", base)
    both("GET", base + "/snapshot?after=999999999")
    both("GET", base + "/bundle")
    for w in plain(PYS, base + "/snapshot?after=999999999")["waiting"]:
        print("  waiting:", w["kind"], w["task"])
        if w["kind"] == "sign":
            covers, _ = both("GET", f"{base}/covers/{w['task']}")
            seen = {r["task"]: r["version"] for r in plain(PYS, f"{base}/covers/{w['task']}")}
            old = dict(seen, **{next(iter(seen)): 999}) if seen else {"x": 1}
            for body in [{}, {"signer": "a", "covers": old}, {"signer": "a", "covers": {}},
                         {"signer": "a", "decisions": {"x": 9}}, {"signer": " Ada ✓ ", "note": "ok — „yes“", "covers": seen},
                         {"signer": "again"}]:
                both("POST", f"{base}/sign/{w['task']}", body)
        else:
            sums = {"accepted": True, "checksums": "0" * 64}
            for body in [sums, {"accepted": True}, {"accepted": True, "checksums": "xyz"},
                         {"accepted": True, "none_shown": True, "report": 7}, {"accepted": True, "none_shown": True}]:
                both("POST", base + "/foundry", body)
    both("GET", base)
    both("GET", base + "/tasks")
    both("GET", base + "/pages/orders")
    both("GET", base + "/bundle")
    both("GET", base + "/snapshot?after=0")


work.mkdir(parents=True, exist_ok=True)
PYS = Server("py", [PY, "-m", "factory"], args.port)
RSS = Server("rs", [str(RUST)], args.port + 1)
try:
    only = args.only.split(",")
    orders = [o["id"] for o in plain(PYS, "/api/orders")]
    orders.sort()
    if args.restore:
        for server in (PYS, RSS):
            c = plain(server, f"/api/orders/{orders[0]}/snapshot?after=999999999")["counts"]
            print(" ", server.name, "sees", c, flush=True)
    if "get" in only:
        get_walk(); print("get walk done", COUNT[0], flush=True)
        if not args.restore:
            odd_files(orders[0]); print("odd files done", COUNT[0], flush=True)
    if "bad" in only:
        bad(orders); print("refusals done", COUNT[0], flush=True)
    if "settings" in only:
        settings_walk(orders); print("settings done", COUNT[0], flush=True)
    if "waiting" in only:
        waiting_walk(orders)
    if "orders" in only:
        orders_walk(orders); print("orders done", COUNT[0], flush=True)
finally:
    PYS.stop(); RSS.stop()
    print(f"{COUNT[0]} requests compared, {sum(map(len, DIFFS.values()))} differences")
    with open(work / "diffs.txt", "w", errors="replace") as out:
        for kind, rows in DIFFS.items():
            out.write(f"\n===== {kind}: {len(rows)}\n")
            for label, text in rows:
                out.write(f"- {label[:300]}\n    {text[:700]}\n")
