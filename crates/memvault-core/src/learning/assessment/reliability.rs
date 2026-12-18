//! Fixed pre-edit mix. These are descriptive bounds, not causal estimates.
#[cfg(test)]
mod tests;
use super::{Cohort, ExecutionMetrics, evaluate};
use serde::Serialize;

#[derive(Debug, Serialize)]
pub struct Estimate {
    delta_pp: f64,
    low_pp: Option<f64>,
    high_pp: Option<f64>,
}

#[derive(Debug, Serialize)]
pub struct Window {
    task_summary: super::TaskSummary,
    verified: i64,
    unrated: i64,
    matched: i64,
    metrics: ExecutionMetrics,
}

#[derive(Debug, Serialize)]
pub struct Reliability {
    task_retries: i64,
    unidentified: i64,
    before: Window,
    after: Window,
    adjusted: Option<Estimate>,
    follow_up: Option<Window>,
    sustained: Option<Estimate>,
    follow_status: &'static str,
    reversed: bool,
    advice: &'static str,
    reason: &'static str,
}

fn window(c: &Cohort, matched: i64) -> Window {
    let verified = c.total.verified;
    let mut metrics = c.metrics.clone();
    if metrics.timed < 5 || metrics.timed * 5 < verified * 3 {
        metrics.mean_ms = None;
    }
    Window {
        task_summary: c.summary.clone(),
        verified,
        matched,
        unrated: verified - c.levels.values().map(|v| v.verified).sum::<i64>(),
        metrics,
    }
}

fn compare(base: &Cohort, other: &Cohort) -> (Window, Window, Option<Estimate>) {
    let mut a = 0;
    let mut b = 0;
    let mut weighted = 0.0;
    let mut squares = 0.0;
    for (level, old) in &base.levels {
        if let Some(new) = other.levels.get(level)
            && let (_, Some(delta)) = evaluate(old, new, true)
        {
            a += old.verified;
            b += new.verified;
            let n = old.verified as f64;
            weighted += n * delta;
            squares += n * n * (1.0 / n + 1.0 / new.verified as f64);
        }
    }
    let before = window(base, a);
    let after = window(other, b);
    // Never silently drop a rated baseline stratum or reweight it in follow-up.
    let estimate = (evaluate(&base.total, &other.total, true).1.is_some()
        && a == before.verified - before.unrated
        && 5 * a >= 4 * before.verified
        && 5 * b >= 4 * after.verified)
        .then(|| {
            let delta_pp = weighted / a as f64;
            // Two-sided 95% Hoeffding bound for independent weighted runs.
            let radius = 100.0 * (40_f64.ln() * squares / 2.0).sqrt() / a as f64;
            Estimate {
                delta_pp,
                low_pp: Some((delta_pp - radius).max(-100.0)),
                high_pp: Some((delta_pp + radius).min(100.0)),
            }
        });
    (before, after, estimate)
}

fn advise(
    first: Option<&Estimate>,
    later: Option<&Estimate>,
    concern: bool,
) -> (&'static str, &'static str) {
    let Some(first) = first else {
        return ("observe", "mix_gap");
    };
    let decline = |e: &Estimate| e.high_pp.is_some_and(|v| v < 0.0) && e.delta_pp <= -20.0;
    let gain = |e: &Estimate| e.low_pp.is_some_and(|v| v > 0.0) && e.delta_pp >= 20.0;
    if decline(first) && later.is_some_and(decline) {
        return ("review_rollback", "persistent_drop");
    }
    if first.high_pp.is_some_and(|v| v < 0.0)
        || later.is_some_and(|e| e.high_pp.is_some_and(|v| v < 0.0))
    {
        return ("revise", "decline");
    }
    if concern {
        return ("revise", "review_signal");
    }
    if gain(first) && later.is_some_and(gain) {
        return ("keep", "persistent_gain");
    }
    if gain(first) && later.is_none() {
        return ("observe", "await_follow");
    }
    ("observe", "uncertain")
}

pub(super) fn assess(
    base: &Cohort,
    post: &Cohort,
    later: Option<&Cohort>,
    status: &'static str,
    raw: f64,
    concern: bool,
) -> Reliability {
    let (before, after, mut adjusted) = compare(base, post);
    let (follow_up, mut sustained) = match later {
        Some(c) => {
            let (_, w, e) = compare(base, c);
            (Some(w), e)
        }
        None => (None, None),
    };
    // A retry can occur in another difficulty, version or observation period.
    // Preserve descriptive deltas, but do not present correlated runs as independent.
    let mut retries = 0;
    let mut missing = 0;
    for cohort in [Some(base), Some(post), later].into_iter().flatten() {
        retries += cohort.verified_retries;
        missing += cohort.total.verified - cohort.identified;
    }
    let (advice, reason) = if retries > 0 || missing > 0 {
        for e in [&mut adjusted, &mut sustained].into_iter().flatten() {
            e.low_pp = None;
            e.high_pp = None;
        }
        if concern {
            ("revise", "review_signal")
        } else if retries > 0 {
            ("observe", "task_retries")
        } else {
            ("observe", "task_unknown")
        }
    } else {
        advise(adjusted.as_ref(), sustained.as_ref(), concern)
    };
    Reliability {
        task_retries: retries,
        unidentified: missing,
        before,
        after,
        follow_up,
        reversed: adjusted.as_ref().is_some_and(|e| e.delta_pp * raw < 0.0),
        follow_status: if later.is_some() && sustained.is_none() {
            "insufficient"
        } else {
            status
        },
        adjusted,
        sustained,
        advice,
        reason,
    }
}
