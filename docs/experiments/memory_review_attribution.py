#!/usr/bin/env python3
"""Locate plausible evidence turns for unquoted memory-review candidates.

Production ``memvault-cli extract`` output (the A0 arm) does not carry evidence
quotes. This read-only prototype narrows the search: for each candidate it
ranks eligible user statements and tool results from the same sanitized
session, and emits the best matching snippets for human review.

It does not claim that a snippet supports the memory. ``status=located`` only
means the candidate and the snippet share enough terms to be worth reading;
``supported`` and ``scope_correct`` still require a human (or a separately
evaluated model step). It never writes to the MemVault database and never
modifies the candidate file.
"""

from __future__ import annotations

import argparse
import datetime as dt
import json
import re
import statistics
import sys
from collections import Counter
from pathlib import Path
from typing import Any, Iterable


SCHEMA_VERSION = 1
METHOD = "lexical_char_bigram_v1"
REPO_ROOT = Path(__file__).resolve().parents[2]

_ASCII_RE = re.compile(r"[a-z0-9][a-z0-9_./:-]*")
_CJK_RE = re.compile(r"[\u4e00-\u9fff]")
_CHUNK_SPLIT_RE = re.compile(r"(?<=[。！？!?;；\n])")
_WS_RE = re.compile(r"\s+")

# These arrive in user-role turns in some agent transcripts but are host
# instructions, not personal statements. Never treat them as user evidence.
_NON_USER_EVIDENCE_PREFIXES = (
    "# AGENTS.md instructions",
    "<environment_context>",
    "# Response annotations:",
    "<skill>",
    "<permissions instructions>",
    "<app-context>",
)

_AUTOMATION_MARKERS = (
    "heartbeat",
    "<automation",
    "scheduled automation",
)

_EN_STOPWORDS = frozenset(
    {
        "and",
        "are",
        "but",
        "for",
        "from",
        "has",
        "have",
        "into",
        "its",
        "not",
        "that",
        "the",
        "their",
        "there",
        "then",
        "they",
        "this",
        "than",
        "use",
        "user",
        "users",
        "using",
        "was",
        "were",
        "when",
        "while",
        "with",
        "your",
    }
)


def read_jsonl(path: str | Path) -> list[dict[str, Any]]:
    with open(path, encoding="utf-8") as handle:
        return [json.loads(line) for line in handle if line.strip()]


def load_candidates(path: str | Path) -> list[dict[str, Any]]:
    text = Path(path).read_text(encoding="utf-8")
    if Path(path).suffix == ".jsonl":
        rows = [json.loads(line) for line in text.splitlines() if line.strip()]
    else:
        data = json.loads(text)
        if isinstance(data, dict):
            rows = data.get("candidates") or []
        elif isinstance(data, list):
            rows = data
        else:
            raise ValueError("candidates file must be a JSON object, array or JSONL")
    if not isinstance(rows, list):
        raise ValueError("candidates array is missing")
    return rows


def ensure_private_output(output: Path, allow_repo_output: bool) -> None:
    resolved = output.expanduser().resolve()
    try:
        resolved.relative_to(REPO_ROOT)
    except ValueError:
        return
    if not allow_repo_output:
        raise ValueError(
            "refusing to write candidate evidence inside the repository; "
            "use a path under ~/.memvault/experiments/ or pass "
            "--allow-repo-output only for synthetic data"
        )


def _terms(text: str) -> tuple[frozenset[str], frozenset[str]]:
    """Return ASCII words and CJK character bigrams for a text fragment."""

    lowered = text.lower()
    words = frozenset(
        word
        for word in _ASCII_RE.findall(lowered)
        if len(word) >= 2 and word not in _EN_STOPWORDS
    )
    cjk = "".join(_CJK_RE.findall(lowered))
    bigrams = frozenset(cjk[index : index + 2] for index in range(len(cjk) - 1))
    return words, bigrams


def _score(
    query_words: frozenset[str],
    query_bigrams: frozenset[str],
    words: frozenset[str],
    bigrams: frozenset[str],
) -> tuple[float, list[str]]:
    """Score term recall, returning ``(score, matched_terms)``."""

    parts: list[tuple[float, float]] = []
    matched_bigrams = query_bigrams & bigrams
    matched_words = query_words & words
    if query_bigrams:
        parts.append((len(matched_bigrams) / len(query_bigrams), 0.65))
    if query_words:
        parts.append((len(matched_words) / len(query_words), 0.35))
    if not parts:
        return 0.0, []
    total_weight = sum(weight for _, weight in parts)
    score = sum(value * weight for value, weight in parts) / total_weight
    matched_terms = sorted(matched_bigrams) + sorted(matched_words)
    return score, matched_terms


