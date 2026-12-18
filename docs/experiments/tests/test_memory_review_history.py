"""Pre-session reconstruction uses synthetic versions only."""
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import memory_review_snapshot as history


OLD = '2026-01-01T00:00:00Z'
START = history.instant('2026-01-02T00:00:00Z')
LATE = history.instant('2026-01-03T00:00:00Z')
SESSION = dict(session_id='s', namespace='app')
ROW = dict(id='m', content='old', created_at=OLD, updated_at=OLD, namespace='app',
           visibility='scoped', human_reviewed=False)


def project(chain, at=START, allow=False):
    return history.snapshot({'m': chain}, SESSION, at, history.instant(OLD), allow)


class HistoryTest(unittest.TestCase):
    def test_boundary_edit_and_later_delete(self):
        edited = dict(ROW, content='edited', human_reviewed=True, updated_at=START.isoformat())
        chain = [(START, ROW), (LATE, edited)]
        self.assertEqual(project(chain), [ROW])
        self.assertEqual(project(chain, LATE), [edited])
        self.assertEqual(project(chain, history.instant('2026-01-04T00:00:00Z')), [])

    def test_missing_is_not_empty(self):
        self.assertIsNone(project([], None))
        self.assertIsNone(project([], history.instant(OLD)))
        self.assertEqual(project([]), [])
        with self.assertRaises(ValueError):
            history.instant('2026-01-02T00:00:00')

    def test_visibility_and_time_guards(self):
        for change in [dict(namespace='other'), dict(namespace='global'), dict(visibility='private'),
                       dict(source_session_id='s'), dict(superseded_by='other'), dict(archived_at=OLD),
                       dict(created_at=START.isoformat()), dict(updated_at=LATE.isoformat()),
                       dict(expires_at=START.isoformat())]:
            with self.subTest(change=change):
                self.assertEqual(project([(None, dict(ROW, **change))]), [])
        item = dict(ROW, namespace='global')
        self.assertEqual(project([(None, item)], allow=True), [item])

    def test_high_similarity_does_not_override_negation(self):
        positive = '合并前必须等待 CI 全部通过'
        negative = '合并前不必等待 CI 全部通过'
        hits, _ = history.nearest(dict(content=positive), [dict(ROW, content=negative)],
                                  {positive: [1, 0], negative: [0.93, 0.36756]})
        self.assertEqual(hits[0]['hint'], 'check_conflict')

    def test_hints_are_not_decisions_or_bodies(self):
        vectors = {'new': [1, 0], 'old': [1, 0], 'other': [0, 1]}
        candidate = dict(content='new', relation_to_existing={'type': 'correction'})
        result, best = history.nearest(candidate, [ROW, dict(ROW, id='z', content='other')], vectors)
        self.assertEqual(best, 1)
        self.assertEqual(history.nearest(candidate, [dict(ROW, content='other')], vectors), ([], 0))
        self.assertEqual(result, [dict(target_id='m', similarity=1, hint='check_update', pool='inbox')])
