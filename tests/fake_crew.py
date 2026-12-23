#!/usr/bin/env python3
"""A fake `claude` that plays every role of a live order. It never calls a model.

It works only from what a real agent gets: the prompt on stdin, its working folder and the command line. So a whole
order run with it goes through the real backend, prompts, test runner, sandbox and engine. It does what the prompts ask:
the checker writes tests and missing rulers, the maker writes files, missing maker tools and sealed items, asks the
council what the task's council rule says, and gets some first tries wrong.

Environment (all optional):
  FAKE_CREW_LOG       a JSON line {"role", "task", "wrong", "rerun", "blocks": [is each library file there?],
                      "reads": what its settings let it read besides its folder, or null when nothing holds it} per call
  FAKE_CREW_FORBIDDEN a file no test may be able to read (the factory's database)
  FAKE_CREW_AWAY      a folder: each call that finds a file in it deletes one and answers "usage limit reached"
"""
import json
import os
import re
import sys
import time
import zlib
from pathlib import Path

# The maker's own program: it measures the work, and says which test files it can see (none, in the sandbox).
COUNT = '''import json, os
def size():
    return os.path.getsize("outputs/work.txt")
def seen():
    return sorted(n for where, _, names in os.walk("..") for n in names if n.startswith("test_") or "sealed" in where)
if __name__ == "__main__":
    print(json.dumps({"size": size(), "seen": seen()}))
'''
OPEN_TEST = '''import json, os, sys
import made
result = json.load(open(os.environ["FACTORY_RESULT"]))
size = json.loads(made.run(["python", "outputs/count.py"], check=True).stdout)["size"]
posted = [n["value"] for n in result["numbers"] if n["name"] == "size"]
ok = posted == [size] or bool(%(no_pages)r)
print(json.dumps({"pass": ok, "metrics": {"size": size}, "case": None if ok else "size is not the size of work.txt"}))
sys.exit(0 if ok else 1)
'''
HIDDEN_TEST = '''# %(canary)s
import json, os, sys
import made
%(sealed)s
forbidden = %(forbidden)r
case = None if sealed_ok else "a sealed item is missing"
if made.call("outputs/count.py", "size") != os.path.getsize("outputs/work.txt"):
    case = "the maker's program does not find the work"
if forbidden:
    if os.path.exists(forbidden):
        case = "the test could read the factory's database"
    if made.call("outputs/count.py", "seen"):
        case = "the maker's program could read the test"
print(json.dumps({"pass": case is None, "case": case}))
sys.exit(0 if case is None else 1)
'''
RULER = '''import json, sys
def judge(x):
    return x > 0
if "--help" in sys.argv:
    print("usage: python <file> VALUE")
elif "--selftest" in sys.argv:
    sys.exit(0 if judge(1) and not judge(-1) else 1)
else:
    print(json.dumps({"ok": judge(float(sys.argv[1]))}))
'''


def emit(obj):
    print(json.dumps(obj), flush=True)


def write(path, text):
    p = Path(path)
    p.parent.mkdir(parents=True, exist_ok=True)
    p.write_text(text, encoding="utf-8")


