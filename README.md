# AI Analog Chip Factory

Software that **runs** the Parallel Analog Chip Factory blueprint.

The blueprint is the website in `parallel/`. Open `parallel/index.html`, or go to `/blueprint/` while the factory
runs. It describes a factory. A trained model, such as Llama 3.1 8B, goes in and is never retrained. One signed
GDSII file per die comes out, for a fully analog, clockless chip. The factory stops when the foundry accepts those
files.

Some words used below:

- A **die** is one chip cut from a silicon wafer.
- **GDSII** is the standard file format that holds a chip's layout, the drawing of every part.
- A **foundry** is the company that makes the chips. A **tapeout** is the moment the files are sent to it.
- A **signature** is a person's written approval. Only a person can give one.
- A **process kit** is the set of rules and device models that one foundry publishes for its process.

This repository turns that description into a working system:

- a **work graph** that holds the blueprint's 65 tasks, opens each task's lock when what it needs is on the shared
  pages, and hands ready tasks to free loops;
- **maker loops**: AI agents that build each task in their own folder;
- **checkers** that write each task's test *before* the maker starts. A test has an open part and a sealed hidden
  part, and it runs with ruler tools the maker cannot change;
- the **six shared pages** (Orders, Tests, Library, Requests, Journal, Tools), where every number records its rung
  and the inputs it was built on, so that when an input moves, everything built on it reruns. A rerun first tests the
  earlier result on the new inputs, and calls the maker only if it fails;
- a **council** of model seats for decisions no number can settle, and for tasks that reach their spend cap;
- the **two signatures** (process-kit access and tapeout) and the **foundry**. Nothing is signed or sent while
  anything before it is still being redone, and nobody can sign files that changed after they looked;
- a **dashboard** to place orders, watch the work graph move, sign, and read every page.

The source of truth is `parallel/src/make_data.py`, which writes `parallel/src/data.json`. The factory reads that
file, so changing the blueprint changes the factory.

## What a dry run is, and is not

A **dry run** is the default mode. It runs the whole factory with made-up results, and it shows every mechanism at
work: tests written first, failed tries going to the journal, reruns when inputs move, leases, signatures and the
foundry. No AI model is called and nothing is spent.

A dry run is not a chip design. The files it makes are placeholders. Nothing in a dry run is a chip that a foundry
could make.

Only a live order, with real agents and real tools, does real work. Even then the factory does not send anything to a
foundry: you upload the files yourself, and you record the answer.

## Quick start

```sh
./run.sh                       # the first start builds the program with cargo; this takes a few minutes
# then open http://127.0.0.1:8765
```

`./run.sh` alone starts the factory and its dashboard. Press Ctrl+C in the terminal to stop it,
or run `./run.sh stop` from any terminal. Closing the window does not stop it. On Windows, keep one Ubuntu window open:
Windows shuts Linux down when the last one is closed.

What you need on this computer:

- **Rust**, to build the program. Install it from https://rustup.rs (no sudo needed). When Rust is missing,
  `./run.sh` says how to install it.
- **A C compiler**, which Rust needs. On Ubuntu: `sudo apt install build-essential`.
- **Python 3**, for live orders and for the dry run's tools. The agents' work and tests are Python programs. The
  factory itself is one Rust program.

In the dashboard, click **New order** and pick a preset:

- **Order 1** is the blueprint's example (Llama 3.1 8B at 20,000 tokens/s).
- **Pilot** is a tiny model on an open process kit.

Then watch the **Work graph** tab. When a task needs a person, the **Needs you** button appears.

A dry run of an order takes one to two minutes, and you see every mechanism at work. The dashboard is the easy way to use
it. To run an order from the terminal instead:

```sh
./run.sh order --preset order1          # prints the order's id, such as order-1
./run.sh run order-1 --auto-sign        # dry run only: runs to the finish line in the terminal
./run.sh status order-1
./run.sh doctor                         # which tools and process kits were found
```

The commands are `setup`, `doctor`, `order`, `run`, `status`, `show`, `change`, `sign` and `foundry`. Each one is
`./run.sh <command> ...`. The exact options are in `DESIGN.md` (section 8.3) and in the program's own help.

## Read a result

Click a task on the **Tasks** tab, or a loop's task on **Overview**. Its record opens beside the list: what it made (the
summary), its numbers with the rung each was checked at, its files, its tests and its journal. The numbers and files
are also on the **Pages** tab, and clicking an entry's key shows every version of it.

On the command line:

```sh
./run.sh show order-1          # the done tasks and their summaries
./run.sh show order-1 TASK     # one task: its summary, numbers, and its files with full paths
```

A task's files lie in `runs/<order>/pages/`, in the folder its maker used.

## Change an order

Press **Change the order** on the Overview, or run:

```sh
./run.sh change order-1 --set targets.tokens_per_s=10000 --set budget_usd=5000
```

Every task reads the change again. A result that still passes its test on the new order is kept, and the others are
made again. A finished order cannot be changed: place a new one.

