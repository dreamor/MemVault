//! Phase 5 (see docs/DESIGN.md §8.3): cascade-consistency regression tests
//! that run the SAME scenario against both `MemoryStore` implementations —
//! `SqliteStore` and `MarkdownStore` — so dedup/decay/supersede/export-import
//! keep FTS, embeddings, and history behaving identically regardless of
//! which backend is active. `SqliteStore` keeps this guarantee by
//! construction (every write is one transaction); `MarkdownStore` delegates
//! almost everything to an internal `SqliteStore` cache, but its five
//! filesystem-touching overrides (`save`/`update`/`delete`/
//! `save_with_embedding`/`supersede`) are exactly the risk `storage::backend`
//! docs call out — a second backend added without replicating the sqlite
//! implementation's discipline. These tests catch that regression.

use std::path::PathBuf;
use std::sync::Arc;

use memvault_core::decay::{DecayConfig, DecayManager};
use memvault_core::dedup::Deduplicator;
use memvault_core::io::{Exporter, Importer};
use memvault_core::models::*;
use memvault_core::storage::ApproveSupersedeOutcome;
use memvault_core::storage::MemoryStore;
use memvault_core::storage::markdown::MarkdownStore;
use memvault_core::storage::sqlite::SqliteStore;

fn agent() -> SourceAgent {
    SourceAgent {
        id: "cross-backend-test".to_string(),
        agent_type: "test".to_string(),
        session_id: None,
    }
}

async fn sqlite_store() -> Arc<dyn MemoryStore> {
    Arc::new(SqliteStore::in_memory().unwrap())
}

async fn markdown_store(label: &str) -> (Arc<dyn MemoryStore>, PathBuf) {
    let dir = std::env::temp_dir().join(format!(
        "memvault_cross_backend_{label}_{}",
        uuid::Uuid::new_v4().simple()
    ));
    let store: Arc<dyn MemoryStore> = Arc::new(MarkdownStore::open(&dir).await.unwrap());
    (store, dir)
}

/// save → keyword search finds it → update changes the indexed text →
/// delete removes it from both search and `get`. The same assertions must
/// hold verbatim on both backends; a backend that forgets to update/clear
/// its FTS row on write would pass `save` but fail here.
async fn scenario_save_update_delete_keeps_fts_consistent(store: Arc<dyn MemoryStore>) {
    let mem = Memory::new(
        MemoryType::Fact,
        "the deploy pipeline uses blue-green releases".to_string(),
        Priority::Reference,
        agent(),
    );
    let id = mem.id.clone();
    store.save(mem).await.unwrap();

    let found = store
        .search(SearchQuery::new("blue-green".to_string()))
        .await
        .unwrap();
    assert!(
        found.results.iter().any(|r| r.memory.id == id),
        "freshly saved content must be keyword-searchable"
    );

    let mut updated = store.get(&id).await.unwrap();
    updated.content = "the deploy pipeline uses canary releases now".to_string();
    store.update(updated).await.unwrap();

    let stale = store
        .search(SearchQuery::new("blue-green".to_string()))
        .await
        .unwrap();
    assert!(
        !stale.results.iter().any(|r| r.memory.id == id),
        "FTS must not still match the pre-update text"
    );
    let fresh = store
        .search(SearchQuery::new("canary".to_string()))
        .await
        .unwrap();
    assert!(
        fresh.results.iter().any(|r| r.memory.id == id),
        "FTS must match the post-update text"
    );

    store.delete(&id).await.unwrap();
    assert!(store.get(&id).await.is_err(), "deleted row must be gone");
    let after_delete = store
        .search(SearchQuery::new("canary".to_string()))
        .await
        .unwrap();
    assert!(
        !after_delete.results.iter().any(|r| r.memory.id == id),
        "deleted row must not still be searchable"
    );
}

