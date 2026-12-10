#!/usr/bin/env python3
"""A fake `claude` executable for tests. It never calls a model.

It mimics `claude -p --output-format stream-json`. Environment variables:
  FAKE_CLAUDE_MODE    ok (default) | error | noresult | sleep | grandchild
                      sleep: prints one assistant line, then sleeps 30 s without a result
                      grandchild: starts a `sleep 30` child that inherits stdout, then answers normally
  FAKE_CLAUDE_OUTPUT  JSON text used as structured_output in ok mode (default {"ok": true})
  FAKE_CLAUDE_LOG     if set, a JSON line {"argv", "cwd", "pid"} is appended to this file. When argv has
                      --settings <file>, the line also has "settings" (the file's JSON, read now, because the
                      backend deletes the file when the call ends) and "settings_mode" (the file's permission bits)
"""
import json
import os
import subprocess
import sys
import time


def emit(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()


def main():
    log = os.environ.get("FAKE_CLAUDE_LOG")
    if log:
        record = {"argv": sys.argv[1:], "cwd": os.getcwd(), "pid": os.getpid()}
        if "--settings" in sys.argv:
            path = sys.argv[sys.argv.index("--settings") + 1]
            with open(path, encoding="utf-8") as f:
                record["settings"] = json.load(f)
            record["settings_mode"] = oct(os.stat(path).st_mode & 0o777)
        with open(log, "a", encoding="utf-8") as f:
            f.write(json.dumps(record) + "\n")

    sys.stdin.read()  # the prompt arrives on stdin
    mode = os.environ.get("FAKE_CLAUDE_MODE", "ok")

    if mode == "noresult":
        sys.stderr.write("fake claude: something went wrong before any result\n")
        sys.stderr.flush()
        return 3

    if mode == "sleep":
        emit({"type": "system", "subtype": "init", "session_id": "fake"})
        emit({"type": "assistant", "message": {"content": [{"type": "text", "text": "Sleeping for a while."}]}})
        time.sleep(30)
        return 0

    emit({"type": "system", "subtype": "init", "session_id": "fake", "model": "claude-opus-5-5"})
    emit({
        "type": "assistant",
        "message": {"content": [
            {"type": "tool_use", "id": "t1", "name": "Bash", "input": {"command": "ls outputs"}},
            {"type": "text", "text": "Listing the outputs folder."},
        ]},
    })

    if mode == "grandchild":
        # Inherits stdout, so the stream stays open after this process has printed its result and exited.
        subprocess.Popen(["sleep", "30"])

    if mode == "error":
        emit({
            "type": "result", "subtype": "error_during_execution", "is_error": True,
            "result": "fake failure", "total_cost_usd": 0.004,
        })
        return 0

    output_text = os.environ.get("FAKE_CLAUDE_OUTPUT", '{"ok": true}')
    emit({
        "type": "result",
        "subtype": "success",
        "is_error": False,
        "result": "done",
        "total_cost_usd": 0.0123,
        "structured_output": json.loads(output_text),
        "modelUsage": {"claude-opus-5-5": {}},
    })
    return 0


if __name__ == "__main__":
    sys.exit(main())
