"""Offline tests for Codex-rollout preparation and sample manifest checks."""
from __future__ import annotations

import json
import sys
import tempfile
import unittest
from pathlib import Path

try:
    from compression import zstd
except ImportError:  # pragma: no cover - depends on interpreter version
    zstd = None

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import memory_review_increment as mri
import memory_review_session_prep as prep


def rollout_line(kind: str, payload: dict) -> str:
    return json.dumps({"type": kind, "payload": payload}, ensure_ascii=False)


def write_rollout(path: Path) -> None:
    lines = [
        rollout_line("session_meta", {"session_id": "raw-session-1"}),
        rollout_line(
            "response_item",
            {
                "type": "message",
                "role": "user",
                "content": [
                    {
                        "type": "input_text",
                        "text": "部署前先检查锁。联系 me@example.com，key sk-abcdefghijklmnopqrstuv，路径 /Users/alice/project。",
                    }
                ],
            },
        ),
        rollout_line(
            "response_item",
            {
                "type": "function_call",
                "call_id": "call-1",
                "name": "exec_command",
                "arguments": '{"cmd":"deploy"}',
            },
        ),
        rollout_line(
            "response_item",
            {
                "type": "function_call_output",
                "call_id": "call-1",
                "output": "Process exited with code 1\nError: lock held",
            },
        ),
        rollout_line(
            "response_item",
            {
                "type": "message",
                "role": "assistant",
                "content": [{"type": "output_text", "text": "锁被占用，先停下。"}],
            },
        ),
        rollout_line(
            "response_item",
            {
                "type": "message",
                "role": "user",
                "content": [{"type": "input_text", "text": "不对，不要清锁，先检查。"}],
            },
        ),
        rollout_line(
            "response_item",
            {
                "type": "message",
                "role": "developer",
                "content": [{"type": "input_text", "text": "hidden developer instruction"}],
            },
        ),
        "{not valid json",
    ]
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text("\n".join(lines) + "\n", encoding="utf-8")


def claude_line(kind: str, payload: dict) -> str:
    return json.dumps({"type": kind, **payload}, ensure_ascii=False)


def write_claude_rollout(path: Path) -> None:
    lines = [
        claude_line(
            "user",
            {
                "sessionId": "claude-raw-1",
                "message": {
                    "role": "user",
                    "content": "部署前先检查锁。联系 me@example.com。",
                },
            },
        ),
        claude_line(
            "assistant",
            {
                "sessionId": "claude-raw-1",
                "cwd": "/tmp/project-a",
                "message": {
                    "role": "assistant",
                    "content": [
                        {"type": "text", "text": "先跑一下部署。"},
                        {
                            "type": "tool_use",
                            "id": "tool-1",
                            "name": "Bash",
                            "input": {"command": "deploy"},
                        },
                    ],
                },
            },
        ),
        claude_line(
            "user",
            {
                "sessionId": "claude-raw-1",
                "cwd": "/tmp/project-b",
                "message": {
                    "role": "user",
                    "content": [
                        {
                            "type": "tool_result",
                            "tool_use_id": "tool-1",
                            "is_error": True,
                            "content": [{"type": "text", "text": "Error: lock held"}],
                        }
                    ],
                },
            },
        ),
        claude_line(
            "assistant",
            {
                "sessionId": "claude-raw-1",
                "message": {
                    "role": "assistant",
                    "content": [{"type": "text", "text": "锁被占用，先停下。"}],
                },
            },
        ),
        claude_line(
            "user",
            {
                "sessionId": "claude-raw-1",
                "message": {"role": "user", "content": "不对，不要清锁，先检查。"},
            },
        ),
        claude_line(
            "user",
            {
                "sessionId": "claude-raw-1",
                "isSidechain": True,
                "message": {"role": "user", "content": "SIDE_CHAIN_SHOULD_BE_SKIPPED"},
            },
        ),
    ]
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text("\n".join(lines) + "\n", encoding="utf-8")


