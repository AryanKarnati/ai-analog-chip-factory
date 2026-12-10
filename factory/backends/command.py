"""Command backend: runs any other model family's CLI from an argv template.

cfg.command is an argv list. Each item may contain {prompt_file}, {workdir}, {model} and {schema_file},
which are filled in. The command runs with cwd = workdir. The answer is the last line of stdout that
parses as a JSON object.
"""
from __future__ import annotations

import json
import subprocess
import time
from pathlib import Path
from typing import Callable

from factory.contracts import AgentCall, AgentConfig, AgentResult, Settings


class CommandBackend:
    name = "command"

    def __init__(self, cfg: AgentConfig, settings: Settings):
        self.cfg = cfg
        self.settings = settings
        self.family = cfg.family

    def run(self, call: AgentCall, on_event: Callable[[str], None] | None = None) -> AgentResult:
        started = time.monotonic()
        workdir = Path(call.workdir)
        workdir.mkdir(parents=True, exist_ok=True)

        if not self.cfg.command:
            return AgentResult(ok=False, error="command backend has no cfg.command")

        prompt_file = workdir / "prompt.txt"
        schema_file = workdir / "schema.json"
        prompt_file.write_text(call.prompt, encoding="utf-8")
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
            proc = subprocess.run(
                argv,
                cwd=str(workdir),
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
                timeout=call.timeout_s,
            )
        except subprocess.TimeoutExpired as e:
            partial = e.stdout if isinstance(e.stdout, str) else ""
            transcript.write_text(partial, encoding="utf-8")
            return AgentResult(
                ok=False,
                error=f"timed out after {call.timeout_s:g} s",
                duration_s=time.monotonic() - started,
                transcript_path=str(transcript),
            )
        except OSError as e:
            return AgentResult(
                ok=False,
                error=f"could not run command: {e}",
                duration_s=time.monotonic() - started,
            )

        transcript.write_text(proc.stdout or "", encoding="utf-8")
        data = None
        for line in reversed((proc.stdout or "").splitlines()):
            line = line.strip()
            if not line.startswith("{"):
                continue
            try:
                parsed = json.loads(line)
            except json.JSONDecodeError:
                continue
            if isinstance(parsed, dict):
                data = parsed
                break

        duration = time.monotonic() - started
        if data is None:
            tail = (proc.stderr or "")[-2000:] or (proc.stdout or "")[-2000:]
            return AgentResult(
                ok=False,
                error=f"no JSON object in command output (exit {proc.returncode}): {tail}",
                duration_s=duration,
                transcript_path=str(transcript),
            )

        error = None if proc.returncode == 0 else f"command exit {proc.returncode}: {(proc.stderr or '')[-2000:]}"
        return AgentResult(
            ok=True,
            data=data,
            text=(proc.stdout or "").strip(),
            duration_s=duration,
            error=error,
            transcript_path=str(transcript),
            model=call.model or self.cfg.model,
        )