A new order starts with the library, the tools and the journal of the earlier orders of its sort: the blocks that
passed, the tools the makers built, and the cases that broke a try. Tests, requests and decisions do not come along.
Live orders see only what earlier live orders made, never what a dry run made.

## Live mode: real AI agents

In live mode, makers, checkers and council seats run as real agents through the **Claude Code CLI** (`claude -p`),
under your own Claude login. No API key is needed. Every agent works in its own folder under `runs/<order>/` and can
run `ngspice`, `klayout` and Python there.

**1. Prepare this computer once.** Everything goes inside this folder, and nothing needs `sudo`:

```sh
./run.sh setup                                    # the sandbox and the agents' Python (about 2 GB)
./run.sh setup --model roneneldan/TinyStories-1M  # the Pilot order's model weights
./run.sh doctor                                   # what is ready, and how to fix what is not
```

**2. Place a live order.** In **Settings**, press **Use live**, then place a **Pilot** order. It waits until you press
**Start**. The start box lists what is ready on this computer and what the order may spend. On the command line,
`./run.sh run order-1 --yes` starts it. It stops first when a check is not ready, unless you add `--anyway`.

What to know before you press Start:

- **Cost.** With a Claude plan (Pro or Max) you get no bill for the agents: their work counts towards your plan's usage
  limits, and the dollars the factory shows are an estimate of what that work is worth. There are two limits, both in
  Settings:
  - Each task run has a spend cap (default $5). At the cap, the council chooses more budget, another approach, the
    fallback, or parking the order.
  - The whole order has an AI spend limit (live default $50). At the limit the order parks and waits for you.
- **One approach at a time.** A live order makes one approach per try. When you set more in Settings, they are made one
  after another: the next one only when the one before did not pass its test. This costs less money and less memory.
- **Usage limits.** When Claude's usage limit is reached, the order waits and goes on by itself when the limit
  resets. Waiting never counts as a failed try.
- **Safety.** Live agents run shell commands on this computer.
  - With the sandbox (step 1), their commands have no network and can write only in their own folder. They can read
    only that folder, the system's programs, the agents' Python, the process kits and the model's files. The rest of
    your home folder and your other drives stay out of reach. (This needs Claude Code 2.1.257 or later. An older one
    hides only a list of private places, such as `~/.ssh`.)
  - The agents' file tools may change only their own folder, with or without the sandbox.
  - Tests run in the sandbox too, with the same short list of what they can see. What a maker made runs in a second
    sandbox inside it, which does not show it the test. So its code cannot read the hidden test or fake a pass.
  - Without the sandbox the dashboard shows **No sandbox**: a determined agent with a shell could still get around the
    rules, so use a machine you are comfortable giving that access to. Set **Sandbox** to `required` to refuse live
    agents without it.
- **Rule P5** says the checker comes from another model family. With only Claude configured, maker and checker share a
  family, and the dashboard shows a P5 warning. Set the checker to another family's CLI in Settings (the `command`
  backend: an argv template with `{prompt_file}`, `{workdir}`, `{model}`, `{schema_file}`). For example, the `gemini`
  CLI can serve as the checker.
- **Hidden tests** live only in the database and in throwaway folders that makers can't open. Every maker folder and
  transcript is scanned for them. A hit voids the try and is written to the journal as a P5 breach.
- **Measuring tools (rulers).** 11 are built in. The first checker that needs a missing one writes it, with a self-test.
  From then on it is locked: a maker can only propose a change, and the council votes on it.
- **What a real order needs.** The blueprint's own tasks need real resources:
  - the model's weights and a computer that can run the model;
  - a signed process-kit agreement (`sign-access`);
  - the foundry's rule decks;
  - weeks of agent work.

  The open process kits (SKY130, IHP SG13G2) suit a pilot order. The software runs the blueprint faithfully; whether
  the agents can finish every task of a real 8-billion-weight chip is what a real order will show.

## It keeps your computer alive

Agents write and run programs of their own. One of them once used all the memory of the computer, and the website
and the terminal were closed with it. The factory now limits memory, so that this cannot happen again:

- Each agent has a memory limit, for all the programs it starts together. Each test has one too.
- All agents together have a memory limit too.
- A program that goes over its limit is stopped alone. The agent sees "Killed" and carries on, with a lighter way.
- An agent that does not fit into the free memory waits, and starts by itself when there is room. More loops than fit
  are harmless: the extra ones wait.
- When less than 3 GB of disk space is left, live orders start no new task until there is room. On Windows this looks at
  drive C: too: Linux keeps its files there, and stops altogether when that drive is full.
- The **Memory** card on the Overview shows the limits, what is running, what is waiting, and how many programs were
  stopped.

On a computer with 8 GB of memory, Linux reports about 7.6 GB. The factory then allows about 6.1 GB for all agents and
tests together, and at most 3.0 GB for one agent.

To change the limits, open **Settings**. The two settings are `memory_limit_gb` (all agents together) and
`agent_memory_gb` (one agent). Both are in GB, and `0` means the factory works the number out from this computer.

