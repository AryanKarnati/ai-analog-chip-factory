# Analog Chip Factory — build design

This is the build plan for the software that **runs** the factory the blueprint website describes
(`parallel/index.html`, source of truth `parallel/src/make_data.py` → `parallel/src/data.json`).
Every rule below traces to the blueprint. When this file and the blueprint disagree, the blueprint wins: say so in your report.

Shared types live in `core/src/contracts.rs`. Import them; never redefine them; never edit that file
(report a needed change instead). File names in this document are relative to `crates/` (`engine/src/core.rs` is
`crates/engine/src/core.rs`); §2 lists them all. This is the rulebook; DESIGN-RUST.md says what the Rust program changed.

---------------------------------------------------------------------------------------------------

## 1. What the blueprint asks for, and where it lives in code

| Blueprint idea | What the software does | Module |
|---|---|---|
| 65 tasks, needs (locks) and uses (dashed, "start on a guess") | Loaded from `data.json`; per-order copy; dynamic lab tasks added at run time | `core/src/blueprint.rs`, `engine/src/` |
| Statuses: blocked, ready, active, done, needs a person | Derived exactly as §4.1 | `engine/src/core.rs` |
| Ready list "ranked by how long a chain still hangs on it" | Same order as `graph.js` RANK (§4.2) | `core/src/blueprint.rs` (`Graph`) |
| Pool of 10 maker loops, leases that run out | Worker threads, leases with TTL + heartbeat, expiry → back to ready | `app/src/loops.rs`, `engine/src/leases.rs` |
| Task loop: claim → read → write the test → make → test → post → unlock | One task run = §5 | `app/src/taskloop/` |
| P1 one task, one loop; test inside the loop | A task posts only after its own test passes | `app/src/taskloop/` |
| P4 pages are the only wires | Six pages = versioned entries in SQLite; tasks read inputs from pages, never from each other | `core/src/store.rs`, `engine/src/` |
| P5 the maker never holds the ruler | Checker (another backend/family) writes the test first, with a hidden part the maker never sees; ruler tools are checksum-locked | `app/src/taskloop/`, `agents/src/testrun.rs`, `core/src/tools.rs` |
| P6 when a number moves, what stands on it reruns | Provenance per post; version bumps mark dependents stale | `engine/src/post.rs`, `engine/src/core.rs` |
| P7 a number decides, then the council | `decision_needed` in a maker answer, and spend caps, go to the council | `agents/src/council.rs`, `engine/src/council.rs` |
| P8 two signatures | Only sign-access and sign-tapeout (kind `person`) wait for a person; the order form is the person's first act | `engine/src/people.rs`, dashboard |
| Journal branch | A failed try writes the case that broke it; the case becomes a test; retry with a fresh context | `engine/src/council.rs` (`fail_try`), `app/src/taskloop/` |
| Council branch (spend cap) | more budget / another approach / the fallback / park the order | `agents/src/council.rs`, `engine/src/council.rs` |
| Request branch | A missing block/tool/answer/test becomes a dynamic **lab** task; never goes to a person | `engine/src/requests.rs` |
| Stale branch | An input moved → back on the ready list | `engine/src/post.rs` |
| Rungs R G M S L | Every number carries a rung; library entries carry the rung proven | `engine/src/post.rs` |
| Outside: the foundry | `foundry-accept` uploads the signed bundle to a foundry adapter; rejection reopens `finish-gdsii` with the report as a new test | `agents/src/foundry.rs`, `app/src/taskloop/outside.rs` |
| Finish line | When every task is done, the order is finished and the log says `meta.finished` | `engine/src/core.rs` |

Out of scope (the blueprint's own scope): fabrication and anything after the foundry accepts the files.

---------------------------------------------------------------------------------------------------

## 2. Repository layout

A Rust file is named from `crates/` on in this document: `engine/src/core.rs` is `crates/engine/src/core.rs`.

```
DESIGN.md, DESIGN-RUST.md, README.md   the documents
run.sh, test.sh, Cargo.toml            the one command, the test runner, the Rust workspace
parallel/                    the blueprint website (source of truth). Only the graph.js live-mode patch (§9.3) may touch it.
crates/
  core/    shared types (contracts.rs), the database (store.rs), the blueprint and its graph (blueprint.rs),
           the tool registry (tools.rs), presets (presets.rs), Python-compatible text and numbers (py.rs, pyrandom.rs)
  guard/   the memory guard: its own place (place.rs), limits per job (groups.rs), queue.rs, watch.rs, crash.rs
  agents/  this computer (machine.rs), backends (backends/), prompts (prompts/), council.rs, foundry.rs, testrun.rs
  engine/  the work graph: core.rs (statuses), leases.rs, post.rs, inputs.rs, council.rs, requests.rs, people.rs,
           orders.rs, view.rs, rulers.rs, stash.rs
  app/     the task loop (taskloop/), the loops (loops.rs), the web server (server/), the command line (cli/)
assets/      Python that agents and tests run: made.py, check_text.py, the built-in tools (tools/), their tests (tests/),
             the ngspice launcher (bin/)
web/         the dashboard (static HTML, CSS and JS, no build step)
runs/        (git-ignored) factory.sqlite and every order's folders
```

Rust (edition 2024); the libraries are listed in `Cargo.toml`. Python 3 runs the agents' tests and tools in `assets/`.
No other dependency without the orchestrator.

---------------------------------------------------------------------------------------------------

## 3. Data: the six pages and the database

### 3.1 Pages (blueprint `pages`)

Every page item is an `Entry` (core/src/contracts.rs): `(order_id, page, key, version)` is unique. A write whose value
equals the latest version's value, rung and unit (canonical JSON with sorted keys, as the Python factory wrote it;
`core/src/py.rs`) does **not**
create a new version; the same number re-proven at a higher rung **does** (the rung is part of what is on the page).
`latest()` and `history()` leave hidden entries out, like `entries()`; only the task loop asks for them
(`latest_with_hidden`, `history(..., true)`, `Find.include_hidden`). Keys:

| Page | Keys | Written by | Rule enforced |
|---|---|---|---|
| orders | `order/form` (the person's order form); `<task>/<number name>`; `<task>/artifacts`; `<task>/signature`; `<task>/summary` | that task only (or person/factory) | A task writes only keys under its own id, and only to pages in its `writes` list |
| tests | `<task>/open`, `<task>/hidden` (hidden=True), `<task>/case/<n>`; plus numbers a task posts with `page:"tests"` | checker (open/hidden), engine (cases) | Makers never receive hidden entries; the API redacts them |
| library | `<block name>` → `{description, files: [{name, path, sha256, bytes}], task, rung}` | a task that passes its test and lists `library` offers | The rung is the posting task's rung, never higher |
| requests | `Q-<nn>` → `{kind, title, detail, from_task, status, lab_task}` | engine (from a maker's `requests`) | Each becomes a lab task; none goes to a person |
| journal | `<task>/<sha1(text)[:10]>` → `{text, kind, count, try}` | engine | Same text → same key: duplicates merge (count += 1) |
| tools | `<tool name>` → `{description, ruler, builders, status, path, sha256}` | factory (seed), tasks allowed by §7.2 | A ruler changes only through its builders or a council vote |

### 3.2 SQLite (core/src/store.rs) — file `runs/factory.sqlite`

Tables (all JSON columns are TEXT holding JSON):

```
orders(id TEXT PRIMARY KEY, name TEXT, status TEXT, form JSON, settings JSON, created_at REAL, finished_at REAL, note TEXT)
order_tasks(order_id TEXT, task_id TEXT, seq INTEGER, def JSON, dynamic INTEGER, PRIMARY KEY(order_id, task_id))
task_states(order_id TEXT, task_id TEXT, state JSON, PRIMARY KEY(order_id, task_id))
entries(id INTEGER PRIMARY KEY, order_id, page, key, version INTEGER, value JSON, author, rung, unit, attempt_id INTEGER,
        inputs JSON, hidden INTEGER, created_at REAL, UNIQUE(order_id, page, key, version))
attempts(id INTEGER PRIMARY KEY, order_id, task_id, try_n INTEGER, approach INTEGER, role, workdir, started_at REAL,
         ended_at REAL, outcome, cost_usd REAL, summary)
events(id INTEGER PRIMARY KEY, order_id, ts REAL, kind, task_id, loop, message, data JSON)
council(id INTEGER PRIMARY KEY, order_id, task_id, created_at REAL, record JSON)
settings(id INTEGER PRIMARY KEY CHECK (id = 1), data JSON)
```

`Store::open(path)` opens the file in WAL mode (`journal_mode=WAL`) and guards every call with one reentrant lock.
`Store::memory()` does the same in memory, for tests. API (every method returns `Result`; the types are in `core/src/contracts.rs`):

```
create_order(order_id, name, &form, &settings, &tasks)
get_order(order_id) -> Option<OrderRow>       # id, name, status, form, settings, created_at, finished_at, note
list_orders() -> Vec<OrderRow>                # newest first
update_order(order_id, OrderUpdate { status, settings, finished_at, note, name, form })
next_order_number() -> i64                    # 1 + number of orders
order_tasks(order_id) -> Vec<TaskDef>         # in seq order (static first, then dynamic in creation order)
add_order_task(order_id, &task) ; update_order_task(order_id, &task)
get_state(order_id, task_id) -> TaskState ; list_states(order_id) ; save_state(&state)   # save_state sets updated_at
put_entry(order_id, page, key, &value, Put { author, rung, unit, attempt_id, inputs, hidden }) -> (Entry, bool)
                                              # (latest entry, true if a new version was written)
latest(order_id, page, key) ; latest_with_hidden(order_id, page, key) ; history(order_id, page, key, include_hidden)
entries(order_id, page, Find { prefix, author, include_hidden, all_versions }) -> Vec<Entry>
canaries(order_id) -> Vec<String>
start_attempt(&attempt) -> i64 ; finish_attempt(attempt_id, outcome, cost_usd, summary)
attempts(order_id, task_id: Option) ; get_attempt(attempt_id)
add_event(&event) -> i64 ; events(order_id, after_id, limit, newest) ; last_event_id(order_id)
add_council(order_id, task_id, &record) -> i64 ; council(order_id, task_id: Option) -> Vec<Value>
get_settings() -> Option<Value> ; put_settings(&value)
transaction(|| { ... })                       # BEGIN IMMEDIATE / COMMIT / ROLLBACK under the lock; nesting-safe (a SAVEPOINT)
```

---------------------------------------------------------------------------------------------------

## 4. The work graph (engine/src/)

`Engine::new(store, blueprint, runs_dir, settings, tools)` (engine/src/lib.rs). Every public method takes the store's
lock, which the engine shares (DESIGN-RUST.md §2), so loops, the supervisor and the server can call it from threads. Long work (agents,
tests) never runs inside the lock.

### 4.1 Status rule (the only place a status is decided) — `derive` (engine/src/core.rs)

```
posted(t)        = state(t).result_version >= 1
needs_on_pages   = all(posted(n) for n in def.needs)
holds_still      = every task in graph.before(t) is posted, not stale and not active      (§5.5 T)
if state.status == ACTIVE (lease held):  stays ACTIVE
kind person:   DONE if posted and not stale, else PERSON if holds_still, else BLOCKED
kind outside:  BLOCKED unless holds_still, else DONE if posted and not stale, else READY
others:        DONE if posted and not stale, else READY if posted or needs_on_pages, else BLOCKED
```

`refresh(order_id)` applies `derive` to every task, expires leases (`lease_expires < now` and lease is a loop) and
checks the finish line. It logs only transitions: blocked→ready `"{id} is ready: everything it needs is on the pages."`,
→person `"{id} is waiting for a person."`. These sentences are the blueprint's (graph.js); reuse them verbatim.

A task whose need is rerunning still has that need's last result on the pages, so its lock stays open. The two
exceptions are a signature and the foundry step (§5.5 T).

**Finish line:** every task posted, not stale, not active → order `finished`, `finished_at` set, event kind
`finish` with message `blueprint.raw["meta"]["finished"]`.

### 4.2 Ranking (`Graph` in core/src/blueprint.rs)

`Graph::new(tasks, stage_order, extra_uses)` computes, exactly like
`graph.js`:
- `feeds[x]` = tasks that **need** x; `used_by[x]` = tasks that **use** x (static uses + extra_uses).
- `step[x]` = 1 + max(step of its needs) (1 if none). For the static blueprint this must equal `data_derived.json["step"]`.
- `remaining[x]` = max over f in feeds[x] of 1 + remaining[f] (0 if none).
- `rank` = ids sorted by (−remaining, stage index, step, id).
- `critical` = ids with step + remaining == max step.
`ready_list(order_id)` (engine/src/core.rs) = READY tasks in `rank` order.

### 4.3 Claim, heartbeat, release, expiry

- `claim(order_id, loop_id) -> Result<Option<String>>`: order must be `running`. `refresh` first. Take the first READY task in rank
  order whose kind is `make`, `lab` or `outside` (never `person`). A task that needs a task which is itself READY (it was sent
  back or went stale) lets that one go first, and a rerun (`result_version` ≥ 1) also does so for the tasks it only uses; when all such tasks are ACTIVE, the next READY task in rank order is taken;
  when nothing else is READY, the first one runs after all, so no loop waits idle. A first run does not wait for what it only uses. Set ACTIVE, `lease=loop_id`,
  `lease_expires=now+ttl`, `step=CLAIM`, `progress=0.0`, `restart=False`. If `run_open` is False this is a new run:
  `tries=1`, `run_open=True`, `last_outcome=None`. Record `claim_inputs` = current `result_version` of every task in
  needs ∪ uses ∪ extra_uses. Event `"{loop} took {id} on a lease."` (kind `claim`).
- `heartbeat(order_id, task_id, loop_id, step, progress) -> Result<bool>`: False if the task is not ACTIVE under this
  lease (the loop must stop quietly). Else extend `lease_expires`, set step/progress.
- `release(order_id, task_id, loop_id, reason)`: clear lease, `_derive`, event kind `lease`.
- Expiry (in `refresh`): `"The lease on {id} ran out. Another loop will take it."` `run_open` stays True, so the next
  claim continues the same run at the same try number.

### 4.4 Reading inputs — `inputs_for(order_id, task_id)` (engine/src/inputs.rs)

Returns `{"versions": {dep: result_version}, "entries": [Entry...], "guessed": [dep...]}` where deps = needs ∪ uses ∪
extra_uses. Entries = latest non-hidden entries authored by each dep on pages in the task's `reads` (plus `orders`
always), the `order/form` entry, all `library` entries if `library` is in reads, `requests` entries if in reads,
this task's own `journal` entries and its open `tests` entries. `guessed` = uses not yet posted (the task runs on an
estimate for those, per its `guess` text).

