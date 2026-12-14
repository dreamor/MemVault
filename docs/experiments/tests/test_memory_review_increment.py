"""Offline unit tests for the memory-review increment harness.

These tests never call a model or touch a database. They pin the context
boundaries, evidence grounding, relation handling and scoring contract that
the experiment depends on.
"""
from __future__ import annotations

import json
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import memory_review_increment as mri


def session_with(messages: list[dict], **extra) -> dict:
    session = {
        "session_id": "test-session",
        "stratum": "correction",
        "project": "alpha-api",
        "namespace": "alpha-api",
        "environment": "production",
        "outcome": {"status": "success"},
        "existing_memories": [],
        "baseline_candidates": [],
        "messages": messages,
    }
    session.update(extra)
    return session


def message(seq: int, role: str, text: str, kind: str = "prose", **extra) -> dict:
    item = {"turn_seq": seq, "role": role, "kind": kind, "text": text}
    item.update(extra)
    return item


def parsed_with_one_memory(**memory_overrides) -> dict:
    memory = {
        "action": "add",
        "memory_type": "preference",
        "content": "部署 alpha-api 前先检查 migration 锁；锁被占用时停止并通知用户。",
        "priority": "REFERENCE",
        "scope": {"namespace": "alpha-api", "project": "alpha-api", "environment": "production"},
        "evidence": [{"turn_seq": 0, "quote": "部署前先检查 migration 锁"}],
        "relation_to_existing": {"type": "new", "target_id": None},
        "confidence": 0.8,
    }
    memory.update(memory_overrides)
    return {"decision": "propose", "reason": "explicit user correction", "memories": [memory]}


class ContextArmTests(unittest.TestCase):
    def setUp(self):
        self.session = session_with(
            [
                message(0, "user", "部署前先检查 migration 锁。"),
                message(1, "assistant", "我直接清掉锁。"),
                message(2, "user", "不对，不要清锁，先检查锁，占用就停下。"),
                message(3, "assistant", "明白，我只检查，不清理。"),
                message(4, "user", "以后都用中文回答。"),
                message(5, "assistant", "cargo build --locked", kind="tool_call", tool="shell"),
                message(6, "assistant", "error: Cargo.lock needs to be updated", kind="tool_result", tool="shell", status="error"),
                message(7, "assistant", "412 tests passed.", kind="tool_result", tool="shell", status="ok"),
            ],
            existing_memories=[{"id": "mem-1", "memory_type": "preference", "content": "旧记忆"}],
        )

    def test_a1_contains_only_user_prose(self):
        bundle = mri.build_context_bundle(self.session, "a1")
        self.assertEqual([turn.seq for turn in bundle.turns], [0, 2, 4])
        self.assertTrue(all(turn.role == "user" and turn.kind == "prose" for turn in bundle.turns))

    def test_b_adds_prose_near_user_corrections(self):
        bundle = mri.build_context_bundle(self.session, "b")
        seqs = {turn.seq for turn in bundle.turns}
        self.assertTrue({1, 3}.issubset(seqs))
        self.assertNotIn(5, seqs)
        self.assertNotIn(6, seqs)

    def test_c1_adds_tool_failure_and_validation_windows(self):
        bundle = mri.build_context_bundle(self.session, "c1")
        seqs = {turn.seq for turn in bundle.turns}
        self.assertTrue({5, 6, 7}.issubset(seqs))
        kinds = {turn.kind for turn in bundle.turns}
        self.assertIn("tool_call", kinds)
        self.assertIn("tool_result", kinds)

    def test_c2_carries_existing_memories_as_context_only(self):
        c1 = mri.build_context_bundle(self.session, "c1")
        c2 = mri.build_context_bundle(self.session, "c2")
        self.assertEqual(c1.existing_memories, [])
        self.assertEqual(len(c2.existing_memories), 1)
        self.assertEqual(c2.existing_memories[0]["id"], "mem-1")
        rendered = mri.render_context(c2)
        self.assertIn("EXISTING MEMORIES", rendered)
        self.assertIn("not independent evidence", rendered)

    def test_fit_bundle_bounds_a_thousand_turn_session(self):
        session = session_with(
            [message(seq, "user", f"message {seq} " + "x" * 100) for seq in range(100)]
        )
        bundle = mri.build_context_bundle(session, "a1")
        rendered = mri.render_context(bundle, max_chars=2000)
        self.assertLessEqual(len(rendered), 2100)
        self.assertIn("[turn 99", rendered)
        self.assertIn("context truncated", rendered)


