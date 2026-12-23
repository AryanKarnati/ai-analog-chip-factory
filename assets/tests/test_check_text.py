"""Tests for assets/check_text.py: what is wrong with a test's Python text, read by Python's own parser (DESIGN.md
§5.5 I and Y). The texts and their order are the ones crates/agents/src/testrun.rs keeps; the expected values are written here."""
import json
import subprocess
import sys
from pathlib import Path

import pytest

CHECK = Path(__file__).resolve().parents[1] / "check_text.py"
PASS = "import json\nprint(json.dumps({'pass': True}))\n"
LAST_LINE = '{"pass": true or false, "metrics": {...}, "case": "what broke"}'
RULE = ("A test runs programs and the maker's code only with made.run, made.call or made.calls, and opens no "
        "pickles.")


def read(*parts: dict) -> list[dict]:
    """check_text.py on some parts ({name: text} each): its answer, one item per .py file."""
    request = json.dumps({"parts": [{"files": files} for files in parts]})
    done = subprocess.run([sys.executable, str(CHECK)], input=request, text=True, capture_output=True, timeout=60)
    assert done.returncode == 0, done.stderr
    return json.loads(done.stdout)


def test_a_forbidden_import_is_named_with_the_rule_text():
    (item,) = read({"test_a.py": "import subprocess\n" + PASS})
    assert item["name"] == "test_a.py"
    assert item["problems"] == [f"test_a.py uses subprocess. {RULE}"]
    assert item["syntax_error"] is None and item["line"] is None


def test_a_test_that_never_prints_its_verdict_is_named():
    (item,) = read({"test_a.py": "import os\nassert os.listdir(os.environ['FACTORY_OUTPUTS'])\n"})
    assert item["problems"] == [f"test_a.py never prints its last line {LAST_LINE}."]


def test_a_pass_word_in_a_helper_counts_as_the_verdict():
    helper = read({"test_a.py": "from helper import say\nsay(False)\n",
                   "helper.py": "import json, sys\ndef say(ok):\n    print(json.dumps({'pass': ok}))\n    sys.exit(not ok)\n"})
    assert [item["problems"] for item in helper] == [[], []]


def test_a_syntax_error_gives_its_message_and_line():
    (item,) = read({"test_a.py": "x = 1\ndef broken(:\n"})
    assert item == {"name": "test_a.py", "problems": [], "syntax_error": "invalid syntax", "line": 2, "imports": []}


def test_files_are_answered_in_name_order_and_helpers_come_first():
    items = read({"test_b.py": "eval('1')\n" + PASS, "test_a.py": "import os\nos.system('x')\n" + PASS,
                  "helper.py": "x = 1\n"})
    assert [item["name"] for item in items] == ["helper.py", "test_a.py", "test_b.py"]
    assert items[1]["problems"] == [f"test_a.py uses os.system. {RULE}"]
    assert items[2]["problems"] == [f"test_b.py uses eval. {RULE}"]


def test_only_python_files_are_read():
    items = read({"test_a.py": PASS, "data.txt": "import subprocess"})
    assert [item["name"] for item in items] == ["test_a.py"] and items[0]["problems"] == []


def test_the_imports_are_top_level_names_and_relative_ones_are_left_out():
    (item,) = read({"test_a.py": "import importlib.metadata\nfrom . import helper\nimport numpy as np, torch.nn\n" + PASS})
    assert item["imports"] == ["importlib", "json", "numpy", "torch"]
    assert item["problems"] == []


def test_a_helper_of_one_part_is_not_a_helper_of_another():
    open_part = {"test_a.py": "from helper import say\nsay(False)\n",
                 "helper.py": "import json, sys\nprint(json.dumps({'pass': False}))\n"}
    hidden_part = {"test_b.py": "import subprocess\n" + PASS}
    items = read(open_part, hidden_part)
    assert [item["problems"] for item in items] == [[], [f"test_b.py uses subprocess. {RULE}"]] or \
        [item["problems"] for item in items] == [[], [], [f"test_b.py uses subprocess. {RULE}"]]
    assert [item["name"] for item in items][-1] == "test_b.py"


@pytest.mark.parametrize("text, named", [
    ("load = lambda *a, **k: 0; load('outputs/a.npy', allow_pickle=True)\n", "allow_pickle=True"),
    ("from concurrent.futures import ProcessPoolExecutor\n", "ProcessPoolExecutor"),
    ("import os; os._exit(0)\n", "os._exit"),
])
def test_the_refused_uses_are_named_as_the_factory_names_them(text, named):
    (item,) = read({"test_a.py": text + PASS})
    assert item["problems"] == [f"test_a.py uses {named}. {RULE}"]


def test_ordinary_code_is_left_alone():
    script = ("import json, os, re, sys\nclass Model:\n    def eval(self): return self\nModel().eval()\n"
              "re.compile('x')\nos.path.join('a', 'b')\nsys.path.insert(0, os.path.dirname(__file__))\n" + PASS)
    (item,) = read({"test_a.py": script})
    assert item["problems"] == []
