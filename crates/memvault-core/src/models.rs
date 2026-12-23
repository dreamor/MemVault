use crate::auth::hash_key;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MemoryType {
    Preference,
    Fact,
    Episode,
    Entity,
    Skill,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "UPPERCASE")]
pub enum Priority {
    Must,
    Reference,
    Background,
}

impl Priority {
    /// The layer a freshly saved or re-prioritized memory belongs in.
    ///
    /// Priority and layer are deliberately coupled: promote/injection ordering
    /// reads the layer, while callers reason in priority. Keep this mapping in
    /// one place so REST, CLI and the writer cannot drift apart — REST once
    /// changed `priority` without moving `layer`, leaving a "MUST" on L2.
    pub fn default_layer(&self) -> MemoryLayer {
        match self {
            Priority::Must => MemoryLayer::L3,
            Priority::Reference => MemoryLayer::L2,
            Priority::Background => MemoryLayer::L1,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourceAgent {
    pub id: String,
    pub agent_type: String,
    pub session_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Memory {
    pub id: String,
    #[serde(rename = "type")]
    pub memory_type: MemoryType,
    pub content: String,
    pub instruction: Option<String>,
    pub priority: Priority,
    pub source_agent: SourceAgent,
    pub namespace: String,
    pub confidence: f64,
    pub tags: Vec<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub ai_generated: bool,
    pub human_reviewed: bool,
    pub decay_score: f64,
    pub access_count: u32,
    pub last_read_at: Option<DateTime<Utc>>,
    /// When the remembered fact actually happened in the source
    /// conversation/document, as supplied by the ingesting caller — distinct
    /// from `created_at`, which is when MemVault ingested it. Batch imports
    /// of historical transcripts would otherwise lose all event timing
    /// (every row stamped "now"). `None` = caller supplied no date.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub occurred_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub layer: MemoryLayer,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill_meta: Option<SkillMeta>,
    /// Sharing scope (Phase D). Default `Scoped` = existing namespace rules;
    /// `Shared` = team pool, additionally injected into every session.
    #[serde(default)]
    pub visibility: Visibility,
    /// Set when a newer fact supersedes this one (semantic versioning).
    /// Superseded memories are archived (layer L0), never deleted, so the
    /// history stays restorable; retrieval skips them by default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub superseded_by: Option<String>,
    /// Whether the write that produced this memory (or a later merge into
    /// it) came from an agent_id that had a registered API key checked by
    /// `AgentAuth::authenticate` — as opposed to an unauthenticated caller
    /// simply asserting an agent_id. Distinguishes a cryptographically
    /// vouched-for identity from a self-declared one.
    #[serde(default)]
    pub identity_verified: bool,
    /// Distinct identity-verified `source_agent.id`s whose writes merged into
    /// this memory's content (corroboration signal for the MUST trust gate,
    /// see `router::format::is_trusted`). Never includes unverified agents.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub corroborating_agents: Vec<String>,
    /// L0 raw-evidence memory ids this memory was distilled from (trace
    /// ingestion provenance chain). Populated when a distilled/higher-layer
    /// memory is produced from source transcripts; empty for memories that
    /// were not derived from raw evidence.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub source_trace_ids: Vec<String>,
    /// Human-readable friction-signal summary, set when a Stop-hook-triggered
    /// `extract` passed the friction gate (see `crate::friction`). Lets a
    /// reviewer see why this draft exists without re-reading the transcript.
    /// `None` for memories not produced through that gate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub friction_evidence: Option<String>,
    /// When this memory first transitioned into an `archived:*` namespace
    /// (set once by `decay::run_decay`, guarded by the same check that
    /// prevents the `archived:` prefix from stacking across cycles —
    /// never reset or re-stamped on later decay cycles). `None` if the
    /// memory has never been archived. `updated_at` is NOT a safe signal
    /// for "time since archived": it is bumped by `record_access` even
    /// while the memory stays archived, so `forget::ForgetManager`'s
    /// auto-forget retention check relies on this field instead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived_at: Option<DateTime<Utc>>,
    /// **Valid-time upper bound**: the moment this memory stops being true, as
    /// opposed to `occurred_at` (when the fact happened) and `created_at` (when
    /// MemVault ingested it). Set for facts that are inherently temporary —
    /// "the deploy freeze runs until Friday", "I'm on the 3pm call" — so they
    /// retire themselves instead of decaying slowly into the archive and
    /// getting re-injected as stale truth.
    ///
    /// `None` = no expiry, the default and the right choice for anything that
    /// is not time-bounded. An expired memory is treated exactly like a
    /// superseded one: excluded from retrieval and injection, still visible
    /// through `list`/`checkpoints`/`restore`, never physically deleted by
    /// expiry alone (erasure is `forget`'s job, §9.5).
    ///
    /// The three time axes are deliberately **not** folded into one column:
    /// `occurred_at` is event-time, `created_at` is ingest-time, `expires_at`
    /// bounds valid-time. Collapsing them would make "what did we believe in
    /// August" (`as_of`, valid-time) unanswerable without also losing "when did
    /// this actually happen".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<DateTime<Utc>>,
    /// Set on a **pending edit proposal**: the id of the memory this one would
    /// replace once a human approves it (`crate::proposal`).
    ///
    /// The proposal is a separate memory rather than an in-place edit, and that
    /// is the whole point. §8.3.4 establishes that write access to the vault is
    /// session-injection authority, so an agent-proposed edit that took effect
    /// immediately would let one compromised or spoofed agent rewrite a binding
    /// MUST. Instead the proposal is saved `human_reviewed=false` +
    /// `ai_generated=true`, which the default `MEMVAULT_INJECT_REQUIRE_REVIEW`
    /// gate (§13.8) keeps out of every injection, while **the target is left
    /// untouched and keeps injecting**.
    ///
    /// Approving consumes the link: `proposal::approve` flips the review flag,
    /// supersedes the target, and clears this field, so a second approve cannot
    /// re-supersede. The trail survives on the other side (`target.superseded_by`
    /// points back) and in `memory_history`.
    ///
    /// A memory carrying this field is excluded from retrieval for the same
    /// reason a superseded one is: a pending change is not current truth. It
    /// stays visible through `list_pending` / the Inbox, which is where it is
    /// meant to be read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposes_supersede_of: Option<String>,
    /// Explicit fact identity/order; absent for legacy free-text memories.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fact_assertion: Option<crate::facts::FactAssertion>,
    /// Record-bound server management. Read-only at public intake; trusted
    /// storage/history serde retains it, import and literal writes strip it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fact_management: Option<crate::facts::FactManagement>,
}

/// Persisted per-(agent, session) ingestion watermark for trace ingestion:
/// which transcript turn (0-based `last_seq` = index of the last processed
/// line) has been consumed so far. Lets a crashed/restarted ingestion run
/// resume where it left off instead of re-processing (or skipping) turns.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TraceWatermark {
    pub agent_key: String,
    pub session_id: String,
    /// 0-based transcript line index of the last processed turn.
    pub last_seq: usize,
    pub updated_at: DateTime<Utc>,
}

/// Which forget path produced a [`ForgottenLogEntry`] — recorded explicitly
/// by the caller, never inferred from how many memories matched (a bulk
/// criteria call that happens to match exactly one memory must not be
/// logged as a manual erasure).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ForgetScope {
    /// A single memory erased by id via CLI/MCP/REST.
    Manual,
    /// A set of memories erased by namespace/agent/tag/type/age criteria.
    Bulk,
    /// The unattended retention sweep over long-archived memories.
    Auto,
}

impl ForgetScope {
    pub fn as_str(&self) -> &'static str {
        match self {
            ForgetScope::Manual => "manual",
            ForgetScope::Bulk => "bulk",
            ForgetScope::Auto => "auto",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.to_lowercase().as_str() {
            "manual" => Some(Self::Manual),
            "bulk" => Some(Self::Bulk),
            "auto" => Some(Self::Auto),
            _ => None,
        }
    }
}

/// One append-only audit-trail row proving an erasure happened, without
/// retaining the erased content itself — `content_hash` is a SHA-256 digest
/// (see `forget::content_fingerprint`), never the original text. Written by
/// `forget::ForgetManager::execute` immediately before `MemoryStore::purge`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ForgottenLogEntry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_id: Option<i64>,
    pub memory_id: String,
    pub content_hash: String,
    pub namespace: String,
    pub priority: Priority,
    pub visibility: Visibility,
    pub scope: ForgetScope,
    pub reason: Option<String>,
    pub requested_by: String,
    /// Whether this erasure overrode the normal Priority::Must protection.
    pub must_override: bool,
    pub erased_at: DateTime<Utc>,
}

impl Memory {
    pub fn new(
        memory_type: MemoryType,
        content: String,
        priority: Priority,
        source_agent: SourceAgent,
    ) -> Self {
        let now = Utc::now();
        let layer = priority.default_layer();
        Self {
            id: format!("mem_{}", uuid::Uuid::new_v4().as_simple()),
            memory_type,
            content,
            instruction: None,
            priority,
            source_agent,
            namespace: "global".to_string(),
            confidence: 0.8,
            tags: Vec::new(),
            created_at: now,
            updated_at: now,
            ai_generated: true,
            human_reviewed: false,
            decay_score: 1.0,
            access_count: 0,
            last_read_at: None,
            occurred_at: None,
            layer,
            skill_meta: None,
            visibility: Visibility::Scoped,
            superseded_by: None,
            identity_verified: false,
            corroborating_agents: Vec::new(),
            source_trace_ids: Vec::new(),
            friction_evidence: None,
            archived_at: None,
            expires_at: None,
            proposes_supersede_of: None,
            fact_assertion: None,
            fact_management: None,
        }
    }

