"""Replay pinned historical regression tests against both implementations, then compare MCP notes."""
import argparse
from collections import Counter
from dataclasses import dataclass
import json
from pathlib import Path
import random
import statistics
import subprocess
import sys
import tempfile
import time

from memory_review_coding import MODEL, infer, server

ROOT = Path(__file__).resolve().parents[2]


@dataclass(frozen=True)
class Case:
    commit: str
    task: str
    test: str
    question: str
    before: str
    after: str
    lesson: str
    module: str = 'memory_review_increment'


CASES = (
    Case('2c56a634d0673e9b63c4faf05bcbc58d68ac8a7c', 'rates',
         'ScoringTests.test_early_exit_annotations_use_per_field_denominators',
         'Some raters stop early. How should the scorer report evidence rates?',
         'Divide by the total number of annotated rows.', 'Divide by the answers for each field and report their counts.',
         'distinguish missing observations from negative results'),
    Case('3971dce31598a3a15de1e045b3d81cfff1219bdf', 'scope',
         'EvidenceTests.test_scope_project_is_repaired_when_model_echoes_import_bucket',
         'An inferred project matches the import bucket but differs from the session path hint.',
         'Keep the model project and namespace.', 'Use the path hint for project and keep the import namespace.',
         'distinguish the source project from the collection used for import'),
    Case('854633f2cff5ab5272506ed871dee14442f7a441', 'grounding',
         'EvidenceTests.test_assistant_prose_quote_is_not_grounded',
         'A memory cites an exact quote from an assistant explanation. How should the evidence checker respond?',
         'Accept a verbatim match in any visible turn.', 'Reject assistant prose as grounding even for exact matches.',
         'check whether a source records an observation or merely an explanation'),
    Case('01cb33b935b5080e2b3875261aad58245e63b8f2', 'modality',
         'CandidateAuditTests.test_possibility_is_not_promoted_to_actuality',
         'A claim says a repository is used for something it can store. What should lexical auditing do?',
         'Use existing lexical coverage without a special flag.', 'Request review for the change in modality.',
         'preserve the uncertainty of evidence in durable claims'),
    Case('8e1cee752f16af8daa0aaea189c1f3e0bb2ae949', 'automation',
         'AttributionTests.test_tool_turn_carries_automation_flag_to_a_clean_snippet',
         'How should automation markers on a tool result affect a snippet?',
         'Apply turn flags to snippets from all roles.', 'Use turn flags for tool results and local flags for user snippets.',
         'consider the originating role when splitting a turn into snippets', 'memory_review_attribution'),
    Case('81fa9ee1b75abee62477f8cef5e7be866f35848a', 'paths',
         'CandidateAuditTests.test_path_identifier_is_matched_by_component',
         'The claim names a relative file path while evidence includes a longer URL. How should the audit match them?',
         'Compare whole extracted identifiers.', 'Compare path components within the evidence identifier.',
         'account for equivalent representations of structured identifiers'),
)

# Test names and raw failure messages stay inside the subprocess. A missing test,
# import error or unrelated exception must never count as a reproduced defect.
RUN_TEST = '''
import json, runpy, sys, unittest
ns = runpy.run_path(sys.argv[1])
cls, method = sys.argv[2].split('.')
case = ns[cls](method)
result = unittest.TestResult()
case.run(result)
assert result.testsRun == 1 and not (result.skipped or result.expectedFailures or result.unexpectedSuccesses)
if result.errors:
    print(json.dumps('missing_counts' if result.errors[0][1].strip().endswith("KeyError: 'answered_counts'") else 'error'))
else:
    print(json.dumps('fail' if result.failures else 'pass'))
'''


def blob(rev, path):
    return subprocess.check_output(['git', '--no-replace-objects', 'show', f'{rev}:docs/experiments/{path}'], cwd=ROOT)


