//! Episodic memory: record structured task outcomes as episode memories.
//!
//! One recorded outcome = one episode `Memory` row (searchable content, tags,
//! namespace) plus one `episodes` row (task/status/cause/lesson). The two
//! are linked 1:1 by memory id; deleting the memory cascades the record.

use crate::embedding::EmbeddingProvider;
use crate::error::{MemVaultError, Result};
use crate::intent::trigger_matches_context;
use crate::models::{
    EpisodeFilter, Memory, MemoryLayer, MemoryType, NEEDS_REVISION_TAG, OutcomeStatus, Priority,
    SKILL_DRAFT_TAG, SKILL_DRAFT_THRESHOLD, SkillMeta, SourceAgent,
};
use crate::outcome_inference::FRICTION_CAUSE_PREFIX;
use crate::storage::MemoryStore;
use tracing::{debug, warn};

/// Tag added by the automatic outcome-inference paths (CLI `outcome --infer`
/// and the MCP `infer_outcome` tool). Only these episodes are throttled; a
/// caller who explicitly records an outcome is never silently dropped.
pub const AUTO_INFERRED_TAG: &str = "auto-inferred";
/// Explicit host/API outcomes recorded without a session id cannot participate
/// in session-scoped dedupe or attribution. They stay reviewable, but carry
/// this tag so audits can separate them from session-backed episodes.
pub const UNATTRIBUTED_TAG: &str = "unattributed";

/// A single long-running session can cross the friction threshold on many
/// successive Stop events and infer a different task each time. Five distinct
/// automatic episodes per hour is enough context for reflection without
/// letting one busy session fill the episode table.
pub const DEFAULT_AUTO_EPISODE_MAX_PER_HOUR: usize = 5;

/// Everything needed to record one task outcome.
#[derive(Debug, Clone)]
pub struct OutcomeInput {
    /// What the agent was trying to do.
    pub task: String,
    pub status: OutcomeStatus,
    /// Attribution of the outcome, when known.
    pub cause: Option<String>,
    /// Coarse task category (deploy/debug/refactor/...) used later for
    /// lesson matching at session start.
    pub task_type: Option<String>,
    /// The skill the agent followed, if any — attributes this outcome to the
    /// skill's success/failure statistics (procedural memory tracking).
    pub skill_id: Option<String>,
    pub tags: Vec<String>,
    pub namespace: String,
    pub source_agent: SourceAgent,
    pub outcome_provenance: Option<crate::models::OutcomeProvenance>,
}

/// A recorded outcome: the saved episode memory and whether it got a vector.
#[derive(Debug, Clone)]
pub struct RecordedOutcome {
    pub memory: Memory,
    pub embedded: bool,
    /// The skill this outcome was attributed to, if attribution happened.
    pub attributed_skill: Option<String>,
    /// Skills flagged `needs-revision` because this failure's task_type
    /// matched their trigger — their procedure may be at fault.
    pub flagged_skills: Vec<String>,
    /// A newly created skill-draft memory id, when repeated same-type
    /// successes crossed the distillation threshold for the first time.
    pub skill_draft_id: Option<String>,
    /// `Some(id)` when this outcome was already on record for the agent's
    /// session (same request group, or for provenance-less callers the same
    /// task/status/cause): no episode row was written and the returned
    /// `memory` is the pre-existing one. Session-scoped idempotency — a host
    /// Stop hook fires once per assistant turn, so without this the same
    /// request would be appended over and over. Callers must not re-run
    /// downstream reflection/effectiveness on a duplicate.
    pub duplicate_of: Option<String>,
    /// True when the episode was not written because this session had already
    /// reached its automatic-episode budget for the current hour. `memory`
    /// then refers to the last retained episode, not the attempted outcome.
    pub throttled: bool,
}

impl RecordedOutcome {
    pub fn recording_status(&self) -> &'static str {
        if self.throttled {
            "throttled"
        } else if self.duplicate_of.is_some() {
            "duplicate"
        } else {
            "recorded"
        }
    }

    pub fn written(&self) -> bool {
        !self.throttled && self.duplicate_of.is_none()
    }

    pub fn retained_episode_id(&self) -> Option<&str> {
        self.throttled.then_some(self.memory.id.as_str())
    }

    /// No episode represents this attempt when it was budget-suppressed.
    pub fn outcome_memory(&self) -> Option<&Memory> {
        (!self.throttled).then_some(&self.memory)
    }
}

/// Human-searchable content for an episode memory: status tag + task, with
/// the cause appended when present. Keeps the raw task text verbatim so
/// keyword search over "what failed" works without parsing structure.
fn episode_content(input: &OutcomeInput) -> String {
    let mut content = format!("[{}] {}", input.status.as_str(), input.task);
    if let Some(ref cause) = input.cause {
        content.push_str(&format!(" — cause: {cause}"));
    }
    content
}

/// Tags for the episode memory: caller tags plus status and task_type, so
/// keyword retrieval can hit both without structured filters.
fn episode_tags(input: &OutcomeInput) -> Vec<String> {
    let mut tags = input.tags.clone();
    let status_tag = input.status.as_str().to_string();
    if !tags.iter().any(|t| t == &status_tag) {
        tags.push(status_tag);
    }
    if let Some(ref tt) = input.task_type
        && !tags.iter().any(|t| t == tt)
    {
        tags.push(tt.clone());
    }
    tags
}

fn auto_episode_limit_per_hour() -> usize {
    std::env::var("MEMVAULT_AUTO_EPISODE_MAX_PER_HOUR")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(DEFAULT_AUTO_EPISODE_MAX_PER_HOUR)
}

fn should_throttle_auto_episode(recent: usize, limit: usize) -> bool {
    limit > 0 && recent >= limit
}

/// Tag every skill whose trigger matches a failed task's type as
/// `needs-revision`. A procedure that was followed and still failed is the
/// prime suspect — flag it for human revision (never auto-edit; the version
/// bump happens when a person actually changes the skill).
async fn flag_skills_for_revision(
    store: &dyn MemoryStore,
    task_type: &str,
    namespace: &str,
) -> Vec<String> {
    let mut flagged = Vec::new();

    let mut namespaces: Vec<String> = vec![namespace.to_string()];
    if namespace != "global" {
        namespaces.push("global".to_string());
    }

    for ns in namespaces {
        let query = crate::models::SearchQuery {
            query: String::new(),
            namespace: Some(ns.clone()),
            type_filter: Some(MemoryType::Skill),
            top_k: 100,
            ..crate::models::SearchQuery::new(String::new())
        };
        let candidates = match store.search(query).await {
            Ok(o) => o.results,
            Err(e) => {
                warn!(error = %e, "failed to list skills for revision flagging");
                continue;
            }
        };
        for r in candidates {
            let mut mem = r.memory;
            if mem.superseded_by.is_some() || mem.layer == MemoryLayer::L0 {
                continue;
            }
            let Some(ref meta) = mem.skill_meta else {
                continue;
            };
            let Some(ref trigger) = meta.trigger else {
                continue;
            };
            if !trigger_matches_context(trigger, task_type) {
                continue;
            }
            if mem.tags.iter().any(|t| t == NEEDS_REVISION_TAG) {
                // Already flagged — still report it so callers can surface
                // the hint, but don't write again.
                if !flagged.contains(&mem.id) {
                    flagged.push(mem.id.clone());
                }
                continue;
            }
            mem.tags.push(NEEDS_REVISION_TAG.to_string());
            mem.updated_at = chrono::Utc::now();
            match store.update(mem.clone()).await {
                Ok(_) => {
                    if !flagged.contains(&mem.id) {
                        flagged.push(mem.id.clone());
                    }
                }
                Err(e) => {
                    warn!(skill_id = %mem.id, error = %e, "failed to flag skill for revision")
                }
            }
        }
    }
    flagged
}

