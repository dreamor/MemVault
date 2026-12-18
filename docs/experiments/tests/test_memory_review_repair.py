import sys
import unittest
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import memory_review_repair as repair


class RepairTests(unittest.TestCase):
    def test_only_boolean_language(self):
        for text in ('', 'True', 'user_turn or f()', 'user_turn.a', 'other', 'user_turn[0]',
                     'user_turn # comment', '1 == 1', 'not ' * 60 + 'user_turn', '"x"'):
            with self.subTest(text=text), self.assertRaises((SyntaxError, ValueError)):
                repair.table('grounding', text)
        self.assertEqual(repair.table('grounding', 'not (not user_turn and not tool_result)'),
                         ((False, True), (True, False), (True, True)))

    def test_retries_are_bounded_and_blind(self):
        case = next(c for c in repair.SUBJECTS if c.task == 'grounding')
        prompts = []

        def request(model, prompt, **options):
            prompts.append(prompt)
            for hidden in (case.test, case.after, case.commit, repair.REFERENCE[case.task]):
                self.assertNotIn(hidden, prompt)
            return dict(message=dict(content='user_turn'), prompt_eval_count=10, eval_count=2)

        with patch.object(repair, 'check', return_value='companion'):
            self.assertEqual(repair.attempt(case, '(none)', request, recall=True),
                             (['companion', 'companion'], 24))
        self.assertEqual(len(prompts), 2)
        self.assertIn('previous expression: user_turn', prompts[-1])
        with patch.object(repair, 'check', side_effect=['invalid', 'pass']):
            self.assertEqual(repair.attempt(case, '(none)', request, recall=True)[0], ['invalid', 'pass'])
        self.assertNotIn('previous expression', prompts[-1])
        with patch.object(repair, 'check', return_value='pass'):
            self.assertEqual(repair.attempt(case, '(none)', request), (['pass'], 12))

    def test_anchor_drift_fails_closed(self):
        with self.assertRaises(RuntimeError):
            repair.patch('scope', '', ())

    def test_scoring_distinguishes_incomplete_repairs(self):
        case = next(c for c in repair.SUBJECTS if c.task == 'grounding')
        import subprocess
        for rev in (case.commit, case.commit + '^'):
            if subprocess.run(['git', 'cat-file', '-e', rev], cwd=Path(__file__).resolve().parents[3],
                              stderr=subprocess.DEVNULL).returncode:
                self.skipTest('pinned history unavailable')
        for text, expected in [('True', 'invalid'), ('not user_turn', 'regression'),
                               ('user_turn', 'companion'), ('user_turn or tool_result', 'pass'),
                               ('(user_turn or tool_result) and not (user_turn and tool_result)', 'boundary')]:
            with self.subTest(text=text):
                self.assertEqual(repair.check(case, text), expected)