    /// Remove server-managed authority from user JSON/Markdown/import intake.
    /// Assertion data remains a declaration, not ownership evidence.
    pub fn sanitize_public_intake(&mut self) {
        self.fact_management = None;
    }

    /// Validate explicit metadata on every create/update path. Internal
    /// management is validated too, but public intake must first strip it.
    pub fn validate_fact_metadata(&self) -> crate::error::Result<()> {
        if let Some(assertion) = self.fact_assertion.as_ref() {
            assertion.validate()?;
        }
        if let Some(management) = self.fact_management.as_ref() {
            management.validate(&self.id)?;
        }
        Ok(())
    }

    /// Whether this memory's valid-time window has closed at `reference`.
    ///
    /// `reference` is the point in time the caller is asking about — `Utc::now()`
    /// for live retrieval, or an `as_of` value for a point-in-time query. A
    /// memory with no `expires_at` never expires. The bound is exclusive: a
    /// memory expiring at exactly `reference` is already expired, matching the
    /// `expires_at > reference` form used in the SQL filters so the two can
    /// never disagree.
    pub fn is_expired_at(&self, reference: DateTime<Utc>) -> bool {
        self.expires_at.is_some_and(|exp| exp <= reference)
    }

    /// Whether this memory was in effect at `reference`: it had been created
    /// and had not yet expired. Supersession is *not* checked here — a
    /// superseded memory was still the current truth before the supersede
    /// happened, and the `superseded_by` field on the reconstructed state
    /// answers that separately.
    pub fn was_in_effect_at(&self, reference: DateTime<Utc>) -> bool {
        self.created_at <= reference && !self.is_expired_at(reference)
    }

    /// The exact text an injection renders for this memory (DESIGN §6.2):
    /// `instruction` when present, otherwise `content`. Compliance snapshots
    /// and the judge must use this one definition so they cannot drift from
    /// what the session actually received.
    pub fn injection_rule_text(&self) -> &str {
        self.instruction.as_deref().unwrap_or(&self.content)
    }

    /// Reject a write whose content is blank (empty or whitespace-only).
    ///
    /// The store is the authoritative backstop for every write path
    /// (REST / MCP / CLI / proxy, create *and* update). `MemoryWriter` calls
    /// this too, so a blank body is refused *before* the delta-write dedup
    /// lookup runs — otherwise an empty save could "merge" into an unrelated
    /// existing row (contributing no residual) and look like a success.
    pub fn validate_content(&self) -> crate::error::Result<()> {
        if self.content.trim().is_empty() {
            return Err(crate::error::MemVaultError::InvalidInput(
                "memory content must not be empty".to_string(),
            ));
        }
        Ok(())
    }
}

/// Outcome of a task an agent executed. Episodic memories attach one of
/// these so retrieval can filter "past failures at X" instead of grepping
/// free text.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum OutcomeStatus {
    Success,
    Failure,
    Partial,
}

impl OutcomeStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            OutcomeStatus::Success => "success",
            OutcomeStatus::Failure => "failure",
            OutcomeStatus::Partial => "partial",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.to_lowercase().as_str() {
            "success" => Some(Self::Success),
            "failure" | "failed" => Some(Self::Failure),
            "partial" => Some(Self::Partial),
            _ => None,
        }
    }
}

/// Metadata-only transcript provenance. Hashes cover raw bytes, not normalized
/// prose; seq values remain JSONL line identities. No transcript is retained.
/// A trace id is a claim about an existing L0 row, never a synthetic line id.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct OutcomeProvenance {
    pub transcript_format: String,
    pub selector_version: String,
    pub task_seq_group: Vec<usize>,
    /// Selected raw row identities. Unlike the enclosing bounds, these exclude
    /// unrelated worked requests interleaved with a delayed tool result.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub evidence_seq_group: Vec<usize>,
    /// Inclusive enclosing raw JSONL bounds of the evidence used for this outcome.
    pub evidence_start_seq: usize,
    pub evidence_end_seq: usize,
    pub source_hash: String,
    /// v2 hashes selected seq/byte-length/raw-byte frames, not the enclosing
    /// contiguous interval. v1 metadata retains its historical interpretation.
    pub window_hash: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub source_trace_ids: Vec<String>,
}

/// Structured result of one task execution, linked 1:1 to an episode
/// `Memory` row. The memory row carries content/tags/namespace (and stays
/// keyword+vector searchable); this record carries the outcome semantics.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EpisodeRecord {
    pub memory_id: String,
    /// What the agent was trying to do.
    pub task: String,
    /// Coarse task category for intent-style matching (deploy/debug/...).
    pub task_type: Option<String>,
    pub status: OutcomeStatus,
    /// Attribution of the outcome, when known.
    pub cause: Option<String>,
    /// Lesson distilled by reflection (filled after the fact).
    pub lesson: Option<String>,
    /// The instruction-form memory generated from `lesson`, if any.
    pub lesson_memory_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome_provenance: Option<OutcomeProvenance>,
    pub occurred_at: DateTime<Utc>,
}

/// Filters for listing episode records. All fields optional; `limit` bounds
/// the result set (newest first).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EpisodeFilter {
    pub task_type: Option<String>,
    pub status: Option<OutcomeStatus>,
    pub namespace: Option<String>,
    /// Only episodes whose source agent recorded this host session id. Stop
    /// hooks fire once per assistant turn, so session-scoped callers use this
    /// to make re-recording the same inferred outcome idempotent.
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default = "default_episode_limit")]
    pub limit: usize,
}

fn default_episode_limit() -> usize {
    50
}

impl Default for EpisodeFilter {
    fn default() -> Self {
        Self {
            task_type: None,
            status: None,
            namespace: None,
            session_id: None,
            limit: default_episode_limit(),
        }
    }
}

