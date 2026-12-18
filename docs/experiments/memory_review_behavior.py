"""Paired local choice probe. Inputs come only from the synthetic Rust test binary."""
import argparse
from collections import Counter
import http.client
import json
import random
import subprocess


def cases():
    result = subprocess.run(
        ['cargo', 'test', '--locked', '--offline', '-q', '-p', 'memvault-core',
         '--test', 'learning_loop', '--', '--nocapture', '--test-threads=1'],
        check=True, text=True, stdout=subprocess.PIPE,
    )
    rows = [json.loads(line.split('SYNTHETIC_CASE=', 1)[1])
            for line in result.stdout.splitlines() if 'SYNTHETIC_CASE=' in line]
    if len(rows) != 40 or len({(r['kind'], r['cue']) for r in rows}) != 40:
        raise ValueError('expected 40 distinct synthetic cases')
    return sorted(rows, key=lambda r: (r['kind'], r['cue']))


def choose(model, cue, options, context):
    prompt = (f'Select the setting for the next {cue} export using ONLY the supplied notes. '
              'If no setting is specified, select C. Respond with just the letter.\n'
              f'Notes: {context or "(none)"}\nA: {options[0]}\nB: {options[1]}\nC: unspecified')
    return infer(model, prompt)['message']['content'].strip()


def infer(model, prompt, *, num_predict=5):
    body = json.dumps(dict(model=model, stream=False, messages=[dict(role='user', content=prompt)],
                           options=dict(temperature=0, seed=44, num_predict=num_predict, num_ctx=1024)))
    # Neither environment proxies nor HTTP redirects should forward these requests.
    conn = http.client.HTTPConnection('127.0.0.1', 11487, timeout=90)
    try:
        conn.request('POST', '/api/chat', body, {'Content-Type': 'application/json'})
        response = conn.getresponse()
        if response.status != 200:
            raise RuntimeError(f'local inference failed: HTTP {response.status}')
        return json.load(response)
    finally:
        conn.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--model', choices=['qwen2.5:1.5b-instruct', 'qwen2.5:3b-instruct'],
                        default='qwen2.5:3b-instruct')
    args = parser.parse_args()
    results = {}
    rng = random.Random(44)
    for row in cases():
        options = [row['original'], row['revised']]
        rng.shuffle(options)
        expected = 'C' if row['expected'] is None else 'AB'[options.index(row['expected'])]
        tally = results.setdefault(row['kind'], Counter(total=0, without=0, with_memory=0, regressions=0))
        answers = [choose(args.model, row['cue'], options, context)
                   for context in ('', '\n'.join(row['recalled']))]
        tally['total'] += 1
        tally['without'] += answers[0] == expected
        tally['with_memory'] += answers[1] == expected
        tally['regressions'] += answers[0] == expected and answers[1] != expected
    print(json.dumps(dict(model=args.model, groups=results), indent=2))


if __name__ == '__main__':
    main()
