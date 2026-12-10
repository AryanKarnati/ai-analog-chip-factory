"""Claude Code backend: runs the local `claude` CLI under the user's Claude login (no API key).

The prompt goes on stdin, the working folder is the cwd, and every stream-json line is kept in
<workdir>/transcript.jsonl. A watchdog kills the whole process group when the time limit passes.
"""
from __future__ import annotations

import json
import os
import shutil
import signal
import subprocess
import threading
import time
from pathlib import Path
from typing import Callable

from factory.contracts import AgentCall, AgentConfig, AgentResult, Settings

_TOOLS_WRITE = "Bash,Read,Write,Edit,Glob,Grep"   # maker and checker
_TOOLS_READ = "Read,Glob,Grep"                    # red team reads files, runs nothing
_TOOLS_NONE = ""                                  # council answers only


def _tools_for(role: str) -> str:
    if role in ("maker", "checker"):
        return _TOOLS_WRITE
    if role == "redteam":
        return _TOOLS_READ
    return _TOOLS_NONE


def _short(text: str, n: int = 120) -> str:
    return " ".join(str(text).split())[:n]


class ClaudeCodeBackend:
    name = "claude-code"

    def __init__(self, cfg: AgentConfig, settings: Settings):
        self.cfg = cfg
        self.settings = settings
        self.family = cfg.family

    def _argv(self, exe: str, call: AgentCall) -> list[str]:
        argv = [
            exe, "-p",
            "--output-format", "stream-json",
            "--verbose",
            "--model", call.model or self.cfg.model or "opus",
            "--permission-mode", "bypassPermissions",
            "--safe-mode",
            "--no-session-persistence",
            "--tools", _tools_for(call.role),
        ]
        if call.schema:
            argv += ["--json-schema", json.dumps(call.schema)]
        if call.max_budget_usd is not None:
            argv += ["--max-budget-usd", f"{call.max_budget_usd:.2f}"]
        if self.cfg.effort:
            argv += ["--effort", self.cfg.effort]
        return argv

    def run(self, call: AgentCall, on_event: Callable[[str], None] | None = None) -> AgentResult:
        started = time.monotonic()
        workdir = Path(call.workdir)
        workdir.mkdir(parents=True, exist_ok=True)
        transcript = workdir / "transcript.jsonl"

        exe = shutil.which(os.environ.get("CLAUDE_CODE_BIN", "claude"))
        if exe is None:
            return AgentResult(
                ok=False,
                error="Claude Code CLI not found; install it or set $CLAUDE_CODE_BIN",
                transcript_path=str(transcript),
            )

        argv = self._argv(exe, call)
        try:
            proc = subprocess.Popen(
                argv,
                cwd=str(workdir),
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
                encoding="utf-8",
                errors="replace",
                bufsize=1,
                start_new_session=True,
            )
        except OSError as e:
            return AgentResult(ok=False, error=f"could not start Claude Code: {e}", transcript_path=str(transcript))

        timed_out = threading.Event()

        def _kill() -> None:
            if proc.poll() is None:
                timed_out.set()
                try:
                    os.killpg(proc.pid, signal.SIGKILL)
                except (ProcessLookupError, PermissionError):
                    pass

        watchdog = threading.Timer(call.timeout_s, _kill)
        watchdog.daemon = True

        stderr_chunks: list[str] = []

        def _drain_stderr() -> None:
            stderr_chunks.append(proc.stderr.read())

        err_thread = threading.Thread(target=_drain_stderr, daemon=True)
        err_thread.start()
        watchdog.start()

        result_event: dict | None = None
        try:
            proc.stdin.write(call.prompt)
            proc.stdin.close()
        except (BrokenPipeError, OSError):
            pass  # the process died early; the exit status explains it below

        with open(transcript, "a", encoding="utf-8") as log:
            for raw in proc.stdout:
                line = raw.rstrip("\n")
                if not line.strip():
                    continue
                log.write(line + "\n")
                log.flush()
                try:
                    event = json.loads(line)
                except json.JSONDecodeError:
                    continue
                if not isinstance(event, dict):
                    continue
                if on_event:
                    for text in self._describe(event):
                        on_event(text)
                if event.get("type") == "result":
                    result_event = event

        proc.wait()
        watchdog.cancel()
        err_thread.join(timeout=5)
        stderr_text = "".join(stderr_chunks)
        duration = time.monotonic() - started

        if timed_out.is_set():
            return AgentResult(
                ok=False,
                error=f"timed out after {call.timeout_s:g} s",
                duration_s=duration,
                transcript_path=str(transcript),
            )

        if result_event is None:
            tail = stderr_text[-2000:] if stderr_text else "(no stderr)"
            return AgentResult(
                ok=False,
                error=f"Claude Code exit {proc.returncode} with no result event: {tail}",
                duration_s=duration,
                transcript_path=str(transcript),
            )

        return self._result(call, result_event, duration, str(transcript))

    # ------------------------------------------------------------------ helpers

    @staticmethod
    def _describe(event: dict) -> list[str]:
        """Short readable lines for on_event: tool calls and text from assistant messages."""
        if event.get("type") != "assistant":
            return []
        content = (event.get("message") or {}).get("content") or []
        lines: list[str] = []
        for block in content:
            if not isinstance(block, dict):
                continue
            if block.get("type") == "tool_use":
                inp = block.get("input")
                inp_text = json.dumps(inp, ensure_ascii=False) if isinstance(inp, (dict, list)) else str(inp or "")
                lines.append(f"{block.get('name', 'tool')}: {_short(inp_text)}")
            elif block.get("type") == "text":
                lines.append(_short(block.get("text", "")))
        return [x for x in lines if x]

    def _result(self, call: AgentCall, event: dict, duration: float, transcript: str) -> AgentResult:
        is_error = bool(event.get("is_error"))
        subtype = event.get("subtype")
        text = event.get("result") or ""
        cost = float(event.get("total_cost_usd") or 0.0)
        models = list((event.get("modelUsage") or {}).keys())
        model = models[0] if len(models) == 1 else None

        ok = (not is_error) and subtype == "success"
        error = None
        if not ok:
            error = f"Claude Code finished with subtype {subtype!r}: {str(text)[-2000:]}"

        data = event.get("structured_output")
        if not ok:
            return AgentResult(
                ok=False,
                text=text,
                cost_usd=cost,
                duration_s=duration,
                error=error,
                transcript_path=transcript,
                model=model,
            )
        if call.schema is not None and not isinstance(data, dict):
            return AgentResult(
                ok=False,
                text=text,
                cost_usd=cost,
                duration_s=duration,
                error="no structured output",
                transcript_path=transcript,
                model=model,
            )

        return AgentResult(
            ok=ok,
            data=data if isinstance(data, dict) else None,
            text=text,
            cost_usd=cost,
            duration_s=duration,
            error=error,
            transcript_path=transcript,
            model=model,
        )
