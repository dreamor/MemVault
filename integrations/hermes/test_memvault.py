"""Offline stdlib contract tests; urlopen is mocked, with no model or store."""

import importlib.util
import io
import json
import os
from pathlib import Path
import sqlite3
import tempfile
import unittest
from unittest.mock import patch
import urllib.error
import urllib.parse


NAMED_AGENT = "hermes-contract-agent"
FAKE_KEY = "fake-hermes-api-key"
ENV_KEYS = (
    "MEMVAULT_HTTP_URL",
    "MEMVAULT_AGENT_ID",
    "MEMVAULT_API_KEY",
    "MEMVAULT_HOOK_EXTRACT",
    "MEMVAULT_HOOK_EXTRACT_MAX_MESSAGES",
    "MEMVAULT_TIMEOUT",
    "MEMVAULT_HERMES_HOME",
    "HERMES_HOME",
)


class MemVaultHermesPluginTests(unittest.TestCase):
    def load_plugin(self, handler, **env):
        # Each test reloads actor/hook config and restores every env/global mutation.
        self.enterContext(patch.dict(os.environ))
        for key in ENV_KEYS:
            os.environ.pop(key, None)
        os.environ.update({
            "MEMVAULT_HTTP_URL": "http://memvault.test",
            "MEMVAULT_HOOK_EXTRACT": "1",
            **env,
        })
        self.requests = []

        def urlopen(req, timeout):
            url = urllib.parse.urlsplit(req.full_url)
            self.assertEqual(url.netloc, "memvault.test")
            self.assertEqual(timeout, 5)
            request = {
                "url": url.path + (f"?{url.query}" if url.query else ""),
                "method": req.get_method(),
                "headers": {key.lower(): value for key, value in req.header_items()},
                "body": json.loads(req.data) if req.data else None,
            }
            status, text = handler(request)
            self.requests.append({**request, "status": status})
            if status != 200:
                # Real urllib HTTPError, as urlopen raises for HTTP 401/500.
                raise urllib.error.HTTPError(
                    req.full_url, status, "error", {}, io.BytesIO(text.encode())
                )
            return io.BytesIO(text.encode())

        self.enterContext(patch("urllib.request.urlopen", side_effect=urlopen))
        spec = importlib.util.spec_from_file_location(
            "hermes_memvault_contract", Path(__file__).with_name("__init__.py")
        )
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        return module, module.MemVaultPlugin()

    def keyed_response(self, request):
        # /extract authenticates headers; JSON agent_id is not authorization.
        actor = request["headers"].get("x-memvault-agent-id", "admin")
        if actor != NAMED_AGENT or request["headers"].get("x-memvault-api-key") != FAKE_KEY:
            return 401, "unauthorized"
        self.assertEqual(request["method"], "POST")
        self.assertEqual(request["body"]["agent_id"], actor)
        if request["url"] == "/api/session?output=plain":
            return 200, "remember this"
        self.assertEqual(request["url"], "/api/extract")
        self.assertEqual(request["body"]["source_id"], actor)
        self.assertIs(request["body"]["auto_save"], True)
        return self.extract_response()

    @staticmethod
    def extract_response():
        return 200, json.dumps({
            "ok": True,
            "data": {"memories": [{"content": "fake draft"}], "saved_ids": ["fake-draft-1"]},
        })

    def make_state_db(self, home: str, rows: list[tuple[str, str, str]]) -> Path:
        path = Path(home) / "state.db"
        conn = sqlite3.connect(path)
        try:
            conn.execute(
                """
                CREATE TABLE messages (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    session_id TEXT NOT NULL,
                    role TEXT NOT NULL,
                    content TEXT,
                    active INTEGER NOT NULL DEFAULT 1
                )
                """
            )
            conn.executemany(
                "INSERT INTO messages (session_id, role, content) VALUES (?, ?, ?)",
                rows,
            )
            conn.commit()
        finally:
            conn.close()
        return path

    def test_register_uses_hermes_supported_hook_api(self):
        module, _ = self.load_plugin(lambda request: (200, ""))

        class Context:
            def __init__(self):
                self.hooks = {}

            def register_hook(self, name, callback):
                self.hooks.setdefault(name, []).append(callback)

        ctx = Context()
        module.register(ctx)
        self.assertEqual(set(ctx.hooks), {"pre_llm_call", "on_session_end"})
        for callbacks in ctx.hooks.values():
            self.assertEqual(len(callbacks), 1)
            self.assertTrue(callable(callbacks[0]))

    def test_pre_llm_call_returns_context_payload_and_dedupes(self):
        _, plugin = self.load_plugin(lambda request: (200, "remember this"))
        self.assertEqual(
            plugin.pre_llm_call(session_id="session-1", user_message="hello"),
            {"context": "remember this"},
        )
        self.assertIsNone(plugin.pre_llm_call(session_id="session-1", user_message="again"))
        self.assertEqual(len(self.requests), 1)
        self.assertEqual(plugin._injected_sessions, {"session-1"})

    def test_slash_command_does_not_trigger_recall(self):
        _, plugin = self.load_plugin(lambda request: (200, "remember this"))
        self.assertIsNone(
            plugin.pre_llm_call(session_id="session-1", user_message="/new")
        )
        self.assertEqual(self.requests, [])

    def test_named_actor_authorizes_recall_and_extract_with_lazy_key(self):
        _, plugin = self.load_plugin(self.keyed_response, MEMVAULT_AGENT_ID=NAMED_AGENT)
        # Provisioned after import: key lookup must remain lazy.
        os.environ["MEMVAULT_API_KEY"] = FAKE_KEY
        self.assertEqual(
            plugin.pre_llm_call(session_id="session-1", user_message="hello"),
            {"context": "remember this"},
        )
        self.assertEqual(plugin.extract_session("remember this"), 1)
        self.assertEqual(
            [request["url"] for request in self.requests],
            ["/api/session?output=plain", "/api/extract"],
        )
        for request in self.requests:
            self.assertEqual(request["status"], 200)
            self.assertEqual(request["headers"]["x-memvault-agent-id"], NAMED_AGENT)
            self.assertEqual(request["headers"]["x-memvault-api-key"], FAKE_KEY)
            self.assertEqual(request["body"]["agent_id"], NAMED_AGENT)

    def test_default_actor_is_hermes_on_recall_and_extract_without_key(self):
        def response(request):
            if request["url"] == "/api/session?output=plain":
                return 200, "remember this"
            return self.extract_response()

        _, plugin = self.load_plugin(response)
        self.assertEqual(
            plugin.pre_llm_call(session_id="session-1", user_message="hello"),
            {"context": "remember this"},
        )
        self.assertEqual(plugin.extract_session("remember this"), 1)
        self.assertEqual(len(self.requests), 2)
        for request in self.requests:
            self.assertEqual(request["headers"]["x-memvault-agent-id"], "hermes")
            self.assertEqual(request["body"]["agent_id"], "hermes")
            self.assertNotIn("x-memvault-api-key", request["headers"])

    def test_wrong_key_401_does_not_mark_session_or_report_extraction_success(self):
        _, plugin = self.load_plugin(
            self.keyed_response,
            MEMVAULT_AGENT_ID=NAMED_AGENT,
            MEMVAULT_API_KEY="fake-wrong-api-key",
        )
        kwargs = {"session_id": "session-1", "user_message": "hello"}
        self.assertIsNone(plugin.pre_llm_call(**kwargs))
        self.assertIsNone(plugin.pre_llm_call(**kwargs))
        self.assertEqual(plugin._injected_sessions, set())
        self.assertIsNone(plugin.extract_session("remember this"))
        self.assertEqual([request["status"] for request in self.requests], [401, 401, 401])

        os.environ["MEMVAULT_API_KEY"] = FAKE_KEY
        self.assertEqual(plugin.pre_llm_call(**kwargs), {"context": "remember this"})
        self.assertIsNone(plugin.pre_llm_call(**kwargs), "successful recall is injected only once")
        self.assertEqual(plugin.extract_session("remember this"), 1)
        self.assertEqual([request["status"] for request in self.requests], [401, 401, 401, 200, 200])

    def test_valid_key_for_another_actor_is_rejected(self):
        _, plugin = self.load_plugin(
            self.keyed_response,
            MEMVAULT_AGENT_ID="hermes-other-contract-agent",
            MEMVAULT_API_KEY=FAKE_KEY,
        )
        self.assertIsNone(
            plugin.pre_llm_call(session_id="session-1", user_message="hello")
        )
        self.assertIsNone(plugin.extract_session("remember this"))
        self.assertEqual([request["status"] for request in self.requests], [401, 401])
        self.assertEqual(plugin._injected_sessions, set())

    def test_missing_key_returns_401_without_false_success(self):
        _, plugin = self.load_plugin(self.keyed_response, MEMVAULT_AGENT_ID=NAMED_AGENT)
        self.assertIsNone(
            plugin.pre_llm_call(session_id="session-1", user_message="hello")
        )
        self.assertIsNone(plugin.extract_session("remember this"))
        self.assertEqual([request["status"] for request in self.requests], [401, 401])
        self.assertEqual(plugin._injected_sessions, set())

    def test_empty_success_still_marks_recall_as_injected(self):
        _, plugin = self.load_plugin(lambda request: (200, ""))
        kwargs = {"session_id": "session-1", "user_message": "hello"}
        self.assertIsNone(plugin.pre_llm_call(**kwargs))
        self.assertIsNone(plugin.pre_llm_call(**kwargs))
        self.assertEqual(len(self.requests), 1)
        self.assertEqual(plugin._injected_sessions, {"session-1"})

    def test_transport_failure_remains_best_effort_and_retryable(self):
        def offline(request):
            raise urllib.error.URLError("offline")

        _, plugin = self.load_plugin(offline)
        kwargs = {"session_id": "session-1", "user_message": "hello"}
        self.assertIsNone(plugin.pre_llm_call(**kwargs))
        self.assertIsNone(plugin.extract_session("remember this"))
        self.assertEqual(plugin._injected_sessions, set())

    def test_on_session_end_extracts_new_state_db_messages_once(self):
        home = self.enterContext(tempfile.TemporaryDirectory())
        self.make_state_db(home, [
            ("session-1", "user", "I prefer Rust"),
            ("session-1", "assistant", "Noted"),
        ])
        _, plugin = self.load_plugin(
            lambda request: self.extract_response(),
            MEMVAULT_HERMES_HOME=home,
        )

        self.assertEqual(plugin.on_session_end(session_id="session-1", completed=True), 1)
        self.assertEqual(len(self.requests), 1)
        self.assertEqual(self.requests[0]["url"], "/api/extract")
        transcript = self.requests[0]["body"]["text"]
        self.assertIn("User: I prefer Rust", transcript)
        self.assertIn("Assistant: Noted", transcript)

        # No new rows: the cursor prevents a duplicate extraction.
        self.assertIsNone(plugin.on_session_end(session_id="session-1", completed=True))
        self.assertEqual(len(self.requests), 1)

    def test_on_session_end_only_extracts_rows_after_the_cursor(self):
        home = self.enterContext(tempfile.TemporaryDirectory())
        db = self.make_state_db(home, [
            ("session-1", "user", "old user turn"),
            ("session-1", "assistant", "old answer"),
        ])
        _, plugin = self.load_plugin(
            lambda request: self.extract_response(),
            MEMVAULT_HERMES_HOME=home,
        )
        plugin._extract_cursors["session-1"] = 2

        conn = sqlite3.connect(db)
        try:
            conn.execute(
                "INSERT INTO messages (session_id, role, content) VALUES (?, ?, ?)",
                ("session-1", "user", "new user turn"),
            )
            conn.execute(
                "INSERT INTO messages (session_id, role, content) VALUES (?, ?, ?)",
                ("session-1", "assistant", "new answer"),
            )
            conn.commit()
        finally:
            conn.close()

        self.assertEqual(plugin.on_session_end(session_id="session-1"), 1)
        transcript = self.requests[0]["body"]["text"]
        self.assertIn("new user turn", transcript)
        self.assertIn("new answer", transcript)
        self.assertNotIn("old user turn", transcript)

    def test_on_session_end_skips_when_extraction_disabled(self):
        home = self.enterContext(tempfile.TemporaryDirectory())
        self.make_state_db(home, [("session-1", "user", "hello")])
        _, plugin = self.load_plugin(
            lambda request: self.extract_response(),
            MEMVAULT_HERMES_HOME=home,
            MEMVAULT_HOOK_EXTRACT="0",
        )
        self.assertIsNone(plugin.on_session_end(session_id="session-1"))
        self.assertEqual(self.requests, [])

    def test_on_session_end_retries_after_extract_failure(self):
        home = self.enterContext(tempfile.TemporaryDirectory())
        self.make_state_db(home, [("session-1", "user", "remember this")])
        calls = {"count": 0}

        def flaky(request):
            calls["count"] += 1
            if calls["count"] == 1:
                return 500, "temporary failure"
            return self.extract_response()

        _, plugin = self.load_plugin(flaky, MEMVAULT_HERMES_HOME=home)
        self.assertIsNone(plugin.on_session_end(session_id="session-1"))
        self.assertEqual(plugin.on_session_end(session_id="session-1"), 1)
        self.assertEqual(len(self.requests), 2)
        self.assertEqual(self.requests[0]["body"]["text"], self.requests[1]["body"]["text"])

    def test_on_session_end_flattens_multimodal_message_content(self):
        home = self.enterContext(tempfile.TemporaryDirectory())
        self.make_state_db(home, [
            ("session-1", "user", json.dumps([
                {"type": "text", "text": "look at this"},
                {"type": "image_url", "image_url": {"url": "file:///tmp/x.png"}},
            ])),
        ])
        _, plugin = self.load_plugin(
            lambda request: self.extract_response(),
            MEMVAULT_HERMES_HOME=home,
        )
        self.assertEqual(plugin.on_session_end(session_id="session-1"), 1)
        transcript = self.requests[0]["body"]["text"]
        self.assertIn("look at this", transcript)
        self.assertIn("[image]", transcript)

    def test_on_session_end_without_state_db_is_a_noop(self):
        home = self.enterContext(tempfile.TemporaryDirectory())
        _, plugin = self.load_plugin(
            lambda request: self.extract_response(),
            MEMVAULT_HERMES_HOME=home,
        )
        self.assertIsNone(plugin.on_session_end(session_id="session-1"))
        self.assertEqual(self.requests, [])


if __name__ == "__main__":
    unittest.main()
