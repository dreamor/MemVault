#!/usr/bin/env python3
"""Prepare private memory-review experiment sessions from Codex rollouts.

This is a local data-preparation tool, not a production extractor. It turns
Codex rollout JSONL into the session schema consumed by
``memory_review_increment.py``:

* keeps user/assistant prose, tool calls and tool results;
* drops developer/system messages and reasoning;
* redacts obvious secrets, emails, IPs and home-directory names;
* refuses to write private output inside the repository by default;
* writes only metadata in the manifest, never raw session text.

The generated `stratum` is a heuristic draft. A human must review it before
the sample is scored, especially for multi-scope sessions.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import re
import shutil
import subprocess
import sys
from collections import Counter
from contextlib import contextmanager
from pathlib import Path, PurePosixPath
from typing import Any, Iterable, Iterator, Sequence, TextIO

try:  # Python 3.14+
    from compression import zstd as _stdlib_zstd
except ImportError:  # pragma: no cover - exercised on older interpreters
    _stdlib_zstd = None

try:
    import zstandard as _zstandard
except ImportError:  # pragma: no cover - optional fallback
    _zstandard = None

sys.path.insert(0, str(Path(__file__).resolve().parent))
import memory_review_increment as mri


REPO_ROOT = Path(__file__).resolve().parents[2]
DEFAULT_REQUIRED_STRATA = (
    "correction",
    "failure_fix_verify",
    "decision_no_error",
    "negative",
    "multi_scope",
)
MAX_PROSE_CHARS = 6000
MAX_TOOL_CHARS = 6000

# (flag name, regex, replacement). Keep these targeted so ordinary code and
# command flags are not mangled.
SECRET_PATTERNS: tuple[tuple[str, re.Pattern[str], str], ...] = (
    ("api_key", re.compile(r"\bsk-[A-Za-z0-9_-]{12,}\b"), "<redacted-api-key>"),
    ("github_token", re.compile(r"\bghp_[A-Za-z0-9]{20,}\b"), "<redacted-token>"),
    ("github_pat", re.compile(r"\bgithub_pat_[A-Za-z0-9_]{20,}\b"), "<redacted-token>"),
    ("aws_key", re.compile(r"\bAKIA[0-9A-Z]{16}\b"), "<redacted-aws-key>"),
    (
        "jwt",
        re.compile(r"\beyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\b"),
        "<redacted-jwt>",
    ),
    ("bearer_token", re.compile(r"(?i)\bBearer\s+[A-Za-z0-9._-]{20,}"), "Bearer <redacted>"),
    (
        "email",
        re.compile(r"\b[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}\b"),
        "<email>",
    ),
    ("ip_address", re.compile(r"(?<![\w.-])(?:\d{1,3}\.){3}\d{1,3}(?![\w.-])"), "<ip>"),
)
PATH_PATTERNS: tuple[tuple[str, re.Pattern[str], str], ...] = (
    ("home_path", re.compile(r"/(?:Users|home)/[^/\s]+"), "~"),
)
EXIT_RE = re.compile(
    r"(?:Process exited with code|exit\s+code|exit\s+status)\s*(-?\d+)", re.IGNORECASE
)
STRONG_CORRECTION_MARKERS = (
    "不对",
    "错了",
    "搞错",
    "不是让你",
    "不是这个意思",
    "更正",
    "纠正",
    "别再",
    "说错",
    "理解错",
    "你误",
    "actually",
    "not what",
    "wrong",
    "instead",
)
STRONG_CORRECTION_RE = re.compile(r"不是.{0,16}而是")


@contextmanager
def _open_rollout_text(path: Path) -> Iterator[TextIO]:
    """Open a plain or zstd-compressed rollout as UTF-8 text."""

    if path.suffix != ".zst":
        with path.open(encoding="utf-8") as stream:
            yield stream
        return

    if _stdlib_zstd is not None:
        with _stdlib_zstd.open(path, "rt", encoding="utf-8") as stream:
            yield stream
        return
    if _zstandard is not None:
        with _zstandard.open(path, "rt", encoding="utf-8") as stream:
            yield stream
        return

    executable = shutil.which("zstd")
    if executable is None:
        raise ValueError(
            "cannot read .jsonl.zst rollout: install Python zstandard or the zstd CLI"
        )
    process = subprocess.Popen(
        [executable, "-dc", str(path)],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        encoding="utf-8",
    )
    if process.stdout is None:  # pragma: no cover - Popen contract
        raise ValueError("zstd did not provide a stdout stream")
    try:
        yield process.stdout
    finally:
        process.stdout.close()
        _, stderr = process.communicate()
        if process.returncode != 0:
            detail = (stderr or "").strip().splitlines()
            suffix = f": {detail[-1]}" if detail else ""
            raise ValueError(f"zstd failed for {path}{suffix}")


def _cap(text: str, limit: int) -> str:
    if len(text) <= limit:
        return text
    head = limit * 2 // 3
    tail = limit - head
    return text[:head] + "\n...[truncated]...\n" + text[-tail:]


def _flatten_content(value: Any) -> str:
    if isinstance(value, str):
        return value
    if isinstance(value, list):
        parts: list[str] = []
        for item in value:
            if isinstance(item, str):
                parts.append(item)
            elif isinstance(item, dict):
                text = item.get("text")
                if isinstance(text, str):
                    parts.append(text)
        return "\n".join(parts)
    if isinstance(value, dict):
        return json.dumps(value, ensure_ascii=False, sort_keys=True)
    return "" if value is None else str(value)


def _redact(text: str) -> tuple[str, list[str]]:
    flags: list[str] = []
    for name, pattern, replacement in SECRET_PATTERNS + PATH_PATTERNS:
        if pattern.search(text):
            flags.append(name)
            text = pattern.sub(replacement, text)
    return text, flags


def scan_sensitive(text: str) -> list[str]:
    flags: list[str] = []
    for name, pattern, _ in SECRET_PATTERNS + PATH_PATTERNS:
        if pattern.search(text or ""):
            flags.append(name)
    return flags


def derive_status(text: str) -> str | None:
    if not text:
        return None
    match = EXIT_RE.search(text)
    if match:
        return "ok" if int(match.group(1)) == 0 else "error"
    lower = text.lower()
    if any(
        marker in lower
        for marker in (
            "traceback (most recent call last)",
            "error:",
            "exception",
            "failed",
            "failure",
        )
    ):
        return "error"
    if any(
        marker in lower
        for marker in ("tests passed", "build succeeded", "success", "passed", "verified")
    ):
        return "ok"
    return None


def looks_like_correction(text: str) -> bool:
    """A conservative correction signal for sample stratification.

    The arm-B window builder may use a broader marker set; this classifier is
    used to count strata, so generic requirements ("should", "不要用 X") must
    not inflate the correction bucket.
    """

    lower = (text or "").lower()
    return any(marker in lower for marker in STRONG_CORRECTION_MARKERS) or bool(
        STRONG_CORRECTION_RE.search(lower)
    )


def classify_stratum(turns: Sequence[mri.Turn]) -> str:
    user_prose = [turn for turn in turns if turn.role == "user" and turn.kind == "prose"]
    if any(looks_like_correction(turn.text) for turn in user_prose):
        return "correction"
    failures = [turn for turn in turns if mri.is_failure_event(turn)]
    validations = [turn for turn in turns if mri.is_validation_event(turn)]
    if failures and validations:
        return "failure_fix_verify"
    if any(mri.is_decision_event(turn) for turn in turns if turn.kind == "prose"):
        return "decision_no_error"
    if (
        len(user_prose) <= 2
        and not any(turn.kind == "tool_call" for turn in turns)
        and sum(len(turn.text) for turn in user_prose) < 400
    ):
        return "negative"
    return "uncategorized"


def _session_hash(prefix: str, raw_session_id: str) -> str:
    return hashlib.sha256(f"{prefix}:{raw_session_id}".encode("utf-8")).hexdigest()[:16]


def _finalize_session(
    raw_session_id: str,
    prefix: str,
    messages: list[dict[str, Any]],
    *,
    source: str,
    malformed: int,
    scope_paths: Iterable[str] = (),
    scope_path_count: int = 1,
) -> dict[str, Any]:
    deduped: list[dict[str, Any]] = []
    for message in messages:
        if (
            deduped
            and deduped[-1]["role"] == message["role"]
            and deduped[-1]["kind"] == message["kind"]
            and deduped[-1]["text"] == message["text"]
        ):
            continue
        message = dict(message)
        message["turn_seq"] = len(deduped)
        deduped.append(message)

    redaction_flags: set[str] = set()
    for message in deduped:
        redacted, flags = _redact(message.get("text") or "")
        message["text"] = redacted
        redaction_flags.update(flags)

    turns = [
        mri.Turn(
            seq=int(message["turn_seq"]),
            role=str(message["role"]),
            kind=str(message["kind"]),
            text=str(message["text"]),
            tool=message.get("tool"),
            status=message.get("status"),
        )
        for message in deduped
    ]

    return {
        "session_id": _session_hash(prefix, raw_session_id),
        "stratum": classify_stratum(turns),
        "project": None,
        "namespace": None,
        "environment": None,
        "outcome": {},
        "existing_memories": [],
        "baseline_candidates": [],
        "messages": deduped,
        "privacy_flags": sorted(redaction_flags),
        "source": source,
        "source_malformed_lines": malformed,
        "scope_path_count": max(1, scope_path_count),
        "project_hint": derive_project_hint(deduped, scope_paths),
    }


def read_codex_rollout(path: Path) -> dict[str, Any]:
    raw_session_id = path.stem
    messages: list[dict[str, Any]] = []
    tool_names: dict[str, str] = {}
    scope_paths: set[str] = set()
    malformed = 0

    with _open_rollout_text(path) as stream:
        for line in stream:
            line = line.strip()
            if not line:
                continue
            try:
                item = json.loads(line)
            except json.JSONDecodeError:
                malformed += 1
                continue
            if not isinstance(item, dict):
                continue
            cwd = item.get("cwd")
            if isinstance(cwd, str) and cwd.strip():
                scope_paths.add(cwd)

            item_type = item.get("type")
            payload = item.get("payload")
            if not isinstance(payload, dict):
                continue

            if item_type == "session_meta":
                raw_session_id = str(
                    payload.get("session_id") or payload.get("id") or raw_session_id
                )
                continue
            if item_type != "response_item":
                continue

            payload_type = payload.get("type")
            if payload_type == "message":
                role = str(payload.get("role") or "").lower()
                if role not in {"user", "assistant"}:
                    continue
                text = _flatten_content(payload.get("content"))
                if not text.strip():
                    continue
                messages.append(
                    {
                        "role": role,
                        "kind": "prose",
                        "text": _cap(text, MAX_PROSE_CHARS),
                    }
                )
            elif payload_type == "function_call":
                call_id = str(payload.get("call_id") or payload.get("id") or "")
                tool = str(payload.get("name") or "tool")
                if call_id:
                    tool_names[call_id] = tool
                arguments = payload.get("arguments")
                text = (
                    arguments
                    if isinstance(arguments, str)
                    else json.dumps(arguments, ensure_ascii=False, sort_keys=True)
                )
                messages.append(
                    {
                        "role": "assistant",
                        "kind": "tool_call",
                        "tool": tool,
                        "text": _cap(text, MAX_TOOL_CHARS),
                    }
                )
            elif payload_type == "function_call_output":
                call_id = str(payload.get("call_id") or "")
                output = _flatten_content(payload.get("output"))
                messages.append(
                    {
                        "role": "tool",
                        "kind": "tool_result",
                        "tool": tool_names.get(call_id),
                        "status": derive_status(output),
                        "text": _cap(output, MAX_TOOL_CHARS),
                    }
                )

    return _finalize_session(
        raw_session_id,
        "codex",
        messages,
        source="codex-rollout",
        malformed=malformed,
        scope_paths=scope_paths,
        scope_path_count=len(scope_paths) or 1,
    )


def read_claude_rollout(path: Path) -> dict[str, Any]:
    raw_session_id = path.stem
    messages: list[dict[str, Any]] = []
    tool_names: dict[str, str] = {}
    scope_paths: set[str] = set()
    malformed = 0

    with _open_rollout_text(path) as stream:
        for line in stream:
            line = line.strip()
            if not line:
                continue
            try:
                item = json.loads(line)
            except json.JSONDecodeError:
                malformed += 1
                continue
            if not isinstance(item, dict):
                continue
            cwd = item.get("cwd")
            if isinstance(cwd, str) and cwd.strip():
                scope_paths.add(cwd)
            # Sub-agent sidechains are a different conversation; keep the main
            # session only so one event is not counted twice.
            if item.get("isSidechain"):
                continue

            raw_session_id = str(item.get("sessionId") or raw_session_id)
            item_type = item.get("type")
            message = item.get("message")
            if not isinstance(message, dict):
                continue
            role = str(message.get("role") or "").lower()
            content = message.get("content")
            blocks = content if isinstance(content, list) else [content]

            if item_type == "user" and role == "user":
                for block in blocks:
                    if isinstance(block, str):
                        if block.strip():
                            messages.append(
                                {
                                    "role": "user",
                                    "kind": "prose",
                                    "text": _cap(block, MAX_PROSE_CHARS),
                                }
                            )
                        continue
                    if not isinstance(block, dict):
                        continue
                    block_type = block.get("type")
                    if block_type == "text":
                        text = str(block.get("text") or "")
                        if text.strip():
                            messages.append(
                                {
                                    "role": "user",
                                    "kind": "prose",
                                    "text": _cap(text, MAX_PROSE_CHARS),
                                }
                            )
                    elif block_type == "tool_result":
                        tool_use_id = str(block.get("tool_use_id") or "")
                        output = _flatten_content(block.get("content"))
                        status = (
                            "error"
                            if block.get("is_error")
                            else derive_status(output)
                        )
                        messages.append(
                            {
                                "role": "tool",
                                "kind": "tool_result",
                                "tool": tool_names.get(tool_use_id),
                                "status": status,
                                "text": _cap(output, MAX_TOOL_CHARS),
                            }
                        )
            elif item_type == "assistant" and role == "assistant":
                for block in blocks:
                    if not isinstance(block, dict):
                        continue
                    block_type = block.get("type")
                    if block_type == "text":
                        text = str(block.get("text") or "")
                        if text.strip():
                            messages.append(
                                {
                                    "role": "assistant",
                                    "kind": "prose",
                                    "text": _cap(text, MAX_PROSE_CHARS),
                                }
                            )
                    elif block_type == "tool_use":
                        tool_use_id = str(block.get("id") or "")
                        tool = str(block.get("name") or "tool")
                        if tool_use_id:
                            tool_names[tool_use_id] = tool
                        payload = block.get("input")
                        text = (
                            payload
                            if isinstance(payload, str)
                            else json.dumps(payload, ensure_ascii=False, sort_keys=True)
                        )
                        messages.append(
                            {
                                "role": "assistant",
                                "kind": "tool_call",
                                "tool": tool,
                                "text": _cap(text, MAX_TOOL_CHARS),
                            }
                        )

    return _finalize_session(
        raw_session_id,
        "claude",
        messages,
        source="claude-code-rollout",
        malformed=malformed,
        scope_paths=scope_paths,
        scope_path_count=len(scope_paths) or 1,
    )


def collect_rollout_files(paths: Iterable[str]) -> list[Path]:
    files: list[Path] = []
    suffixes = (".jsonl", ".jsonl.zst")
    for raw in paths:
        path = Path(raw).expanduser()
        if path.is_file():
            if not path.name.endswith(suffixes):
                raise ValueError(f"unsupported session file: {raw}")
            files.append(path)
        elif path.is_dir():
            files.extend(
                candidate
                for candidate in sorted(path.rglob("*"))
                if candidate.is_file() and candidate.name.endswith(suffixes)
            )
        else:
            raise ValueError(f"session path does not exist: {raw}")
    unique = {path.resolve(): path for path in files}
    return [unique[key] for key in sorted(unique)]


def ensure_private_output(output: Path, allow_repo_output: bool) -> None:
    resolved = output.expanduser().resolve()
    try:
        resolved.relative_to(REPO_ROOT)
    except ValueError:
        return
    if not allow_repo_output:
        raise ValueError(
            "refusing to write private sessions inside the repository; "
            "use a path under ~/.memvault/experiments/ or pass "
            "--allow-repo-output only for synthetic data"
        )


_CWD_PATTERN = re.compile(r"<(?:cwd|root)>\s*([^<]+?)\s*</(?:cwd|root)>")


def derive_project_hint(
    messages: Sequence[dict[str, Any]], scope_paths: Iterable[str] = ()
) -> str | None:
    """Best-effort project name from the working directories in a session.

    Import rollouts carry a coarse label; the actual
    project only appears inside ``environment_context`` and tool payloads. A
    candidate whose ``scope.project`` echoes the label would be stamped with a
    bucket instead of a project, so the label must never be the only source.
    """

    counts: Counter[str] = Counter()

    def add_path(raw_path: str) -> None:
        path = raw_path.strip().rstrip("/\\")
        if not path or "visualizations" in path:
            return
        expanded = Path(path).expanduser()
        if expanded == Path.home():
            return
        name = PurePosixPath(str(expanded).replace("\\", "/")).name
        if not name or name in {"~", "/", "."} or name.startswith("."):
            return
        counts[name] += 1

    for raw_path in scope_paths:
        add_path(str(raw_path))
    for message in messages:
        text = str(message.get("text") or "")
        for raw_path in _CWD_PATTERN.findall(text):
            add_path(raw_path)
    if not counts:
        return None
    return sorted(counts.items(), key=lambda item: (-item[1], item[0]))[0][0]


def _import_files(
    paths: Iterable[str],
    *,
    reader: Any,
    label: str,
    environment: str,
    max_sessions: int | None = None,
) -> list[dict[str, Any]]:
    files = collect_rollout_files(paths)
    if max_sessions is not None:
        files = files[:max_sessions]
    sessions: list[dict[str, Any]] = []
    for path in files:
        session = reader(path)
        if not session["messages"]:
            continue
        hint = session.get("project_hint") or derive_project_hint(session["messages"])
        session["import_label"] = label
        session["project_hint"] = hint
        session["project"] = hint or label
        session["namespace"] = label
        session["environment"] = environment
        sessions.append(session)
    return sessions


def import_codex_rollouts(
    paths: Iterable[str],
    *,
    label: str,
    environment: str,
    max_sessions: int | None = None,
) -> list[dict[str, Any]]:
    return _import_files(
        paths,
        reader=read_codex_rollout,
        label=label,
        environment=environment,
        max_sessions=max_sessions,
    )


def import_claude_rollouts(
    paths: Iterable[str],
    *,
    label: str,
    environment: str,
    max_sessions: int | None = None,
) -> list[dict[str, Any]]:
    return _import_files(
        paths,
        reader=read_claude_rollout,
        label=label,
        environment=environment,
        max_sessions=max_sessions,
    )


def _write_jsonl(path: Path, rows: Iterable[dict[str, Any]]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    temp = path.with_suffix(path.suffix + ".tmp")
    with temp.open("w", encoding="utf-8") as stream:
        for row in rows:
            stream.write(json.dumps(row, ensure_ascii=False) + "\n")
    temp.replace(path)


def _write_json(path: Path, data: Any) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    temp = path.with_suffix(path.suffix + ".tmp")
    temp.write_text(json.dumps(data, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    temp.replace(path)


def build_session_index(sessions: Sequence[dict[str, Any]]) -> list[dict[str, Any]]:
    rows: list[dict[str, Any]] = []
    for session in sessions:
        first_user = ""
        for message in session.get("messages") or []:
            if message.get("role") == "user" and message.get("kind") == "prose":
                first_user = str(message.get("text") or "")[:240]
                break
        rows.append(
            {
                "session_id": session.get("session_id"),
                "source": session.get("source"),
                "stratum": session.get("stratum"),
                "project": session.get("project"),
                "environment": session.get("environment"),
                "message_count": len(session.get("messages") or []),
                "tool_result_count": sum(
                    1
                    for message in session.get("messages") or []
                    if message.get("kind") == "tool_result"
                ),
                "scope_path_count": session.get("scope_path_count", 1),
                "privacy_flags": session.get("privacy_flags") or [],
                "first_user_preview": first_user,
            }
        )
    return rows


def apply_labels(
    sessions: Sequence[dict[str, Any]],
    labels: dict[str, Any],
) -> tuple[list[dict[str, Any]], list[str]]:
    by_id = {str(session.get("session_id")): session for session in sessions}
    unknown = sorted(set(labels) - set(by_id))
    if unknown:
        raise ValueError(f"labels reference unknown sessions: {', '.join(unknown[:5])}")

    curated: list[dict[str, Any]] = []
    for session_id, session in by_id.items():
        label = labels.get(session_id)
        if label is None:
            curated.append(session)
            continue
        if isinstance(label, str):
            if label.lower() in {"exclude", "drop", "skip"}:
                continue
            new_stratum = label
        elif isinstance(label, dict):
            if bool(label.get("exclude")):
                continue
            new_stratum = str(label.get("stratum") or "").strip()
            if not new_stratum:
                curated.append(session)
                continue
        else:
            raise ValueError(f"label for {session_id} must be a string or object")
        updated = dict(session)
        updated["stratum"] = new_stratum
        curated.append(updated)
    return curated, unknown


def _scan_session(session: dict[str, Any]) -> set[str]:
    flags: set[str] = set()
    for message in session.get("messages") or []:
        if isinstance(message, dict):
            flags.update(scan_sensitive(str(message.get("text") or "")))
    for memory in session.get("existing_memories") or []:
        if isinstance(memory, dict):
            flags.update(scan_sensitive(str(memory.get("content") or "")))
    for candidate in session.get("baseline_candidates") or []:
        if isinstance(candidate, dict):
            flags.update(scan_sensitive(str(candidate.get("content") or "")))
    return flags


def build_manifest(
    sessions: Sequence[dict[str, Any]],
    *,
    min_sessions: int,
    required_strata: Sequence[str],
    sessions_sha256: str,
) -> dict[str, Any]:
    strata = Counter(str(session.get("stratum") or "unknown") for session in sessions)
    residual: Counter[str] = Counter()
    redactions: Counter[str] = Counter()
    flagged_sessions = 0
    message_count = 0
    tool_result_count = 0
    baseline_sessions = 0
    negative_with_baseline = 0
    multi_scope_candidates = 0

    for session in sessions:
        message_count += len(session.get("messages") or [])
        tool_result_count += sum(
            1
            for message in session.get("messages") or []
            if isinstance(message, dict) and message.get("kind") == "tool_result"
        )
        if session.get("baseline_candidates"):
            baseline_sessions += 1
            if str(session.get("stratum")) == "negative":
                negative_with_baseline += 1
        if int(session.get("scope_path_count") or 1) > 1:
            multi_scope_candidates += 1
        flags = _scan_session(session)
        if flags:
            flagged_sessions += 1
            residual.update(flags)
        redactions.update(str(flag) for flag in session.get("privacy_flags") or [])

    missing = [name for name in required_strata if name not in strata]
    warnings: list[str] = []
    if negative_with_baseline:
        warnings.append("negative sessions must not carry baseline_candidates")
    if baseline_sessions == 0:
        warnings.append("no session has baseline_candidates; a0 cannot be compared yet")

    ready = (
        len(sessions) >= min_sessions
        and not missing
        and not residual
        and negative_with_baseline == 0
    )
    return {
        "schema_version": 1,
        "sessions_sha256": sessions_sha256,
        "session_count": len(sessions),
        "stratum_counts": dict(sorted(strata.items())),
        "message_count": message_count,
        "tool_result_count": tool_result_count,
        "baseline_session_count": baseline_sessions,
        "negative_sessions_with_baseline": negative_with_baseline,
        "multi_scope_candidates": multi_scope_candidates,
        "privacy": {
            "flagged_sessions": flagged_sessions,
            "residual_flag_counts": dict(sorted(residual.items())),
            "redactions_applied": dict(sorted(redactions.items())),
        },
        "requirements": {
            "min_sessions": min_sessions,
            "required_strata": list(required_strata),
            "missing_strata": missing,
        },
        "warnings": warnings,
        "ready": ready,
    }


def _hash_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def _parse_strata(value: str) -> list[str]:
    strata = [part.strip() for part in value.split(",") if part.strip()]
    if not strata:
        raise ValueError("at least one required stratum is required")
    return strata


def cmd_import_codex(args: argparse.Namespace) -> int:
    output = Path(args.out)
    ensure_private_output(output, args.allow_repo_output)
    sessions = import_codex_rollouts(
        args.sessions,
        label=args.label,
        environment=args.environment,
        max_sessions=args.max_sessions,
    )
    _write_jsonl(output, sessions)
    if args.index_out:
        _write_jsonl(Path(args.index_out), build_session_index(sessions))
    strata = Counter(session["stratum"] for session in sessions)
    redacted = sum(1 for session in sessions if session["privacy_flags"])
    print(f"wrote {len(sessions)} private sessions to {output}")
    print(f"strata: {dict(sorted(strata.items()))}")
    print(f"sessions with redactions applied: {redacted}")
    return 0


def cmd_import_claude(args: argparse.Namespace) -> int:
    output = Path(args.out)
    ensure_private_output(output, args.allow_repo_output)
    sessions = import_claude_rollouts(
        args.sessions,
        label=args.label,
        environment=args.environment,
        max_sessions=args.max_sessions,
    )
    _write_jsonl(output, sessions)
    if args.index_out:
        _write_jsonl(Path(args.index_out), build_session_index(sessions))
    strata = Counter(session["stratum"] for session in sessions)
    redacted = sum(1 for session in sessions if session["privacy_flags"])
    print(f"wrote {len(sessions)} private sessions to {output}")
    print(f"strata: {dict(sorted(strata.items()))}")
    print(f"sessions with redactions applied: {redacted}")
    return 0


def cmd_curate(args: argparse.Namespace) -> int:
    sessions = mri.load_sessions(Path(args.sessions))
    labels = json.loads(Path(args.labels).read_text(encoding="utf-8"))
    if not isinstance(labels, dict):
        raise ValueError("labels file must be a JSON object")
    curated, _ = apply_labels(sessions, labels)
    output = Path(args.out)
    ensure_private_output(output, args.allow_repo_output)
    _write_jsonl(output, curated)
    if args.index_out:
        _write_jsonl(Path(args.index_out), build_session_index(curated))
    strata = Counter(session["stratum"] for session in curated)
    print(f"wrote {len(curated)} curated sessions to {output} (excluded {len(sessions) - len(curated)})")
    print(f"strata: {dict(sorted(strata.items()))}")
    return 0


def cmd_manifest(args: argparse.Namespace) -> int:
    sessions_path = Path(args.sessions)
    sessions = mri.load_sessions(sessions_path)
    manifest = build_manifest(
        sessions,
        min_sessions=args.min_sessions,
        required_strata=_parse_strata(args.require_strata),
        sessions_sha256=_hash_file(sessions_path),
    )
    _write_json(Path(args.out), manifest)
    print(json.dumps(manifest, ensure_ascii=False, indent=2))
    if args.strict and not manifest["ready"]:
        return 2
    return 0


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)

    importer = sub.add_parser("import-codex", help="convert local Codex rollouts to session JSONL")
    importer.add_argument("--sessions", nargs="+", required=True, help="rollout files or directories")
    importer.add_argument("--out", required=True, help="private session JSONL output")
    importer.add_argument("--label", default="imported", help="project/namespace label")
    importer.add_argument("--environment", default="imported")
    importer.add_argument("--max-sessions", type=int, default=None)
    importer.add_argument("--index-out", default=None, help="optional private session index JSONL")
    importer.add_argument(
        "--allow-repo-output",
        action="store_true",
        help="allow writing inside the repository; use only for synthetic data",
    )
    importer.set_defaults(func=cmd_import_codex)

    claude = sub.add_parser("import-claude", help="convert local Claude Code rollouts to session JSONL")
    claude.add_argument("--sessions", nargs="+", required=True, help="rollout files or directories")
    claude.add_argument("--out", required=True, help="private session JSONL output")
    claude.add_argument("--label", default="imported", help="project/namespace label")
    claude.add_argument("--environment", default="imported")
    claude.add_argument("--max-sessions", type=int, default=None)
    claude.add_argument("--index-out", default=None, help="optional private session index JSONL")
    claude.add_argument(
        "--allow-repo-output",
        action="store_true",
        help="allow writing inside the repository; use only for synthetic data",
    )
    claude.set_defaults(func=cmd_import_claude)

    curate = sub.add_parser("curate", help="apply a private session_id -> stratum label map")
    curate.add_argument("--sessions", required=True)
    curate.add_argument("--labels", required=True, help="private JSON object of session_id -> stratum / exclude")
    curate.add_argument("--out", required=True)
    curate.add_argument("--index-out", default=None, help="optional private session index JSONL")
    curate.add_argument(
        "--allow-repo-output",
        action="store_true",
        help="allow writing inside the repository; use only for synthetic data",
    )
    curate.set_defaults(func=cmd_curate)

    manifest = sub.add_parser("manifest", help="validate sample composition and privacy")
    manifest.add_argument("--sessions", required=True)
    manifest.add_argument("--out", required=True)
    manifest.add_argument("--min-sessions", type=int, default=30)
    manifest.add_argument("--require-strata", default=",".join(DEFAULT_REQUIRED_STRATA))
    manifest.add_argument("--strict", action="store_true", help="exit 2 when the sample is not ready")
    manifest.set_defaults(func=cmd_manifest)
    return parser


def main(argv: Sequence[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    try:
        return int(args.func(args))
    except ValueError as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
