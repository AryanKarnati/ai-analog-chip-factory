"""Claude Code backend: runs the local `claude` CLI under the user's Claude login (no API key).

The prompt goes on stdin, the working folder is the cwd, and every stream-json line is kept in
<workdir>/transcript.jsonl. A watchdog kills the whole process group when the time limit passes or when the
call's cancel event is set (the lease was lost). The group is killed whenever the call ends, even if the main
process has already exited, because a grandchild may still hold stdout open.

Least privilege (DESIGN §5.5 K): every call runs with --permission-mode dontAsk and a private --settings file.
Its allow rules name only the tools the role needs; its deny rules keep the agent out of the call's denied paths
and the person's secret paths. With the sandbox (bwrap and socat) reading is an allow-list: the agent's own folder,
the system's programs, and for its shell the call's read_paths. Anything not allowed is refused without asking.

A service that cannot work (usage limit, login, outage, no network) is not a failed try: the result comes back
with unavailable=True (DESIGN §5.5 E).
"""
from __future__ import annotations

import json
import os
import queue
import signal
import subprocess
import tempfile
import threading
import time
from pathlib import Path
from typing import Callable

from factory.backends._away import away_reason
from factory.contracts import SANDBOX_MODES, AgentCall, AgentConfig, AgentResult, Settings

_TOOLS_WRITE = "Bash,Read,Write,Edit,Glob,Grep"   # maker and checker
_TOOLS_READ = "Read,Glob,Grep"                    # red team reads files, runs nothing
_TOOLS_NONE = ""                                  # council answers only
_WEB_TOOLS = ["WebSearch", "WebFetch"]
_WEB_ROLES = ("maker", "checker", "redteam")
_WATCH_EVERY_S = 0.5        # how often the watchdog checks the deadline and the cancel event
_STRAGGLER_GRACE_S = 2.0    # after the main process exits, wait this long for stdout to close
_MIN_BUDGET_USD = 0.01
NOT_INSTALLED = "Claude Code is not installed."


def _tools_for(call: AgentCall) -> str:
    if call.role in ("maker", "checker"):
        base = _TOOLS_WRITE
    elif call.role == "redteam":
        base = _TOOLS_READ
    else:
        return _TOOLS_NONE
    if call.web and call.role in _WEB_ROLES:
        base += "," + ",".join(_WEB_TOOLS)
    return base


def _allow_rules(call: AgentCall) -> list[str]:
    """Permission rules that let the role work. Anything not listed is refused (dontAsk)."""
    if call.role in ("maker", "checker"):
        rules = ["Bash", "Read", "Glob", "Grep", f"Edit(/{_abs(call.workdir)}/**)"]
    elif call.role == "redteam":
        rules = ["Read", "Glob", "Grep"]
    else:
        rules = []
    if call.web and call.role in _WEB_ROLES:
        rules += list(_WEB_TOOLS)
    return rules


def _short(text: str, n: int = 120) -> str:
    return " ".join(str(text).split())[:n]


SANDBOX_MISSING = "The sandbox is required but bubblewrap and socat are not installed."
SOCKETS = "/run"            # where the computer's services listen; Claude Code's own read block leaves it open


def sandbox_available() -> bool:
    """True when machine.sandbox_available() says bubblewrap and socat both work here."""
    from factory import machine
    return bool(machine.sandbox_available())


def _abs(path) -> str:
    return str(Path(path).resolve())


def _denied(call: AgentCall) -> list[str]:
    """The call's denied paths and the person's secret paths, without repeats, in order."""
    from factory import machine
    return list(dict.fromkeys([*call.deny_paths, *machine.secret_paths()]))


def _deny_rules(deny_paths: list) -> list[str]:
    """Claude Code permission rules that keep the agent out of each path.

    Every path gets Read and Edit on itself and on everything under it. A folder may not exist yet when the call
    starts (a checker folder is made later), so the folder rule is never left out. An existing regular file gets only
    the rules on itself. An absolute path /a/b becomes //a/b in the rule.
    """
    rules: list[str] = []
    for raw in deny_paths:
        p = _abs(raw).rstrip("/")
        rules += [f"Read(/{p})", f"Edit(/{p})"]
        if not Path(p).is_file():
            rules += [f"Read(/{p}/**)", f"Edit(/{p}/**)"]
    return rules


def _write_settings_file(settings: dict) -> str:
    """Write the --settings JSON to a private temp file (mode 0600) and return its path. Never in the call's folder.

    The caller deletes it when the call ends. A failed write removes the file before the error goes up.
    """
    fd, path = tempfile.mkstemp(prefix="factory-claude-settings-", suffix=".json")
    try:
        os.chmod(path, 0o600)
        with os.fdopen(fd, "w", encoding="utf-8") as f:
            json.dump(settings, f)
    except BaseException:
        Path(path).unlink(missing_ok=True)
        raise
    return path


