"""Offline tests for existing-memory enrichment and A0 baseline collection."""

from __future__ import annotations

import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import memory_review_sources as sources


def memory(
    memory_id: str,
    content: str,
    created_at: str,
    *,
    memory_type: str = "preference",
) -> dict:
    return {
        "id": memory_id,
        "type": memory_type,
        "content": content,
        "instruction": None,
        "namespace": "global",
        "created_at": created_at,
    }


def session(messages: list[dict], *, session_id: str = "s1") -> dict:
    return {
        "session_id": session_id,
        "stratum": "correction",
        "project": "alpha",
        "namespace": "alpha",
        "environment": "local",
        "messages": messages,
    }


def prose(seq: int, role: str, text: str) -> dict:
    return {"turn_seq": seq, "role": role, "kind": "prose", "text": text}


class EnrichSessionsTests(unittest.TestCase):
    def test_same_day_memories_are_excluded_and_relevant_wins(self) -> None:
        item = session([prose(0, "user", "<environment_context>current_date>2026-12-04</environment_context>")])
        memories = [
            memory("old", "部署前必须检查 migration 锁，锁被占用时停止。", "2026-12-03T10:00:00Z"),
            memory("same-day", "部署前必须检查 migration 锁，锁被占用时停止。", "2026-12-04T09:00:00Z"),
            memory("unrelated", "用户喜欢喝咖啡。", "2026-12-02T10:00:00Z"),
        ]
        enriched = sources.enrich_sessions(
            [item],
            memories,
            candidates=[{"session_id": "s1", "content": "部署前要检查 migration 锁"}],
        )
        self.assertEqual([entry["id"] for entry in enriched[0]["existing_memories"]], ["old"])
        self.assertEqual(enriched[0]["existing_memory_cutoff"], "2026-12-04")

    def test_undated_session_uses_default_cutoff(self) -> None:
        item = session([prose(0, "user", "部署前检查 migration 锁")])
        memories = [
            memory("before", "部署前检查 migration 锁", "2026-12-09T10:00:00Z"),
            memory("on-cutoff", "部署前检查 migration 锁", "2026-12-10T10:00:00Z"),
        ]
        enriched = sources.enrich_sessions(
            [item], memories, default_cutoff="2026-12-10", min_score=0.01
        )
        self.assertEqual([entry["id"] for entry in enriched[0]["existing_memories"]], ["before"])

    def test_high_threshold_returns_no_memories(self) -> None:
        item = session([prose(0, "user", "部署前检查 migration 锁")])
        enriched = sources.enrich_sessions(
            [item],
            [memory("old", "部署前检查 migration 锁", "2026-12-01T10:00:00Z")],
            min_score=1.01,
            default_cutoff="2026-12-10",
        )
        self.assertEqual(enriched[0]["existing_memories"], [])


class CurrentSourceTests(unittest.TestCase):
    def test_collects_text_files_and_git_tracked_state(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "docs").mkdir()
            (root / "README.md").write_text("maintainers/ is tracked in git.\n", encoding="utf-8")
            (root / "docs" / "policy.md").write_text("Deploy checks the lock.\n", encoding="utf-8")
            (root / "image.png").write_bytes(b"not text")
            with mock.patch.object(
                sources.subprocess,
                "run",
                return_value=subprocess.CompletedProcess(
                    args=[], returncode=0, stdout="maintainers/README.md\n", stderr=""
                ),
            ):
                documents = sources.collect_current_sources(
                    root,
                    ["README.md", "docs"],
                    git_tracked_prefixes=["maintainers"],
                )
        ids = {document["source_id"] for document in documents}
        self.assertEqual(ids, {"repo:README.md", "repo:docs/policy.md", "git:tracked:maintainers"})
        git_state = next(d for d in documents if d["source_id"] == "git:tracked:maintainers")
        self.assertIn("Git tracks files under maintainers.", git_state["text"])
        self.assertIn("maintainers/README.md", git_state["text"])

    def test_rejects_path_escape_and_missing_path(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "README.md").write_text("ok", encoding="utf-8")
            with self.assertRaises(ValueError):
                sources.collect_current_sources(root, ["../outside.md"])
            with self.assertRaises(ValueError):
                sources.collect_current_sources(root, ["missing.md"])


