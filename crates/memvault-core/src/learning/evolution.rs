//! Read-only comparisons of reviewed versions. Never widen an action's scope.
#[cfg(test)]
mod tests;
use super::{ActionOverview, VALIDATION_GUARD, describe_action, propose_safeguard};
use crate::compliance::ComplianceStore;
use crate::error::{MemVaultError, Result};
use crate::storage::MemoryStore;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Serialize)]
pub struct Suggestion {
    pub kind: &'static str,
    pub peer_id: Option<String>,
}

fn proven(row: &ActionOverview) -> bool {
    let window = &row.stats.evidence_30d;
    row.stats.useful > 0 && row.stats.harmful == 0 && window.verified >= 3 && window.failed == 0
}

fn revision(row: &ActionOverview) -> Option<String> {
    (matches!(row.status, "active" | "downranked")
        && !row.review_signals.is_empty()
        && !row.rule.contains(VALIDATION_GUARD))
    .then(|| format!("{VALIDATION_GUARD}\n{}", row.rule))
}

/// Bound response size to one representative per suggestion kind and version.
pub fn analyze_actions(rows: &mut [ActionOverview]) {
    let mut findings = vec![BTreeMap::new(); rows.len()];
    let pending: BTreeSet<_> = rows
        .iter()
        .filter_map(|r| r.proposes_supersede_of.as_deref())
        .collect();
    let mut revisions = Vec::with_capacity(rows.len());
    let mut equivalents = BTreeMap::new();
    let mut proven_rules = BTreeMap::new();
    let mut checks: BTreeMap<_, Vec<usize>> = BTreeMap::new();
    for (i, row) in rows.iter().enumerate() {
        revisions.push(if pending.contains(row.id.as_str()) {
            None
        } else {
            revision(row)
        });
        if row.status == "suspended" && row.stats.harmful >= 2 {
            findings[i].insert("retire", None);
        }
        let Some(scope) = &row.scope else { continue };
        if !matches!(row.status, "active" | "downranked") {
            continue;
        }
        let mut pair = |kind, j: usize| {
            findings[i].entry(kind).or_insert(Some(rows[j].id.clone()));
            findings[j].entry(kind).or_insert(Some(row.id.clone()));
        };
        let trigger = (&scope.environment, &scope.task);
        let signature = (
            trigger,
            scope.required.iter().collect::<BTreeSet<_>>(),
            scope.exceptions.iter().collect::<BTreeSet<_>>(),
            &row.rule,
            &row.verification,
        );
        let first = *equivalents
            .entry((&row.namespace, signature.clone()))
            .or_insert(i);
        if first != i {
            pair("duplicate", first);
        }
        if proven(row) {
            let other = *proven_rules.entry(signature).or_insert(i);
            if rows[other].namespace != row.namespace {
                pair("shared", other);
            }
        }
        if let Some(check) = &row.result_check {
            let key = (&row.namespace, trigger, &check.fact);
            // Two conjunctions overlap unless a required fact is forbidden by the other.
            if let Some(opposite) = checks.get(&(key, !check.expected)) {
                for &j in opposite {
                    let Some(peer) = &rows[j].scope else { continue };
                    if !scope.required.iter().any(|k| peer.exceptions.contains(k))
                        && !peer.required.iter().any(|k| scope.exceptions.contains(k))
                    {
                        pair("conflict", j);
                    }
                }
            }
            checks.entry((key, check.expected)).or_default().push(i);
        }
    }
    for ((row, items), preview) in rows.iter_mut().zip(findings).zip(revisions) {
        row.suggestions = items
            .into_iter()
            .map(|(kind, peer_id)| Suggestion { kind, peer_id })
            .collect();
        row.revision_preview = preview;
    }
}

/// Recompute eligibility on submit. The caller supplies the old rule, never a replacement.
pub async fn propose_revision(
    store: &dyn MemoryStore,
    log: &ComplianceStore,
    id: &str,
    snapshot: &str,
    agent: &str,
) -> Result<String> {
    let memory = store.get(id).await?;
    let row = describe_action(&memory, log).await?;
    let stale = || {
        MemVaultError::InvalidInput(
            "revision unavailable or already pending; refresh learned actions".into(),
        )
    };
    if row.rule != snapshot || revision(&row).is_none() {
        return Err(stale());
    }
    propose_safeguard(store, id, snapshot, agent, VALIDATION_GUARD)
        .await?
        .ok_or_else(stale)
}
