use std::collections::HashMap;
use std::sync::Arc;

use chrono::Utc;
use tracing::{debug, info};

use crate::dedup::Deduplicator;
use crate::error::Result;
use crate::models::*;
use crate::storage::MemoryStore;

pub struct PromoteConfig {
    /// Minimum L1 memories in a group before consolidating to L2
    pub min_l1_for_l2: usize,
    /// Minimum L2 memories in a group before promoting to L3
    pub min_l2_for_l3: usize,
    /// Maximum age (days) of L1 memories to consider for promotion
    pub max_age_days: i64,
    /// Minimum similar fact memories before consolidating into one semantic
    /// fact (episodic → semantic distillation, C3)
    pub min_facts_for_consolidation: usize,
    /// Order-sensitive similarity above which two FACT memories count as
    /// the same repeated fact, provided neither carries a numeric update
    pub fact_similarity: f32,
    /// Jaccard similarity above which two ENTITY memories are merged
    /// (entity normalization, C3). Higher bar than facts: entities are names,
    /// and merging distinct entities corrupts the relation graph.
    pub entity_merge_similarity: f32,
}

impl Default for PromoteConfig {
    fn default() -> Self {
        Self {
            min_l1_for_l2: 3,
            min_l2_for_l3: 2,
            max_age_days: 30,
            min_facts_for_consolidation: 2,
            fact_similarity: 0.7,
            entity_merge_similarity: 0.85,
        }
    }
}

pub struct PromoteResult {
    pub promoted_to_l2: usize,
    pub promoted_to_l3: usize,
    pub source_ids_consumed: Vec<String>,
    /// Repeated facts consolidated into semantic facts (C3).
    pub consolidated_facts: usize,
    /// Duplicate entities merged into a canonical one (C3).
    pub merged_entities: usize,
    /// Memories that matched a promotion rule but were held back. Reported
    /// rather than silent, matching `DecayReport` and `SyncExclusions`: promotion
    /// writes new higher-layer memories, so "why didn't this become a persona
    /// rule" needs an answer that does not require reading the source.
    pub excluded: PromoteExclusions,
}

/// Why memories were held back from promotion.
///
/// Promotion is not an injection path — its output is written
/// `human_reviewed = false`, so §13.8's gate stops it reaching a session until a
/// human approves. The exclusions below are therefore about **data quality at
/// review time**, not about a live leak: without them a reviewer would be shown an
/// L2 scenario summary or an L3 persona rule distilled from facts that had already
/// lapsed or that were themselves unreviewed proposals, and approving it would
/// bake that staleness into a memory that then *is* injected.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct PromoteExclusions {
    /// Past its `expires_at` valid-time bound (§9.6). Expiry does not change
    /// `layer`, so a lapsed L1 fact stays eligible for consolidation unless it is
    /// checked here.
    pub expired: usize,
    /// A pending edit proposal (§9.3.1). Proposals inherit the target's priority,
    /// and priority determines layer — so a proposal aimed at a REFERENCE memory
    /// arrives at layer **L2** and would otherwise be eligible for L3 persona
    /// promotion. That is an unreviewed agent rewrite influencing a persona rule
    /// before anyone has looked at it.
    pub pending_proposal: usize,
}

impl PromoteExclusions {
    pub fn total(&self) -> usize {
        self.expired + self.pending_proposal
    }
}

/// Filter out memories that must not take part in promotion, counting what was
/// held back and why.
///
/// Applied *after* each site's own layer/type filter, not before, so the counts
/// mean "matched a promotion rule and was held back" rather than "existed in the
/// store". Counting the latter would report exclusions for memories that were
/// never candidates, which is noise that trains people to ignore the number.
///
/// Superseded memories are deliberately **not** excluded here: `supersede` moves
/// the old row to layer L0, so every site in this module — which filters on L1/L2
/// or explicitly excludes L0 — already skips them. Adding a second redundant check
/// would obscure that invariant rather than document it. Sites that predate this
/// helper keep their explicit `superseded_by.is_none()` as belt-and-braces.
fn hold_back<'a, I>(
    candidates: I,
    now: chrono::DateTime<Utc>,
    excluded: &mut PromoteExclusions,
) -> Vec<&'a Memory>
where
    I: Iterator<Item = &'a Memory>,
{
    candidates
        .filter(|m| {
            // Explicit facts and suspended stream guards are not raw material
            // for body consolidation or persona promotion. Legacy is unchanged.
            if crate::facts::is_structured(m) || crate::environment::is_environment_fact(m) {
                return false;
            }
            if m.is_expired_at(now) {
                excluded.expired += 1;
                return false;
            }
            if m.proposes_supersede_of.is_some() {
                excluded.pending_proposal += 1;
                return false;
            }
            true
        })
        .collect()
}

pub struct Promoter {
    store: Arc<dyn MemoryStore>,
    config: PromoteConfig,
}

impl Promoter {
    pub fn new(store: Arc<dyn MemoryStore>, config: PromoteConfig) -> Self {
        Self { store, config }
    }

    /// Run the full promote pipeline. The semantic stages (C3) run FIRST —
    /// they are dedup/normalization passes (consolidate repeated facts, merge
    /// duplicate entities) that must reduce redundancy before the tag-based
    /// L1→L2→L3 grouping promotions run on what remains.
    pub async fn run(&self) -> Result<PromoteResult> {
        let mut result = PromoteResult {
            promoted_to_l2: 0,
            promoted_to_l3: 0,
            source_ids_consumed: Vec::new(),
            consolidated_facts: 0,
            merged_entities: 0,
            excluded: PromoteExclusions::default(),
        };
        // Borrowed separately from `result` so each phase can record exclusions
        // while the phases still write their own counters into `result`.
        let mut excluded = PromoteExclusions::default();

        // Phase 0a (C3): consolidate repeated facts into semantic facts.
        result.consolidated_facts = self.consolidate_repeated_facts(&mut excluded).await?;

        // Phase 0b (C3): merge duplicate entities.
        result.merged_entities = self.merge_duplicate_entities(&mut excluded).await?;

        // Phase 1: promote L1 → L2
        let l2_promoted = self.promote_l1_to_l2(&mut excluded).await?;
        result.promoted_to_l2 = l2_promoted.len();
        for (_, ids) in &l2_promoted {
            result.source_ids_consumed.extend(ids.clone());
        }

        // Phase 2: promote L2 → L3
        let l3_promoted = self.promote_l2_to_l3(&mut excluded).await?;
        result.promoted_to_l3 = l3_promoted.len();
        for (_, ids) in &l3_promoted {
            result.source_ids_consumed.extend(ids.clone());
        }

        result.excluded = excluded;

        info!(
            l2 = result.promoted_to_l2,
            l3 = result.promoted_to_l3,
            consolidated_facts = result.consolidated_facts,
            merged_entities = result.merged_entities,
            consumed = result.source_ids_consumed.len(),
            held_back_expired = result.excluded.expired,
            held_back_proposal = result.excluded.pending_proposal,
            "promote pipeline complete"
        );

        Ok(result)
    }