pub(crate) fn step_signature(steps: &[String]) -> Vec<String> {
    let mut normalized: Vec<_> = steps
        .iter()
        .map(|step| {
            step.split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .to_lowercase()
        })
        .filter(|step| !step.is_empty())
        .collect();
    // Seeds are independent past requests, not ordered procedural steps.
    normalized.sort_unstable();
    normalized.dedup();
    normalized
}

/// Whether an episode task can seed a procedural draft: a concrete request
/// with an action verb. Questions, acknowledgments and pasted host envelopes
/// distill into steps nobody can follow (observed: draft steps like
/// "这两个你联网再核查一下…对不对" and raw `# Response annotations:` blocks).
fn actionable_seed_task(task: &str) -> bool {
    let trimmed = task.trim();
    let chars = trimmed.chars().count();
    if !(8..=200).contains(&chars) {
        return false;
    }
    if crate::transcript::is_acknowledgment(trimmed)
        || crate::transcript::internal_contamination(trimmed).is_some()
    {
        return false;
    }
    if trimmed.contains("# Response annotations") || trimmed.contains("## My request:") {
        return false;
    }
    if trimmed.contains('?') || trimmed.contains('？') {
        return false;
    }
    const QUESTION_MARKERS: &[&str] = &[
        "吗",
        "是不是",
        "对不对",
        "是否",
        "好不好",
        "行不行",
        "可以吗",
        "怎么样",
        "咋样",
    ];
    if QUESTION_MARKERS
        .iter()
        .any(|marker| trimmed.contains(marker))
    {
        return false;
    }
    const ACTION_VERBS: &[&str] = &[
        "修复",
        "修改",
        "实现",
        "添加",
        "新增",
        "删除",
        "移除",
        "更新",
        "重构",
        "优化",
        "验证",
        "测试",
        "部署",
        "审查",
        "审核",
        "合并",
        "提交",
        "推送",
        "运行",
        "执行",
        "检查",
        "排查",
        "清理",
        "配置",
        "安装",
        "升级",
        "迁移",
        "回滚",
        "生成",
        "发布",
        "校对",
        "分析",
        "调研",
        "整理",
        "编写",
        "fix",
        "implement",
        "add",
        "remove",
        "update",
        "refactor",
        "verify",
        "test",
        "deploy",
        "review",
        "merge",
        "push",
        "run",
        "check",
        "clean",
        "configure",
        "install",
        "upgrade",
        "migrate",
        "generate",
        "release",
        "analyze",
        "research",
        "write",
        "build",
        "ship",
        "create",
        "move",
        "rename",
        "improve",
        "handle",
        "investigate",
        "diagnose",
        "reproduce",
        "inspect",
        "read",
        "trace",
        "monitor",
        "document",
        "sync",
    ];
    let lower = trimmed.to_lowercase();
    ACTION_VERBS.iter().any(|verb| lower.contains(verb))
}

/// Repeated same-type success may be a reusable procedure in disguise. Once
/// the count of successes for a task_type reaches [`SKILL_DRAFT_THRESHOLD`],
/// propose ONE skill draft (trigger = task_type, steps seeded from the task
/// descriptions) and put it in the review queue — distillation proposes,
/// humans dispose. Returns the draft's id, or `None` when the threshold
/// isn't reached or a draft already exists for that label or those steps.
async fn maybe_draft_skill(store: &dyn MemoryStore, input: &OutcomeInput) -> Option<String> {
    let task_type = input.task_type.as_deref()?;

    let filter = EpisodeFilter {
        task_type: Some(task_type.to_string()),
        status: Some(OutcomeStatus::Success),
        namespace: Some(input.namespace.clone()),
        session_id: None,
        limit: 200,
    };
    let successes = match store.list_episodes(filter).await {
        Ok(e) => e,
        Err(e) => {
            warn!(error = %e, "failed to count successes for skill drafting");
            return None;
        }
    };
    if successes.len() < SKILL_DRAFT_THRESHOLD {
        return None;
    }

    // Seed only from actionable, distinct requests. The old code took the
    // first N episodes of the task type regardless of quality, so a single
    // chat fragment or question could become a permanent "procedure".
    let mut steps: Vec<String> = Vec::new();
    let mut seen: Vec<Vec<String>> = Vec::new();
    for success in &successes {
        if !actionable_seed_task(&success.task) {
            continue;
        }
        let normalized = step_signature(std::slice::from_ref(&success.task));
        if normalized.is_empty() || seen.contains(&normalized) {
            continue;
        }
        seen.push(normalized);
        steps.push(success.task.clone());
        if steps.len() == SKILL_DRAFT_THRESHOLD {
            break;
        }
    }
    if steps.len() < SKILL_DRAFT_THRESHOLD {
        return None;
    }
    let signature = step_signature(&steps);

    // The task label is judge-authored. Compare the actual seeded steps too,
    // rather than comparing the nearly identical draft description template.
    let mut offset = 0;
    const PAGE_SIZE: usize = 100;
    loop {
        let existing = match store.list(Some(&input.namespace), PAGE_SIZE, offset).await {
            Ok(page) => page,
            Err(error) => {
                warn!(%error, "failed to check for duplicate skill drafts");
                return None;
            }
        };
        if existing.iter().any(|memory| {
            memory.memory_type == MemoryType::Skill
                && !crate::router::is_archived(memory)
                && memory.superseded_by.is_none()
                && !memory.is_expired_at(chrono::Utc::now())
                && memory.tags.iter().any(|t| t == SKILL_DRAFT_TAG)
                && (memory.tags.iter().any(|t| t == task_type)
                    || memory.skill_meta.as_ref().is_some_and(|meta| {
                        !signature.is_empty() && step_signature(&meta.steps) == signature
                    }))
        }) {
            return None;
        }
        if existing.len() < PAGE_SIZE {
            break;
        }
        offset += existing.len();
    }

    if let Some(step) = steps
        .iter()
        .find(|step| crate::transcript::internal_contamination(step).is_some())
    {
        warn!(reason = "canonical codex internal goal envelope", source_hash = %crate::transcript::source_hash(step.as_bytes()), "skill drafting skipped internal scaffolding in prior episode task");
        return None;
    }
    let mut draft = Memory::new(
        MemoryType::Skill,
        format!(
            "Skill draft: '{}' workflow (distilled from {} successes) — steps need human review",
            task_type,
            successes.len()
        ),
        Priority::Reference,
        input.source_agent.clone(),
    );
    draft.namespace = input.namespace.clone();
    draft.tags = vec![SKILL_DRAFT_TAG.to_string(), task_type.to_string()];
    draft.layer = MemoryLayer::L1;
    draft.skill_meta = Some(SkillMeta {
        trigger: Some(task_type.to_string()),
        steps,
        verification: None,
        version: 1,
    });
    // ai_generated=true + human_reviewed=false (Memory::new defaults) → the
    // draft lands in the review queue rather than being trusted outright.

    match store.save(draft.clone()).await {
        Ok(saved) => Some(saved.id),
        Err(e) => {
            warn!(error = %e, "failed to save skill draft");
            None
        }
    }
}

