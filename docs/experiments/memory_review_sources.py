#!/usr/bin/env python3
"""Prepare the two context sources the memory-review harness reads.

This tool fills the two fields that the increment harness deliberately does
not invent on its own:

* ``existing_memories`` for the C2 arm, retrieved read-only from a MemVault
  ``export --format json`` file;
* ``baseline_candidates`` for the A0 arm, collected from the production
  ``memvault-cli extract`` hook path against a scratch database.

It never writes to the MemVault database. Private sessions, exports and
generated files must stay outside the repository.
"""

from __future__ import annotations

import argparse
import datetime as dt
import json
import math
import os
import re
import subprocess
import time
from collections import Counter
from pathlib import Path
from typing import Any, Iterable, Sequence


HOST_CONTEXT_PREFIXES = (
    "# AGENTS.md instructions",
    "<environment_context>",
    "# Response annotations:",
    "<skill>",
    "<permissions instructions>",
    "<app-context>",
)

_DATE_RE = re.compile(r"current_date>(\d{4}-\d{2}-\d{2})")
_EXTRACT_RE = re.compile(r"^\d+\. \[(\w+)\] (\w+) — (.*)$")
_TAGS_RE = re.compile(r"tags: (\[.*?\]), confidence: (\d+)%")


def read_jsonl(path: str | Path) -> list[dict[str, Any]]:
    with open(path, encoding="utf-8") as handle:
        return [json.loads(line) for line in handle if line.strip()]


def write_jsonl(path: str | Path, rows: Iterable[dict[str, Any]]) -> None:
    with open(path, "w", encoding="utf-8") as handle:
        for row in rows:
            handle.write(json.dumps(row, ensure_ascii=False) + "\n")


def read_candidate_rows(path: str | Path) -> list[dict[str, Any]]:
    """Read either a JSONL file or a harness report with a candidates array."""

    text = Path(path).read_text(encoding="utf-8")
    try:
        payload = json.loads(text)
    except json.JSONDecodeError:
        return [json.loads(line) for line in text.splitlines() if line.strip()]
    if isinstance(payload, list):
        return [row for row in payload if isinstance(row, dict)]
    if isinstance(payload, dict) and isinstance(payload.get("candidates"), list):
        return [row for row in payload["candidates"] if isinstance(row, dict)]
    if isinstance(payload, dict) and "session_id" in payload:
        return [payload]
    raise ValueError("candidate input must be JSONL or contain a candidates array")


def _tokens(text: str) -> set[str]:
    text = (text or "").lower()
    tokens = set(re.findall(r"[a-z0-9_][a-z0-9_.:/-]{2,}", text))
    for run in re.findall(r"[\u4e00-\u9fff]+", text):
        tokens.update(run[index : index + 2] for index in range(len(run) - 1))
    return tokens


def _cosine(left: dict[str, float], right: dict[str, float]) -> float:
    if not left or not right:
        return 0.0
    dot = sum(value * right.get(token, 0.0) for token, value in left.items())
    if dot <= 0:
        return 0.0
    left_norm = math.sqrt(sum(value * value for value in left.values()))
    right_norm = math.sqrt(sum(value * value for value in right.values()))
    return dot / (left_norm * right_norm)


def _session_cutoff(session: dict[str, Any], fallback: str) -> str:
    dates: list[str] = []
    for message in session.get("messages") or []:
        dates.extend(_DATE_RE.findall(str(message.get("text") or "")))
    return max(dates) if dates else fallback


def _query_text(
    session: dict[str, Any],
    candidate_claims: Sequence[str],
    user_turns: int,
) -> str:
    parts: list[str] = []
    seen = 0
    for message in session.get("messages") or []:
        if message.get("role") != "user" or message.get("kind") != "prose":
            continue
        text = str(message.get("text") or "").strip()
        if not text or any(text.startswith(prefix) for prefix in HOST_CONTEXT_PREFIXES):
            continue
        parts.append(text[:500])
        seen += 1
        if seen >= user_turns:
            break
    parts.extend(claim[:400] for claim in candidate_claims)
    return " ".join(parts)