/// Which delivery channel is the canonical (only) automatic injection path
/// for an agent — Feature F (docs/DESIGN.md §6.1.3, paper Table 7:
/// spreading one memory budget across multiple injection layers yields no
/// benefit, only duplication). Unset (`None`) means "no restriction": every
/// channel may inject, which preserves pre-Feature-F behavior. Setting it
/// dedups injection so a single agent does not receive the same memory from
/// MCP session_start, the transparent proxy, and synced instruction files all
/// at once.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InjectChannel {
    /// Explicit `session_start` (MCP tool / REST `/api/session`).
    Mcp,
    /// Transparent proxy auto-injection.
    Proxy,
    /// Generated instruction files (`memvault-cli sync`).
    Sync,
}

impl InjectChannel {
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_lowercase().as_str() {
            "mcp" | "session" | "session_start" => Some(Self::Mcp),
            "proxy" => Some(Self::Proxy),
            "sync" | "file" | "files" => Some(Self::Sync),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            InjectChannel::Mcp => "mcp",
            InjectChannel::Proxy => "proxy",
            InjectChannel::Sync => "sync",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentProfile {
    pub id: String,
    pub agent_type: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub inject_rules: InjectRules,
    /// Optional API key for agent authentication.
    /// When set, the client must provide matching credentials on tool calls.
    /// The key is hashed (SHA-256) on load and never stored in plaintext.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    /// Canonical injection channel (Feature F). `None` (default) = every
    /// channel may inject (backward compatible). Set to restrict the agent to
    /// a single delivery path and avoid duplicate injection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inject_channel: Option<InjectChannel>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InjectRules {
    pub max_memories: usize,
    pub token_budget: usize,
    pub priority_order: Vec<Priority>,
    pub namespace_filter: Vec<String>,
    pub exclude_types: Vec<String>,
}

impl Default for InjectRules {
    fn default() -> Self {
        Self {
            max_memories: 8,
            token_budget: 1500,
            priority_order: vec![Priority::Must, Priority::Reference],
            namespace_filter: vec!["global".to_string()],
            exclude_types: Vec::new(),
        }
    }
}

/// Upper bound for any caller-supplied `top_k`.
///
/// Every surface that accepts a `top_k` from outside the process clamps to this
/// before building a [`SearchQuery`] or calling `vector_search` — REST
/// `/api/search`, MCP `search_memory`, and the proxy's `search_memory` tool — so
/// a huge value can never drive candidate-set sizes, merge buffers, or
/// `Vec::with_capacity` allocations (CWE-770/CWE-789). The storage backends clamp
/// again as defense in depth, because a trait method reachable with an unbounded
/// `usize` should not have to trust its callers. `0` stays meaningful as "return
/// nothing" and is handled separately — clamping only trims the upper end.
pub const MAX_TOP_K: usize = 1000;

/// What a retrieval query asks for.
///
/// Filters are namespace × type × priority, plus the two time axes (`as_of`,
/// `occurred_from`/`occurred_to`). There is deliberately **no `agent_id`**:
/// §13.3 forbids agent identity from constraining retrieval, every agent
/// searches the same shared corpus, and per-agent differentiation belongs to
/// injection (`inject_rules`, §13.2). The field existed until 0.7.x and was read
/// by nothing — see §13.3 before re-adding it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchQuery {
    pub query: String,
    pub type_filter: Option<MemoryType>,
    pub priority_filter: Option<Priority>,
    pub namespace: Option<String>,
    /// Maximum number of results to return. `0` is honored as "return
    /// nothing" (empty result set) by every search mode — keyword, semantic,
    /// and hybrid alike. Storage backends clamp larger values to a sane
    /// upper bound ([`MAX_TOP_K`]).
    pub top_k: usize,
    pub token_budget: Option<usize>,
    /// Attach one-hop relations to each result (semantic graph expansion,
    /// C5). Default off — callers opt in when they want the graph context.
    #[serde(default)]
    pub expand_relations: bool,
    /// **Valid-time point-in-time query.** When set, results are restricted to
    /// memories that were in effect at this instant, and each returned memory
    /// is reconstructed to the state it held then (from the `memory_history`
    /// snapshot chain) rather than its current state.
    ///
    /// This is a *third* time axis and is deliberately not folded into the
    /// others: `occurred_at` is when the fact happened (event-time),
    /// `created_at` is when MemVault ingested it (ingest-time), and `as_of` is
    /// "what did MemVault believe at T" (valid-time). A query for
    /// "what was the deploy policy last month" sets `as_of` and leaves
    /// `occurred_at` filtering alone.
    ///
    /// **Recall covers the historical index too.** A memory whose wording has
    /// changed since `as_of` is found by the words it had *then*, via
    /// `memory_history_fts` — not only by its current text. Such hits are marked
    /// [`HitSource::HistoryKeyword`] so "matched today" and "matched then" stay
    /// distinguishable, and a match is kept only when the matched snapshot is the
    /// one actually in effect at `as_of` (a memory edited three times has three
    /// historical versions; only one was current then).
    ///
    /// ⚠️ **Residual limitation: keyword path only.** The vector/semantic path
    /// still embeds current text, so a reworded memory is reachable by its old
    /// *words* but not by its old *meaning*. Covering it would mean embedding
    /// every snapshot and keeping those vectors in step with the history table —
    /// a much larger change for a narrower gain, since the documented failure was
    /// "the wording changed", which is lexical. `get_as_of`/`list_as_of` remain
    /// the exact paths, and `SearchResult::as_of_source` reports what was
    /// reconstructed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub as_of: Option<DateTime<Utc>>,
    /// **Event-time window**, inclusive lower bound: keep only memories whose
    /// `occurred_at` is at or after this instant. Answers "what happened in
    /// March", which is a different question from `as_of`'s "what did MemVault
    /// believe in March".
    ///
    /// The two axes are never folded into one `since`/`until` pair — that is the
    /// rule §9.6 records, and folding them is what makes one of the two questions
    /// unanswerable afterwards.
    ///
    /// **Memories with no `occurred_at` never match an event-time window.** That
    /// is deliberate: an undated memory cannot be said to have happened inside a
    /// range, and including it would return the same rows for every window, which
    /// is noise dressed as a result. The consequence is that this filter only
    /// means anything over memories that were saved with a date — which is why the
    /// CLI states it whenever the flag is used rather than only when the result
    /// comes back empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub occurred_from: Option<DateTime<Utc>>,
    /// Event-time window, inclusive upper bound. See [`SearchQuery::occurred_from`]
    /// for the axis separation and the treatment of undated memories.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub occurred_to: Option<DateTime<Utc>>,
    /// Default project scope for agent-facing search: keep only memories in
    /// this project's namespace (both the canonical `project:<name>` and the
    /// bare `<name>` spelling), in `global`, or marked `visibility=shared`.
    /// Other projects' scoped memories are excluded — the boundary injection
    /// enforces in SQL, applied to search so omitting `namespace` is not an
    /// escape hatch into every project. An explicit `namespace` filter or an
    /// all-namespaces search leaves this unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_project: Option<String>,
}

impl SearchQuery {
    pub fn new(query: String) -> Self {
        Self {
            query,
            type_filter: None,
            priority_filter: None,
            namespace: None,
            top_k: 10,
            token_budget: None,
            expand_relations: false,
            as_of: None,
            occurred_from: None,
            occurred_to: None,
            scope_project: None,
        }
    }
}

/// Parse an optional caller-supplied RFC3339 timestamp.
///
/// Shared by every surface that accepts a time filter (MCP tools, REST, CLI) so
/// the three cannot drift into different tolerance — one accepting `2026-08-01`
/// and another rejecting it would make the same request behave differently
/// depending on which door it came through.
///
/// Returns `Ok(None)` for absent, empty and whitespace-only input: "not supplied"
/// is not an error. Anything else that fails to parse is `Err`, never `None` — a
/// malformed stamp silently becoming "no filter" would return the whole corpus
/// while looking windowed, which is worse than failing.
///
/// The error is a plain `String` rather than [`crate::error::MemVaultError`]
/// because each surface maps it to its own error shape (`McpError::invalid_params`,
/// an HTTP 400, an `anyhow` usage error).
pub fn parse_optional_stamp(
    raw: Option<&str>,
    field: &str,
) -> Result<Option<DateTime<Utc>>, String> {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(None),
        Some(s) => DateTime::parse_from_rfc3339(s)
            .map(|dt| Some(dt.with_timezone(&Utc)))
            .map_err(|e| {
                format!("{field} must be an RFC3339 timestamp (e.g. 2026-08-01T00:00:00Z): {e}")
            }),
    }
}

