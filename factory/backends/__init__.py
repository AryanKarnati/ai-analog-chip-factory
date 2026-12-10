"""Agent backends. `make_backend` picks one from an AgentConfig's type."""
from __future__ import annotations

from factory.contracts import AgentBackend, AgentConfig, Settings

from .claude_code import ClaudeCodeBackend
from .command import CommandBackend
from .dryrun import DryRunBackend

__all__ = ["make_backend", "ClaudeCodeBackend", "CommandBackend", "DryRunBackend"]


def make_backend(cfg: AgentConfig, settings: Settings) -> AgentBackend:
    kind = cfg.type
    if kind == "dryrun":
        return DryRunBackend(cfg, settings)
    if kind == "claude-code":
        return ClaudeCodeBackend(cfg, settings)
    if kind == "command":
        return CommandBackend(cfg, settings)
    raise ValueError(f"unknown agent backend type {kind!r} (expected dryrun, claude-code or command)")