def enrich_sessions(
    sessions: Sequence[dict[str, Any]],
    memories: Sequence[dict[str, Any]],
    *,
    candidates: Sequence[dict[str, Any]] = (),
    max_memories: int = 8,
    min_score: float = 0.10,
    default_cutoff: str | None = None,
    user_turns: int = 3,
) -> list[dict[str, Any]]:
    """Attach read-only lexical retrievals to each session's C2 context.

    Memories created on or after the session date are excluded. That strict
    cutoff prevents a session's own extraction outcome from becoming its C2
    context. Sessions without a host date use ``default_cutoff`` (today by
    default).
    """

    if default_cutoff is None:
        default_cutoff = dt.date.today().isoformat()
    claims_by_session: dict[str, list[str]] = {}
    for candidate in candidates:
        claims_by_session.setdefault(str(candidate.get("session_id")), []).append(
            str(candidate.get("content") or "")
        )

    enriched: list[dict[str, Any]] = []
    for session in sessions:
        cutoff = _session_cutoff(session, default_cutoff)
        eligible = [
            memory
            for memory in memories
            if str(memory.get("created_at") or "")[:10] < cutoff
        ]
        documents = [
            _tokens(
                " ".join(
                    filter(
                        None,
                        [
                            str(memory.get("content") or ""),
                            str(memory.get("instruction") or ""),
                        ],
                    )
                )
            )
            for memory in eligible
        ]
        document_frequency = Counter(
            token for document in documents for token in document
        )
        count = len(documents)
        if count > 1:
            idf = {
                token: math.log((count + 1) / (frequency + 1))
                for token, frequency in document_frequency.items()
            }
        else:
            # With one eligible memory every smoothed IDF is zero, which would
            # make the only possible candidate impossible to retrieve.
            idf = {token: 1.0 for token in document_frequency}
        query = {
            token: idf[token]
            for token in _tokens(
                _query_text(
                    session,
                    claims_by_session.get(str(session.get("session_id")), []),
                    user_turns,
                )
            )
            if token in idf
        }
        scored: list[tuple[float, dict[str, Any]]] = []
        for document, memory in zip(documents, eligible):
            vector = {token: idf[token] for token in document if token in idf}
            score = _cosine(query, vector)
            if score >= min_score:
                scored.append((score, memory))
        scored.sort(key=lambda item: (-item[0], str(item[1].get("id"))))

        existing = []
        for score, memory in scored[:max_memories]:
            existing.append(
                {
                    "id": memory.get("id"),
                    "memory_type": memory.get("type"),
                    "scope": {"namespace": memory.get("namespace") or "global"},
                    "content": memory.get("content") or "",
                    "_retrieval_score": round(score, 4),
                }
            )
        item = dict(session)
        item["existing_memories"] = existing
        item["existing_memory_cutoff"] = cutoff
        enriched.append(item)
    return enriched


TEXT_SOURCE_SUFFIXES = {
    ".md",
    ".txt",
    ".toml",
    ".yaml",
    ".yml",
    ".json",
    ".rs",
    ".ts",
    ".tsx",
    ".js",
    ".py",
}


def collect_current_sources(
    root: str | Path,
    paths: Sequence[str],
    *,
    git_tracked_prefixes: Sequence[str] = (),
    max_chars_per_file: int = 200_000,
) -> list[dict[str, Any]]:
    """Read current repository sources for the candidate conflict audit.

    The output is a private JSONL artifact consumed by
    ``memory_review_increment.py audit --sources``. Only readable text files
    under ``root`` are included. A ``git_tracked_prefixes`` entry adds an
    explicit current-state document such as "maintainers/ is tracked by git",
    which is otherwise hard to infer from file contents alone.
    """

    root_path = Path(root).resolve()
    files: list[Path] = []
    for raw_path in paths:
        candidate = (root_path / raw_path).resolve()
        if candidate == root_path or root_path in candidate.parents:
            pass
        else:
            raise ValueError(f"source path escapes root: {raw_path}")
        if candidate.is_dir():
            files.extend(
                path
                for path in sorted(candidate.rglob("*"))
                if path.is_file() and path.suffix.lower() in TEXT_SOURCE_SUFFIXES
            )
        elif candidate.is_file():
            files.append(candidate)
        else:
            raise ValueError(f"source path does not exist: {raw_path}")

    documents: list[dict[str, Any]] = []
    seen: set[Path] = set()
    for path in files:
        if path in seen:
            continue
        seen.add(path)
        relative = path.relative_to(root_path).as_posix()
        text = path.read_text(encoding="utf-8", errors="replace")
        if len(text) > max_chars_per_file:
            text = text[:max_chars_per_file] + "\n...[truncated current source]..."
        documents.append(
            {
                "source_id": f"repo:{relative}",
                "path": relative,
                "kind": "document",
                "project": root_path.name,
                "text": text,
            }
        )

    for prefix in git_tracked_prefixes:
        result = subprocess.run(
            ["git", "-C", str(root_path), "ls-files", "--", prefix],
            check=False,
            capture_output=True,
            text=True,
        )
        if result.returncode != 0:
            raise ValueError(f"git ls-files failed for {prefix}: {result.stderr.strip()}")
        tracked = [line for line in result.stdout.splitlines() if line.strip()]
        documents.append(
            {
                "source_id": f"git:tracked:{prefix}",
                "path": prefix,
                "kind": "git_state",
                "project": root_path.name,
                "text": (
                    f"Git tracks files under {prefix}.\n" + "\n".join(tracked)
                    if tracked
                    else f"Git tracks no files under {prefix}."
                ),
            }
        )
    return documents