/// Normalize a recorded cause for the session-scoped idempotency comparison.
///
/// The rule floor renders a bumpy-but-cleanly-ended session as
/// `session had friction before ending cleanly (retry×1, rejection×0,
/// correction×6)`, and those counters accumulate over the life of a session.
/// Re-inferring the same session on a later Stop therefore yields a textually
/// different cause for what is still one outcome — 16 episodes were recorded
/// for a single Codex session this way. Collapsing every counter variant onto
/// the shared prefix keeps the guard working, while any other cause (an
/// LLM-authored one, a terminal detail, a human-supplied one) is still
/// compared verbatim so genuinely different outcomes keep recording.
fn normalize_outcome_cause(cause: Option<&str>) -> Option<&str> {
    cause.map(|c| {
        if c.starts_with(FRICTION_CAUSE_PREFIX) {
            FRICTION_CAUSE_PREFIX
        } else {
            c
        }
    })
}

/// Verify supplied trace claims against actual available L0 rows. No scanning,
/// no synthetic ids and no new evidence retention. Exact content matching is
/// intentionally conservative: truncated/grouped inputs may have no link.
pub(crate) async fn verified_source_trace_ids(
    store: &dyn MemoryStore,
    provenance: Option<&crate::models::OutcomeProvenance>,
    agent: &SourceAgent,
    task: &str,
    cause: Option<&str>,
) -> Vec<String> {
    let Some(provenance) = provenance else {
        return Vec::new();
    };
    let Some(session_id) = agent.session_id.as_ref() else {
        return Vec::new();
    };
    let task_hash = crate::transcript::source_hash(task.as_bytes());
    let cause_hash = cause.map(|c| crate::transcript::source_hash(c.as_bytes()));
    let mut ids = Vec::new();
    for id in &provenance.source_trace_ids {
        if ids.contains(id) {
            continue;
        }
        let Ok(memory) = store.get(id).await else {
            continue;
        };
        let hash = crate::transcript::source_hash(memory.content.as_bytes());
        if memory.id == *id
            && memory.layer == MemoryLayer::L0
            && memory
                .namespace
                .starts_with(crate::trace::TRACE_NAMESPACE_PREFIX)
            && memory
                .tags
                .iter()
                .any(|t| t == crate::trace::TRACE_SOURCE_TAG)
            && memory.source_agent.id == agent.id
            && memory.source_agent.session_id.as_ref() == Some(session_id)
            && (hash == task_hash || cause_hash.as_ref() == Some(&hash))
        {
            ids.push(memory.id);
        }
    }
    ids
}

/// Known request row identities distinguish repeated executions with identical
/// text. Legacy/manual None (or partial metadata with no group) retains the
/// historical session/task/status/cause comparison; append/hash changes within
/// one known group do not create a new execution.
fn same_request_group(
    previous: Option<&crate::models::OutcomeProvenance>,
    current: Option<&crate::models::OutcomeProvenance>,
) -> bool {
    match (previous, current) {
        (Some(previous), Some(current))
            if !previous.task_seq_group.is_empty() && !current.task_seq_group.is_empty() =>
        {
            request_groups_overlap(&previous.task_seq_group, &current.task_seq_group)
        }
        _ => true,
    }
}

/// Two provenance groups identify the same request when their sequence sets
/// are equal or one contains the other. The containment case is a continuation:
/// a bare acknowledgment ("好") is merged into the parent group, so the later
/// Stop sees `[parent..., ack]` while the first Stop saw `[parent...]`. Both are
/// one request — first verdict wins, never a second episode for the same work.
pub(crate) fn request_groups_overlap(previous: &[usize], current: &[usize]) -> bool {
    previous == current
        || previous.iter().all(|seq| current.contains(seq))
        || current.iter().all(|seq| previous.contains(seq))
}

/// Record one task outcome: save the episode memory (embedding when an
/// embedder is available), then attach the structured record.
///
/// Episodes are L1 raw experience at BACKGROUND priority — promotion to
/// lessons/instructions happens in the reflection step, not here.
pub async fn record_outcome(
    store: &dyn MemoryStore,
    input: OutcomeInput,
    embedder: Option<&dyn EmbeddingProvider>,
) -> Result<RecordedOutcome> {
    record_with_origin(store, input, embedder, false).await
}

pub async fn record_inferred_outcome(
    store: &dyn MemoryStore,
    input: OutcomeInput,
    embedder: Option<&dyn EmbeddingProvider>,
) -> Result<RecordedOutcome> {
    record_with_origin(store, input, embedder, true).await
}

async fn record_with_origin(
    store: &dyn MemoryStore,
    input: OutcomeInput,
    embedder: Option<&dyn EmbeddingProvider>,
    automatic: bool,
) -> Result<RecordedOutcome> {
    let outcome = record_episode(store, input, embedder, automatic).await?;
    let origin = if automatic { "automatic" } else { "explicit" };
    metrics::counter!("memvault_episode_recording_total", "origin" => origin, "status" => outcome.recording_status()).increment(1);
    Ok(outcome)
}

