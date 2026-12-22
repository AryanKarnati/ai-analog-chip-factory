"""Plain sentences for an agent service that could not work: a usage limit, a missing login, an outage, no network.

A failed call that is "away" is not a failed try. The task loop holds the order and tries again later (DESIGN §5.5 E).
Both the Claude Code and the command backend use these checks.
"""
from __future__ import annotations

import re

AWAY_STATUSES = frozenset({401, 403, 408, 429, 500, 502, 503, 504, 529})

# Each sentence names the service that is away ({who}) or its app ({app}); the login sentence says how to fix it.
LIMIT_MESSAGE = "{who}'s usage limit is reached."
LOGIN_MESSAGE = "{app} is not logged in. Run `{program}` once and log in."
BUSY_MESSAGE = "{who} is overloaded right now."
NETWORK_MESSAGE = "{who} could not be reached."

_TEXT_RULES = [
    (LOGIN_MESSAGE, re.compile(
        r"not logged in|please run /login|invalid api key|authentication", re.IGNORECASE)),
    (LIMIT_MESSAGE, re.compile(
        r"usage limit|limit reached|hit your .{0,40}limit|rate limit|credit balance", re.IGNORECASE)),
    (BUSY_MESSAGE, re.compile(r"overloaded", re.IGNORECASE)),
    (NETWORK_MESSAGE, re.compile(
        r"connection error|econnrefused|enotfound|network error", re.IGNORECASE)),
]

_STATUS_MESSAGES = {
    401: LOGIN_MESSAGE,
    403: LOGIN_MESSAGE,
    408: NETWORK_MESSAGE,
    429: LIMIT_MESSAGE,
    500: BUSY_MESSAGE,
    502: BUSY_MESSAGE,
    503: BUSY_MESSAGE,
    504: BUSY_MESSAGE,
    529: BUSY_MESSAGE,
}


def away_reason(text: str = "", status=None, rate_rejected: bool = False, who: str = "Claude",
                program: str = "claude") -> str | None:
    """The sentence for a person when the service could not work, or None when the failure is the call's own.

    text: the error text (result text or stderr). status: the API's HTTP status, if any. rate_rejected: the last
    rate-limit event said "rejected". who: the service's name for the sentence. program: its command.
    """
    message = _message(text or "", status, rate_rejected)
    app = "Claude Code" if who == "Claude" else who
    return message.format(who=who, app=app, program=program) if message else None


def _message(text: str, status, rate_rejected: bool) -> str | None:
    for message, pattern in _TEXT_RULES:
        if pattern.search(text):
            return message
    try:
        code = int(status) if status is not None else None
    except (TypeError, ValueError):
        code = None
    if code in AWAY_STATUSES:
        return _STATUS_MESSAGES[code]
    if rate_rejected:
        return LIMIT_MESSAGE
    return None


def first_sentence(text: str, n: int = 160) -> str:
    """The start of an error message, on one line, for a person when no plain sentence fits."""
    return " ".join(str(text or "").split())[:n] or "The agent failed."