def build_transcript_tail(
    session: dict[str, Any],
    path: str | Path,
    *,
    max_bytes: int = 400_000,
) -> int:
    """Write the prose-only tail of a session as a Claude-style JSONL file.

    Production transcript parsing ignores tool blocks and keeps the tail under
    a byte budget. Reproducing both constraints here keeps A0 from silently
    becoming a full-history arm.
    """

    lines: list[str] = []
    for message in session.get("messages") or []:
        if message.get("kind") != "prose" or message.get("role") not in {
            "user",
            "assistant",
        }:
            continue
        text = str(message.get("text") or "")
        if not text.strip():
            continue
        lines.append(
            json.dumps(
                {
                    "type": message["role"],
                    "isSidechain": False,
                    "message": {
                        "role": message["role"],
                        "content": [{"type": "text", "text": text}],
                    },
                },
                ensure_ascii=False,
            )
        )

    kept: list[str] = []
    total = 0
    for line in reversed(lines):
        total += len(line.encode("utf-8"))
        if total > max_bytes:
            break
        kept.append(line)
    kept.reverse()
    with open(path, "w", encoding="utf-8") as handle:
        handle.write("\n".join(kept) + ("\n" if kept else ""))
    return len(kept)


def parse_extract_stdout(stdout: str) -> list[dict[str, Any]]:
    """Parse the human-readable output of ``memvault-cli extract``."""

    candidates: list[dict[str, Any]] = []
    current: dict[str, Any] | None = None
    for line in stdout.splitlines():
        match = _EXTRACT_RE.match(line)
        if match:
            if current is not None:
                candidates.append(current)
            current = {
                "priority": match.group(1),
                "memory_type": match.group(2),
                "content": match.group(3),
                "instruction": None,
                "tags": [],
                "confidence": None,
            }
            continue
        if current is None:
            continue
        if line.startswith("   -> "):
            current["instruction"] = line[6:]
        elif line.startswith("   tags: "):
            tags_match = _TAGS_RE.search(line)
            if tags_match:
                try:
                    current["tags"] = json.loads(tags_match.group(1))
                except json.JSONDecodeError:
                    current["tags"] = []
                current["confidence"] = int(tags_match.group(2)) / 100.0
    if current is not None:
        candidates.append(current)
    for candidate in candidates:
        memory_type = str(candidate["memory_type"]).lower()
        candidate["memory_type"] = (
            "procedure" if memory_type == "skill" else memory_type
        )
    return candidates


def collect_baselines(
    sessions: Sequence[dict[str, Any]],
    *,
    memvault_bin: str,
    work_dir: str | Path,
    scratch_db: str | Path | None = None,
    max_transcript_bytes: int = 400_000,
    timeout: float = 300.0,
    min_friction: int = 0,
    source: str = "auto",
) -> list[dict[str, Any]]:
    """Run the production extractor over each session's prose tail."""

    work = Path(work_dir)
    work.mkdir(parents=True, exist_ok=True)
    database = Path(scratch_db) if scratch_db else work / "scratch.db"
    env = dict(os.environ)
    env["MEMVAULT_HOOK_EXTRACT_MIN_FRICTION"] = str(min_friction)

    collected: list[dict[str, Any]] = []
    for session in sessions:
        session_id = str(session.get("session_id") or "session")
        transcript = work / f"{session_id}.jsonl"
        hook_input = work / f"{session_id}.hook.json"
        line_count = build_transcript_tail(
            session, transcript, max_bytes=max_transcript_bytes
        )
        hook_input.write_text(
            json.dumps(
                {
                    "session_id": session_id,
                    "transcript_path": str(transcript),
                    "cwd": str(Path.home()),
                    "source": "stop",
                }
            ),
            encoding="utf-8",
        )
        started = time.monotonic()
        try:
            result = subprocess.run(
                [
                    memvault_bin,
                    "--db",
                    str(database),
                    "extract",
                    "--hook-input",
                    str(hook_input),
                    "--source",
                    source,
                ],
                capture_output=True,
                text=True,
                timeout=timeout,
                env=env,
                check=False,
            )
            duration = round(time.monotonic() - started, 2)
            error = None
            if result.returncode != 0:
                tail = result.stderr.strip().splitlines()
                error = tail[-1] if tail else f"exit code {result.returncode}"
            candidates = parse_extract_stdout(result.stdout) if error is None else []
            stdout_tail = None if error is None else result.stdout[-400:]
        except subprocess.TimeoutExpired:
            duration = round(time.monotonic() - started, 2)
            error = f"timeout after {timeout}s"
            candidates = []
            stdout_tail = None

        item = dict(session)
        item["baseline_candidates"] = candidates
        item["baseline_meta"] = {
            "extractor": "memvault-cli extract (hook path)",
            "transcript_lines": line_count,
            "returncode": 0 if error is None else -1,
            "duration_sec": duration,
            "error": error,
            "stdout_tail": stdout_tail,
        }
        collected.append(item)
    return collected


