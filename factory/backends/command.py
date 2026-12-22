"""Command backend: runs any other model family's CLI from an argv template.

cfg.command is an argv list. Each item may contain {prompt_file}, {workdir}, {model} and {schema_file},
which are filled in. The command runs with cwd = workdir in its own process group. The answer is the LAST
top-level JSON object found anywhere in stdout (multi-line and inside ```json fences too). The call is ok only when
the exit code is 0 and such an object was found. When the schema is set it is appended to the prompt text.
A non-zero exit whose output says the service is away (usage limit, login, outage) is unavailable, not failed.
"""
from __future__ import annotations

import json
import os
import signal
import subprocess
import time
from pathlib import Path
from typing import Callable

from factory.backends._away import away_reason
from factory.contracts import AgentCall, AgentConfig, AgentResult, Settings

_WATCH_EVERY_S = 0.5
_SCHEMA_NOTE = "Answer with one JSON object matching this schema:\n"


def _last_json_object(text: str) -> dict | None:
    """The last top-level {...} that parses as JSON. Objects nested inside another object are skipped."""
    decoder = json.JSONDecoder()
    found = None
    pos = 0
    while True:
        start = text.find("{", pos)
        if start < 0:
            return found
        try:
            obj, end = decoder.raw_decode(text, start)
        except (json.JSONDecodeError, RecursionError):
            pos = start + 1
            continue
        if isinstance(obj, dict):
            found = obj
        pos = end


class CommandBackend:
    name = "command"

    def __init__(self, cfg: AgentConfig, settings: Settings):
        self.cfg = cfg
        self.settings = settings
        self.family = cfg.family

    def run(self, call: AgentCall, on_event: Callable[[str], None] | None = None) -> AgentResult:
        from factory import machine

        started = time.monotonic()
        workdir = Path(call.workdir)
        workdir.mkdir(parents=True, exist_ok=True)

        if not self.cfg.command:
            return AgentResult(ok=False, error="command backend has no cfg.command")

        prompt_text = call.prompt
        if call.schema:
            prompt_text += "\n\n" + _SCHEMA_NOTE + json.dumps(call.schema)
        prompt_file = workdir / "prompt.txt"
        schema_file = workdir / "schema.json"
        prompt_file.write_text(prompt_text, encoding="utf-8")
        schema_file.write_text(json.dumps(call.schema or {}, indent=2), encoding="utf-8")

        subs = {
            "{prompt_file}": str(prompt_file),
            "{workdir}": str(workdir),
            "{model}": call.model or self.cfg.model or "",
            "{schema_file}": str(schema_file),
        }
        argv = []
        for item in self.cfg.command:
            for key, value in subs.items():
                item = item.replace(key, value)
            argv.append(item)

        transcript = workdir / "transcript.txt"
        try:
            proc = subprocess.Popen(
                argv,
                cwd=str(workdir),
                env=machine.agent_env(),
                stdin=subprocess.DEVNULL,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
                encoding="utf-8",
                errors="replace",
                start_new_session=True,
            )
        except OSError as e:
            return AgentResult(
                ok=False,
                error=f"could not run command: {e}",
                duration_s=time.monotonic() - started,
            )

        deadline = started + call.timeout_s
        cancelled = False
        timed_out = False
        while True:
            try:
                stdout, stderr = proc.communicate(timeout=_WATCH_EVERY_S)
                break
            except subprocess.TimeoutExpired:
                if call.cancel is not None and call.cancel.is_set():
                    cancelled = True
                elif time.monotonic() >= deadline:
                    timed_out = True
                if cancelled or timed_out:
                    self._kill_group(proc)
                    try:
                        stdout, stderr = proc.communicate(timeout=5)
                    except subprocess.TimeoutExpired:
                        stdout, stderr = "", ""
                    break

        stdout = stdout or ""
        stderr = stderr or ""
        transcript.write_text(stdout, encoding="utf-8")
        duration = time.monotonic() - started

        if cancelled:
            return AgentResult(ok=False, error="cancelled: the lease was lost",
                               duration_s=duration, transcript_path=str(transcript))
        if timed_out:
            return AgentResult(ok=False, error=f"timed out after {call.timeout_s:g} s",
                               duration_s=duration, transcript_path=str(transcript))

        data = _last_json_object(stdout)
        if proc.returncode != 0:
            program = Path(argv[0]).name
            reason = away_reason(f"{stderr}\n{stdout}", who=program, program=program)
            if reason:   # the service could not work: held, not a failed try
                return AgentResult(
                    ok=False, unavailable=True, error=reason, data=data, text=stdout.strip(),
                    duration_s=duration, transcript_path=str(transcript),
                )
            return AgentResult(
                ok=False,
                data=data,
                text=stdout.strip(),
                duration_s=duration,
                error=f"command exit {proc.returncode}: {stderr[-2000:]}",
                transcript_path=str(transcript),
            )
        if data is None:
            tail = stderr[-2000:] or stdout[-2000:]
            return AgentResult(
                ok=False,
                error=f"no JSON object in command output: {tail}",
                duration_s=duration,
                transcript_path=str(transcript),
            )
        return AgentResult(
            ok=True,
            data=data,
            text=stdout.strip(),
            duration_s=duration,
            transcript_path=str(transcript),
            model=call.model or self.cfg.model,
        )

    @staticmethod
    def _kill_group(proc: subprocess.Popen) -> None:
        try:
            os.killpg(proc.pid, signal.SIGKILL)
        except OSError:
            pass