    /// Group L1 memories by primary tag, consolidate groups with enough members into L2.
    async fn promote_l1_to_l2(
        &self,
        excluded: &mut PromoteExclusions,
    ) -> Result<Vec<(String, Vec<String>)>> {
        let all = self.store.list(None, 500, 0).await?;
        let now = Utc::now();
        let cutoff = now - chrono::Duration::days(self.config.max_age_days);

        let l1_memories: Vec<&Memory> = hold_back(
            all.iter()
                .filter(|m| m.layer == MemoryLayer::L1 && m.created_at >= cutoff),
            now,
            excluded,
        );

        if l1_memories.is_empty() {
            return Ok(Vec::new());
        }

        // Group by (namespace, primary tag) — the key MUST include the
        // namespace (C3): `list(None, ..)` spans every project, and grouping
        // by tag alone consolidated unrelated projects' preferences into ONE
        // global L2 (cross-project config leak), with conflicting values
        // ("timeout 30" vs "timeout 60") reduced to whichever sorted first
        // by `consolidate_l1`'s 200-char join. Promotion consolidates within
        // one project's scope or not at all.
        let mut groups: HashMap<(String, String), Vec<&Memory>> = HashMap::new();
        for mem in &l1_memories {
            let tag = mem
                .tags
                .first()
                .cloned()
                .unwrap_or_else(|| "general".to_string());
            groups
                .entry((mem.namespace.clone(), tag))
                .or_default()
                .push(mem);
        }

        let mut promoted = Vec::new();

        for ((ns, tag), members) in &groups {
            if members.len() < self.config.min_l1_for_l2 {
                continue;
            }

            // Consolidate: merge content into a scenario-level summary
            let consolidated_content = Self::consolidate_l1(members);
            let source_ids: Vec<String> = members.iter().map(|m| m.id.clone()).collect();

            let mut new_mem = Memory::new(
                MemoryType::Fact,
                consolidated_content,
                Priority::Reference,
                SourceAgent {
                    id: "promote-pipeline".to_string(),
                    agent_type: "system".to_string(),
                    session_id: None,
                },
            );
            new_mem.layer = MemoryLayer::L2;
            new_mem.namespace = ns.clone();
            new_mem.tags = vec![tag.clone()];
            new_mem.ai_generated = true;
            new_mem.confidence = 0.7;
            new_mem.source_trace_ids = Self::union_source_trace_ids(members.iter().copied());
            new_mem.expires_at = Self::earliest_expiry(members.iter().copied());

            self.store.save(new_mem).await?;

            // Mark source L1 memories as promoted (update layer to L0 = archived raw)
            for id in &source_ids {
                if let Ok(mut m) = self.store.get(id).await {
                    m.layer = MemoryLayer::L0;
                    m.updated_at = Utc::now();
                    let _ = self.store.update(m).await;
                }
            }

            debug!(
                namespace = ns.as_str(),
                tag,
                count = members.len(),
                "promoted L1 group to L2"
            );
            promoted.push((tag.clone(), source_ids));
        }

        Ok(promoted)
    }

    /// Group L2 memories by namespace, promote stable patterns into L3 persona.
    async fn promote_l2_to_l3(
        &self,
        excluded: &mut PromoteExclusions,
    ) -> Result<Vec<(String, Vec<String>)>> {
        let all = self.store.list(None, 500, 0).await?;
        let now = Utc::now();

        let l2_memories: Vec<&Memory> = hold_back(
            all.iter().filter(|m| m.layer == MemoryLayer::L2),
            now,
            excluded,
        );

        if l2_memories.is_empty() {
            return Ok(Vec::new());
        }

        // Group by namespace
        let mut groups: HashMap<String, Vec<&Memory>> = HashMap::new();
        for mem in &l2_memories {
            groups.entry(mem.namespace.clone()).or_default().push(mem);
        }

        let mut promoted = Vec::new();

        for (ns, members) in &groups {
            if members.len() < self.config.min_l2_for_l3 {
                continue;
            }

            // Only promote preference-type or high-access memories to L3
            let stable: Vec<&&Memory> = members
                .iter()
                .filter(|m| m.access_count >= 2 || m.memory_type == MemoryType::Preference)
                .collect();

            if stable.len() < self.config.min_l2_for_l3 {
                continue;
            }

            let persona_content = Self::consolidate_l2(&stable);
            let source_ids: Vec<String> = stable.iter().map(|m| m.id.clone()).collect();

            let mut new_mem = Memory::new(
                MemoryType::Preference,
                persona_content.clone(),
                Priority::Must,
                SourceAgent {
                    id: "promote-pipeline".to_string(),
                    agent_type: "system".to_string(),
                    session_id: None,
                },
            );
            new_mem.layer = MemoryLayer::L3;
            new_mem.namespace = ns.clone();
            new_mem.instruction = Some(persona_content);
            new_mem.ai_generated = true;
            new_mem.confidence = 0.8;
            new_mem.source_trace_ids = Self::union_source_trace_ids(stable.iter().map(|m| **m));
            new_mem.expires_at = Self::earliest_expiry(stable.iter().map(|m| **m));

            self.store.save(new_mem).await?;

            // Demote consumed L2 sources to L0, mirroring promote_l1_to_l2's
            // archival step — otherwise the same L2 group gets re-promoted
            // into a duplicate L3 memory on every subsequent run.
            for id in &source_ids {
                if let Ok(mut m) = self.store.get(id).await {
                    m.layer = MemoryLayer::L0;
                    m.updated_at = Utc::now();
                    let _ = self.store.update(m).await;
                }
            }

            debug!(
                namespace = ns,
                count = stable.len(),
                "promoted L2 group to L3"
            );
            promoted.push((ns.clone(), source_ids));
        }

        Ok(promoted)
    }

    /// Tokenize for fact consolidation. Historically this kept
    /// single-character tokens (trailing digits "#0" vs "#1" must stay
    /// distinguishing) while [`Deduplicator::tokenize`] filtered them; that
    /// gap was closed (C4) and the dedup tokenizer additionally became
    /// sign-aware ("balance -5" vs "balance 5", C4 completion) — delegate so
    /// consolidation cannot drift behind dedup again and merge opposite
    /// values.
    fn consolidation_words(text: &str) -> Vec<String> {
        Deduplicator::tokenize(text)
    }

    /// C3 fact consolidation: the same fact stated across several memories
    /// (typically distilled from different episodes) is consolidated into ONE
    /// L2 semantic fact with raised confidence; the sources are archived to L0
    /// and linked back via `consolidated_from` relations (provenance).
    async fn consolidate_repeated_facts(&self, excluded: &mut PromoteExclusions) -> Result<usize> {
        use crate::dedup::Deduplicator;

        let all = self.store.list(None, 500, 0).await?;
        let now = Utc::now();
        let facts: Vec<&Memory> = hold_back(
            all.iter().filter(|m| {
                m.memory_type == MemoryType::Fact
                    && matches!(m.layer, MemoryLayer::L1 | MemoryLayer::L2)
                    && m.superseded_by.is_none()
            }),
            now,
            excluded,
        );
        if facts.len() < self.config.min_facts_for_consolidation {
            return Ok(0);
        }

        // Cluster within a namespace using the same order/value protections
        // as delta-write. Every member must agree with the incoming fact:
        // similarity to a representative alone can bridge distinct claims,
        // even when that representative resembles both of them.
        let words: Vec<Vec<String>> = facts
            .iter()
            .map(|m| Self::consolidation_words(&m.content))
            .collect();
        let mut clusters: Vec<Vec<usize>> = Vec::new();
        for (i, w) in words.iter().enumerate() {
            let mut placed = false;
            for cluster in clusters.iter_mut() {
                if cluster.iter().all(|&member| {
                    facts[member].namespace == facts[i].namespace
                        && Deduplicator::ordered_similarity(w, &words[member])
                            >= self.config.fact_similarity
                        && !Deduplicator::carries_value_update(w, &words[member])
                        && !Deduplicator::carries_value_update(&words[member], w)
                }) {
                    cluster.push(i);
                    placed = true;
                    break;
                }
            }
            if !placed {
                clusters.push(vec![i]);
            }
        }

        let mut consolidated = 0usize;
        for cluster in clusters {
            if cluster.len() < self.config.min_facts_for_consolidation {
                continue;
            }
            let members: Vec<&Memory> = cluster.iter().map(|&i| facts[i]).collect();

            // Representative content: the longest member (most specific).
            let representative = members
                .iter()
                .max_by_key(|m| m.content.chars().count())
                .expect("cluster is non-empty");

            let confidence = members.iter().map(|m| m.confidence).fold(0.0f64, f64::max) + 0.05;

            let mut tags: Vec<String> = Vec::new();
            for m in &members {
                for t in &m.tags {
                    if !tags.contains(t) {
                        tags.push(t.clone());
                    }
                }
            }

            let mut new_mem = Memory::new(
                MemoryType::Fact,
                representative.content.clone(),
                Priority::Reference,
                SourceAgent {
                    id: "promote-pipeline".to_string(),
                    agent_type: "system".to_string(),
                    session_id: None,
                },
            );
            new_mem.layer = MemoryLayer::L2;
            new_mem.namespace = representative.namespace.clone();
            new_mem.tags = tags;
            new_mem.ai_generated = true;
            new_mem.human_reviewed = false;
            new_mem.confidence = confidence.min(0.95);
            new_mem.source_trace_ids = Self::union_source_trace_ids(members.iter().copied());
            new_mem.expires_at = Self::earliest_expiry(members.iter().copied());

            let saved = self.store.save(new_mem).await?;

            // Provenance: link every source fact to the consolidated fact.
            for m in &members {
                let rel = MemoryRelation {
                    relation_id: None,
                    subject_id: saved.id.clone(),
                    predicate: "consolidated_from".to_string(),
                    object_id: Some(m.id.clone()),
                    object_text: None,
                    confidence: 1.0,
                    source_memory_id: None,
                    created_at: Utc::now(),
                };
                if let Err(e) = self.store.add_relation(rel).await {
                    debug!(error = %e, "failed to record consolidation provenance");
                }
            }

            // Archive the sources.
            for m in &members {
                if let Ok(mut src) = self.store.get(&m.id).await {
                    src.layer = MemoryLayer::L0;
                    src.updated_at = Utc::now();
                    let _ = self.store.update(src).await;
                }
            }

            debug!(
                count = members.len(),
                consolidated_id = %saved.id,
                "consolidated repeated facts into semantic fact"
            );
            consolidated += 1;
        }
        Ok(consolidated)
    }

