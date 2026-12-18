use super::*;
use crate::learning::{VALIDATION_GUARD, describe_action, propose_action, set_paused};
use crate::models::SourceAgent;
use crate::proposal::{EditField, approve, propose_text_edit, revert_approval};
use crate::storage::MemoryStore;

#[tokio::test]
async fn pause_intervals_are_half_open_idempotent_and_erased() {
    let log = ComplianceStore::new(":memory:").unwrap();
    let start = Utc::now() - Duration::days(1);
    let end = start + Duration::days(2);
    for paused in [true, true, false, false] {
        log.set_action_pause("a", paused).await.unwrap();
    }
    let ids = r#"["a"]"#;
    let history = log.action_interruptions(ids).await.unwrap();
    assert_eq!(history.0["a"].len(), 1);
    let r = &history.0["a"][0];
    assert!(history.overlaps("a", start, end));
    assert!(!history.overlaps("a", start, r.start));
    assert!(!history.overlaps("a", r.end, end));
    log.set_action_pause("a", true).await.unwrap();
    log.purge_memory("a").await.unwrap();
    assert!(log.action_interruptions(ids).await.unwrap().0.is_empty());
    assert!(!log.action_paused("a").await.unwrap());
}

#[test]
fn outcome_gates_and_exact_boundaries() {
    let w = EvidenceWindow::new;
    let baseline = w(10, 10, 2);
    assert_eq!(evaluate(&baseline, &w(5, 5, 0), false), ("observing", None));
    assert_eq!(
        evaluate(&baseline, &w(4, 4, 0), true),
        ("insufficient", None)
    );
    assert_eq!(
        evaluate(&w(11, 6, 0), &baseline, true),
        ("low_coverage", None)
    );
    assert_eq!(
        evaluate(&baseline, &w(10, 6, 0), true),
        ("improved", Some(20.0))
    );
    assert_eq!(
        evaluate(&baseline, &w(5, 5, 2), true),
        ("regressed", Some(-20.0))
    );
    assert_eq!(
        evaluate(&baseline, &w(10, 10, 3), true),
        ("stable", Some(-10.0))
    );
}

async fn view(store: &SqliteStore, log: &ComplianceStore) -> Vec<ActionOverview> {
    let memories = store.list_actions().await.unwrap();
    let mut rows = Vec::new();
    for m in &memories {
        rows.push(describe_action(m, log).await.unwrap());
    }
    assess_revisions(store, log, &memories, &mut rows)
        .await
        .unwrap();
    rows
}

#[tokio::test]
async fn only_verified_current_approvals_are_compared() {
    let store = SqliteStore::in_memory().unwrap();
    let log = ComplianceStore::new(":memory:").unwrap();
    let source = SourceAgent {
        id: "reviewer".into(),
        agent_type: "test".into(),
        session_id: None,
    };
    let mut rule = propose_action(
        "Studio",
        "Next time after editing this, run integration tests.",
        source.clone(),
    )
    .unwrap();
    rule.human_reviewed = true;
    let old = store.save(rule).await.unwrap();
    for (text, expected) in [
        (format!("{VALIDATION_GUARD}\n{}", old.content), "observing"),
        (
            "Next time after editing this, run unit tests.".to_string(),
            "incomparable",
        ),
    ] {
        let id = propose_text_edit(
            &store,
            &old.id,
            &old.content,
            &text,
            EditField::Content,
            source.clone(),
        )
        .await
        .unwrap()
        .proposal_id;
        assert!(
            view(&store, &log)
                .await
                .iter()
                .all(|r| r.assessment.is_none())
        );
        approve(&store, &id).await.unwrap();
        let rows = view(&store, &log).await;
        let assessment = rows.iter().find_map(|r| r.assessment.as_ref()).unwrap();
        assert_eq!(assessment.outcome, expected);
        assert_eq!(assessment.previous_id, old.id);
        assert!(assessment.delta_pp.is_none());
        if expected == "observing" {
            assert_eq!(assessment.after.as_ref().unwrap().deliveries, 0);
            set_paused(&store.get(&id).await.unwrap(), &log, true)
                .await
                .unwrap();
            assert_eq!(
                view(&store, &log)
                    .await
                    .iter()
                    .find_map(|r| r.assessment.as_ref())
                    .unwrap()
                    .outcome,
                "inactive"
            );
        }
        revert_approval(&store, &id).await.unwrap();
        assert!(
            view(&store, &log)
                .await
                .iter()
                .all(|r| r.assessment.is_none())
        );
    }
}
