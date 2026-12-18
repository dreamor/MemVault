//! Descriptive, fixed delivery cohorts around a verified edit approval.
#[cfg(test)]
mod tests;
use super::{ActionOverview, EvidenceWindow, conditions};
use crate::{
    compliance::ComplianceStore, error::Result, models::Memory, storage::sqlite::SqliteStore,
};
use chrono::{DateTime, Duration, Utc};
use serde::Serialize;
use std::collections::HashMap;

mod reliability;
use reliability::{Reliability, assess};

#[derive(Debug, Clone, Default, Serialize)]
pub(crate) struct ExecutionMetrics {
    pub timed: i64,
    pub mean_ms: Option<f64>,
    pub fingerprinted: i64,
    pub repeats: i64,
}

#[derive(Default)]
pub(crate) struct Interruptions(HashMap<String, Vec<std::ops::Range<DateTime<Utc>>>>);

impl Interruptions {
    pub(crate) fn add(&mut self, id: String, start: &str, end: Option<&str>) {
        let start = start.parse().unwrap_or(DateTime::<Utc>::MIN_UTC);
        let end = end
            .and_then(|s| s.parse().ok())
            .unwrap_or(DateTime::<Utc>::MAX_UTC);
        self.0.entry(id).or_default().push(start..end);
    }

    fn overlaps(&self, id: &str, start: DateTime<Utc>, end: DateTime<Utc>) -> bool {
        start < end
            && self.0.get(id).is_some_and(|ranges| {
                ranges
                    .iter()
                    .any(|r| r.start < end && start < r.end && r.start < r.end)
            })
    }
}

#[derive(Debug, Default, Clone, Serialize)]
pub(crate) struct TaskSummary {
    pub tasks: i64,
    pub first_known: i64,
    pub first_passed: i64,
    pub closed: i64,
    pub succeeded: i64,
    pub retries: i64,
    pub timed_retries: i64,
    pub retry_ms: i64,
}

pub(crate) struct Cohort {
    pub summary: TaskSummary,
    // Verified retries attributed to the window of the repeated delivery.
    pub verified_retries: i64,
    pub identified: i64,
    pub metrics: ExecutionMetrics,
    pub total: EvidenceWindow,
    pub levels: std::collections::BTreeMap<String, EvidenceWindow>,
}

#[derive(Debug, Serialize)]
pub struct DifficultyComparison {
    pub level: String,
    pub before: EvidenceWindow,
    pub after: EvidenceWindow,
    pub delta_pp: f64,
}

#[derive(Debug, Serialize)]
pub struct RevisionAssessment {
    pub reliability: Option<Reliability>,
    pub replacement_id: String,
    pub by_difficulty: Vec<DifficultyComparison>,
    pub previous_id: String,
    pub approved_at: DateTime<Utc>,
    pub observation_end: DateTime<Utc>,
    pub outcome: &'static str,
    pub before: Option<EvidenceWindow>,
    pub after: Option<EvidenceWindow>,
    pub delta_pp: Option<f64>,
}

fn evaluate(
    before: &EvidenceWindow,
    after: &EvidenceWindow,
    complete: bool,
) -> (&'static str, Option<f64>) {
    if !complete {
        return ("observing", None);
    }
    if before.verified < 5 || after.verified < 5 {
        return ("insufficient", None);
    }
    if [before, after]
        .iter()
        .any(|w| 5 * i128::from(w.verified) < 3 * i128::from(w.deliveries))
    {
        return ("low_coverage", None);
    }
    // Compare exact fractions so a change of exactly 20 points is classified consistently.
    let diff = i128::from(before.failed) * i128::from(after.verified)
        - i128::from(after.failed) * i128::from(before.verified);
    let denominator = i128::from(before.verified) * i128::from(after.verified);
    let outcome = if 5 * diff >= denominator {
        "improved"
    } else if 5 * diff <= -denominator {
        "regressed"
    } else {
        "stable"
    };
    (outcome, Some(100.0 * diff as f64 / denominator as f64))
}