### 4.5 Posting — `post(order_id, task_id, loop_id, attempt_id, answer, used_versions, outputs_dir)` (engine/src/post.rs)

`answer` follows `MAKER_SCHEMA`. Under one transaction:
1. Lease must be held, else raise `LeaseLost`.
2. Numbers → `put_entry(page=n.get("page","orders"), key=f"{task}/{name}", rung=n.get("rung", def.rung) …)`.
   A page not in `def.writes` is refused (skip it and log kind `error`). Provenance `inputs` = list of
   `{"page","key","version"}` of every entry `inputs_for` returned.
3. `summary` → `orders` key `{task}/summary`.
4. Artifacts: copy each listed file (path relative to the approach folder, must stay inside it) to the
   content-addressed path `runs/<order>/pages/<task>/<sha256[:16]>/<file name>` (identical content → identical path,
   so an unchanged rerun does not bump the version); entry `{task}/artifacts` = `{"files":[{"name": path as listed,
   "path": rel to runs/<order>, "sha256", "bytes"}]}`.
5. Library offers → `library` page (§3.1). Requests → `open_request` (§4.8). Tools → §7.2. Journal findings →
   journal entries.
6. `changed` = any entry above got a new version (journal excluded), or the task had never posted.
   If changed: `result_version += 1`.
7. State: ACTIVE→ (derive) DONE, lease cleared, `progress=None`, `step=DONE`, `run_open=False`,
   `last_outcome='pass'`, `inputs=used_versions`, `stale=False`, `restart=False`.
   If `used_versions` differs from the deps' current versions (an input moved while it ran) → `stale=True`
   (it goes straight back to the ready list).
8. Event kind `pass`: `"{id} passed its test ({oracles joined by ', '})."` with
   `data={"to": feeds ∪ used_by}` (the UI draws the transient arrows).
9. If `result_version` went up → `propagate(task)` (§4.6), then `refresh`.

### 4.6 Staleness (P3, P6) — `propagate(order_id, task_id)` (engine/src/post.rs)

For every dependent `d` in feeds ∪ used_by ∪ (tasks whose extra_uses contain it):
- if `d` is ACTIVE and `d.claim_inputs.get(task_id, 0) < new version` → `d.restart=True`,
  event kind `stale`: `"{task} landed. {d} reruns on the real numbers."`
- elif `d` has posted and `d.inputs.get(task_id, 0) < new version` → `d.stale=True`,
  event `"{task} moved. {d} reruns on the real numbers."` (a person task: its signature must be given again).

### 4.7 Failing a try, spend, the council

- `add_spend(order_id, task_id, usd, counts_to_cap)` (engine/src/council.rs).
- `fail_try(order_id, task_id, loop_id, case, attempt_id, kind)` (what the kinds mean: §5.5 Z):
  journal entry (kind `case`) with the case; tests entry `{task}/case/<n>` = `{"case": case, "try": tries}`;
  event kind `fail`: `"{id} failed its test on try {n}. The case that broke it goes to the journal and becomes a test."`;
  `tries += 1`, `last_outcome='fail'`. Return `'council'` if `tries > max_tries` or `spent_usd >= cap_usd`, else `'retry'`.
- `apply_council(order_id, task_id, decision)` with `decision["choice"]` in `COUNCIL_CAP_OPTIONS`:
  `more budget` → `cap_usd *= 2`, `max_tries += 2`; `another approach` / `the fallback` → `max_tries += 2`,
  `approach_hint = decision["argument"]`; `park the order` → order `parked`, note = argument, release the lease.
  Also `reopen`: every task id listed is marked stale (if posted). Store the record (`add_council`), journal the
  tripwire, event kind `council`.

### 4.8 Requests become lab tasks — `open_request(order_id, from_task, kind, title, detail, made_by)` (engine/src/requests.rs)

Only makers ask, as in the blueprint, where a request starts at "make". (In a first real trial the checkers did too:
they used requests as a to-do list for the maker, and one told every maker what its hidden part checks.) Two titles that
differ only in capitals, spaces or punctuation are one request. New key `Q-<nn>` = one more than the highest Q number
among the blueprint's `req` ids and existing requests (the blueprint uses Q-01 … Q-23). Create a dynamic `TaskDef`:
`id=f"lab-q{nn}"`, `name=f"Lab: {title}"`, `stage`/`lane` = the requester's, `flow` = requester's flow, `kind="lab"`,
`needs=("sign-access",)` if that task exists, `uses=("pick-process",)` if it exists, `rung` = "spice" for blocks else
the requester's rung, `oracle=("inside a band","judgment")`, `makes=detail`, `test=f"A checker from another model family
confirms the {kind} does what the request asks: {detail}"`, `reads=("requests","journal","library","tools")`,
`writes=("library","journal")` (+ `"tools"` for a tool or a block), `tools` = ("spice-optimize", "run-corners") for a
block, as in the blueprint's own lab tasks, ("search-papers",) for an answer, so that its agents get the web, and none
otherwise (a tool: §7.2, new tools), `req=(key,)`, `dynamic=True`. Add it to the order, add its id to the requester's
`extra_uses` (so the requester reruns when the lab lands), seed its TaskState, event kind `request`: `"{from_task} asked
for {title}. It becomes {lab id}."`. A lab task's own requests are recorded on the page as `noted` but create no further
lab task. The same goes for a task that already has `LABS_PER_TASK` = 4 lab tasks: agents ask again in other words at
every run, and each lab task that lands starts a new run, so without a limit that never ends (the blueprint's own tasks
have three at most). When a lab task posts first, also one of the blueprint's own, its requests become `done`.
`asked_for(order_id, task_id)` lists a task's requests for its next maker.

**When another task makes it already** (`made_by` names a make or lab task of the order), no lab task starts. That task
joins the requester's `extra_uses`, so the requester reruns on what it posts, and the request is `planned` until then.
When the requester had read that task's result already and asks all the same, the result does not answer it: the task is
sent back with the question as the reason (V), and the request is `planned` until it posts again. The questions of one task
may do that to another one twice (`QUESTIONS_PER_PAIR`); after that they are only linked.
When that task itself stands on the requester, they would wait for each other: the request is only `noted`.

**When it cannot be done.** An order is finished when every task is, so a lab task that asks for the impossible (the
second real trial: a GPU, on a computer without one) would hold up the whole order, and the blueprint says that no
request goes to a person. `optional(order_id, task_id)` is true for a lab task that a request made and that never
posted: no result stands on it. For such a task the council's "the fallback" means that the order goes on without it,
and so does its third council in one run, which would park the order for any other task. The lab task ends as done with
the summary "Not made. …", the request becomes `noted` with the reason under `let_go`, and the requester loses the link
and keeps the result it has. The council reads this in "WHAT EACH CHOICE DOES".

### 4.9 People (P8)

- `place_order(form) -> Result<String>` (engine/src/orders.rs): id `order-<n>`, name from the form, tasks = blueprint tasks (copied), settings =
  current global settings, every TaskState seeded (`cap_usd`, `max_tries` from settings), `order/form` entry
  (author `person`), Tools page seeded from `ToolRegistry.seed_entries()`, requests page seeded with the blueprint's
  `req` ids as `{"status":"planned","tasks":[…]}`, then what earlier orders learnt (§5.6). Status `running` if
  `settings.autostart` else `paused`.
  Event kind `order`: `"Order {n} placed: {model}. Every task waits for its needs, and tasks with none are ready."`
- `sign(order_id, task_id, signer, note, seen)` (engine/src/people.rs): allowed only for kind `person` in status PERSON, else
  `Error::Invalid` with a plain sentence. Before signing, everything upstream must hold still (§5.5 T), else
  `Error::Invalid("{task} is rerunning. Sign once it posts again.")` — this is sign-tapeout's own test: the signature
  covers the files the predictions were made on. Writes `{task}/signature` =
  `{"signer","note","signed_at","covers":{need: result_version}}`, then the same as a post (result_version += 1,
  inputs = covers, DONE, propagate). Event kind `sign`: for `sign-access` →
  `"sign-access was signed by a person. The process kits and tool licences arrive."`, for `sign-tapeout` →
  `"sign-tapeout was signed by a person. The predictions and GDSII files it covers are locked."`, else
  `"{id} was signed by a person."`.
- `set_order_status(order_id, status, note)`: start/pause/resume/park by a person.
- `change_order(order_id, form) -> Result<Vec<String>>`: a person changes the order (§5.6).

### 4.10 Outside (the foundry)

