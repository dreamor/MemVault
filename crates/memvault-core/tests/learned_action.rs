use memvault_core::compliance::{ComplianceStore, EffectivenessVerdict::*};
use memvault_core::learning::{TaskState, select_action};
use memvault_core::models::{Memory, MemoryType, NEEDS_REVISION_TAG, Priority, SourceAgent};
use memvault_core::router::MemoryRouter;
use memvault_core::storage::{MemoryStore, sqlite::SqliteStore};
use std::sync::Arc;

#[tokio::test]
async fn management_reads_are_inert_and_pause_is_independent_of_review() {
    use memvault_core::learning::{describe_action, set_paused};
    let store = Arc::new(SqliteStore::in_memory().unwrap());
    let router = MemoryRouter::new(store.clone());
    let log = ComplianceStore::new(":memory:").unwrap();
    let mut ordinary = rule("other");
    ordinary.tags.clear();
    let other = store.save(ordinary).await.unwrap();
    assert!(set_paused(&other, &log, true).await.is_err());
    let mut m = rule("format");
    m.human_reviewed = false;
    let row = store.save(m).await.unwrap();
    assert_eq!(store.list_actions().await.unwrap().len(), 1);
    assert_eq!(describe_action(&row, &log).await.unwrap().status, "pending");
    assert!(set_paused(&row, &log, true).await.is_err());
    memvault_core::proposal::approve(store.as_ref(), &row.id)
        .await
        .unwrap();
    let row = store.get(&row.id).await.unwrap();
    set_paused(&row, &log, true).await.unwrap();
    assert!(
        select_action(&router, &log, "fixture", &task())
            .await
            .unwrap()
            .is_none()
    );
    let view = describe_action(&row, &log).await.unwrap();
    assert_eq!(view.status, "paused");
    assert_eq!(view.stats.evidence_30d.deliveries, 0);
    assert_eq!(view.scope.unwrap().exceptions, ["draft"]);
    set_paused(&row, &log, false).await.unwrap();
    assert!(
        select_action(&router, &log, "fixture", &task())
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(
        describe_action(&row, &log)
            .await
            .unwrap()
            .stats
            .evidence_30d
            .deliveries,
        1
    );
    set_paused(&row, &log, true).await.unwrap();
    log.purge_memory(&row.id).await.unwrap();
    assert_eq!(describe_action(&row, &log).await.unwrap().status, "active");
}

#[test]
fn extract_only_explicit_bilingual_corrections() {
    use memvault_core::learning::propose_action;
    let propose = |s| propose_action("Studio", s, rule("label").source_agent);
    assert!(
        propose("When running filter in ci with changes, always drop only null values.").is_some()
    );
    assert!(
        propose("When running filter in ci with changes, always apply only on weekends.").is_none()
    );
    for text in [
        "When running label in print with barcode unless draft, always use uppercase.",
        "在print环境运行label时，如果barcode且不是draft，始终使用大写。",
    ] {
        let mut m = propose(text).unwrap();
        assert_eq!(m.content, text);
        assert!(m.ai_generated && !m.human_reviewed);
        assert!(
            m.tags
                .contains(&"learn:print:label:+barcode:-draft".to_string())
        );
        assert!(!task().allows(&m));
        m.human_reviewed = true;
        assert!(task().allows(&m));
    }
    for text in [
        "When running label in print with barcode, always apply if approved.",
        "When running label in print with barcode unless barcode, always apply.",
        "When running label in print with barcode, always apply?",
        "在print环境运行label时，如果barcode，始终使用大写，除非是草稿。",
        "Maybe always apply.",
        "When running label in print with barcode, always apply.\nOther text",
    ] {
        assert!(propose(text).is_none(), "{text}");
    }
}

#[tokio::test]
async fn implicit_correction_requires_context_and_verified_feedback() {
    use memvault_core::learning::{feedback, propose_action};
    let store = Arc::new(SqliteStore::in_memory().unwrap());
    let router = MemoryRouter::new(store.clone());
    let log = ComplianceStore::new(":memory:").unwrap();
    for sentence in [
        "下次改完这里不要跑集成测试",
        "以后改完这里记得跑集成测试吗？",
        "This time run unit tests.",
    ] {
        assert!(propose_action("Studio", sentence, rule("a").source_agent).is_none());
    }
    let text = "又犯这个错误了，以后改完这里记得跑集成测试";
    let draft = propose_action("Studio", text, rule("a").source_agent).unwrap();
    let original = store.save(draft).await.unwrap();
    let mut state: TaskState = serde_json::from_str(
        r#"{"project":"Studio","environment":"local","task":"edit","facts":{"changes":true}}"#,
    )
    .unwrap();
    memvault_core::proposal::approve(store.as_ref(), &original.id)
        .await
        .unwrap();
    assert!(
        select_action(&router, &log, "fixture", &state)
            .await
            .unwrap()
            .is_none()
    );
    state.facts.insert("same_context".into(), Some(true));
    let pick = || select_action(&router, &log, "fixture", &state);
    let first = pick().await.unwrap().unwrap();
    assert!(first.verification.contains("integration tests"));
    assert!(
        feedback(
            store.as_ref(),
            &log,
            "fixture",
            &first.event_id,
            Useful,
            Some("failed"),
            None
        )
        .await
        .is_err()
    );
    let retry = feedback(
        store.as_ref(),
        &log,
        "fixture",
        &first.event_id,
        Neutral,
        Some("failed"),
        None,
    )
    .await
    .unwrap();
    assert_eq!(retry.next_step, "correct_then_recheck");
    let mut proposal = None;
    for index in 0..2 {
        let selected = pick().await.unwrap().unwrap();
        let result = feedback(
            store.as_ref(),
            &log,
            "fixture",
            &selected.event_id,
            Harmful,
            Some("failed"),
            Some("failed_validation"),
        )
        .await
        .unwrap();
        assert_eq!(result.next_step, "stop_and_review");
        assert_eq!(result.proposal_id.is_some(), index == 1);
        proposal = result.proposal_id;
    }
    assert!(pick().await.unwrap().is_none());
    let proposal = proposal.unwrap();
    let revision = store.get(&proposal).await.unwrap();
    assert!(!revision.human_reviewed);
    assert_eq!(
        revision.proposes_supersede_of.as_deref(),
        Some(original.id.as_str())
    );
    assert_eq!(store.get(&original.id).await.unwrap().content, text);
    memvault_core::proposal::approve(store.as_ref(), &proposal)
        .await
        .unwrap();
    let revised = pick().await.unwrap().unwrap();
    assert_eq!(revised.memory_id, proposal);
    assert!(revised.rule.contains("regression test"));
    assert!(revised.verification.contains("integration tests"));
}

#[tokio::test]
async fn conflicting_or_stale_evidence_never_rewrites_a_rule() {
    use memvault_core::learning::feedback;
    for stale in [false, true] {
        let store = Arc::new(SqliteStore::in_memory().unwrap());
        let router = MemoryRouter::new(store.clone());
        let log = ComplianceStore::new(":memory:").unwrap();
        let mut original = store.save(rule("label format")).await.unwrap();
        for index in 0..2 {
            let event = select_action(&router, &log, "fixture", &task())
                .await
                .unwrap()
                .unwrap();
            if stale && index == 1 {
                original.content = "corrected label format".into();
                store.update(original.clone()).await.unwrap();
            }
            let cause = if stale || index == 0 {
                "wrong_scope"
            } else {
                "failed_validation"
            };
            let response = feedback(
                store.as_ref(),
                &log,
                "fixture",
                &event.event_id,
                Harmful,
                Some("failed"),
                Some(cause),
            )
            .await
            .unwrap();
            assert!(response.proposal_id.is_none());
        }
        assert!(store.list_pending(None, 10, 0).await.unwrap().is_empty());
        assert_eq!(
            select_action(&router, &log, "fixture", &task())
                .await
                .unwrap()
                .is_some(),
            stale
        );
    }
}

const CHECK: &str =
    "When running label in print with barcode unless draft, always verify result readable is true.";
const OPPOSITE: &str = "在print环境运行label时，如果barcode且不是draft，始终验证结果readable为假。";

#[tokio::test]
async fn compiled_actions_fail_closed_on_conflicting_results() {
    let store = Arc::new(SqliteStore::in_memory().unwrap());
    let router = MemoryRouter::new(store.clone());
    let log = ComplianceStore::new(":memory:").unwrap();
    for text in [CHECK, OPPOSITE] {
        let mut draft =
            memvault_core::learning::propose_action("Studio", text, rule("a").source_agent)
                .unwrap();
        draft.human_reviewed = true;
        store.save(draft).await.unwrap();
    }
    let err = select_action(&router, &log, "fixture", &task())
        .await
        .unwrap_err();
    assert!(err.to_string().contains("conflicting result requirements"));
    let mut unknown = task();
    unknown.facts.remove("draft");
    assert!(
        select_action(&router, &log, "fixture", &unknown)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn verification_uses_delivery_snapshot_and_never_trusts_manual_success() {
    use memvault_core::learning::{Verification, feedback, verify_feedback};
    let store = Arc::new(SqliteStore::in_memory().unwrap());
    let router = MemoryRouter::new(store.clone());
    let log = ComplianceStore::new(":memory:").unwrap();
    let mut memory = store.save(rule(CHECK)).await.unwrap();
    let state = task();
    let pick = || select_action(&router, &log, "fixture", &state);
    for (value, expected) in [
        (Some(true), "passed"),
        (None, "unknown"),
        (Some(false), "failed"),
    ] {
        let event = pick().await.unwrap().unwrap();
        let spec = event.result_check.unwrap();
        assert_eq!(spec.fact, "readable");
        assert!(spec.expected);
        assert!(
            log.action_feedback("fixture", &event.event_id, Useful)
                .await
                .is_err()
        );
        assert!(
            feedback(
                store.as_ref(),
                &log,
                "fixture",
                &event.event_id,
                Useful,
                Some("passed"),
                None
            )
            .await
            .is_err()
        );
        let flags = [("readable".to_owned(), value)].into();
        let send = |verdict| {
            verify_feedback(
                store.as_ref(),
                &log,
                "fixture",
                &event.event_id,
                verdict,
                Verification {
                    observed: Some(&flags),
                    check: None,
                },
                None,
            )
        };
        if expected != "passed" {
            assert!(send(Useful).await.is_err());
        }
        assert_eq!(
            send(Neutral).await.unwrap().check.as_deref(),
            Some(expected)
        );
        assert!(send(Neutral).await.is_err());
    }
    let event = pick().await.unwrap().unwrap();
    assert_eq!(
        (
            event.stats.reports,
            event.stats.passed,
            event.stats.failed,
            event.stats.unknown
        ),
        (3, 1, 1, 1)
    );
    memory.content = OPPOSITE.into();
    store.update(memory).await.unwrap();
    let flags = [("readable".to_owned(), Some(true))].into();
    let result = verify_feedback(
        store.as_ref(),
        &log,
        "fixture",
        &event.event_id,
        Useful,
        Verification {
            observed: Some(&flags),
            check: None,
        },
        None,
    )
    .await
    .unwrap();
    assert_eq!(result.check.as_deref(), Some("passed"));
    let changed = pick().await.unwrap().unwrap();
    assert_eq!(changed.stats.reports, 0);
    assert!(!changed.result_check.unwrap().expected);
}

#[tokio::test]
async fn execution_evidence_is_agent_bound_and_separate_from_effectiveness() {
    use memvault_core::learning::{ExecutionReport, feedback, record_evidence};
    let store = Arc::new(SqliteStore::in_memory().unwrap());
    let router = MemoryRouter::new(store.clone());
    let log = ComplianceStore::new(":memory:").unwrap();
    store
        .save(rule(&CHECK.replace("readable", "unit_tests_passed")))
        .await
        .unwrap();
    let state = task();
    let pick = || select_action(&router, &log, "fixture", &state);
    let first = pick().await.unwrap().unwrap();
    assert_eq!(first.evidence_kind, Some("unit"));
    assert_eq!(first.stats.evidence_30d.coverage, None);
    let report = |kind: &str, exit_code, passed, failed| ExecutionReport {
        task_success: None,
        duration_ms: None,
        kind: kind.into(),
        exit_code,
        passed,
        failed,
    };
    let send = |r| record_evidence(&log, "fixture", &first.event_id, r);
    let fail = || report("unit", Some(0), Some(1), Some(1));
    assert!(
        record_evidence(&log, "other", &first.event_id, fail())
            .await
            .is_err()
    );
    assert!(
        send(report("integration", Some(0), Some(1), Some(0)))
            .await
            .is_err()
    );
    for r in [
        report("unit", None, Some(1), Some(0)),
        report("unit", Some(0), Some(0), Some(0)),
        report("unit", Some(0), None, Some(0)),
    ] {
        let result = send(r).await.unwrap();
        assert_eq!(result.check, "unknown");
        assert!(!result.recorded);
    }
    let (a, b) = tokio::join!(send(fail()), send(fail()));
    assert_ne!(a.is_ok(), b.is_ok());
    let next = pick().await.unwrap().unwrap();
    assert_eq!((next.stats.reports, next.stats.harmful), (0, 0));
    assert_eq!(next.stats.evidence_30d.pass_rate, Some(0.0));
    assert!(!next.downranked);
    assert!(
        feedback(
            store.as_ref(),
            &log,
            "fixture",
            &first.event_id,
            Useful,
            None,
            None
        )
        .await
        .is_err()
    );
    assert!(
        feedback(
            store.as_ref(),
            &log,
            "fixture",
            &first.event_id,
            Neutral,
            Some("passed"),
            None
        )
        .await
        .is_err()
    );
    let outcome = feedback(
        store.as_ref(),
        &log,
        "fixture",
        &first.event_id,
        Neutral,
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(outcome.check.as_deref(), Some("failed"));
    assert!(send(fail()).await.is_err());
    let pass = report("unit", Some(0), Some(3), Some(0));
    assert_eq!(
        record_evidence(&log, "fixture", &next.event_id, pass)
            .await
            .unwrap()
            .check,
        "passed"
    );
    let stats = pick().await.unwrap().unwrap().stats;
    assert_eq!((stats.reports, stats.failed, stats.useful), (1, 1, 0));
    assert_eq!(stats.evidence_7d.pass_rate, Some(0.5));
    assert_eq!(stats.evidence_7d.coverage, Some(1.0));
}

#[tokio::test]
async fn command_exit_status_cannot_verify_unrelated_prose() {
    use memvault_core::learning::{ExecutionReport, record_evidence};
    for (text, expected) in [
        (CHECK.replace("readable", "command_succeeded"), true),
        (CHECK.to_string(), false),
        ("use uppercase".into(), false),
    ] {
        let store = Arc::new(SqliteStore::in_memory().unwrap());
        let router = MemoryRouter::new(store.clone());
        let log = ComplianceStore::new(":memory:").unwrap();
        store.save(rule(&text)).await.unwrap();
        for code in [0, 2] {
            let action = select_action(&router, &log, "fixture", &task())
                .await
                .unwrap()
                .unwrap();
            let send = |passed| {
                record_evidence(
                    &log,
                    "fixture",
                    &action.event_id,
                    ExecutionReport {
                        task_success: None,
                        duration_ms: None,
                        kind: "command".into(),
                        exit_code: Some(code),
                        passed,
                        failed: None,
                    },
                )
            };
            assert!(send(Some(1)).await.is_err());
            let result = send(None).await;
            if expected {
                assert_eq!(
                    result.unwrap().check,
                    if code == 0 { "passed" } else { "failed" }
                );
            } else {
                assert!(result.is_err());
            }
        }
    }
}

fn task() -> TaskState {
    serde_json::from_str(r#"{"project":"Studio","environment":"print","task":"label","facts":{"barcode":true,"draft":false}}"#).unwrap()
}

fn rule(text: &str) -> Memory {
    let mut m = Memory::new(
        MemoryType::Fact,
        text.to_string(),
        Priority::Reference,
        SourceAgent {
            id: "editor".into(),
            agent_type: "general".into(),
            session_id: None,
        },
    );
    m.namespace = "project:studio".into();
    m.human_reviewed = true;
    m.tags.push("learn:print:label:+barcode:-draft".into());
    m
}

#[tokio::test]
async fn structured_scope_exposes_only_rule_facts_and_tracks_feedback() {
    let store = Arc::new(SqliteStore::in_memory().unwrap());
    let router = MemoryRouter::new(store.clone());
    let log = ComplianceStore::new(":memory:").unwrap();
    store.save(rule("label format")).await.unwrap();
    let mut state = task();
    state.task_id = Some("not a UUID".into());
    assert!(
        select_action(&router, &log, "fixture", &state)
            .await
            .is_err()
    );
    state.task_id = Some(uuid::Uuid::new_v4().to_string());
    state.facts.insert("unrelated".into(), Some(true));
    let pick = || select_action(&router, &log, "fixture", &state);
    for downranked in [false, true] {
        let action = pick().await.unwrap().unwrap();
        assert_eq!(action.downranked, downranked);
        assert_eq!(
            serde_json::to_value(action.scope).unwrap(),
            serde_json::json!({
                "namespace": "project:studio", "environment": "print", "task": "label",
                "required": ["barcode"], "exceptions": ["draft"]
            })
        );
        log.action_feedback("fixture", &action.event_id, Harmful)
            .await
            .unwrap();
    }
    assert!(pick().await.unwrap().is_none());
}

#[tokio::test]
async fn identical_text_different_conditions_stay_separate() {
    use memvault_core::writer::MemoryWriter;
    let store = Arc::new(SqliteStore::in_memory().unwrap());
    let writer = MemoryWriter::new(store.clone(), None).with_enabled(true);
    let mut ids = std::collections::HashSet::new();
    for tags in [
        vec![],
        vec!["learn:print:label:+barcode".into()],
        rule("label").tags,
    ] {
        let mut candidate = rule("Use uppercase label");
        candidate.tags = tags;
        let saved = writer.save(candidate, None, false).await.unwrap();
        assert!(ids.insert(saved.memory().id.clone()));
    }
    let repeat = writer
        .save(rule("Use uppercase label"), None, false)
        .await
        .unwrap();
    assert!(ids.contains(&repeat.memory().id));
}

#[test]
fn conditions_fail_closed() {
    let m = rule("label format");
    let state = task();
    assert!(state.allows(&m));
    for key in ["barcode", "draft"] {
        let mut s = task();
        s.facts.insert(key.into(), Some(key == "draft"));
        assert!(!s.allows(&m));
        s.facts.insert(key.into(), None);
        assert!(!s.allows(&m));
        s.facts.remove(key);
        assert!(!s.allows(&m));
    }
    for bad in [
        "",
        "learn:print:label",
        "learn:print:label:-draft",
        "learn:print:label:+",
        "learn:print:label:barcode",
        "learn:web:label:+barcode",
        "learn:print:menu:+barcode",
        "learn:print:label:+barcode:-barcode",
    ] {
        let mut invalid = m.clone();
        invalid.tags = vec![bad.into()];
        assert!(!state.allows(&invalid));
    }
    for extra in [NEEDS_REVISION_TAG, "learn:print:label:+barcode"] {
        let mut invalid = m.clone();
        invalid.tags.push(extra.into());
        assert!(!state.allows(&invalid));
    }
    let mut invalid = m.clone();
    invalid.namespace = "project:gallery".into();
    assert!(!state.allows(&invalid));
    invalid = m.clone();
    invalid.human_reviewed = false;
    assert!(!state.allows(&invalid));
    invalid = m.clone();
    invalid.expires_at = Some(chrono::Utc::now());
    assert!(!state.allows(&invalid));
}

#[tokio::test]
async fn only_explicit_actions_receive_feedback_and_corrections_start_fresh() {
    let store = Arc::new(SqliteStore::in_memory().unwrap());
    let mut m = store.save(rule("Use uppercase label")).await.unwrap();
    let router = MemoryRouter::new(store.clone());
    let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("events.db");
    let open = || ComplianceStore::new(path.to_str().unwrap()).unwrap();
    let state = task();
    let ordinary = router
        .session_start_layered("fixture", Some("label"), Some("Studio"))
        .await
        .unwrap();
    assert!(ordinary.injected.is_empty() && ordinary.overflow_summaries.is_empty());
    assert!(
        !router
            .get_mcp_resource_content("memory://project-context")
            .await
            .unwrap()
            .contains("uppercase")
    );
    let mut unknown = task();
    unknown.facts.clear();
    assert!(
        select_action(&router, &open(), "fixture", &unknown)
            .await
            .unwrap()
            .is_none()
    );
    for _ in 0..2 {
        let log = open();
        let action = select_action(&router, &log, "fixture", &state)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(action.memory_id, m.id);
        assert_eq!(action.rule, m.content);
        assert!(
            log.pending_since(
                "fixture",
                chrono::Utc::now() - chrono::Duration::days(1),
                10
            )
            .await
            .unwrap()
            .is_empty()
        );
        assert!(
            log.action_feedback("other", &action.event_id, Useful)
                .await
                .is_err()
        );
        log.action_feedback("fixture", &action.event_id, Harmful)
            .await
            .unwrap();
        assert!(
            log.action_feedback("fixture", &action.event_id, Useful)
                .await
                .is_err()
        );
    }
    assert!(
        select_action(&router, &open(), "fixture", &state)
            .await
            .unwrap()
            .is_none()
    );
    m.instruction = Some("Use lowercase".into());
    store.update(m.clone()).await.unwrap();
    let log = open();
    let revised = select_action(&router, &log, "fixture", &state)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(revised.rule, "Use lowercase");
    log.action_feedback("fixture", &revised.event_id, Useful)
        .await
        .unwrap();
    let ordinary = log
        .record_injection("ordinary", &m.id, &m.priority, "fixture")
        .await
        .unwrap();
    assert!(
        log.action_feedback("fixture", &ordinary, Useful)
            .await
            .is_err()
    );
    assert_eq!(store.get(&m.id).await.unwrap().access_count, 0);
    drop(log);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn harmful_loses_to_alternative_and_useful_breaks_ties() {
    let store = Arc::new(SqliteStore::in_memory().unwrap());
    let router = MemoryRouter::new(store.clone());
    let log = ComplianceStore::new(":memory:").unwrap();
    let state = task();
    store.save(rule("label one")).await.unwrap();
    store.save(rule("label two")).await.unwrap();
    let pick = || select_action(&router, &log, "fixture", &state);
    let first = pick().await.unwrap().unwrap();
    log.action_feedback("fixture", &first.event_id, Harmful)
        .await
        .unwrap();
    let second = pick().await.unwrap().unwrap();
    assert_ne!(first.memory_id, second.memory_id);
    log.action_feedback("fixture", &second.event_id, Useful)
        .await
        .unwrap();
    log.purge_memory(&first.memory_id).await.unwrap();
    assert_eq!(pick().await.unwrap().unwrap().memory_id, second.memory_id);
}
