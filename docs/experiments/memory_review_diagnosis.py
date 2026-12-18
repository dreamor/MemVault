"""Paired retries with one synthetic counterexample and gated MCP edits."""
import argparse
from collections import Counter
import json
from pathlib import Path
import tempfile

from memory_review_repair import FEATURES, MODEL, SUBJECTS, check, infer, repair_prompt, replay, server, table

# Public diagnostic examples only. Never search the private scoring table for a hint.
EXAMPLES = {
    'scope': [((True, False, True), True), ((False, False, True), False),
              ((True, True, False), True), ((True, False, False), False)],
    'grounding': [((False, False), False), ((False, True), True)],
    'modality': [((True, False, False, True), True), ((False, False, False, False), False),
                 ((True, True, False, True), False), ((True, False, True, True), False)],
}


def errors(task, expression):
    try:
        rows = table(task, expression)
    except (ValueError, SyntaxError):
        return None
    return [row for row, expected in EXAMPLES[task] if (row in rows) != expected]


def diagnose(task, mistakes):
    if mistakes is None:
        return 'format', None
    if not mistakes:
        return 'unexplained', None
    row = mistakes[0]
    expected = dict(EXAMPLES[task])[row]
    facts = ', '.join(f'{name}={value}' for name, value in zip(FEATURES[task], row, strict=True))
    return ('missed_positive' if expected else 'false_positive',
            f'Check this case: {facts}. CONDITION must be {expected}.')


def progress(task, before, expression):
    after = errors(task, expression)
    if after is None:
        return None
    return dict(corrected=before[0] not in after, introduced=len(set(after) - set(before)))


def seed(call, case):
    state = dict(project='diagnosis', environment='ci', task=case.task, facts={'changes': True})
    sentence = f'When running {case.task} in ci with changes, always {case.lesson}.'
    call('propose_action', project=state['project'], sentence=sentence)
    draft, = json.loads(call('list_inbox'))
    if draft['content'] != sentence:
        raise RuntimeError('unexpected seed')
    call('review_memory', agent_id='reviewer', action='approve', memory_id=draft['id'])
    action = json.loads(call('learned_action', **state))
    if action['memory_id'] != draft['id'] or action['rule'] != sentence:
        raise RuntimeError('seed recall mismatch')
    return state, action


def review(call, state, original, revised, passed):
    target = original['memory_id']
    edit = json.loads(call('propose_memory_edit', memory_id=target, old_text=original['rule'], new_text=revised))
    if (edit['status'] != 'pending_review' or edit['target_id'] != target or edit['target_modified']
            or edit['after'] != revised or json.loads(call('learned_action', **state))['memory_id'] != target):
        raise RuntimeError('pending edit changed active memory or proposed wrong content')
    decision = 'approve' if passed else 'reject'
    call('review_memory', agent_id='reviewer', action=decision, memory_id=edit['proposal_id'])
    active = json.loads(call('learned_action', **state))
    expected = (edit['proposal_id'], revised) if passed else (target, original['rule'])
    if (active['memory_id'], active['rule']) != expected or json.loads(call('list_inbox')):
        raise RuntimeError('unexpected post-review state')
    return decision


def run_case(case, call, request):
    state, original = seed(call, case)
    tokens = {}
    results = {}

    def run(label, prompt):
        reply = request(MODEL, prompt, num_predict=96)
        tokens[label] = reply['prompt_eval_count'] + reply['eval_count']
        expression = reply['message']['content'].strip()
        results[label] = check(case, expression)
        return expression

    report = dict(outcomes=results, tokens=tokens, decision='abstain')
    note = original['rule']
    first = run('first', repair_prompt(case, note))
    if results['first'] == 'pass':
        return report
    mistakes = errors(case.task, first)
    cause, hint = diagnose(case.task, mistakes)
    report['cause'] = cause
    # Keep holdout outcomes out of prompts, including whether only the holdout failed.
    retry = '\nPrevious attempt failed: ' + ('invalid format' if cause == 'format' else 'incorrect behavior') + '. Try again.'
    control = run('control', repair_prompt(case, note) + retry)
    if hint is None:
        return report
    revised = note + '\n' + hint
    targeted = run('targeted', repair_prompt(case, revised) + retry)
    report['diagnostic_progress'] = dict(control=progress(case.task, mistakes, control),
                                         targeted=progress(case.task, mistakes, targeted))
    # A successful retry alone does not show the note works in a fresh request.
    if results['targeted'] == 'pass':
        run('fresh', repair_prompt(case, revised))
    report['decision'] = review(call, state, original, revised, results.get('fresh') == 'pass')
    return report


def summarize(reports):
    totals = Counter()
    for report in reports.values():
        totals[report['decision']] += 1
        for label, cost in report['tokens'].items():
            totals[label + '_tokens'] += cost
        outcomes = report['outcomes']
        if 'targeted' in outcomes:
            totals['paired'] += 1
            totals['paired_control_tokens'] += report['tokens']['control']
            control, targeted = (outcomes[key] == 'pass' for key in ('control', 'targeted'))
            totals['control_pass'] += control
            totals['targeted_pass'] += targeted
            totals['gains'] += targeted and not control
            totals['losses'] += control and not targeted
    return totals


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--model', action='store_true', help='Use local Ollama instead of scripted controls')
    args = parser.parse_args()
    reports = {}
    for case in SUBJECTS:
        if replay(case) != ['fail', 'pass']:
            raise RuntimeError('unreproduced regression: ' + case.task)
        with tempfile.TemporaryDirectory() as folder, server(Path(folder)) as call:
            if args.model:
                reports[case.task] = run_case(case, call, infer)
            else:
                from memory_review_repair import REFERENCE
                # Scripted positive controls exercise the entire approval and recall path.
                wrong = FEATURES[case.task][0] + ' and not ' + FEATURES[case.task][0]
                answers = iter([wrong, wrong, REFERENCE[case.task], REFERENCE[case.task]])

                def fixture(*args, **kwargs):
                    return dict(message=dict(content=next(answers)), prompt_eval_count=0, eval_count=0)

                reports[case.task] = run_case(case, call, fixture)
                if reports[case.task]['decision'] != 'approve':
                    raise RuntimeError('positive control failed: ' + case.task)
    print(json.dumps(dict(model=MODEL if args.model else 'scripted', cases=reports, totals=summarize(reports)), indent=2))


if __name__ == '__main__':
    main()
