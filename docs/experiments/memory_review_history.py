"""Replay approved revision chains through real MCP and REST in a disposable vault."""
from contextlib import contextmanager
from datetime import datetime, timedelta, timezone
import json
from pathlib import Path
import socket
import sqlite3
import subprocess
import tempfile
import time
from urllib.request import Request, urlopen
from uuid import uuid4

from memory_review_coding import BIN, environment, server

RULE = 'When running build in ci with changes, always verify result unit_tests_passed is true.'
GUARD = ('Reproduce the failure in isolation and verify the proposed change against the regression test '
         'before applying it. Stop if verification fails.')
SCOPE = 'Confirm the exact affected component with the user first. If scope is uncertain, abstain.'


def seed(root):
    db = root / 'test.db'
    if db.exists():
        raise ValueError('requires a new, empty fixture directory')
    now = datetime.now(timezone.utc)
    ids = {}
    with server(root) as call, sqlite3.connect(db, timeout=10) as conn:
        def approve(mid):
            call('review_memory', agent_id='reviewer', memory_id=mid, action='approve')

        def edit(mid, text, prefix, age):
            updated = prefix + '\n' + text
            proposal = json.loads(call('propose_memory_edit', memory_id=mid, old_text=text, new_text=updated))
            mid = proposal['proposal_id']
            approve(mid)
            conn.execute('UPDATE memory_approvals SET approved_at=? WHERE replacement_id=?',
                         ((now - timedelta(days=age)).isoformat(), mid))
            conn.commit()
            return mid, updated

        retry_id = str(uuid4())

        def batch(project, mid, age, failed, level='hard', missing=0, size=5):
            events = []
            for n in range(size + missing):
                event = json.loads(call('learned_action', project=project, task='build', environment='ci',
                                        facts={'changes': True}, difficulty=level,
                                        task_id=retry_id if project == 'Atlas' else (
                                            str(uuid4()) if project != 'Notes' else None)))
                assert event['memory_id'] == mid
                eid = event['event_id']
                if n < size:
                    f = int(n < failed)
                    call('action_evidence', event_id=eid, kind='unit', exit_code=f, passed=3-f, failed=f,
                         duration_ms=200 + 10*n,
                         task_success=(failed > 0) if project == 'Atlas' and n == size - 1 else None)
                events.append(((now - timedelta(days=age)).isoformat(), eid))
            conn.executemany('UPDATE compliance_events SET created_at=? WHERE id=?', events)
            conn.commit()
            return events[-1][1]

        for project, failures in [('Studio', (2, 0)), ('Notes', (1, 1)), ('Atlas', (0, 2)),
                                  ('Draft', (0, 0)), ('Late', (0, 0)), ('Rapid', (0, 0))]:
            old = json.loads(call('propose_action', project=project, sentence=RULE))['id']
            approve(old)
            age = {'Studio': 28, 'Draft': 2, 'Rapid': 4}.get(project, 10)
            batch(project, old, age+1, failures[0])
            mid, text = edit(old, RULE, GUARD, age)
            event = batch(project, mid, age-1, failures[1], missing=4 if project == 'Late' else 0)
            ids[project] = [old, mid]
            if project == 'Late':
                ids['event'] = event
            if project in ('Studio', 'Rapid'):
                if project == 'Studio':
                    batch(project, mid, 11, 0, 'easy')
                    batch(project, mid, 11, 2)
                last, _ = edit(mid, text, SCOPE, 10 if project == 'Studio' else 1)
                ids[project].append(last)
                if project == 'Studio':
                    batch(project, last, 9, 2, 'easy')
                    batch(project, last, 9, 1)
        for project in ('Mix', 'Durable'):
            old = json.loads(call('propose_action', project=project, sentence=RULE))['id']
            approve(old)
            if project == 'Mix':
                batch(project, old, 31, 2, 'easy', size=20)
                batch(project, old, 31, 5)
            else:
                batch(project, old, 31, 10, size=10)
            mid, _ = edit(old, RULE, GUARD, 30)
            ids[project] = [old, mid]
            if project == 'Mix':
                batch(project, mid, 29, 0, 'easy')
                batch(project, mid, 29, 16, size=20)
                # Simulate a shared hook fingerprint across verified failures only.
                conn.execute("UPDATE compliance_events SET action_failure='fixture' "
                             "WHERE memory_id=? AND action_result='failed'", (old,))
                conn.commit()
            else:
                batch(project, mid, 29, 0, size=10)
                batch(project, mid, 15, 0, size=10)
    return ids


