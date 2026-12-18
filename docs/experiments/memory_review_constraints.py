"""Compare identical public constraints in prose and JSON against a rule-only control."""
import argparse
from collections import Counter
import json
from pathlib import Path
import random
import tempfile

from memory_review_diagnosis import EXAMPLES, review, seed
from memory_review_repair import FEATURES, REFERENCE, SUBJECTS, check, infer, repair_prompt, replay, server, table

MODELS = ('qwen2.5:1.5b-instruct', 'qwen2.5:3b-instruct')


def merge(task, existing, candidates):
    # One task and scope per vault. A contrary observation cannot overwrite an earlier label.
    accepted = {}
    for row, expected in [*existing, *candidates]:
        if (not isinstance(row, tuple) or len(row) != len(FEATURES[task])
                or any(type(bit) is not bool for bit in (*row, expected))):
            raise ValueError('invalid observation')
        if row in accepted and accepted[row] != expected:
            raise ValueError('conflicting observation')
        accepted[row] = expected
    return tuple(accepted.items())


def variants(task, action, samples):
    scope = action['scope']
    if scope != dict(namespace='project:diagnosis', environment='ci', task=task,
                     required=['changes'], exceptions=[]) or action['downranked']:
        raise ValueError('unexpected or downranked source')
    note = action['rule']
    examples = []
    prose = []
    for row, expected in samples:
        facts = dict(zip(FEATURES[task], row, strict=True))
        examples.append(dict(facts=facts, condition=expected))
        prose.append('When ' + ', '.join(f'{key}={value}' for key, value in facts.items())
                     + f', CONDITION must be {expected}.')
    return dict(original=note, prose=note + '\n' + '\n'.join(prose),
                structured=note + '\n' + json.dumps(examples, separators=(',', ':')))


def validate(case, samples, expression):
    try:
        rows = table(case.task, expression)
    except (ValueError, SyntaxError):
        return 'invalid'
    if any((row in rows) != expected for row, expected in samples):
        return 'constraint'
    return check(case, expression)


def evaluate(case, call, model, request, rng):
    samples = merge(case.task, (), EXAMPLES[case.task])
    state, action = seed(call, case)
    notes = variants(case.task, action, samples)
    arms = list(notes)
    rng.shuffle(arms)
    outcomes, tokens = {}, {}

    def run(arm, note):
        response = request(model, repair_prompt(case, note), num_predict=96)
        tokens[arm] = response['prompt_eval_count'] + response['eval_count']
        outcomes[arm] = validate(case, samples, response['message']['content'].strip())

    for arm in arms:
        run(arm, notes[arm])
    # Compare formats before changing any memory. A tie does not warrant a longer rule.
    decision = 'abstain'
    if outcomes['structured'] == 'pass' and outcomes['original'] != 'pass':
        # Require the same semantics after a deterministic change of example order.
        reordered = variants(case.task, action, samples[::-1])['structured']
        run('reordered', reordered)
        decision = review(call, state, action, notes['structured'], outcomes['reordered'] == 'pass')
    return dict(outcomes=outcomes, tokens=tokens, decision=decision)


def summarize(reports):
    totals = Counter()
    for report in reports.values():
        totals[report['decision']] += 1
        for arm, status in report['outcomes'].items():
            totals[arm + '_pass'] += status == 'pass'
            totals[arm + '_tokens'] += report['tokens'][arm]
            totals[arm + '_public_pass'] += status not in ('invalid', 'constraint')
    return totals


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--model', choices=(*MODELS, 'all'))
    args = parser.parse_args()
    for case in SUBJECTS:
        if replay(case) != ['fail', 'pass'] or validate(case, EXAMPLES[case.task], REFERENCE[case.task]) != 'pass':
            raise RuntimeError('failed reference: ' + case.task)
    models = MODELS if args.model == 'all' else [args.model]
    for model in models:
        reports = {}
        rng = random.Random(52)
        for case in SUBJECTS:
            with tempfile.TemporaryDirectory() as folder, server(Path(folder)) as call:
                if model:
                    report = evaluate(case, call, model, infer, rng)
                else:
                    def fixture(_, prompt, **kwargs):
                        answer = REFERENCE[case.task] if '[{"facts":' in prompt else 'invalid'
                        return dict(message=dict(content=answer), prompt_eval_count=0, eval_count=0)

                    report = evaluate(case, call, model, fixture, rng)
                    if report['decision'] != 'approve':
                        raise RuntimeError('scripted approval failed: ' + case.task)
                reports[case.task] = report
        print(json.dumps(dict(model=model or 'scripted', cases=reports, totals=summarize(reports))), flush=True)


if __name__ == '__main__':
    main()