def _cmd_enrich(args: argparse.Namespace) -> int:
    sessions = read_jsonl(args.sessions)
    memories = json.loads(Path(args.memories).read_text(encoding="utf-8"))
    candidates = read_candidate_rows(args.candidates) if args.candidates else []
    enriched = enrich_sessions(
        sessions,
        memories,
        candidates=candidates,
        max_memories=args.max_memories,
        min_score=args.min_score,
        default_cutoff=args.default_cutoff,
        user_turns=args.user_turns,
    )
    write_jsonl(args.out, enriched)
    populated = sum(1 for session in enriched if session["existing_memories"])
    print(
        f"wrote {len(enriched)} sessions to {args.out}; "
        f"{populated} received existing memories"
    )
    return 0


def _cmd_baseline(args: argparse.Namespace) -> int:
    sessions = read_jsonl(args.sessions)
    collected = collect_baselines(
        sessions,
        memvault_bin=args.memvault_bin,
        work_dir=args.work_dir,
        scratch_db=args.scratch_db,
        max_transcript_bytes=args.max_transcript_bytes,
        timeout=args.timeout,
        min_friction=args.min_friction,
        source=args.source,
    )
    write_jsonl(args.out, collected)
    errors = sum(1 for session in collected if session["baseline_meta"]["error"])
    candidates = sum(len(session["baseline_candidates"]) for session in collected)
    print(
        f"wrote {len(collected)} sessions to {args.out}; "
        f"{candidates} baseline candidates, {errors} error run(s)"
    )
    return 0


def _cmd_collect_current(args: argparse.Namespace) -> int:
    documents = collect_current_sources(
        args.root,
        args.paths,
        git_tracked_prefixes=args.git_tracked_prefix,
        max_chars_per_file=args.max_chars_per_file,
    )
    write_jsonl(args.out, documents)
    print(
        f"wrote {len(documents)} current-source documents to {args.out}; "
        f"{len(args.git_tracked_prefix)} git state check(s)"
    )
    return 0


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__)
    subparsers = parser.add_subparsers(dest="command", required=True)

    enrich = subparsers.add_parser(
        "enrich-existing", help="attach read-only existing memories to sessions"
    )
    enrich.add_argument("--sessions", required=True)
    enrich.add_argument(
        "--memories",
        required=True,
        help="JSON file produced by `memvault-cli export --format json`",
    )
    enrich.add_argument(
        "--candidates",
        help="optional candidate JSON; candidate claims extend the retrieval query",
    )
    enrich.add_argument("--out", required=True)
    enrich.add_argument("--max-memories", type=int, default=8)
    enrich.add_argument("--min-score", type=float, default=0.10)
    enrich.add_argument(
        "--default-cutoff",
        help="date used for sessions without a host date (default: today)",
    )
    enrich.add_argument("--user-turns", type=int, default=3)
    enrich.set_defaults(func=_cmd_enrich)

    baseline = subparsers.add_parser(
        "baseline", help="collect production extractor output as A0"
    )
    baseline.add_argument("--sessions", required=True)
    baseline.add_argument("--out", required=True)
    baseline.add_argument(
        "--memvault-bin",
        default=str(Path("target") / "debug" / "memvault-cli"),
    )
    baseline.add_argument(
        "--work-dir",
        default=str(Path.home() / ".memvault" / "experiments" / "memory-review" / "a0-work"),
    )
    baseline.add_argument("--scratch-db", help="scratch database (never the real store)")
    baseline.add_argument("--max-transcript-bytes", type=int, default=400_000)
    baseline.add_argument("--timeout", type=float, default=300.0)
    baseline.add_argument("--min-friction", type=int, default=0)
    baseline.add_argument("--source", default="auto")
    baseline.set_defaults(func=_cmd_baseline)

    current = subparsers.add_parser(
        "collect-current",
        help="snapshot readable current repository sources for conflict audit",
    )
    current.add_argument("--root", default=".")
    current.add_argument(
        "--paths",
        nargs="+",
        default=["AGENTS.md", "README.md", "CONTRIBUTING.md", "CHANGELOG.md", "docs"],
        help="files or directories relative to --root",
    )
    current.add_argument(
        "--git-tracked-prefix",
        action="append",
        default=[],
        help="add an explicit git-tracked state document for this path prefix",
    )
    current.add_argument("--max-chars-per-file", type=int, default=200_000)
    current.add_argument("--out", required=True)
    current.set_defaults(func=_cmd_collect_current)
    return parser


def main(argv: Sequence[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    return args.func(args)


if __name__ == "__main__":
    raise SystemExit(main())
