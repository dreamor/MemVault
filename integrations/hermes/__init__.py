"""MemVault plugin for Hermes Agent — shared memory for AI agents.

Hermes 0.20+ loads a directory plugin by importing ``__init__.py`` and calling
``register(ctx)``.  This module registers two supported lifecycle hooks:

* ``pre_llm_call`` — recall once per Hermes session and return
  ``{"context": "..."}``; Hermes appends that context to the current user
  message (never the system prompt).
* ``on_session_end`` — optional, opt-in extraction.  Hermes fires this at the
  end of every turn, so the plugin reads the turn's messages from Hermes'
  canonical ``state.db`` and posts only the new rows to MemVault's extractor.

Everything goes through the local MemVault REST backend using the Python
standard library only.  When no backend answers, every call degrades to a
no-op and Hermes keeps working.

Install from the repository subdirectory with Hermes' plugin manager::

    hermes plugins install dreamor/memvault/integrations/hermes --enable

The trailing path is Hermes' supported ``owner/repo/<subdirectory>`` form.
Manual copy into ``$HERMES_HOME/plugins/memvault/`` remains an air-gapped
fallback, followed by ``hermes plugins enable memvault``.

Environment (also readable from ``~/.hermes/.env``):

* ``MEMVAULT_HTTP_URL`` — default ``http://127.0.0.1:3777``.
* ``MEMVAULT_AGENT_ID`` — default ``hermes``.
* ``MEMVAULT_API_KEY`` — optional ``x-memvault-api-key`` for keyed agents.
* ``MEMVAULT_HOOK_EXTRACT=1`` — enable turn-end extraction (default off).
* ``MEMVAULT_HOOK_EXTRACT_MAX_MESSAGES`` — per-run cap (default 80).
* ``MEMVAULT_TIMEOUT`` — request timeout seconds (default 5).
* ``MEMVAULT_HERMES_HOME`` — test/advanced override for locating ``state.db``.
"""

from __future__ import annotations

import json
import os
import sqlite3
import threading
import urllib.request
from pathlib import Path
from typing import Any, Iterable

BASE = os.environ.get("MEMVAULT_HTTP_URL", "http://127.0.0.1:3777")
AGENT = os.environ.get("MEMVAULT_AGENT_ID", "hermes")
EXTRACT = os.environ.get("MEMVAULT_HOOK_EXTRACT", "0") == "1"
TIMEOUT = float(os.environ.get("MEMVAULT_TIMEOUT", "5"))
MAX_TRANSCRIPT_BYTES = 200_000
MAX_EXTRACT_MESSAGES = max(
    1, int(os.environ.get("MEMVAULT_HOOK_EXTRACT_MAX_MESSAGES", "80") or 80)
)


def _request_headers() -> dict[str, str]:
    headers = {
        "content-type": "application/json",
        "x-memvault-agent-id": AGENT,
    }
    # Read lazily so a key provisioned after Hermes starts still takes effect.
    api_key = os.environ.get("MEMVAULT_API_KEY", "")
    if api_key:
        headers["x-memvault-api-key"] = api_key
    return headers


def _post(path: str, payload: dict[str, Any]) -> str | None:
    """POST JSON, returning the body on success and ``None`` on any failure."""
    try:
        req = urllib.request.Request(
            f"{BASE}{path}",
            data=json.dumps(payload).encode("utf-8"),
            headers=_request_headers(),
            method="POST",
        )
        with urllib.request.urlopen(req, timeout=TIMEOUT) as resp:
            return resp.read().decode("utf-8", errors="replace")
    except Exception:
        return None


def _session_of(kwargs: dict[str, Any]) -> str | None:
    """Extract Hermes' session id from hook keyword arguments."""
    for key in ("session_id", "sessionId", "id"):
        value = kwargs.get(key)
        if isinstance(value, str) and value:
            return value
    return None


def _hermes_home() -> Path:
    """Resolve the active Hermes home without importing private internals."""
    override = os.environ.get("MEMVAULT_HERMES_HOME", "").strip()
    if override:
        return Path(override).expanduser()
    try:
        from hermes_constants import get_hermes_home  # type: ignore[import-not-found]

        return Path(get_hermes_home())
    except Exception:
        env_home = os.environ.get("HERMES_HOME", "").strip()
        if env_home:
            return Path(env_home).expanduser()
        return Path.home() / ".hermes"


def _state_db_path() -> Path:
    return _hermes_home() / "state.db"


def _content_text(content: Any) -> str:
    """Flatten Hermes' stored message content to plain text."""
    if isinstance(content, str):
        text = content.strip()
        # Hermes JSON-encodes multimodal content before storing it in SQLite.
        if text.startswith(("[", "{")):
            try:
                decoded = json.loads(text)
            except Exception:
                return text
            if isinstance(decoded, (list, dict)):
                return _content_text(decoded)
        return text
    if isinstance(content, list):
        parts: list[str] = []
        for part in content:
            if isinstance(part, str):
                parts.append(part)
            elif isinstance(part, dict):
                text = part.get("text") or part.get("content")
                if isinstance(text, str) and text.strip():
                    parts.append(text.strip())
                elif part.get("type") in {"image", "image_url", "input_image"}:
                    parts.append("[image]")
        return "\n".join(parts).strip()
    if isinstance(content, dict):
        text = content.get("text") or content.get("content")
        return text.strip() if isinstance(text, str) else ""
    return ""


