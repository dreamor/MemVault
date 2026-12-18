import sys
import unittest
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import memory_review_diagnosis as probe
from memory_review_repair import REFERENCE


class DiagnosisTests(unittest.TestCase):
    def test_public_examples_leave_unseen_rows(self):
        for task, examples in probe.EXAMPLES.items():
            self.assertEqual(len(examples), len(dict(examples)))
            self.assertLess(len(examples), 2 ** len(probe.FEATURES[task]))
            self.assertEqual(probe.errors(task, REFERENCE[task]), [])

    def test_only_observed_counterexamples(self):
        task = 'grounding'
        self.assertEqual(probe.diagnose(task, probe.errors(task, 'call()')), ('format', None))
        self.assertEqual(probe.diagnose(task, probe.errors(task, 'tool_result')), ('unexplained', None))
        before = probe.errors(task, 'user_turn')
        cause, hint = probe.diagnose(task, before)
        self.assertEqual(cause, 'missed_positive')
        self.assertIn('user_turn=False, tool_result=True', hint)
        self.assertEqual(probe.progress(task, before, 'not user_turn'), dict(corrected=True, introduced=1))
        self.assertIsNone(probe.progress(task, before, 'bad()'))
        self.assertEqual(probe.diagnose(task, probe.errors(task, 'not user_turn'))[0], 'false_positive')

    def simulate(self, expressions, statuses):
        case = next(c for c in probe.SUBJECTS if c.task == 'grounding')
        prompts = []
        answers = iter(expressions)

        def request(model, prompt, **kwargs):
            prompts.append(prompt)
            self.assertNotIn(case.test, prompt)
            self.assertNotIn(case.commit, prompt)
            return dict(message=dict(content=next(answers)), prompt_eval_count=8, eval_count=2)

        with patch.object(probe, 'seed', return_value=({}, {'rule': 'seed'})), \
             patch.object(probe, 'check', side_effect=statuses), \
             patch.object(probe, 'review', side_effect=lambda *args: 'approve' if args[-1] else 'reject') as review:
            result = probe.run_case(case, None, request)
            self.assertEqual(review.call_count, int('targeted' in result['outcomes']))
        return result, prompts

    def test_fresh_failure_vetoes_successful_retry(self):
        result, prompts = self.simulate(['user_turn', 'user_turn', REFERENCE['grounding'], 'tool_result'],
                                        ['companion', 'companion', 'pass', 'companion'])
        self.assertEqual(result['decision'], 'reject')
        self.assertNotIn('Check this case', prompts[1])
        self.assertIn('Check this case', prompts[2])
        self.assertNotIn('Previous attempt', prompts[3])
        self.assertEqual(probe.summarize({'case': result})['gains'], 1)

    def test_no_edit_on_success_invalid_or_private_only_failure(self):
        for expressions, statuses in [(['user_turn or tool_result'], ['pass']),
                                      (['bad()', 'user_turn'], ['invalid', 'companion']),
                                      (['tool_result', 'user_turn'], ['companion', 'companion'])]:
            result, prompts = self.simulate(expressions, statuses)
            self.assertEqual(result['decision'], 'abstain')
            self.assertNotIn('bad()', prompts[-1])
            self.assertNotIn('companion', prompts[-1])
            self.assertNotIn('paired', probe.summarize({'case': result}))
