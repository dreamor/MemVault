"""Measure warm REST reads over disposable approval chains and synthetic events."""
import argparse
from datetime import datetime, timedelta, timezone
import hashlib
import json
from math import ceil
from pathlib import Path
import sqlite3
from statistics import median
import subprocess
import tempfile
from time import perf_counter

from memory_review_history import GUARD, SCOPE, RULE, rest, server


def seed(call, db, depth, chains, events, unique):
    now = datetime.now(timezone.utc)
    heads = []
    for chain in range(chains):
        text = RULE
        mid = json.loads(call('propose_action', project=f'Scale{chain}', sentence=text))['id']
        call('review_memory', agent_id='reviewer', memory_id=mid, action='approve')
        for i in range(depth):
            old = mid
            updated = (GUARD if i % 2 else SCOPE) + '\n' + RULE
            mid = json.loads(call('propose_memory_edit', memory_id=mid, old_text=text,
                                  new_text=updated))['proposal_id']
            call('review_memory', agent_id='reviewer', memory_id=mid, action='approve')
            # Leave a gap between a follow-up and the next baseline.
            at = now - timedelta(days=40 * (depth - i))
            db.execute('UPDATE memory_approvals SET approved_at=? WHERE replacement_id=?',
                       (at.isoformat(), mid))
            for w, (version, snapshot, day) in enumerate([(old, text, -1), (mid, updated, 1), (mid, updated, 10)]):
                stamp = (at + timedelta(days=day)).isoformat()
                base = ((chain * depth + i) * 3 + w) * events
                db.executemany('''INSERT INTO compliance_events
                    (id,batch_seq,inject_session_id,memory_id,priority,agent_id,created_at,rule_snapshot,
                     action_difficulty,action_result,action_task_key,action_duration_ms)
                    VALUES (?,?,'learn:scale',?,'normal','scale',?,?,'hard','passed',?,100)''',
                    ((str(base+j), base+j+1, version, stamp, snapshot,
                      hashlib.sha256(f'{chain}:{i}:{(w*events+j)%unique}'.encode()).hexdigest())
                     for j in range(events)))
            db.commit()
            text = updated
        heads.append(mid)
    return heads


def run(depth=40, chains=1, events=0, retry=0.0, reads=20):
    if min(depth, chains, reads) < 1 or events < 0 or 0 < events < 5 or not 0 <= retry <= 1:
        raise ValueError('positive depth/chains/reads, events 0 or >=5, retry in [0,1]')
    unique = max(1, round(3 * events * (1 - retry))) if events else 0
    with tempfile.TemporaryDirectory() as folder:
        root = Path(folder)
        with server(root) as call, sqlite3.connect(root / 'test.db') as db:
            heads = seed(call, db, depth, chains, events, unique)
        with rest(root) as api:
            timings, rss = [], []
            for _ in range(reads + 2):
                start = perf_counter()
                rows = api('learned-actions')
                timings.append(1000 * (perf_counter() - start))
                rss.append(int(subprocess.check_output(['ps', '-o', 'rss=', '-p', str(api.pid)])))
                by_id = {row['id']: row for row in rows}
                for mid in heads:
                    head = by_id[mid]
                    links = [head['assessment'], *head['revision_history']]
                    assert len(links) == depth
                    for link in links:
                        if not events:
                            assert link['outcome'] == 'insufficient'
                            continue
                        r = link['reliability']
                        assert r and r['task_retries'] == 3 * events - unique, link
                        assert all(r[k]['verified'] == events for k in ('before', 'after', 'follow_up'))
            warm = sorted(timings[2:])
            print(f'{chains}x{depth} edits, {chains*depth*events*3} events, {3*events-unique} retries/link, '
                  f'{reads} warm GETs: p50 {median(warm):.2f} ms, p95 {warm[ceil(.95*reads)-1]:.2f} ms, '
                  f'max post-GET RSS {max(rss)/1024:.2f} MiB')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    for name, default in [('depth', 40), ('chains', 1), ('events', 0), ('reads', 20)]:
        parser.add_argument('--' + name, type=int, default=default)
    parser.add_argument('--retry', type=float, default=0.0)
    run(**vars(parser.parse_args()))
