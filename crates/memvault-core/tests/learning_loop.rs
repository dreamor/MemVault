//! v4.4: synthetic fixed candidates and reviewer choices, never a live vault or model.
use memvault_core::models::{Memory, MemoryType, Priority, SourceAgent};
use memvault_core::router::MemoryRouter;
use memvault_core::storage::sqlite::SqliteStore;
use memvault_core::storage::{ApproveSupersedeOutcome, MemoryStore};
use memvault_core::writer::{MemoryWriter, WriteOutcome};
use std::sync::Arc;

#[derive(Clone, Copy, Debug)]
enum Case {
    Preference,
    Rule,
    Lesson,
    Procedure,
    Duplicate,
    Correction,
    OneOff,
    Isolation,
}

async fn recalled(store: &Arc<SqliteStore>, project: &str, cue: &str) -> Vec<String> {
    // A new router represents the next session; only persisted state is shared.
    MemoryRouter::new(store.clone())
        .session_preview("synthetic-reader", Some(cue), Some(project))
        .await
        .unwrap()
        .results
        .into_iter()
        .map(|hit| hit.memory.content)
        .collect()
}

async fn exercise(case: Case, cue: &str, original: &str, revised: &str) {
    use Case::*;
    let store = Arc::new(SqliteStore::in_memory().unwrap());
    let writer = MemoryWriter::new(store.clone(), None).with_enabled(true);
    let (kind, content) = match case {
        Preference => (
            MemoryType::Preference,
            format!("I prefer {original} for {cue}."),
        ),
        Rule => (
            MemoryType::Fact,
            format!("All {cue} exports require {original}."),
        ),
        Lesson => (
            MemoryType::Episode,
            format!("Missing {cue} labels were fixed by applying {original}."),
        ),
        Procedure => (
            MemoryType::Skill,
            format!("Preview {cue}, apply {original}, then validate the export."),
        ),
        OneOff => (
            MemoryType::Fact,
            format!("Only in this preview of {cue}, try {original}."),
        ),
        Duplicate | Correction | Isolation => (
            MemoryType::Fact,
            format!("The standard setting for {cue} is {original}."),
        ),
    };
    let make = |text: String, session: &str| {
        let mut draft = Memory::new(
            kind.clone(),
            text,
            Priority::Reference,
            SourceAgent {
                id: "synthetic-writer".into(),
                agent_type: "general".into(),
                session_id: Some(session.into()),
            },
        );
        draft.ai_generated = true;
        draft.namespace = "project:studio".into();
        draft
    };
    assert!(recalled(&store, "studio", cue).await.is_empty());
    let result = writer
        .save(make(content.clone(), "first"), None, false)
        .await
        .unwrap();
    let mut draft = result.memory().clone();
    assert!(!draft.human_reviewed);
    let pending = store
        .list_pending(Some("project:studio"), 10, 0)
        .await
        .unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].id, draft.id);
    assert!(recalled(&store, "studio", cue).await.is_empty());
    let emit = |recalled: Vec<String>| {
        let expected = match case {
            OneOff | Isolation => None,
            Correction => Some(revised),
            _ => Some(original),
        };
        let row = serde_json::json!({"kind": format!("{case:?}"), "cue": cue,
            "original": original, "revised": revised, "expected": expected, "recalled": recalled});
        println!("SYNTHETIC_CASE={row}");
    };
    if matches!(case, OneOff) {
        store.delete(&draft.id).await.unwrap();
        assert!(store.list_pending(None, 10, 0).await.unwrap().is_empty());
        let after = recalled(&store, "studio", cue).await;
        assert!(after.is_empty());
        emit(after);
        return;
    }
    draft.human_reviewed = true;
    store.update(draft.clone()).await.unwrap();
    assert_eq!(
        recalled(&store, "studio", cue).await,
        std::slice::from_ref(&content)
    );
    match case {
        Duplicate => {
            let repeated = writer
                .save(make(content.clone(), "second"), None, false)
                .await
                .unwrap();
            assert!(!matches!(repeated, WriteOutcome::Inserted(_)));
            assert_eq!(repeated.memory().id, draft.id);
            assert_eq!(recalled(&store, "studio", cue).await, [content]);
        }
        Correction => {
            let replacement = format!("The standard setting for {cue} is {revised}.");
            let mut proposal = make(replacement.clone(), "second");
            proposal.proposes_supersede_of = Some(draft.id.clone());
            let proposal = store.save(proposal).await.unwrap();
            assert_eq!(recalled(&store, "studio", cue).await, [content]);
            let outcome = store.approve_supersede(&draft.id, proposal).await.unwrap();
            assert!(matches!(outcome, ApproveSupersedeOutcome::Approved(_)));
            assert_eq!(recalled(&store, "studio", cue).await, [replacement]);
        }
        Isolation => assert!(recalled(&store, "gallery", cue).await.is_empty()),
        _ => assert_eq!(store.get(&draft.id).await.unwrap().memory_type, kind),
    }
    assert!(store.list_pending(None, 10, 0).await.unwrap().is_empty());
    let project = if matches!(case, Isolation) {
        "gallery"
    } else {
        "studio"
    };
    emit(recalled(&store, project, cue).await);
}

macro_rules! suite {
    ($name:ident, $case:ident) => {
        mod $name {
            use super::*;
            #[tokio::test]
            async fn palette() {
                exercise(Case::$case, "palette", "muted indigo", "bright cyan").await;
            }
            #[tokio::test]
            async fn booklet() {
                exercise(Case::$case, "booklet", "portrait pages", "landscape pages").await;
            }
            #[tokio::test]
            async fn captions() {
                exercise(Case::$case, "captions", "sentence case", "title case").await;
            }
            #[tokio::test]
            async fn chart() {
                exercise(
                    Case::$case,
                    "chart",
                    "dotted grid lines",
                    "solid grid lines",
                )
                .await;
            }
            #[tokio::test]
            async fn timeline() {
                exercise(
                    Case::$case,
                    "timeline",
                    "weekly intervals",
                    "monthly intervals",
                )
                .await;
            }
        }
    };
}

suite!(preferences, Preference);
suite!(rules, Rule);
suite!(lessons, Lesson);
suite!(procedures, Procedure);
suite!(duplicates, Duplicate);
suite!(corrections, Correction);
suite!(one_offs, OneOff);
suite!(isolation, Isolation);