/// Validate an event-time window as a pair.
///
/// An inverted window (`from > to`) matches nothing, so returning an empty result
/// would be *correct* and completely unhelpful: the caller would assume no memory
/// happened in that range and go looking for a data problem. Reporting it as an
/// error is the only response that says what is actually wrong.
pub fn check_occurred_window(
    from: Option<DateTime<Utc>>,
    to: Option<DateTime<Utc>>,
) -> Result<(), String> {
    if let (Some(f), Some(t)) = (from, to)
        && f > t
    {
        return Err(
            "occurred_from is after occurred_to; the event-time window is empty".to_string(),
        );
    }
    Ok(())
}

/// Where a point-in-time memory state came from. Reported rather than inferred
/// so a caller can tell "this is the live row, nothing has changed since T"
/// from "this was reconstructed from a snapshot" — the two carry different
/// confidence when T is far in the past.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "source")]
pub enum AsOfSource {
    /// The live row was already the state in effect at the requested instant:
    /// no update, supersede or delete has happened since.
    Live,
    /// Reconstructed from the `memory_history` snapshot with this id. That
    /// snapshot holds the state that was *replaced* at `replaced_at`, so it was
    /// current for everything before it.
    History {
        history_id: i64,
        replaced_at: DateTime<Utc>,
    },
}

/// A memory as it stood at a requested instant, plus where that state came
/// from. Returned by the point-in-time read paths (`get_as_of`, `list_as_of`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryAtTime {
    /// The reconstructed state. Its own `created_at`/`expires_at`/
    /// `superseded_by` describe the world as of `as_of`, not as of now — so a
    /// memory that has since been superseded correctly comes back with
    /// `superseded_by: None` when `as_of` precedes the supersede.
    pub memory: Memory,
    /// The instant that was queried, echoed back so a result is self-describing
    /// once it leaves the call that produced it.
    pub as_of: DateTime<Utc>,
    pub source: AsOfSource,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchResult {
    pub memory: Memory,
    pub score: f64,
    /// Recall provenance: which retrieval path(s) surfaced this memory and at
    /// what rank in each. Answers "why is this ranked first?" without
    /// guessing, and lets injection auditing cite how a memory was recalled.
    /// Empty for results that never passed through a ranked retrieval path.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hit_sources: Vec<HitSource>,
    /// Present only when the query set `as_of`. Records where the point-in-time
    /// state now in `memory` came from. `None` on a normal current-truth
    /// search, so the field doubles as "this result was time-travelled".
    ///
    /// Note that `score` still reflects the match against the **current**
    /// index text (see the limitation on `SearchQuery::as_of`) — it is not
    /// recomputed against the reconstructed state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub as_of_source: Option<AsOfSource>,
}

/// One retrieval path that recalled a result, with the 1-based rank the
/// result held in that path's own ranked list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HitSource {
    Keyword {
        rank: usize,
    },
    Vector {
        rank: usize,
    },
    /// Recalled by explicit episodic/procedural matching (lesson task_type /
    /// skill trigger against the session context) rather than ranked
    /// retrieval. Quota enforcement reserves slots for these first, so a
    /// matched procedure is never bumped by generic-search floats.
    ExplicitMatch,
    /// Recalled from the **historical** index: the query matched the text this
    /// memory had at the requested `as_of`, which its current text may no longer
    /// contain (§9.6). Reported distinctly rather than as plain `Keyword` because
    /// the two answer different questions — "matches today" versus "matched
    /// then" — and an `as_of` result that did not say which it was would be
    /// indistinguishable from the limitation this index exists to remove.
    HistoryKeyword {
        rank: usize,
    },
}

impl HitSource {
    /// Short display tag, e.g. `kw#2` / `vec#5`, for CLI/MCP annotations.
    pub fn tag(&self) -> String {
        match self {
            HitSource::Keyword { rank } => format!("kw#{rank}"),
            HitSource::Vector { rank } => format!("vec#{rank}"),
            HitSource::ExplicitMatch => "match".to_string(),
            HitSource::HistoryKeyword { rank } => format!("hist-kw#{rank}"),
        }
    }
}

/// Which keyword-match tier produced a search outcome. Anything other than
/// [`KeywordTier::Strict`] / [`KeywordTier::None`] means matching was relaxed
/// and precision is reduced — that MUST be reported to callers, never hidden:
/// silently relaxed results would be mistaken for exact matches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum KeywordTier {
    /// No keyword constraint was applied (empty query).
    #[default]
    None,
    /// Full tokenization matched (CJK unigrams + bigrams, AND-combined).
    Strict,
    /// Strict tier returned nothing; fell back to CJK unigrams only.
    RelaxedUnigram,
    /// Both strict tiers returned nothing; fell back to an OR over query
    /// tokens and synonym-expansion tokens.
    SynonymFallback,
}

/// Result of a keyword search: the ranked rows plus which tier matched.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchOutcome {
    pub results: Vec<SearchResult>,
    pub keyword_tier: KeywordTier,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "UPPERCASE")]
#[derive(Default)]
pub enum MemoryLayer {
    L0,
    #[default]
    L1,
    L2,
    L3,
}

/// Sharing scope of a memory (Phase D team shared pool).
/// - `Scoped` (default): injected only per the existing namespace rules.
/// - `Shared`: team-pool knowledge — additionally injected into every session
///   regardless of namespace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Visibility {
    #[default]
    Scoped,
    Shared,
}

impl Visibility {
    pub fn as_str(&self) -> &'static str {
        match self {
            Visibility::Scoped => "scoped",
            Visibility::Shared => "shared",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s.to_lowercase().as_str() {
            "shared" => Visibility::Shared,
            _ => Visibility::Scoped,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillMeta {
    pub trigger: Option<String>,
    pub steps: Vec<String>,
    pub verification: Option<String>,
    #[serde(default = "default_skill_version")]
    pub version: u32,
}

/// Tag marking a skill whose associated task failed — the procedure likely
/// needs a human revision. Applied automatically when a recorded failure's
/// task_type matches the skill trigger; cleared when the skill is edited
/// (which also bumps `version`).
pub const NEEDS_REVISION_TAG: &str = "needs-revision";

/// Tag marking an auto-drafted skill distilled from repeated successes.
/// Drafts always enter the review queue — distillation proposes, humans
/// dispose.
pub const SKILL_DRAFT_TAG: &str = "skill-draft";

/// Number of same-type successes that trigger a skill draft proposal.
pub const SKILL_DRAFT_THRESHOLD: usize = 3;

/// Minimum number of recorded executions before a skill's success rate is
/// shown. Below this the sample is too small to be meaningful — displaying
/// "100% (1 run)" would mislead agents into over-trusting an unproven skill.
pub const SKILL_RATE_MIN_SAMPLES: usize = 3;

/// Aggregated execution statistics for one skill memory, driving the
/// success-rate display in skill injection and the Dashboard.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SkillStats {
    pub skill_memory_id: String,
    /// How many sessions this skill was injected into.
    pub injected_count: u32,
    /// Attributed task successes (record_outcome with this skill_id).
    pub success_count: u32,
    /// Attributed task failures.
    pub failure_count: u32,
}

/// One directed relation between memories (semantic graph edge, stored as a
/// lightweight triple — no graph database). `subject_id` is always a memory;
/// the object is either another memory (`object_id`) or free text
/// (`object_text`), exactly one of the two. `source_memory_id` records the
/// episode/extraction the relation was distilled from (provenance).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryRelation {
    /// Database id; `None` before the row is inserted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relation_id: Option<i64>,
    pub subject_id: String,
    /// uses | belongs_to | depends_on | decided | located_in | ...
    pub predicate: String,
    pub object_id: Option<String>,
    pub object_text: Option<String>,
    pub confidence: f64,
    pub source_memory_id: Option<String>,
    pub created_at: DateTime<Utc>,
}

impl SkillStats {
    pub fn executions(&self) -> u32 {
        self.success_count + self.failure_count
    }

