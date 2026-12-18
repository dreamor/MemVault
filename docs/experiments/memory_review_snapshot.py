"""Pure pre-session reconstruction and advisory ranking for offline fixtures."""
from datetime import datetime, timezone
from math import hypot, isfinite, fsum

from memory_review_increment import _has_negation


def instant(value):
    stamp = datetime.fromisoformat(value.replace('Z', '+00:00'))
    if stamp.utcoffset() is None:
        raise ValueError('timestamp requires a timezone')
    return stamp.astimezone(timezone.utc)


def snapshot(versions, session, at, earliest, allow_global=False):
    if at is None or earliest is None or at <= earliest:
        return None
    visible = []
    for chain in versions.values():
        # A before-image is valid at the exact instant of replacement.
        candidates = ((end or datetime.max.replace(tzinfo=timezone.utc), row)
                      for end, row in chain if end is None or end >= at)
        _, row = min(candidates, key=lambda pair: pair[0], default=(None, None))
        if not row or row.get('visibility') != 'scoped':
            continue
        namespace = row.get('namespace')
        if not namespace or namespace.startswith('import:'):
            continue
        if not (allow_global if namespace == 'global' else namespace == session.get('namespace')):
            continue
        if row.get('archived_at') or row.get('superseded_by') or row.get('proposes_supersede_of'):
            continue
        if row.get('source_session_id') == session.get('session_id'):
            continue
        if instant(row['created_at']) >= at or instant(row['updated_at']) > at:
            continue
        if row.get('expires_at') and instant(row['expires_at']) <= at:
            continue
        visible.append(row)
    return visible


def negative(value):
    return _has_negation(value) or "不必" in value


def nearest(candidate, rows, vectors):
    text = candidate['content']
    vector = vectors[text]
    hits = []
    best = 0.0
    for row in rows:
        other = row['content']
        target = vectors[other]
        norm = hypot(*vector) * hypot(*target)
        if not norm or not isfinite(norm) or len(vector) != len(target):
            continue
        score = fsum(a * b for a, b in zip(vector, target)) / norm
        best = max(best, score)
        if score < .80:
            continue
        if negative(text) != negative(other):
            hint = 'check_conflict'
        elif (candidate.get('relation_to_existing') or {}).get('type') == 'correction':
            hint = 'check_update'
        else:
            hint = 'check_duplicate'
        hits.append(dict(target_id=row['id'], similarity=score, hint=hint,
                         pool='reviewed' if row.get('human_reviewed') else 'inbox'))
    return sorted(hits, key=lambda hit: (-hit['similarity'], hit['target_id']))[:3], best
