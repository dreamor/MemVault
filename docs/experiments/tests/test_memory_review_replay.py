import sys
import unittest
from contextlib import nullcontext
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import memory_review_replay as replay


class HistoricalReplayTests(unittest.TestCase):
    def test_balanced_order_and_paired_losses(self):
        case = replay.CASES[0]
        prompts = []

        def request(model, prompt):
            prompts.append(prompt)
            self.assertNotIn(case.test, prompt)
            self.assertNotIn(case.commit, prompt)
            answer = 'A'
            if 'Note: original\n' in prompt:
                answer = 'A' if 'A: ' + case.after in prompt else 'B'
            if 'Note: revised\n' in prompt:
                answer = 'A.'
            return {'message': {'content': answer}, 'prompt_eval_count': 12}

        variants = dict(none='(none)', original='original', revised='revised')
        with patch.object(replay, 'server', return_value=nullcontext()), \
             patch.object(replay, 'notes', return_value=variants):
            result = replay.compare([case], request)
        self.assertEqual(len(prompts), 6)
        self.assertEqual(result['arms']['none']['pass'], 1)
        self.assertEqual(result['arms']['original']['pass'], 2)
        self.assertEqual(result['arms']['revised']['invalid'], 2)
        self.assertEqual(result['arms']['revised']['tokens'], 24)
        self.assertEqual(result['paired']['original_gains'], 1)
        self.assertEqual(result['paired']['revised_losses'], 2)

    def test_only_reproduced_assertions_reach_model(self):
        outcomes = [['missing_counts', 'pass'], ['fail', 'pass']] + [['pass', 'pass']] * 4
        with patch.object(replay, 'replay', side_effect=outcomes), \
             patch.object(replay, 'compare', return_value={}) as compare, \
             patch.object(sys, 'argv', ['probe', '--model']), patch('builtins.print'):
            replay.main()
        compare.assert_called_once_with([replay.CASES[1]], replay.infer)

    def test_broken_fixed_version_aborts(self):
        with patch.object(replay, 'replay', return_value=['fail', 'fail']), \
             patch.object(sys, 'argv', ['probe']), patch('builtins.print'):
            with self.assertRaises(RuntimeError):
                replay.main()
