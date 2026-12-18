import sys
import unittest
from collections import Counter
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import memory_review_actionable as probe


class ActionableTests(unittest.TestCase):
    def test_balanced_matched_trials(self):
        labels = Counter()
        for group, options, target, prompts in probe.trials():
            labels[group, options.index(target)] += 1
            self.assertEqual(len(prompts), 5)
            self.assertEqual(len({p.split('Notes:')[0] for p in prompts.values()}), 1)
            self.assertEqual(len({p.split('\nA:')[1] for p in prompts.values()}), 1)
            self.assertIn('Notes: (none)', prompts['none'])
            if group == 'correction':
                for arm, prompt in prompts.items():
                    if arm != 'none':
                        rule, retired = prompt.split('Previous setting ')
                        self.assertIn(target, rule)
                        self.assertNotIn(target, retired.split(' is retired')[0])
        self.assertEqual(len(labels), 18)
        self.assertEqual(set(labels.values()), {5})

    def test_invalid_output_is_not_overapplication(self):
        def fake(model, prompt):
            letter = 'A' if 'Notes: (none)' in prompt else 'A.'
            return {'message': {'content': letter}, 'prompt_eval_count': 3}
        rows = probe.evaluate(fake)
        self.assertEqual(rows['prose']['format'], 90)
        self.assertEqual(rows['prose']['overapply'], 0)
        self.assertEqual(rows['none']['gain'], 30)
        self.assertEqual(rows['none']['semantic'], 60)
        self.assertEqual(rows['none']['overapply'], 40)
        self.assertEqual(rows['none']['tokens'], 270)