/// Only the current head can be rolled back. Do not infer an approval from
/// a generic supersede link, or compare different verification targets.
pub async fn assess_revisions(
    store: &SqliteStore,
    log: &ComplianceStore,
    memories: &[Memory],
    rows: &mut [ActionOverview],
) -> Result<()> {
    let now = Utc::now();
    // A refreshed view must not retain an old chain after a purge or rollback.
    for row in rows.iter_mut() {
        row.assessment = None;
        row.revision_history.clear();
        row.baseline_delta_pp = None;
    }
    let versions: HashMap<_, _> = memories.iter().map(|m| (m.id.as_str(), m)).collect();
    let indices: HashMap<_, _> = rows
        .iter()
        .enumerate()
        .map(|(i, r)| (r.id.clone(), i))
        .collect();
    let replacements: std::collections::HashSet<_> = memories
        .iter()
        .filter_map(|m| m.superseded_by.as_deref())
        .collect();
    if replacements.is_empty() {
        return Ok(());
    }
    let ids = serde_json::to_string(&versions.keys().collect::<Vec<_>>())?;
    let journal = store.revision_journal(&ids)?;
    let pauses = log.action_interruptions(&ids).await?;
    for head in memories
        .iter()
        .filter(|m| m.superseded_by.is_none() && replacements.contains(m.id.as_str()))
    {
        let Some(&index) = indices.get(&head.id) else {
            continue;
        };
        // Each retirement changes the live fingerprint. The next approval's
        // verified before-image is the only trusted input for the older link.
        let mut chain = Vec::new();
        let mut seen = std::collections::HashSet::from([head.id.clone()]);
        let mut cursor = head;
        while let Some((before, at)) = store.verified_predecessor(&journal, &versions, cursor)? {
            if !seen.insert(before.id.clone())
                || !indices.contains_key(&before.id)
                || chain.last().is_some_and(|(_, later)| at >= *later)
            {
                break;
            }
            chain.push((before, at));
            cursor = &chain[chain.len() - 1].0;
        }
        let mut windows = Vec::new();
        for (n, (old, at)) in chain.iter().enumerate() {
            let new = if n == 0 { head } else { &chain[n - 1].0 };
            let week = Duration::days(7);
            let (Some(start), Some(end)) =
                (at.checked_sub_signed(week), at.checked_add_signed(week))
            else {
                break;
            };
            let horizon = at
                .checked_add_signed(Duration::days(28))
                .filter(|h| *h <= now && (n == 0 || chain[n - 1].1 >= *h));
            windows.push((
                old.id.as_str(),
                old.injection_rule_text(),
                start.to_rfc3339(),
                at.to_rfc3339(),
            ));
            windows.push((
                new.id.as_str(),
                new.injection_rule_text(),
                at.to_rfc3339(),
                end.min(now).to_rfc3339(),
            ));
            windows.push((
                new.id.as_str(),
                new.injection_rule_text(),
                end.to_rfc3339(),
                horizon.unwrap_or(end).to_rfc3339(),
            ));
        }
        let mut cohorts = log.action_cohorts(&windows).await?.into_iter();
        let mut history = Vec::new();
        for (n, (old, at)) in chain.iter().enumerate() {
            let new = if n == 0 { head } else { &chain[n - 1].0 };
            let week = Duration::days(7);
            let (Some(start), Some(end)) =
                (at.checked_sub_signed(week), at.checked_add_signed(week))
            else {
                break;
            };
            let (Some(before), Some(mut after), Some(follow)) =
                (cohorts.next(), cohorts.next(), cohorts.next())
            else {
                break;
            };
            let mut result = RevisionAssessment {
                reliability: None,
                replacement_id: new.id.clone(),
                previous_id: old.id.clone(),
                approved_at: *at,
                observation_end: end,
                outcome: "incomparable",
                before: None,
                after: None,
                delta_pp: None,
                by_difficulty: Vec::new(),
            };
            let current = &rows[indices[&new.id]];
            let previous = &rows[indices[&old.id]];
            if (n == 0 && !matches!(current.status, "active" | "downranked" | "suspended"))
                || current.paused
                || previous.paused
                || *at > now
            {
                result.outcome = "inactive";
            } else if (n > 0 && chain[n - 1].1 < end)
                || chain
                    .get(n + 1)
                    .is_some_and(|(_, earlier)| *earlier > start)
            {
                result.outcome = "short_window";
            } else if old.namespace != new.namespace
                || conditions(old).ne(conditions(new))
                || previous.rule == current.rule
                || previous.evidence_kind.is_none()
                || previous.evidence_kind != current.evidence_kind
                || previous.result_check != current.result_check
            {
                result.outcome = "incomparable";
            } else if pauses.overlaps(&old.id, start, *at)
                || pauses.overlaps(&new.id, *at, end.min(now))
            {
                result.outcome = "pause_interrupted";
            } else if journal.interruptions.overlaps(&old.id, start, *at)
                || journal.interruptions.overlaps(&new.id, *at, end.min(now))
            {
                result.outcome = "interrupted";
            } else {
                (result.outcome, result.delta_pp) =
                    evaluate(&before.total, &after.total, now >= end);
                if let Some(raw) = result.delta_pp
                    && let Some(horizon) = at.checked_add_signed(Duration::days(28))
                {
                    let (later, status) = if n > 0 && chain[n - 1].1 < horizon {
                        (None, "replaced")
                    } else if pauses.overlaps(&new.id, end, horizon.min(now)) {
                        (None, "pause_interrupted")
                    } else if journal
                        .interruptions
                        .overlaps(&new.id, end, horizon.min(now))
                    {
                        (None, "interrupted")
                    } else if now < horizon {
                        (None, "pending")
                    } else {
                        (Some(follow), "complete")
                    };
                    result.reliability = Some(assess(
                        &before,
                        &after,
                        later.as_ref(),
                        status,
                        raw,
                        current.stats.harmful > 0 || !current.review_signals.is_empty(),
                    ));
                }
                for (level, a) in before.levels {
                    if let Some(b) = after.levels.remove(&level)
                        && let (_, Some(delta_pp)) = evaluate(&a, &b, now >= end)
                    {
                        result.by_difficulty.push(DifficultyComparison {
                            level,
                            before: a,
                            after: b,
                            delta_pp,
                        });
                    }
                }
                result.before = Some(before.total);
                result.after = Some(after.total);
            }
            history.push(result);
        }
        // Compare endpoints directly: adjacent steps can have different
        // delivery cohorts, so adding percentage-point changes is incorrect.
        if history.len() > 1
            && history.iter().all(|r| r.delta_pp.is_some())
            && let Some(first) = history.last().and_then(|r| r.before.as_ref())
            && let Some(last) = history.first().and_then(|r| r.after.as_ref())
        {
            rows[index].baseline_delta_pp = evaluate(first, last, true).1;
        }
        let mut steps = history.into_iter();
        rows[index].assessment = steps.next();
        rows[index].revision_history = steps.collect();
    }
    Ok(())
}
