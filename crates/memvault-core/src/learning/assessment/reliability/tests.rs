use super::*;
use crate::learning::EvidenceWindow;

fn cohort(groups: &[(&str, i64, i64)], missing: i64) -> Cohort {
    let n = groups.iter().map(|g| g.1).sum::<i64>() + missing;
    Cohort {
        total: EvidenceWindow::new(n, n, groups.iter().map(|g| g.2).sum()),
        levels: groups
            .iter()
            .map(|&(k, n, f)| (k.into(), EvidenceWindow::new(n, n, f)))
            .collect(),
        metrics: Default::default(),
        summary: Default::default(),
        identified: n,
        verified_retries: 0,
    }
}

#[test]
fn mix_shift_can_reverse_raw_trend() {
    let a = cohort(&[("easy", 90, 9), ("hard", 10, 9)], 0);
    let b = cohort(&[("easy", 10, 0), ("hard", 90, 63)], 0);
    let r = assess(&a, &b, None, "pending", -45.0, false);
    assert!(r.reversed);
    assert!((r.adjusted.unwrap().delta_pp - 11.0).abs() < 1e-8);
    assert_eq!(r.advice, "observe");
}

#[test]
fn sparse_unknown_and_missing_baseline_levels_abstain() {
    let few = cohort(&[("hard", 5, 2)], 0);
    let all = cohort(&[("hard", 5, 0)], 0);
    let later = cohort(&[("hard", 5, 0)], 0);
    let r = assess(&few, &all, Some(&later), "complete", 40.0, false);
    assert!(r.adjusted.unwrap().low_pp.unwrap() < 0.0);
    assert_eq!(r.advice, "observe");
    let a = cohort(&[("easy", 95, 0), ("hard", 5, 0)], 0);
    let b = cohort(&[("easy", 100, 0)], 0);
    assert!(compare(&a, &b).2.is_none());
    assert!(compare(&b, &cohort(&[("easy", 80, 0)], 20)).2.is_some());
    assert!(compare(&b, &cohort(&[("easy", 79, 0)], 21)).2.is_none());
    assert!(compare(&b, &cohort(&[], 10)).2.is_none());
}

#[test]
fn retries_and_missing_ids_remove_bounds_not_observed_deltas() {
    let a = cohort(&[("hard", 20, 20)], 0);
    let mut b = cohort(&[("hard", 20, 0)], 0);
    let mut later = cohort(&[("hard", 20, 0)], 0);
    later.verified_retries = 20;
    let r = assess(&a, &b, Some(&later), "complete", 100.0, false);
    assert_eq!(r.task_retries, 20);
    assert_eq!(r.advice, "observe");
    assert_eq!(r.adjusted.unwrap().delta_pp, 100.0);
    assert!(r.sustained.unwrap().low_pp.is_none());
    assert_eq!(
        assess(&a, &b, None, "interrupted", 100.0, false).task_retries,
        0
    );
    b.identified = 0;
    let r = assess(&a, &b, None, "pending", 100.0, false);
    assert_eq!(r.unidentified, 20);
    assert_eq!(r.reason, "task_unknown");
    assert!(r.adjusted.unwrap().high_pp.is_none());
}

#[test]
fn sustained_decisions_require_two_supported_windows() {
    let low = cohort(&[("easy", 200, 180)], 0);
    let mid = cohort(&[("easy", 200, 100)], 0);
    let high = cohort(&[("easy", 200, 20)], 0);
    let high_later = cohort(&[("easy", 200, 20)], 0);
    let low_later = cohort(&[("easy", 200, 180)], 0);
    let check = |a, b, c, concern| assess(a, b, c, "complete", 0.0, concern).advice;
    assert_eq!(check(&mid, &high, Some(&high_later), false), "keep");
    assert_eq!(check(&mid, &high, Some(&high_later), true), "revise");
    assert_eq!(check(&mid, &high, None, false), "observe");
    assert_eq!(check(&mid, &high, Some(&low_later), false), "revise");
    assert_eq!(check(&mid, &low, None, false), "revise");
    assert_eq!(
        check(&mid, &low, Some(&low_later), false),
        "review_rollback"
    );
}
