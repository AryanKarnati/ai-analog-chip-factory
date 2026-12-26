# Pilot run log

The goal, as asked on 2026-12-25: keep running the factory on the Pilot order (the model `roneneldan/TinyStories-1M`, target
1,000 tokens per second) until it gives a chip design. Diagnose every failed run, log it, fix it, and log the fix.

This file is also the crash log. If the computer stops, read **Now** and **Plan** first: they say where to go on.

## Now

- 2026-12-25 12:22: orders 1 to 5 are deleted. The new Pilot order runs. It is called `order-1` again. Limits: $10 of plan use per
  task (raised by the council), 90 minutes per agent, 2 agents at once. Order limit: $100, raised to $150 at 18:00 ($69 used).
- 16:58: the owner lowered the accuracy floor from 99% to 95%. Every finished task was tested again on it, and all held.
- 17:27: the council decided the shape of the chip: only the output layer is analog (89% of the weights), the 8 blocks are digital.
- 21:10: the factory was restarted with all repairs up to F25. 17:59: `set-targets` was sent back, because it still demanded 99%.
- 21:21: 16 of 65 tasks are done for about $126 (order limit $150): `survey-prior`, `sign-access`, `run-reference`, `trace-ops`,
  `set-envelope`, `define-evals`, `device-data`, `fold-weights`, `lab-q27`, `noise-probe`, `profile-ranges`, `physics-budget`
  (252.6 mm2, 569 us per token), `set-targets` (95%, 1,000 tokens/s), `clear-rights`, `sweep-head`, `system-spec`.
  `cost-schedule` (try 2) and `sweep-l01-08` run; `pick-process` waits for the first. No chip design exists yet.

## Plan

1. ~~Diagnose order 5 (the last failed run) and fix the factory's own faults that it shows.~~ Done.
2. ~~Delete orders 1 to 5 (asked for by the owner). Their lessons are kept in this file.~~ Done.
3. ~~Place a new live Pilot order with a target of 1,000 tokens per second~~, and run it. **Now.**
4. For every failure: write it below under **Failures and fixes**, repair the factory, test the repair, go on.
5. The two signatures (`sign-access`, `sign-tapeout`) belong to a person. The owner said on 2026-12-25: "sign both". Sign them
   as "Claude, on behalf of the owner" when each is due, `sign-tapeout` only after checking the files against the locked
   predictions. This covers the signatures in the factory, not sending anything to a real foundry.

## How to go on after a crash

- Start the factory: `cd ~/analog-chip-factory && ./run.sh` (it goes on when its window is closed; `./run.sh stop` stops it).
  An order that was running waits, paused, until someone presses **Start** on http://127.0.0.1:8765.
- The source is edited in `.wt/main` (branch `factory-rust`) and taken over with
  `git -C ~/analog-chip-factory merge --ff-only factory-rust`.
- Check drive C: first (`df -h /mnt/c`). Below 1 GB free the factory starts no new tasks, and a full drive stops Linux.

## Failures and fixes

(newest last; the present order 1 is at the end)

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
| F8 | Two tests of the factory failed for the same reason | They asked the real drive C: | They no longer do |

### Before the layout tasks (2026-12-25, tried by hand on one transistor)

| | What was wrong | Why | Repair |
|---|---|---|---|
| F9 | `check-rules` left rules out, and `extract-wiring` could not compare a layout with its schematic nor give the wiring's capacitance | They were written before the IHP kit was here, and the kit wants its own programs | Both run the kit's own check programs now, `extract-wiring` also uses `magic`. Agents get the commands that were tried here |

### Order 1, the new Pilot order (started 2026-12-25 12:22)