@contextmanager
def rest(root):
    with socket.socket() as sock:
        sock.bind(('127.0.0.1', 0))
        port = sock.getsockname()[1]
    proc = subprocess.Popen([BIN / 'memvault-mcp', '--db', root / 'test.db', '--transport', 'http',
                             '--port', str(port)], cwd=root, env=environment(root), stderr=subprocess.DEVNULL)
    base = f'http://127.0.0.1:{port}'

    def api(path, method='GET', **body):
        request = Request(base + '/api/' + path, method=method, headers={'Content-Type': 'application/json'},
                          data=None if method == 'GET' else json.dumps(body).encode())
        with urlopen(request, timeout=5) as response:
            result = json.load(response)
            assert result['ok'], result
            return result['data']
    try:
        for _ in range(100):
            if proc.poll() is not None:
                raise RuntimeError('fixture REST server exited')
            try:
                with urlopen(base + '/health', timeout=1):
                    break
            except OSError:
                time.sleep(0.05)
        else:
            raise TimeoutError('fixture REST')
        api.pid = proc.pid
        yield api
    finally:
        proc.terminate()
        proc.wait(timeout=10)


def run():
    with tempfile.TemporaryDirectory() as folder:
        root = Path(folder)
        ids = seed(root)
        with rest(root) as api, sqlite3.connect(root / 'test.db') as db:
            def rows():
                return {r['id']: r for r in api('learned-actions')}

            def count():
                return db.execute('SELECT COUNT(*) FROM compliance_events').fetchone()[0]

            total = count()
            data = rows()
            for name, expected in [('Atlas', 'regressed'), ('Notes', 'stable'), ('Draft', 'observing'),
                                   ('Rapid', 'short_window'), ('Late', 'low_coverage')]:
                assert data[ids[name][-1]]['assessment']['outcome'] == expected, name
            mix = data[ids['Mix'][-1]]['assessment']
            r = mix['reliability']
            assert mix['delta_pp'] == -36 and r['adjusted']['delta_pp'] == 12
            assert r['reversed'] and r['advice'] == 'observe' and r['adjusted']['low_pp'] < 0
            assert r['before']['metrics'] == dict(timed=25, mean_ms=280, fingerprinted=7, repeats=6)
            durable = data[ids['Durable'][-1]]['assessment']['reliability']
            assert durable['advice'] == 'keep' and durable['sustained']['low_pp'] > 0
            assert durable['follow_up']['verified'] == 10
            retries = data[ids['Atlas'][-1]]['assessment']['reliability']
            assert retries['advice'] == 'observe' and retries['task_retries'] == 9
            for side, first, final in [('before', 1, 0), ('after', 0, 1)]:
                assert retries[side]['task_summary'] == dict(tasks=1, first_known=1, first_passed=first,
                    closed=1, succeeded=final, retries=4, timed_retries=4, retry_ms=900)
            assert retries['adjusted']['low_pp'] is None and retries['adjusted']['high_pp'] is None
            unknown = data[ids['Notes'][-1]]['assessment']['reliability']
            assert unknown['unidentified'] == 10 and unknown['reason'] == 'task_unknown'
            assert 'action_task_key' not in json.dumps(data)
            draft = ids['Draft'][-1]
            for paused in [True, True, False, False]:
                api(f'learned-actions/{draft}/pause', 'POST', paused=paused)
            assert rows()[draft]['assessment']['outcome'] == 'pause_interrupted'
            durable_id = ids['Durable'][-1]
            for paused in [True, False]:
                api(f'learned-actions/{durable_id}/pause', 'POST', paused=paused)
            assert rows()[durable_id]['assessment']['reliability']['advice'] == 'keep'
            at = datetime.now(timezone.utc) - timedelta(days=15)
            db.execute('UPDATE action_pauses SET started_at=?, ended_at=? WHERE memory_id=?',
                       (at.isoformat(), (at + timedelta(hours=1)).isoformat(), durable_id))
            db.commit()
            interrupted = rows()[durable_id]['assessment']['reliability']
            assert interrupted['follow_status'] == 'pause_interrupted' and interrupted['sustained'] is None
            assert interrupted['advice'] == 'observe'
            assert db.execute('SELECT count(*) FROM action_pauses WHERE memory_id=?', (draft,)).fetchone()[0] == 1
            old, mid, head = ids['Studio']
            current = data[head]
            prior, = current['revision_history']
            assert prior['previous_id'] == old and prior['outcome'] == 'improved' and prior['delta_pp'] == 40
            assert current['assessment']['delta_pp'] == -10 and current['baseline_delta_pp'] == 10
            assert {g['level']: g['delta_pp'] for g in current['assessment']['by_difficulty']} == {'hard': 20, 'easy': -40}
            assert data[mid]['assessment'] is None and data[old]['assessment'] is None
            assert data[ids['Rapid'][-1]]['baseline_delta_pp'] is None
            with server(root) as call:
                call('action_evidence', event_id=ids['event'], kind='unit', exit_code=0, passed=3, failed=0)
            assert rows()[ids['Late'][-1]]['assessment']['outcome'] == 'stable'
            assert count() == total
            api(f'memories/{head}/revert-approval', 'POST')
            restored = rows()
            assert head not in restored and not restored[mid]['revision_history']
            assert restored[mid]['assessment']['previous_id'] == old
            assert prior['reliability']['follow_status'] == 'replaced'
            assert restored[mid]['assessment']['reliability']['follow_status'] == 'interrupted'
            api(f'memories/{mid}', 'PUT', content='Changed outside review')
            assert rows()[mid]['assessment'] is None
            target = ids['Draft'][-1]
            api(f'memories/{mid}/supersede', 'POST', replacement_id=target)
            assert rows()[target]['assessment']['previous_id'] == ids['Draft'][0]
            for victim in [ids['Atlas'][0], draft]:
                result = api('forget', 'POST', ids=[victim], dry_run=False)
                assert result['purged'] == [victim], result
                assert db.execute('SELECT count(*) FROM action_pauses WHERE memory_id=?', (victim,)).fetchone()[0] == 0
                assert db.execute('SELECT count(*) FROM compliance_events WHERE memory_id=?', (victim,)).fetchone()[0] == 0
            assert rows()[ids['Atlas'][-1]]['assessment'] is None
            print('PASS: verified history, difficulty, task retries, pause/resume, rollback, drift and purge')