/// `supersede`: the old memory is archived (never deleted) with
/// `superseded_by` set, excluded from `search`, but still visible via
/// `list`. `MarkdownStore::supersede` is a hand-written override (not a
/// pass-through) specifically to rewrite the markdown file — this is the
/// scenario most likely to drift between backends.
async fn scenario_supersede_archives_without_deleting(store: Arc<dyn MemoryStore>) {
    let old = Memory::new(
        MemoryType::Fact,
        "the API lives at /v1".to_string(),
        Priority::Reference,
        agent(),
    );
    let new = Memory::new(
        MemoryType::Fact,
        "the API lives at /v2".to_string(),
        Priority::Reference,
        agent(),
    );
    let old_id = old.id.clone();
    let new_id = new.id.clone();
    store.save(old).await.unwrap();
    store.save(new).await.unwrap();

    store.supersede(&old_id, &new_id).await.unwrap();

    let old_after = store.get(&old_id).await.unwrap();
    assert_eq!(old_after.superseded_by, Some(new_id.clone()));
    assert_eq!(old_after.layer, MemoryLayer::L0);

    let search_results = store
        .search(SearchQuery::new("/v1".to_string()))
        .await
        .unwrap();
    assert!(
        !search_results.results.iter().any(|r| r.memory.id == old_id),
        "a superseded memory must not surface in search"
    );

    let listed = store.list(None, 100, 0).await.unwrap();
    assert!(
        listed.iter().any(|m| m.id == old_id),
        "a superseded memory must still appear in list (archived, not deleted)"
    );
}

/// Decay crosses the archive threshold for an old, low-score memory:
/// `namespace` gets the `archived:` prefix, the row survives (never
/// deleted), and a MUST-priority memory is exempt regardless of age.
async fn scenario_decay_archives_old_low_score_memory(store: Arc<dyn MemoryStore>) {
    let mut old = Memory::new(
        MemoryType::Fact,
        "a fact nobody has touched in a month".to_string(),
        Priority::Reference,
        agent(),
    );
    old.decay_score = 0.25; // just above the 0.2 default archive_threshold
    old.updated_at = chrono::Utc::now() - chrono::Duration::days(30);
    let old_id = old.id.clone();
    store.save(old).await.unwrap();

    let must = Memory::new(
        MemoryType::Preference,
        "must rule, exempt from decay".to_string(),
        Priority::Must,
        agent(),
    );
    let mut must = must;
    must.decay_score = 0.25;
    must.updated_at = chrono::Utc::now() - chrono::Duration::days(365);
    let must_id = must.id.clone();
    store.save(must).await.unwrap();

    let manager = DecayManager::new(store.clone(), DecayConfig::default());
    let report = manager.run_decay().await.unwrap();
    assert!(report.archived >= 1, "the old low-score fact must archive");

    let archived = store.get(&old_id).await.unwrap();
    assert!(
        archived.namespace.starts_with("archived:"),
        "archived memory must carry the archived: namespace prefix, got {}",
        archived.namespace
    );

    let must_after = store.get(&must_id).await.unwrap();
    assert!(
        !must_after.namespace.starts_with("archived:"),
        "MUST-priority memories are exempt from decay by default"
    );
}

/// `Deduplicator::check_duplicate` must detect the same near-duplicate with
/// the same action regardless of backend — it reads purely through `list`,
/// but this pins the behavior so a future backend-specific `list` quirk
/// (ordering, filtering) doesn't silently change dedup detection.
async fn scenario_dedup_detects_near_duplicate_consistently(store: Arc<dyn MemoryStore>) {
    let original = Memory::new(
        MemoryType::Fact,
        "the staging database runs on port 5432".to_string(),
        Priority::Reference,
        agent(),
    );
    store.save(original).await.unwrap();

    let dedup = Deduplicator::new(store.clone(), None);
    let near_dup = dedup
        .check_duplicate("the staging database runs on port 5432 now", None)
        .await
        .unwrap();
    assert!(
        near_dup.is_some(),
        "near-identical content must be flagged as a duplicate"
    );

    let unrelated = dedup
        .check_duplicate("the frontend uses React and TypeScript", None)
        .await
        .unwrap();
    assert!(
        unrelated.is_none(),
        "unrelated content must not be flagged as a duplicate"
    );
}