| When | What went wrong | Why | Repair |
|---|---|---|---|
| 12:43 | `survey-prior`, try 1: the reviewer found three real mistakes (an energy figure from another read mode than the precision beside it; two shuttle rows that offer a memory cell the shuttle does not have) | The maker checked that each quote exists, not that it holds under the same conditions as the number beside it | None needed in the factory. All faults came at once, and the council said what to keep and what to repair. Try 2 repairs the file |
| 12:43 | F10: the council was called after one try, with $4.31 of $10 left | My repair F1 asked for the money of a whole make ($4.39). A repair costs less | Half a make is enough now |
| 12:41 | F11: no new tasks started while drive C: was below 3 GB | Not mainly the update, as first thought. Windows keeps a restore point and copies every block that Linux changes into it: a test at 13:10 wrote 200 MB in Linux, and C: lost 225 MB. At 12:44 Windows threw its oldest restore point away by itself (1.6 GB free, then 4.9 GB) | The limit is 1 GB now: Windows cleaned up at 1.6 GB, so with a higher limit the factory would stop for good just before that. Fewer builds of the factory while an order runs. The owner can lower the room for restore points (System Protection in Windows) |
| 13:21 | F12: `run-reference` passed, but its folder `outputs/traces` (41 files with the model's exact inner values) was "missing" and not handed on | The factory only took single files; the maker listed the folder | A listed folder now stands for the files in it, up to 500. The 41 files of this run are added to its page by hand at the restart |
| 13:36 | F13, found before it did harm: the design kit's "mismatch" setting gives every transistor exactly the same values | Each device of the kit has a switch, `mm_ok`, that is off unless one writes `mm_ok=1`. Nothing warns. An analog chip judged that way would look perfect | Every agent that has the simulator now gets the recipe (section, `mm_ok=1`, seed, reset) and is told to check that two equal devices differ. A test runs it on the real simulator |
| 13:46 | F14: `define-evals`, try 1, passed the open and the hidden test, but failed with "The red team gave no verdict" | The reviewer reads files and runs nothing, by design. Nobody told it that the factory had just run both tests, so it answered twice "I could not check it", a way out that my repair F2 had opened | Its instructions now say what has been run already, what is left to judge, and that running nothing is no reason for "no verdict". Try 2 starts from the work of try 1 |
| 13:50 | F15: after the restart, `define-evals` got the files of the try that was cut short, but not the finished answer from the try before it | Only the very last try was handed on | A try that was cut short now also hands on the answer it had been given itself, and says how that one ended. Not live yet: comes with the next restart |
| 14:02 | `set-envelope`, try 1: the reviewer found that ageing was only checked hot, though hot-carrier damage is usually worse in the cold | A real mistake of the work | None needed in the factory. Try 2 repaired it and passed |
| 14:24 | `cost-schedule`, try 1: the reviewer found that the upper end of the chip's area was cut off at the margin, and that the area per weight rests on memory cells that this process does not have | Two real mistakes of the work | None needed in the factory. Try 2 repairs them |
| 15:10 | F16: the checker of `noise-probe` took more than half an hour for its test | To see that the test can pass, it did the maker's whole work itself, in runs of up to 25 minutes, and slept while it waited | A checker is now told to try its test on a small stand-in and to start nothing that takes more than five minutes. Comes with the next restart |
| 16:43 | F17: `noise-probe` cannot pass: its card wants the noise model to match a published chip's measured error, and its agent could not open any paper | Only tasks with a search tool got the web | Tasks whose card asks for something published, or for a defect density, get the web too (`needs_web`) |
| 16:45 | `noise-probe` finds a **no-go for the order as written**: at 99% agreement the model bears weight noise of 0.005% of full scale, real cells give about 0.1% to 1%; it needs 11 input bits and 13 output bits | A property of the model, not a fault: it was trained without any noise, and the order forbids retraining | Three options: lower the accuracy floor, make only the output layer analog, or park. **The owner chose the first in chat at 16:55.** The floor is 0.95 now (order form changed at 16:58, with the reason in its notes). Measured with all errors at once: 0.05% weight error, 11 bits in and out give 97.6%; 0.1% and 11 bits give 95.3%. With 10 bits it is 94.3%, with 0.2% weight error and 10 bits 90.7%, with small 0.5% cells and 8 bits 74.7% (one or two draws each). So 95% is just within reach, with little to spare |
| 16:46 | F18: `noise-probe` started all over after two hours and $3.56, with its result in hand | One of its inputs (`run-reference`) got a new version 46 seconds after it had begun. The factory noted that, but only looked at the note after the maker had finished | The note is now looked at before the make as well. The finished measurement is handed on to the next maker through `earlier/` |
| 17:27 | The council chose for `noise-probe`, on the new 95% target: only the output layer (89% of the weights) becomes analog, the 8 blocks are calculated exactly | Not a fault. With everything analog the model needs weight errors of 0.05% or less; with only the output layer analog, 95% held on 4 of 4 simulated chips even with small 2 x 2 um cells (0.5% error) and 8-bit converters | The council's choice stands: it keeps the owner's 95%. Its conditions: test drift, test many more than 4 chips, check the area. Consequence: the chip gets a large digital part |
| 17:40 | F19: the factory had no programs to build a digital block (found before a task failed on it) | Only the analog side was prepared: no logic cells or memories of the kit, no yosys, no OpenROAD, no Verilog simulator. With the council's choice, a large part of the chip is digital | Added from the same version of the kit: logic cells, memories. In `~/pdk/tools`: OpenROAD 26Q4-4849 (checksum right), yosys 0.33 and Icarus Verilog 12 from Ubuntu's packages, unpacked, not installed. The kit's register models stay "x" in Icarus, so a converted copy lies in `digital/share`. Tried on an 8-bit multiply-and-add unit: placed and wired without errors, 9,215 um2, all 292 rules of the foundry's precheck passed, the right sum over 200 steps; it misses a 5 ns clock by 0.34 ns untuned. The agents are told the commands. The sandbox now shows a tool's whole folder, or the programs would not have started in tests |
| 17:40 | F20: `cost-schedule` was made again from the area numbers of `physics-budget`, which itself still waited to be made again on the 95% | The factory took the tasks to redo in its fixed order. A task that only *reads from* another one (without needing it) did not wait for it, so it would have had to run once more afterwards. `cost-schedule` is the dearest task so far ($13) | A rerun now lets the tasks it reads from go first. Two tests, both seen to fail without the rule: without it `physics-budget` ran twice after a changed order |
| 17:56 | F21: the owner's 95% never reached the targets. `set-targets` passed its recheck and still demanded 99% (and a probability error of at most 0.0004, 1% flips), so everything after it would have been built for 99% | After a changed order the factory only asked "does the old result still pass?". A stricter target always passes a looser order. The blueprint's card says "Redo: The order changes" for `trace-ops`, `define-evals`, `set-targets` | These three are now made again when a field of the order changes that matters, with the change as the reason. New: the owner can send one finished task back with a reason (`POST /api/orders/<order>/redo/<task>`), used right away for `set-targets` |
| 18:09 | `clear-rights` failed twice on the same hidden case: a granted patent on read-only memory doing a network's matrix work is missing | The maker had found it (US11404106B2), but written it into the entry of its German sister patent. The hidden test only looks at the main number of each entry, so the test is too narrow | No change of the factory: after the second miss the checker made its open test say what counts (granted, read-only memory, analog, as an entry of its own), so the next maker can meet it. If try 3 fails on the same case too, the test has to be repaired |
| 18:15 | Interim result of `noise-probe` on the council's design (only the output layer analog, 8-bit converters, 0.1% read error; the share of simulated chips that keep 95%) | 0.5% weight error (2 x 2 um cells): 85% of 64 chips, on average 95.4%. 0.3%: 50 of 50 chips, on average 96.8%. 0.2%: 48 of 48 chips, on average 97.2%. The checker's own trial with 0.5% had given 34% | Slightly larger cells (0.3%, about 3.2 x 3.2 um) make the 95% safe. The maker's final numbers count, not these |
| 18:20 | F22: the open test of `noise-probe` could not be passed. It failed for every entry of the journal that it did not know, and the council's own decision and its tripwire had come into the journal after the test was written | Checkers are told to turn journal cases into tests. Nobody told them that notes arrive later, and that a maker may not change its inputs | The maker noticed it and asked the council, which had the test written again. Checkers are now told never to fail for an entry in the inputs that they do not know |
| 18:20 | The council's design for `noise-probe`, second sitting: only the output layer analog, weight error at most 0.3% (cells of about 11 um2), read error 0.1%, 8-bit converters | Measured: 0.5% holds the 95% on only 54 of 64 chips; 0.3% on 64 of 64, and on 48 of 48 with other texts. Drift is borne up to twice the reference time | About 34 mm2 of capacitors for the output layer (instead of 12). Still open: the area and speed of the exact, digital blocks |
| 18:24 | `lab-q27` wrote a letter to the foundry IHP with three questions: the largest die, the price of an own mask set, and whether it accepts so much capacitor area. **Not sent**: only the owner may contact the foundry | The kit recommends at most 0.1748 mm2 of MIM capacitors per chip (rule MIM.gR). This design needs about 27 to 34 mm2, some 150 to 200 times as much | An open risk for a real chip, not for the design files: the rule is a recommendation and the foundry's precheck skips it |
| 19:09 | `physics-budget` still counted all weights as analog cells (227 mm2, 71 of them for the 8 blocks with 10 bits), and `pick-process` would have stood on that | It was made before the council decided that the 8 blocks are digital. It does not read `noise-probe`, so nothing made it run again | Sent back with the reason (the way added in F21): the output layer analog at 0.3%, the blocks as digital logic with the kit's own cells and memories, and how the token lookup is stored. `set-targets` and `cost-schedule` follow by themselves |
| 19:47 | `physics-budget` on the decided shape: 251 mm2 on one die. The output layer takes 205 of them (two always-connected capacitors per weight, 0.3% error), the weight memories of the 8 blocks 30, keys and values 14, digital logic 2.2 (32 multiply-and-add units, worked out with the kit's cells). 836 of the 1,000 us per token, 28 uJ | Not a fault. Both the area and the energy lie above what `set-targets` aimed at (190 mm2, 20 uJ), so that one runs again | The order itself sets no limit on area or energy |
| 19:55 | F23: the checker of `profile-ranges` took 35 minutes, and nothing shows for what | A checker's trace is cut down to the names of its steps, so that no maker can read the hidden test | The trace now also says how many seconds a slow step took, still nothing of its content |
| 20:07 | `set-targets` lowered the speed from 1,000 to 650 tokens per second. The owner had named the 1,000 | One token takes 957 us in the slow corner, and every target has to clear by 1.5 times. The order's list "give up first" names tokens/s, so the maker was allowed to. But the time comes from two cheap design choices in `physics-budget`: only 32 digital units for the 8 blocks (382 us), and a token lookup that reads 256 times one after the other (427 us) | Both tasks sent back at 20:08 with that reason: more units, a faster lookup, about 660 us in the slow corner; the 1,000 stays as long as area or energy can buy it |
| 20:12 | F24: both agents worked on tasks that stand on a budget which had just been sent back | F20 only covered reruns. A first run was handed out to the second agent while a task it needs was being made again | A first run now also waits for such a task, as long as there is other work. The test was seen to fail without the rule |
| 20:55 | The owner's 1,000 tokens per second are back: one token takes 569 us in the slow corner (957 before, 667 allowed) | `physics-budget` now uses 64 digital units and reads the token lookup from all 64 lines at once: 1.8 mm2 more | `set-targets` holds the 1,000 with a margin of 1.76 |
| 20:58 | F25: `cost-schedule` had asked `clear-rights` whether weights in SRAM with shared multipliers are clear of patents. The question was marked done at once, and nobody answered it | A question to another task only linked the two. When the other one had posted already, that old result counted as the answer | A question to a task whose result the asker had read already now sends that task back with the question (at most twice for each pair), and stays open until it posts again. The lost question was sent to `clear-rights` by hand |
| 21:09 | `clear-rights` answered: weights in SRAM with shared multipliers are clear of patents under rules R12, R15 to R20 and R22 (51 patents looked at). The narrow point is Google's US11727259B2: rule R16 | | The rules now name the part of the chip they are for |
| 21:09 | `pick-process` failed try 1: 291.8 mm2 times the council's margin of 1.3 is 379.4, just under the 380 of `set-targets`, but pads, seal ring and gaps were left out | The work was wrong, not the test. But the 380 is a number of `set-targets`, not of the order, which sets no limit on area | Try 2 runs. If it cannot meet the 380, `set-targets` has to say where the 380 comes from |
| 21:20 | `cost-schedule` failed try 1: its circuit for picking the token holds the head's 50,257 scale factors as a fixed table in logic. The rules of `clear-rights` do not clear such a table, and the estimate did not say so | The work was wrong, not the test. R7 forbids weights of the head in transistors or read-only memory. Whether a scale factor counts as a weight is not decided there | Try 2 runs with the finding. If it asks `clear-rights`, F25 now delivers the question |
| 21:21 | `cost-schedule` has used $29 of the $126, for 6 results | It reads `physics-budget`, `clear-rights` and `lab-q27`, and each of them moved. `pick-process` needs it, so it cannot simply wait | Looked at, nothing changed: F20 and F24 already let its inputs go first |

Milestones of order 1: 13:05 `survey-prior` passed on try 2 ($10.92 with both tries). 13:07 `sign-access` signed as "Claude, on behalf of the
owner" (approved in chat). 13:21 `run-reference` passed on try 1 ($1.95).
13:50 `trace-ops` passed on try 1 ($2.02). 14:09 `set-envelope` passed on try 2 ($4.09).
14:24 `define-evals` passed on try 2; `run-reference` ran again on its real benchmark and passed at 14:39.
14:38 `cost-schedule` passed on try 2 (about 230,000 USD for a real run, if anyone ever ordered it). 15:07 `physics-budget` passed on
try 1 ($4.73). Its two warnings matter for the choice of process and plan: with capacitors as weights the chip would need 71 times
the capacitor area that IHP recommends, and the layers need about 10-bit cells, which brings the chip to about 227 mm2. 15:31 `set-targets` passed on try 1 ($3.14): no target was
relaxed. The hard one is 99% agreement with the original model: cells large enough for it need about 345 mm2, with little room left
for noise. 15:59 `device-data` passed on try 1 ($4.00); `set-envelope`, `physics-budget` and `set-targets` were checked again on its
numbers and hold. 16:44 `fold-weights` passed on try 1 ($1.78).