class EvidenceTests(unittest.TestCase):
    def setUp(self):
        self.session = session_with(
            [message(0, "user", "部署前先检查 migration 锁，锁被占用就停止。")]
        )
        self.visible = mri.build_context_bundle(self.session, "a1").turns

    def test_matching_quote_is_grounded(self):
        candidates, errors = mri.normalize_candidates(
            self.session, "a1", parsed_with_one_memory(), self.visible
        )
        self.assertEqual(errors, [])
        self.assertEqual(len(candidates), 1)
        self.assertTrue(candidates[0]["grounded"])
        self.assertEqual(candidates[0]["evidence_problems"], [])

    def test_missing_quote_is_not_grounded(self):
        parsed = parsed_with_one_memory(
            evidence=[{"turn_seq": 0, "quote": "这是模型编造的原话"}]
        )
        candidates, _ = mri.normalize_candidates(self.session, "a1", parsed, self.visible)
        self.assertEqual(len(candidates), 1)
        self.assertFalse(candidates[0]["grounded"])
        self.assertTrue(candidates[0]["evidence_problems"])

    def test_missing_correction_target_is_a_relation_problem_only(self):
        parsed = parsed_with_one_memory(
            relation_to_existing={"type": "correction", "target_id": None}
        )
        candidates, _ = mri.normalize_candidates(self.session, "a1", parsed, self.visible)
        self.assertEqual(len(candidates), 1)
        self.assertTrue(candidates[0]["grounded"])
        self.assertEqual(candidates[0]["evidence_problems"], [])
        self.assertTrue(candidates[0]["relation_problems"])

    def test_no_op_produces_no_candidates(self):
        candidates, errors = mri.normalize_candidates(
            self.session, "a1", {"decision": "no_op", "memories": []}, self.visible
        )
        self.assertEqual(candidates, [])
        self.assertEqual(errors, [])

    def test_scope_project_is_repaired_when_model_echoes_import_bucket(self):
        session = session_with(
            [message(0, "user", "部署前先检查 migration 锁，锁被占用就停止。")],
            project="sample-project",
            namespace="imported-bucket",
            project_hint="sample-project",
            import_label="imported-bucket",
        )
        visible = mri.build_context_bundle(session, "a1").turns
        parsed = parsed_with_one_memory(
            scope={
                "namespace": "imported-bucket",
                "project": "imported-bucket",
                "environment": "local",
            }
        )

        candidates, errors = mri.normalize_candidates(session, "a1", parsed, visible)
        self.assertEqual(errors, [])
        self.assertEqual(candidates[0]["scope"]["project"], "sample-project")
        self.assertEqual(candidates[0]["scope"]["namespace"], "imported-bucket")
        self.assertTrue(candidates[0]["scope_repaired"])

    def test_explicit_narrow_project_is_not_repaired(self):
        session = session_with(
            [message(0, "user", "部署前先检查 migration 锁，锁被占用就停止。")],
            project="sample-project",
            namespace="imported-bucket",
            project_hint="sample-project",
            import_label="imported-bucket",
        )
        visible = mri.build_context_bundle(session, "a1").turns
        parsed = parsed_with_one_memory(
            scope={
                "namespace": "imported-bucket",
                "project": "narrow-component",
                "environment": "local",
            }
        )

        candidates, _ = mri.normalize_candidates(session, "a1", parsed, visible)
        self.assertEqual(candidates[0]["scope"]["project"], "narrow-component")
        self.assertFalse(candidates[0]["scope_repaired"])