- `foundry_wait(order_id, task_id, loop_id)`: lease becomes `FOUNDRY_LEASE`, no expiry, `step=FOUNDRY`; the loop is free.
- `foundry_result(order_id, task_id, accepted, report, checksums, none_shown)` (the checksums: §5.6):
  accepted → post `{accepted: true, report}` as the task's numbers (event `"The foundry accepted the files."`);
  rejected → release, journal + `tests` entry `finish-gdsii/case/<n>` = the report, mark `finish-gdsii` stale
  **and every need of the outside task** (the signature covered the rejected files, so it must be given again once
  the files are fixed), event `"The foundry rejected the files. finish-gdsii reopens with the foundry's report as a
  new test."`. The same files are never sent again: when a task reopened by the foundry makes exactly the files that were
  rejected, the approach fails before its test runs, and the next maker reads why.

### 4.11 For the UI — `snapshot(order_id, after_event)` (engine/src/view.rs)

```
{"order": {id,name,status,note,created_at,finished_at,form},
 "counts": {"done","active","ready","blocked","person"},
 "tasks": {id: {"status","step","tries","progress","lease","stale","restart","result_version","spent_usd","cap_usd",
                "last_outcome","failed": last_outcome == "fail","dynamic","note"}},
 "ready": [ranked ids], "leases": [{"loop","task","step","progress","since"}],
 "waiting": [{"task","kind": "sign"|"foundry","label"}],
 "events": [Event dicts with id > after_event, at most 200], "last_event": int,
 "spent_usd": float, "p5_ok": bool, "finished": bool, "running": bool, "live": bool, "hold": ...,
 "finish_text": str|None, "stages": {stage: {"spent": usd, "cap": usd|None}}}
```
Also `order_spec(order_id)`: the blueprint JSON with `tasks` replaced by the order's task list, each task
dict carrying the blueprint's runtime fields `state` (status), `tries`, `progress`, `lease` so `graph.js` renders it
natively.

---------------------------------------------------------------------------------------------------

## 5. One task's loop (app/src/taskloop/)

`TaskLoop::new(engine, tools, runs_dir, guard, machine)` (app/src/taskloop/mod.rs), with `with_council`, `with_foundry`
and `with_tester` for tests.
`run(order_id, task_id, loop_id) -> None` never raises: on any exception it logs kind `error` and releases the lease.
Every step calls `engine.heartbeat(...)`; if it returns False, stop at once. While an agent runs, a background
thread heartbeats every `settings.heartbeat_s`.

```
settings = the order's settings; maker = make_backend(settings.maker); checker = make_backend(settings.checker)
if kind == 'outside': outside(); return   (app/src/taskloop/outside.rs)
while True:
  n = state.tries
  READ:      info = engine.inputs_for(...); folder runs/<order>/tasks/<task>/try-<n>/
             write inputs/ (§5.1); tools/ = tools.materialize(...)
  TESTFIRST: tests = testfirst(): if this run has no tests yet (keys <task>/open and <task>/hidden written after
             the run started) → checker call (role 'checker', TESTWRITER_SCHEMA) in checker/<task>/try-<n>/ ;
             collect tests/open/*.py and tests/hidden/*.py; store as entries {"description","files":{name:text}}
             (hidden=True, value also holds the canary); a missing open or hidden file = checker error → retry once,
             then fail_try with that case.
  MAKE:      for a in range(settings.approaches): folder approach-<a>/ with copies of inputs/, tools/, tests/open/
             and cases/ (journal cases); maker call (role 'maker', MAKER_SCHEMA, max_budget_usd = cap − spent,
             meta {try, approach, kind, guessed, approach_hint}) — approaches run in parallel threads.
             Canary scan: any hidden canary of this order in the folder or transcript → outcome 'void', journal
             "P5 breach", that approach counts as failed.
             add_spend for every call.
  if state.restart: engine clears restart (re-claim inputs); continue  (a rerun on the real numbers, not a failed try;
             looked at before MAKE and after it, so that an input that moved during TESTFIRST costs no make)
  TEST:      for each approach with ok=True: outcome = testrun.run_tests(open files + cases + hidden files, ...)
             if passed and 'judgment' in oracle: red team (checker backend, role 'redteam', VERDICT_SCHEMA) in
             redteam/<task>/<n>-<a>/; without a verdict it is asked once more
             if the answer has decision_needed: council.decide(...) then one more maker call with the decision,
             then test again.
  POST:      first approach that passed (lowest approach index) → engine.post(...) ; return
  else:      the first case that a test found, else the first finding, else the breach (§5.5 Z) → engine.fail_try(...)
             'retry' → continue (new try folder = fresh context)
             'council' → decision = council.decide(question about the spend cap, COUNCIL_CAP_OPTIONS)
                         engine.apply_council(...); if parked: return; continue
```

**Rust:** with `approaches_in_turn` on (the live preset), the approaches of a try are made one after another: the next one
is made only when the one before did not pass its test. See DESIGN-RUST.md §4.

### 5.0 Hardening rules (from review round 1)

- **Journal cases become runnable tests:** on every retry the checker is called again with every case so far; it
  rewrites `tests/open` (one regression test per case) and may extend the hidden part. A tests entry records
  `"cases_covered": n` and the deps' `versions` it was written for; tests are reused only when both still match.
- **Hidden files never stay on disk:** after the checker's files are stored in the database, the checker's
  `tests/hidden/` folder is deleted. Hidden parts are written only into the temp folder of a test run, which is deleted.
  Checker folders live under `runs/<order>/checker/`, never inside a maker's folder. Without an OS sandbox a determined
  maker with Bash could still read the database, so P5 is **prevented by design and detected by canaries**: every maker
  folder and transcript is scanned for every hidden canary of the order after the make step and after testing.
- **Spend:** every agent call (maker, checker, red team, council seats) adds its `cost_usd` with `engine.add_spend`.
  `council.decide` returns `cost_usd`. If the remaining budget is ≤ 0 before a maker call, the try fails with the case
  "The spend cap is used up." (→ council). `max_budget_usd` sent to a backend is at least 0.01.
- **Cancel:** each run creates a `util::Signal` (`Run.cancel`) passed as `AgentCall.cancel`; when a heartbeat returns False the
  loop sets it and every backend stops its agent promptly (Claude Code: kill the process group; dry run: stop sleeping).
- **Council quorum:** only seats that answered count. If fewer than a majority of the seats answered, `decide`
  returns `"choice": None` with the record (kept as a journal entry), and the engine parks the order with the note
  "The council could not reach a quorum." Failed seats get no ranking points and cannot supply the tripwire.
- **Foundry submissions** are numbered: `submit(order_id, bundle_dir, attempt)` with attempt = 1 + earlier
  submissions of this order (attempts with role `foundry`).

### 5.1 The maker's folder

```
approach-<a>/
  TASK.md            the prompt (also passed to the agent)
  inputs/            order.json, <dep>.json for every dep ({"task","result_version","numbers":{name:{value,unit,rung,note}},
                     "summary","artifacts":[paths under inputs/<dep>/]}), inputs/<dep>/<files> (read-only copies),
                     library.json, library/<block>/<files> (§5.5 X), requests.json, journal.json
  tools/             current tool scripts + tools.json ({name: {description, ruler, status, path}})
  tests/open/        the open part of the test (read-only), with made.py beside it (§5.5 Y)
  cases/             cases.json: every case that broke an earlier try (each is also an open test)
  outputs/           the maker writes here
  previous/          only in a rerun: the files of the earlier post, library blocks included (read-only)
  earlier/           only after a failed try or one that was cut short: its outputs/, its answer.json and ended.txt, how it
                     ended (§5.9). Never of a try that broke a rule
  result.json        a draft of the answer, for trying the open test; the factory reads only the final answer
```

### 5.2 Running a test (agents/src/testrun.rs)

`run_tests(bench, parts, approach_dir, answer, base_dir, verify) -> TestOutcome`
where each part is `(part_name, {filename: text})`, part_name in `open`, `case`, `hidden`. For each part, copy
`outputs/`, `inputs/` and `tools/` of the approach into a fresh temp folder, write `result.json` (= answer) and the
part's files, run every `test_*.py` (sorted) with the lab Python (`machine.lab_python()`) through `made.py` (§5.5 Y), `cwd` = the temp folder,
env `FACTORY_OUTPUTS`, `FACTORY_INPUTS`, `FACTORY_TOOLS`, `FACTORY_RESULT`, timeout. Pass = exit code 0 **and** the last
stdout line is a JSON object whose "pass" is true. Metrics = merged "metrics" objects. Case = the
first failing file's "case", or its last 20 output lines. Before running, `ToolRegistry::verify_rulers`
must return [] (a ruler changed → the test fails with case "A ruler was changed: …").
Hidden parts run in a temp folder that is deleted afterwards and are never copied into an approach folder.

### 5.3 Outside task (`TaskLoop::outside`, app/src/taskloop/outside.rs)

