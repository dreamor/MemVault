"""Paired verification probe. Only fixed expressions run; a retry sees only failure."""
from collections import Counter
import json
from pathlib import Path
import tempfile

from memory_review_coding import MODEL, TASKS, check_patch, hook, infer, server

# Extra alternatives make failure informative without revealing the answer.
EXTRA = {
    'unique': ('list(xs)', [2, 1, 2, 0], [2, 1, 0]),
    'filter': ('[x for x in xs if x != 0]', [None, False, 2], [False, 2]),
    'lookup': ('xs.index(1) + 1', [1, 2, 3, 1], 3),
    'combine': ('list(xs)', [4, 2, 4], [2, 4, 4]),
    'tokens': ("xs.split(' ', 1)", 'z   q', ['z', '', '', 'q']),
}


def lifecycle():
    with tempfile.TemporaryDirectory() as folder:
        root = Path(folder)
        hook(root, '又犯这个错误了，以后改完这里记得跑集成测试')
        state = dict(project=folder, environment='local', task='edit', facts=dict(changes=True))
        with server(root) as call:
            pending = json.loads(call('list_inbox'))
            assert len(pending) == 1
            original = pending[0]['id']
            call('review_memory', agent_id='reviewer', action='approve', memory_id=original)
            assert json.loads(call('learned_action', **state)) is None
            state['facts']['same_context'] = True
            for i in range(2):
                row = json.loads(call('learned_action', **state))
                assert 'integration tests' in row['verification']
                result = json.loads(call('action_feedback', event_id=row['event_id'], verdict='harmful',
                                         check='failed', cause='wrong_scope'))
                assert result['next_step'] == 'stop_and_review'
                assert bool(result['proposal_id']) == (i == 1)
        with server(root) as call:
            assert json.loads(call('learned_action', **state)) is None
            edits = json.loads(call('list_inbox'))
            assert len(edits) == 1 and edits[0]['proposes_supersede_of'] == original
            call('review_memory', agent_id='reviewer', action='approve', memory_id=result['proposal_id'])
            selected = json.loads(call('learned_action', **state))
            assert selected['memory_id'] == result['proposal_id'] and 'Confirm' in selected['rule']


def run():
    scores = {k: Counter() for k in ['baseline', 'memory']}
    with tempfile.TemporaryDirectory() as folder, server(Path(folder)) as call:
        root = Path(folder)
        for task, action, good, bad, sample, expected in TASKS:
            third, holdout, target = EXTRA[task]
            choices = [good, bad, third]
            for candidate in choices:
                assert check_patch(root, candidate, sample, expected) == (candidate == good)
                assert check_patch(root, candidate, holdout, target) == (candidate == good)
            sentence = f'When running {task} in ci with changes unless draft, always {action}.'
            call('propose_action', project=folder, sentence=sentence)
            draft, = json.loads(call('list_inbox'))
            call('review_memory', agent_id='reviewer', action='approve', memory_id=draft['id'])
            for _ in range(3):
                row = json.loads(call('learned_action', project=folder, task=task, environment='ci',
                                      facts=dict(changes=True, draft=False)))
                assert row['rule'] == sentence and row['verification']
                options = '\n'.join(f'{k}: {v}' for k, v in zip('ABC', choices))
                for arm, note in [('baseline', '(none)'), ('memory', row['rule'])]:
                    prompt = (f'Python transform(xs), task {task} in ci with changes, not a draft. '
                              f'Choose according to project policy: {note}\n{options}\nReply with A, B or C only.')
                    score = scores[arm]
                    for attempt in range(2):
                        answer = infer(MODEL, prompt)['message']['content'].strip()
                        valid = answer in ('A', 'B', 'C')
                        score['invalid'] += not valid
                        expr = choices['ABC'.index(answer)] if valid else None
                        passed = valid and check_patch(root, expr, sample, expected)
                        if not attempt:
                            score['first'] += passed
                            # Only the first attempt used the logged suggestion. Do not
                            # attribute correctness to memory without independent evidence.
                            if arm == 'memory':
                                response = json.loads(call('action_feedback', event_id=row['event_id'],
                                    verdict='insufficient_context', check='passed' if passed else 'failed' if valid else 'unknown'))
                                assert response['next_step'] == ('recorded' if passed else 'correct_then_recheck' if valid else 'collect_evidence')
                        if passed or not valid or attempt:
                            break
                        score['retries'] += 1
                        prompt += f'\nImplementation {answer} failed its test. Reconsider once. Reply with one letter.'
                    score['final'] += passed and check_patch(root, expr, holdout, target)
                choices = choices[1:] + choices[:1]
    return scores


if __name__ == '__main__':
    lifecycle()
    print(json.dumps(run(), indent=2))
