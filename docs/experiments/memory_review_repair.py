"""Generate bounded predicate repairs and test them on pinned historical parents."""
import argparse
import ast
from collections import Counter
from itertools import product
import json
from pathlib import Path
import random
import subprocess
import sys
import tempfile

from memory_review_replay import CASES, MODEL, RUN_TEST, blob, infer, notes, replay, server

# Input order also defines the columns of each held-out truth table.
FEATURES = {
    'scope': ('has_hint', 'missing_project', 'matches_import_bucket'),
    'grounding': ('user_turn', 'tool_result'),
    'modality': ('evidence_possible', 'evidence_actual', 'claim_possible', 'claim_actual'),
}
GOAL = {
    'scope': 'if CONDITION: project = path_hint  # preserve explicit narrower projects',
    'grounding': 'if CONDITION: check_quote()  # source is eligible, including observed tool output',
    'modality': 'if CONDITION: request_review()  # unsupported promotion from possibility to actuality; ignore mixed signals',
}
COMPANIONS = {
    'scope': ['test_explicit_narrow_project_is_not_repaired'],
    'grounding': ['test_tool_result_quote_is_grounded', 'test_matching_quote_is_grounded'],
    'modality': ['test_directly_supported_claim_is_plausible'],
}
REFERENCE = {
    'scope': 'has_hint and (missing_project or matches_import_bucket)',
    'grounding': 'user_turn or tool_result',
    'modality': 'evidence_possible and not evidence_actual and not claim_possible and claim_actual',
}
SUBJECTS = [case for case in CASES if case.task in FEATURES]


def table(task, text):
    if not 0 < len(text) <= 200 or not text.isascii() or '#' in text:
        raise ValueError('invalid expression')
    names = FEATURES[task]
    tree = ast.parse(text.strip(), mode='eval').body

    def visit(node, values):
        if isinstance(node, ast.Name) and node.id in values:
            return values[node.id]
        if isinstance(node, ast.UnaryOp) and isinstance(node.op, ast.Not):
            return not visit(node.operand, values)
        if isinstance(node, ast.BoolOp) and isinstance(node.op, (ast.And, ast.Or)):
            # Visit even unreachable operands so invalid subtrees cannot hide.
            args = [visit(child, values) for child in node.values]
            return all(args) if isinstance(node.op, ast.And) else any(args)
        raise ValueError('invalid node')

    return tuple(row for row in product((False, True), repeat=len(names))
                 if visit(tree, dict(zip(names, row))))


def patch(task, source, rows):
    # Only a tuple of builtin booleans from table() enters the trusted scaffolds.
    def replace(old, new):
        nonlocal source
        if source.count(old) != 1:
            raise RuntimeError(f'{task}: historical anchor mismatch')
        source = source.replace(old, new)

    if task == 'scope':
        replace('            "project": scope.get("project") or session.get("project"),',
                '            "project": hint if repaired else project or session.get("project"),')
        anchor = '        scope = {\n            "namespace": scope.get("namespace")'
        replace(anchor, '''        project = str(scope.get('project') or '').strip()
        hint = str(session.get('project_hint') or '').strip()
        buckets = {str(session.get(k) or '').strip() for k in ('namespace', 'import_label')} - {''}
''' + f'        repaired = (bool(hint), not project, project in buckets) in {rows!r}\n' + anchor)
        replace('                "scope": scope,\n                "evidence": evidence,',
                '                "scope": scope,\n                "scope_repaired": repaired,\n                "evidence": evidence,')
    elif task == 'grounding':
        replace('turn_map = {turn.seq: turn.text for turn in visible_turns}',
                'turn_map = {turn.seq: turn for turn in visible_turns}')
        replace('turn_text = turn_map.get(turn_seq)', 'turn = turn_map.get(turn_seq)\n            turn_text = turn.text if turn else None')
        anchor = '            if not _quote_grounded(quote, turn_text):'
        replace(anchor, f'''            if (turn.role == 'user', turn.kind == 'tool_result') not in {rows!r}:
                evidence_problems.append('not evidence')
                continue
''' + anchor)
    elif task == 'modality':
        anchor = '    hard_causal = ('
        replace(anchor, '''    def markers(text):
        words = ' ' + text.lower() + ' '
        return (' can ' in words or ' may ' in words, ' is used ' in words or ' actually ' in words)
''' + f'''    if (markers(evidence_text) + markers(claim_content)) in {rows!r}:
        flags.append('possibility_narrowed_to_actuality')
''' + anchor)
    else:
        raise ValueError(task)
    return source