/// Export every memory from `source`, import into a fresh `target` of the
/// SAME backend type, and confirm the imported row is keyword-searchable —
/// not just present as a raw row. This is the real cascade check: import
/// must re-establish the index, not merely re-insert data the index then
/// silently disagrees with.
async fn scenario_export_import_rebuilds_search_index(
    source: Arc<dyn MemoryStore>,
    target: Arc<dyn MemoryStore>,
) {
    let mem = Memory::new(
        MemoryType::Fact,
        "the on-call rotation uses PagerDuty escalation policies".to_string(),
        Priority::Reference,
        agent(),
    );
    let id = mem.id.clone();
    source.save(mem).await.unwrap();

    let exporter = Exporter::new(source.clone());
    let json = exporter.export_json(None).await.unwrap();

    let importer = Importer::new(target.clone());
    let report = importer.import_json(&json).await.unwrap();
    assert_eq!(report.imported, 1);

    let found = target
        .search(SearchQuery::new("PagerDuty".to_string()))
        .await
        .unwrap();
    assert!(
        found.results.iter().any(|r| r.memory.id == id),
        "an imported memory must be keyword-searchable in the target store, \
         not just present via `get`"
    );
}

/// Point-in-time reads must reconstruct the state the backend held before an
/// update, include it in `list_as_of`, and return `None` before creation. The
/// markdown backend can only guarantee this while its cache retains the
/// snapshot chain; that is exactly the contract callers depend on between
/// reindexes, so both backends must behave the same here.
async fn scenario_point_in_time_reads(store: Arc<dyn MemoryStore>) {
    let original = Memory::new(
        MemoryType::Fact,
        "the release train leaves at noon".to_string(),
        Priority::Reference,
        agent(),
    );
    let id = original.id.clone();
    let before_create = chrono::Utc::now() - chrono::Duration::seconds(1);
    store.save(original).await.unwrap();

    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    let cutoff = chrono::Utc::now();
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;

    let mut updated = store.get(&id).await.unwrap();
    updated.content = "the release train leaves at midnight".to_string();
    store.update(updated).await.unwrap();

    let past = store
        .get_as_of(&id, cutoff)
        .await
        .unwrap()
        .expect("the memory existed at the cutoff");
    assert_eq!(past.memory.content, "the release train leaves at noon");
    assert_eq!(past.memory.id, id);
    assert_eq!(past.as_of, cutoff);

    let listed = store.list_as_of(cutoff, None, 100, 0).await.unwrap();
    let listed = listed
        .iter()
        .find(|entry| entry.memory.id == id)
        .expect("list_as_of must include the reconstructed memory");
    assert_eq!(listed.memory.content, "the release train leaves at noon");

    assert!(
        store.get_as_of(&id, before_create).await.unwrap().is_none(),
        "a memory must not exist before its creation instant"
    );
    assert_eq!(
        store.get(&id).await.unwrap().content,
        "the release train leaves at midnight",
        "point-in-time reads must not change the live row"
    );
}

/// A durable forget writes the audit row, then `purge` must erase both the
/// live row and every restorable snapshot while leaving the audit trail
/// intact. This is the destructive path most likely to differ between a
/// transactional backend and one that also owns files.
async fn scenario_purge_erases_history_but_keeps_audit(store: Arc<dyn MemoryStore>) {
    let memory = Memory::new(
        MemoryType::Fact,
        "this fact will be permanently erased".to_string(),
        Priority::Reference,
        agent(),
    );
    let id = memory.id.clone();
    store.save(memory).await.unwrap();

    let entry = ForgottenLogEntry {
        log_id: None,
        memory_id: id.clone(),
        content_hash: "test-content-hash".to_string(),
        namespace: "global".to_string(),
        priority: Priority::Reference,
        visibility: Visibility::Scoped,
        scope: ForgetScope::Manual,
        reason: Some("cross-backend parity".to_string()),
        requested_by: "cross-backend-test".to_string(),
        must_override: false,
        erased_at: chrono::Utc::now(),
    };
    store.record_forgotten(&entry).await.unwrap();
    assert_eq!(
        store.list_forgotten_log(Some(&id), 10).await.unwrap().len(),
        1
    );

    store.purge(&id).await.unwrap();
    assert!(store.get(&id).await.is_err(), "the live row must be gone");
    assert!(
        store.get_history_snapshot(&id).await.unwrap().is_none(),
        "purge must erase every restorable snapshot"
    );
    let log = store.list_forgotten_log(Some(&id), 10).await.unwrap();
    assert_eq!(log.len(), 1, "the audit trail must survive the purge");
    assert_eq!(log[0].memory_id, id);
}