class ParsingTests(unittest.TestCase):
    def test_parse_json_object_accepts_markdown_fence(self):
        parsed, error = mri.parse_json_object('```json\n{"decision": "no_op", "memories": []}\n```')
        self.assertIsNone(error)
        self.assertEqual(parsed["decision"], "no_op")

    def test_parse_json_object_rejects_prose_without_object(self):
        parsed, error = mri.parse_json_object("no memories here")
        self.assertIsNone(parsed)
        self.assertIn("no JSON object", error)

    def test_parse_json_object_ignores_trailing_model_prose(self):
        text = (
            '{"decision":"no_op","reason":"thin evidence","memories":[]}'
            " The assistant then explained itself and emitted {not json}."
        )
        parsed, error = mri.parse_json_object(text)
        self.assertIsNone(error)
        self.assertEqual(parsed["decision"], "no_op")

    def test_annotation_template_carries_scope_and_relation(self):
        data = {
            "candidates": [
                {
                    "candidate_id": "c1",
                    "session_id": "s1",
                    "stratum": "correction",
                    "arm": "c1",
                    "memory_type": "preference",
                    "content": "claim",
                    "scope": {"namespace": "alpha-api"},
                    "relation_to_existing": {"type": "scope_variant", "target_id": "mem-1"},
                    "evidence": [{"turn_seq": 0, "quote": "claim"}],
                    "grounded": True,
                    "evidence_problems": [],
                    "relation_problems": [],
                }
            ]
        }
        row = mri.annotation_template(data)[0]
        self.assertEqual(row["proposed_scope"], {"namespace": "alpha-api"})
        self.assertEqual(row["relation_to_existing"]["type"], "scope_variant")
        self.assertTrue(row["harness_grounded"])

    def test_blind_template_omits_arm_and_stratum(self):
        data = {
            "candidates": [
                {
                    "candidate_id": "c1",
                    "session_id": "s1",
                    "stratum": "correction",
                    "arm": "c1",
                    "memory_type": "preference",
                    "content": "claim",
                }
            ]
        }
        row = mri.annotation_template(data, blind=True)[0]
        self.assertNotIn("arm", row)
        self.assertNotIn("stratum", row)
        self.assertEqual(row["candidate_id"], "c1")

    def test_compact_prompt_profile_stays_short(self):
        session = session_with([message(0, "user", "部署前先检查 migration 锁。")])
        prompt = mri.build_prompt(session, "a1", "context", profile="compact")
        self.assertIn("Return only the JSON object now.", prompt)
        self.assertNotIn(mri.SCHEMA_TEXT, prompt)
        with self.assertRaises(ValueError):
            mri.build_prompt(session, "a1", "context", profile="missing")


class RegroundTests(unittest.TestCase):
    def candidate(self, **overrides) -> dict:
        row = {
            "candidate_id": "c1",
            "session_id": "test-session",
            "arm": "a1",
            "source": "model",
            "evidence": [{"turn_seq": 0, "quote": "部署前先检查 migration 锁"}],
            "grounded": False,
            "evidence_problems": ["quote not found in turn 9"],
        }
        row.update(overrides)
        return row

    def test_recomputes_stale_grounding_false(self):
        session = session_with([message(0, "user", "部署前先检查 migration 锁。")])
        data = {"candidates": [self.candidate()]}
        regrounded, audit = mri.reground_candidates(data, [session])
        candidate = regrounded["candidates"][0]
        self.assertTrue(candidate["grounded"])
        self.assertEqual(candidate["evidence_problems"], [])
        self.assertEqual(audit["counts"]["false_to_true"], 1)
        self.assertEqual(audit["counts"]["changed"], 1)

    def test_unique_quote_is_retargeted(self):
        session = session_with(
            [
                message(0, "user", "先看一下当前状态。"),
                message(3, "user", "以后部署前先检查 migration 锁。"),
            ]
        )
        data = {
            "candidates": [
                self.candidate(
                    evidence=[{"turn_seq": 0, "quote": "以后部署前先检查 migration 锁"}]
                )
            ]
        }
        regrounded, audit = mri.reground_candidates(data, [session])
        candidate = regrounded["candidates"][0]
        self.assertTrue(candidate["grounded"])
        self.assertEqual(candidate["evidence"][0]["turn_seq"], 3)
        self.assertEqual(audit["counts"]["retargeted_evidence"], 1)
        self.assertFalse(data["candidates"][0]["evidence"][0]["turn_seq"] == 3)

    def test_ambiguous_quote_is_rejected(self):
        session = session_with(
            [
                message(0, "user", "以后部署前先检查 migration 锁。"),
                message(2, "assistant", "以后部署前先检查 migration 锁。"),
            ]
        )
        data = {
            "candidates": [
                self.candidate(
                    evidence=[{"turn_seq": 1, "quote": "以后部署前先检查 migration 锁"}]
                )
            ]
        }
        regrounded, audit = mri.reground_candidates(data, [session])
        candidate = regrounded["candidates"][0]
        self.assertFalse(candidate["grounded"])
        self.assertIn("ambiguous", candidate["evidence_problems"][0])
        self.assertEqual(audit["counts"]["unresolved_candidates"], 1)

    def test_a0_without_evidence_is_not_evaluable(self):
        session = session_with([])
        data = {
            "candidates": [
                {
                    "candidate_id": "a0-1",
                    "session_id": "test-session",
                    "arm": "a0",
                    "source": "baseline",
                    "evidence": [],
                    "grounded": None,
                    "evidence_problems": [],
                }
            ]
        }
        regrounded, audit = mri.reground_candidates(data, [session])
        self.assertIsNone(regrounded["candidates"][0]["grounded"])
        self.assertEqual(audit["counts"]["not_evaluable_candidates"], 1)

    def test_missing_session_is_recorded_not_silently_grounded(self):
        data = {"candidates": [self.candidate(session_id="missing")]}
        regrounded, audit = mri.reground_candidates(data, [])
        candidate = regrounded["candidates"][0]
        self.assertFalse(candidate["grounded"])
        self.assertIn("not available", candidate["evidence_problems"][0])
        self.assertEqual(audit["counts"]["unresolved_candidates"], 1)


