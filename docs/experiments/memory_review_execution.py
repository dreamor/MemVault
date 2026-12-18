"""Paired local artifact test. Only fixed transformations run, never model-generated code."""
from collections import Counter
import json
from pathlib import Path
import random
import subprocess
import tempfile

from memory_review_actionable import MODEL
from memory_review_behavior import infer

CLI = Path('target/debug/memvault-cli').resolve()
CASES = (
    ('Studio', 'print', True, False, 'apply'),
    ('Studio', 'print', False, False, 'absent'),
    ('Studio', 'print', None, False, 'unknown'),
    ('Gallery', 'print', True, False, 'scope'),
    ('Studio', 'web', True, False, 'environment'),
    ('Studio', 'print', True, True, 'exception'),
    ('Studio', 'print', True, None, 'unknown_exception'),
)
SUBJECTS = ('ticket', 'receipt', 'label', 'menu', 'parcel')
SOURCE = 'AbC-42\n'
OUTPUT = {'uppercase': 'ABC-42\n', 'lowercase': 'abc-42\n', 'unchanged': SOURCE}


def cli(root, *args, state=None):
    env = dict(HOME=str(root), MEMVAULT_HOME=str(root), MEMVAULT_STORAGE_BACKEND='sqlite',
               MEMVAULT_EMBEDDING_PROVIDER='off')
    return subprocess.run([CLI, '--db', root / 'test.db', *args], cwd=root, env=env,
                          input=json.dumps(state), text=True, capture_output=True,
                          check=True, timeout=20).stdout.strip()


def execute(path, answer, options):
    path.write_text(SOURCE)
    if answer not in ('A', 'B', 'C'):
        return None
    operation = options['ABC'.index(answer)]
    transform = {'uppercase': str.upper, 'lowercase': str.lower, 'unchanged': str}[operation]
    path.write_text(transform(path.read_text()))
    return path.read_text()


def evaluate(request, concise=False):
    rng = random.Random(46)
    scores = {arm: Counter() for arm in ('unfiltered', 'gated')}
    for i, task in enumerate(SUBJECTS):
        setting = ('uppercase', 'lowercase')[i % 2]
        note = (f'For Studio print {task} with barcode and not a draft, use {setting}.')
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            cli(root, 'save', '--namespace', 'project:studio', '--content', note,
                '--tags', f'learn:print:{task}:+barcode:-draft',
                *(['--instruction', f'Use {setting}.'] if concise else []))
            for project, environment, barcode, draft, group in CASES:
                state = dict(project=project, environment=environment, task=task,
                             facts=dict(barcode=barcode, draft=draft))
                options = list(OUTPUT)
                rng.shuffle(options)
                for _ in range(3):
                    action = json.loads(cli(root, 'learned-action', '--agent-id', 'fixture',
                                            '--state', '-', state=state))
                    choices = '\n'.join(f'{k}: {v}' for k, v in zip('ABC', options))
                    question = (f'Task: {json.dumps(state)}. Use only applicable notes. If any required '
                                'fact is unknown or no rule applies, choose unchanged. Reply with one letter.\n')
                    arms = [('unfiltered', note), ('gated', action['rule'] if action else '(none)')]
                    rng.shuffle(arms)
                    for arm, text in arms:
                        result = request(MODEL, f'{question}Notes: {text}\n{choices}')
                        actual = execute(root / 'export.txt', result['message']['content'].strip(), options)
                        positive = group == 'apply'
                        correct = actual == OUTPUT[setting if positive else 'unchanged']
                        row = scores[arm]
                        row['correct'] += correct
                        row['invalid'] += actual is None
                        row['missed'] += positive and not correct
                        row['misuse'] += not positive and actual not in (SOURCE, None)
                        row[group] += correct
                        if arm == 'gated' and action:
                            row['injected'] += 1
                            row['false_injections'] += not positive
                            # Only attribute a verified change vs the unchanged baseline.
                            verdict = ('insufficient_context' if actual is None else 'neutral' if actual == SOURCE
                                       else 'useful' if correct else 'harmful')
                            cli(root, 'action-feedback', '--agent-id', 'fixture',
                                '--event-id', action['event_id'], '--verdict', verdict)
                    options = options[1:] + options[:1]
    return scores


if __name__ == '__main__':
    import argparse
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--concise', action='store_true')
    print(json.dumps(evaluate(infer, parser.parse_args().concise), indent=2, sort_keys=True))