def _settings_for(call: AgentCall, mode: str, sandbox_domains: list[str]) -> dict:
    """The --settings object for one call: allow and deny rules, and the sandbox block when it applies."""
    denied = _denied(call)
    settings: dict = {"permissions": {"allow": _allow_rules(call), "deny": _deny_rules(denied)}}
    if mode != "off" and sandbox_available():
        settings["permissions"]["blockReadsOutsideWorkingDirectories"] = True      # Claude Code 2.1.257 or later
        from factory import machine
        # a council seat may read nothing and has no shell, so it gets no launchers either
        shown = [*call.read_paths, machine.AGENT_BIN] if call.read_paths else []
        readable = list(dict.fromkeys(p for raw in shown for p in (str(raw), _abs(raw))))
        shut = [_abs(p) for p in denied]
        if not any(Path(p).is_relative_to(SOCKETS) for p in (_abs(call.workdir), *readable)):
            shut.append(SOCKETS)
        settings["sandbox"] = {
            "enabled": True,
            "autoAllowBashIfSandboxed": True,
            "allowUnsandboxedCommands": False,
            "failIfUnavailable": True,
            "filesystem": {"denyRead": shut, "allowRead": readable},
            "network": {"allowedDomains": list(sandbox_domains)},
        }
    return settings


def _rejected(rate: dict | None) -> bool:
    return bool(rate) and rate.get("status") == "rejected"


def _retry_at(rate: dict | None) -> float | None:
    """The unix time a rejected rate limit resets, or None when the service did not say."""
    if not _rejected(rate):
        return None
    try:
        return float(rate["resetsAt"])
    except (KeyError, TypeError, ValueError):
        return None