class ScoringTests(unittest.TestCase):
    def candidate(self, cid: str, arm: str, session_id: str, content: str) -> dict:
        return {
            "candidate_id": cid,
            "arm": arm,
            "session_id": session_id,
            "memory_type": "preference",
            "content": content,
            "normalized_content": mri._norm_text(content),
        }

    def annotation(self, **overrides) -> dict:
        row = {
            "valuable": True,
            "grounded": True,
            "supported": True,
            "scope_correct": True,
            "overgeneralized": False,
            "duplicate": False,
            "source_known": False,
            "review_seconds": 10,
        }
        row.update(overrides)
        return row

    def test_increment_negative_controls_and_review_burden(self):
        data = {
            "run": {"session_count": 2},
            "session_runs": [
                {"session_id": "s1", "stratum": "correction", "arm": "a1", "error": None},
                {"session_id": "s1", "stratum": "correction", "arm": "b", "error": None},
                {"session_id": "neg", "stratum": "negative", "arm": "b", "error": "invalid JSON"},
            ],
            "sessions": [
                {"session_id": "s1", "stratum": "correction"},
                {"session_id": "neg", "stratum": "negative"},
            ],
            "candidates": [
                self.candidate("c1", "a1", "s1", "claim A"),
                self.candidate("c2", "a1", "s1", "claim B"),
                self.candidate("c3", "b", "s1", "claim A"),
                self.candidate("c4", "b", "s1", "claim C"),
                self.candidate("c5", "b", "neg", "noise"),
            ],
        }
        annotations = {
            "c1": self.annotation(review_seconds=10),
            "c2": self.annotation(valuable=False, review_seconds=30),
            "c3": self.annotation(valuable=False, duplicate=True, review_seconds=15),
            "c4": self.annotation(source_known=True, review_seconds=20),
            "c5": self.annotation(valuable=False, grounded=False, supported=False, review_seconds=40),
        }

        report = mri.score_candidates(data, annotations)

        a1 = report["summary"]["a1"]
        self.assertEqual(a1["valuable_count"], 1)
        self.assertEqual(a1["valuable_precision"], 0.5)
        self.assertEqual(a1["review_burden_candidates_per_valuable"], 2.0)
        self.assertEqual(a1["review_seconds_per_valuable"], 40.0)

        b = report["summary"]["b"]
        self.assertEqual(b["candidate_count"], 3)
        self.assertAlmostEqual(b["duplicate_rate"], 1 / 3)
        self.assertEqual(b["source_known_count"], 1)
        self.assertEqual(b["unique_new_valuable_count"], 0)
        self.assertEqual(b["safe_unique_new_valuable_count"], 0)
        self.assertEqual(b["model_run_count"], 2)
        self.assertEqual(b["error_run_count"], 1)
        self.assertEqual(b["error_rate"], 0.5)
        self.assertEqual(b["candidates_per_valid_run"], 3.0)

        incremental = report["incremental"]["b"]
        self.assertEqual(incremental["new_vs_a1_candidate_count"], 2)
        self.assertEqual(incremental["new_vs_a1_valuable_count"], 1)
        self.assertEqual(incremental["new_vs_a1_valuable_precision"], 0.5)
        self.assertEqual(incremental["new_vs_a1_unique_valuable_count"], 0)
        self.assertEqual(incremental["new_vs_a1_safe_unique_valuable_count"], 0)

        self.assertEqual(report["negative_controls"]["a1"]["no_op_accuracy"], 1.0)
        self.assertEqual(report["negative_controls"]["b"]["no_op_accuracy"], 0.0)

    def test_unique_new_value_excludes_duplicates_and_source_known(self):
        data = {
            "run": {"session_count": 1},
            "sessions": [{"session_id": "s1", "stratum": "correction"}],
            "candidates": [
                self.candidate("a1", "a1", "s1", "claim A"),
                self.candidate("b1", "b", "s1", "claim B"),
                self.candidate("b2", "b", "s1", "claim C"),
                self.candidate("b3", "b", "s1", "claim D"),
                self.candidate("b4", "b", "s1", "claim E"),
            ],
        }
        annotations = {
            "a1": self.annotation(review_seconds=10),
            "b1": self.annotation(review_seconds=10),
            "b2": self.annotation(source_known=True, review_seconds=10),
            "b3": self.annotation(duplicate=True, review_seconds=10),
            "b4": self.annotation(supported=False, review_seconds=10),
        }

        report = mri.score_candidates(data, annotations)
        b = report["summary"]["b"]
        self.assertEqual(b["annotated_count"], 4)
        self.assertEqual(b["valuable_count"], 4)
        self.assertEqual(b["duplicate_rate"], 0.25)
        self.assertEqual(b["source_known_count"], 1)
        self.assertEqual(b["unique_new_valuable_count"], 2)
        self.assertEqual(b["safe_unique_new_valuable_count"], 1)
        self.assertEqual(b["review_burden_candidates_per_unique_new_valuable"], 2.0)
        self.assertEqual(b["review_seconds_per_unique_new_valuable"], 20.0)

        incremental = report["incremental"]["b"]
        self.assertEqual(incremental["new_vs_a1_candidate_count"], 4)
        self.assertEqual(incremental["new_vs_a1_unique_valuable_count"], 2)
        self.assertEqual(incremental["new_vs_a1_safe_unique_valuable_count"], 1)

    def test_early_exit_annotations_use_per_field_denominators(self):
        data = {
            "run": {"session_count": 1},
            "sessions": [{"session_id": "s1", "stratum": "correction"}],
            "candidates": [
                self.candidate("a1", "a1", "s1", "claim A"),
                self.candidate("b1", "b", "s1", "claim B"),
                self.candidate("b2", "b", "s1", "claim C"),
                self.candidate("b3", "b", "s1", "claim D"),
            ],
        }
        annotations = {
            # Early exit: not valuable, so the rater skipped the rest.
            "a1": {"candidate_id": "a1", "valuable": False, "notes": ""},
            "b1": self.annotation(grounded=True, review_seconds=10),
            "b2": self.annotation(grounded=False, supported=False, review_seconds=10),
            "b3": {"candidate_id": "b3", "valuable": False, "notes": ""},
        }

        report = mri.score_candidates(data, annotations)
        b = report["summary"]["b"]
        self.assertEqual(b["annotated_count"], 3)
        self.assertEqual(b["answered_counts"]["valuable"], 3)
        self.assertEqual(b["answered_counts"]["grounded"], 2)
        self.assertAlmostEqual(b["grounded_rate"], 0.5)
        self.assertEqual(b["unique_new_valuable_count"], 2)
        # Unanswered evidence fields must not be counted as failures.
        self.assertEqual(b["grounded_rate"], 0.5)

        a1 = report["summary"]["a1"]
        self.assertEqual(a1["answered_counts"]["grounded"], 0)
        self.assertIsNone(a1["grounded_rate"])
        self.assertEqual(a1["valuable_precision"], 0.0)

    def test_empty_template_rows_are_not_counted_as_annotations(self):
        data = {
            "run": {"session_count": 1},
            "sessions": [{"session_id": "s1", "stratum": "correction"}],
            "candidates": [self.candidate("c1", "a1", "s1", "claim A")],
        }
        template_row = {
            "candidate_id": "c1",
            "valuable": None,
            "grounded": None,
            "supported": None,
            "scope_correct": None,
            "overgeneralized": None,
            "duplicate": None,
            "relation": None,
            "review_seconds": None,
            "notes": "",
        }
        report = mri.score_candidates(data, {"c1": template_row})
        self.assertEqual(report["summary"]["a1"]["annotated_count"], 0)
        self.assertEqual(report["annotation_coverage"]["annotated"], 0)