def _read_messages(
    session_id: str, after_id: int = 0, limit: int = MAX_EXTRACT_MESSAGES
) -> tuple[list[tuple[int, str, str]], int]:
    """Read new user/assistant rows from Hermes' canonical ``state.db``.

    ``after_id <= 0`` returns the newest ``limit`` rows (oldest-first).  A
    positive cursor returns the next rows after it.  Any missing table,
    locked database, or schema mismatch is a best-effort empty read.
    """
    path = _state_db_path()
    if not path.is_file():
        return [], 0
    try:
        conn = sqlite3.connect(f"file:{path}?mode=ro", uri=True, timeout=2.0)
        conn.row_factory = sqlite3.Row
        try:
            if after_id > 0:
                rows = conn.execute(
                    """
                    SELECT id, role, content FROM messages
                    WHERE session_id = ? AND id > ? AND active = 1
                      AND role IN ('user', 'assistant')
                      AND content IS NOT NULL AND content != ''
                    ORDER BY id ASC LIMIT ?
                    """,
                    (session_id, after_id, limit),
                ).fetchall()
            else:
                rows = list(
                    reversed(
                        conn.execute(
                            """
                            SELECT id, role, content FROM messages
                            WHERE session_id = ? AND active = 1
                              AND role IN ('user', 'assistant')
                              AND content IS NOT NULL AND content != ''
                            ORDER BY id DESC LIMIT ?
                            """,
                            (session_id, limit),
                        ).fetchall()
                    )
                )
        finally:
            conn.close()
    except sqlite3.Error:
        return [], 0

    out: list[tuple[int, str, str]] = []
    max_id = after_id
    for row in rows:
        text = _content_text(row["content"])
        if not text:
            continue
        row_id = int(row["id"])
        out.append((row_id, str(row["role"]), text))
        if row_id > max_id:
            max_id = row_id
    return out, max_id


def _cap_tail(text: str, max_bytes: int) -> str:
    if len(text.encode("utf-8")) <= max_bytes:
        return text
    tail = text.encode("utf-8")[-max_bytes:].decode("utf-8", errors="ignore")
    return f"…{tail}"


def _format_transcript(rows: Iterable[tuple[int, str, str]]) -> str:
    parts: list[str] = []
    for _, role, content in rows:
        label = "User" if role == "user" else "Assistant"
        parts.append(f"{label}: {content}")
    return _cap_tail("\n\n".join(parts).strip(), MAX_TRANSCRIPT_BYTES)


class MemVaultPlugin:
    """Stateful hook implementation shared by the ``register(ctx)`` entry point."""

    name = "memvault"

    def __init__(self) -> None:
        self._lock = threading.Lock()
        self._injected_sessions: set[str] = set()
        # session_id -> last state.db message id already sent to /api/extract.
        self._extract_cursors: dict[str, int] = {}

    def pre_llm_call(self, **kwargs: Any) -> dict[str, str] | None:
        """Recall once per session and return Hermes' context payload."""
        session_id = _session_of(kwargs)
        if session_id:
            with self._lock:
                if session_id in self._injected_sessions:
                    return None

        user_message = kwargs.get("user_message")
        if isinstance(user_message, str) and user_message.strip().startswith("/"):
            # Slash commands are host control, not a memory-recall turn.
            return None

        text = _post("/api/session?output=plain", {"agent_id": AGENT})
        if text is None:
            # Backend failure: do not mark the session, so a later turn retries.
            return None

        if session_id:
            with self._lock:
                self._injected_sessions.add(session_id)
                # The current user row is persisted after pre_llm_call; this
                # cursor makes turn-end extraction pick up the whole turn.
                self._extract_cursors.setdefault(
                    session_id, _read_messages(session_id, limit=1)[1]
                )

        text = text.strip()
        return {"context": text} if text else None

    def on_session_end(self, **kwargs: Any) -> int | None:
        """Opt-in per-turn extraction from Hermes' canonical ``state.db``."""
        if not EXTRACT:
            return None
        session_id = _session_of(kwargs)
        if not session_id:
            return None

        with self._lock:
            cursor = self._extract_cursors.get(session_id)
        rows, max_id = _read_messages(
            session_id,
            after_id=cursor or 0,
            limit=MAX_EXTRACT_MESSAGES,
        )
        if not rows:
            return None
        transcript = _format_transcript(rows)
        if not transcript:
            return None

        saved = self.extract_session(transcript)
        if saved is not None:
            with self._lock:
                self._extract_cursors[session_id] = max_id
        return saved

    def extract_session(self, transcript: str) -> int | None:
        """Push raw transcript text to MemVault's extractor.

        Returns the number of drafts persisted to the review inbox, or ``None``
        when extraction is disabled or the HTTP call failed.
        """
        if not EXTRACT:
            return None
        body = _post(
            "/api/extract",
            {
                "text": transcript[-MAX_TRANSCRIPT_BYTES:],
                "agent_id": AGENT,
                # Provenance is recorded from source_id, not agent_id.
                "source_id": AGENT,
                "auto_save": True,
            },
        )
        if body is None:
            return None
        try:
            parsed = json.loads(body)
            # REST responses are wrapped as {ok, data, error}; read the real
            # contract (data.saved_ids), not the old non-existent key.
            if isinstance(parsed, dict) and "ok" in parsed:
                if not parsed.get("ok"):
                    return None
                parsed = parsed.get("data") or {}
            return len(parsed.get("saved_ids", []))
        except Exception:
            return None


_RUNTIME = MemVaultPlugin()


def register(ctx: Any) -> None:
    """Hermes plugin entry point (``plugin.yaml`` + ``register(ctx)``)."""
    ctx.register_hook("pre_llm_call", _RUNTIME.pre_llm_call)
    ctx.register_hook("on_session_end", _RUNTIME.on_session_end)


def extract_session(transcript: str) -> int | None:
    """Manual extraction helper kept for scripts and tests."""
    return _RUNTIME.extract_session(transcript)