def upgrade(old_cli):
    """Exercise upgrade and backup restoration without opening a user's vault."""
    with tempfile.TemporaryDirectory() as folder:
        root = Path(folder)
        live, backup = root / 'test.db', root / 'backup.db'
        marker = 'Release fixture: use a scratch directory.'

        def cli(binary, db, *args):
            return subprocess.run([binary, '--db', db, *args], cwd=root, env=environment(root),
                                  capture_output=True, text=True, check=True, timeout=30).stdout

        saved = cli(old_cli, live, 'save', '--content', marker).strip().split()[-1]
        assert saved.startswith('mem_')
        with sqlite3.connect(live) as src, sqlite3.connect(backup) as dest:
            src.backup(dest)
        with server(root) as call:
            mid = json.loads(call('propose_action', project='Upgrade', sentence=RULE))['id']
            call('review_memory', agent_id='reviewer', memory_id=mid, action='approve')
        with rest(root) as api:
            api(f'learned-actions/{mid}/pause', 'POST', paused=True)
        with rest(root) as api:
            row, = api('learned-actions')
            assert row['id'] == mid and row['paused']
        upgraded = cli(BIN / 'memvault-cli', live, 'list')
        assert marker in upgraded and saved in upgraded
        with sqlite3.connect(live) as db:
            assert db.execute('PRAGMA integrity_check').fetchall() == [('ok',)]
            assert db.execute('SELECT count(*) FROM action_pauses').fetchone() == (1,)
        # Restore to a new path so no WAL from the migrated vault can be replayed.
        restored = root / 'restored.db'
        with sqlite3.connect(backup) as src, sqlite3.connect(restored) as dest:
            src.backup(dest)
        original = cli(old_cli, restored, 'list')
        assert marker in original and saved in original and mid not in original
        print('PASS: old CLI save, upgrade, pause across restarts, integrity and backup restore')


if __name__ == '__main__':
    import argparse
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--old-cli', type=Path, help='also verify upgrade from a previous CLI binary')
    args = parser.parse_args()
    if args.old_cli:
        upgrade(args.old_cli.resolve(strict=True))
    run()