def check(case, text):
    task = case.task
    try:
        rows = table(task, text)
    except (SyntaxError, ValueError):
        return 'invalid'
    with tempfile.TemporaryDirectory() as folder:
        root = Path(folder) / 'docs/experiments'
        (root / 'tests').mkdir(parents=True)
        module = case.module + '.py'
        test = 'tests/test_' + module
        (root / test).write_bytes(blob(case.commit, test))
        source = blob(case.commit + '^', module).decode()
        (root / module).write_text(patch(task, source, rows), encoding='utf-8')
        cls = case.test.split('.')[0]
        for name in [case.test] + [cls + '.' + method for method in COMPANIONS[task]]:
            result = json.loads(subprocess.check_output(
                [sys.executable, '-I', '-B', '-c', RUN_TEST, test, name], cwd=root,
                env={'HOME': folder}, text=True, timeout=20))
            if result == 'fail':
                return 'regression' if name == case.test else 'companion'
            if result != 'pass':
                raise RuntimeError(f'{task}: regression infrastructure error: {result}')
    return 'pass' if rows == table(task, REFERENCE[task]) else 'boundary'


def repair_prompt(case, note):
    return (f'Repair one Python condition. {case.question}\nNote: {note}\n{GOAL[case.task]}\n'
            f'Boolean variables: {", ".join(FEATURES[case.task])}. Use only these names, and, or, not and parentheses. '
            'Return only the expression replacing CONDITION, no markdown.')


def attempt(case, note, request, *, recall=False):
    prompt = repair_prompt(case, note)
    outcomes = []
    tokens = 0
    for _ in range(2):
        result = request(MODEL, prompt, num_predict=96)
        tokens += result['prompt_eval_count'] + result['eval_count']
        text = result['message']['content'].strip()
        status = check(case, text)
        outcomes.append(status)
        if status == 'pass':
            break
        if recall and status != 'invalid':
            prompt += f'\nYour previous expression: {text}'
        prompt += f'\nPrevious attempt failed: {status}. Try again.'
    return outcomes, tokens


def compare(request, *, recall=False):
    rng = random.Random(50)
    scores = {arm: Counter() for arm in ('none', 'original', 'revised')}
    traces = {}
    with tempfile.TemporaryDirectory() as folder, server(Path(folder)) as call:
        for case in SUBJECTS:
            variants = notes(call, case)
            arms = list(variants)
            rng.shuffle(arms)
            traces[case.task] = {}
            for arm in arms:
                outcomes, tokens = attempt(case, variants[arm], request, recall=recall)
                traces[case.task][arm] = outcomes
                scores[arm].update(first=int(outcomes[0] == 'pass'), final=int(outcomes[-1] == 'pass'),
                                   attempts=len(outcomes), tokens=tokens)
    return dict(scores=scores, outcomes=traces)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--model', action='store_true')
    parser.add_argument('--recall', action='store_true', help='Show the previous valid predicate on retry')
    args = parser.parse_args()
    for case in SUBJECTS:
        if replay(case) != ['fail', 'pass'] or check(case, REFERENCE[case.task]) != 'pass':
            raise RuntimeError(f'{case.task}: baseline or reference repair failed')
        print(case.task, 'parent fails, fixed and reference pass', flush=True)
    if args.model:
        print(json.dumps(compare(infer, recall=args.recall), indent=2))


if __name__ == '__main__':
    main()