class CodexImportTests(unittest.TestCase):
    @unittest.skipUnless(zstd is not None, "compression.zstd is unavailable")
    def test_reads_zstd_compressed_rollout(self):
        with tempfile.TemporaryDirectory() as tmp:
            plain = Path(tmp) / "rollout-raw-session-1.jsonl"
            write_rollout(plain)
            compressed = plain.with_suffix(".jsonl.zst")
            compressed.write_bytes(zstd.compress(plain.read_bytes()))
            session = prep.read_codex_rollout(compressed)

            self.assertEqual(session["session_id"], prep.read_codex_rollout(plain)["session_id"])
            self.assertEqual(session["stratum"], "correction")
            self.assertEqual(len(session["messages"]), 5)
            self.assertEqual(session["source_malformed_lines"], 1)

    def test_collects_plain_and_compressed_rollouts(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "sessions"
            write_rollout(root / "plain.jsonl")
            (root / "compressed.jsonl.zst").write_bytes(b"placeholder")
            files = prep.collect_rollout_files([str(root)])
        self.assertEqual([path.name for path in files], ["compressed.jsonl.zst", "plain.jsonl"])

    def test_extracts_turns_redacts_and_classifies(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "rollout-raw-session-1.jsonl"
            write_rollout(path)
            session = prep.read_codex_rollout(path)

        self.assertEqual(len(session["session_id"]), 16)
        self.assertNotEqual(session["session_id"], "raw-session-1")
        self.assertEqual(session["stratum"], "correction")
        self.assertEqual(session["source_malformed_lines"], 1)
        self.assertEqual(
            [message["role"] for message in session["messages"]],
            ["user", "assistant", "tool", "assistant", "user"],
        )
        self.assertEqual(
            [message["kind"] for message in session["messages"]],
            ["prose", "tool_call", "tool_result", "prose", "prose"],
        )
        tool_result = session["messages"][2]
        self.assertEqual(tool_result["tool"], "exec_command")
        self.assertEqual(tool_result["status"], "error")
        self.assertNotIn("developer", json.dumps(session, ensure_ascii=False))

        joined = "\n".join(message["text"] for message in session["messages"])
        self.assertIn("<email>", joined)
        self.assertIn("<redacted-api-key>", joined)
        self.assertNotIn("me@example.com", joined)
        self.assertNotIn("sk-abcdefghijklmnopqrstuv", joined)
        self.assertIn("~/project", joined)
        self.assertTrue({"email", "api_key", "home_path"}.issubset(session["privacy_flags"]))

    def test_import_applies_label_and_limit(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "sessions"
            write_rollout(root / "a.jsonl")
            write_rollout(root / "b.jsonl")
            sessions = prep.import_codex_rollouts(
                [str(root)], label="demo", environment="experiment", max_sessions=1
            )
        self.assertEqual(len(sessions), 1)
        self.assertEqual(sessions[0]["project"], "demo")
        self.assertEqual(sessions[0]["namespace"], "demo")
        self.assertEqual(sessions[0]["environment"], "experiment")

    def test_project_hint_comes_from_environment_context(self):
        messages = [
            {
                "turn_seq": 0,
                "role": "user",
                "text": "<environment_context>\n  <cwd>~/Documents/Workspace/sample-project</cwd>\n"
                "  <filesystem><workspace_roots><root>~/Documents/Workspace/sample-project</root>"
                "</workspace_roots></filesystem>\n</environment_context>",
            }
        ]
        self.assertEqual(prep.derive_project_hint(messages), "sample-project")
        self.assertIsNone(prep.derive_project_hint([{"text": "no paths here"}]))

    def test_project_hint_prefers_rollout_cwd_over_import_label(self):
        self.assertEqual(
            prep.derive_project_hint([], ["/tmp/one/sample-project", "/tmp/two/sample-project"]),
            "sample-project",
        )
        self.assertEqual(
            prep.derive_project_hint([], [r"C:\work\sample-project"]),
            "sample-project",
        )
        self.assertIsNone(prep.derive_project_hint([], [str(Path.home())]))


class ClaudeImportTests(unittest.TestCase):
    def test_extracts_tool_use_results_and_skips_sidechains(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "claude-raw-1.jsonl"
            write_claude_rollout(path)
            session = prep.read_claude_rollout(path)

        self.assertEqual(session["source"], "claude-code-rollout")
        self.assertEqual(session["stratum"], "correction")
        self.assertEqual(session["scope_path_count"], 2)
        self.assertEqual(
            [message["role"] for message in session["messages"]],
            ["user", "assistant", "assistant", "tool", "assistant", "user"],
        )
        self.assertEqual(
            [message["kind"] for message in session["messages"]],
            ["prose", "prose", "tool_call", "tool_result", "prose", "prose"],
        )
        tool_call = session["messages"][2]
        self.assertEqual(tool_call["tool"], "Bash")
        tool_result = session["messages"][3]
        self.assertEqual(tool_result["tool"], "Bash")
        self.assertEqual(tool_result["status"], "error")
        joined = "\n".join(message["text"] for message in session["messages"])
        self.assertNotIn("SIDE_CHAIN_SHOULD_BE_SKIPPED", joined)
        self.assertIn("<email>", joined)

    def test_import_applies_label_and_index(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "claude-raw-1.jsonl"
            write_claude_rollout(path)
            sessions = prep.import_claude_rollouts(
                [str(path)], label="claude-demo", environment="local"
            )
            index = prep.build_session_index(sessions)
        self.assertEqual(sessions[0]["project"], "project-a")
        self.assertEqual(sessions[0]["project_hint"], "project-a")
        self.assertEqual(sessions[0]["import_label"], "claude-demo")
        self.assertEqual(sessions[0]["namespace"], "claude-demo")
        self.assertEqual(index[0]["source"], "claude-code-rollout")
        self.assertEqual(index[0]["tool_result_count"], 1)
        self.assertEqual(index[0]["scope_path_count"], 2)
        self.assertIn("<email>", index[0]["first_user_preview"])


class StatusTests(unittest.TestCase):
    def test_derive_status(self):
        self.assertEqual(prep.derive_status("Process exited with code 0"), "ok")
        self.assertEqual(prep.derive_status("process exited with code 1"), "error")
        self.assertEqual(prep.derive_status("Traceback (most recent call last)"), "error")
        self.assertEqual(prep.derive_status("412 tests passed"), "ok")
        self.assertIsNone(prep.derive_status("ordinary text"))


class StratumTests(unittest.TestCase):
    def turn(self, seq: int, role: str, text: str, kind: str = "prose", status: str | None = None):
        return mri.Turn(seq=seq, role=role, kind=kind, text=text, status=status)

    def test_correction_wins(self):
        turns = [
            self.turn(0, "user", "部署前先检查锁。"),
            self.turn(1, "user", "不对，不要清锁，先检查。"),
        ]
        self.assertEqual(prep.classify_stratum(turns), "correction")

    def test_failure_and_validation(self):
        turns = [
            self.turn(0, "user", "修一下这个构建。"),
            self.turn(1, "tool", "error: build failed", kind="tool_result", status="error"),
            self.turn(2, "tool", "cargo build succeeded", kind="tool_result", status="ok"),
        ]
        self.assertEqual(prep.classify_stratum(turns), "failure_fix_verify")

    def test_decision_without_failure(self):
        turns = [self.turn(0, "user", "我们决定采用方案 A。")]
        self.assertEqual(prep.classify_stratum(turns), "decision_no_error")

    def test_short_one_off_is_negative(self):
        turns = [self.turn(0, "user", "dict.get 默认值是什么？")]
        self.assertEqual(prep.classify_stratum(turns), "negative")

    def test_long_session_is_uncategorized(self):
        turns = [self.turn(0, "user", "x" * 500)]
        self.assertEqual(prep.classify_stratum(turns), "uncategorized")


class OutputGuardTests(unittest.TestCase):
    def test_refuses_private_output_inside_repo(self):
        target = prep.REPO_ROOT / "tmp_private_sessions.jsonl"
        with self.assertRaises(ValueError):
            prep.ensure_private_output(target, allow_repo_output=False)
        prep.ensure_private_output(target, allow_repo_output=True)


class ManifestTests(unittest.TestCase):
    def session(self, session_id: str, stratum: str, text: str, baseline=None) -> dict:
        return {
            "session_id": session_id,
            "stratum": stratum,
            "messages": [
                {"turn_seq": 0, "role": "user", "kind": "prose", "text": text}
            ],
            "existing_memories": [],
            "baseline_candidates": baseline or [],
        }

    def test_ready_manifest_counts_and_hash(self):
        sessions = [
            self.session("s1", "correction", "部署前先检查锁。"),
            self.session("s2", "negative", "dict.get 默认值是什么？"),
        ]
        manifest = prep.build_manifest(
            sessions,
            min_sessions=2,
            required_strata=["correction", "negative"],
            sessions_sha256="deadbeef",
        )
        self.assertTrue(manifest["ready"])
        self.assertEqual(manifest["session_count"], 2)
        self.assertEqual(manifest["stratum_counts"], {"correction": 1, "negative": 1})
        self.assertEqual(manifest["message_count"], 2)
        self.assertEqual(manifest["privacy"]["residual_flag_counts"], {})
        self.assertEqual(manifest["multi_scope_candidates"], 0)

    def test_negative_baseline_and_residual_secret_block_readiness(self):
        sessions = [
            self.session(
                "s1",
                "negative",
                "contact me@example.com",
                baseline=[{"content": "should not be here"}],
            )
        ]
        manifest = prep.build_manifest(
            sessions,
            min_sessions=1,
            required_strata=["negative"],
            sessions_sha256="deadbeef",
        )
        self.assertFalse(manifest["ready"])
        self.assertEqual(manifest["negative_sessions_with_baseline"], 1)
        self.assertEqual(manifest["privacy"]["residual_flag_counts"], {"email": 1})
        self.assertTrue(manifest["warnings"])


class CurationTests(unittest.TestCase):
    def test_relabels_and_excludes_sessions(self):
        sessions = [
            {"session_id": "s1", "stratum": "correction", "messages": []},
            {"session_id": "s2", "stratum": "negative", "messages": []},
            {"session_id": "s3", "stratum": "failure_fix_verify", "messages": []},
        ]
        curated, unknown = prep.apply_labels(
            sessions,
            {
                "s1": "multi_scope",
                "s2": {"exclude": True},
                "s3": {"stratum": "decision_no_error"},
            },
        )
        self.assertEqual(unknown, [])
        self.assertEqual([row["session_id"] for row in curated], ["s1", "s3"])
        self.assertEqual(curated[0]["stratum"], "multi_scope")
        self.assertEqual(curated[1]["stratum"], "decision_no_error")

    def test_unknown_label_target_is_rejected(self):
        with self.assertRaises(ValueError):
            prep.apply_labels(
                [{"session_id": "s1", "stratum": "correction", "messages": []}],
                {"missing": "negative"},
            )


if __name__ == "__main__":
    unittest.main()