On Windows, the factory runs inside WSL (Linux for Windows). Windows gives WSL only half of the computer's memory by
default. To give it more, create a file named `.wslconfig` in your Windows user folder, with these two lines (here
12 GB, for a 16 GB computer):

```
[wsl2]
memory=12GB
```

Then run `wsl --shutdown` in PowerShell, and start the factory again.

If this Linux has no systemd (the service manager that puts each agent in its own memory box), the factory watches
the programs itself. It stops the largest program when the computer runs short of memory, or when one agent goes over
its limit.

If the computer or the factory is cut off while a live order is running, that order waits when the factory starts
again. A note says so. Every finished task is kept. Press **Start** to go on. A dry run goes on by itself.

For the details of the design, see `DESIGN-RUST.md`.

## Finish a live order

A live order ends when the foundry accepts its files. Two signatures belong to a person, and no agent can give them
(rule P8):

1. **Process-kit access**: the foundry agreements and tool licences. It comes early.
2. **Tapeout**: the locked predictions and the GDSII files they cover. It commits the mask money.

Each signature shows what it covers, with the version of every task it reads. If a task is posted again while you
read, the signature is refused, so you always sign what you read.

With the manual foundry, the Overview's **Needs a person** card lists three steps:

1. Download the files.
2. Upload them to the foundry or the shuttle yourself: the factory sends nothing.
3. Record the answer: accepted or rejected, a report, and the checksums the foundry shows, one per file (or tick
   **The foundry shows no checksums**). The factory compares the checksums with the files it signed, and refuses an
   answer that does not match.

On the command line:

```sh
./run.sh sign order-1 TASK --as "Your name"
./run.sh foundry order-1 --accept --checksums sums.txt
./run.sh foundry order-1 --accept --no-checksums
./run.sh foundry order-1 --reject --report "Die 1 is open"
```

`--auto-sign` works only for a dry run. A person signs a live order.

## How the blueprint maps to the code

| Blueprint | Code |
|---|---|
| Work graph: locks, ready list, leases | `crates/core/src/blueprint.rs`; `crates/engine/src/` (statuses in `core.rs`, leases in `leases.rs`); `crates/app/src/loops.rs` |
| Task loop: claim → read → test first → make → test → post → unlock | `crates/app/src/taskloop/`; the test runner is `crates/agents/src/testrun.rs` |
| Six shared pages, versions, provenance | `crates/core/src/store.rs` (SQLite at `runs/factory.sqlite`) |
| Checkers, makers, council seats | `crates/agents/src/backends/` (dry run, Claude Code, any CLI), `crates/agents/src/prompts/`, `crates/agents/src/council.rs` |
| Tools page, ruler locks | `crates/core/src/tools.rs`, `crates/engine/src/rulers.rs`; the 11 built-in tools (ngspice, KLayout, checksums and scoring) are in `assets/tools/`. Makers build the maker tools, checkers write missing rulers |
| What a maker made runs inside the test | `assets/made.py` (copied beside every test) |
| This computer: sandbox, Python, model files, readiness | `crates/agents/src/machine.rs`, `crates/app/src/cli/setup.rs` |
| Memory: each agent, and all agents together | `crates/guard/` (see `DESIGN-RUST.md`) |
| The foundry | `crates/agents/src/foundry.rs` (dry run, local precheck, or manual: record the foundry's answer in the dashboard) |
| Command line | `crates/app/src/cli/` (the parser is `cli/mod.rs`) |
| Settings and presets | settings in `crates/core/src/contracts.rs`; presets in `crates/core/src/presets.rs` |
| Dashboard | `web/`, served by `crates/app/src/server/`; the live work graph reuses the blueprint's own `graph.js` |

`DESIGN.md` has the full build design, including every rule and the API. `DESIGN-RUST.md` says what the Rust program
does differently, and why.

## Tests

```sh
./test.sh                    # every test, many at once
./test.sh engine guard       # only the tests with one of these words in their crate, module or name
./test.sh --jobs 3           # fewer at once
```

The test run makes no model calls and needs no network. The Rust tests sit beside the code they test. The Python
helpers in `assets/` have their own tests in `assets/tests/`. Whole orders run to the finish in the tests: in dry-run
mode, and in live mode with a fake `claude` that answers the real prompts.

## Layout

```
crates/      the program, in Rust: core (shared types, database, blueprint), guard (memory),
             agents (this computer, backends, prompts, foundry, test runner), engine (the work graph),
             app (task loop, loops, web server, command line)
assets/      Python that agents and tests run: made.py, check_text.py, the built-in tools (tools/),
             their tests (tests/), the ngspice launcher (bin/)
parallel/    the blueprint website (source in parallel/src; build with python3 parallel/build.py)
web/         the dashboard
runs/        orders, agents' folders and the database (not committed)
.tools/ .lab/ the sandbox programs and the agents' Python, made by `setup` (not committed)
models/      model weights (not committed)
run.sh       the one command: starts the factory, or runs a command of it
test.sh      runs every test
DESIGN.md, DESIGN-RUST.md   the build design (the rules), and what the Rust program changed
```