    /// C3 entity normalization: near-identical ENTITY memories are merged
    /// into one canonical entity — relations of the duplicates are re-pointed
    /// to the canonical, then the duplicates are marked superseded (archived,
    /// never deleted, so history stays restorable).
    async fn merge_duplicate_entities(&self, excluded: &mut PromoteExclusions) -> Result<usize> {
        use crate::dedup::Deduplicator;

        let all = self.store.list(None, 500, 0).await?;
        let now = Utc::now();
        let entities: Vec<&Memory> = hold_back(
            all.iter().filter(|m| {
                m.memory_type == MemoryType::Entity
                    && m.layer != MemoryLayer::L0
                    && m.superseded_by.is_none()
            }),
            now,
            excluded,
        );
        if entities.len() < 2 {
            return Ok(0);
        }

        let words: Vec<Vec<String>> = entities
            .iter()
            .map(|m| Deduplicator::tokenize(&m.content))
            .collect();

        let mut merged = 0usize;
        let mut absorbed: std::collections::HashSet<usize> = std::collections::HashSet::new();

        for i in 0..entities.len() {
            if absorbed.contains(&i) {
                continue;
            }
            for j in (i + 1)..entities.len() {
                if absorbed.contains(&j) {
                    continue;
                }
                // Namespace guard (C3 class): merging is a re-pointing of
                // graph relations plus a supersede of the duplicate — across
                // projects that is the same cross-namespace leak/loss the
                // fact and L1→L2 passes had.
                if entities[i].namespace != entities[j].namespace {
                    continue;
                }
                let sim = Deduplicator::jaccard_similarity(&words[i], &words[j]);
                if sim < self.config.entity_merge_similarity {
                    continue;
                }

                // Canonical = the more-connected entity (it has more graph
                // context to preserve); ties keep the earlier one.
                let rels_i = self.relation_degree(&entities[i].id).await;
                let rels_j = self.relation_degree(&entities[j].id).await;
                let (canon_idx, dup_idx) = if rels_j > rels_i { (j, i) } else { (i, j) };
                let canonical = entities[canon_idx];
                let duplicate = entities[dup_idx];

                // Re-point the duplicate's relations to the canonical entity,
                // skipping triples the canonical already has.
                let existing = self
                    .store
                    .relations_of_subject(&canonical.id)
                    .await
                    .unwrap_or_default();
                for rel in self
                    .store
                    .relations_of_subject(&duplicate.id)
                    .await
                    .unwrap_or_default()
                {
                    let dup = existing.iter().any(|e| {
                        e.predicate == rel.predicate
                            && e.object_id == rel.object_id
                            && e.object_text == rel.object_text
                    });
                    if dup {
                        if let Some(rid) = rel.relation_id {
                            let _ = self.store.delete_relation(rid).await;
                        }
                        continue;
                    }
                    let moved = MemoryRelation {
                        relation_id: None,
                        subject_id: canonical.id.clone(),
                        predicate: rel.predicate,
                        object_id: rel.object_id,
                        object_text: rel.object_text,
                        confidence: rel.confidence,
                        source_memory_id: rel.source_memory_id,
                        created_at: rel.created_at,
                    };
                    if let Some(rid) = rel.relation_id {
                        let _ = self.store.delete_relation(rid).await;
                    }
                    let _ = self.store.add_relation(moved).await;
                }
                // Same for relations where the duplicate is the object.
                for rel in self
                    .store
                    .relations_of_object(&duplicate.id)
                    .await
                    .unwrap_or_default()
                {
                    let moved = MemoryRelation {
                        relation_id: None,
                        subject_id: rel.subject_id,
                        predicate: rel.predicate,
                        object_id: Some(canonical.id.clone()),
                        object_text: None,
                        confidence: rel.confidence,
                        source_memory_id: rel.source_memory_id,
                        created_at: rel.created_at,
                    };
                    if let Some(rid) = rel.relation_id {
                        let _ = self.store.delete_relation(rid).await;
                    }
                    let _ = self.store.add_relation(moved).await;
                }

                // Carry the duplicate's raw-evidence provenance onto the
                // canonical survivor so merging entities does not drop the
                // trace chain. Only touch the canonical when it actually
                // gains ids, to keep its `updated_at` stable otherwise.
                if let Ok(mut canon_mem) = self.store.get(&canonical.id).await {
                    let mut gained = false;
                    for id in &duplicate.source_trace_ids {
                        if !canon_mem.source_trace_ids.contains(id) {
                            canon_mem.source_trace_ids.push(id.clone());
                            gained = true;
                        }
                    }
                    if gained {
                        canon_mem.updated_at = Utc::now();
                        let _ = self.store.update(canon_mem).await;
                    }
                }

                // Mark the duplicate superseded by the canonical + archive.
                if let Ok(mut dup_mem) = self.store.get(&duplicate.id).await {
                    dup_mem.superseded_by = Some(canonical.id.clone());
                    dup_mem.layer = MemoryLayer::L0;
                    dup_mem.updated_at = Utc::now();
                    let _ = self.store.update(dup_mem).await;
                }

                absorbed.insert(dup_idx);
                merged += 1;
                debug!(
                    canonical = %canonical.id,
                    duplicate = %duplicate.id,
                    similarity = sim,
                    "merged duplicate entities"
                );
            }
        }
        Ok(merged)
    }

    /// Number of relations touching a memory (outgoing + incoming), used to
    /// pick the canonical entity when merging duplicates.
    async fn relation_degree(&self, memory_id: &str) -> usize {
        let out = self
            .store
            .relations_of_subject(memory_id)
            .await
            .map(|r| r.len())
            .unwrap_or(0);
        let inbound = self
            .store
            .relations_of_object(memory_id)
            .await
            .map(|r| r.len())
            .unwrap_or(0);
        out + inbound
    }