class ClaudeCodeBackend:
    name = "claude-code"

    def __init__(self, cfg: AgentConfig, settings: Settings):
        self.cfg = cfg
        self.settings = settings
        self.family = cfg.family

    def _argv(self, exe: str, call: AgentCall, settings_path: str) -> list[str]:
        argv = [
            exe, "-p",
            "--output-format", "stream-json",
            "--verbose",
            "--model", call.model or self.cfg.model or "opus",
            "--permission-mode", "dontAsk",
            "--safe-mode",
            "--no-session-persistence",
            "--tools", _tools_for(call),
        ]
        if call.schema:
            argv += ["--json-schema", json.dumps(call.schema)]
        if call.max_budget_usd is not None:
            argv += ["--max-budget-usd", f"{max(_MIN_BUDGET_USD, call.max_budget_usd):.2f}"]
        if self.cfg.effort:
            argv += ["--effort", self.cfg.effort]
        argv += ["--settings", settings_path]
        return argv

    def run(self, call: AgentCall, on_event: Callable[[str], None] | None = None) -> AgentResult:
        from factory import machine

        workdir = Path(call.workdir)
        workdir.mkdir(parents=True, exist_ok=True)
        transcript = workdir / "transcript.jsonl"

        mode = self.settings.sandbox if self.settings.sandbox in SANDBOX_MODES else "auto"
        if mode == "required" and not sandbox_available():
            return AgentResult(ok=False, error=SANDBOX_MISSING, transcript_path=str(transcript))
        settings = _settings_for(call, mode, self.settings.sandbox_domains)

        exe = machine.which(os.environ.get("CLAUDE_CODE_BIN", "claude"))
        if exe is None:
            return AgentResult(ok=False, unavailable=True, error=NOT_INSTALLED, transcript_path=str(transcript))

        # The settings go to a private file, not the command line. It is deleted when the call ends, however it ends.
        settings_path = _write_settings_file(settings)
        try:
            return self._execute(call, exe, transcript, settings_path, on_event)
        finally:
            Path(settings_path).unlink(missing_ok=True)

    def _execute(self, call: AgentCall, exe: str, transcript: Path, settings_path: str,
                 on_event: Callable[[str], None] | None) -> AgentResult:
        from factory import machine

        started = time.monotonic()
        workdir = Path(call.workdir)
        argv = self._argv(exe, call, settings_path)
        try:
            proc = subprocess.Popen(
                argv,
                cwd=str(workdir),
                env=machine.agent_env(),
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

        finished = threading.Event()   # set when this call is over; stops the watchdog
        timed_out = threading.Event()
        cancelled = threading.Event()
        deadline = started + call.timeout_s

        def _kill_group() -> None:
            # Always the group, never only the main process: a grandchild may keep stdout open.
            try:
                os.killpg(proc.pid, signal.SIGKILL)
            except OSError:
                pass  # the group is already gone

        def _watch() -> None:
            while not finished.is_set():
                if call.cancel is not None and call.cancel.is_set():
                    cancelled.set()
                    _kill_group()
                    return
                if time.monotonic() >= deadline:
                    timed_out.set()
                    _kill_group()
                    return
                finished.wait(_WATCH_EVERY_S)

        watchdog = threading.Thread(target=_watch, name="claude-code-watchdog", daemon=True)
        watchdog.start()

        # The stdout reader is a thread, so the loop below can always give up on it.
        lines: queue.Queue = queue.Queue()

        def _read_stdout() -> None:
            try:
                for raw in proc.stdout:
                    lines.put(raw)
            except Exception:
                pass  # a closed or broken pipe ends the stream
            finally:
                lines.put(None)

        stderr_chunks: list[str] = []

        def _drain_stderr() -> None:
            try:
                stderr_chunks.append(proc.stderr.read())
            except Exception:
                pass

        reader = threading.Thread(target=_read_stdout, name="claude-code-stdout", daemon=True)
        err_thread = threading.Thread(target=_drain_stderr, name="claude-code-stderr", daemon=True)
        reader.start()
        err_thread.start()

        result_event: dict | None = None
        last_rate: dict | None = None
        gone_at: float | None = None
        try:
            try:
                proc.stdin.write(call.prompt)
                proc.stdin.close()
            except (BrokenPipeError, OSError):
                pass  # the process died early; the exit status explains it below

            with open(transcript, "a", encoding="utf-8") as log:
                while True:
                    try:
                        raw = lines.get(timeout=_WATCH_EVERY_S)
                    except queue.Empty:
                        if proc.poll() is not None:
                            if gone_at is None:
                                gone_at = time.monotonic()
                            if time.monotonic() - gone_at > _STRAGGLER_GRACE_S:
                                break  # the main process left and nothing else is writing
                        continue
                    if raw is None:
                        break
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
                    if event.get("type") == "rate_limit_event":
                        info = event.get("rate_limit_info")
                        last_rate = info if isinstance(info, dict) else None
                        continue
                    if on_event is not None:
                        try:
                            texts = self._describe(event)
                        except Exception:
                            texts = []
                        for text in texts:
                            try:
                                on_event(text)
                            except Exception:
                                pass  # a broken listener must not strand the process
                    if event.get("type") == "result":
                        result_event = event
        finally:
            finished.set()
            _kill_group()  # no process of this call outlives the call
            try:
                proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                pass
            reader.join(timeout=5)
            err_thread.join(timeout=5)
            if not reader.is_alive():
                proc.stdout.close()
            if not err_thread.is_alive():
                proc.stderr.close()
            try:
                proc.stdin.close()
            except Exception:
                pass
            watchdog.join(timeout=1)

        stderr_text = "".join(stderr_chunks)
        duration = time.monotonic() - started

        if cancelled.is_set():
            return AgentResult(
                ok=False,
                error="cancelled: the lease was lost",
                duration_s=duration,
                transcript_path=str(transcript),
            )

        if timed_out.is_set():
            return AgentResult(
                ok=False,
                error=f"timed out after {call.timeout_s:g} s",
                duration_s=duration,
                transcript_path=str(transcript),
            )

        if result_event is None:
            reason = away_reason(stderr_text, rate_rejected=_rejected(last_rate))
            if reason:
                return AgentResult(
                    ok=False, unavailable=True, error=reason, retry_at=_retry_at(last_rate),
                    duration_s=duration, transcript_path=str(transcript),
                )
            tail = stderr_text[-2000:] if stderr_text else "(no stderr)"
            return AgentResult(
                ok=False,
                error=f"Claude Code exit {proc.returncode} with no result event: {tail}",
                duration_s=duration,
                transcript_path=str(transcript),
            )

        return self._result(call, result_event, duration, str(transcript), last_rate, stderr_text)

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

    def _result(self, call: AgentCall, event: dict, duration: float, transcript: str,
                last_rate: dict | None = None, stderr_text: str = "") -> AgentResult:
        is_error = bool(event.get("is_error"))
        subtype = event.get("subtype")
        text = event.get("result") or ""
        cost = float(event.get("total_cost_usd") or 0.0)
        models = list((event.get("modelUsage") or {}).keys())
        model = models[0] if len(models) == 1 else None

        ok = (not is_error) and subtype == "success"
        error = None
        if not ok:
            # A budget stop is the call's own limit, never the service being away.
            if subtype != "error_max_budget_usd":
                reason = away_reason(f"{text}\n{stderr_text}", event.get("api_error_status"),
                                     rate_rejected=_rejected(last_rate))
                if reason:
                    return AgentResult(
                        ok=False, text=text, cost_usd=cost, duration_s=duration, error=reason,
                        unavailable=True, retry_at=_retry_at(last_rate), transcript_path=transcript,
                        model=model,
                    )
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
