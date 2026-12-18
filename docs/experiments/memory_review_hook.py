"""Replay tool envelopes through the plugin with real MCP, CLI and a Cargo test target."""
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import tempfile

from memory_review_coding import BIN, environment, server

ROOT = Path(__file__).resolve().parents[2]
HOOK = ROOT / 'plugins/memvault/hooks/action-hook.sh'


def run():
    with tempfile.TemporaryDirectory() as folder, server(Path(folder)) as call:
        root = Path(folder)
        db = root / 'test.db'
        env = dict(environment(root), MEMVAULT_BIN=str(BIN / 'memvault-cli'), MEMVAULT_DB=str(db),
                   MEMVAULT_AGENT_ID='fixture', PATH=os.environ['PATH'])
        state = dict(project=str(ROOT), environment='local', task='edit', facts=dict(changes=True, same_context=True))
        call('propose_action', project=str(ROOT), sentence='Next time after editing this, run integration tests.')
        draft, = json.loads(call('list_inbox'))
        call('review_memory', agent_id='reviewer', action='approve', memory_id=draft['id'])

        def hook(tool, request, response, session='fixture-session', cwd=str(ROOT), enabled=True, failed=False):
            payload = dict(session_id=session, cwd=cwd, tool_name=tool, tool_input=request,
                           tool_use_id='test-id', tool_response=response,
                           hook_event_name='PostToolUseFailure' if failed else 'PostToolUse')
            result = subprocess.run(['sh', HOOK], cwd=root, input=json.dumps(payload), text=True, capture_output=True,
                                    env=dict(env, MEMVAULT_HOOK_ACTION_EVIDENCE=str(int(enabled))), check=True, timeout=10)
            assert not result.stdout and not result.stderr

        def select():
            action = json.loads(call('learned_action', **state))
            hook('mcp__memvault__learned_action', dict(state, agent_id='fixture'),
                 {'content': [{'type': 'text', 'text': json.dumps(action)}]})
            return action

        def stored(action):
            with sqlite3.connect(db) as conn:
                return conn.execute('SELECT action_result FROM compliance_events WHERE id=?',
                                    (action['event_id'],)).fetchone()[0]

        args = ['cargo', 'test', '--locked', '--offline', '-p', 'memvault-core', '--test', 'learned_action']
        first = select()
        report = subprocess.run(args, cwd=ROOT, env=dict(os.environ,
                                MEMVAULT_EVENT_ID=first['event_id'], CARGO_TERM_COLOR='never'),
                                stdout=subprocess.PIPE, text=True, check=True, timeout=180)
        response = dict(exit_code=report.returncode, stdout=report.stdout)

        def request(action):
            return dict(command='MEMVAULT_EVENT_ID=' + action['event_id'] + ' ' + ' '.join(args))

        for overrides in [dict(enabled=False), dict(session='other'), dict(cwd='/other')]:
            hook('Bash', request(first), response, **overrides)
        hook('Bash', request(first), dict(stdout=report.stdout))
        assert stored(first) is None
        hook('Bash', request(first), response)
        assert stored(first) == 'passed'
        failure = dict(exit_code=101, stdout='running 1 test\ntest fixture::repeated ... FAILED\n\n'
                       'test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s')
        hook('Bash', request(first), failure, failed=True)
        assert stored(first) == 'passed'
        for _ in range(2):
            action = select()
            assert not action['review_signals']
            hook('Bash', request(action), failure, failed=True)
            assert stored(action) == 'failed'
        result = select()
        assert result['review_signals'] == ['review_repeated_test_failure']
        assert result['stats']['reports'] == 0 and not result['downranked']
        assert not json.loads(call('list_inbox'))
        print(json.dumps(dict(signals=result['review_signals'], evidence=result['stats']['evidence_30d'])))


if __name__ == '__main__':
    run()