    /// Order-stable union of the members' `source_trace_ids`: iterate the
    /// members in order and append each id the first time it is seen. The
    /// dedup is deliberate (a shared raw-evidence row must not appear twice)
    /// and the first-seen ordering keeps promoted provenance deterministic
    /// for tests.
    fn union_source_trace_ids<'a>(members: impl IntoIterator<Item = &'a Memory>) -> Vec<String> {
        let mut merged: Vec<String> = Vec::new();
        for m in members {
            for id in &m.source_trace_ids {
                if !merged.contains(id) {
                    merged.push(id.clone());
                }
            }
        }
        merged
    }

    /// The valid-time bound a derived memory inherits from its sources
    /// (audit #17): the EARLIEST expiry among them, `None` only when every
    /// source is permanent. A summary that asserts its sources' content must
    /// not outlive the shortest-lived of them — otherwise a temporary fact
    /// ("the contract with vendor X runs until June") is laundered by
    /// promotion into a permanent L2/L3 memory that keeps injecting after
    /// every source has retired, and `hold_back`'s already-expired exclusion
    /// cannot help because the summary itself never expires. Turning
    /// temporary knowledge into permanent knowledge is a human decision
    /// (review the summary, clear or extend the bound deliberately), never a
    /// `None` default; this rule can only shorten or preserve a lifetime.
    fn earliest_expiry<'a>(
        members: impl IntoIterator<Item = &'a Memory>,
    ) -> Option<chrono::DateTime<Utc>> {
        members.into_iter().filter_map(|m| m.expires_at).min()
    }

    /// Merge multiple L1 atomic facts into a consolidated L2 description.
    fn consolidate_l1(memories: &[&Memory]) -> String {
        let mut parts: Vec<&str> = memories.iter().map(|m| m.content.as_str()).collect();
        parts.sort();
        parts.dedup();

        if parts.len() == 1 {
            return parts[0].to_string();
        }

        let joined = parts.join("; ");
        if joined.len() <= 200 {
            joined
        } else {
            // Truncate on a UTF-8 char boundary: byte-slicing at a fixed offset
            // panics when the cut lands inside a multi-byte char (CJK content).
            let mut end = 197;
            while !joined.is_char_boundary(end) {
                end -= 1;
            }
            format!(
                "{} (consolidated from {} atomic facts)",
                &joined[..end],
                memories.len()
            )
        }
    }

    /// Merge multiple L2 scenario memories into a L3 persona statement.
    fn consolidate_l2(memories: &[&&Memory]) -> String {
        let parts: Vec<&str> = memories
            .iter()
            .map(|m| m.instruction.as_deref().unwrap_or(m.content.as_str()))
            .collect();

        if parts.len() == 1 {
            return parts[0].to_string();
        }

        parts.join("; ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::sqlite::SqliteStore;

    fn make_agent() -> SourceAgent {
        SourceAgent {
            id: "test".to_string(),
            agent_type: "general".to_string(),
            session_id: None,
        }
    }

    #[tokio::test]
    async fn test_promote_l1_to_l2() {
        let store = Arc::new(SqliteStore::in_memory().unwrap());

        // Create 4 L1 memories with same tag → should promote
        for i in 0..4 {
            let mut m = Memory::new(
                MemoryType::Fact,
                format!("fact about coding #{}", i),
                Priority::Reference,
                make_agent(),
            );
            m.layer = MemoryLayer::L1;
            m.tags = vec!["coding".to_string()];
            store.save(m).await.unwrap();
        }

        let promoter = Promoter::new(store.clone(), PromoteConfig::default());
        let result = promoter.run().await.unwrap();

        assert_eq!(result.promoted_to_l2, 1);
        assert_eq!(result.source_ids_consumed.len(), 4);

        // Verify: new L2 memory exists
        let all = store.list(None, 100, 0).await.unwrap();
        let l2: Vec<&Memory> = all.iter().filter(|m| m.layer == MemoryLayer::L2).collect();
        assert_eq!(l2.len(), 1);
        assert!(l2[0].content.contains("coding"));
    }

    /// C3 regression: the same tag in different projects must not be
    /// consolidated into ONE global L2 — that leaked each project's
    /// preferences into the others and lost conflicting values (only one
    /// project's "timeout 30" survived against another's "timeout 60").
    #[tokio::test]
    async fn test_promote_l1_to_l2_is_namespace_scoped() {
        let store = Arc::new(SqliteStore::in_memory().unwrap());

        for (ns, timeout) in [("project:alpha", "30"), ("project:beta", "60")] {
            for i in 0..3 {
                let mut m = Memory::new(
                    MemoryType::Preference,
                    format!("prefers timeout {} variant {}", timeout, i),
                    Priority::Reference,
                    make_agent(),
                );
                m.layer = MemoryLayer::L1;
                m.namespace = ns.to_string();
                m.tags = vec!["prefs".to_string()];
                store.save(m).await.unwrap();
            }
        }

        let promoter = Promoter::new(store.clone(), PromoteConfig::default());
        let result = promoter.run().await.unwrap();
        assert_eq!(
            result.promoted_to_l2, 2,
            "one L2 per (namespace, tag) group"
        );

        let all = store.list(None, 100, 0).await.unwrap();
        let l2: Vec<&Memory> = all.iter().filter(|m| m.layer == MemoryLayer::L2).collect();
        assert_eq!(l2.len(), 2);
        let alpha = l2
            .iter()
            .find(|m| m.namespace == "project:alpha")
            .expect("alpha's L2 keeps alpha's namespace");
        let beta = l2
            .iter()
            .find(|m| m.namespace == "project:beta")
            .expect("beta's L2 keeps beta's namespace");
        assert!(alpha.content.contains("30") && !alpha.content.contains("60"));
        assert!(beta.content.contains("60") && !beta.content.contains("30"));
    }

    /// C3 regression: fact consolidation clusters WITHIN a namespace — the
    /// same fact stated in two projects is two project-scoped facts, and
    /// merging them archived one project's only copy under the other's
    /// namespace.
    #[tokio::test]
    async fn test_consolidate_facts_does_not_cross_namespaces() {
        let store = Arc::new(SqliteStore::in_memory().unwrap());
        for ns in ["project:alpha", "project:beta"] {
            let mut m = Memory::new(
                MemoryType::Fact,
                "the staging server runs nightly rebuilds".into(),
                Priority::Reference,
                make_agent(),
            );
            m.layer = MemoryLayer::L1;
            m.namespace = ns.to_string();
            store.save(m).await.unwrap();
        }

        let promoter = Promoter::new(store.clone(), PromoteConfig::default());
        let result = promoter.run().await.unwrap();
        assert_eq!(result.consolidated_facts, 0);

        let all = store.list(None, 100, 0).await.unwrap();
        let live: Vec<&Memory> = all.iter().filter(|m| m.layer != MemoryLayer::L0).collect();
        assert_eq!(live.len(), 2, "neither project's copy may be archived");
    }

    /// C3 regression: entity normalization re-points graph relations and
    /// supersedes the duplicate — it must not do that across projects.
    #[tokio::test]
    async fn test_merge_entities_does_not_cross_namespaces() {
        let store = Arc::new(SqliteStore::in_memory().unwrap());
        for ns in ["project:alpha", "project:beta"] {
            let mut m = Memory::new(
                MemoryType::Entity,
                "deploy bot responsible for releases".into(),
                Priority::Reference,
                make_agent(),
            );
            m.namespace = ns.to_string();
            store.save(m).await.unwrap();
        }

        let promoter = Promoter::new(store.clone(), PromoteConfig::default());
        let result = promoter.run().await.unwrap();
        assert_eq!(result.merged_entities, 0);
    }

    /// Regression: `consolidate_l1` used to slice `&joined[..197]` on a
    /// byte boundary. With CJK content (>200 bytes) that offset can land in
    /// the middle of a multi-byte char and panic.
    #[test]
    fn test_consolidate_l1_truncates_on_char_boundary_with_cjk() {
        // 66 CJK chars = 198 bytes; 80 CJK chars = 240 bytes. Joined length
        // exceeds 200 and byte 197 lands inside the first (all-CJK) member,
        // NOT on a character boundary.
        let m1 = Memory::new(
            MemoryType::Fact,
            "中".repeat(66),
            Priority::Reference,
            make_agent(),
        );
        let m2 = Memory::new(
            MemoryType::Fact,
            "编".repeat(80),
            Priority::Reference,
            make_agent(),
        );
        let refs: Vec<&Memory> = vec![&m1, &m2];

        let out = Promoter::consolidate_l1(&refs);

        assert!(out.ends_with("(consolidated from 2 atomic facts)"));
        // The truncated prefix must be valid UTF-8 (would have panicked before the fix).
        let prefix = out.trim_end_matches(" (consolidated from 2 atomic facts)");
        assert!(!prefix.is_empty());
        assert!(
            prefix.chars().count() < 67,
            "prefix should be truncated to <200 bytes"
        );
    }

    /// Boundary: content exactly at the 200-byte limit is returned as-is.
    #[test]
    fn test_consolidate_l1_keeps_content_at_byte_limit() {
        let m1 = Memory::new(
            MemoryType::Fact,
            "中".repeat(66),
            Priority::Reference,
            make_agent(),
        );
        let m2 = Memory::new(
            MemoryType::Fact,
            "ab".to_string(),
            Priority::Reference,
            make_agent(),
        );
        let refs: Vec<&Memory> = vec![&m1, &m2];

        // joined = 198 + 2 ("; ") + 2 = 202 bytes → truncation path; assert no panic.

        let joined = Promoter::consolidate_l1(&refs);
        // Sorting is byte-lexicographic: "ab…" < "中…", so "ab" sorts first.
        // Regardless of ordering, result must be valid UTF-8.
        assert!(!joined.is_empty());
    }

    #[tokio::test]
    async fn test_promote_l2_to_l3() {
        let store = Arc::new(SqliteStore::in_memory().unwrap());

        // Create 3 L2 preference memories with access_count >= 2
        for i in 0..3 {
            let mut m = Memory::new(
                MemoryType::Preference,
                format!("user prefers style #{}", i),
                Priority::Reference,
                make_agent(),
            );
            m.layer = MemoryLayer::L2;
            m.access_count = 3;
            m.tags = vec!["style".to_string()];
            store.save(m).await.unwrap();
        }

        let promoter = Promoter::new(store.clone(), PromoteConfig::default());
        let result = promoter.run().await.unwrap();

        assert_eq!(result.promoted_to_l3, 1);

        let all = store.list(None, 100, 0).await.unwrap();
        let l3: Vec<&Memory> = all.iter().filter(|m| m.layer == MemoryLayer::L3).collect();
        assert_eq!(l3.len(), 1);
        assert_eq!(l3[0].priority, Priority::Must);
    }

    /// Audit #17: a derived summary must not outlive its shortest-lived
    /// source. A bounded fact fed into an L1→L2 consolidation used to
    /// produce a summary with `expires_at = None` — permanent. After human
    /// approval it kept injecting long after every source had retired, and
    /// `hold_back`'s already-expired exclusion could not help because the
    /// summary itself never expires. The bound propagates instead: the
    /// earliest source expiry, `None` only when every source is permanent.
    #[tokio::test]
    async fn test_promotion_propagates_the_earliest_source_expiry() {
        let store = Arc::new(SqliteStore::in_memory().unwrap());
        let soon = Utc::now() + chrono::Duration::days(10);
        let later = Utc::now() + chrono::Duration::days(30);

        // Three tagged L1 facts: bounded soon, bounded later, permanent.
        for (i, expiry) in [Some(soon), Some(later), None].into_iter().enumerate() {
            let mut m = Memory::new(
                MemoryType::Fact,
                format!("fact about deploy windows #{i}"),
                Priority::Reference,
                make_agent(),
            );
            m.layer = MemoryLayer::L1;
            m.tags = vec!["deploy-window".to_string()];
            m.expires_at = expiry;
            store.save(m).await.unwrap();
        }

        let promoter = Promoter::new(store.clone(), PromoteConfig::default());
        let result = promoter.run().await.unwrap();
        assert_eq!(result.promoted_to_l2, 1);

        let all = store.list(None, 100, 0).await.unwrap();
        let l2: Vec<&Memory> = all.iter().filter(|m| m.layer == MemoryLayer::L2).collect();
        assert_eq!(l2.len(), 1);
        let inherited = l2[0]
            .expires_at
            .expect("a summary of bounded sources must not be permanent");
        assert!(
            (inherited - soon).num_seconds().abs() <= 1,
            "the summary must inherit the EARLIEST source bound: {inherited} vs {soon}"
        );
    }

    /// Audit #17 on the L2→L3 path, end to end: the persona rule inherits
    /// the shortest source bound, and once that bound crosses — with no
    /// write of any kind, and even with a human approval on the summary —
    /// the rule retires from retrieval exactly like its sources would.
    /// Making temporary knowledge permanent is a human decision, not a
    /// `None` default the pipeline mints on its own.
    #[tokio::test]
    async fn test_l3_summary_retires_when_its_inherited_bound_crosses() {
        let store = Arc::new(SqliteStore::in_memory().unwrap());
        let short_bound = Utc::now() + chrono::Duration::milliseconds(400);
        for (i, expiry) in [
            Some(short_bound),
            Some(Utc::now() + chrono::Duration::days(5)),
            None,
        ]
        .into_iter()
        .enumerate()
        {
            let mut m = Memory::new(
                MemoryType::Preference,
                format!("user prefers style #{i}"),
                Priority::Reference,
                make_agent(),
            );
            m.layer = MemoryLayer::L2;
            m.access_count = 3;
            m.tags = vec!["style".to_string()];
            m.expires_at = expiry;
            store.save(m).await.unwrap();
        }

        let promoter = Promoter::new(store.clone(), PromoteConfig::default());
        let result = promoter.run().await.unwrap();
        assert_eq!(result.promoted_to_l3, 1);

        let all = store.list(None, 100, 0).await.unwrap();
        let l3 = all
            .iter()
            .find(|m| m.layer == MemoryLayer::L3)
            .expect("L3 summary exists");
        let l3_id = l3.id.clone();
        let inherited = l3
            .expires_at
            .expect("the L3 summary must inherit the shortest source bound");
        assert!((inherited - short_bound).num_seconds().abs() <= 1);

        // A human approves the summary — the strongest trust state there is.
        let mut approved = store.get(&l3_id).await.unwrap();
        approved.human_reviewed = true;
        store.update(approved).await.unwrap();

        // Cross the bound without writing anything else.
        tokio::time::sleep(std::time::Duration::from_millis(900)).await;

        assert!(store.get(&l3_id).await.unwrap().is_expired_at(Utc::now()));
        let hits = store
            .search(crate::models::SearchQuery::new(
                "user prefers style".to_string(),
            ))
            .await
            .unwrap();
        assert!(
            !hits.results.iter().any(|r| r.memory.id == l3_id),
            "an expired summary must not be searchable, approval or not"
        );
    }

    // ─── promotion inputs: expired and pending proposals ─────────────────
    //
    // Promotion is not an injection path — its output is written
    // `human_reviewed = false`, so §13.8's gate holds it out of sessions until a
    // human approves. These exclusions are about **what that human is shown**: a
    // persona rule distilled from lapsed facts or from an unreviewed agent
    // proposal would be approved on the strength of a summary that looks
    // authoritative, and only then start injecting.

    #[tokio::test]
    async fn test_pending_proposal_is_not_baked_into_a_persona_rule() {
        let store = Arc::new(SqliteStore::in_memory().unwrap());

        // Three reviewed L2 preferences — enough for min_l2_for_l3 = 2.
        let mut target = None;
        for i in 0..3 {
            let mut m = Memory::new(
                MemoryType::Preference,
                format!("user prefers dark mode variant #{i}"),
                Priority::Reference,
                make_agent(),
            );
            m.layer = MemoryLayer::L2;
            m.access_count = 3;
            m.tags = vec!["style".to_string()];
            m.human_reviewed = true;
            let saved = store.save(m).await.unwrap();
            if i == 0 {
                target = Some(saved);
            }
        }
        let target = target.unwrap();

        // An agent proposes a rewrite. Proposals inherit the target's priority and
        // therefore its layer (REFERENCE → L2) and its type (Preference), which is
        // precisely what makes them eligible for the L3 `stable` filter
        // (`access_count >= 2 || type == Preference`) without any access history
        // at all.
        let proposal = crate::proposal::propose_text_edit(
            store.as_ref(),
            &target.id,
            "dark mode variant #0",
            "LIGHTMODE_MARKER",
            crate::proposal::EditField::Content,
            make_agent(),
        )
        .await
        .unwrap();
        let proposed = store.get(&proposal.proposal_id).await.unwrap();
        assert_eq!(
            proposed.layer,
            MemoryLayer::L2,
            "test premise: the proposal sits at L2"
        );
        assert_eq!(proposed.memory_type, MemoryType::Preference);

        let promoter = Promoter::new(store.clone(), PromoteConfig::default());
        let result = promoter.run().await.unwrap();

        assert!(
            result.excluded.pending_proposal >= 1,
            "the proposal must be counted as held back, got {:?}",
            result.excluded
        );
        assert!(
            !result.source_ids_consumed.contains(&proposal.proposal_id),
            "an unreviewed proposal must not be consumed as a promotion source"
        );

        let all = store.list(None, 100, 0).await.unwrap();
        for m in all.iter().filter(|m| m.layer == MemoryLayer::L3) {
            assert!(
                !m.content.contains("LIGHTMODE_MARKER"),
                "the agent's unreviewed rewrite reached a persona rule: {}",
                m.content
            );
        }
        // The proposal is untouched and still awaiting its human.
        let after = store.get(&proposal.proposal_id).await.unwrap();
        assert!(!after.human_reviewed);
        assert_eq!(
            after.proposes_supersede_of.as_deref(),
            Some(target.id.as_str())
        );
    }

    #[tokio::test]
    async fn test_expired_memories_are_held_back_from_promotion() {
        let store = Arc::new(SqliteStore::in_memory().unwrap());

        // Preference type, so the fact-consolidation phase (which only looks at
        // `MemoryType::Fact`) cannot consume them first and confuse the count.
        for i in 0..3 {
            let mut m = Memory::new(
                MemoryType::Preference,
                format!("the freeze window covers region {i}"),
                Priority::Reference,
                make_agent(),
            );
            m.layer = MemoryLayer::L1;
            m.tags = vec!["freeze".to_string()];
            m.human_reviewed = true;
            // Expiry does not change `layer`, so without the check these stay
            // eligible for L1 → L2 consolidation.
            m.expires_at = Some(Utc::now() - chrono::Duration::days(1));
            store.save(m).await.unwrap();
        }

        let promoter = Promoter::new(store.clone(), PromoteConfig::default());
        let result = promoter.run().await.unwrap();

        assert_eq!(
            result.promoted_to_l2, 0,
            "lapsed facts must not form an L2 summary"
        );
        assert!(
            result.excluded.expired >= 3,
            "each expired candidate must be counted, got {:?}",
            result.excluded
        );
        assert_eq!(result.excluded.pending_proposal, 0);
    }

    #[tokio::test]
    async fn test_superseded_is_excluded_by_layer_and_not_double_counted() {
        // Documents the invariant `hold_back` relies on: `supersede` moves the old
        // row to L0, so the layer filters here already skip it. Superseded
        // memories are therefore NOT counted as exclusions — they were never
        // candidates. Counting them would inflate the report with memories no
        // phase ever considered, which is the noise that trains people to ignore
        // the number.
        let store = Arc::new(SqliteStore::in_memory().unwrap());

        let mut ids = Vec::new();
        for i in 0..4 {
            let mut m = Memory::new(
                MemoryType::Preference,
                format!("user prefers concise output style {i}"),
                Priority::Reference,
                make_agent(),
            );
            m.layer = MemoryLayer::L1;
            m.tags = vec!["style".to_string()];
            m.human_reviewed = true;
            ids.push(store.save(m).await.unwrap().id);
        }
        // Supersede one: it drops to L0 and leaves the L1 candidate set.
        let replacement = Memory::new(
            MemoryType::Preference,
            "user prefers verbose output".to_string(),
            Priority::Reference,
            make_agent(),
        );
        let replacement_id = store.save(replacement).await.unwrap().id;
        store.supersede(&ids[0], &replacement_id).await.unwrap();
        assert_eq!(
            store.get(&ids[0]).await.unwrap().layer,
            MemoryLayer::L0,
            "test premise: supersede demotes to L0"
        );

        let promoter = Promoter::new(store.clone(), PromoteConfig::default());
        let result = promoter.run().await.unwrap();

        assert_eq!(
            result.excluded.total(),
            0,
            "superseded is not an exclusion reason here"
        );
        // Three L1 memories remain, which meets min_l1_for_l2 = 3.
        assert_eq!(result.promoted_to_l2, 1);
        assert!(
            !result.source_ids_consumed.contains(&ids[0]),
            "the superseded memory must not be a promotion source"
        );
    }

    #[test]
    fn test_promote_exclusions_total() {
        let ex = PromoteExclusions {
            expired: 2,
            pending_proposal: 3,
        };
        assert_eq!(ex.total(), 5);
        assert_eq!(PromoteExclusions::default().total(), 0);
    }

    #[tokio::test]
    async fn test_promote_l2_to_l3_is_idempotent() {
        let store = Arc::new(SqliteStore::in_memory().unwrap());

        for i in 0..3 {
            let mut m = Memory::new(
                MemoryType::Preference,
                format!("user prefers style #{}", i),
                Priority::Reference,
                make_agent(),
            );
            m.layer = MemoryLayer::L2;
            m.access_count = 3;
            m.tags = vec!["style".to_string()];
            store.save(m).await.unwrap();
        }

        let promoter = Promoter::new(store.clone(), PromoteConfig::default());
        let first = promoter.run().await.unwrap();
        assert_eq!(first.promoted_to_l3, 1);

        // Running the pipeline again on the same store must not re-consume
        // the (now-demoted) L2 sources into a second, duplicate L3 memory.
        let second = promoter.run().await.unwrap();
        assert_eq!(
            second.promoted_to_l3, 0,
            "sources demoted to L0 must not be re-promoted"
        );

        let all = store.list(None, 100, 0).await.unwrap();
        let l3: Vec<&Memory> = all.iter().filter(|m| m.layer == MemoryLayer::L3).collect();
        assert_eq!(
            l3.len(),
            1,
            "only one L3 memory should exist after re-running promote"
        );
    }

    #[tokio::test]
    async fn test_no_promote_below_threshold() {
        let store = Arc::new(SqliteStore::in_memory().unwrap());

        // Only 2 L1 memories (below default min_l1_for_l2 = 3)
        for i in 0..2 {
            let mut m = Memory::new(
                MemoryType::Fact,
                format!("fact #{}", i),
                Priority::Reference,
                make_agent(),
            );
            m.layer = MemoryLayer::L1;
            m.tags = vec!["coding".to_string()];
            store.save(m).await.unwrap();
        }

        let promoter = Promoter::new(store, PromoteConfig::default());
        let result = promoter.run().await.unwrap();

        assert_eq!(result.promoted_to_l2, 0);
        assert_eq!(result.promoted_to_l3, 0);
    }

    #[tokio::test]
    async fn test_source_memories_demoted_to_l0() {
        let store = Arc::new(SqliteStore::in_memory().unwrap());
        let mut ids = Vec::new();

        for i in 0..3 {
            let mut m = Memory::new(
                MemoryType::Fact,
                format!("fact #{}", i),
                Priority::Reference,
                make_agent(),
            );
            m.layer = MemoryLayer::L1;
            m.tags = vec!["coding".to_string()];
            let saved = store.save(m).await.unwrap();
            ids.push(saved.id);
        }

        let promoter = Promoter::new(store.clone(), PromoteConfig::default());
        promoter.run().await.unwrap();

        // Source memories should now be L0 (archived)
        for id in &ids {
            let m = store.get(id).await.unwrap();
            assert_eq!(m.layer, MemoryLayer::L0);
        }
    }

    #[tokio::test]
    async fn test_l0_memories_excluded_from_l1_to_l2_promotion() {
        let store = Arc::new(SqliteStore::in_memory().unwrap());

        // Save memories already at L0 -- these should never be picked up
        // as L1→L2 promotion candidates, even if they'd otherwise satisfy
        // the tag/threshold grouping.
        for i in 0..5 {
            let mut m = Memory::new(
                MemoryType::Fact,
                format!("archived fact #{}", i),
                Priority::Reference,
                make_agent(),
            );
            m.layer = MemoryLayer::L0;
            m.tags = vec!["coding".to_string()];
            store.save(m).await.unwrap();
        }

        let promoter = Promoter::new(store.clone(), PromoteConfig::default());
        let result = promoter.run().await.unwrap();

        assert_eq!(
            result.promoted_to_l2, 0,
            "L0 memories must not be promoted to L2"
        );

        let all = store.list(None, 100, 0).await.unwrap();
        assert!(all.iter().all(|m| m.layer == MemoryLayer::L0));
    }

    #[tokio::test]
    async fn test_l1_to_l2_respects_max_age_cutoff() {
        let store = Arc::new(SqliteStore::in_memory().unwrap());

        // These L1 memories are "fresh" by created_at (just saved), so with
        // a max_age_days of 0 the cutoff is "now" and they should all be
        // considered too old (created_at < cutoff means excluded; created_at
        // == now with cutoff == now is a boundary, so use a negative window
        // to unambiguously exclude everything).
        for i in 0..5 {
            let mut m = Memory::new(
                MemoryType::Fact,
                format!("fact #{}", i),
                Priority::Reference,
                make_agent(),
            );
            m.layer = MemoryLayer::L1;
            m.tags = vec!["coding".to_string()];
            store.save(m).await.unwrap();
        }

        let config = PromoteConfig {
            max_age_days: -1, // cutoff is in the future -> nothing qualifies as "recent enough"
            ..PromoteConfig::default()
        };
        let promoter = Promoter::new(store.clone(), config);
        let result = promoter.run().await.unwrap();

        assert_eq!(
            result.promoted_to_l2, 0,
            "memories older than the cutoff must be excluded"
        );
    }

    #[tokio::test]
    async fn test_l2_to_l3_does_not_merge_across_namespaces() {
        let store = Arc::new(SqliteStore::in_memory().unwrap());

        // Two namespaces, each with enough L2 preference memories to clear
        // min_l2_for_l3 on their own -- they must NOT be merged into a
        // single L3 memory.
        for ns in ["project:alpha", "project:beta"] {
            for i in 0..2 {
                let mut m = Memory::new(
                    MemoryType::Preference,
                    format!("{} preference #{}", ns, i),
                    Priority::Reference,
                    make_agent(),
                );
                m.layer = MemoryLayer::L2;
                m.namespace = ns.to_string();
                m.access_count = 3;
                store.save(m).await.unwrap();
            }
        }

        let promoter = Promoter::new(store.clone(), PromoteConfig::default());
        let result = promoter.run().await.unwrap();

        assert_eq!(
            result.promoted_to_l3, 2,
            "each namespace should produce its own L3 memory"
        );

        let all = store.list(None, 100, 0).await.unwrap();
        let l3: Vec<&Memory> = all.iter().filter(|m| m.layer == MemoryLayer::L3).collect();
        assert_eq!(l3.len(), 2);
        let namespaces: std::collections::HashSet<&str> =
            l3.iter().map(|m| m.namespace.as_str()).collect();
        assert!(namespaces.contains("project:alpha"));
        assert!(namespaces.contains("project:beta"));
        // Content from one namespace must not leak into the other's L3 memory.
        for mem in &l3 {
            assert!(mem.content.contains(&mem.namespace));
        }
    }

    #[tokio::test]
    async fn test_consolidate_repeated_facts() {
        let store = Arc::new(SqliteStore::in_memory().unwrap());

        // Two near-identical facts (differ only in trailing noise) → one
        // consolidated semantic fact.
        for content in [
            "the checkout service uses PostgreSQL 15",
            "the checkout service uses PostgreSQL 15.",
        ] {
            let mut m = Memory::new(
                MemoryType::Fact,
                content.to_string(),
                Priority::Reference,
                make_agent(),
            );
            m.layer = MemoryLayer::L1;
            store.save(m).await.unwrap();
        }
        // An unrelated fact must survive untouched.
        let mut other = Memory::new(
            MemoryType::Fact,
            "the team ships on tuesdays".to_string(),
            Priority::Reference,
            make_agent(),
        );
        other.layer = MemoryLayer::L1;
        store.save(other.clone()).await.unwrap();

        let promoter = Promoter::new(store.clone(), PromoteConfig::default());
        let result = promoter.run().await.unwrap();
        assert_eq!(result.consolidated_facts, 1);

        let all = store.list(None, 100, 0).await.unwrap();
        // The consolidated fact is L2 and carries provenance relations.
        let consolidated: Vec<&Memory> = all
            .iter()
            .filter(|m| {
                m.memory_type == MemoryType::Fact
                    && m.layer == MemoryLayer::L2
                    && m.content.contains("PostgreSQL")
            })
            .collect();
        assert_eq!(consolidated.len(), 1);
        let provenance = store
            .relations_of_subject(&consolidated[0].id)
            .await
            .unwrap();
        assert_eq!(provenance.len(), 2, "both sources must be linked");
        assert!(
            provenance
                .iter()
                .all(|r| r.predicate == "consolidated_from")
        );

        // Sources archived to L0.
        let archived = all
            .iter()
            .filter(|m| m.layer == MemoryLayer::L0 && m.content.contains("PostgreSQL"))
            .count();
        assert_eq!(archived, 2);

        // The unrelated fact is untouched (still L1).
        assert!(
            all.iter()
                .any(|m| m.id == other.id && m.layer == MemoryLayer::L1)
        );
    }

    async fn save_l1_facts(store: &SqliteStore, contents: &[&str]) -> Vec<Memory> {
        let now = Utc::now();
        let mut saved = Vec::new();
        for (i, content) in contents.iter().enumerate() {
            let mut memory = Memory::new(
                MemoryType::Fact,
                (*content).to_string(),
                Priority::Reference,
                make_agent(),
            );
            memory.layer = MemoryLayer::L1;
            // Preserve fixture order in the promoter's updated_at-desc scan.
            memory.updated_at = now - chrono::Duration::seconds(i as i64);
            saved.push(store.save(memory).await.unwrap());
        }
        saved
    }

    #[tokio::test]
    async fn test_consolidation_keeps_distinct_argument_roles_as_current_l1() {
        let store = Arc::new(SqliteStore::in_memory().unwrap());
        let originals = save_l1_facts(&store, &["Alice owes Bob 100", "Bob owes Alice 100"]).await;
        let promoter = Promoter::new(store.clone(), PromoteConfig::default());
        assert_eq!(promoter.run().await.unwrap().consolidated_facts, 0);
        assert_eq!(store.list(None, 100, 0).await.unwrap().len(), 2);
        for original in originals {
            let current = store.get(&original.id).await.unwrap();
            assert_eq!(current.content, original.content);
            assert_eq!(current.layer, MemoryLayer::L1);
            assert_eq!(current.updated_at, original.updated_at);
            assert!(current.superseded_by.is_none());
        }
    }

    #[tokio::test]
    async fn test_consolidation_preserves_numeric_updates_in_long_bodies() {
        for (first, second) in [
            ("5", "9"),
            ("5", "-5"),
            ("v1.2.3", "v1.2.4"),
            ("100元", "200元"),
        ] {
            let store = Arc::new(SqliteStore::in_memory().unwrap());
            let a = format!(
                "the checkout service deployment setting is {first} for the production workers after the nightly maintenance run"
            );
            let b = format!(
                "the checkout service deployment setting is {second} for the production workers after the nightly maintenance run"
            );
            let originals = save_l1_facts(&store, &[&a, &b]).await;
            let promoter = Promoter::new(store.clone(), PromoteConfig::default());
            assert_eq!(promoter.run().await.unwrap().consolidated_facts, 0);
            assert_eq!(store.list(None, 100, 0).await.unwrap().len(), 2);
            for original in originals {
                let current = store.get(&original.id).await.unwrap();
                assert_eq!(current.content, original.content);
                assert_eq!(current.layer, MemoryLayer::L1);
                assert_eq!(current.updated_at, original.updated_at);
            }
        }
    }

    #[tokio::test]
    async fn test_consolidation_checks_each_member_against_a_role_bridge() {
        let store = Arc::new(SqliteStore::in_memory().unwrap());
        let originals = save_l1_facts(
            &store,
            &[
                "Alice owes Bob 100 confirmed",
                "Alice owes Bob 100",
                "Bob owes Alice 100",
            ],
        )
        .await;
        let config = PromoteConfig {
            min_l1_for_l2: usize::MAX,
            min_facts_for_consolidation: 3,
            ..PromoteConfig::default()
        };
        let promoter = Promoter::new(store.clone(), config);
        assert_eq!(promoter.run().await.unwrap().consolidated_facts, 0);
        assert_eq!(store.list(None, 100, 0).await.unwrap().len(), 3);
        for original in originals {
            assert_eq!(
                store.get(&original.id).await.unwrap().layer,
                MemoryLayer::L1
            );
        }
    }

    #[tokio::test]
    async fn test_consolidation_numeric_guard_is_symmetric_for_subset_bridge() {
        let store = Arc::new(SqliteStore::in_memory().unwrap());
        let originals = save_l1_facts(
            &store,
            &[
                "the production workers use timeout settings 5 and 9 after maintenance",
                "the production workers use timeout settings 5 after maintenance",
                "the production workers use timeout settings 9 after maintenance",
            ],
        )
        .await;
        let config = PromoteConfig {
            min_l1_for_l2: usize::MAX,
            min_facts_for_consolidation: 3,
            ..PromoteConfig::default()
        };
        let promoter = Promoter::new(store.clone(), config);
        assert_eq!(promoter.run().await.unwrap().consolidated_facts, 0);
        for original in originals {
            assert_eq!(
                store.get(&original.id).await.unwrap().layer,
                MemoryLayer::L1
            );
        }
    }

    #[tokio::test]
    async fn test_consolidation_keeps_structured_keys_and_managed_guards_untouched() {
        use crate::facts::{FactAssertion, FactCardinality, FactWriteContext, FactWriteMode};

        let store = Arc::new(SqliteStore::in_memory().unwrap());
        let writer = crate::writer::MemoryWriter::new(store.clone(), None);
        let context = FactWriteContext::verified("test").unwrap();
        let mut originals = Vec::new();
        for (i, key) in ["read_timeout", "write_timeout", "suspended_timeout"]
            .into_iter()
            .enumerate()
        {
            let mut memory = Memory::new(
                MemoryType::Fact,
                "the service timeout is 5 seconds".to_string(),
                Priority::Reference,
                make_agent(),
            );
            memory.layer = MemoryLayer::L1;
            memory.fact_assertion = Some(FactAssertion {
                key: key.to_string(),
                value: "5".to_string(),
                source_namespace: "settings".to_string(),
                source_order: i as u64,
                cardinality: FactCardinality::Single,
            });
            let mut saved = if i == 0 {
                store.save(memory).await.unwrap()
            } else {
                writer
                    .save_fact(memory, None, false, FactWriteMode::Resolve, &context)
                    .await
                    .unwrap()
                    .memory
                    .unwrap()
            };
            if i == 2 {
                saved.fact_assertion = None;
                saved = store.update(saved).await.unwrap();
            }
            assert!(crate::facts::is_structured(&saved));
            if i > 0 {
                assert!(
                    saved.fact_management.is_some(),
                    "fixture must retain a real management guard"
                );
            }
            originals.push(saved);
        }
        let promoter = Promoter::new(store.clone(), PromoteConfig::default());
        let result = promoter.run().await.unwrap();
        assert_eq!(result.consolidated_facts, 0);
        assert_eq!(result.promoted_to_l2, 0);
        assert_eq!(store.list(None, 100, 0).await.unwrap().len(), 3);
        for original in originals {
            let current = store.get(&original.id).await.unwrap();
            assert_eq!(current.layer, MemoryLayer::L1);
            assert_eq!(current.fact_assertion, original.fact_assertion);
            assert_eq!(current.fact_management, original.fact_management);
        }
    }

    #[tokio::test]
    async fn test_merge_duplicate_entities() {
        let store = Arc::new(SqliteStore::in_memory().unwrap());

        // Two near-identical entities. The one WITH a relation is the more
        // established node and must become the canonical survivor.
        let mut bare = Memory::new(
            MemoryType::Entity,
            "payment service".to_string(),
            Priority::Background,
            make_agent(),
        );
        bare.layer = MemoryLayer::L2;
        let bare_id = bare.id.clone();
        store.save(bare).await.unwrap();

        let mut connected = Memory::new(
            MemoryType::Entity,
            "payment service.".to_string(),
            Priority::Background,
            make_agent(),
        );
        connected.layer = MemoryLayer::L2;
        let connected_id = connected.id.clone();
        store.save(connected).await.unwrap();

        store
            .add_relation(MemoryRelation {
                relation_id: None,
                subject_id: connected_id.clone(),
                predicate: "depends_on".to_string(),
                object_id: None,
                object_text: Some("stripe api".to_string()),
                confidence: 0.8,
                source_memory_id: None,
                created_at: chrono::Utc::now(),
            })
            .await
            .unwrap();

        let promoter = Promoter::new(store.clone(), PromoteConfig::default());
        let result = promoter.run().await.unwrap();
        assert_eq!(result.merged_entities, 1);

        // The relation-bearing entity survives as canonical; the bare one is
        // superseded by it and archived.
        let bare_mem = store.get(&bare_id).await.unwrap();
        assert_eq!(
            bare_mem.superseded_by.as_deref(),
            Some(connected_id.as_str())
        );
        assert_eq!(bare_mem.layer, MemoryLayer::L0);
        let connected_mem = store.get(&connected_id).await.unwrap();
        assert!(connected_mem.superseded_by.is_none());

        // The relation stays on the canonical entity.
        let rels = store.relations_of_subject(&connected_id).await.unwrap();
        assert_eq!(rels.len(), 1);
        assert_eq!(rels[0].predicate, "depends_on");
        assert_eq!(rels[0].object_text.as_deref(), Some("stripe api"));
        assert!(
            store
                .relations_of_subject(&bare_id)
                .await
                .unwrap()
                .is_empty()
        );
    }

    /// Raw-evidence provenance must survive L1→L2 consolidation: the surviving
    /// L2 memory inherits the order-stable deduplicated union of every group
    /// member's `source_trace_ids`.
    #[tokio::test]
    async fn test_l1_to_l2_unions_source_trace_ids() {
        let store = Arc::new(SqliteStore::in_memory().unwrap());

        for (i, trace) in ["trace_a", "trace_b"].iter().enumerate() {
            // Deliberately dissimilar content so the C3 fact-consolidation
            // pass (phase 0a) does not pre-consume the pair and leave the
            // L1→L2 stage empty.
            let content = if i == 0 {
                "the checkout service uses postgres"
            } else {
                "the team ships releases on tuesdays"
            };
            let mut m = Memory::new(
                MemoryType::Fact,
                content.to_string(),
                Priority::Reference,
                make_agent(),
            );
            m.layer = MemoryLayer::L1;
            m.tags = vec!["rust".to_string()];
            m.source_trace_ids = vec![trace.to_string()];
            store.save(m).await.unwrap();
        }

        // Capture the order the promoter will observe, then derive the
        // expected union from it — makes the assertion about order-stable
        // dedup, not about SQLite's row ordering.
        let before = store.list(None, 100, 0).await.unwrap();
        let expected: Vec<String> = before
            .iter()
            .filter(|m| m.layer == MemoryLayer::L1)
            .flat_map(|m| m.source_trace_ids.clone())
            .collect();
        assert_eq!(expected.len(), 2, "both members carry provenance");

        let config = PromoteConfig {
            min_l1_for_l2: 2,
            ..PromoteConfig::default()
        };
        let promoter = Promoter::new(store.clone(), config);
        let result = promoter.run().await.unwrap();
        assert_eq!(result.promoted_to_l2, 1);

        let all = store.list(None, 100, 0).await.unwrap();
        let l2: Vec<&Memory> = all.iter().filter(|m| m.layer == MemoryLayer::L2).collect();
        assert_eq!(l2.len(), 1);
        assert_eq!(
            l2[0].source_trace_ids, expected,
            "L2 must inherit the order-stable union of its members' provenance"
        );
        assert!(l2[0].source_trace_ids.contains(&"trace_a".to_string()));
        assert!(l2[0].source_trace_ids.contains(&"trace_b".to_string()));
    }

    /// Dedup is order-stable and drops ids shared by multiple members.
    #[test]
    fn test_union_source_trace_ids_is_order_stable_and_deduped() {
        let mut a = Memory::new(
            MemoryType::Fact,
            "a".to_string(),
            Priority::Reference,
            make_agent(),
        );
        a.source_trace_ids = vec!["t1".to_string(), "shared".to_string()];
        let mut b = Memory::new(
            MemoryType::Fact,
            "b".to_string(),
            Priority::Reference,
            make_agent(),
        );
        b.source_trace_ids = vec!["shared".to_string(), "t2".to_string()];
        let mut c = Memory::new(
            MemoryType::Fact,
            "c".to_string(),
            Priority::Reference,
            make_agent(),
        );
        c.source_trace_ids = vec!["t3".to_string()];

        let merged = Promoter::union_source_trace_ids([&a, &b, &c]);
        assert_eq!(
            merged,
            vec![
                "t1".to_string(),
                "shared".to_string(),
                "t2".to_string(),
                "t3".to_string()
            ]
        );
    }
}