def _chunks(text: str, max_chars: int) -> Iterable[str]:
    for raw in _CHUNK_SPLIT_RE.split(text):
        chunk = _WS_RE.sub(" ", raw).strip()
        if len(chunk) < 6:
            continue
        if len(chunk) <= max_chars:
            yield chunk
            continue
        step = max(1, max_chars // 2)
        for start in range(0, len(chunk), step):
            window = chunk[start : start + max_chars].strip()
            if len(window) >= 6:
                yield window


def _eligible_chunks(
    session: dict[str, Any], max_quote_chars: int
) -> Iterable[tuple[int, str, str, str, list[str]]]:
    for raw in session.get("messages") or []:
        try:
            seq = int(raw.get("turn_seq", raw.get("seq", 0)))
        except (TypeError, ValueError):
            continue
        role = str(raw.get("role", "unknown")).lower()
        kind = str(raw.get("kind", "prose")).lower()
        text = str(raw.get("text", raw.get("content", "")) or "")
        if not text.strip():
            continue

        is_user_statement = role == "user" and kind == "prose"
        is_tool_result = role == "tool" and kind == "tool_result"
        if not (is_user_statement or is_tool_result):
            continue
        if is_user_statement and text.lstrip().startswith(_NON_USER_EVIDENCE_PREFIXES):
            continue

        turn_flags = [
            "possible_automation_instruction"
            for marker in _AUTOMATION_MARKERS
            if marker in text.lower()
        ]
        for chunk in _chunks(text, max_quote_chars):
            chunk_flags = [
                "possible_automation_instruction"
                for marker in _AUTOMATION_MARKERS
                if marker in chunk.lower()
            ]
            # A tool result such as a heartbeat payload is one instruction
            # block even when the selected snippet does not repeat the marker.
            flags = list(turn_flags) if is_tool_result else chunk_flags
            yield seq, role, kind, chunk, flags


def _preview(text: str, limit: int = 220) -> str:
    compact = _WS_RE.sub(" ", text).strip()
    if len(compact) <= limit:
        return compact
    return compact[: limit - 1] + "…"


def attribute_candidate(
    candidate: dict[str, Any],
    session: dict[str, Any],
    *,
    min_score: float,
    top_k: int,
    max_quote_chars: int,
) -> dict[str, Any]:
    if candidate.get("evidence"):
        return {
            "status": "skipped_existing_evidence",
            "method": METHOD,
            "supported": None,
            "human_review_required": True,
            "best": None,
            "alternatives": [],
        }

    query = " ".join(
        part
        for part in (candidate.get("content"), candidate.get("instruction"))
        if part
    )
    query_words, query_bigrams = _terms(str(query))
    if not query_words and not query_bigrams:
        return {
            "status": "empty_query",
            "method": METHOD,
            "supported": None,
            "human_review_required": True,
            "best": None,
            "alternatives": [],
        }

    best_per_turn: dict[int, dict[str, Any]] = {}
    for seq, role, kind, chunk, flags in _eligible_chunks(session, max_quote_chars):
        words, bigrams = _terms(chunk)
        score, matched_terms = _score(query_words, query_bigrams, words, bigrams)
        if len(matched_terms) < 2 or score <= 0:
            continue
        current = best_per_turn.get(seq)
        if current is not None and score <= current["score"]:
            continue
        best_per_turn[seq] = {
            "turn_seq": seq,
            "role": role,
            "kind": kind,
            "score": round(score, 4),
            "matched_terms": matched_terms[:12],
            "quote": chunk,
            "flags": flags,
        }

    ranked = sorted(
        best_per_turn.values(), key=lambda item: (-item["score"], item["turn_seq"])
    )
    best = ranked[0] if ranked else None
    if best is None:
        status = "not_found"
    elif best["score"] >= min_score:
        status = "located"
    else:
        status = "weak"

    alternatives = [
        {
            "turn_seq": item["turn_seq"],
            "role": item["role"],
            "kind": item["kind"],
            "score": item["score"],
            "quote_preview": _preview(item["quote"]),
            "flags": item["flags"],
        }
        for item in ranked[1:top_k]
    ]
    return {
        "status": status,
        "method": METHOD,
        "min_score": min_score,
        "supported": None,
        "scope_correct": None,
        "human_review_required": True,
        "inbox_eligible": False,
        "best": best,
        "alternatives": alternatives,
    }


def attribute_candidates(
    candidates: list[dict[str, Any]],
    sessions: list[dict[str, Any]],
    *,
    arms: set[str],
    min_score: float,
    top_k: int,
    max_quote_chars: int,
) -> dict[str, Any]:
    session_map = {str(session.get("session_id")): session for session in sessions}
    counts: Counter[str] = Counter()
    by_memory_type: Counter[str] = Counter()
    top_turns: Counter[tuple[str, int]] = Counter()
    scores: list[float] = []
    flagged_matches = 0
    rows: list[dict[str, Any]] = []

    for candidate in candidates:
        arm = str(candidate.get("arm") or ("a0" if candidate.get("source") == "baseline" else ""))
        if arms and arm not in arms:
            continue
        session_id = str(candidate.get("session_id") or "")
        session = session_map.get(session_id)
        if session is None:
            attribution = {
                "status": "session_unavailable",
                "method": METHOD,
                "supported": None,
                "human_review_required": True,
                "best": None,
                "alternatives": [],
            }
        else:
            attribution = attribute_candidate(
                candidate,
                session,
                min_score=min_score,
                top_k=top_k,
                max_quote_chars=max_quote_chars,
            )

        counts[attribution["status"]] += 1
        by_memory_type[str(candidate.get("memory_type") or "unknown")] += 1
        best = attribution.get("best")
        if best:
            scores.append(float(best["score"]))
            top_turns[(session_id, int(best["turn_seq"]))] += 1
            if best.get("flags"):
                flagged_matches += 1

        rows.append(
            {
                "candidate_id": candidate.get("candidate_id"),
                "session_id": session_id,
                "arm": arm,
                "memory_type": candidate.get("memory_type"),
                "content": candidate.get("content"),
                "instruction": candidate.get("instruction"),
                "scope": candidate.get("scope"),
                "attribution": attribution,
            }
        )

    score_summary: dict[str, float] = {}
    if scores:
        ordered = sorted(scores)
        score_summary = {
            "min": round(ordered[0], 4),
            "median": round(statistics.median(ordered), 4),
            "p90": round(ordered[min(len(ordered) - 1, int(len(ordered) * 0.9))], 4),
            "max": round(ordered[-1], 4),
        }

    return {
        "schema_version": SCHEMA_VERSION,
        "generated_at": dt.datetime.now(dt.timezone.utc).isoformat(),
        "method": METHOD,
        "disclaimer": (
            "located only means the snippet is worth reading; it does not prove "
            "the snippet supports the memory. supported and scope_correct remain "
            "unset and every row requires human review."
        ),
        "candidate_count": len(rows),
        "counts": dict(sorted(counts.items())),
        "flagged_matches": flagged_matches,
        "by_memory_type": dict(sorted(by_memory_type.items())),
        "score_summary": score_summary,
        "top_reused_turns": [
            {
                "session_id": session_id,
                "turn_seq": turn_seq,
                "candidate_count": count,
            }
            for (session_id, turn_seq), count in top_turns.most_common(10)
        ],
        "candidates": rows,
    }


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--candidates", required=True, help="candidate JSON or JSONL")
    parser.add_argument("--sessions", required=True, help="sanitized session JSONL")
    parser.add_argument("--out", required=True, help="private attribution report JSON")
    parser.add_argument("--jsonl-out", default=None, help="optional JSONL report")
    parser.add_argument(
        "--arms",
        default="a0",
        help="comma-separated arms to attribute (default: a0)",
    )
    parser.add_argument(
        "--min-score",
        type=float,
        default=0.35,
        help="minimum lexical score for status=located (default: 0.25)",
    )
    parser.add_argument("--top-k", type=int, default=3, help="turns to keep per candidate")
    parser.add_argument(
        "--max-quote-chars",
        type=int,
        default=800,
        help="maximum snippet length in characters (default: 800)",
    )
    parser.add_argument(
        "--allow-repo-output",
        action="store_true",
        help="allow writing inside the repository; use only for synthetic data",
    )
    return parser


def main(argv: list[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    arms = {arm.strip() for arm in args.arms.split(",") if arm.strip()}
    out = Path(args.out)
    ensure_private_output(out, args.allow_repo_output)
    if args.jsonl_out:
        ensure_private_output(Path(args.jsonl_out), args.allow_repo_output)
    try:
        candidates = load_candidates(args.candidates)
        sessions = read_jsonl(args.sessions)
        report = attribute_candidates(
            candidates,
            sessions,
            arms=arms,
            min_score=args.min_score,
            top_k=args.top_k,
            max_quote_chars=args.max_quote_chars,
        )
    except ValueError as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 1

    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(
        json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
    )
    if args.jsonl_out:
        jsonl_out = Path(args.jsonl_out)
        jsonl_out.parent.mkdir(parents=True, exist_ok=True)
        with jsonl_out.open("w", encoding="utf-8") as handle:
            for row in report["candidates"]:
                handle.write(json.dumps(row, ensure_ascii=False) + "\n")

    counts = report["counts"]
    print(
        f"attributed {report['candidate_count']} candidates: "
        f"{counts.get('located', 0)} located, {counts.get('weak', 0)} weak, "
        f"{counts.get('not_found', 0)} not found"
    )
    print(f"wrote attribution report to {out}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