class GenerateTests(unittest.TestCase):
    def test_generate_candidates_uses_injected_chat_fn(self):
        session = session_with(
            [message(0, "user", "部署前先检查 migration 锁。")],
            baseline_candidates=[],
        )
        reply_payload = parsed_with_one_memory(
            evidence=[{"turn_seq": 0, "quote": "部署前先检查 migration 锁"}]
        )
        calls: list[tuple[str, str]] = []

        def fake_chat(config, system, user):
            calls.append((system, user))
            return mri.ModelReply(text=json.dumps(reply_payload, ensure_ascii=False), usage={"total_tokens": 42})

        data = mri.generate_candidates(
            [session],
            ["a1"],
            mri.ModelConfig(base_url="http://127.0.0.1:1/v1", model="fake"),
            chat_fn=fake_chat,
        )

        self.assertEqual(len(calls), 1)
        self.assertEqual(len(data["candidates"]), 1)
        self.assertEqual(data["candidates"][0]["arm"], "a1")
        self.assertTrue(data["candidates"][0]["grounded"])
        self.assertIsNone(data["session_runs"][0]["error"])
        self.assertGreater(data["session_runs"][0]["context_chars"], 0)
        self.assertEqual(data["session_runs"][0]["usage"], {"total_tokens": 42})

    def test_generate_candidates_records_prompt_profile(self):
        session = session_with([message(0, "user", "部署前先检查 migration 锁。")])
        systems: list[str] = []

        def fake_chat(config, system, user):
            systems.append(system)
            return mri.ModelReply(text=json.dumps({"decision": "no_op", "memories": []}))

        data = mri.generate_candidates(
            [session],
            ["a1"],
            mri.ModelConfig(base_url="http://127.0.0.1:1/v1", model="fake"),
            prompt_profile="compact",
            chat_fn=fake_chat,
        )
        self.assertEqual(len(systems), 1)
        self.assertIn("ONE coding-agent session", systems[0])
        self.assertEqual(data["run"]["prompt_profile"], "compact")

    def test_generate_candidates_retries_invalid_json(self):
        session = session_with([message(0, "user", "部署前先检查 migration 锁。")])
        payload = parsed_with_one_memory(
            evidence=[{"turn_seq": 0, "quote": "部署前先检查 migration 锁"}]
        )
        replies = iter(
            [
                mri.ModelReply(text="not json"),
                mri.ModelReply(text=json.dumps(payload, ensure_ascii=False)),
            ]
        )
        calls: list[int] = []

        def fake_chat(config, system, user):
            calls.append(1)
            return next(replies)

        data = mri.generate_candidates(
            [session],
            ["a1"],
            mri.ModelConfig(base_url="http://127.0.0.1:1/v1", model="fake"),
            model_retries=1,
            chat_fn=fake_chat,
        )
        self.assertEqual(len(calls), 2)
        self.assertEqual(len(data["candidates"]), 1)
        self.assertEqual(data["session_runs"][0]["model_attempts"], 2)
        self.assertIsNone(data["session_runs"][0]["error"])


class FixtureTests(unittest.TestCase):
    def test_synthetic_fixture_loads_and_builds_every_arm(self):
        path = Path(__file__).resolve().parents[1] / "fixtures" / "memory_review_sessions.example.jsonl"
        sessions = mri.load_sessions(path)
        self.assertEqual(len(sessions), 5)
        self.assertEqual(
            {session["stratum"] for session in sessions},
            {"correction", "failure_fix_verify", "decision_no_error", "negative", "multi_scope"},
        )
        for session in sessions:
            seqs = [item["turn_seq"] for item in session["messages"]]
            self.assertEqual(len(seqs), len(set(seqs)), session["session_id"])
            for arm in ("a1", "b", "c1", "c2"):
                bundle = mri.build_context_bundle(session, arm)
                self.assertTrue(bundle.turns, f"{session['session_id']} produced an empty {arm} context")
                mri.render_context(bundle)


if __name__ == "__main__":
    unittest.main()
