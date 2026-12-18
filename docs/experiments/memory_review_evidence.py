"""Run passing, failing and skipped unittest fixtures against temporary CLI/MCP storage."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

from memory_review_coding import BIN, environment, server


class Fixture(unittest.TestCase):
    def test_pass(self):
        self.assertEqual(1 + 1, 2)

    def test_fail(self):
        self.fail('synthetic failure')

    @unittest.skip('synthetic skip')
    def test_skip(self):
        pass


def worker(method):
    result = unittest.TestResult()
    Fixture(method).run(result)
    failed = len(result.failures) + len(result.errors)
    print(json.dumps(dict(passed=result.testsRun - len(result.skipped) - failed, failed=failed)))
    return int(not result.wasSuccessful())


def sample(root, method):
    child = subprocess.run([sys.executable, '-B', str(Path(__file__).resolve()), method],
                           cwd=root, env=environment(root), text=True, capture_output=True, timeout=20)
    if child.returncode not in (0, 1):
        raise RuntimeError('fixture process did not complete')
    return dict(kind='unit', exit_code=child.returncode, **json.loads(child.stdout))


def run():
    with tempfile.TemporaryDirectory() as folder, server(Path(folder)) as call:
        root = Path(folder)
        state = dict(project='probe', task='edit', environment='local', facts=dict(changes=True, same_context=True))
        call('propose_action', project='probe', sentence='Next time after editing this, run unit tests.')
        draft, = json.loads(call('list_inbox'))
        call('review_memory', agent_id='reviewer', action='approve', memory_id=draft['id'])
        first = json.loads(call('learned_action', **state))
        assert first['evidence_kind'] == 'unit'
        skipped = json.loads(call('action_evidence', event_id=first['event_id'], **sample(root, 'test_skip')))
        assert skipped['check'] == 'unknown' and not skipped['recorded']
        result = subprocess.run([BIN / 'memvault-cli', '--db', root / 'test.db', 'action-evidence',
                                 '--agent-id', 'fixture', '--event-id', first['event_id'], '--report', '-'],
                                input=json.dumps(sample(root, 'test_pass')), cwd=root, env=environment(root),
                                capture_output=True, check=True, text=True, timeout=20)
        assert json.loads(result.stdout)['check'] == 'passed'
        second = json.loads(call('learned_action', **state))
        assert second['stats']['reports'] == 0
        failed = json.loads(call('action_evidence', event_id=second['event_id'], **sample(root, 'test_fail')))
        assert failed['check'] == 'failed' and failed['recorded']
        feedback = json.loads(call('action_feedback', event_id=second['event_id'], verdict='neutral'))
        assert feedback['check'] == 'failed'
        stats = json.loads(call('learned_action', **state))['stats']
        assert stats['reports'] == 1 and stats['harmful'] == stats['useful'] == 0
        assert stats['evidence_30d'] == dict(deliveries=2, verified=2, failed=1, coverage=1, pass_rate=0.5)
        print(json.dumps(stats, indent=2))


if __name__ == '__main__':
    if len(sys.argv) == 2:
        raise SystemExit(worker(sys.argv[1]))
    run()
