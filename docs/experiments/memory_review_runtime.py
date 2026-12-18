"""Offline, arm-isolated runtime dedup replay. Never reads the memory DB."""
from __future__ import annotations

import argparse
from collections import Counter, defaultdict
import json
from pathlib import Path

import memory_review_increment as harness


FIELDS = ('valuable', 'duplicate', 'source_known', 'grounded', 'supported',
          'scope_correct', 'overgeneralized')


def scope(row):
    value = row.get('scope') or row
    return tuple(str(value.get(k) or '').strip() for k in ('namespace', 'project', 'environment'))


def text(row):
    return str(row.get('content') or '').strip()


def decide(row, session, previous, sources, prepared):
    """Only raw generation fields, earlier survivors and authorized snapshots are visible."""
    current = scope(row)
    audit = harness.audit_source_support(row, sources, prepared)
    relation = row.get('relation_to_existing') or {}
    kind = relation.get('type', 'new')
    result = dict(candidate_id=row['candidate_id'], decision='review', relation=kind,
                  target_id=relation.get('target_id'), source_status=audit['status'], reason='new')
    if audit['conflicts']:
        return dict(result, reason='source_conflict', target_id=audit['conflicts'][0]['source_id'])
    if (kind not in ('new', 'duplicate') or row.get('action') != 'add'
            or row.get('relation_problems') or row.get('proposes_supersede_of')):
        return dict(result, reason='protected_relation')
    if not text(row) or not all(current) or current != scope(session) or not row.get('memory_type'):
        return dict(result, reason='uncertain_scope')
    if kind == 'duplicate':
        result['reason'] = 'unverified_duplicate'
    best = 0.0
    for pool, rows in [('memory', session.get('existing_memories') or []),
                       ('inbox', session.get('pending_memories') or []), ('batch', previous)]:
        for other in rows:
            target = other.get('candidate_id') or other.get('memory_id') or other.get('id')
            if not target or scope(other) != current or not text(other):
                continue
            if other.get('proposes_supersede_of') or other.get('action', 'add') != 'add':
                continue
            if (other.get('relation_to_existing') or {}).get('type', 'new') != 'new':
                continue
            if pool == 'batch' and (not other.get('grounded') or other.get('evidence_problems')):
                continue
            if (text(row) == text(other) and row['memory_type'] == other.get('memory_type')
                    and row.get('instruction') == other.get('instruction')):
                return dict(result, decision='suppress', reason=pool + '_exact',
                            relation='duplicate', target_id=target)
            pair = harness._candidate_pair_relation(row, other)
            if pair['relation'] != 'unrelated' and pair['similarity'] > best:
                best = pair['similarity']
                result.update(reason=pool + '_similar', target_id=target,
                              relation=pair['relation'], similarity=best)
    # A document excerpt is not a scoped memory. Even an exact line can be an example.
    if audit['matches'] and not best:
        result.update(reason='source_match', target_id=audit['matches'][0]['source_id'])
    return result


def replay(rows, sessions, sources):
    previous = defaultdict(list)
    prepared = harness.prepare_source_documents(sources)
    decisions = []
    seen = set()
    for row in rows:
        key = (row['arm'], row['session_id'])
        if row['candidate_id'] in seen:
            raise ValueError('duplicate candidate id')
        seen.add(row['candidate_id'])
        decision = decide(row, sessions[row['session_id']], previous[key], sources, prepared)
        decisions.append(decision)
        if decision['decision'] == 'review' and decision['reason'] not in (
                'source_conflict', 'protected_relation', 'uncertain_scope'):
            previous[key].append(row)
    return decisions


def metrics(rows, decisions, labels):
    # Human fields only: never credit the detector for its own predictions.
    counts = Counter()
    reasons = Counter()
    reasons_known = Counter()
    for row, decision in zip(rows, decisions, strict=True):
        cid = row['candidate_id']
        if cid != decision['candidate_id']:
            raise ValueError('misaligned decisions')
        label = labels[cid]
        if any(type(label.get(k)) is not bool for k in FIELDS):
            raise ValueError(f'incomplete labels: {cid}')
        known = label['duplicate'] or label['source_known']
        unique = label['valuable'] and not known
        safe = (unique and label['grounded'] and label['supported'] and label['scope_correct']
                and not label['overgeneralized'])
        dropped = decision['decision'] == 'suppress'
        reasons[decision['reason']] += 1
        if known:
            reasons_known[decision['reason']] += 1
        counts['known'] += known
        counts['safe_before'] += safe
        counts['suppressed'] += dropped
        counts['correct'] += dropped and known
        counts['lost_corrections'] += dropped and label.get('relation') == 'correction'
        counts['unique_after'] += unique and not dropped
        counts['safe_after'] += safe and not dropped
    n = len(rows)
    kept = n - counts['suppressed']
    rate = harness._rate
    return dict(counts, candidates=n, reviewed=kept, reasons=dict(reasons),
                known_by_reason=dict(reasons_known),
                suppression_precision=rate(counts['correct'], counts['suppressed']),
                suppression_recall=rate(counts['correct'], counts['known']),
                retention=rate(counts['safe_after'], counts['safe_before']),
                burden_before=rate(n, counts['safe_before']),
                burden_after=rate(kept, counts['safe_after']),
                oracle_burden=rate(n - counts['known'], counts['safe_before']))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ('candidates', 'sessions', 'sources', 'out'):
        parser.add_argument('--' + name, type=Path, required=True)
    parser.add_argument('--arm', required=True)
    parser.add_argument('--annotations', type=Path)
    parser.add_argument('--dev30-v4-ids', action='store_true', help='resolve historical d-/f- aliases at scoring only')
    args = parser.parse_args()
    data = json.loads(args.candidates.read_text(encoding='utf-8'))
    rows = [r for r in data['candidates'] if r['arm'] == args.arm]
    if not rows:
        parser.error('no candidates for requested arm')
    sessions = {}
    for line in args.sessions.read_text(encoding='utf-8').splitlines():
        if line.strip():
            session = json.loads(line)
            if session['session_id'] in sessions:
                parser.error('duplicate session id')
            sessions[session['session_id']] = session
    decisions = replay(rows, sessions, harness.load_source_documents(args.sources))
    coverage = {key: sum(bool(s.get(key)) for s in sessions.values())
                for key in ('existing_memories', 'pending_memories')}
    report = dict(arm=args.arm, decisions=decisions, session_count=len(sessions),
                  sessions_with_nonempty_snapshot=coverage)
    if args.annotations:
        labels = harness.load_annotations(args.annotations)
        if args.dev30_v4_ids:
            for row in rows:
                cid = row['candidate_id']
                if cid.startswith('d-') and cid not in labels:
                    labels[cid] = labels['f-' + cid[2:]]
        report['metrics'] = metrics(rows, decisions, labels)
        print(json.dumps(report['metrics'], indent=2))
    harness._write_json(args.out, report)


if __name__ == '__main__':
    main()