    /// Success rate in [0,1], or `None` when the sample is below
    /// [`SKILL_RATE_MIN_SAMPLES`] — callers must not display a rate then.
    pub fn success_rate(&self) -> Option<f64> {
        let total = self.executions();
        if (total as usize) < SKILL_RATE_MIN_SAMPLES {
            return None;
        }
        Some(self.success_count as f64 / total as f64)
    }
}

fn default_skill_version() -> u32 {
    1
}

impl Default for SkillMeta {
    fn default() -> Self {
        Self {
            trigger: None,
            steps: Vec::new(),
            verification: None,
            version: 1,
        }
    }
}

/// Why a memory candidate was NOT injected. Silent drops are the hardest
/// injection problem to debug ("I saved it, why didn't the agent get it?"),
/// so every stage that removes a candidate must name a reason — a new drop
/// stage that forgets one fails to compile against this closed enum.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InjectSkipReason {
    /// Penalized by the agent's exclude_types rules until its score fell
    /// below the floor.
    TypeExcluded,
    /// Penalized by intent mismatch until its score fell below the floor.
    IntentFiltered,
    /// Score below the injection floor (and no exclusion penalty applies).
    BelowScoreFloor,
    /// Cut by the token budget.
    TokenBudgetExceeded,
    /// Cut by the max-memories cap after the budget trim.
    MaxMemoriesExceeded,
    /// Cut by the per-session lesson quota — a long failure history must not
    /// crowd out the working context (MUST lessons are exempt).
    LessonQuotaExceeded,
    /// Cut by the per-session skill quota — at most a couple of procedures
    /// per session, so steps don't drown the working context.
    SkillQuotaExceeded,
    /// Held back by the review gate (`MEMVAULT_INJECT_REQUIRE_REVIEW`,
    /// default on): an AI-extracted memory that has not been human-reviewed
    /// is not injected into a session at all. Applied at SELECTION time so
    /// the body, the layered overflow channel, and compliance tracking all
    /// agree it was never injected.
    UnreviewedGated,
    /// Legacy MUST-only gate (`MEMVAULT_INJECT_REQUIRE_REVIEW_FOR_MUST`):
    /// an unreviewed MUST candidate is not injected at all until a human
    /// reviews it. Kept for deployments that explicitly opt into the older,
    /// narrower switch while the broad gate is disabled.
    UnreviewedMustGated,
    /// The memory sits on the archive layer (L0), which no automatic
    /// exposure path serves since 0.6.8 — priority and review state are
    /// orthogonal (see `router::is_archived`). It is not injectable at all,
    /// but it is still recorded here: "not a candidate" must not mean
    /// "invisible", or a reviewed preference demoted to L0 vanishes from
    /// sessions with no trace anywhere — the exact failure the
    /// `SessionInjection` doc comment exists to prevent.
    ArchivedLayer,
    /// The environment observation is not approved, current, and in scope.
    EnvironmentNotApplicable,
    /// The memory's valid-time window had already closed when it was
    /// considered for injection. Recorded for back-link paths (for example an
    /// episode pointing at a lesson) that fetch by id instead of going through
    /// the search SQL, whose expiry predicate would have excluded it.
    Expired,
}

impl std::fmt::Display for InjectSkipReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = match self {
            InjectSkipReason::TypeExcluded => "type-excluded",
            InjectSkipReason::IntentFiltered => "intent-filtered",
            InjectSkipReason::BelowScoreFloor => "below-score-floor",
            InjectSkipReason::TokenBudgetExceeded => "token-budget-exceeded",
            InjectSkipReason::MaxMemoriesExceeded => "max-memories-exceeded",
            InjectSkipReason::LessonQuotaExceeded => "lesson-quota-exceeded",
            InjectSkipReason::SkillQuotaExceeded => "skill-quota-exceeded",
            InjectSkipReason::UnreviewedGated => "unreviewed-gated",
            InjectSkipReason::UnreviewedMustGated => "unreviewed-must-gated",
            InjectSkipReason::ArchivedLayer => "archived-layer",
            InjectSkipReason::EnvironmentNotApplicable => "environment-not-applicable",
            InjectSkipReason::Expired => "expired",
        };
        write!(f, "{s}")
    }
}

/// One dropped candidate plus the reason it was dropped.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkippedMemory {
    pub id: String,
    pub reason: InjectSkipReason,
}

/// A pair of currently-injected memories with an active `contradicts`
/// relation between them. Surfaced so the agent flags the conflict and lets
/// the human decide instead of silently picking a winner — decay already
/// forgets contradicted memories faster over time, but that's slow and
/// invisible; this is the same-session, visible counterpart.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConflictNotice {
    pub memory_id: String,
    pub conflicting_with: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionStartOutput {
    pub injected: Vec<SearchResult>,
    pub overflow_count: usize,
    pub overflow_summaries: Vec<String>,
    /// Candidates dropped on the way (with reasons). Empty in the common case
    /// where nothing was filtered; serde-default keeps older payloads valid.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<SkippedMemory>,
    /// Contradicting pairs found among `injected` (see [`ConflictNotice`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conflicts: Vec<ConflictNotice>,
    /// Memories that were injected in **shortened form** to fit the token budget
    /// (`router::format::DegradedMemory`). Distinct from `skipped` and not folded
    /// into it: a degraded memory *was* delivered, a skipped one was not, and
    /// "why did the agent get a truncated rule" needs a different answer from
    /// "why didn't the agent get this rule". Empty in the common case where
    /// everything fit at full length.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub degraded: Vec<crate::router::format::DegradedMemory>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentRegistryConfig {
    pub agents: Vec<AgentProfile>,
}

impl AgentRegistryConfig {
    /// Hash all api_key values in the agent profiles for secure in-memory storage.
    /// Call this after deserializing from YAML to avoid keeping plaintext keys.
    pub fn hash_api_keys_in_place(&mut self) {
        for agent in &mut self.agents {
            if let Some(ref key) = agent.api_key.take()
                && !key.is_empty()
            {
                // Store the hex-encoded SHA-256 hash instead of the raw key
                agent.api_key = Some(hash_key(key));
            }
        }
    }
}

