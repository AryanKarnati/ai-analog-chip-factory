# The factory in Rust

The factory was first written in Python. This is the same factory in Rust: the same work graph, the same rules, the same
website and the same database. `DESIGN.md` still says what the factory does and why. This file says what is different:
how the program is put together, and how it keeps a small computer alive while agents work.

## 1. Why

On 2026-12-22 a live order stopped the computer's Linux part twice. The second time, one Python program that an agent had
written took 7 GB of the 7.6 GB there are. Linux stopped that program, and then systemd closed *everything* that had been
started from the same terminal: the website, the other agents, the terminal itself. That is systemd's rule for the group
all terminal programs share (`init.scope` has `OOMPolicy=stop`).

Rust alone does not fix that, because the memory was not the factory's own. What fixes it is the guard (section 3). Rust
makes the factory itself small (megabytes instead of hundreds), and makes the guard possible to write well.

## 2. How it is put together

| Crate | What is in it |
|---|---|
| `crates/core` | the shared types, the database, the blueprint and its graph, the tool registry, presets, helpers |
| `crates/guard` | the guard: a place of its own, a limit per job, the queue, the watch, the crash note |
| `crates/agents` | this computer (`machine`), the backends, the prompts, the council, the foundry, the test runner |
| `crates/engine` | the work graph engine: statuses, leases, posts, staleness, signatures, requests |
| `crates/app` | the task loop, the loops, the web server, the command line: the program `factory` |
| `assets/` | Python files that agents and tests run: `made.py`, `check_text.py`, the built-in tools, the launchers |
| `web/` | the website |

Small crates on purpose: each is compiled on its own, so building needs less memory at once.

The database is the one the Python factory made. JSON is written exactly as Python wrote it (`core::py`), because the
store compares values as text: a number that is written another way would look like a new number and make finished tasks
run again. Random draws that anyone may repeat follow Python's `random` (`core::pyrandom`).

One lock: the engine uses the store's lock as its own, so the two can never wait for each other.

## 3. The guard

### 3.1 A place of its own (`place`)

`factory serve`, and `factory run` for a live order, first call `place::settle`:

1. When `FACTORY_OWN_PLACE` is set, this process already runs in a control group that systemd handed over
   (`Delegate=yes`). It sets the groups up (3.2) and goes on.
2. Otherwise, when `systemd-run --user --scope` works here, it replaces itself (`exec`) with the same program in a scope of
   its own: `systemd-run --user --scope --quiet --collect --unit=analog-chip-factory-<pid> -p Delegate=yes
   -p OOMPolicy=continue -- <this program> <the same arguments>`, with `FACTORY_OWN_PLACE=1` in the environment. It stays in
   the foreground of the same terminal: Ctrl+C works as before. First, a probe makes the same call with `-- true`, with the
   same `-p` properties: a systemd that refuses one of them leads to step 3, not to a failed start.
3. Otherwise the answer is `Place::Watch` (3.4), with one plain sentence that says why.

`FACTORY_OWN_PLACE` never reaches an agent or a test.

### 3.2 The groups (`groups`)

```
<the factory's scope>/            memory, pids and cpu are handed on to the groups below
├── server/                       the factory itself; cpu.weight 200, so the website stays quick
└── jobs/                         memory.max = Limits::total, memory.swap.max = 0
    ├── job-1/                    memory.max = Limits::per_job, memory.swap.max = 0, pids.max = 1024
    └── job-2/ …
```

- A process may not sit in a group that hands controllers on, so the factory first moves itself to `server/`.
- No swap for jobs: a program that goes over its limit is stopped at once, instead of slowing the whole computer down.
- `memory.oom.group` stays 0: only the largest *program* is stopped, not the job. The agent sees "Killed" (exit code 137) and
  can try a lighter way.
- `Job::enter` makes a command join the group between fork and exec (it writes `0` to an already opened `cgroup.procs`),
  then checks a stop flag that the parent set in a shared page before any child existed. Once the guard has stopped, the
  spawn fails and the program never runs. A stop that comes later finds the child in the group. It also raises its
  `oom_score_adj` to 500, so that if the whole computer runs out, Linux stops an agent's program before the website or
  anything of the person's.
- Dropping a `Job` stops everything still in the group (`cgroup.kill`), waits until it is empty and removes the group,
  with the groups a program made inside it (deepest first). So nothing an agent or a test started can stay behind.
- `cgroup.kill` is not enough on this kernel: a program whose main thread has ended can stay alive after it. So after it,
  every pid still listed in the group (and its groups) gets SIGKILL, until the group is empty or 2 s have passed. The same
  is done for the groups of a cut off factory (3.6).
