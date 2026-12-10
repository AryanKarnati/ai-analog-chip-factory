# AI Analog Chip Factory

Software that **runs** the Parallel Analog Chip Factory blueprint.

The blueprint is the website in `parallel/`. Open `parallel/index.html`, or go to `/blueprint/` while the factory
runs. It describes a factory. A trained model, such as Llama 3.1 8B, goes in and is never retrained. One signed
GDSII file per die comes out, for a fully analog, clockless chip. The factory stops when the foundry accepts those
files.

This repository turns that description into a working system:

- a **work graph** that holds the blueprint's 65 tasks, opens each task's lock when what it needs is on the shared
  pages, and hands ready tasks to free loops;
- **maker loops**: AI agents that build each task in their own folder;
- **checkers** that write each task's test *before* the maker starts. A test has an open part and a sealed hidden
  part, and it runs with ruler tools the maker cannot change;
- the **six shared pages** (Orders, Tests, Library, Requests, Journal, Tools), where every number records its rung
  and the inputs it was built on, so that when an input moves, everything built on it reruns;
- a **council** of model seats for decisions no number can settle, and for tasks that reach their spend cap;
- the **two signatures** (process-kit access and tapeout) and the **foundry**;
- a **dashboard** to place orders, watch the work graph move, sign, and read every page.

The source of truth is `parallel/src/make_data.py`, which writes `parallel/src/data.json`. The factory reads that
file, so changing the blueprint changes the factory.

## Quick start

```sh
./run.sh                       # first run creates .venv and installs fastapi, uvicorn, pytest, httpx
# then open http://127.0.0.1:8765
```

In the dashboard, click **New order** and pick a preset:

- **Order 1** is the blueprint's example (Llama 3.1 8B at 20,000 tokens/s).
- **Pilot** is a tiny model on an open process kit.

Then watch the **Work graph** tab. When a task needs a person, the **Needs you** button appears.

The factory starts in **dry-run mode**, which calls no AI models and costs nothing. Agents are simulated, using the
blueprint's own timings and failure rates. A whole order runs to the finish in about a minute, and you see every
mechanism at work: tests written first, failed tries going to the journal, reruns when inputs move, leases,
signatures and the foundry.

Run an order without the dashboard:

```sh
.venv/bin/python -m factory order --preset order1          # prints order-1
.venv/bin/python -m factory run order-1 --auto-sign        # runs to the finish line in the terminal
.venv/bin/python -m factory status order-1
.venv/bin/python -m factory doctor                         # which tools and process kits were found
```

## Live mode: real AI agents

In **Settings**, pick the **Live** preset, or run `python -m factory order --live`. Maker, checker and council seats
then run as real agents through the **Claude Code CLI** (`claude -p`), under your own Claude login. No API key is
needed. Every agent works in its own folder under `runs/<order>/` and can run `ngspice`, `klayout` and Python there.

Things to know before you go live:

- **Cost.** Every task has a spend cap (`cap_usd`, default $5 per run). When a task reaches it, the council decides
  among more budget, another approach, the fallback, or parking the order. The dashboard shows the spend per task and
  per order. The live preset starts with 3 loops and 1 approach per task, to keep costs down.
- **Safety.** Live agents run shell commands on this machine, in their task folder.
  - Install `bubblewrap` and `socat` (`sudo apt install bubblewrap socat`). Their commands then run in Claude Code's
    sandbox: they can't reach the factory's server or read its database, and they can't write outside their folder.
  - Without those two programs, the dashboard shows **No sandbox**. Deny rules still block the agents' file tools
    from the database and the checkers' folders, and every transcript is scanned for attempts to reach the factory's
    controls. A determined agent with a shell could still get around this, so run live orders on a machine or VM you
    are comfortable giving that access to.
  - The **Sandbox** setting chooses `auto` (use it when installed), `required` (refuse to run live agents without
    it) or `off`.
- **Rule P5** says the checker comes from another model family. With only Claude configured, maker and checker share a
  family, and the dashboard shows a P5 warning. Set the checker to another family's CLI in Settings (the `command`
  backend: an argv template with `{prompt_file}`, `{workdir}`, `{model}`, `{schema_file}`). For example, the
  installed `gemini` CLI can serve as the checker.
- **Hidden tests.** Hidden tests live only in the database and in throwaway folders while they run. The checker's
  own transcript is deleted once its tests are stored. Every maker folder and transcript is scanned for the hidden
  tests' canary strings. A hit voids the try and is written to the journal as a P5 breach.
- **What a real order needs.** The blueprint's own tasks need real resources:
  - the model's weights and a machine that can run them (`run-reference`);
  - a signed process-kit agreement (`sign-access`);
  - the foundry's rule decks;
  - weeks of agent work.

  The open process kits found on this machine (SKY130, IHP SG13G2) suit a pilot order. The software runs the
  blueprint faithfully; whether the agents can finish every task of a real 8-billion-weight chip is what a real
  order will show.

## How the blueprint maps to the code

| Blueprint | Code |
|---|---|
| Work graph: locks, ready list, leases | `factory/engine.py`, `factory/loops.py` |
| Task loop: claim → read → test first → make → test → post → unlock | `factory/taskloop.py`, `factory/testrun.py` |
| Six shared pages, versions, provenance | `factory/store.py` (SQLite at `runs/factory.sqlite`) |
| Checkers, makers, council seats | `factory/backends/` (dry run, Claude Code, any CLI), `factory/prompts.py`, `factory/council.py` |
| Tools page, ruler locks | `factory/tools/` (11 real wrappers for ngspice, KLayout, checksums and scoring; the others are built by tasks) |
| The foundry | `factory/foundry.py` (dry run, local precheck, or manual: record the foundry's answer in the dashboard) |
| Dashboard | `web/`, served by `factory/server.py`; the live work graph reuses the blueprint's own `graph.js` |

`DESIGN.md` has the full build design, including every rule and the API.

## Tests

```sh
.venv/bin/python -m pytest -q
```

The suite makes no model calls and needs no network. It includes a whole dry-run order run to the finish.

## Layout

```
parallel/        the blueprint website (source in parallel/src; build with python3 parallel/build.py)
factory/         the factory (python -m factory ...)
web/             the dashboard
tests/           the test suite
runs/            orders, agents' folders and the database (not committed)
```