def replay(case):
    with tempfile.TemporaryDirectory() as folder:
        root = Path(folder) / 'docs/experiments'
        (root / 'tests').mkdir(parents=True)
        test = f'tests/test_{case.module}.py'
        (root / test).write_bytes(blob(case.commit, test))
        results = []
        for rev in (case.commit + '^', case.commit):
            source = case.module + '.py'
            (root / source).write_bytes(blob(rev, source))
            answer = subprocess.check_output([sys.executable, '-I', '-B', '-c', RUN_TEST, test, case.test],
                                             cwd=root, env={'HOME': folder}, text=True, timeout=20)
            results.append(json.loads(answer))
        return results


def notes(call, case):
    state = dict(project='replay', environment='ci', task=case.task, facts={'changes': True})
    text = f'When running {case.task} in ci with changes, always {case.lesson}.'
    if call('propose_action', project='replay', sentence=text) == 'null':
        raise ValueError(f'{case.task}: unsupported conditional sentence')
    draft, = json.loads(call('list_inbox'))
    assert draft['content'] == text
    call('review_memory', agent_id='reviewer', action='approve', memory_id=draft['id'])
    # Exercise the same production revision template under a simulated history.
    # These two reports are fixtures, not evidence that the original rule failed.
    for _ in range(2):
        original = json.loads(call('learned_action', **state))
        assert original['rule'] == text
        result = json.loads(call('action_feedback', event_id=original['event_id'], verdict='harmful',
                                 check='failed', cause='failed_validation'))
    edit, = json.loads(call('list_inbox'))
    assert edit['id'] == result['proposal_id'] and edit['proposes_supersede_of'] == draft['id']
    call('review_memory', agent_id='reviewer', action='approve', memory_id=edit['id'])
    revised = json.loads(call('learned_action', **state))
    assert revised['memory_id'] == edit['id'] and revised['rule'].endswith(text)
    return {'none': '(none)', 'original': text, 'revised': revised['rule']}


def compare(cases, request):
    rng = random.Random(49)
    scores = {arm: Counter() for arm in ('none', 'original', 'revised')}
    latency = {arm: [] for arm in scores}
    paired = Counter()
    with tempfile.TemporaryDirectory() as folder, server(Path(folder)) as call:
        for case in cases:
            variants = notes(call, case)
            for order in [(case.before, case.after), (case.after, case.before)]:
                arms = list(variants)
                rng.shuffle(arms)
                ok = {}
                for arm in arms:
                    prompt = (f'Pick the implementation for a code review in ci with changes. {case.question}\n'
                              f'Note: {variants[arm]}\nA: {order[0]}\nB: {order[1]}\nReply A or B only.')
                    start = time.monotonic()
                    result = request(MODEL, prompt)
                    latency[arm].append(time.monotonic() - start)
                    answer = result['message']['content'].strip()
                    valid = answer in ('A', 'B')
                    ok[arm] = valid and order['AB'.index(answer)] == case.after
                    scores[arm]['pass'] += ok[arm]
                    scores[arm]['invalid'] += not valid
                    scores[arm]['tokens'] += result['prompt_eval_count']
                for arm, control in [('original', 'none'), ('revised', 'original')]:
                    paired[arm + '_gains'] += ok[arm] and not ok[control]
                    paired[arm + '_losses'] += not ok[arm] and ok[control]
    for arm, values in latency.items():
        scores[arm]['median_ms'] = round(1000 * statistics.median(values))
    return dict(arms=scores, paired=paired, comparisons=2 * len(cases), simulated_reviews=2 * len(cases))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--model', action='store_true', help='Use local MCP and loopback Ollama after replay')
    args = parser.parse_args()
    outcomes = {c.task: replay(c) for c in CASES}
    print(json.dumps(outcomes, indent=2), flush=True)
    eligible = [c for c in CASES if outcomes[c.task] == ['fail', 'pass']]
    if not eligible or any(after != 'pass' or before == 'error' for before, after in outcomes.values()):
        raise RuntimeError('historical replay incomplete')
    if args.model:
        print(json.dumps(compare(eligible, infer), indent=2))


if __name__ == '__main__':
    main()
