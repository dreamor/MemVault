//! Applicability of observations tied to a particular execution environment.
use crate::extractor::ENVIRONMENT_FACT_TAG;
use crate::models::Memory;
use chrono::{DateTime, Utc};

const SCOPE_PREFIX: &str = "env:scope:v1:";

fn fingerprint(id: &str, mode: &str, revision: &str) -> Option<String> {
    let parts = [id.trim(), mode.trim(), revision.trim()];
    if parts
        .iter()
        .any(|value| value.is_empty() || value.contains('\0'))
    {
        return None;
    }
    Some(crate::transcript::source_hash(parts.join("\0").as_bytes()))
}

pub(crate) fn current_scope() -> Option<String> {
    fingerprint(
        &std::env::var("MEMVAULT_ENVIRONMENT_ID").ok()?,
        &std::env::var("MEMVAULT_ENVIRONMENT_MODE").ok()?,
        &std::env::var("MEMVAULT_ENVIRONMENT_REVISION").ok()?,
    )
}

pub(crate) fn is_environment_fact(memory: &Memory) -> bool {
    memory
        .tags
        .iter()
        .any(|tag| tag == ENVIRONMENT_FACT_TAG || tag.starts_with(SCOPE_PREFIX))
}

fn stored_scope(memory: &Memory) -> Option<&str> {
    let mut scopes = memory
        .tags
        .iter()
        .filter_map(|tag| tag.strip_prefix(SCOPE_PREFIX));
    let scope = scopes.next()?;
    (scopes.next().is_none() && scope.len() == 64 && scope.bytes().all(|c| c.is_ascii_hexdigit()))
        .then_some(scope)
}

/// Call at extraction, never at approval, to bind a live observation to its origin.
/// Historical imports should pass `false`; candidate-supplied scope tags are not provenance.
pub fn capture_scope(memory: &mut Memory, live_observation: bool) {
    stamp_scope(
        memory,
        live_observation.then(current_scope).flatten().as_deref(),
    );
}

fn stamp_scope(memory: &mut Memory, scope: Option<&str>) {
    memory.tags.retain(|tag| !tag.starts_with(SCOPE_PREFIX));
    if is_environment_fact(memory)
        && let Some(scope) = scope
    {
        memory.tags.push(format!("{SCOPE_PREFIX}{scope}"));
    }
}

pub(crate) fn same_dedup_domain(existing: &Memory, incoming: Option<&Memory>) -> bool {
    // Delta merging must not attach a condition to ordinary prose or erase an exception.
    let guarded = |m: &Memory| crate::learning::conditions(m).next().is_some();
    if guarded(existing) || incoming.is_some_and(guarded) {
        let Some(other) = incoming else { return false };
        if existing.content != other.content
            || existing.instruction != other.instruction
            || !crate::learning::conditions(existing).eq(crate::learning::conditions(other))
        {
            return false;
        }
    }
    match (
        is_environment_fact(existing),
        incoming.filter(|m| is_environment_fact(m)),
    ) {
        (false, None) => true,
        (true, Some(incoming)) => {
            stored_scope(existing).is_some_and(|scope| stored_scope(incoming) == Some(scope))
        }
        _ => false,
    }
}

pub(crate) fn admits_injection(
    memory: &Memory,
    current_scope: Option<&str>,
    now: DateTime<Utc>,
) -> bool {
    // Conditional actions require explicit task facts, absent on ordinary injection paths.
    crate::learning::conditions(memory).next().is_none()
        && matches_environment(memory, current_scope, now)
}

pub(crate) fn matches_environment(
    memory: &Memory,
    current_scope: Option<&str>,
    now: DateTime<Utc>,
) -> bool {
    !is_environment_fact(memory)
        || (memory.human_reviewed
            && memory.expires_at.is_some_and(|expiry| now < expiry)
            && current_scope.is_some_and(|scope| stored_scope(memory) == Some(scope)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{MemoryType, Priority, SourceAgent};

    #[tokio::test]
    async fn writer_keeps_identical_observations_in_different_environments() {
        use crate::storage::sqlite::SqliteStore;
        use crate::writer::{MemoryWriter, WriteOutcome};
        use std::sync::Arc;

        let store = Arc::new(SqliteStore::in_memory().unwrap());
        let writer = MemoryWriter::new(store, None).with_enabled(true);
        let observation = |scope: Option<&str>| {
            let mut memory = Memory::new(
                MemoryType::Fact,
                "The local CLI is installed".into(),
                Priority::Reference,
                SourceAgent {
                    id: "test".into(),
                    agent_type: "test".into(),
                    session_id: None,
                },
            );
            if let Some(scope) = scope {
                memory.tags.push(ENVIRONMENT_FACT_TAG.into());
                stamp_scope(&mut memory, Some(scope));
            }
            memory
        };
        let sandbox = fingerprint("host-a", "sandbox", "r1").unwrap();
        let prod = fingerprint("host-a", "production", "r1").unwrap();
        assert!(matches!(
            writer
                .save(observation(Some(&sandbox)), None, false)
                .await
                .unwrap(),
            WriteOutcome::Inserted(_)
        ));
        assert!(matches!(
            writer
                .save(observation(Some(&prod)), None, false)
                .await
                .unwrap(),
            WriteOutcome::Inserted(_)
        ));
        assert!(matches!(
            writer
                .save(observation(Some(&prod)), None, false)
                .await
                .unwrap(),
            WriteOutcome::Skipped { .. }
        ));
        assert!(matches!(
            writer.save(observation(None), None, false).await.unwrap(),
            WriteOutcome::Inserted(_)
        ));
    }

    #[test]
    fn observation_requires_approval_matching_scope_and_freshness() {
        let mut memory = Memory::new(
            MemoryType::Fact,
            "CLI is installed".into(),
            Priority::Must,
            SourceAgent {
                id: "test".into(),
                agent_type: "test".into(),
                session_id: None,
            },
        );
        let now = Utc::now();
        let scope = fingerprint("host-a", "sandbox", "r1").unwrap();
        assert!(admits_injection(&memory, None, now));
        memory.tags.push(ENVIRONMENT_FACT_TAG.into());
        stamp_scope(&mut memory, Some(&scope));
        assert!(!admits_injection(&memory, Some(&scope), now));
        memory.human_reviewed = true;
        assert!(!admits_injection(&memory, Some(&scope), now));
        memory.expires_at = Some(now + chrono::Duration::days(1));
        assert!(admits_injection(&memory, Some(&scope), now));
        for (id, mode, rev) in [
            ("host-b", "sandbox", "r1"),
            ("host-a", "production", "r1"),
            ("host-a", "sandbox", "r2"),
        ] {
            let other = fingerprint(id, mode, rev).unwrap();
            assert!(!admits_injection(&memory, Some(&other), now));
            let mut other_memory = memory.clone();
            stamp_scope(&mut other_memory, Some(&other));
            assert!(!same_dedup_domain(&memory, Some(&other_memory)));
        }
        assert!(same_dedup_domain(&memory, Some(&memory)));
        assert!(!same_dedup_domain(&memory, None));
        assert!(!admits_injection(&memory, None, now));
        memory.expires_at = Some(now);
        assert!(!admits_injection(&memory, Some(&scope), now));
        memory.expires_at = None;
        capture_scope(&mut memory, false);
        assert!(!admits_injection(&memory, Some(&scope), now));
        assert!(!same_dedup_domain(&memory, Some(&memory)));
        assert!(fingerprint("host-a", "", "r1").is_none());
    }
}
