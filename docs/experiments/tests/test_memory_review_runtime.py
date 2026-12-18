"""Synthetic, offline tests for isolated replay and independent scoring."""
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import memory_review_runtime as runtime


SCOPE = dict(namespace='dev', project='demo', environment='local')


def candidate(cid, **changes):
    row = dict(candidate_id=cid, arm='b', session_id='s', action='add', scope=SCOPE,
               content='Use pnpm for all local installs', grounded=True, memory_type='fact')
    return {**row, **changes}


def run(rows, sources=(), **session):
    return runtime.replay(rows, {'s': {**SCOPE, **session}, 't': SCOPE}, sources)


class RuntimeTest(unittest.TestCase):
    def test_no_imported_cross_arm_or_session_knowledge(self):
        rows = [candidate('a', arm='a1'), candidate('t', session_id='t'),
                candidate('b', semantic_duplicate=True, duplicate_of='a',
                          source_audit={'status': 'known'}, audit_clear_for_inbox=False)]
        self.assertEqual(run(rows)[-1], run([candidate('b')])[0])

    def test_only_previous_survivor_is_a_target(self):
        rows = [candidate('bad', grounded=False), candidate('first'), candidate('second'), candidate('third')]
        decisions = run(rows)
        self.assertEqual([d['target_id'] for d in decisions], [None, None, 'first', 'first'])
        self.assertEqual([d['decision'] for d in decisions], ['review'] * 2 + ['suppress'] * 2)

    def test_snapshot_pools(self):
        for key in ('existing_memories', 'pending_memories'):
            memory = dict(id='m', scope=SCOPE, content=candidate('1')['content'], memory_type='fact')
            result = run([candidate('c')], **{key: [memory]})[0]
            self.assertEqual((result['decision'], result['target_id']), ('suppress', 'm'))

    def test_protect_scope_relations_and_instruction(self):
        for change in [dict(scope={}), dict(scope={**SCOPE, 'environment': 'prod'}),
                       dict(memory_type='procedure'), dict(instruction='only on Tuesdays'),
                       dict(proposes_supersede_of='old'), dict(action='update'),
                       dict(content='Do not use pnpm for all local installs'),
                       *[dict(relation_to_existing={'type': t}) for t in
                         ('correction', 'contradiction', 'scope_variant', 'complement')]]:
            with self.subTest(change=change):
                self.assertEqual(run([candidate('1'), candidate('2', **change)])[1]['decision'], 'review')

    def test_source_match_is_advisory(self):
        row = candidate('c')
        source = dict(source_id='doc', project='demo', text=row['content'])
        result = run([row], [source])[0]
        self.assertEqual((result['reason'], result['decision']), ('source_match', 'review'))
        self.assertEqual(run([row], [dict(source, project='other')])[0]['reason'], 'new')

    def test_metrics_do_not_reward_a_false_suppression(self):
        rows = [candidate('1'), candidate('2')]
        labels = {r['candidate_id']: dict(valuable=True, grounded=True, supported=True,
                  scope_correct=True, duplicate=False, source_known=False, overgeneralized=False,
                  relation='correction') for r in rows}
        result = runtime.metrics(rows, run(rows), labels)
        self.assertEqual(result['retention'], 0.5)
        self.assertEqual(result['lost_corrections'], 1)
        self.assertEqual(result['suppression_precision'], 0)
        self.assertIsNone(runtime.metrics(rows[:1], run(rows[:1]), labels)['suppression_precision'])
        labels['1']['supported'] = None
        with self.assertRaises(ValueError):
            runtime.metrics(rows, run(rows), labels)

    def test_reject_duplicate_ids(self):
        with self.assertRaises(ValueError):
            run([candidate('x'), candidate('x')])