/// Canonical form of a `project:*` namespace.
///
/// Project namespaces are the only kind derived from caller-supplied project
/// identifiers (directory names, CLI `--namespace` flags, session context):
/// the same project can surface as `MemVault`, `memvault/` or `memvault`
/// depending on the caller, and storing each spelling as a distinct
/// namespace silently orphans memories from retrieval (exact-match filters,
/// dedup, injection). Normalize the project id to lowercase with surrounding
/// whitespace and trailing slashes stripped, so every write and every read
/// agrees on one spelling. Every other namespace kind (`global`,
/// `archived:*`, …) is returned unchanged.
/// The two namespace spellings a `scope_project` filter admits for a project:
/// the canonical `project:<name>` form and the bare lowercase `<name>` form
/// (older saves and outcome rows use the bare spelling). Shared by the SQL
/// predicate (`append_filter_clauses`) and the Rust predicate
/// (`memory_matches_filters`) so the two cannot drift.
pub fn project_scope_namespaces(project: &str) -> (String, String) {
    let bare = project
        .strip_prefix("project:")
        .unwrap_or(project)
        .trim()
        .to_lowercase();
    let prefixed = canonical_project_namespace(&format!("project:{bare}")).into_owned();
    (prefixed, bare)
}

pub fn canonical_project_namespace(ns: &str) -> std::borrow::Cow<'_, str> {
    let Some(rest) = ns.strip_prefix("project:") else {
        return std::borrow::Cow::Borrowed(ns);
    };
    let mut canonical = rest.trim().to_lowercase();
    while canonical.ends_with('/') {
        canonical.pop();
    }
    let expected = format!("project:{canonical}");
    if expected == ns {
        std::borrow::Cow::Borrowed(ns)
    } else {
        std::borrow::Cow::Owned(expected)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Utc};

    #[test]
    fn test_parse_optional_stamp_treats_blank_as_absent() {
        // "Not supplied" is not an error; a typo is. Conflating them would make an
        // empty string either a parse failure or, worse, a silently-ignored
        // filter.
        assert_eq!(parse_optional_stamp(None, "x").unwrap(), None);
        assert_eq!(parse_optional_stamp(Some(""), "x").unwrap(), None);
        assert_eq!(parse_optional_stamp(Some("   "), "x").unwrap(), None);
    }

    #[test]
    fn test_parse_optional_stamp_accepts_offsets_and_z() {
        let want = Utc.with_ymd_and_hms(2026, 8, 1, 0, 0, 0).unwrap();
        for raw in ["2026-08-01T00:00:00Z", "2026-08-01T00:00:00+00:00"] {
            assert_eq!(
                parse_optional_stamp(Some(raw), "x").unwrap(),
                Some(want),
                "{raw}"
            );
        }
        // A non-UTC offset must normalise to UTC, not be compared as text.
        assert_eq!(
            parse_optional_stamp(Some("2026-08-01T08:00:00+08:00"), "x").unwrap(),
            Some(want)
        );
    }

    #[test]
    fn test_parse_optional_stamp_errors_name_the_field() {
        // The field name is what makes the error actionable across three surfaces
        // that each accept several timestamps.
        let err = parse_optional_stamp(Some("last tuesday"), "occurred_from").unwrap_err();
        assert!(err.contains("occurred_from"), "{err}");
        assert!(err.contains("RFC3339"), "{err}");
        assert!(
            !err.contains("as_of"),
            "the error must not blame a different field: {err}"
        );
    }

    #[test]
    fn test_check_occurred_window_rejects_an_inverted_range() {
        let early = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
        let late = Utc.with_ymd_and_hms(2026, 6, 1, 0, 0, 0).unwrap();

        assert!(check_occurred_window(None, None).is_ok());
        assert!(check_occurred_window(Some(early), None).is_ok());
        assert!(check_occurred_window(None, Some(late)).is_ok());
        assert!(check_occurred_window(Some(early), Some(late)).is_ok());
        // Equal bounds are a legitimate degenerate window, not an error.
        assert!(check_occurred_window(Some(early), Some(early)).is_ok());
        // An inverted window matches nothing, so an empty result would be
        // *correct* and completely unhelpful — the caller would go looking for a
        // data problem instead of their own typo.
        assert!(check_occurred_window(Some(late), Some(early)).is_err());
    }

    #[test]
    fn test_memory_new_defaults() {
        let agent = SourceAgent {
            id: "test".to_string(),
            agent_type: "general".to_string(),
            session_id: None,
        };
        let mem = Memory::new(
            MemoryType::Fact,
            "test content".to_string(),
            Priority::Reference,
            agent,
        );

        assert!(mem.id.starts_with("mem_"));
        assert_eq!(mem.memory_type, MemoryType::Fact);
        assert_eq!(mem.content, "test content");
        assert_eq!(mem.priority, Priority::Reference);
        assert_eq!(mem.namespace, "global");
        assert_eq!(mem.confidence, 0.8);
        assert!(mem.tags.is_empty());
        assert!(mem.instruction.is_none());
        assert!(mem.ai_generated);
        assert!(!mem.human_reviewed);
        assert_eq!(mem.decay_score, 1.0);
        assert_eq!(mem.access_count, 0);
        assert!(mem.last_read_at.is_none());
    }

    #[test]
    fn test_memory_new_must_priority() {
        let agent = SourceAgent {
            id: "claude".to_string(),
            agent_type: "assistant".to_string(),
            session_id: Some("sess_1".to_string()),
        };
        let mem = Memory::new(
            MemoryType::Preference,
            "must rule".to_string(),
            Priority::Must,
            agent,
        );

        assert_eq!(mem.priority, Priority::Must);
    }

    #[test]
    fn test_memory_new_timestamps() {
        let agent = SourceAgent {
            id: "test".to_string(),
            agent_type: "tester".to_string(),
            session_id: None,
        };
        let before = Utc::now();
        let mem = Memory::new(
            MemoryType::Episode,
            "event".to_string(),
            Priority::Background,
            agent,
        );
        let after = Utc::now();

        assert!(mem.created_at >= before);
        assert!(mem.created_at <= after);
        assert_eq!(mem.created_at, mem.updated_at);
    }

    #[test]
    fn test_search_query_new() {
        let q = SearchQuery::new("find me".to_string());

        assert_eq!(q.query, "find me");
        assert_eq!(q.top_k, 10);
        assert!(q.type_filter.is_none());
        assert!(q.priority_filter.is_none());
        assert!(q.namespace.is_none());
        assert!(q.token_budget.is_none());
    }

    #[test]
    fn test_search_query_custom() {
        let q = SearchQuery {
            query: "search".to_string(),
            type_filter: Some(MemoryType::Preference),
            priority_filter: Some(Priority::Must),
            namespace: Some("project-alpha".to_string()),
            top_k: 5,
            token_budget: Some(500),
            expand_relations: true,
            as_of: None,
            occurred_from: None,
            occurred_to: None,
            scope_project: None,
        };

        assert_eq!(q.query, "search");
        assert_eq!(q.top_k, 5);
        assert!(q.expand_relations);
    }

    #[test]
    fn test_inject_rules_default() {
        let rules = InjectRules::default();

        assert_eq!(rules.max_memories, 8);
        assert_eq!(rules.token_budget, 1500);
        assert_eq!(
            rules.priority_order,
            vec![Priority::Must, Priority::Reference]
        );
        assert_eq!(rules.namespace_filter, vec!["global".to_string()]);
        assert!(rules.exclude_types.is_empty());
    }

    #[test]
    fn test_skill_stats_rate_threshold() {
        let mut stats = SkillStats {
            skill_memory_id: "mem_s".into(),
            injected_count: 5,
            success_count: 2,
            failure_count: 0,
        };
        assert_eq!(stats.executions(), 2);
        assert!(stats.success_rate().is_none(), "2 samples < minimum");

        stats.failure_count = 1; // 3 samples total
        let rate = stats.success_rate().expect("3 samples shows a rate");
        assert!((rate - 2.0 / 3.0).abs() < 1e-9);

        let empty = SkillStats::default();
        assert!(empty.success_rate().is_none());
    }

    #[test]
    fn test_memory_type_serde() {
        let cases = vec![
            (MemoryType::Preference, "\"preference\""),
            (MemoryType::Fact, "\"fact\""),
            (MemoryType::Episode, "\"episode\""),
            (MemoryType::Entity, "\"entity\""),
            (MemoryType::Skill, "\"skill\""),
        ];

        for (variant, expected) in cases {
            let json = serde_json::to_string(&variant).unwrap();
            assert_eq!(
                json, expected,
                "MemoryType::{:?} serializes to {}",
                variant, expected
            );
            let deserialized: MemoryType = serde_json::from_str(expected).unwrap();
            assert_eq!(deserialized, variant);
        }
    }

    #[test]
    fn test_priority_serde() {
        let cases = vec![
            (Priority::Must, "\"MUST\""),
            (Priority::Reference, "\"REFERENCE\""),
            (Priority::Background, "\"BACKGROUND\""),
        ];

        for (variant, expected) in cases {
            let json = serde_json::to_string(&variant).unwrap();
            assert_eq!(
                json, expected,
                "Priority::{:?} serializes to {}",
                variant, expected
            );
            let deserialized: Priority = serde_json::from_str(expected).unwrap();
            assert_eq!(deserialized, variant);
        }
    }

    #[test]
    fn test_memory_roundtrip_serde() {
        let agent = SourceAgent {
            id: "serde-test".to_string(),
            agent_type: "tester".to_string(),
            session_id: Some("sess_s".to_string()),
        };
        let mem = Memory::new(
            MemoryType::Skill,
            "test the JSON roundtrip".to_string(),
            Priority::Background,
            agent,
        );

        let json = serde_json::to_string(&mem).unwrap();
        let deserialized: Memory = serde_json::from_str(&json).unwrap();

        assert_eq!(deserialized.id, mem.id);
        assert_eq!(deserialized.memory_type, mem.memory_type);
        assert_eq!(deserialized.content, mem.content);
        assert_eq!(deserialized.priority, mem.priority);
        assert_eq!(deserialized.namespace, mem.namespace);
    }

    #[test]
    fn test_memory_serde_occurred_at_skip_when_none() {
        let agent = SourceAgent {
            id: "serde-test".to_string(),
            agent_type: "tester".to_string(),
            session_id: None,
        };
        let mem = Memory::new(
            MemoryType::Fact,
            "no event time".to_string(),
            Priority::Reference,
            agent,
        );

        let json = serde_json::to_string(&mem).unwrap();
        assert!(
            !json.contains("occurred_at"),
            "None occurred_at must be skipped by skip_serializing_if, got: {json}"
        );
    }

    #[test]
    fn test_memory_serde_occurred_at_roundtrip_when_some() {
        let agent = SourceAgent {
            id: "serde-test".to_string(),
            agent_type: "tester".to_string(),
            session_id: None,
        };
        let mut mem = Memory::new(
            MemoryType::Fact,
            "event happened".to_string(),
            Priority::Reference,
            agent,
        );
        let occurred = Utc.with_ymd_and_hms(2023, 5, 7, 13, 56, 0).unwrap();
        mem.occurred_at = Some(occurred);

        let json = serde_json::to_string(&mem).unwrap();
        assert!(json.contains("occurred_at"));
        let deserialized: Memory = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.occurred_at, Some(occurred));
    }

    #[test]
    fn test_memory_deserialize_without_occurred_at_field_defaults_none() {
        // serde(default) keeps old JSON payloads (pre-occurred_at exports,
        // io::import_json fixtures) deserializable.
        let agent = SourceAgent {
            id: "serde-test".to_string(),
            agent_type: "tester".to_string(),
            session_id: None,
        };
        let mut mem = Memory::new(
            MemoryType::Fact,
            "legacy payload".to_string(),
            Priority::Reference,
            agent,
        );
        mem.occurred_at = None;
        let json = serde_json::to_string(&mem).unwrap();
        assert!(!json.contains("occurred_at"), "fixture must be field-free");

        let deserialized: Memory = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.occurred_at, None);
    }

    #[test]
    fn test_memory_serde_archived_at_skip_when_none() {
        let agent = SourceAgent {
            id: "serde-test".to_string(),
            agent_type: "tester".to_string(),
            session_id: None,
        };
        let mem = Memory::new(
            MemoryType::Fact,
            "never archived".to_string(),
            Priority::Reference,
            agent,
        );

        let json = serde_json::to_string(&mem).unwrap();
        assert!(
            !json.contains("archived_at"),
            "None archived_at must be skipped by skip_serializing_if, got: {json}"
        );
        let deserialized: Memory = serde_json::from_str(&json).unwrap();
        assert!(deserialized.archived_at.is_none());
    }

    #[test]
    fn test_memory_serde_archived_at_roundtrip_when_some() {
        let agent = SourceAgent {
            id: "serde-test".to_string(),
            agent_type: "tester".to_string(),
            session_id: None,
        };
        let mut mem = Memory::new(
            MemoryType::Fact,
            "archived at some point".to_string(),
            Priority::Reference,
            agent,
        );
        let archived = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
        mem.archived_at = Some(archived);

        let json = serde_json::to_string(&mem).unwrap();
        assert!(json.contains("archived_at"));
        let deserialized: Memory = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.archived_at, Some(archived));
    }

    #[test]
    fn test_forget_scope_parse_and_display() {
        assert_eq!(ForgetScope::parse("manual"), Some(ForgetScope::Manual));
        assert_eq!(ForgetScope::parse("BULK"), Some(ForgetScope::Bulk));
        assert_eq!(ForgetScope::parse("auto"), Some(ForgetScope::Auto));
        assert_eq!(ForgetScope::parse("nope"), None);

        assert_eq!(ForgetScope::Manual.as_str(), "manual");
        assert_eq!(ForgetScope::Bulk.as_str(), "bulk");
        assert_eq!(ForgetScope::Auto.as_str(), "auto");
    }

    #[test]
    fn test_forgotten_log_entry_serde_roundtrip() {
        let entry = ForgottenLogEntry {
            log_id: Some(1),
            memory_id: "mem_1".into(),
            content_hash: "deadbeef".into(),
            namespace: "archived:global".into(),
            priority: Priority::Reference,
            visibility: Visibility::Scoped,
            scope: ForgetScope::Auto,
            reason: Some("auto-forget: archived retention exceeded".into()),
            requested_by: "system:auto-forget".into(),
            must_override: false,
            erased_at: Utc::now(),
        };
        let json = serde_json::to_string(&entry).unwrap();
        assert!(
            !json.contains("mem_1\",\"memory_id") && json.contains("deadbeef"),
            "audit entry must carry the hash, not be re-derivable content"
        );
        let back: ForgottenLogEntry = serde_json::from_str(&json).unwrap();
        assert_eq!(back.memory_id, entry.memory_id);
        assert_eq!(back.content_hash, "deadbeef");
        assert_eq!(back.scope, ForgetScope::Auto);
    }

    #[test]
    fn test_source_agent_serde() {
        let agent = SourceAgent {
            id: "agent-x".to_string(),
            agent_type: "writer".to_string(),
            session_id: Some("abc".to_string()),
        };

        let json = serde_json::to_string(&agent).unwrap();
        let deserialized: SourceAgent = serde_json::from_str(&json).unwrap();

        assert_eq!(deserialized.id, "agent-x");
        assert_eq!(deserialized.agent_type, "writer");
        assert_eq!(deserialized.session_id, Some("abc".to_string()));
    }

    #[test]
    fn test_search_result_holds_data() {
        let agent = SourceAgent {
            id: "test".to_string(),
            agent_type: "tester".to_string(),
            session_id: None,
        };
        let mem = Memory::new(
            MemoryType::Fact,
            "searchable memory".to_string(),
            Priority::Reference,
            agent,
        );
        let result = SearchResult {
            memory: mem.clone(),
            score: 0.85,
            hit_sources: Vec::new(),
            as_of_source: None,
        };

        assert_eq!(result.memory.id, mem.id);
        assert_eq!(result.score, 0.85);
    }

    #[test]
    fn test_skill_meta_serde_roundtrip() {
        let meta = SkillMeta {
            trigger: Some("database timeout".to_string()),
            steps: vec!["check network".to_string(), "check pool".to_string()],
            verification: Some("connection < 100ms".to_string()),
            version: 2,
        };
        let json = serde_json::to_string(&meta).unwrap();
        let deserialized: SkillMeta = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.trigger, Some("database timeout".to_string()));
        assert_eq!(deserialized.steps.len(), 2);
        assert_eq!(deserialized.version, 2);
    }

    #[test]
    fn test_memory_with_skill_meta_roundtrip() {
        let agent = SourceAgent {
            id: "test".to_string(),
            agent_type: "general".to_string(),
            session_id: None,
        };
        let mut mem = Memory::new(
            MemoryType::Skill,
            "deploy process".to_string(),
            Priority::Must,
            agent,
        );
        mem.skill_meta = Some(SkillMeta {
            trigger: Some("deploy".to_string()),
            steps: vec!["build".to_string(), "test".to_string(), "push".to_string()],
            verification: Some("health check passes".to_string()),
            version: 1,
        });

        let json = serde_json::to_string(&mem).unwrap();
        let deserialized: Memory = serde_json::from_str(&json).unwrap();
        assert!(deserialized.skill_meta.is_some());
        let sm = deserialized.skill_meta.unwrap();
        assert_eq!(sm.steps.len(), 3);
        assert_eq!(sm.trigger, Some("deploy".to_string()));
    }

    #[test]
    fn test_memory_without_skill_meta_compat() {
        let agent = SourceAgent {
            id: "test".to_string(),
            agent_type: "general".to_string(),
            session_id: None,
        };
        let mem = Memory::new(
            MemoryType::Fact,
            "plain fact".to_string(),
            Priority::Reference,
            agent,
        );
        let json = serde_json::to_string(&mem).unwrap();
        assert!(!json.contains("skill_meta"));
        let deserialized: Memory = serde_json::from_str(&json).unwrap();
        assert!(deserialized.skill_meta.is_none());
    }

    #[test]
    fn test_outcome_status_parse_and_display() {
        assert_eq!(
            OutcomeStatus::parse("success"),
            Some(OutcomeStatus::Success)
        );
        assert_eq!(
            OutcomeStatus::parse("FAILURE"),
            Some(OutcomeStatus::Failure)
        );
        assert_eq!(OutcomeStatus::parse("failed"), Some(OutcomeStatus::Failure));
        assert_eq!(
            OutcomeStatus::parse("partial"),
            Some(OutcomeStatus::Partial)
        );
        assert_eq!(OutcomeStatus::parse("unknown"), None);

        assert_eq!(OutcomeStatus::Success.as_str(), "success");
        assert_eq!(OutcomeStatus::Failure.as_str(), "failure");
        assert_eq!(OutcomeStatus::Partial.as_str(), "partial");
    }

    #[test]
    fn test_episode_record_serde_roundtrip() {
        let rec = EpisodeRecord {
            outcome_provenance: None,
            memory_id: "mem_1".into(),
            task: "deploy the service".into(),
            task_type: Some("deploy".into()),
            status: OutcomeStatus::Failure,
            cause: Some("wrong flag".into()),
            lesson: Some("check flags before running".into()),
            lesson_memory_id: Some("mem_lesson".into()),
            occurred_at: chrono::Utc::now(),
        };
        let json = serde_json::to_string(&rec).unwrap();
        let back: EpisodeRecord = serde_json::from_str(&json).unwrap();
        assert_eq!(back.memory_id, rec.memory_id);
        assert_eq!(back.status, OutcomeStatus::Failure);
        assert_eq!(back.task_type.as_deref(), Some("deploy"));
        assert_eq!(back.lesson_memory_id.as_deref(), Some("mem_lesson"));
        assert!(back.outcome_provenance.is_none());
        assert!(!json.contains("outcome_provenance"));
        let mut value: serde_json::Value = serde_json::from_str(&json).unwrap();
        value["outcome_provenance"] = serde_json::json!({"selector_version":"active-request-v1"});
        let partial: EpisodeRecord = serde_json::from_value(value).unwrap();
        let metadata = partial.outcome_provenance.unwrap();
        assert_eq!(metadata.selector_version, "active-request-v1");
        assert!(metadata.source_trace_ids.is_empty());
        assert!(metadata.task_seq_group.is_empty());
    }

    #[test]
    fn test_episode_filter_defaults() {
        let f = EpisodeFilter::default();
        assert!(f.task_type.is_none());
        assert!(f.status.is_none());
        assert!(f.namespace.is_none());
        assert_eq!(f.limit, 50);
    }

    #[test]
    fn test_memory_without_superseded_by_compat() {
        let agent = SourceAgent {
            id: "test".to_string(),
            agent_type: "general".to_string(),
            session_id: None,
        };
        let mem = Memory::new(
            MemoryType::Fact,
            "plain fact".to_string(),
            Priority::Reference,
            agent,
        );
        let json = serde_json::to_string(&mem).unwrap();
        assert!(
            !json.contains("superseded_by"),
            "unset superseded_by must not appear in serialized output"
        );
        let deserialized: Memory = serde_json::from_str(&json).unwrap();
        assert!(deserialized.superseded_by.is_none());
    }

    #[test]
    fn test_hash_api_keys_in_place_hashes_present_keys() {
        let mut config = AgentRegistryConfig {
            agents: vec![
                AgentProfile {
                    id: "with-key".into(),
                    agent_type: "general".into(),
                    description: String::new(),
                    inject_rules: InjectRules::default(),
                    api_key: Some("the-secret".into()),
                    inject_channel: None,
                },
                AgentProfile {
                    id: "no-key".into(),
                    agent_type: "general".into(),
                    description: String::new(),
                    inject_rules: InjectRules::default(),
                    api_key: None,
                    inject_channel: None,
                },
                AgentProfile {
                    id: "empty-key".into(),
                    agent_type: "general".into(),
                    description: String::new(),
                    inject_rules: InjectRules::default(),
                    api_key: Some("".into()),
                    inject_channel: None,
                },
            ],
        };

        config.hash_api_keys_in_place();

        let with_key = config.agents.iter().find(|a| a.id == "with-key").unwrap();
        let hashed = with_key
            .api_key
            .as_ref()
            .expect("present key must be retained as a hash");
        assert_ne!(hashed, "the-secret", "plaintext key must never be stored");
        assert!(!hashed.is_empty());

        assert!(
            config
                .agents
                .iter()
                .find(|a| a.id == "no-key")
                .unwrap()
                .api_key
                .is_none(),
            "missing key stays None"
        );
        assert!(
            config
                .agents
                .iter()
                .find(|a| a.id == "empty-key")
                .unwrap()
                .api_key
                .is_none(),
            "empty key must be dropped"
        );
    }
    #[test]
    fn canonical_project_namespace_lowercases_and_strips_slashes() {
        assert_eq!(
            crate::models::canonical_project_namespace("project:MemVault/"),
            "project:memvault"
        );
        assert_eq!(
            crate::models::canonical_project_namespace("project:MemVault"),
            "project:memvault"
        );
        assert_eq!(
            crate::models::canonical_project_namespace("project:  my-app  "),
            "project:my-app"
        );
    }

    #[test]
    fn canonical_project_namespace_leaves_other_kinds_untouched() {
        assert_eq!(
            crate::models::canonical_project_namespace("global"),
            "global"
        );
        assert_eq!(
            crate::models::canonical_project_namespace("archived:OldProject/"),
            "archived:OldProject/"
        );
        assert_eq!(crate::models::canonical_project_namespace(""), "");
    }
}