- `Job::enter` also removes `XDG_RUNTIME_DIR` and `DBUS_SESSION_BUS_ADDRESS` from the command, so an accidental
  `systemd-run --user` fails, and tags it with `FACTORY_JOB=<mark>-<job number>`. Open: a program can still write to the
  control groups as the same user; the sandbox (a read-only /sys) and the task loop's scan of the processes cover that.
- A job whose group cannot be made says so once on stderr and runs watched (3.4), without a group.

### 3.3 The limits and the queue (`Limits`, `queue`)

- `total`: the setting `memory_limit_gb`, never more than the computer's memory minus 1 GB. When 0: the computer's memory
  minus the larger of 1.5 GB and a fifth of it. (7.6 GB gives 6.1 GB.)
- `per_job`: the setting `agent_memory_gb`, never more than `total`. When 0: half of `total`, but at least 1 GB and at most
  8 GB, and never more than `total`. (6.1 GB gives 3.0 GB.)
- A job is started only when memory can be set aside for it: `Agent` and `Test` half of `per_job` (at least 512 MB), `Seat`
  512 MB. Most jobs use far less than their limit, so half is set aside; the limit on all jobs together covers the rest.
- A job may start when nothing runs, or when what is set aside plus its own share fits in `total` **and** the computer
  really has half of its share free on top of the floor (3.4).
- First come, first served. A job that has waited for three seconds says so once: `<label> waits for free memory. It starts by
  itself.` Shorter waits are common when limits are small, and not worth a line in the order's log.
- A cancelled wait ends at once and leaves the line, and so does a wait that ends by a panic. A job whose cancel is already
  set is never let in; after `Guard::stop_all()` no job is let in.
- The share of a job is taken from the limits at the moment it is let in.
- `total` is never under 512 MB (and never more than the computer has); `per_job` is never under 256 MB.

The number of loops and approaches can therefore be anything: what does not fit waits.

### 3.4 The watch (`watch`)

One thread looks every half second.

- **Always:** when the computer's available memory (`MemAvailable`) is below the floor, the larger of 300 MB and 4 % of the
  memory, twice in a row, it stops the largest program of the largest job. This also covers memory that other programs use.
- **Without control groups:** it also measures each job (every program started by it, found through `/proc`), and stops the
  largest program of a job over `per_job`, or of the largest job when all together are over `total`.
- A program's memory is a cheap estimate from its status file: its anonymous pages, its shared pages and its swap
  (`RssAnon` + `RssShmem` + `VmSwap`). A shared page counts for every program that maps it, so this is an upper estimate.
  When the cheap sum of a job is over 80 % of its limit or of the total, the precise memory of each program is read from
  `smaps_rollup` instead: its share of the anonymous and shared pages and of its swap (`Pss_Anon` + `Pss_Shmem` +
  `SwapPss`). Ordinary multiprocessing, where forked programs share their pages, is then not stopped under its limit. A
  file that `smaps_rollup` cannot give falls back to the estimate.
- The files a program holds open in `/memfd:` and `/dev/shm` count their blocks (their size on disk), each file once per
  job, less the pages of that file that the job's mappings hold resident (from `smaps`: the mapping's `Rss` less its
  `Anonymous`). Those pages are in the programs' memory already. So a file with one mapped page still counts its other
  blocks, and the result is never under 0.
- A program whose main thread has ended is a zombie (state `Z`) while its other threads run. The look keeps it when it has
  more than one entry in `/proc/<pid>/task`, and reads its memory from one of its living threads, which share the memory.
  A zombie with no other thread has ended, and is not counted. A job's programs are found by the
  pids its commands wrote to a pipe, their descendants, every program that carries the job's tag (`FACTORY_JOB`, so a double
  fork is still found), and those seen at the last look.