def answer(prompt, task, role):
    wrong = False
    if role == "checker":
        kept = "YOUR EARLIER TEST is already in" in prompt
        earlier = [p for p in Path("tests").glob("*/*.py") if p.name != "made.py"]
        assert kept == any(p.parent.name == "hidden" for p in earlier), "the earlier test and the prompt do not agree"
        canary = re.search(r"Put this canary in a comment in every hidden file: (\S+)", prompt).group(1)
        sealed = re.search(r"SEALED ITEMS: (.*?)\. Hidden tests", prompt)
        names = [n.strip() for n in sealed.group(1).split(",")] if sealed else []
        check = f"sealed_ok = all(os.path.getsize(os.path.join(os.environ['FACTORY_SEALED'], n)) > 2 for n in {names!r})"
        files = {"tests/open/test_open.py": OPEN_TEST % {"no_pages": "PAGES YOU MAY WRITE: none" in prompt or None},
                 "tests/hidden/test_hidden.py": HIDDEN_TEST % {
                     "canary": canary, "sealed": check, "forbidden": os.environ.get("FAKE_CREW_FORBIDDEN", "")}}
        same = kept and all(Path(name).exists() and Path(name).read_text(encoding="utf-8") == text for name, text in files.items())
        for p in earlier:               # the test of a real checker, in an order that the crew takes over
            if str(p) not in files:
                p.unlink()
        for name, text in files.items():
            write(name, text)
        rulers = []
        for snake in re.findall(r"write it yourself as rulers/(\w+)\.py", prompt):
            write(f"rulers/{snake}.py", RULER)
            rulers.append({"name": snake.replace("_", "-"), "file": f"rulers/{snake}.py", "description": "A made-up ruler."})
        return {"open_description": "work.txt exists and its size is posted as the number size (bytes).",
                "hidden_description": "The same claim, with sealed items.", "rulers": rulers,
                **({"unchanged_because": "The size is the size, whatever was decided."} if same else {})}, wrong
    if role == "maker":
        crc = zlib.crc32(task.encode())
        wrong = crc % 4 == 0 and "EARLIER TRIES BROKE" not in prompt and "RERUN:" not in prompt
        text = f"The work of {task}.\n"
        write("outputs/work.txt", text)
        write("outputs/count.py", COUNT)
        page = re.search(r"A number with no page goes to (\S+)\.", prompt)
        numbers = [{"name": "size", "value": len(text) + wrong, "unit": "B", "page": page.group(1)}] if page else []
        tools = []
        for snake in re.findall(r"build it as outputs/(\w+)\.py", prompt):
            write(f"outputs/{snake}.py", "print('{}')\n")
            tools.append({"name": snake.replace("_", "-"), "file": f"outputs/{snake}.py", "description": "A made-up tool."})
        may_write = re.search(r"PAGES YOU MAY WRITE: ([\w, ]+)\.", prompt).group(1).split(", ")
        blocks = [{"name": f"{task}-block", "description": "A made-up block.", "files": ["outputs/work.txt"]}]
        out = {"summary": f"{task} is made.", "numbers": numbers, "artifacts": ["outputs/work.txt", "outputs/count.py"],
               "library": blocks if "library" in may_write else [],
               "requests": [], "tools": tools, "journal": [], "decision_needed": None}
        if "This task seals test items." in prompt:
            write("outputs/items.json", json.dumps([f"A made-up test prompt, number {i:03d}." for i in range(30)]))
            out["seal"] = [{"file": "outputs/items.json", "hidden_share": 0.5}]
        if "Council rule:" in prompt and "COUNCIL DECISIONS SO FAR" not in prompt:
            out["decision_needed"] = {"question": f"How should {task} go on?", "options": ["the first way", "the second way"]}
        return out, wrong
    if role == "redteam":
        return {"pass": Path("outputs/work.txt").exists(), "findings": "I looked at work.txt.", "case": None}, wrong
    options = re.findall(r"^- (.+)$", prompt.split("OPTIONS (choose exactly one", 1)[-1].split("\n\n", 1)[0], re.M)
    labels = re.findall(r"^Answer ([A-Z]):", prompt, re.M)
    if "Give the ranking" in prompt:
        return {"ranking": labels}, wrong
    if "Give your choice and your argument" in prompt:
        return {"choice": options[0], "argument": "It is the simplest.",
                "second": options[1] if len(options) > 1 else "", "against": "It may be too simple."}, wrong
    return {"choice": options[0], "reopen": []}, wrong


def main():
    prompt = sys.stdin.read()
    away = os.environ.get("FAKE_CREW_AWAY")
    for f in sorted(Path(away).iterdir()) if away and Path(away).is_dir() else []:
        try:
            f.unlink()
        except FileNotFoundError:
            continue                    # another call took this one
        emit({"type": "rate_limit_event", "rate_limit_info": {"status": "rejected", "resetsAt": time.time()}})
        emit({"type": "result", "subtype": "error_during_execution", "is_error": True, "api_error_status": 429,
              "result": "You've hit your limit.", "total_cost_usd": 0.0})
        return 0
    first = prompt.split("\n", 1)[0]
    role = ("maker" if "a maker loop" in first else "checker" if "a checker" in first
            else "redteam" if "red team" in first else "council")
    found = re.search(r"^Task: ([\w.-]+)", prompt, re.M)
    task = found.group(1) if found else ""
    data, wrong = answer(prompt, task, role)
    shelf = Path("inputs/library.json")
    blocks = [Path(f).is_file() for b in json.loads(shelf.read_text()).values() if isinstance(b, dict)
              for f in b.get("files", [])] if role == "maker" and shelf.exists() else []
    settings = json.loads(Path(sys.argv[sys.argv.index("--settings") + 1]).read_text(encoding="utf-8"))
    blocked = settings["permissions"].get("blockReadsOutsideWorkingDirectories")
    if os.environ.get("FAKE_CREW_LOG"):
        with open(os.environ["FAKE_CREW_LOG"], "a", encoding="utf-8") as f:
            f.write(json.dumps({"role": role, "task": task, "wrong": bool(wrong), "rerun": "RERUN:" in prompt,
                                "blocks": blocks,
                                "reads": settings["sandbox"]["filesystem"]["allowRead"] if blocked else None}) + "\n")
    emit({"type": "result", "subtype": "success", "is_error": False, "result": "done", "total_cost_usd": 0.001,
          "structured_output": data, "modelUsage": {"fake": {}}})
    return 0


if __name__ == "__main__":
    sys.exit(main())
