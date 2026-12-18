use super::*;
use crate::learning::propose_action;
use crate::models::{Memory, SourceAgent};
use crate::storage::sqlite::SqliteStore;

fn rule(project: &str, trigger: &str, expected: bool) -> Memory {
    let mut m = propose_action(project, &format!("When running build in ci with {trigger}, always verify result unit_tests_passed is {expected}."), SourceAgent { id: "fixture".into(), agent_type: "test".into(), session_id: None }).unwrap();
    m.human_reviewed = true;
    m
}

#[tokio::test]
async fn overlapping_checks_and_exact_duplicates_only_compare_live_versions() {
    let log = ComplianceStore::new(":memory:").unwrap();
    let mut rows = Vec::new();
    for m in [
        rule("A", "changes unless draft", true),
        rule("A", "changes unless draft", true),
        rule("A", "draft", false),
        rule("A", "release", false),
        rule("B", "release", true),
        rule("A", "changes", false),
    ] {
        rows.push(describe_action(&m, &log).await.unwrap());
    }
    rows[5].status = "paused";
    analyze_actions(&mut rows);
    for row in &rows[..2] {
        assert_eq!(row.suggestions.len(), 2);
        assert_eq!(row.suggestions[0].kind, "conflict");
        assert_eq!(row.suggestions[0].peer_id.as_ref(), Some(&rows[3].id));
        assert_eq!(row.suggestions[1].kind, "duplicate");
    }
    for i in [2, 4, 5] {
        assert!(rows[i].suggestions.is_empty());
    }
    assert!(rows.iter().all(|r| r.revision_preview.is_none()));
}

#[tokio::test]
async fn shared_template_needs_two_independently_proven_projects() {
    let log = ComplianceStore::new(":memory:").unwrap();
    let mut rows = Vec::new();
    for project in ["A", "B"] {
        let mut row = describe_action(&rule(project, "changes", true), &log)
            .await
            .unwrap();
        row.stats.evidence_30d = crate::learning::EvidenceWindow::new(3, 3, 0);
        rows.push(row);
    }
    rows[0].stats.useful = 1;
    analyze_actions(&mut rows);
    assert!(rows.iter().all(|r| r.suggestions.is_empty()));
    rows[1].stats.useful = 1;
    analyze_actions(&mut rows);
    assert!(rows.iter().all(|r| r.suggestions[0].kind == "shared"));
    rows[1].stats.harmful = 2;
    rows[1].status = "suspended";
    analyze_actions(&mut rows);
    assert_eq!(rows[1].suggestions[0].kind, "retire");
    assert!(rows[0].suggestions.is_empty());
}

#[tokio::test]
async fn revision_requires_current_signal_and_stays_pending() {
    let store = SqliteStore::in_memory().unwrap();
    let log = ComplianceStore::new(":memory:").unwrap();
    let m = store.save(rule("A", "changes", true)).await.unwrap();
    let submit = |text| propose_revision(&store, &log, &m.id, text, "reviewer");
    assert!(submit(&m.content).await.is_err());
    for n in 0..2 {
        let event = log
            .record_injection_with_snapshot(
                &format!("learn:{n}"),
                &m.id,
                &m.priority,
                "agent",
                Some(&m.content),
            )
            .await
            .unwrap();
        log.save_action_result("agent", &event, "failed", None, Some("same"), (None, None))
            .await
            .unwrap();
    }
    let mut rows = vec![describe_action(&m, &log).await.unwrap()];
    analyze_actions(&mut rows);
    assert!(store.list_pending(None, 10, 0).await.unwrap().is_empty());
    assert!(submit("stale").await.is_err());
    let id = submit(&m.content).await.unwrap();
    let draft = store.get(&id).await.unwrap();
    assert!(!draft.human_reviewed);
    assert_eq!(Some(&draft.content), rows[0].revision_preview.as_ref());
    assert_eq!(draft.tags, m.tags);
    assert!(store.get(&m.id).await.unwrap().superseded_by.is_none());
    assert!(submit(&m.content).await.is_err());
    rows.push(describe_action(&draft, &log).await.unwrap());
    analyze_actions(&mut rows);
    assert!(rows[0].revision_preview.is_none());
}