- Stopping a job without control groups: its programs get `SIGSTOP` round by round until three looks in a row, 2 ms apart,
  find no new one (at most 10 rounds and 200 ms), then `SIGKILL` for each program found and for each process group of
  them (never the factory's own group), then one look more that kills whatever started meanwhile. Stopping is the same for
  a job and for the programs an earlier factory left behind. A pid is signalled only when its start time is still the
  one seen. `Guard::stop_all` stops every running job this way (or with `cgroup.kill`), and no job is let in after it. It sets the
  stop flag (3.2) before its first kill and sweeps once more before it returns, for a program that got past its check just
  before the flag was set.
- The look reads `/proc` only when a job without a control group is running; a job with a group is measured by its group.

### 3.5 What is shown

`Guard::status()` and `GET /api/memory`:

```json
{"mode": "limits", "total_gb": 6.1, "per_agent_gb": 3.0, "used_gb": 1.2, "computer_gb": 7.6, "free_gb": 4.3,
 "running": [{"label": "trace-ops", "kind": "agent", "used_gb": 0.6, "peak_gb": 1.1, "since": 1797986852.3}],
 "waiting": ["survey-prior"], "stopped": 2, "last_stopped": {"label": "trace-ops", "at": 1797986852.3},
 "disk_free_gb": 14.0, "disk_low": false}
```

`mode` is `limits` (control groups), `watching` (no control groups) or `off`. `stopped` counts programs stopped for memory
since the factory started. Sizes are GB (1024³ bytes) with one decimal.

### 3.6 After a crash (`crash`)

`runs/factory.lock` is locked while a factory works in the folder, so two can never work on the same orders. It holds
`{"pid", "address", "started_at", "seen_at", "clean", "jobs", "mark", "folder", "inode", "pid_started"}`; `seen_at` is
renewed once a minute, `clean` becomes true when the factory stops as it should. A cut off factory's programs are stopped
only when the note is its own: the same folder and lock file, and its process gone (an old note without those fields counts
only when its pid is gone). When the factory starts and finds `clean` false, the last one was cut off. Then every **live**
order that was running is paused, with a note that says so, and waits for a person to press Start. A dry run goes on by
itself. After a normal stop, all orders go on by themselves, as before. A folder without the file (its last factory was
the one in Python) is treated like one that was cut off.

The note also holds `jobs` (the jobs' folder, or null without control groups) and `mark` (the tag of the factory's
programs). When the note of a cut off factory is found, the lock is held and first the programs it left are stopped: the
jobs' group, then every program of this user with its mark. The jobs' group is killed only when the folder has the shape of
a factory scope and no process is in that scope's `server/cgroup.procs`. A process there means that the pid in the note was
taken by another factory after a restart, and that factory's programs are left alone. Without a readable
`server/cgroup.procs` nothing is killed either. An
empty or unreadable note is a cut off factory. A panic is no clean end. The note is written from the start, then cut to its
length, so a cut in between never leaves it empty.

### 3.7 Known limits of the guard

- A file in `/dev/shm` that a job leaves behind stays in memory after the job has ended, and the jobs' group goes on counting
  it until someone removes the file. In the sandbox each command has a `/dev/shm` of its own, which goes away with it, so
  this happens only without the sandbox.
- Without control groups, the watch looks every half second. A program that takes gigabytes within that time is stopped late,
  and a program that clears its environment and leaves its parent before the first look is not found.

### 3.8 Disk space (`crates/app/src/disk.rs`)

On 2026-12-23 every Linux program on the computer died in the same second, while drive C: was almost full. Under Windows, this
Linux keeps its files in one large file on that drive, and Linux itself goes on reporting hundreds of free gigabytes. So the
factory asks for the free space of the runs folder and, under WSL, of drive C: too. With less than 5 GB on either (or a tenth of a disk under 50 GB), live
orders start no new task; the Memory card says so, and they go on by themselves when there is room. Agents at work are not
stopped.

## 4. Other rules that keep memory and the plan's allowance low

- **One approach after another** (`approaches_in_turn`, on in the live preset): each try makes its unlike approaches one by
  one and stops at the first that passes its test. Before, all were made at once and all but one were thrown away.
- **No new task while a job waits for memory:** a loop claims nothing while `Guard::waiting() > 0`.
- **Agents know the limit:** the prompts say how much memory an agent has, what happens when a program goes over it, and how
  to stay under it. After it happened, the order's log and the next try say so.
- **Few threads:** `OMP_NUM_THREADS` and its relatives are set for agents and tests (cores divided by the jobs that fit at
  once, at least 1), and `MALLOC_ARENA_MAX=2`. Each thread of a maths library takes memory of its own.
- **Waiting costs nothing:** a loop with nothing to do looks at the orders again only when something was written to the
  database, by this program or by another one (`Store::stamp`), and once a second for what comes with time alone, such as the
  end of a hold. Before, ten loops read every task of every running order five times a second, for days when an order waited
  for a signature: a fifth of a processor core.
- **`run` works on its own order:** `./run.sh run order-1` leaves every other order alone, also one that is still marked as
  running. A live order costs money, so only the person who asked for it gets it.
- **The clock does not tell the order:** the clock of a Linux inside Windows (WSL) steps back by a second every few minutes.
  Python sorted attempts, councils and notes by their time, so the next maker could be told the wrong history. Here the
  number of the record decides. Waits and time limits use the steady clock.
- **The dry run is not limited:** its programs are the factory's own and tiny, so its guard is `Guard::off()`.

## 5. What stays Python

Agents write circuits, models and tests in Python, because the tools of the trade are there (numpy, torch, KLayout).
`assets/made.py` runs inside their tests, `assets/check_text.py` reads the text of a test before it runs, and the built-in
tools (`assets/tools/`) are small Python programs. The dry run's checker writes its tests in Python too. The factory itself
needs no Python; a run does.

## 6. The task loop: accepted differences

When the agent service goes away while approaches are judged, only the approaches not yet tested are marked expired; a tested one keeps its own result.
