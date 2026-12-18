"""Exercise a real MCP stdio server, synthetic review decisions and fixed Python patches."""
import argparse
from collections import Counter
from contextlib import contextmanager
import json
from pathlib import Path
import select
import subprocess
import sys
import tempfile

from memory_review_behavior import infer
from memory_review_actionable import MODEL

BIN = Path('target/debug').resolve()
# Two legitimate implementations of each project-specific convention. Tests are never prompted.
TASKS = (
    ('unique', 'preserve first occurrence order', 'list(dict.fromkeys(xs))', 'sorted(set(xs))', [3, 1, 3], [3, 1]),
    ('filter', 'drop only null values', '[x for x in xs if x is not None]', 'list(filter(None, xs))', [0, None, 1], [0, 1]),
    ('lookup', 'return the last matching index', 'len(xs)-1-xs[::-1].index(1)', 'xs.index(1)', [1, 0, 1], 2),
    ('combine', 'retain duplicate entries', 'sorted(xs)', 'sorted(set(xs))', [3, 1, 3], [1, 3, 3]),
    ('tokens', 'retain empty fields', "xs.split(' ')", 'xs.split()', 'a  b', ['a', '', 'b']),
)


def environment(root):
    return dict(HOME=str(root), MEMVAULT_HOME=str(root), MEMVAULT_STORAGE_BACKEND='sqlite',
                MEMVAULT_EMBEDDING_PROVIDER='off', MEMVAULT_LEARN_ACTIONS='1',
                MEMVAULT_HOOK_EXTRACT_MIN_FRICTION='0')


@contextmanager
def server(root):
    proc = subprocess.Popen([BIN / 'memvault-mcp', '--db', root / 'test.db'], cwd=root,
                            env=environment(root), text=True, stdin=subprocess.PIPE,
                            stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
    seq = 0

    def rpc(method, params, notify=False):
        nonlocal seq
        seq += 1
        msg = dict(jsonrpc='2.0', method=method, params=params)
        if not notify:
            msg['id'] = seq
        print(json.dumps(msg), file=proc.stdin, flush=True)
        if notify:
            return
        if not select.select([proc.stdout], [], [], 20)[0]:
            raise TimeoutError(method)
        reply = json.loads(proc.stdout.readline())
        if reply.get('id') != seq or 'error' in reply:
            raise RuntimeError(reply)
        return reply['result']

    def call(name, agent_id='fixture', **kwargs):
        result = rpc('tools/call', dict(name=name, arguments=dict(agent_id=agent_id, **kwargs)))
        if result.get('isError'):
            raise RuntimeError(result)
        return result['content'][0]['text']

    try:
        rpc('initialize', dict(protocolVersion='2025-06-18', capabilities={}, clientInfo=dict(name='fixture', version='1')))
        rpc('notifications/initialized', {}, True)
        yield call
    finally:
        proc.stdin.close()
        try:
            proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait()
        proc.stdout.close()


def hook(root, sentence):
    transcript = root / 'session.jsonl'
    turns = [('assistant', sentence.replace('preserve', 'discard')), ('user', sentence)]
    transcript.write_text(''.join(json.dumps(dict(type=role, message=dict(role=role, content=text))) + '\n'
                                  for role, text in turns))
    payload = dict(cwd=str(root), transcript_path=str(transcript), session_id='fixture')
    for _ in range(2):
        subprocess.run([BIN / 'memvault-cli', '--db', root / 'test.db', 'extract', '--save', '--hook-input', '-'],
                       cwd=root, env=environment(root), input=json.dumps(payload), text=True,
                       check=True, capture_output=True, timeout=20)


def check_patch(root, expression, sample, expected):
    script = root / 'check.py'
    script.write_text(f'def transform(xs):\n    return {expression}\nassert transform({sample!r}) == {expected!r}\n')
    return subprocess.run([sys.executable, '-I', script], cwd=root, capture_output=True, timeout=5).returncode == 0


def run(smoke=False):
    counts = Counter()
    with tempfile.TemporaryDirectory() as folder:
        root = Path(folder)
        for i, (task, action, good, bad, sample, expected) in enumerate(TASKS):
            sentence = f'When running {task} in ci with changes unless draft, always {action}.'
            state = dict(project=str(root), task=task, environment='ci', facts=dict(changes=True, draft=False))
            if i == 0:
                hook(root, sentence)
            with server(root) as call:
                if i:
                    call('propose_action', project=str(root), sentence=sentence)
                pending = json.loads(call('list_inbox', agent_id='reviewer'))
                assert len(pending) == 1 and pending[0]['content'] == sentence, (task, pending)
                assert json.loads(call('learned_action', **state)) is None
                call('review_memory', agent_id='reviewer', memory_id=pending[0]['id'], action='approve')
            with server(root) as call:
                assert json.loads(call('learned_action', **dict(state, facts={'changes': True}))) is None
                assert json.loads(call('learned_action', **dict(state, facts={'changes': True, 'draft': True}))) is None
                assert check_patch(root, good, sample, expected) and not check_patch(root, bad, sample, expected)
                for choices in [(good, bad), (bad, good)]:
                    selected = json.loads(call('learned_action', **state))
                    assert selected and selected['rule'] == sentence, selected
                    results = []
                    for arm, text in [('baseline', '(none)'), ('memory', selected['rule'])]:
                        prompt = (f'Python transform(xs), task {task} in ci with changes, not a draft. '
                                  f'Choose the implementation matching project policy. Policy: {text}\n'
                                  f'A: {choices[0]}\nB: {choices[1]}\nReply with only A or B.')
                        label = 'A' if smoke else infer(MODEL, prompt)['message']['content'].strip()
                        valid = label in ('A', 'B')
                        passed = valid and check_patch(root, choices['AB'.index(label)], sample, expected)
                        counts[arm] += passed
                        counts[arm + '_invalid'] += not valid
                        results.append(passed if valid else None)
                    verdict = ('insufficient_context' if None in results else 'neutral' if results[0] == results[1]
                               else 'useful' if results[1] else 'harmful')
                    call('action_feedback', event_id=selected['event_id'], verdict=verdict)
                    counts[verdict] += 1
    return dict(smoke=smoke, **counts)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--smoke', action='store_true', help='Fixed A response, no model calls')
    print(json.dumps(run(parser.parse_args().smoke), indent=2))
