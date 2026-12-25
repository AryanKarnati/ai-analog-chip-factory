# Pilot run log

The goal, as asked on 2026-12-25: keep running the factory on the Pilot order (the model `roneneldan/TinyStories-1M`, target
1,000 tokens per second) until it gives a chip design. Diagnose every failed run, log it, fix it, and log the fix.

This file is also the crash log. If the computer stops, read **Now** and **Plan** first: they say where to go on.

## Now

- 2026-12-25 12:25: order 5 is diagnosed and its faults are repaired (F1 to F8 below). Next: delete the old orders, start the
  new one.

## Plan

1. ~~Diagnose order 5 (the last failed run) and fix the factory's own faults that it shows.~~ Done.
2. Delete orders 1 to 5 (asked for by the owner). Their lessons are kept in this file.
3. Place a new live Pilot order with a target of 1,000 tokens per second, and run it.
4. For every failure: write it below under **Failures and fixes**, repair the factory, test the repair, go on.
5. The two signatures (`sign-access`, `sign-tapeout`) belong to a person: ask the owner.

## How to go on after a crash

- Start the factory: `cd ~/analog-chip-factory && ./run.sh` (it goes on when its window is closed; `./run.sh stop` stops it).
  An order that was running waits, paused, until someone presses **Start** on http://127.0.0.1:8765.
- The source is edited in `.wt/main` (branch `factory-rust`) and taken over with
  `git -C ~/analog-chip-factory merge --ff-only factory-rust`.
- Check drive C: first (`df -h /mnt/c`). Below 3 GB free the factory starts no new tasks, and a full drive stops Linux.

## Failures and fixes

(newest last)

### Order 5 (2026-12-23, 13:59 to 15:58): parked after $21.67 of plan use

What it did: 2 tasks were worked on. `define-evals` passed. `survey-prior` (the survey of earlier analog chips) failed ten
tries, went to the council three times, and the order was parked. The agents' work was mostly good; the factory wasted it.

| | What went wrong | Why | Repair |
|---|---|---|---|
| F1 | Tries 5, 9 and 10 died at once | They started with $0.29, $0.16 and $0.00 left of the task's money, and each counted as a failure of the work | A try starts only when the money for a whole make is there; else the council is asked first. Its "two more tries" now come with the money for them |
| F2 | Try 2 failed with "No failing case found" | The reviewer (red team) had $0.02 left, could not look, and had to say yes or no | A check always gets at least $1.00, and a reviewer may say "I could not check it", which counts against nobody |
| F3 | Every try made the whole survey anew, for $1.5 to $2.9 each | A new maker could not see what the last one had left. The council asked twice for "repair the earlier file", which was impossible | The next maker gets the last try's files and how it ended, in `earlier/`, and repairs them. Also after a usage limit or a time-out |
| F4 | Each review found one new small fault, so it never ended | Test and reviewer stopped at the first fault, and a wording counted as much as a wrong number | Every fault is reported at once, and only faults that matter for later work count |
| F5 | `define-evals` took two hours | The first checker ran into its time limit (3600 s) without an answer; then its test took 6.5 minutes each time the maker tried it | Agents are told how to see how much time is used; the open part of a test has to stay under two minutes |
| F6 | The tool `magic` was reported missing | It is installed under `~/pdk/tools/magic`, where the factory did not look | `~/pdk/tools/<tool>/bin` is searched too. Version 8.3.617, the one the IHP kit asks for |
| F7 | New live tasks would not have started today | Drive C: fell from 6.4 to 4.6 GB while a Windows update installed itself, and the factory stopped at 5 GB | The limit is 3 GB. The Linux disk file did not grow in days: it has 76 GB of free room inside |
| F8 | One test of the factory failed for the same reason | It asked the real drive C: | It no longer does |