/// Snapshot sync must enumerate the same complete membership through both
/// backends, page without skipping or duplicating rows, and report the same
/// digest on every page.
async fn scenario_sync_page_membership(store: Arc<dyn MemoryStore>) {
    let mut ids = Vec::new();
    for index in 0..5 {
        let memory = Memory::new(
            MemoryType::Fact,
            format!("sync page fixture {index}"),
            Priority::Reference,
            agent(),
        );
        ids.push(memory.id.clone());
        store.save(memory).await.unwrap();
    }

    let first = store.sync_page(None, 2, None).await.unwrap();
    assert_eq!(first.total_count, 5);
    assert_eq!(first.records.len(), 2);
    assert!(first.has_more);
    let cursor = first.next_cursor.expect("first page must have a cursor");

    let second = store.sync_page(None, 2, Some(&cursor)).await.unwrap();
    assert_eq!(second.total_count, 5);
    assert_eq!(second.records.len(), 2);
    assert!(second.has_more);
    assert_eq!(second.membership_digest, first.membership_digest);

    let cursor = second.next_cursor.expect("second page must have a cursor");
    let third = store.sync_page(None, 2, Some(&cursor)).await.unwrap();
    assert_eq!(third.total_count, 5);
    assert_eq!(third.records.len(), 1);
    assert!(!third.has_more);
    assert!(third.next_cursor.is_none());
    assert_eq!(third.membership_digest, first.membership_digest);

    let mut seen: Vec<String> = first
        .records
        .into_iter()
        .chain(second.records)
        .chain(third.records)
        .map(|memory| memory.id)
        .collect();
    seen.sort_unstable();
    ids.sort_unstable();
    assert_eq!(seen, ids, "pagination must cover every membership row once");
}

/// Episode records and procedural skill statistics live in the cache on the
/// markdown backend, so a pass-through regression would be invisible to the
/// storage-specific unit tests. Exercise them through the shared trait.
async fn scenario_episode_and_skill_stats(store: Arc<dyn MemoryStore>) {
    let episode_memory = Memory::new(
        MemoryType::Episode,
        "the deploy task failed because the migration was locked".to_string(),
        Priority::Reference,
        agent(),
    );
    let episode_id = episode_memory.id.clone();
    store.save(episode_memory).await.unwrap();
    let episode = EpisodeRecord {
        memory_id: episode_id.clone(),
        task: "deploy the service".to_string(),
        task_type: Some("deploy".to_string()),
        status: OutcomeStatus::Failure,
        cause: Some("migration lock".to_string()),
        lesson: None,
        lesson_memory_id: None,
        outcome_provenance: None,
        occurred_at: chrono::Utc::now(),
    };
    store.record_episode(episode).await.unwrap();
    let fetched = store.get_episode(&episode_id).await.unwrap();
    assert_eq!(fetched.task, "deploy the service");
    assert_eq!(fetched.status, OutcomeStatus::Failure);
    let listed = store
        .list_episodes(EpisodeFilter {
            task_type: Some("deploy".to_string()),
            ..EpisodeFilter::default()
        })
        .await
        .unwrap();
    assert!(listed.iter().any(|entry| entry.memory_id == episode_id));

    let skill_memory = Memory::new(
        MemoryType::Skill,
        "skill: run migrations before deploying".to_string(),
        Priority::Reference,
        agent(),
    );
    let skill_id = skill_memory.id.clone();
    store.save(skill_memory).await.unwrap();
    store.record_skill_injection(&skill_id).await.unwrap();
    store.record_skill_outcome(&skill_id, true).await.unwrap();
    store.record_skill_outcome(&skill_id, false).await.unwrap();
    let stats = store
        .get_skill_stats(&skill_id)
        .await
        .unwrap()
        .expect("stats");
    assert_eq!(stats.injected_count, 1);
    assert_eq!(stats.success_count, 1);
    assert_eq!(stats.failure_count, 1);
}

#[tokio::test]
async fn test_save_update_delete_consistent_on_sqlite() {
    scenario_save_update_delete_keeps_fts_consistent(sqlite_store().await).await;
}

#[tokio::test]
async fn test_save_update_delete_consistent_on_markdown() {
    let (store, dir) = markdown_store("save_update_delete").await;
    scenario_save_update_delete_keeps_fts_consistent(store).await;
    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test]
