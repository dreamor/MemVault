"""Offline tests for the A0 evidence-attribution prototype.

The prototype only ranks candidate source turns; it never claims support and
never writes to a database. These tests pin that boundary.
"""

from __future__ import annotations

import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import memory_review_attribution as mra


def message(seq: int, role: str, kind: str, text: str) -> dict:
    return {"turn_seq": seq, "role": role, "kind": kind, "text": text}


def session_with(messages: list[dict], session_id: str = "test-session") -> dict:
    return {"session_id": session_id, "messages": messages}


def candidate(content: str, *, instruction: str | None = None, **extra) -> dict:
    item = {
        "candidate_id": "cand-1",
        "session_id": "test-session",
        "arm": "a0",
        "memory_type": "preference",
        "content": content,
        "instruction": instruction,
        "evidence": [],
    }
    item.update(extra)
    return item


class AttributionTests(unittest.TestCase):
    def attribute(self, candidate_item: dict, session: dict, **overrides):
        options = {"min_score": 0.25, "top_k": 3, "max_quote_chars": 800}
        options.update(overrides)
        return mra.attribute_candidate(candidate_item, session, **options)

    def test_user_preference_is_located(self):
        session = session_with(
            [
                message(
                    0,
                    "user",
                    "prose",
                    "部署前先看 migration 锁，锁被占用就不要部署。",
                )
            ]
        )
        result = self.attribute(
            candidate("用户要求部署前先检查 migration 锁，锁被占用时不要部署。"),
            session,
        )
        self.assertEqual(result["status"], "located")
        self.assertEqual(result["best"]["turn_seq"], 0)
        self.assertEqual(result["best"]["role"], "user")
        self.assertIsNone(result["supported"])
        self.assertFalse(result["inbox_eligible"])

    def test_assistant_prose_is_not_evidence(self):
        session = session_with(
            [
                message(0, "assistant", "prose", "部署前先看 migration 锁，锁被占用就不要部署。"),
                message(1, "user", "prose", "今天先聊点别的。"),
            ]
        )
        result = self.attribute(
            candidate("用户要求部署前先检查 migration 锁，锁被占用时不要部署。"),
            session,
        )
        self.assertEqual(result["status"], "not_found")
        self.assertIsNone(result["best"])

    def test_tool_result_can_support_a_fact_candidate(self):
        session = session_with(
            [
                message(
                    3,
                    "tool",
                    "tool_result",
                    "migration lock is held by pid 4242 after the retry",
                )
            ]
        )
        result = self.attribute(
            candidate(
                "部署时 migration 锁曾被 pid 4242 占用。", memory_type="fact"
            ),
            session,
        )
        self.assertEqual(result["status"], "located")
        self.assertEqual(result["best"]["role"], "tool")
        self.assertEqual(result["best"]["turn_seq"], 3)

    def test_tool_turn_carries_automation_flag_to_a_clean_snippet(self):
        session = session_with(
            [
                message(
                    9,
                    "tool",
                    "tool_result",
                    "<heartbeat><automation_id>memvault</automation_id>\n"
                    "落后时报告并提醒用户在插件页更新/重装后重新信任 hook。",
                )
            ]
        )
        result = self.attribute(
            candidate("用户要求插件缓存落后时提醒重新信任 hook。"),
            session,
        )
        self.assertEqual(result["status"], "located")
        self.assertIn(
            "possible_automation_instruction", result["best"]["flags"]
        )

    def test_existing_evidence_is_skipped(self):
        item = candidate("用户要求部署前先检查 migration 锁。")
        item["evidence"] = [{"turn_seq": 0, "quote": "部署前先看 migration 锁"}]
        result = self.attribute(item, session_with([]))
        self.assertEqual(result["status"], "skipped_existing_evidence")

    def test_host_instructions_are_not_user_evidence(self):
        session = session_with(
            [
                message(
                    0,
                    "user",
                    "prose",
                    "# AGENTS.md instructions for /repo\n"
                    "部署前先检查 migration 锁，锁被占用时不要部署。",
                )
            ]
        )
        result = self.attribute(
            candidate("用户要求部署前先检查 migration 锁，锁被占用时不要部署。"),
            session,
        )
        self.assertEqual(result["status"], "not_found")

    def test_below_threshold_is_weak(self):
        session = session_with(
            [message(0, "user", "prose", "这个问题报告挺长，我先看一下。")]
        )
        result = self.attribute(
            candidate(
                "用户偏好先分析问题报告，判断哪些问题与当前系统的题目相关，再动手修复。"
            ),
            session,
        )
        self.assertEqual(result["status"], "weak")

    def test_missing_session_is_recorded(self):
        report = mra.attribute_candidates(
            [candidate("任何内容")],
            [],
            arms={"a0"},
            min_score=0.25,
            top_k=3,
            max_quote_chars=800,
        )
        self.assertEqual(report["counts"], {"session_unavailable": 1})
        self.assertEqual(
            report["candidates"][0]["attribution"]["status"], "session_unavailable"
        )

    def test_arms_filter_and_top_k_alternatives(self):
        session = session_with(
            [
                message(0, "user", "prose", "部署前先看 migration 锁。"),
                message(1, "user", "prose", "migration 锁被占用就不要部署。"),
            ]
        )
        report = mra.attribute_candidates(
            [
                candidate("部署前先检查 migration 锁，锁被占用时不要部署。"),
                candidate("用户要求部署前先检查 migration 锁。", arm="b"),
            ],
            [session],
            arms={"a0"},
            min_score=0.25,
            top_k=2,
            max_quote_chars=800,
        )
        self.assertEqual(report["candidate_count"], 1)
        attribution = report["candidates"][0]["attribution"]
        self.assertEqual(attribution["status"], "located")
        self.assertEqual(len(attribution["alternatives"]), 1)


if __name__ == "__main__":
    unittest.main()