Bundle `runs/<order>/tasks/<task>/bundle/`: every artifact of the task's needs' needs chain that `finish-gdsii`
posted, plus `manifest.json` (`{path: sha256}`) and the signature. `foundry.submit(order_id, bundle_dir, attempt)` returns
`{"status": "accepted"|"rejected"|"pending", "report"}`. accepted/rejected → `engine.foundry_result`; pending →
`engine.foundry_wait` (a person records the foundry's answer later through the UI).

---------------------------------------------------------------------------------------------------

### 5.4 Hardening rules (review round 2)

**Pages a maker may write (engine).**
- A number's `name` must match `NAME_RE` (core/src/contracts.rs) (letters, digits, `_ . -`; no `/`; ≤ 64 chars). It must not be
  one of `RESERVED_NAMES` (summary, artifacts, signature, accepted, open, hidden, case, form, tools, notes, decision,
  sealed, bands).
  Otherwise the number is refused with an error event "{task} used a number name the factory keeps for itself:
  {name}." or "... a number name that is not allowed: {name}."
- The keys `<task>/open`, `<task>/hidden` and `<task>/case/<n>` on the tests page belong to the checker and the
  engine only. A task with `tests` in its writes may post ordinary numbers there (eval sets, sealed prompt files)
  under other names.
- A number with no `page` goes to `orders` if the task writes `orders`, else to the first page in its writes. The
  maker's prompt lists the pages it may write and the name rule.
- That same page is the task's **home page** (`home_page`, engine/src/core.rs). Its `<task>/summary` and `<task>/artifacts`
  entries live there, so a task that does not write `orders` (run-reference, define-evals, seal-tests) still keeps
  its files. `inputs_for` always gives a task its dependencies' summary and artifacts, from their home pages,
  whatever pages it reads.
- Dry-run council seats asked the spend-cap question lean like a sensible person: more budget 55%, another approach
  25%, the fallback 15%, park 5%.
- Artifacts are hashed and copied (`stash`, engine/src/core.rs) before the engine lock is taken. The copy is content-addressed, so
  doing it twice is harmless. It is written to a temp file and moved into place with one rename, so a reader never
  sees half a file.
- Library entries are keyed by block name, not by task. A task that writes the library may offer a newer version of
  a block another task offered; versions keep every offer. This is the one page where keys are not under the
  author's id.

**Errors are not hot loops.**
- The task loop validates every answer (numbers need a `name` and a `value`, pages must be strings) before
  `post`. An invalid answer, or a `post` that returns `Error::Invalid`, is a **failed try** whose case is the error.
- Any other error calls `engine.give_up(order, task, loop, reason)`. It releases the lease and adds 1 to
  `state.errors`. At 3 errors without a post in between, it parks the order with the note "{task} hit the same
  error 3 times: {reason}. The order is parked until a person resumes it."
- `errors` resets only on a post, and when a person resumes a parked order. A failed try does NOT reset it, so a
  council that keeps crashing after failed tries still parks the order (review round 3).
- A failing council, a bad backend type, or a missing sandbox that the settings require all end up here.
- `apply_council` ignores reopen ids that are not tasks of the order. It journals them as a finding instead of
  raising.

**Spend.**
- `state.spent_usd` is this run's spend. It is reset to 0 when a new run opens (`claim` with `run_open` False).
  `cap_usd` is per run. When a new run opens, `cap_usd` and `max_tries` go back to the order's settings, because
  what a council granted ("more budget", extra tries) was for that run only.
- `state.spent_total_usd` adds up every run's spend. `engine.spent(order)` is the sum of all tasks'
  `spent_total_usd`.
- Council calls count toward the totals but not toward the run's cap (`add_spend(..., counts_to_cap=False)`).
  Otherwise a council that costs more than the budget it grants would send the task straight back to the council.

**Restarts and shutdown.**
- `engine.recover()` runs at server and CLI start. It releases every lease held by a loop (not the foundry lease),
  logs "The factory restarted. {task} goes back to the ready list.", and returns the count.
- `TaskLoop::cancel_all()` sets the cancel event of every run in flight. `LoopPool::stop()` calls it before joining
  its threads. Server shutdown stops the pool.
- Each claim's working folder is `try-<n>-<6 hex>` (unique per claim), so a loop whose lease expired can never
  write into its successor's folder.
- **Rust:** the factory holds `runs/factory.lock` while it works in a folder, so two cannot work on the same orders. When the
  last factory there was cut off, its live orders wait for a person; a dry run goes on by itself (DESIGN-RUST.md §3.6).

**Signatures, journal, foundry.**
- `sign` bumps the result version only when what it covers, or the signer, changes. Re-signing the same thing
  does not make dependents stale.
- Journal keys hash the kind and the text.
- A checker that cannot write a runnable test fails the try with `fail_try(..., kind="finding")`. That journals a
  finding: no tests case, and it is not shown to makers as a case.
- `foundry_result` finishes the open foundry attempt (outcome pass/fail). Bundles keep each artifact's path
  relative to the task's output folder.

**Approach hints.** `state.approach_hint` is set by `apply_council` only for "another approach" and "the
fallback". The task loop reads it from the state for the next try. It is cleared when the run posts.

**P5/P8 without and with a sandbox.**
- Checker transcripts hold the hidden test, so after the checker's tests are stored, its `transcript.jsonl` is
  deleted. A `transcript.txt` with one line per tool call (tool names, no inputs) and the final summary is kept.
  The server never serves transcripts of role `checker`.
- Every agent call carries `deny_paths`: the database files (`runs/factory.sqlite*`) and the order's `checker/`
  folder, plus, for makers, other tries' folders and the other approaches' folders of the same try.
- The Claude Code backend writes its `--settings` JSON to a private temp file and passes the file path, not the
  JSON itself, so a long deny list cannot overflow one command-line argument. The file is deleted when the call ends.
- The Claude Code backend always sends permission deny rules for them: `Read(//<path>/**)` and
  `Edit(//<path>/**)`, plus `Read(//<db file>)`.
- With `settings.sandbox` "auto" or "required", when `bwrap` and `socat` are on PATH, it also sends Claude Code's
  sandbox:
  ```
  {"sandbox": {"enabled": true, "autoAllowBashIfSandboxed": true, "allowUnsandboxedCommands": false,
               "failIfUnavailable": true, "filesystem": {"denyRead": deny_paths, "allowRead": read_paths},
               "network": {"allowedDomains": settings.sandbox_domains}}}
  ```
  A sandboxed Bash command cannot reach the factory's server (no localhost) or read the database. What agents may read
  with the sandbox on is an allow-list (§5.5 K).
- With "required" and no `bwrap`/`socat`, the call fails with "The sandbox is required but bubblewrap and socat
  are not installed." That ends in `give_up`, which parks the order after 3.
- "off" sends no sandbox.
- After every maker and red-team call the task loop scans the transcript for the factory's controls: the database
  file name, `/api/orders`, `/api/settings`, `-m factory`, and the order's checker folder path. Only what the agent
  ran is scanned: the inputs of its tool calls in `transcript.jsonl`, not tool results. So an `ls` that happens to
  print `factory.sqlite` is not a breach. A plain `transcript.txt` (dry run, command backend) is scanned whole. A
  hit voids the approach and journals "P8 breach: a maker reached the factory's controls." A red team works in
  `runs/<order>/redteam/`, outside the checker's folder, because it opens its own files by their full paths. A hit in
  its transcript voids its verdict, not the maker's work, and it is asked once more.
- `/api/health` and `doctor` report `sandbox: available | missing`. The dashboard shows "Agents run without a
  sandbox" next to the mode badge when the maker is live and the sandbox is missing.
- None of this is a full guarantee without the sandbox. README says so.
- Checked live on 2026-12-10, with Claude Code 2.1.341, Haiku and `--permission-mode bypassPermissions`, no
  sandbox: a Read of a file in a denied folder failed with "File is in a directory that is denied by your permission
  settings". A plain Bash `cat` of the same path was also refused. A disguised read (for example a script that
  builds the path) is not covered without the sandbox.

**Dry run.**
- Dry-run makers post numbers only to pages in the task's writes (the loop passes `meta["writes"]`).
- They write a short `transcript.txt`.
- Every dry-run call reports `cost_usd = settings.dryrun_cost_usd`, so tests can reach the spend cap and the
  council.

**Tools built by tasks.** The tools page stores a maker-built tool's path relative to `runs/<order>/`.
`materialize` resolves it there (the registry gets `runs_dir`), not relative to the current directory.

### 5.5 Round 4: making live mode real

The dry run covered the blueprint's flow but hid what real agents need. These rules replace any older text that
disagrees. They come from a second read of the blueprint against the code, and from live checks on 2026-12-21.

**A. Rulers (P5, Tools page).** `data.json` now exports `toolBuilders` = `{ruler: [tasks that build it]}`.
- `Blueprint::tool_builders(name)` and `ToolRegistry::builders(name)` return `raw["toolBuilders"].get(name, [])`.
  Everything else that lists a ruler is judged by it and may not change it.
- **A missing ruler is written by the checker**, never by the maker. The checker may write it while it writes the
  test: `rulers: [{name, file, description}]` in TESTWRITER_SCHEMA. A ruler is one Python file. It prints one JSON
  object on stdout, answers `--help`, and answers `--selftest` with exit 0 after it accepted a planted good case and
  rejected a planted bad one. The task loop runs the self-test (lab Python, 120 s) before registering it.
- A program the checker lists under `rulers` that is **no tool of the task** cannot become one. The factory puts it beside the
  open part of the test and sends the checker its problem, so that no test waits for a file under tools/ that never comes.
  A ruler's name may be given as its file's name (`check_em`, `check_em.py`).
- `register_ruler` (engine/src/rulers.rs) accepts only a ruler of the task's own `tools` whose status is `missing`. If another
  checker registered it first, it returns False; the task loop then refreshes the tools folder and asks the checker
  again with the problem "The ruler <name> now exists. Use tools/<name>/<file>."