async fn test_supersede_consistent_on_sqlite() {
    scenario_supersede_archives_without_deleting(sqlite_store().await).await;
}

#[tokio::test]
async fn test_supersede_consistent_on_markdown() {
    let (store, dir) = markdown_store("supersede").await;
    scenario_supersede_archives_without_deleting(store).await;
    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test]
async fn test_decay_consistent_on_sqlite() {
    scenario_decay_archives_old_low_score_memory(sqlite_store().await).await;
}

#[tokio::test]
async fn test_decay_consistent_on_markdown() {
    let (store, dir) = markdown_store("decay").await;
    scenario_decay_archives_old_low_score_memory(store).await;
    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test]
async fn test_dedup_detection_consistent_on_sqlite() {
    scenario_dedup_detects_near_duplicate_consistently(sqlite_store().await).await;
}

#[tokio::test]
async fn test_dedup_detection_consistent_on_markdown() {
    let (store, dir) = markdown_store("dedup").await;
    scenario_dedup_detects_near_duplicate_consistently(store).await;
    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test]
async fn test_export_import_rebuilds_index_sqlite_to_sqlite() {
    scenario_export_import_rebuilds_search_index(sqlite_store().await, sqlite_store().await).await;
}

#[tokio::test]
async fn test_export_import_rebuilds_index_markdown_to_markdown() {
    let (source, source_dir) = markdown_store("export_src").await;
    let (target, target_dir) = markdown_store("export_dst").await;
    scenario_export_import_rebuilds_search_index(source, target).await;
    std::fs::remove_dir_all(source_dir).ok();
    std::fs::remove_dir_all(target_dir).ok();
}

/// Cross-backend direction too: migrating sqlite → markdown (the exact
/// `memvault-cli migrate-to-markdown` CLI command's underlying operation) must
/// also leave the target searchable, not just the same-backend case above.
#[tokio::test]
async fn test_export_import_rebuilds_index_sqlite_to_markdown() {
    let (target, target_dir) = markdown_store("export_from_sqlite").await;
    scenario_export_import_rebuilds_search_index(sqlite_store().await, target).await;
    std::fs::remove_dir_all(target_dir).ok();
}