async fn record_episode(
    store: &dyn MemoryStore,
    mut input: OutcomeInput,
    embedder: Option<&dyn EmbeddingProvider>,
    automatic: bool,
) -> Result<RecordedOutcome> {
    input.tags.retain(|tag| tag != AUTO_INFERRED_TAG);
    if automatic {
        input.tags.push(AUTO_INFERRED_TAG.to_string());
    }
    for (field, text) in [
        ("task", Some(input.task.as_str())),
        ("task_type", input.task_type.as_deref()),
        ("cause", input.cause.as_deref()),
    ] {
        if let Some(text) = text
            && let Some(reason) = crate::transcript::internal_contamination(text)
        {
            let hash = crate::transcript::source_hash(text.as_bytes());
            warn!(field, reason, source_hash = %hash, "episode skipped internal scaffolding");
            return Err(MemVaultError::InvalidInput(format!(
                "internal scaffolding in {field}: {reason} (sha256:{hash})"
            )));
        }
    }
    let verified_ids = verified_source_trace_ids(
        store,
        input.outcome_provenance.as_ref(),
        &input.source_agent,
        &input.task,
        input.cause.as_deref(),
    )
    .await;
    if let Some(provenance) = input.outcome_provenance.as_mut() {
        provenance.source_trace_ids = verified_ids;
    }
    // Session-scoped idempotency (docs/DESIGN.md §9.1.1, extended from delta
    // write): a Stop hook fires once per assistant turn and derives the
    // session's `task` from the same opening turn each time, so a naive
    // re-record appends byte-identical episodes forever. When this exact
    // outcome (same agent session, task, status, cause) is already on record,
    // return it instead of inserting a duplicate; a genuinely different
    // outcome for the session still records. `cause` is compared through
    // `normalize_outcome_cause`, because the rule floor embeds the session's
    // *cumulative* friction counters in it — without that, a long session
    // re-inferred on every Stop looks like a new outcome every time.
    if let Some(ref session_id) = input.source_agent.session_id {
        let existing = store
            .list_episodes(EpisodeFilter {
                session_id: Some(session_id.clone()),
                limit: 200,
                ..EpisodeFilter::default()
            })
            .await?;
        // One episode per request group. Two Stops that re-infer the same
        // group can disagree on status (success → failure) and always produce
        // different LLM cause wording; treating those as new outcomes appended
        // duplicate episodes and a derived lesson for the same request. When
        // both sides carry a request group, that group alone is the identity —
        // first verdict wins. Provenance-less (manual) callers keep the old
        // task/status/cause comparison, so genuinely distinct manual outcomes
        // still append.
        if let Some(dup) = existing.iter().find(|e| {
            let same_group = matches!(
                (e.outcome_provenance.as_ref(), input.outcome_provenance.as_ref()),
                (Some(previous), Some(current))
                    if !previous.task_seq_group.is_empty()
                        && !current.task_seq_group.is_empty()
                        && request_groups_overlap(
                            &previous.task_seq_group,
                            &current.task_seq_group,
                        )
            );
            same_group
                || (e.task == input.task
                    && same_request_group(
                        e.outcome_provenance.as_ref(),
                        input.outcome_provenance.as_ref(),
                    )
                    && e.status == input.status
                    && normalize_outcome_cause(e.cause.as_deref())
                        == normalize_outcome_cause(input.cause.as_deref()))
        }) {
            let memory = store.get(&dup.memory_id).await?;
            debug!(
                id = %dup.memory_id,
                session_id = %session_id,
                "episode already recorded for this session; skipping duplicate"
            );
            return Ok(RecordedOutcome {
                memory,
                embedded: false,
                attributed_skill: None,
                flagged_skills: Vec::new(),
                skill_draft_id: None,
                duplicate_of: Some(dup.memory_id.clone()),
                throttled: false,
            });
        }

        // A long session may infer a genuinely different task on every Stop.
        // Session-scoped idempotency above cannot catch those, so cap only
        // automatic episodes within a rolling hour. Explicit recordings are
        // exempt from the budget but still participate in deduplication.
        if automatic {
            let limit = auto_episode_limit_per_hour();
            if limit > 0 {
                let cutoff = chrono::Utc::now() - chrono::Duration::hours(1);
                let mut recent_auto = Vec::new();
                for episode in &existing {
                    if episode.occurred_at < cutoff {
                        break;
                    }
                    let memory = store.get(&episode.memory_id).await?;
                    if memory.tags.iter().any(|tag| tag == AUTO_INFERRED_TAG) {
                        recent_auto.push((episode.memory_id.clone(), memory));
                        if should_throttle_auto_episode(recent_auto.len(), limit) {
                            break;
                        }
                    }
                }
                if should_throttle_auto_episode(recent_auto.len(), limit)
                    && let Some((newest_id, newest_memory)) = recent_auto.first()
                {
                    warn!(
                        session_id = %session_id,
                        limit,
                        retained_id = %newest_id,
                        "automatic episode budget reached for this session; skipping"
                    );
                    return Ok(RecordedOutcome {
                        memory: newest_memory.clone(),
                        embedded: false,
                        attributed_skill: None,
                        flagged_skills: Vec::new(),
                        skill_draft_id: None,
                        duplicate_of: None,
                        throttled: true,
                    });
                }
            }
        }
    }

    let mut mem = Memory::new(
        MemoryType::Episode,
        episode_content(&input),
        Priority::Background,
        input.source_agent.clone(),
    );
    mem.namespace = input.namespace.clone();
    mem.tags = episode_tags(&input);
    mem.layer = MemoryLayer::L1;
    mem.source_trace_ids = input
        .outcome_provenance
        .as_ref()
        .map(|p| p.source_trace_ids.clone())
        .unwrap_or_default();
    if let Some(reason) = crate::transcript::internal_contamination(&mem.content) {
        return Err(MemVaultError::InvalidInput(format!(
            "internal scaffolding in episode content: {reason} (sha256:{})",
            crate::transcript::source_hash(mem.content.as_bytes())
        )));
    }

    let embed_text = mem.content.clone();
    let mut embedded = false;

    let saved = if let Some(embedder) = embedder {
        match embedder.embed(&[embed_text]).await {
            Ok(embeddings) if !embeddings.is_empty() => {
                embedded = true;
                store
                    .save_with_embedding(mem, embeddings.into_iter().next().unwrap())
                    .await?
            }
            Ok(_) => store.save(mem).await?,
            Err(e) => {
                warn!("Episode auto-embedding failed, saving without: {}", e);
                store.save(mem).await?
            }
        }
    } else {
        store.save(mem).await?
    };

    let record = crate::models::EpisodeRecord {
        memory_id: saved.id.clone(),
        task: input.task.clone(),
        task_type: input.task_type.clone(),
        status: input.status,
        cause: input.cause.clone(),
        lesson: None,
        lesson_memory_id: None,
        outcome_provenance: input.outcome_provenance.clone(),
        occurred_at: saved.created_at,
    };

    if let Err(e) = store.record_episode(record).await {
        // Best-effort cleanup: an episode memory without its outcome record is
        // an orphan the rest of the pipeline cannot interpret.
        if let Err(cleanup_err) = store.delete(&saved.id).await {
            warn!(
                id = %saved.id,
                error = %cleanup_err,
                "failed to roll back orphan episode memory"
            );
        }
        return Err(e);
    }

    // Skill attribution: feed this outcome into the followed skill's stats.
    // A bad skill_id is a caller error — fail loudly rather than silently
    // drop the attribution.
    let mut attributed_skill = None;
    if let Some(ref skill_id) = input.skill_id {
        let skill = store.get(skill_id).await?;
        if skill.memory_type != MemoryType::Skill {
            return Err(MemVaultError::InvalidInput(format!(
                "skill_id '{}' is not a skill memory (type: {:?})",
                skill_id, skill.memory_type
            )));
        }
        store
            .record_skill_outcome(skill_id, input.status == OutcomeStatus::Success)
            .await?;
        attributed_skill = Some(skill_id.clone());
    }

    // Version-evolution signal: a failed/partial task whose type matches a
    // skill trigger flags that skill for human revision.
    let mut flagged_skills = Vec::new();
    if input.status != OutcomeStatus::Success
        && let Some(ref task_type) = input.task_type
    {
        flagged_skills = flag_skills_for_revision(store, task_type, &input.namespace).await;
    }

    // Distillation signal: repeated same-type success may propose a skill.
    let mut skill_draft_id = None;
    if input.status == OutcomeStatus::Success {
        skill_draft_id = maybe_draft_skill(store, &input).await;
    }

    Ok(RecordedOutcome {
        memory: saved,
        embedded,
        attributed_skill,
        flagged_skills,
        skill_draft_id,
        duplicate_of: None,
        throttled: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::OutcomeStatus;
    use crate::storage::sqlite::SqliteStore;

    fn agent() -> SourceAgent {
        SourceAgent {
            id: "test-agent".to_string(),
            agent_type: "coding-assistant".to_string(),
            session_id: Some("sess_1".to_string()),
        }
    }

    fn input(task: &str, status: OutcomeStatus) -> OutcomeInput {
        OutcomeInput {
            task: task.into(),
            status,
            cause: None,
            task_type: None,
            skill_id: None,
            tags: vec!["project-x".into()],
            namespace: "global".into(),
            source_agent: agent(),
            outcome_provenance: None,
        }
    }

    struct NeverEmbed;
    #[async_trait::async_trait]
    impl EmbeddingProvider for NeverEmbed {
        async fn embed(&self, _: &[String]) -> Result<Vec<Vec<f32>>> {
            panic!("contaminated episode must be rejected before embedding")
        }
        fn dimension(&self) -> usize {
            2
        }
    }

    #[tokio::test]
    async fn contaminated_outcome_rejected_before_embedding_save_and_error_is_hash_only() {
        let store = SqliteStore::in_memory().unwrap();
        let mut candidate = input("synthetic task", OutcomeStatus::Failure);
        candidate.cause = Some(crate::transcript::SYNTHETIC_INTERNAL_GOAL.into());
        let err = record_outcome(&store, candidate, Some(&NeverEmbed))
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("sha256:"));
        assert!(!err.contains("Continue working toward"));
        assert_eq!(store.list(None, 100, 0).await.unwrap().len(), 0);
        assert_eq!(
            store
                .list_episodes(EpisodeFilter::default())
                .await
                .unwrap()
                .len(),
            0
        );
    }

    #[tokio::test]
    async fn metadata_changes_do_not_break_outcome_dedup_or_overwrite_original_provenance() {
        let store = SqliteStore::in_memory().unwrap();
        let mut candidate = input("synthetic deploy", OutcomeStatus::Failure);
        candidate.cause = Some("disk full".into());
        candidate.outcome_provenance = Some(crate::models::OutcomeProvenance {
            transcript_format: "codex_rollout".into(),
            selector_version: "active-request-v1".into(),
            task_seq_group: vec![2],
            evidence_seq_group: Vec::new(),
            evidence_start_seq: 2,
            evidence_end_seq: 5,
            source_hash: "a".repeat(64),
            window_hash: "b".repeat(64),
            source_trace_ids: Vec::new(),
        });
        let first = record_outcome(&store, candidate.clone(), None)
            .await
            .unwrap();
        candidate
            .outcome_provenance
            .as_mut()
            .unwrap()
            .evidence_end_seq = 99;
        candidate.outcome_provenance.as_mut().unwrap().source_hash = "c".repeat(64);
        let again = record_outcome(&store, candidate, Some(&NeverEmbed))
            .await
            .unwrap();
        assert_eq!(
            again.duplicate_of.as_deref(),
            Some(first.memory.id.as_str())
        );
        assert_eq!(
            store
                .get_episode(&first.memory.id)
                .await
                .unwrap()
                .outcome_provenance
                .unwrap()
                .evidence_end_seq,
            5
        );
        assert_eq!(store.list(None, 100, 0).await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn test_record_outcome_creates_memory_and_record() {
        let store = SqliteStore::in_memory().unwrap();
        let mut input = input("deploy the api", OutcomeStatus::Failure);
        input.cause = Some("missing env var".into());
        input.task_type = Some("deploy".into());

        let recorded = record_outcome(&store, input, None).await.unwrap();

        assert!(recorded.memory.id.starts_with("mem_"));
        assert!(!recorded.embedded);
        assert_eq!(recorded.memory.memory_type, MemoryType::Episode);
        assert_eq!(recorded.memory.priority, Priority::Background);
        assert_eq!(recorded.memory.layer, MemoryLayer::L1);
        assert!(recorded.memory.content.contains("deploy the api"));
        assert!(recorded.memory.content.contains("[failure]"));
        assert!(recorded.memory.tags.contains(&"failure".to_string()));
        assert!(recorded.memory.tags.contains(&"deploy".to_string()));
        assert!(recorded.memory.tags.contains(&"project-x".to_string()));

        let episode = store.get_episode(&recorded.memory.id).await.unwrap();
        assert_eq!(episode.task, "deploy the api");
        assert_eq!(episode.status, OutcomeStatus::Failure);
        assert_eq!(episode.cause.as_deref(), Some("missing env var"));
        assert_eq!(episode.task_type.as_deref(), Some("deploy"));
        assert!(episode.lesson.is_none());
    }

    #[tokio::test]
    async fn test_record_outcome_success_keeps_task_verbatim() {
        let store = SqliteStore::in_memory().unwrap();
        let recorded = record_outcome(
            &store,
            input("fix the flaky test", OutcomeStatus::Success),
            None,
        )
        .await
        .unwrap();
        assert_eq!(recorded.memory.content, "[success] fix the flaky test");
    }

    #[tokio::test]
    async fn test_episode_content_includes_cause() {
        let mut input = input("build the image", OutcomeStatus::Failure);
        input.cause = Some("registry timeout".into());
        let content = episode_content(&input);
        assert!(content.contains("build the image"));
        assert!(content.contains("registry timeout"));
    }

    #[tokio::test]
    async fn test_episode_tags_no_duplicates() {
        let mut input = input("task", OutcomeStatus::Success);
        input.tags = vec!["success".into(), "deploy".into()];
        input.task_type = Some("deploy".into());
        let tags = episode_tags(&input);
        assert_eq!(tags.iter().filter(|t| *t == "success").count(), 1);
        assert_eq!(tags.iter().filter(|t| *t == "deploy").count(), 1);
    }

    async fn make_skill(store: &SqliteStore) -> String {
        let mut mem = Memory::new(
            MemoryType::Skill,
            "deploy runbook".to_string(),
            Priority::Reference,
            agent(),
        );
        mem.skill_meta = Some(crate::models::SkillMeta {
            trigger: Some("deploy".into()),
            steps: vec!["check env".into()],
            verification: None,
            version: 1,
        });
        let id = mem.id.clone();
        store.save(mem).await.unwrap();
        id
    }

    #[tokio::test]
    async fn test_skill_attribution_success_and_failure() {
        let store = SqliteStore::in_memory().unwrap();
        let skill_id = make_skill(&store).await;

        let mut ok = input("deploy the dashboard", OutcomeStatus::Success);
        ok.skill_id = Some(skill_id.clone());
        let recorded = record_outcome(&store, ok, None).await.unwrap();
        assert_eq!(
            recorded.attributed_skill.as_deref(),
            Some(skill_id.as_str())
        );

        let mut bad = input("deploy the api", OutcomeStatus::Failure);
        bad.skill_id = Some(skill_id.clone());
        record_outcome(&store, bad, None).await.unwrap();

        let stats = store
            .get_skill_stats(&skill_id)
            .await
            .unwrap()
            .expect("tracked");
        assert_eq!(stats.success_count, 1);
        assert_eq!(stats.failure_count, 1);
    }

    #[tokio::test]
    async fn test_skill_attribution_missing_skill_errors() {
        let store = SqliteStore::in_memory().unwrap();
        let mut input = input("deploy", OutcomeStatus::Success);
        input.skill_id = Some("mem_nonexistent".into());
        let err = record_outcome(&store, input, None).await.unwrap_err();
        assert!(matches!(err, crate::error::MemVaultError::NotFound(_)));
    }

    #[tokio::test]
    async fn test_skill_attribution_non_skill_memory_rejected() {
        let store = SqliteStore::in_memory().unwrap();
        // A plain fact memory, not a skill.
        let fact = Memory::new(
            MemoryType::Fact,
            "not a skill".to_string(),
            Priority::Reference,
            agent(),
        );
        let fact_id = fact.id.clone();
        store.save(fact).await.unwrap();

        let mut input = input("deploy", OutcomeStatus::Success);
        input.skill_id = Some(fact_id);
        let err = record_outcome(&store, input, None).await.unwrap_err();
        assert!(matches!(err, crate::error::MemVaultError::InvalidInput(_)));
    }

    #[tokio::test]
    async fn test_failure_flags_matching_skill_for_revision() {
        let store = SqliteStore::in_memory().unwrap();
        let skill_id = make_skill(&store).await; // trigger: "deploy"

        let mut fail = input("deploy the dashboard", OutcomeStatus::Failure);
        fail.cause = Some("bad step".into());
        fail.task_type = Some("deploy".into());
        let recorded = record_outcome(&store, fail, None).await.unwrap();

        assert_eq!(recorded.flagged_skills, vec![skill_id.clone()]);
        let skill = store.get(&skill_id).await.unwrap();
        assert!(
            skill
                .tags
                .iter()
                .any(|t| t == crate::models::NEEDS_REVISION_TAG),
            "matching skill must be tagged needs-revision after a failure"
        );
    }

    #[tokio::test]
    async fn test_success_does_not_flag_skills() {
        let store = SqliteStore::in_memory().unwrap();
        let skill_id = make_skill(&store).await;

        let mut ok = input("deploy the dashboard", OutcomeStatus::Success);
        ok.task_type = Some("deploy".into());
        let recorded = record_outcome(&store, ok, None).await.unwrap();

        assert!(recorded.flagged_skills.is_empty());
        let skill = store.get(&skill_id).await.unwrap();
        assert!(
            !skill
                .tags
                .iter()
                .any(|t| t == crate::models::NEEDS_REVISION_TAG)
        );
    }

    #[tokio::test]
    async fn test_failure_without_matching_trigger_flags_nothing() {
        let store = SqliteStore::in_memory().unwrap();
        let skill_id = make_skill(&store).await; // trigger: "deploy"

        let mut fail = input("refactor the auth module", OutcomeStatus::Failure);
        fail.cause = Some("broke tests".into());
        fail.task_type = Some("refactor".into());
        let recorded = record_outcome(&store, fail, None).await.unwrap();

        assert!(recorded.flagged_skills.is_empty());
        let skill = store.get(&skill_id).await.unwrap();
        assert!(
            !skill
                .tags
                .iter()
                .any(|t| t == crate::models::NEEDS_REVISION_TAG)
        );
    }

    fn success_input(task: &str, task_type: &str) -> OutcomeInput {
        let mut i = input(task, OutcomeStatus::Success);
        i.task_type = Some(task_type.to_string());
        i
    }

    #[tokio::test]
    async fn test_third_success_drafts_a_skill() {
        let store = SqliteStore::in_memory().unwrap();

        for (n, task) in [
            (1, "deploy the dashboard"),
            (2, "deploy the api"),
            (3, "deploy the worker"),
        ] {
            let recorded = record_outcome(&store, success_input(task, "deploy"), None)
                .await
                .unwrap();
            if n < 3 {
                assert!(
                    recorded.skill_draft_id.is_none(),
                    "no draft before the threshold"
                );
            } else {
                let draft_id = recorded
                    .skill_draft_id
                    .as_ref()
                    .expect("draft at the threshold");
                let draft = store.get(draft_id).await.unwrap();
                assert_eq!(draft.memory_type, MemoryType::Skill);
                assert!(
                    draft
                        .tags
                        .iter()
                        .any(|t| t == crate::models::SKILL_DRAFT_TAG)
                );
                assert!(draft.tags.iter().any(|t| t == "deploy"));
                assert!(!draft.human_reviewed, "draft must enter the review queue");
                let meta = draft.skill_meta.as_ref().expect("draft has meta");
                assert_eq!(meta.trigger.as_deref(), Some("deploy"));
                assert_eq!(meta.steps.len(), 3, "steps seeded from the successes");
            }
        }
    }

    #[tokio::test]
    async fn test_draft_created_only_once_per_task_type() {
        let store = SqliteStore::in_memory().unwrap();
        for task in [
            "deploy a", "deploy b", "deploy c",
            "deploy d", // 4th success — draft already exists
        ] {
            record_outcome(&store, success_input(task, "deploy"), None)
                .await
                .unwrap();
        }
        let fourth = record_outcome(&store, success_input("deploy e", "deploy"), None)
            .await
            .unwrap();
        assert!(
            fourth.skill_draft_id.is_none(),
            "no duplicate draft once one exists"
        );
    }

    #[tokio::test]
    async fn skill_drafts_compare_seed_steps_not_generated_titles() {
        let store = std::sync::Arc::new(SqliteStore::in_memory().unwrap());
        for (label, tasks, expect_draft) in [
            ("deploy", ["build docs", "ship code", "check release"], true),
            (
                "release",
                ["Check  release", "Build docs", "Ship code"],
                false,
            ),
            ("debug", ["inspect log", "run trace", "read crash"], true),
        ] {
            let mut draft = None;
            for task in tasks {
                draft = record_outcome(store.as_ref(), success_input(task, label), None)
                    .await
                    .unwrap()
                    .skill_draft_id;
            }
            assert_eq!(draft.is_some(), expect_draft, "{label}");
        }
        let audit = crate::dedup::Deduplicator::new(store, None)
            .scan(None)
            .await
            .unwrap();
        assert!(
            audit
                .duplicates
                .iter()
                .all(|pair| !pair.new_content.starts_with("Skill draft:"))
        );
    }

    #[tokio::test]
    async fn test_no_draft_without_task_type() {
        let store = SqliteStore::in_memory().unwrap();
        for task in ["task a", "task b", "task c"] {
            let recorded = record_outcome(&store, input(task, OutcomeStatus::Success), None)
                .await
                .unwrap();
            assert!(recorded.skill_draft_id.is_none());
        }
    }

    #[tokio::test]
    async fn test_same_session_identical_outcome_not_recorded_twice() {
        // Regression: a Stop hook fires once per assistant turn and derives
        // the session's task from the same opening turn, so without the
        // guard the identical outcome is appended on every Stop.
        let store = SqliteStore::in_memory().unwrap();
        let mut outcome = input("deploy the api", OutcomeStatus::Failure);
        outcome.cause = Some("missing env var".into());
        outcome.task_type = Some("deploy".into());

        let first = record_outcome(&store, outcome.clone(), None).await.unwrap();
        assert!(
            first.duplicate_of.is_none(),
            "first record is not a duplicate"
        );

        let again = record_outcome(&store, outcome.clone(), None).await.unwrap();
        assert_eq!(
            again.duplicate_of.as_deref(),
            Some(first.memory.id.as_str()),
            "the second identical record must point back at the first"
        );
        assert_eq!(again.memory.id, first.memory.id);
        assert_eq!(store.list(None, 10, 0).await.unwrap().len(), 1);
        assert_eq!(
            store
                .list_episodes(EpisodeFilter::default())
                .await
                .unwrap()
                .len(),
            1,
            "exactly one episode row, not two"
        );
    }

    #[tokio::test]
    async fn test_same_session_distinct_outcomes_both_recorded() {
        // The guard is scoped to an *identical* outcome — genuinely different
        // outcomes in one session still record.
        let store = SqliteStore::in_memory().unwrap();
        let a = record_outcome(
            &store,
            input("deploy the api", OutcomeStatus::Failure),
            None,
        )
        .await
        .unwrap();
        let b = record_outcome(
            &store,
            input("deploy the worker", OutcomeStatus::Failure),
            None,
        )
        .await
        .unwrap();
        assert!(a.duplicate_of.is_none());
        assert!(b.duplicate_of.is_none());
        assert_ne!(a.memory.id, b.memory.id);
        assert_eq!(
            store
                .list_episodes(EpisodeFilter::default())
                .await
                .unwrap()
                .len(),
            2
        );
    }

    #[tokio::test]
    async fn test_counter_only_cause_change_folds_into_existing_episode() {
        // Regression: the rule floor embeds the session's cumulative friction
        // counters in the cause, so a long session re-inferred on every Stop
        // recorded one episode per Stop — 16 rows for a single Codex session.
        let store = SqliteStore::in_memory().unwrap();

        let mut first = input("review the plugin", OutcomeStatus::Partial);
        first.cause = Some(
            "session had friction before ending cleanly (retry×0, rejection×0, correction×1)"
                .into(),
        );
        let a = record_outcome(&store, first, None).await.unwrap();
        assert!(a.duplicate_of.is_none());

        let mut later = input("review the plugin", OutcomeStatus::Partial);
        later.cause = Some(
            "session had friction before ending cleanly (retry×1, rejection×1, correction×8)"
                .into(),
        );
        let b = record_outcome(&store, later, None).await.unwrap();
        assert_eq!(
            b.duplicate_of.as_deref(),
            Some(a.memory.id.as_str()),
            "a counter-only cause change must fold into the existing episode"
        );
        assert_eq!(
            store
                .list_episodes(EpisodeFilter::default())
                .await
                .unwrap()
                .len(),
            1,
            "exactly one episode row, not one per Stop"
        );
    }

    #[tokio::test]
    async fn test_same_request_group_cannot_flip_into_a_second_episode() {
        // Regression: the same request group was re-inferred on a later Stop,
        // flipped success → failure, and appended a duplicate episode plus a
        // derived lesson. The request group is the identity, not the verdict.
        let store = SqliteStore::in_memory().unwrap();
        let provenance = crate::models::OutcomeProvenance {
            task_seq_group: vec![31167],
            window_hash: "window-a".into(),
            ..Default::default()
        };

        let mut first = input("refresh the plugin", OutcomeStatus::Success);
        first.outcome_provenance = Some(provenance.clone());
        let a = record_outcome(&store, first, None).await.unwrap();
        assert!(a.duplicate_of.is_none());

        let mut later = input("refresh the plugin", OutcomeStatus::Failure);
        later.cause = Some("the final reply did something else".into());
        later.outcome_provenance = Some(crate::models::OutcomeProvenance {
            evidence_seq_group: vec![31167, 32000],
            ..provenance
        });
        let b = record_outcome(&store, later, None).await.unwrap();
        assert_eq!(
            b.duplicate_of.as_deref(),
            Some(a.memory.id.as_str()),
            "a status flip on the same request group must not append"
        );
        assert_eq!(
            store
                .list_episodes(EpisodeFilter::default())
                .await
                .unwrap()
                .len(),
            1,
            "exactly one episode for the request group"
        );
    }

    #[tokio::test]
    async fn continuation_group_is_the_same_episode() {
        // A trailing "好" is merged into the parent request, so the later Stop
        // sees a superset seq group. It must not append a second episode whose
        // task text is just "好".
        let store = SqliteStore::in_memory().unwrap();
        let provenance = crate::models::OutcomeProvenance {
            task_seq_group: vec![31167],
            ..Default::default()
        };
        let mut first = input("clean up the review queue", OutcomeStatus::Partial);
        first.outcome_provenance = Some(provenance.clone());
        let a = record_outcome(&store, first, None).await.unwrap();
        assert!(a.duplicate_of.is_none());

        let mut continuation = input("clean up the review queue", OutcomeStatus::Success);
        continuation.outcome_provenance = Some(crate::models::OutcomeProvenance {
            task_seq_group: vec![31167, 31180],
            ..provenance
        });
        let b = record_outcome(&store, continuation, None).await.unwrap();
        assert_eq!(b.duplicate_of.as_deref(), Some(a.memory.id.as_str()));
        assert_eq!(
            store
                .list_episodes(EpisodeFilter::default())
                .await
                .unwrap()
                .len(),
            1
        );
    }

    #[tokio::test]
    async fn test_same_session_different_cause_still_records() {
        // Normalization must not over-merge: a genuinely different cause in the
        // same session for the same task is still a different outcome.
        let store = SqliteStore::in_memory().unwrap();

        let mut first = input("deploy the api", OutcomeStatus::Failure);
        first.cause = Some("missing env var".into());
        let a = record_outcome(&store, first, None).await.unwrap();

        let mut second = input("deploy the api", OutcomeStatus::Failure);
        second.cause = Some("port already in use".into());
        let b = record_outcome(&store, second, None).await.unwrap();

        assert!(a.duplicate_of.is_none());
        assert!(
            b.duplicate_of.is_none(),
            "a different cause is a different outcome"
        );
        assert_ne!(a.memory.id, b.memory.id);
    }

    #[tokio::test]
    async fn test_different_sessions_record_same_outcome_separately() {
        let store = SqliteStore::in_memory().unwrap();
        let mut a = input("deploy the api", OutcomeStatus::Failure);
        a.source_agent.session_id = Some("sess_a".into());
        let mut b = input("deploy the api", OutcomeStatus::Failure);
        b.source_agent.session_id = Some("sess_b".into());

        let first = record_outcome(&store, a, None).await.unwrap();
        let second = record_outcome(&store, b, None).await.unwrap();
        assert!(second.duplicate_of.is_none());
        assert_ne!(first.memory.id, second.memory.id);
    }

    #[test]
    fn actionable_seed_task_rejects_chat_noise() {
        assert!(actionable_seed_task("修复登录页提交后报 500 的问题"));
        assert!(actionable_seed_task("deploy the checkout service"));
        assert!(!actionable_seed_task("好"));
        assert!(!actionable_seed_task("继续"));
        assert!(!actionable_seed_task(
            "这两个你联网再核查一下修复的到底对不对"
        ));
        assert!(!actionable_seed_task(
            "已经安装了 0.7.17，你看看上面的问题是否都修复了"
        ));
        assert!(!actionable_seed_task(
            "# Response annotations:\nEach item...\n## My request:"
        ));
    }

    #[tokio::test]
    async fn skill_draft_skips_questions_acks_and_annotation_envelopes() {
        let store = SqliteStore::in_memory().unwrap();
        let mut last = None;
        for task in [
            "好",
            "这两个你联网再核查一下修复的到底对不对",
            "已经安装了 0.7.17，你看看上面的问题是否都修复了",
            "# Response annotations:\nEach item...\n## My request:",
        ] {
            last = record_outcome(&store, success_input(task, "verify"), None)
                .await
                .unwrap()
                .skill_draft_id;
        }
        assert!(last.is_none(), "chat fragments must not seed a skill draft");

        for task in [
            "verify the migration",
            "verify the rollback",
            "verify the backup",
        ] {
            last = record_outcome(&store, success_input(task, "verify"), None)
                .await
                .unwrap()
                .skill_draft_id;
        }
        assert!(last.is_some(), "three actionable seeds should draft");
    }

    #[test]
    fn continuation_groups_are_one_request() {
        assert!(request_groups_overlap(&[3], &[3, 9]));
        assert!(request_groups_overlap(&[3, 9], &[3]));
        assert!(request_groups_overlap(&[3, 9], &[3, 9]));
        assert!(!request_groups_overlap(&[3], &[9]));
    }

    #[tokio::test]
    async fn test_sessionless_outcomes_keep_appending() {
        // Manual callers (no session id) keep the historical append behavior;
        // only session-tagged outcomes are deduped.
        let store = SqliteStore::in_memory().unwrap();
        let mut outcome = input("deploy the api", OutcomeStatus::Failure);
        outcome.source_agent.session_id = None;

        let first = record_outcome(&store, outcome.clone(), None).await.unwrap();
        let second = record_outcome(&store, outcome, None).await.unwrap();
        assert!(second.duplicate_of.is_none());
        assert_ne!(first.memory.id, second.memory.id);
    }

    #[tokio::test]
    async fn automatic_episodes_are_throttled_per_session() {
        let store = SqliteStore::in_memory().unwrap();
        let mut last = None;
        for i in 0..5 {
            let candidate = input(
                &format!("investigate service issue {i}"),
                OutcomeStatus::Partial,
            );
            let recorded = record_inferred_outcome(&store, candidate, None)
                .await
                .unwrap();
            assert!(!recorded.throttled);
            last = Some(recorded.memory.id);
        }

        let repeat = input("investigate service issue 4", OutcomeStatus::Partial);
        let duplicate = record_inferred_outcome(&store, repeat, None).await.unwrap();
        assert_eq!(duplicate.recording_status(), "duplicate");
        let sixth = input("investigate service issue 5", OutcomeStatus::Partial);
        let throttled = record_inferred_outcome(&store, sixth.clone(), None)
            .await
            .unwrap();
        assert_eq!(throttled.recording_status(), "throttled");
        assert!(throttled.duplicate_of.is_none());
        assert!(!throttled.written());
        assert!(throttled.outcome_memory().is_none());
        assert_eq!(throttled.retained_episode_id(), last.as_deref());
        assert_eq!(
            store
                .list_episodes(EpisodeFilter::default())
                .await
                .unwrap()
                .len(),
            5,
            "the sixth automatic episode within an hour must be suppressed"
        );
        let mut explicit = sixth;
        explicit.tags.push(AUTO_INFERRED_TAG.into());
        let recorded = record_outcome(&store, explicit, None).await.unwrap();
        assert!(recorded.written());
        assert!(
            !recorded
                .memory
                .tags
                .iter()
                .any(|tag| tag == AUTO_INFERRED_TAG)
        );
    }

    #[tokio::test]
    async fn manual_episodes_are_not_throttled_per_session() {
        let store = SqliteStore::in_memory().unwrap();
        for i in 0..6 {
            let recorded = record_outcome(
                &store,
                input(&format!("manual task {i}"), OutcomeStatus::Success),
                None,
            )
            .await
            .unwrap();
            assert!(
                !recorded.throttled,
                "explicit outcomes must never be dropped"
            );
        }
        assert_eq!(
            store
                .list_episodes(EpisodeFilter::default())
                .await
                .unwrap()
                .len(),
            6
        );
    }

    #[test]
    fn zero_episode_budget_disables_throttling() {
        assert!(!should_throttle_auto_episode(100, 0));
        assert!(!should_throttle_auto_episode(4, 5));
        assert!(should_throttle_auto_episode(5, 5));
    }
}