class TranscriptTests(unittest.TestCase):
    def test_prose_only_tail_is_written(self) -> None:
        item = session(
            [
                prose(0, "user", "A" * 400),
                {"turn_seq": 1, "role": "tool", "kind": "tool_result", "text": "tool output"},
                prose(2, "assistant", "B" * 400),
            ]
        )
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "transcript.jsonl"
            count = sources.build_transcript_tail(item, path, max_bytes=550)
            lines = path.read_text(encoding="utf-8").splitlines()
        self.assertEqual(count, 1)
        self.assertEqual(len(lines), 1)
        payload = json.loads(lines[0])
        self.assertEqual(payload["type"], "assistant")
        self.assertIn("B", payload["message"]["content"][0]["text"])


class ExtractOutputTests(unittest.TestCase):
    def test_parses_instruction_tags_and_skill_alias(self) -> None:
        stdout = """Coverage: 12 line(s) in — 2 extracted, 8 no signal, 2 empty
1. [MUST] Preference — 部署前先检查锁。
   -> 部署前检查 migration 锁。
   tags: ["deploy", "safety"], confidence: 90%
2. [Reference] Skill — 备份后再迁移。
   tags: [], confidence: 80%
Extracted 2 memories.
"""
        parsed = sources.parse_extract_stdout(stdout)
        self.assertEqual(len(parsed), 2)
        self.assertEqual(parsed[0]["tags"], ["deploy", "safety"])
        self.assertEqual(parsed[0]["confidence"], 0.9)
        self.assertEqual(parsed[1]["memory_type"], "procedure")


class CandidateInputTests(unittest.TestCase):
    def test_reads_candidate_array_from_harness_report(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "candidates.json"
            path.write_text(
                json.dumps({"candidates": [{"session_id": "s1", "content": "部署前检查锁"}]}),
                encoding="utf-8",
            )
            rows = sources.read_candidate_rows(path)
        self.assertEqual(rows, [{"session_id": "s1", "content": "部署前检查锁"}])

    def test_reads_jsonl_candidates(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "candidates.jsonl"
            path.write_text(
                json.dumps({"session_id": "s1", "content": "部署前检查锁"}) + "\n",
                encoding="utf-8",
            )
            rows = sources.read_candidate_rows(path)
        self.assertEqual(rows[0]["session_id"], "s1")


class BaselineCollectionTests(unittest.TestCase):
    def test_uses_scratch_db_and_min_friction_zero(self) -> None:
        item = session([prose(0, "user", "部署前先检查锁。")])
        stdout = """1. [Reference] Preference — 部署前先检查锁。
   tags: [], confidence: 85%
Extracted 1 memories.
"""
        completed = subprocess.CompletedProcess(args=[], returncode=0, stdout=stdout, stderr="")
        with tempfile.TemporaryDirectory() as directory, mock.patch.object(
            sources.subprocess, "run", return_value=completed
        ) as run:
            collected = sources.collect_baselines(
                [item],
                memvault_bin="memvault-cli",
                work_dir=directory,
                scratch_db=Path(directory) / "scratch.db",
            )
        command = run.call_args.args[0]
        self.assertIn("--db", command)
        self.assertEqual(command[command.index("--db") + 1], str(Path(directory) / "scratch.db"))
        self.assertEqual(run.call_args.kwargs["env"]["MEMVAULT_HOOK_EXTRACT_MIN_FRICTION"], "0")
        self.assertEqual(len(collected[0]["baseline_candidates"]), 1)
        self.assertIsNone(collected[0]["baseline_meta"]["error"])

    def test_timeout_is_recorded_without_raising(self) -> None:
        item = session([prose(0, "user", "部署前先检查锁。")])
        with tempfile.TemporaryDirectory() as directory, mock.patch.object(
            sources.subprocess,
            "run",
            side_effect=subprocess.TimeoutExpired(cmd="memvault-cli", timeout=1),
        ):
            collected = sources.collect_baselines(
                [item],
                memvault_bin="memvault-cli",
                work_dir=directory,
                timeout=1,
            )
        self.assertEqual(collected[0]["baseline_candidates"], [])
        self.assertIn("timeout", collected[0]["baseline_meta"]["error"])


if __name__ == "__main__":
    unittest.main()