/// `approve_supersede` must behave identically on both backends (#5/#6):
/// one indivisible retirement + approval, refusal of a second claimant with
/// nothing written, an idempotent retry arm for half-landed legacy state,
/// `TargetGone` for a deleted target, and the pre-retirement row preserved
/// in the audit history. SQLite gets this from a single IMMEDIATE
/// transaction; Markdown from its serialized critical section with the
/// cache underneath — same observable contract, different mechanism.
async fn scenario_approve_supersede_atomic_on_both_backends(store: Arc<dyn MemoryStore>) {
    let target = Memory::new(
        MemoryType::Fact,
        "the deploy window is Tuesday".to_string(),
        Priority::Must,
        agent(),
    );
    let target_id = target.id.clone();
    store.save(target).await.unwrap();

    let mut p1 = Memory::new(
        MemoryType::Fact,
        "the deploy window is Wednesday".to_string(),
        Priority::Must,
        agent(),
    );
    p1.proposes_supersede_of = Some(target_id.clone());
    let p1 = store.save(p1).await.unwrap();

    let mut p2 = Memory::new(
        MemoryType::Fact,
        "the deploy window is Thursday".to_string(),
        Priority::Must,
        agent(),
    );
    p2.proposes_supersede_of = Some(target_id.clone());
    let p2 = store.save(p2).await.unwrap();

    // Winner: approved, target retired to L0, link consumed.
    let p1_pending = store.get(&p1.id).await.unwrap();
    let first = store
        .approve_supersede(&target_id, p1_pending)
        .await
        .unwrap();
    assert!(
        matches!(first, ApproveSupersedeOutcome::Approved(_)),
        "the first approval must land"
    );
    let t = store.get(&target_id).await.unwrap();
    assert_eq!(t.superseded_by.as_deref(), Some(p1.id.as_str()));
    assert_eq!(t.layer, MemoryLayer::L0, "retirement archives to L0");
    let winner = store.get(&p1.id).await.unwrap();
    assert!(winner.human_reviewed);
    assert!(winner.proposes_supersede_of.is_none(), "link consumed");

    // The pre-retirement row survives in the audit history.
    let snapshot = store.get_history_snapshot(&target_id).await.unwrap();
    assert!(
        snapshot.is_some_and(|s| s.superseded_by.is_none()),
        "the target's pre-approval state must be restorable"
    );

    // Loser: refused, and nothing at all written.
    let p2_pending = store.get(&p2.id).await.unwrap();
    let second = store
        .approve_supersede(&target_id, p2_pending)
        .await
        .unwrap();
    match second {
        ApproveSupersedeOutcome::AlreadyClaimed { by } => assert_eq!(by, p1.id),
        other => panic!("the second claimant must be refused, got {other:?}"),
    }
    let loser = store.get(&p2.id).await.unwrap();
    assert!(!loser.human_reviewed);
    assert_eq!(
        loser.proposes_supersede_of.as_deref(),
        Some(target_id.as_str()),
        "the loser stays a pending proposal, reusable after resolution"
    );
    assert_eq!(
        store
            .get(&target_id)
            .await
            .unwrap()
            .superseded_by
            .as_deref(),
        Some(p1.id.as_str()),
        "the refusal must not touch the winner's claim"
    );

    // Retry arm: re-approving the winner completes idempotently (recovery
    // for legacy half-landed state must always be runnable).
    let winner_again = store.get(&p1.id).await.unwrap();
    let retry = store
        .approve_supersede(&target_id, winner_again)
        .await
        .unwrap();
    assert!(matches!(retry, ApproveSupersedeOutcome::Approved(_)));

    // TargetGone: a proposal whose target was deleted is refused cleanly,
    // and the proposal is left unapproved.
    store.delete(&target_id).await.unwrap();
    let mut orphan = Memory::new(
        MemoryType::Fact,
        "orphan proposal".to_string(),
        Priority::Reference,
        agent(),
    );
    orphan.proposes_supersede_of = Some(target_id.clone());
    let orphan = store.save(orphan).await.unwrap();
    let orphan_pending = store.get(&orphan.id).await.unwrap();
    let gone = store
        .approve_supersede(&target_id, orphan_pending)
        .await
        .unwrap();
    assert!(matches!(gone, ApproveSupersedeOutcome::TargetGone));
    assert!(
        !store.get(&orphan.id).await.unwrap().human_reviewed,
        "TargetGone must write nothing"
    );
}

#[tokio::test]
async fn test_approve_supersede_consistent_on_sqlite() {
    scenario_approve_supersede_atomic_on_both_backends(sqlite_store().await).await;
}

#[tokio::test]
async fn test_approve_supersede_consistent_on_markdown() {
    let (store, dir) = markdown_store("approve_supersede").await;
    scenario_approve_supersede_atomic_on_both_backends(store).await;
    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test]
async fn test_point_in_time_reads_on_sqlite() {
    scenario_point_in_time_reads(sqlite_store().await).await;
}

#[tokio::test]
async fn test_point_in_time_reads_on_markdown() {
    let (store, dir) = markdown_store("point_in_time").await;
    scenario_point_in_time_reads(store).await;
    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test]
async fn test_purge_erases_history_but_keeps_audit_on_sqlite() {
    scenario_purge_erases_history_but_keeps_audit(sqlite_store().await).await;
}

#[tokio::test]
async fn test_purge_erases_history_but_keeps_audit_on_markdown() {
    let (store, dir) = markdown_store("purge_keeps_audit").await;
    scenario_purge_erases_history_but_keeps_audit(store).await;
    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test]
async fn test_sync_page_membership_on_sqlite() {
    scenario_sync_page_membership(sqlite_store().await).await;
}

#[tokio::test]
async fn test_sync_page_membership_on_markdown() {
    let (store, dir) = markdown_store("sync_page_membership").await;
    scenario_sync_page_membership(store).await;
    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test]
async fn test_episode_and_skill_stats_on_sqlite() {
    scenario_episode_and_skill_stats(sqlite_store().await).await;
}

#[tokio::test]
async fn test_episode_and_skill_stats_on_markdown() {
    let (store, dir) = markdown_store("episode_skill_stats").await;
    scenario_episode_and_skill_stats(store).await;
    std::fs::remove_dir_all(dir).ok();
}
