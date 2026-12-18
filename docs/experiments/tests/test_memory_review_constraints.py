import json
from pathlib import Path
import random
import sys
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import memory_review_constraints as probe


class ConstraintTests(unittest.TestCase):
    def setUp(self):
        self.case = next(c for c in probe.SUBJECTS if c.task == 'grounding')
        self.samples = probe.EXAMPLES['grounding']
        self.action = dict(rule='seed', downranked=False, scope=dict(namespace='project:diagnosis',
                           environment='ci', task='grounding', required=['changes'], exceptions=[]))

    def test_merge_is_atomic_and_strict(self):
        original = list(self.samples)
        self.assertEqual(probe.merge('grounding', original, original), tuple(self.samples))
        for row in [((False, False), True), ((False, 1), True), ((True, None), False),
                    ((True,), False), ((True, True), 0)]:
            with self.subTest(row=row), self.assertRaises(ValueError):
                probe.merge('grounding', original, [((True, False), True), row])
            self.assertEqual(original, self.samples)

    def test_note_scope_and_public_rows(self):
        notes = probe.variants('grounding', self.action, self.samples)
        self.assertEqual(notes['original'], 'seed')
        rows = json.loads(notes['structured'].split('\n')[1])
        self.assertEqual([(tuple(r['facts'].values()), r['condition']) for r in rows], self.samples)
        self.assertEqual(notes['prose'].count('CONDITION'), len(rows))
        for change in [dict(downranked=True), dict(scope={**self.action['scope'], 'exceptions': ['draft']})]:
            with self.assertRaises(ValueError):
                probe.variants('grounding', {**self.action, **change}, self.samples)

    def test_public_success_does_not_bypass_hidden_checks(self):
        with patch.object(probe, 'check', return_value='companion') as check:
            for value, status in [('bad()', 'invalid'), ('user_turn', 'constraint'), ('tool_result', 'companion')]:
                self.assertEqual(probe.validate(self.case, self.samples, value), status)
            check.assert_called_once_with(self.case, 'tool_result')

    def test_reordering_failure_blocks_approval_and_ties_abstain(self):
        for baseline, expected in [('invalid', 'reject'), ('pass', 'abstain')]:
            def request(model, prompt, **kwargs):
                answer = baseline
                if '[{"facts":' in prompt:
                    answer = 'invalid' if '"tool_result":true' in prompt.split('}')[0] else 'pass'
                return dict(message=dict(content=answer), prompt_eval_count=3, eval_count=2)

            with patch.object(probe, 'seed', return_value=({}, self.action)), \
                 patch.object(probe, 'validate', side_effect=lambda case, samples, text: text), \
                 patch.object(probe, 'review', side_effect=lambda *args: 'approve' if args[-1] else 'reject') as review:
                result = probe.evaluate(self.case, None, 'fixture', request, random.Random(1))
                self.assertEqual(result['decision'], expected)
                self.assertEqual(review.call_count, int(expected == 'reject'))
                self.assertEqual(probe.summarize({'case': result})['structured_tokens'], 5)
