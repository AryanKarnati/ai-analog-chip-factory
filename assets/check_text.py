"""Reads the text of a test's Python files and says what is wrong with it (DESIGN.md §5.5 Y and I).

Rust runs this once per check of a task's tests. It is kept in Python because only Python's own parser knows what a
Python file imports and calls. The rules are the ones in crates/agents/src/testrun.rs; the texts and their order are the same.

stdin: {"parts": [{"files": {name: text}}, ...]} (a part is "open" or "hidden"; the helpers of a part are its other files)
stdout: one JSON list, in the order of the parts and, in each part, of its .py files sorted by name. Each item:
    {"name", "problems": [sentences], "syntax_error": the message or null, "line": its line or null,
     "imports": [the top-level modules the file imports]}
"""
from __future__ import annotations

import ast
import json
import re
import sys
from pathlib import Path

LAST_LINE = '{"pass": true or false, "metrics": {...}, "case": "what broke"}'


# What a test may not use: each is a way to run code or a program without made.py (§5.5 Y)
NOT_IMPORTED = {"subprocess", "multiprocessing", "importlib", "imp", "runpy", "ctypes", "cffi", "pickle", "_pickle",
                "cPickle", "dill", "cloudpickle", "joblib", "shelve", "marshal", "pty", "code"}
NOT_CALLED = {"exec", "eval", "__import__"}
NOT_REACHED = {"os": re.compile(r"system$|popen|exec|spawn|posix_spawn|fork|_exit$"), "sys": re.compile(r"path$"),
               "importlib": re.compile(r"(?!metadata$)"), "yaml": re.compile(r"(full_|unsafe_)?load(_all)?$"),
               "": re.compile(r"ProcessPoolExecutor$|read_pickle$")}
NOT_GIVEN = {"allow_pickle": True, "weights_only": False, "trust_remote_code": True}

def _is_test_name(name: str) -> bool:
    base = Path(name).name
    return base.startswith("test_") and base.endswith(".py")



def _imported_modules(text: str) -> set[str]:
    """Top-level module names a Python file imports (relative imports excluded)."""
    names: set[str] = set()
    for node in ast.walk(ast.parse(text)):
        if isinstance(node, ast.Import):
            names.update(alias.name.split(".")[0] for alias in node.names)
        elif isinstance(node, ast.ImportFrom) and node.level == 0 and node.module:
            names.add(node.module.split(".")[0])
    return names


def _not_allowed(text: str) -> list[str]:
    """What a test file uses although it may not: ways to run code or a program without made.py (§5.5 Y)."""
    def reached(owner: str, name: str) -> list[str]:
        look = NOT_REACHED.get(owner)
        if look is not None and look.match(name):
            return [f"{owner}.{name}"]
        return [name] if NOT_REACHED[""].match(name) else []

    def refused(module: str) -> bool:       # importlib.metadata only tells which version of a package is here
        return module.split(".")[0] in NOT_IMPORTED and module != "importlib.metadata"

    tree = ast.parse(text)
    own_folder = _own_folder_paths(tree)
    found: list[str] = []
    for node in ast.walk(tree):
        if isinstance(node, ast.Import):
            found += [a.name for a in node.names if refused(a.name)]
        elif isinstance(node, ast.ImportFrom) and node.level == 0 and node.module:
            if node.module != "importlib" and refused(node.module):
                found.append(node.module)
            found += [x for a in node.names for x in reached(node.module, a.name)]
        elif isinstance(node, ast.Attribute) and id(node) not in own_folder:
            found += reached(node.value.id if isinstance(node.value, ast.Name) else "?", node.attr)
        elif isinstance(node, ast.Call):
            if isinstance(node.func, ast.Name) and node.func.id in NOT_CALLED:
                found.append(node.func.id)
            found += [f"{k.arg}={k.value.value}" for k in node.keywords
                      if k.arg in NOT_GIVEN and isinstance(k.value, ast.Constant) and k.value.value is NOT_GIVEN[k.arg]]
    return list(dict.fromkeys(found))


def _own_folder_paths(tree: ast.Module) -> set[int]:
    """The `sys.path` in each sys.path.insert(0, <the test's own folder>). Tests are often written with that line, and
    it changes nothing: helpers beside a test are found without it."""
    own = {"__file__"}

    def names_own(node: ast.AST) -> bool:       # and names no folder below it, such as HERE / "outputs"
        parts = list(ast.walk(node))
        return (any(isinstance(n, ast.Name) and n.id in own for n in parts)
                and not any(isinstance(n, ast.Constant) and isinstance(n.value, str) for n in parts))

    for node in tree.body:                  # HERE = Path(__file__).parent
        if isinstance(node, ast.Assign) and names_own(node.value):
            own |= {t.id for t in node.targets if isinstance(t, ast.Name)}
    return {id(node.func.value) for node in ast.walk(tree)
            if isinstance(node, ast.Call) and isinstance(node.func, ast.Attribute)
            and node.func.attr in ("insert", "append") and any(names_own(a) for a in node.args)}


def _text_problems(name: str, files: dict[str, str]) -> list[str]:
    """What is wrong with one Python file of a test, from reading it. Raises SyntaxError."""
    text = files[name]
    found = _not_allowed(text)
    problems = [f"{name} uses {', '.join(found)}. A test runs programs and the maker's code only with made.run, "
                "made.call or made.calls, and opens no pickles."] if found else []
    helpers = [body for other, body in files.items() if not _is_test_name(other)]
    if _is_test_name(name) and not any(re.search(r"""["']pass["']""", body) for body in (text, *helpers)):
        problems.append(f"{name} never prints its last line {LAST_LINE}.")
    return problems




def _check(files: dict[str, str]) -> list[dict]:
    """One item per .py file of a part, in name order."""
    items = []
    for name in sorted(n for n in files if n.endswith(".py")):
        item = {"name": name, "problems": [], "syntax_error": None, "line": None, "imports": []}
        try:
            item["problems"] = _text_problems(name, files)
            item["imports"] = sorted(_imported_modules(files[name]))
        except SyntaxError as exc:
            item["syntax_error"] = exc.msg
            item["line"] = exc.lineno
        items.append(item)
    return items


def main() -> int:
    request = json.load(sys.stdin)
    answer = []
    for part in request["parts"]:
        answer += _check(part["files"])
    print(json.dumps(answer))
    return 0


if __name__ == "__main__":
    sys.exit(main())