- **A ruler that exists changes only by council vote** (or by its builder's post). When a maker's answer lists a
  ruler it does not build under `tools`, the task loop puts it to the council before testing (question
  "{task} wants to change the ruler {name}: {description}", options `RULER_OPTIONS`, context: old file, new file and
  the posted tasks that use the ruler). "accept the change" → `engine.change_ruler`, and the try's own tools folder
  and expected hash are refreshed. The council's `reopen` list names the tasks to test again.
- **An update of the factory itself** may bring a new version of a tool in `assets/tools`. An order keeps the checksums from
  the day it was placed, so `engine.check_own_tools` looks at every start of an order, before a loop works on it: where the
  page still points to the factory's own file and the checksum differs, the page takes the new one, an event says so, and
  every posted task that lists the tool is tested again. It never looks while agents work, and a ruler that the checker,
  its builder or the council put on the page is left alone. So change `assets/tools` only together with a restart.
- A maker tool marked missing is built by the first maker that needs it: it writes `outputs/<tool>.py` and lists it
  under `tools`.
- `search-papers` is the agents' own web search: its tools entry is `ready` with path None and description "Agents
  search the web themselves (WebSearch, WebFetch)." It is never materialized and never missing.

**B. The council's other decisions (P7).** `engine.apply_decision(order_id, task_id, record)` handles a decision that
is not the spend cap:
- writes the tests entry `<task>/decision/<n>` = `{question, choice, argument, tripwire, council}` (author `council`);
- journals the choice (kind `council`) and the tripwire (kind `tripwire`);
- marks every known task in `record["reopen"]` stale, with the same event as apply_council, and journals unknown ids;
- logs kind `council`: `"The council decided for {task}: {choice}."`
After a maker's own question the work is made again in the same try, so `engine.pay_for_decision` first raises the task's
cap (and its stage's) when less than one checked make is left: `CHECKED_MAKE` × the average make, or × the make that asked
when that cost more.

`engine.decisions(order_id, task_id)` lists them in order. Makers and checkers of the task get every decision so far
in their prompts, so nobody asks twice. After a new decision the checker writes the test again (the open entry records
`"decisions_covered": n` and is reused only when it matches): **only the council changes a pass band**, so a checker
may loosen one only when a decision says so. `apply_council` journals the tripwire too, and does not store a second
council record when the decision already has an `"id"`.
`engine.tripwires(order_id, task_ids) -> {task: [text]}`. A dependency's tripwires go into its `inputs/<dep>.json`
("tripwires"), and the maker is told: if your result shows one has come true, say so in decision_needed.
Council seats get real context, built by `council_context(...)` (agents/src/prompts/council.rs): the task card, the council rule, what the
task has tried, its decisions, its spend, and what the maker reported. At the spend cap it also says what each of the
four choices does; "the fallback" is the runner-up an earlier decision kept or, without one, the plainest known way.
A maker's question may offer "park the order" as an option (for example because a tripwire came true). When the council
takes it, the order parks as it does at the spend cap, and no agent is called with a decision that no agent can carry out.

**C. What counts as a move (P6).** Only numbers, files, library blocks and signatures move. A changed `summary` or
`notes` entry is stored but does not bump `result_version`. A number's `note` is kept in `<task>/notes` = `{name: note}`.

**D. Reruns are cheap and calm.** `engine.rerun_context(order_id, task_id)` returns None if the task never posted, else
`{"moved": [{"task", "key", "old", "new", "unit"}], "previous": {"numbers": [{name, value, unit, rung, page}],
"summary": str, "artifacts": [{name, path}]}}`. `moved` compares the entries the last post stood on (the provenance of
its latest entry) with the current ones. The task loop copies the previous files to `previous/` in the maker's folder,
and the prompt lists what moved and says: check whether the earlier result still holds; if it does, post the same
numbers and the same files unchanged; change only what the moved inputs change.

**E. The service can be away.** A usage limit, a missing login or an outage is not a failed try. Backends set
`AgentResult.unavailable` (and `retry_at` when known). The task loop raises `Error::Unavailable`; `Council::decide`
returns it when it lacks a quorum because seats were unavailable. Then `engine.hold(order_id, task_id, loop_id, reason,
retry_at)`: frees the lease without counting a try or an error (`run_open` stays True), and holds the order: `claim`
returns None until `retry_at`, or for 60 s, doubling to at most 900 s, when it is unknown. A successful post clears
the doubling. One event per hold, kind `hold`: `"{reason} The factory waits until {HH:MM} and goes on by itself."`
Holds live in memory only: a factory that is started again tries at once, and holds again if the service is still away.
`engine.holding(order_id) -> {"until", "reason"} | None`; `clear_hold(order_id)` tries again now. A pause, a resume
or a settings change clears it. The snapshot carries `"hold"`. The attempt that was cut short is closed as `expired`.
A run that comes back with its tries or its cap already used up goes to the council first, not to another try.

**F. The order's AI spend limit.** `settings.order_cap_usd` (0 = none, live preset 50). `claim` checks it: at the
limit the order is parked with the note "This order has spent ${x} on AI agents, its limit. Resume it to double the
limit." Resuming a parked order that is at its limit doubles `order_cap_usd` in the order's own settings.
`engine.update_order_settings(order_id, settings)` replaces an open order's settings (new runs use the new caps).

**G. How far each rung has been off (Tests page).** A number may name an earlier estimate it measures again:
`checks: "<task>/<name>"`. On post, if both values are numbers and the earlier entry's rung is lower (ref never
counts), the engine writes the tests entry `rung-gap/<task>.<name>` (author `factory`) =
`{"from": rung, "to": rung, "estimate": {key, value, unit}, "measured": {key, value, unit}, "off": |new-old|/|new|}`
(`off` is None when new is 0). The same happens when a key is posted again at a higher rung. These entries never count
as a move. Tasks that read the tests page get them. `engine.rung_gaps(order_id) -> [{"from","to","count","median",
"worst"}]`.

**H. Sealed prompts (Tests page).** A maker whose task lists the tool `seal-tests` hands over a JSON list of items
(`seal: [{file, hidden_share}]`). On post the engine draws a secret seed and splits it with the same algorithm as
`assets/tools/seal_tests.py`. The open part becomes an ordinary file `sealed-open-<name>` among the task's artifacts.
The hidden part is stored as the hidden tests entry `<task>/sealed/<file stem>` = `{"items", "seed", "hidden_share",
"count"}`. The whole items file is refused as an artifact (it would give the hidden part away), with an error event.
A rerun that seals the same items keeps the same split. `engine.sealed_items(order_id) -> [{"task","name","items"}]`.
Checkers of tasks that read the tests page get the hidden items under `sealed/<task>-<name>.json` in their folder, and
hidden tests find them in `$FACTORY_SEALED` when they run. Makers never get them, and the API never shows them. The
answer of the task that seals may not carry a hidden item either: when a number, a note, the summary or a journal finding
holds one, the post is refused.

**I. A test must be able to fail.** Before a test is stored, `testrun::check_tests` runs it on an empty result
(no numbers, no outputs) with the lab Python. Problems: a syntax error; a package that is not installed; every file
passes with nothing made ("The test passes with nothing made, so it tests nothing."). The checker is asked again with
the problems in its prompt. After the checker's last try the try fails as a finding, as before.

**J. Agents know their machine.** `agents/src/machine.rs` (see §7.4) gives the prompts a THIS MACHINE section: the Python
and its packages, programs, process kits, cores, memory, network or not, and the model folder. Tests, rulers and
self-tests run with `machine.lab_python()`. Hidden tests run in a temp folder under `runs/<order>/checker/run/`, which
makers are denied, never in `/tmp`.

**K. Least privilege.** Claude Code runs with `--permission-mode dontAsk` and allow rules: `Bash`, `Read`, `Glob`,
`Grep`, `Edit(//<workdir>/**)`, plus `WebSearch` and `WebFetch` when `call.web`. A tool or a path that is not allowed
is refused without asking. (`bypassPermissions` let the Write tool write anywhere: the sandbox covers Bash only.)
Deny rules and the sandbox's denyRead also cover `machine.secret_paths()`. In the sandbox reading is an allow-list as
well (`blockReadsOutsideWorkingDirectories`, Claude Code 2.1.257 or later): the agent's tools read only its own folder,
and its shell reads that folder, the system's programs and `call.read_paths` (`machine.test_needs`: the lab Python, the
programs, the process kits, the order's model). Checked live on 2026-12-21 with Haiku: a Write outside the task folder
was refused; inside the sandbox a script could not read a denied file by any path, read the rest of the home folder or
`/mnt`, start a Windows program, reach a local server or the network, or write outside its folder. The lab Python,
ngspice, KLayout and a process kit still worked.
Each call has a private folder for its temporary files, `/tmp/factory-agents/<pid>-<random>` (`CLAUDE_CODE_TMPDIR`; its
shell gets `TMPDIR` from it), which is removed when the call ends. The folders of the other calls and Claude Code's shared
`/tmp/claude-<uid>` are denied: before 2026-12-26 all agents shared that one, so one could read what a checker left there,
or overwrite another's files. `/tmp` itself stays open, because the sandbox's way to the network is a socket in it.

**L. Unlike approaches.** Each approach of a try gets its own steer (`APPROACHES[a]` (agents/src/prompts/parts.rs)), so they differ by
design: the most direct proven route; a different topology, algorithm or source; a search or optimizer; backwards from
the test. The maker also gets the checker's `open_description`. The checker is told that every number name, file name,
unit and format the hidden part reads must also appear in the open part.

**M. Files keep their folders.** Input copies and foundry bundles keep each artifact's path under `outputs/`, so
`outputs/die1/chip.gds` and `outputs/die2/chip.gds` never overwrite each other.

**N. A task can read what it needs.** `inputs_for` gives a task every visible entry its dependencies authored, on
whatever page it is (journal entries only when the task reads the journal). A lab task (reads `journal`) also gets every
finding, council note and tripwire of the order, newest 200.

**O. Requests.** Only a `block` request waits for `sign-access` (it needs a process kit) and uses `pick-process`. A
tool, answer or test request has no needs, so its lab task is ready at once (P2: a lock means a real input).

**P. Signatures cover files.** A signature also records `"files": [{"task", "name", "sha256"}]` for every need's
artifacts. `engine.covers(order_id, task_id) -> [{"task", "name", "version", "summary", "numbers", "files"}]` is what
the sign dialog shows. A signer's name is required. The dialog sends back the versions it showed (`covers: {task:
version}`), and when a need was posted again in the meantime the signature is refused: nobody signs what they have not
seen. The bundle checks every file against the signed checksum; a mismatch is a rejection with that report.

**Q. Only this computer, only this page.** The server has no login. It answers only when the Host header names this
computer (or a name given with `serve --host/--allow-host`), and it refuses a POST, PUT or DELETE that another web
site sends (Origin or Sec-Fetch-Site from elsewhere). Otherwise any page open in the person's browser could start a
live order or sign one. No other site may show the dashboard in a frame.

**R. Tests run in the sandbox too.** A test runs code that agents wrote: the maker's files and the checker's tests. In a
live order with the sandbox, every test, check and ruler self-test starts under bubblewrap (`machine.jail`). What it sees
is an allow-list. The home folders, other drives and `/run` are hidden: on WSL, `/mnt` and `/run` let a program start
Windows programs, outside every limit. Then only what a test needs is shown again, read-only (`machine.test_needs`): the
lab Python, the unpacked tools, the programs, the process kits and the order's model. The system's own folders are
read-only, `/tmp` is empty, there is no network, and only the test's own folder can be written. Its environment
(`machine.test_env`) is an allow-list of names too. Every test, also outside the sandbox, reads the factory's own
`inputs/` and `tools/`, never the maker's copies: a maker that edits a limit in its folder changes nothing. Checked on
2026-12-21: torch, ngspice and KLayout work inside it, and starting it takes 20 ms.

**S. Agents know their limits.** The maker's and the checker's prompts say how many minutes and dollars the call has, and
that an unfinished answer is lost when they run out.

**T. Nothing that cannot be taken back while something before it is changing.** A signature and the foundry step wait
until every task upstream of them (`graph.before`: through needs and uses, without tasks that can only run after them)
has posted, is not stale and is not running. Until then the task is `blocked`, and the snapshot's `waits_for` names what
it waits for. The task loop asks `engine.holds_still` once more right before it submits. A profile of the dry run found
why: a rerun that had not reached the GDSII yet left the old signature valid for some seconds, and a loop sent the old
files to the foundry.

**U. A rerun tests the earlier result first (P6, P7).** An input moved, so the task runs again. The checker brings its
test up to date (W), and then the test judges the result of the last post, as it is, on the inputs as they are now. If
it passes, that result is posted again unchanged: `result_version` stays, so nothing that stands on it moves, and no
maker was called. If it fails, the maker starts, and its prompt says what failed. That is not a failed try. A number
decides here, not a maker's word. Without this, the floorplan and the ten layouts, which stand on each other, redo each
other again and again; with it, a block that still fits its box stays as it is. It is the blueprint's own `staleKeep`
(a rerun keeps a share of the work), and the dry run uses that number as the chance that an earlier result still holds.
- `engine.last_post` gives the attempt whose folder holds the result (`state.post_attempt`); its `answer.json` holds the
  answer. Every posted file must still have the posted sha256. If anything is missing or different, the maker runs.
- The test reads that answer whole. What it asked for, offered and found was handled when it was posted first, so the new
  post leaves its requests, library blocks, tools and journal findings out.
- The attempt has the role `recheck` and costs nothing, except for a red team where the oracle is judgment.
- It is skipped when the council reopened the task to be made differently (V), and after the first try of a run.

**V. A reopened task knows why.** `state.reopened` keeps `{by, question, choice, argument, ruler}` for each decision that
reopened the task, or for the foundry's rejection. The maker and the checker read it as "REOPENED while <task> was
decided: ...", and the person sees it beside the signature. Without it a maker would see that nothing moved, and post the
same result again. A reason that arrives while the task runs starts the try over; one that arrives after the last look is
kept, and the task goes straight back to the ready list. A post settles the reasons its run has read. `ruler` is set when
the council changed a ruler: then the result only has to be tested again with it. The council cannot reopen the task that
is deciding, or the foundry step (only a rejection or a new signature does that).

**W. The checker keeps its test.** When a test must change (a moved input, a new case, a decision, a problem), the checker
starts with the earlier test in `tests/open/` and `tests/hidden/`, and with its canary. The prompt says to keep every part
that is still right. So the work is always judged by the same ruler, and an update costs less than a new test. A checker
that stopped before the end is a problem, even though its folder holds an earlier test. So is one that got a new case, a
new decision or a new reason to reopen and left every file as it was, unless it says in `unchanged_because` why its test
already covers that. An open file that holds the canary or a sealed item is a problem too: makers read it.

**X. A library block brings its files.** A block offered to the library lists its files (paths under `outputs/`). They are
kept, hashed and compared like artifacts, so a changed file is a move (C) and a file with sealed items is refused (H).
Every task that reads the library page finds them in `inputs/library/<block>/`, and their paths in `library.json`. A block
name follows the rule for number names (§5.4): with a slash it could overwrite another task's entry.

**Y. What a maker made never runs inside the test (P5).** A test that loads the maker's code into itself hands that code
the hidden test and the verdict: it can print the test as its failing case, which the next maker then reads, or end the
process with a false pass. So the factory puts `made.py` beside every test, and that is the only way a test runs what was
made: `made.run(["python", "outputs/plan.py"])`, `made.call("outputs/plan.py", "settle", 3.0)`, or `made.calls(...)` for
many calls in one process. The same goes for a program or a ruler that reads a maker's netlist or layout: a netlist can
run commands. Each run is a process of its own, in a new folder that holds a copy of `outputs/` as posted. In the sandbox
it gets a second, narrower one (`machine.inner_jail`) that shows that folder, `inputs/`, `tools/` and `result.json`, but
no test, no sealed item and no process of the test. It costs 10 ms.
- The test itself reads `outputs/` read-only, exactly as it is posted. So a script that repairs a file while it is tested
  repairs only its copy: the test judges the file that goes on the pages. What a run wrote is in `made.run(...).folder`.
- A time limit in a test is meant for a quiet computer. When a program reaches it while the computer is busy (the load
  is above half its threads), it gets up to as long again (`_more_time`). On 2026-12-26 good work failed its hidden test
  only because the computer was busy.
- `made.py` also starts the tests. It stops a test that loads code from `outputs/`, `inputs/` or `tools/`, starts a
  program on them by itself, or opens a pickle (a Python audit hook). `check_tests` reads every test file for the same
  mistakes, so the checker hears about them before any maker starts.
- A pass needs exit code 0 and the test's own last line with `"pass": true`.
- A test can still be wrong when it meets real work: it breaks a rule of `made.py`, it ends without that last line, or
  the clock stops the file (`test_timeout_s`) before it comes to a verdict. That is the test's fault
  (`TestOutcome.fault`), not the maker's. Its checker repairs it, once per try, and the same approaches are tested again.
  It is not a failed try, unless the repaired test is wrong again.
- A link in `outputs/` that leads out of it fails the approach: it could point at a sealed file. So does a link that a
  run leaves behind and that leads where only the test can look (the test's own folder, `/tmp`, `/proc`, `/dev`): the
  program cannot follow it, but the test would, and take the hidden file for the program's work.
- A hidden test's case reaches the makers, because a case that broke a try becomes a test. It is at most 300
  characters. If it holds a line of a hidden file, the canary or a sealed item, the makers read only "Hidden test: <file>
  failed."
- `python tests/open/made.py` runs the open tests in a maker's own folder, on its `outputs/` and the draft of its answer
  in `result.json`. So a maker can check itself before it answers.
- Every test reads a whole answer: the parts a maker left out or set to null are filled in as empty before it runs.

**Z. What becomes a test, and what does not.** The blueprint says: the case that broke a try goes to the journal and
becomes a test. That holds for what a test found: an open test, a hidden test, a red team, the foundry. It does not hold
for a breach of P5 or P8, a maker that stopped, an answer that does not fit the schema, a post the engine refused, a red
team without a verdict, a used-up spend cap, or a checker without a runnable test. A checker told to turn those into
tests writes nonsense (seen in the first real trial: a test for forbidden words). Those tries count, the journal keeps
them as findings, and only the next makers of the run read them, under "WHAT STOPPED EARLIER TRIES".
`fail_try` gets the kind: `case`, `finding`, or `void` for a breach, which was journaled when it was found.

---------------------------------------------------------------------------------------------------

### 5.6 What the audit against the blueprint added (round 7)

A Sonnet auditor read every sentence of the website that says how the factory behaves, and looked for the code that does
it. These rules close what was missing. The blueprint's words come first.

- **"Only Orders is one page per order."** The Library, the Journal and the Tools belong to the factory. `place_order`
  copies them from the earlier orders of the same sort (live or dry run, never mixed: a dry run's blocks are made up):
  library blocks with their files and rung (not a lab task's own `task/number` entries, which belong to that order's
  run), tools that were built or changed, and the journal's cases and findings. Each
  copy says where it comes from in `"from"`. Tests, requests, decisions and sealed items are never copied.
- **"Redo: The order changes."** `change_order(order_id, form)` writes a new version of the form. Every result lists the
  order among its inputs (P6), so every posted task tests its earlier result again on the new order (U) and is made again
  only if it fails. The tasks whose own card says "Redo: The order changes" (`trace-ops`, `define-evals`, `set-targets`)
  are made again in any case, with the change as the reason (V): a target of 99% also passes an order that asks for 95%, so
  testing it again would have kept it. A new name or note alone asks for nothing. The owner can also send one finished task
  back with a reason (`send_back`). Not while the files are at the foundry, and not after the finish.
- **"Redo: a block's real numbers leave the band the plan assumed."** An estimate may carry a `band`, the lowest and
  highest value its maker's result can bear. A later number that names the estimate in `checks` and falls outside reopens
  the task that made the estimate, with the reason (V). At most 3 times per estimate; after that the journal keeps it. The
  later number has to stand on a higher rung (or be a published one, `ref`): a guess does not correct a guess, it is only
  noted in the journal.
- **"Redo: the process kit or a tool version changes."** A new version of a tool, or of a program or kit on this computer
  (`machine.versions`, compared at every start), makes such a task (flow-check) stale. A ruler that the council changed
  tests again everything it judged (A).
- **"The council recommends tapeout, or names what has to change first."** The only council line without an "if", so this
  council always sits: after predict-lock's test, before its post. The signer reads its decision. After "change something
  first" with tasks named, it is owed a second sitting (`sit_owed` in the task's state, set by `engine.sit_again`): once
  nothing before it is changing any more, `refresh` has it tested again, even if no number moved, and nobody can sign in
  between. When it names nothing, nothing is redone and the signer reads what it says. From its fourth decision in an order
  on it reopens nothing: the signer reads what it says and decides.
- **"By the council's margin", "meets the council's bar".** Four tests (set-targets, pick-process, cost-schedule,
  allow-round) measure against a number that only the council can set. The council decides it before the first test of
  such a task is written; the checker writes it into the test, and nobody asks twice.
- **"Keeps the strongest losing argument as a tripwire", "the runner-up stays alive as the fallback".** Seats often agree,
  and then nothing had lost. So each seat also names the option it would fall back on (`second`) and the best argument
  against its own choice (`against`). `runner_up` and `tripwire` come from the losing answers or, when there are none, from
  those. When the council later chooses "the fallback", the next maker reads which runner-up that is.
- **The rules of the whole chip.** `inputs/design_rules.json` = `{from, scope, design_rules}`: the list `design_rules` in the
  JSON files that `clear-rights` posted last. Every task but `clear-rights` gets it, linked or not (`TaskLoop::design_rules`), and
  the prompts of maker, checker and red team say that nothing may break a rule. It is no link: when the rules change, no
  task reruns for it. `freeze-spec`, which needs `clear-rights`, does.
- **"Reads everyone else's numbers."** `inputs/all_numbers.json` lists the numbers of the tasks that are no input of this
  one. They are for comparing only: nothing reruns when they move.
- **"Each at the rung it was proven at and nothing higher."** A number claimed above its task's rung is kept at the task's
  rung, and the event log says so. "Reference" is the PyTorch model itself, so only the reference tasks can claim it.
- **"Every stage's spend cap."** cost-schedule posts `spend_cap_<stage>_usd`. A task may spend what is left of its own cap
  and of its stage's. At either, the council decides; "more budget" raises both.
- **"Every checksum the foundry holds equals the signed one."** With the manual foundry, a person pastes the checksums the
  foundry shows. One that was not signed, or a layout file without one, refuses the acceptance. A foundry that shows none
  is recorded as such.
- **"The numbers are locked into the tapeout bundle."** The bundle holds `predictions.json`: the numbers of every signed
  task whose files are not in it (predict-lock), at the signed version, under the bundle's manifest of checksums.
- **The finish line.** Only a live order that a real foundry accepted is called a printable chip. A dry run says that no
  chip was designed.

### 5.7 What the second real trial added (round 8)

- **One word for a rung.** The prompts showed the blueprint's badge, "guess (G)", and a checker tested for "G". No answer
  can hold that: the schema takes only `guess`. Three tries and a council went to it. Prompts now show the word that
  answers use, and the checker gets the list of the five.
- **A draft is held to the same words.** `made.py` says so when the draft's rung or page is a word that no answer can
  hold, and the trial run then never passes. So the maker, and the checker with its made-up answer, see such a test at once.
- **A test that is itself wrong.** A maker says so in `decision_needed`, with the options "write the test again" and "keep
  the test". The council decides (B), and only the checker changes the test (P5).
- **Every number is whole.** Before a test runs, the factory fills in what a maker may leave out of a number: an empty
  unit and note, and the task's own rung and page, as they will be stored.
- **Another order than the example.** The cards name the example's numbers: 32 layers, 128,256 tokens, 50 µs per token.
  For any other order the prompts say that its own numbers stand in their place. A task that this leaves nothing to do,
  such as a sweep of layers that the model does not have, posts `nothing_to_do` = 1 with the reason, and the test checks
  the reason.
- **What a request may ask for:** §4.8. An input that is not posted yet is shown as being made by its task.

### 5.8 What the review of rounds 6 to 8 added (round 9)

- **Dry stays dry.** An order that holds any work cannot turn from a dry run into a live one, or back. Else made-up
  results would end as "a printable chip" and reach the library of live orders. Place a new order instead.
- **No change is lost.** When the order, a tool or an input changes while a result is in its last test, the result is
  posted and at once tested again on what changed.
- **A signature covers the council's decision too.** The dialog sends back how many decisions of each task it showed; a
  newer one stops the signature, as a newer version does.
- **A stage at its limit.** Resuming a parked order doubles the limit of each stage that is used up, as it does for the
  order's own limit.
- **1.0 and 1 are one number.** (Third real trial.) An answer travels as JSON, where 1.0 may arrive as 1. A checker that
  compared text refused an honest result that had passed on the draft. `made.py` now reads the draft as it will arrive,
  and the checker is told to compare numbers as numbers.
- **What the web gives a maker.** (Third real trial.) The fetch tool returns short quotes and a summary, never a whole
  page. The checker of a web task is told so, and asks for the address, the short quote and the value.
- **The kit's models in ngspice.** (Fourth real trial.) `osdi <path>` inside a netlist turns the path into small letters,
  so no circuit on the IHP kit ran. THIS MACHINE now gives agents the line that works, `pre_osdi`.
- **ngspice in the agents' shell.** (Fourth real trial.) ngspice opens a file in /tmp and stops when it cannot. The
  sandbox shows /tmp read-only, so no maker could simulate anything. `assets/bin/ngspice` comes first on an agent's
  PATH and starts the real program with a small helper (`assets/bin/tmpfile.c`, built on first use) that keeps the file in the
  agent's own folder. A second sandbox around it is not allowed in there. Tests have a /tmp of their own.
- **Real folders of the kits.** The SKY130 kit is a link, and the sandbox shows only what it points to. Agents now get
  the real folder.
- **Numbers in an order are numbers.** The form refuses anything else, in plain words.

### 5.9 What the first Pilot run added (round 11, PILOT-LOG.md)

- **A try needs money to finish.** `engine.make_cost` is what one make of the task has cost so far. When less than
  half of that is left (a repair costs less than a first make), `engine.used_up` sends the task to the council instead of starting a try that dies in the middle. A decision that
  promises two more tries raises the cap to pay for them (1.5 times a make each, for its test and its review).
- **A check is never cut short.** A checker and a red team get at least $1.00, also when the cap is nearly used up.
- **No verdict is not a "no".** A red team that could not check the claim answers `pass: null`: it is asked once more, and
  no case is made of it. It reads files and runs nothing, so its prompt says that the factory has just run both tests, and that
  running nothing is no reason for `null` (F14: two such answers threw good work away).
- **A new try repairs the last one.** Its maker finds `earlier/`: the outputs, the answer and the end of the last try of the
  same approach, also when a usage limit or the clock cut it short (then with the answer that try had been handed itself). The agent is new, so its context is still fresh. Work
  that broke a rule (void) is never handed on.
- **Every fault at once.** Each test file that breaks gives its case, a test collects all that broke, and a red team reports
  every fault it finds, only faults that change a number, a choice or a statement by more than its rung allows.
- **The web for published figures.** Besides the tasks with `search-papers` or `cost-model`, a task gets the web when its card
  asks for something published or for a defect density (`TaskDef::needs_web`): `noise-probe` has to match a published chip.
- **Tools beside the kits.** `~/pdk/tools/<tool>/bin` is on the search path (magic, OpenROAD, and yosys with Icarus Verilog
  live there). A test sees the whole folder `~/pdk/tools/<tool>` of a program it may use, and no other folder of the home.

## 6. Agents (agents/src/backends/, prompts/, council.rs)

### 6.1 Backends — `make_backend(cfg, settings, guard, machine)` (agents/src/backends/mod.rs)

- **dryrun** (`backends/dryrun.rs`, family from cfg). No model call. Deterministic from
  `(settings.dryrun_seed, order_id, task_id, role, try, approach)` using `pyrandom::Random`, which draws the numbers Python's `random` would.
  - maker: sleeps `duration × (1 ± jitter) × settings.dryrun_speed` seconds (blueprint `sim.duration[kind]`,
    `sim.jitter`), calling `on_event` a few times; fails (writes `outputs/dryrun.json` with `{"ok": false}`) with
    probability `sim.fail[kind]` only while `try < sim.maxTries`; else ok. Returns MAKER_SCHEMA data with numbers
    `dryrun_ok` (1/0) and `estimate` (a seeded float, rung = the task's rung), `summary`, one artifact
    `outputs/dryrun.json`. With probability `settings.dryrun_request_rate` (never for lab tasks) it adds one request.
  - checker: writes `tests/open/test_open.py` and `tests/hidden/test_hidden.py` into the workdir; both read
    `result.json` and pass iff the number `dryrun_ok` equals 1; the hidden file contains `meta["canary"]` in a comment.
  - redteam: `{"pass": true, "findings": [], "case": ""}`. council: seeded choice among the options, ranking, vote.
- **claude-code** (`backends/claude_code.rs`): runs the local Claude Code CLI under the user's Claude login (no API key),
  like `~/ai-circuit-harness/harness/llm.py`. Command (cwd = workdir, prompt on stdin):
  `claude -p --output-format stream-json --verbose --model <model> --json-schema <schema json>
   --permission-mode dontAsk --tools Bash,Read,Write,Edit,Glob,Grep[,WebSearch,WebFetch] --safe-mode
   --no-session-persistence --settings <file> [--max-budget-usd X] [--effort E]` (rules: §5.5 K). Executable from `$CLAUDE_CODE_BIN` or `claude`. Every stream line goes to
  `<workdir>/transcript.jsonl`; short readable lines (tool names + first 120 chars) go to `on_event`. The final
  `{"type":"result"}` line gives `structured_output`, `total_cost_usd`, `is_error`, `subtype`. Timeout → kill the
  process group, `ok=False`. Council calls use `--tools ""` (answer only); red-team calls use `--tools Read,Glob,Grep` (read-only, to inspect the outputs).
- **command** (`backends/command.rs`): argv template from `cfg.command` with `{prompt_file}`, `{workdir}`, `{model}`,
  `{schema_file}`; cwd = workdir; parses the last JSON object in stdout as `data`. For another model family's CLI.

### 6.2 Prompts (agents/src/prompts/) — plain functions returning strings

`maker_prompt(&MakerPrompt)`, `checker_prompt(&CheckerPrompt)`, `redteam_prompt(&RedteamPrompt)` (prompts/maker.rs, prompts/checker.rs),
and `council_answer_prompt`, `council_rank_prompt`, `council_vote_prompt` (prompts/council.rs). Each prompt is a struct that
holds the task, the order and its inputs.
Each states: the order; the task card (id, name, stage, lane, flow step names, makes, test, rung text, oracle
texts, tools, guess text when inputs are guessed, redo); the folder layout (§5.1); the rules (stay in the folder;
never look for the hidden test; never change tests/ or tools/ rulers; write outputs under outputs/; ask for what the
factory is missing through `requests`; put undecidable choices in `decision_needed`); and the answer schema. Text from the
blueprint is quoted, not paraphrased.

### 6.3 Council (agents/src/council.rs) — blueprint `council`

`Council::new(store, runs_dir, backends)`; `decide(&Question)` (trait `Decide`) takes the task, the question, its options,
context, seats and settings, and returns the record as a JSON value. Uses an odd number of seats (drop the last if even). 1) each seat answers alone (parallel threads): its
choice, its argument, the option it would fall back on (`second`) and the best argument against its own choice (`against`);
2) answers get labels A, B, C… in a shuffled order and each seat ranks the others' answers without knowing who wrote
them; 3) each seat votes. Decision = most votes; ties broken by total rank points (Borda) of the answers backing each
choice. Tripwire = the best-ranked argument among the losing choices, or the best backer's `against` when nobody chose
otherwise. Runner-up = the losing option with the most votes, or the best backer's `second` (§5.6). Record:
`{"question","options","answers":[{label,seat,choice,argument,second,against}],"rankings","votes","choice","argument",
"tripwire","runner_up","reopen"}`
stored with `store.add_council`, returned with `"choice"`, `"argument"` (the winning side's best argument) and
`"reopen"` (union of the winners' reopen lists).

---------------------------------------------------------------------------------------------------

## 7. Tools (core/src/tools.rs, assets/tools/)

### 7.1 Registry — `ToolRegistry::new(blueprint, builtin_dir, runs_dir)` (core/src/tools.rs; built-in folder `assets/tools/`)

- `names()` = every tool named in any task's `tools` (40 in the blueprint).
- `is_ruler(name)` = not in `blueprint.raw["makerTools"]`. `builders(name)` = `blueprint.raw["toolBuilders"]`
  (`physics-budget` builds its own calculator; `flow-check` builds the kit's rulers).
- `seed_entries() -> Result<Vec<Value>>`: per tool `{name, description, ruler, builders, status: "ready"|"missing", path, sha256}`.
  A tool is ready when `assets/tools/<name with - → _>.py` exists.
- `materialize(order_id, store, dest, names)`: copy each tool's current file (the tools page's latest
  `path`, else the builtin) into `dest/<tool>/<file>`, write `dest/tools.json`; return `{"index": tools.json dict,
  "expected": {ruler name: sha256 from the tools page (else the source file)}}`.
- `verify_rulers(dest, expected) -> Vec<String>`: sha256 of each ruler file in dest vs `expected`
  ({tool name: sha256}), which `materialize` **returns** and the task loop keeps in memory. Never trust the folder's own
  tools.json (a maker can edit it). Mismatches, missing files and a malformed tools.json are all listed, never raised.
- `health()` is on `Machine` (§7.4): which external programs and process kits exist: `ngspice`, `klayout`, `magic`, `netgen`,
  `yosys`, `openroad`, `iverilog`, `claude`, `gemini`, and PDKs (`$PDK_ROOT`, `~/.volare/sky130A`, `~/pdk/IHP-Open-PDK/ihp-sg13g2`).

### 7.2 Who may change a tool

A task's answer may list tools it built or changed. Accept only if the tool is in the task's `tools`, the task's
`writes` includes `tools`, and the tool is not a ruler or the task is one of its builders. Accepted → copy the file to
`runs/<order>/pages/tools/<name>/v<k>/`, tools entry new version, `status: "ready"`. Refused → event kind `error`
`"{task} tried to change the ruler {tool}. Rulers change only by council vote."`

**New tools.** A lab task that was asked for a tool may add one that the blueprint does not have, under a name no other
task has taken. It is no ruler. It joins the tools of the lab task, which may change it later, and of the task that asked
for it, so that task finds it in `tools/` at its next run.

### 7.3 Built-in tools (each a CLI: `python <file> --help`, JSON on stdout)

Real, working wrappers in `assets/tools/` (skip cleanly with a JSON error when the program is missing):
`run_corners.py` (ngspice batch over corners/temps, parse `.meas` results), `check_settling.py` (ngspice transient
settling time), `check_rules.py` (KLayout DRC batch with a given deck; count violations from the report),
`xor_layout.py` (KLayout XOR of two GDS files; count differences), `extract_wiring.py` (KLayout LVS/extraction deck
runner), `precheck_gds.py` (checksums + layer map sanity + DRC deck), `compare_checksum.py`,
`compare_to_reference.py` (JSON/NPZ arrays: exact or within a tolerance), `seal_tests.py` (seeded open/hidden split),
`read_pdk.py` (summarise a PDK folder: models, decks, layer map), `score_hidden_set.py` (scorecard harness: agreement,
flips, divergence from two result files). Every other blueprint tool starts `missing`: a maker builds the maker
tools during a run; a missing ruler is written by the first checker that needs it (§5.5 A).

### 7.4 The machine (agents/src/machine.rs)

What this computer gives the agents. `Machine` (agents/src/machine.rs) is a struct: `Machine::here()` reads this computer,
and the methods below read its state (they keep caches only):
```
search_path() -> String                  PATH with .lab/bin and .tools/bin first (only folders that exist)
which(name) -> Option<String>            the program's path on search_path()
lab_python() -> String                   FACTORY_PYTHON, else .lab/bin/python, else python3 on the PATH
lab_packages() -> Value                  version of each LAB_PACKAGES in lab_python (null = not installed); cached
agent_bin() -> PathBuf                   assets/bin: launchers that come first on an agent's PATH (ngspice, §5.8)
agent_env() -> BTreeMap                  the environment with agent_bin and search_path() as PATH, login-looking variables dropped
                                         (but Claude's own kept, and hidden from its shell), model libraries set to offline
test_env() -> BTreeMap                   for tests and rulers: only the names an allow-list lists (§5.5 R)
secret_paths() -> Vec<String>            the person's private files and folders that exist (.ssh, .aws, browser data, ...)
model_folder(model_id) -> PathBuf        models/<id with / as __>
find_model(form) -> Option<String>       form["model_path"] if it is a folder, else model_folder(form["model"]) if it exists
sandbox_available() -> bool              bwrap and socat are found by which() and a sandbox starts inside a sandbox
facts() -> Value                         {"python","packages","programs","pdks","cpus","memory_gb","sandbox"} for the prompts
versions() -> Value                      the installed programs' versions and the kits' real paths and commits (§5.6)
preflight(settings, form) -> Vec<Value>  [{"id","ok","name","why","fix"}]: is this machine ready for this order?
health() -> Value                        which programs and process kits exist: ngspice, klayout, magic, netgen, yosys, openroad,
                                         iverilog, claude, gemini, PDKs
test_needs(form) -> Vec<String>          the folders outside the system's own that a test and an agent's shell may read:
                                         lab Python, programs, process kits, the order's model (§5.5 K, R)
jail(root, hide, shown, needs) -> Vec<String>  the bubblewrap prefix that runs one test: it sees the system, needs
                                         and root, minus hide; shown = {folder in root: what it shows}; only root is written
inner_jail(root, shown) -> Vec<String>   the narrower prefix inside it, for what a maker made: of root only the names in
                                         shown, read-only; the caller adds the one folder that may be written (§5.5 Y)
```
`./run.sh setup [--sandbox] [--lab] [--model HF_ID]` (app/src/cli/setup.rs; with no flag, the sandbox and the lab) prepares it,
all inside the repo and without root: it unpacks bubblewrap and socat from the Ubuntu or Debian archive into `.tools/`,
makes `.lab/` with numpy, scipy, torch (CPU), transformers, safetensors, gdstk, klayout and matplotlib, and fetches a
model's files from Hugging Face into `models/`.

---------------------------------------------------------------------------------------------------

## 8. Loops and the server

### 8.1 loops (app/src/loops.rs)

`LoopPool::new(engine, guard, work, size)` with `start()`, `stop(timeout)`, `resize(n)`, `status()`. Loop ids `loop-01` … (the
blueprint's names). Each loop thread: round-robin over running orders, `engine.claim`; if a task comes back,
`taskloop.run(...)`; else wait 0.2 s (`IDLE`). `Supervisor::new(engine, interval)` (1 s, `SUPERVISE`) calls
`engine.refresh` for every running or paused order. `stop()` sets a flag and joins (agents finish their current call
or time out). A loop claims nothing while a job waits for memory. The settings `memory_limit_gb` (all jobs together)
and `agent_memory_gb` (one job) are in Settings; 0 means worked out from this computer (DESIGN-RUST.md §3.3).

### 8.2 The web server (app/src/server/, axum) — `App::new(factory, allowed_hosts)`, `App::router()`

```
GET  /api/health                          the machine's health (programs, process kits, sandbox) + {"ok": true}
GET  /api/memory                          the memory guard's status: limits, what runs and what waits (DESIGN-RUST.md §3.5)
GET  /api/blueprint                       data.json
GET  /api/settings                        Settings + {"p5_ok"}
PUT  /api/settings                        partial dict merged and saved; pool resized
POST /api/settings/preset/{mode}          dryrun | live (contracts' LIVE_PRESET over the Settings defaults)
GET  /api/preflight                       what this computer lacks for an order (machine.preflight)
GET  /api/orders                          [{id,name,status,created_at,counts,tasks}]
POST /api/orders                          order form → {"id"}
GET  /api/orders/{oid}                    order + counts + spent + settings
PUT  /api/orders/{oid}/form               the changed order form → {"ok", "changed": [fields]}, or 400 / 409 with a sentence
PUT  /api/orders/{oid}/settings           an open order's settings (update_order_settings)
POST /api/orders/{oid}/{start|pause|resume|retry}
GET  /api/orders/{oid}/spec               order_spec
GET  /api/orders/{oid}/snapshot?after=N   snapshot (events: the newest 200 after N)
GET  /api/orders/{oid}/covers/{tid}       what a signature would cover (covers)
GET  /api/orders/{oid}/rungs              rung_gaps
GET  /api/orders/{oid}/bundle             the files and predictions a tapeout would send
GET  /api/orders/{oid}/tasks              [{def, state}]
GET  /api/orders/{oid}/tasks/{tid}        {def, state, attempts, entries (authored, latest), tests (hidden redacted),
                                           journal, council, inputs (provenance of the last post)}
GET  /api/orders/{oid}/attempts/{aid}/transcript?tail=200   text
GET  /api/orders/{oid}/pages/{page}?prefix=&versions=0      entries (hidden redacted)
GET  /api/orders/{oid}/pages/{page}/history?key=K
GET  /api/orders/{oid}/files/{path}       only under runs/<oid>/pages/ (no "..", no hidden tests). Agents made these
                                           files, so a browser may show them but run nothing in them
POST /api/orders/{oid}/sign/{tid}         {"signer","note"} → 200, or 409 {"detail": plain sentence}
POST /api/orders/{oid}/redo/{tid}         {"reason"} → 200: the owner sends a finished task back; 409 without a result or a reason
POST /api/orders/{oid}/foundry            {"accepted": bool, "report": str, "checksums": str, "none_shown": bool}
GET  /api/orders/{oid}/council
GET  /api/loops
/            → web/index.html (static /web)     /blueprint/ → parallel/index.html
/blueprint-src/<file> → parallel/src/<file>    /live/graph.html → web/graph.html
```

### 8.2.1 Order form (POST /api/orders body; also the `order/form` entry)

```
{"name": str, "preset": "order1"|"pilot"|null, "model": str, "decoding": str,
 "targets": {"tokens_per_s": num, "context_len": int, "users_per_chip": int, "tokens_per_j": num|null, "accuracy_floor": num|null},
 "budget_usd": num|null, "process_candidates": [str], "adapters_allowed": bool, "give_up_first": [str], "notes": str}
```
Missing fields default from the preset (`core/src/presets.rs`: ORDER1 = the blueprint's example, PILOT = a tiny model on IHP SG13G2).
`POST /start` on a paused or parked order sets it running (idempotent; 200); `/resume` is an alias.

### 8.3 CLI (`./run.sh …`; the program is `factory`, crates/app/src/cli/mod.rs)

`serve [--host 127.0.0.1] [--port 8765] [--allow-host NAME]` (repeatable), `order [--preset order1|pilot] [--live] [--name TEXT]
[--model-path DIR]`, `run ORDER [--auto-sign] [--yes] [--anyway] [--timeout S]` (headless; loops until finished), `status ORDER`,
`show ORDER [TASK]` (results, numbers and files), `change ORDER --set FIELD=VALUE` (repeatable), `sign ORDER TASK --as NAME
[--note TEXT]`, `foundry ORDER --accept (--checksums FILE | --no-checksums) | --reject --report TEXT`,
`setup [--sandbox] [--lab] [--model HF_ID]`, `doctor [--ping]` (health + P5 check; `--ping` also makes one tiny `claude -p`
call). Most commands also take `--runs DIR`. A live order starts from the command line only with `--yes`, and with a failed
readiness check only with `--anyway` too. `--auto-sign` is for dry runs: two signatures belong to a person (P8).

---------------------------------------------------------------------------------------------------

## 9. The dashboard (web/)

### 9.1 Goals
Simple and calm, in the blueprint's look (reuse its CSS variables, fonts, colours, status colours). Plain words; the
user is learning chip design, so every badge has a one-line explanation on hover. No build step, no frameworks.

### 9.2 Screens (`web/index.html`, `web/app.js`, `web/app.css`)
- **Top bar:** factory name, order picker, Start/Pause, counts (done · active · ready · blocked · needs a person),
  mode badge (Dry run / Live: Claude Code), for a live order a P5 warning badge when the checker shares the maker's
  family or every council seat comes from one family, a "Needs you" button when a signature or foundry answer waits.
- **Overview:** order card (model, targets, status, spent, "Change the order"), four stage progress bars (tasks done /
  total per stage, and for a live order what the stage spent of its cap), the ten loops with their current task and step
  in the blueprint's words, a "redo" chip on a task that posted before, the "needs a person" panel with Sign buttons (the
  confirm dialog names what is being signed, with every number, file and council decision it covers) and the foundry's
  answer in three steps with its checksums, the latest events, a finish banner with `finish_text`. The download of the
  signed files is offered for live orders only. The Start box of a live order lists what is ready on this computer, the
  loops, the approaches and the spend limits.
- **Work graph:** an iframe of `/live/graph.html?order=<id>` (§9.3).
- **Tasks:** a table (id, name, stage, status, step, tries, rung, spent/cap) with filters; clicking a row opens a
  drawer: the task card from the blueprint, the live loop step on a strip (locked → … → unlock), attempts with
  transcript tails, numbers posted (with rung badge and provenance), tests (open description; hidden shown as
  "sealed"), journal cases, council records.
- **Pages:** six sub-tabs; a table of entries (key, version, value preview, rung, author, time) with a search box and
  a history view per key.
- **Council:** decisions with answers, blind rankings, votes, the tripwire and the runner-up.
- **Settings:** mode presets (Dry run / Live), pool size, approaches, max tries, spend cap, maker / checker / council
  backends and models, foundry adapter; a health checklist (ngspice, KLayout, Magic, Netgen, Claude Code, Gemini,
  process kits).
- **New order** dialog: presets "Order 1 — Llama 3.1 8B at 20,000 tokens/s" (the blueprint's example) and
  "Pilot — a tiny model on an open process kit (IHP SG13G2)"; fields: name, model, targets (tokens/s, context
  length, users per chip, tokens/J, accuracy floors), give-up-first order, budget, process candidates, adapters
  allowed (yes/no), notes.
- **Blueprint** link → `/blueprint/`.
- **Memory card** (on the Overview): the memory limits, what runs and what waits, from `GET /api/memory` (DESIGN-RUST.md §3.5).
Polling: `GET …/snapshot?after=<last_event>` every 1 s while visible.

### 9.3 Live work graph — reuse the blueprint's own `graph.js`
`web/graph.html` loads `/blueprint-src/graph.css` and `/blueprint-src/graph.js` after defining `window.PF =
{spec, views: {}, esc, live}` where `spec = GET /api/orders/{id}/spec` and `live = {sign(id), play(), pause(),
open(id)}` calling the API (open posts a message to the parent page to open the task drawer). It includes the CSS
variables and base rules graph.css relies on (copied from `parallel/src/shell.html`'s `<style>`). Then
`PF.views.graph.init(root); PF.views.graph.show()`, and every second `PF.graph.apply(snapshot)`. When the task count
changes (a lab task was added) the iframe reloads.
**graph.js patch (backward compatible):** when `PF.live` is absent, behaviour is byte-for-byte the same as today.
When present: build the run from `spec` task states (`freshRun('snapshot')` already does) but never advance the local
simulation (`tick` animates only); `PF.graph.apply({tasks, events, finished, running})` copies status, tries,
progress, lease and failed into `S.rt`, sets the blueprint's animations on changes (→ready 'open', →done 'pass',
tries up 'fail', restart/stale 'gold'), appends event messages to the log, then repaints; `sign(id)` calls
`PF.live.sign(id)`; play/pause call `PF.live.play/pause`; the speed and reset controls are hidden; the task record
panel gets an "Open details" button calling `PF.live.open(id)`.

---------------------------------------------------------------------------------------------------

## 10. Tests and acceptance

Each module's tests sit beside it: `crates/<crate>/src/<module>_tests.rs`, joined at the end of the module with `#[path]`.
The engine's tests are `crates/engine/src/tests1.rs` to `tests4.rs`; the guard's whole-process trial is
`crates/guard/tests/trial.rs`; the Python helpers in `assets/` have their tests in `assets/tests/`. `./test.sh` runs all of
them, with no network and no model calls. The old Python suite ran live checks only when `FACTORY_LIVE_TEST=1`; no Rust
test reads that variable yet.

Acceptance (the Sonnet checker verifies these):
1. The 65 blueprint tasks load from data.json; `Graph.step` equals `data_derived.json`; 13 steps; ranking matches graph.js.
2. A fresh order: the 7 tasks with no needs are ready, everything else blocked; nothing is active until loops run.
3. A dry-run order run headlessly with `--auto-sign` finishes all tasks (dynamic lab tasks included) and ends with
   its `finish_text`, which claims no chip (§5.6); at least one failed try went to the journal and became a test; at least one stale rerun happened.
4. Leases: a killed loop's lease runs out and another loop finishes the task.
5. P5: makers never receive hidden tests (folders and prompts checked); a planted canary voids an attempt; a ruler
   whose file changed fails the test.
6. Only sign-access and sign-tapeout wait for a person; signing sign-tapeout while predict-lock is stale is refused.
7. A request becomes a lab task in the requester's lane; the requester reruns when the lab lands.
8. The council at the spend cap applies each of its four choices correctly.
9. Rejection by the foundry reopens finish-gdsii with the report as a new test.
10. The dashboard works end to end against `./run.sh` in dry-run mode: place an order, watch the
    graph move, sign both signatures, see the finish banner. The blueprint page `parallel/index.html` still works.

## 11. How to change this code safely

The program is in `crates/` (Rust); the Python that agents run is in `assets/`. Change the crate that owns the behaviour,
and change or add its test beside the code. Run `./test.sh` before you commit: it runs every test with no network and no
model calls. The rules in this document never change: a change that breaks a rule, a number or a reason here changes
this document first, and says why. Keep every text that people and agents read exactly as it is, and never weaken a
test to make it pass.
