use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;

use axum::Router;
use axum::extract::{Json, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use serde::{Deserialize, Deserializer, Serialize};
use tower_http::cors::CorsLayer;
use tower_http::services::{ServeDir, ServeFile};
use tracing::{info, warn};

use memvault_core::agent_adapt::{self, InjectFormat};
use memvault_core::agent_import::AgentMemorySource;
use memvault_core::compliance::ComplianceStore;
use memvault_core::decay::{DecayConfig, DecayManager};
use memvault_core::dedup::Deduplicator;
use memvault_core::doctor::Doctor;
use memvault_core::embedding::{EMBED_WRITE_WAIT, LazyEmbedder};
use memvault_core::error::MemVaultError;
use memvault_core::extractor::Extractor;
use memvault_core::forget::{ForgetConfig, ForgetCriteria, ForgetManager, ForgetOptions};
use memvault_core::models::*;
use memvault_core::promote::{PromoteConfig, Promoter};
use memvault_core::rerank::{MultiSignalReranker, RerankConfig};
use memvault_core::router::MemoryRouter;
use memvault_core::storage::MemoryStore;
use memvault_core::storage::sqlite::SqliteStore;
use metrics_exporter_prometheus::PrometheusHandle;
use uuid::Uuid;

use crate::write_service::{
    FactAssertionInput, FactWriteInput, WriteActor, WriteService, apply_timestamps,
    extraction_assertions, extraction_memories,
};

#[derive(Clone)]
struct AppState {
    store: Arc<dyn MemoryStore>,
    /// `Some` only when the sqlite backend is active — `create_backup`
    /// needs the concrete type for `backup_to`, which has no markdown-
    /// backend equivalent (see `memvault_core::storage::backend`).
    sqlite_store: Option<Arc<SqliteStore>>,
    router: Arc<MemoryRouter>,
    compliance: Option<Arc<ComplianceStore>>,
    metrics_handle: PrometheusHandle,
    /// Embedding provider holder, resolved lazily: first launch downloads
    /// the native model in the background (see `LazyEmbedder`), so check
    /// `ready()`/`try_get()` per request rather than at construction. When
    /// present, saves embed (int8) and `semantic`/`hybrid` search modes
    /// become available.
    embedder: LazyEmbedder,
    /// Same reranker MCP's `search_memory` already applies after merge —
    /// REST used to return raw merge order, giving REST/MCP callers
    /// different rankings for identical queries.
    reranker: MultiSignalReranker,
    /// Dedup guard for [`MemoryRouter::spawn_embedding_backfill`], shared by
    /// the bulk-write endpoints (imports) so they can re-kick the same
    /// backfill the server runs at startup — without a restart, imported
    /// memories would stay vectorless and invisible to semantic search.
    backfill_guard: Arc<std::sync::atomic::AtomicBool>,
    /// Contextual (LLM-based) extractor holder, used by `POST /api/extract`
    /// mode="llm" and to reflect failed task outcomes into lessons
    /// (`POST /api/outcome`). Lazily probed from the environment on first
    /// use and re-probed after failures (see `LazyLlmExtractor`) — a boot-
    /// time Ollama hiccup no longer disables llm extraction permanently.
    llm_extractor: memvault_core::llm_extractor::LazyLlmExtractor,
}

impl AppState {
    fn write_service(&self) -> WriteService {
        WriteService::new(
            self.store.clone(),
            self.embedder.clone(),
            self.backfill_guard.clone(),
        )
    }
}

// --- Request/Response types ---

#[derive(Deserialize)]
struct SaveRequest {
    content: String,
    #[serde(default = "default_ref")]
    priority: String,
    #[serde(default = "default_fact")]
    r#type: String,
    #[serde(default = "default_global")]
    namespace: String,
    instruction: Option<String>,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default = "default_unknown")]
    agent_id: String,
    #[serde(default = "default_general")]
    agent_type: String,
    /// API key for agent authentication (required if agent has a registered key)
    api_key: Option<String>,
    /// Override the review flag for a direct human save (Web Dashboard etc.).
    /// Absent → keep `Memory::new` default (`human_reviewed=false`).
    #[serde(default)]
    human_reviewed: Option<bool>,
    /// Override the AI-generated flag. Absent → keep default (`ai_generated=true`).
    #[serde(default)]
    ai_generated: Option<bool>,
    /// Skill fields (type=skill): trigger pattern, execution steps, verification.
    skill_trigger: Option<String>,
    #[serde(default)]
    skill_steps: Vec<String>,
    skill_verification: Option<String>,
    /// Sharing scope: "scoped" (default) or "shared" (team pool).
    visibility: Option<String>,
    /// Valid-time bound (RFC3339): when this fact stops being true, e.g.
    /// `2026-12-31T00:00:00Z`. Once past, the memory leaves retrieval and
    /// injection but stays inspectable and restorable — expiry retires a fact,
    /// only `forget` erases one. Omit for anything not time-bounded.
    #[serde(default)]
    expires_at: Option<String>,
    /// Event-time (RFC3339): when the fact actually happened, as opposed to when
    /// MemVault ingested it. Previously only settable through the *extraction*
    /// endpoints, which meant a dated transcript ingested by direct save lost its
    /// dates. Invalid input is an error, never a silent drop.
    #[serde(default)]
    occurred_at: Option<String>,
    /// Force insert, skipping delta-write dedup/merge
    /// (docs/DESIGN.md §9.1.1).
    #[serde(default)]
    force_insert: bool,
    /// Optional explicit fact identity/value/source metadata (never inferred).
    fact_assertion: Option<FactAssertionInput>,
    /// preserve (default) or verified-producer atomic resolve; force takes precedence.
    #[serde(default)]
    fact_write: FactWriteInput,
}

#[derive(Deserialize)]
struct SupersedeRequest {
    replacement_id: String,
}

#[derive(Deserialize)]
struct OutcomeRequest {
    task: String,
    /// success | failure | partial
    status: String,
    cause: Option<String>,
    task_type: Option<String>,
    /// Skill memory followed during the task — attributes the outcome to the
    /// skill's success/failure statistics.
    skill_id: Option<String>,
    #[serde(default = "default_global")]
    namespace: String,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default = "default_unknown")]
    agent_id: String,
    #[serde(default = "default_general")]
    agent_type: String,
    session_id: Option<String>,
    api_key: Option<String>,
}

fn default_ref() -> String {
    "REFERENCE".into()
}
fn default_fact() -> String {
    "fact".into()
}
fn default_global() -> String {
    "global".into()
}
fn default_unknown() -> String {
    "unknown".into()
}
fn default_general() -> String {
    "general-assistant".into()
}

#[derive(Deserialize)]
struct SearchRequest {
    query: String,
    /// Search mode: "keyword" (default), "semantic", or "hybrid"
    #[serde(default = "default_keyword")]
    mode: String,
    #[serde(default = "default_10")]
    top_k: usize,
    namespace: Option<String>,
    /// Who is making the request — authenticated below via `api_key` and the
    /// agent registry, then used for access control and audit.
    ///
    /// **Not a filter, and there is no equivalent filter.** §13.3 is explicit
    /// that `agent_id` never constrains retrieval: every agent searches the same
    /// shared corpus, and per-agent differentiation happens at injection time
    /// via `inject_rules`, never in the store. `SearchQuery` therefore has no
    /// such field; this one used to be copied into a field nothing read, which
    /// made it look like a filter that had come loose. Scope a search with
    /// `namespace`, not with this.
    agent_id: Option<String>,
    /// API key for agent authentication (required if agent has a registered key)
    api_key: Option<String>,
    /// Attach each result's one-hop relation neighborhood (C5). Default off.
    #[serde(default)]
    expand_relations: bool,
    /// Drop results whose final (post-rerank) relevance score is below this
    /// threshold. Unset = return the full top_k regardless of score, the
    /// pre-existing behavior. Lets callers distinguish "no confident match"
    /// (empty result) from "weak matches padded to top_k".
    #[serde(default)]
    min_score: Option<f64>,
    /// Point-in-time (valid-time) query, RFC3339. Restricts results to memories
    /// in effect at that instant and returns each reconstructed to the state it
    /// held then. Recall covers the historical index as well as the current one,
    /// so a memory reworded since `as_of` is still found by the words it had;
    /// such hits carry `hist-kw#N` provenance. Keyword path only — see
    /// `SearchQuery::as_of` for the residual vector-path limitation. Each result
    /// carries `as_of_source`.
    #[serde(default)]
    as_of: Option<String>,
    /// Event-time window (RFC3339), inclusive lower bound. A different axis from
    /// `as_of`; memories with no `occurred_at` never match a window (§9.6).
    #[serde(default)]
    occurred_from: Option<String>,
    /// Event-time window, inclusive upper bound.
    #[serde(default)]
    occurred_to: Option<String>,
}

fn default_keyword() -> String {
    "keyword".into()
}

fn default_10() -> usize {
    10
}

#[derive(Deserialize)]
struct SessionRequest {
    agent_id: String,
    #[serde(default)]
    #[allow(dead_code)]
    agent_type: Option<String>,
    context_hint: Option<String>,
    project: Option<String>,
    /// Override injection format: "must_ref", "xml", "system_prompt", "markdown"
    format: Option<String>,
    /// Injection disclosure: "layered" (MCP-compatible progressive disclosure)
    /// or "flat" (full CLI-style text). REST defaults to flat for compatibility.
    disclosure: Option<String>,
    /// API key for agent authentication (required if agent has a registered key)
    api_key: Option<String>,
}

#[derive(Deserialize)]
struct SessionQuery {
    /// "plain" returns the formatted instructions as text/plain instead of the
    /// JSON envelope — for hook scripts that only have curl (plugin P1).
    output: Option<String>,
    /// Query-form identity for the compatibility `GET /api/session` entry
    /// point. POST callers normally keep these in the JSON body.
    agent_id: Option<String>,
    agent_type: Option<String>,
    context_hint: Option<String>,
    project: Option<String>,
    /// Injection format (must_ref/xml/system_prompt/markdown) for GET.
    format: Option<String>,
    /// Injection disclosure (layered/flat) for GET or to override the POST body.
    disclosure: Option<String>,
}

/// Hook-friendly response: plain text body for curl-only consumers that cannot
/// safely unwrap the JSON envelope's embedded string.
fn plain_text_response(body: String) -> axum::response::Response {
    (
        [(
            axum::http::header::CONTENT_TYPE,
            "text/plain; charset=utf-8",
        )],
        body,
    )
        .into_response()
}

#[derive(Deserialize)]
struct ListQuery {
    namespace: Option<String>,
    #[serde(default = "default_100")]
    limit: usize,
    #[serde(default)]
    offset: usize,
}

#[derive(Deserialize)]
struct SyncPageQuery {
    namespace: Option<String>,
    #[serde(default = "default_100")]
    limit: usize,
    cursor: Option<String>,
}

fn default_100() -> usize {
    100
}

#[derive(Serialize)]
struct ApiResponse<T: Serialize> {
    ok: bool,
    data: Option<T>,
    error: Option<String>,
}

impl<T: Serialize> ApiResponse<T> {
    fn success(data: T) -> Json<Self> {
        Json(Self {
            ok: true,
            data: Some(data),
            error: None,
        })
    }
}

fn api_error(msg: impl ToString) -> (StatusCode, Json<ApiResponse<()>>) {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(ApiResponse {
            ok: false,
            data: None,
            error: Some(msg.to_string()),
        }),
    )
}

/// Map a domain error to a meaningful HTTP status: auth failures are 401,
/// not-found is 404, everything else stays 500. Previously every error was
/// flattened to 500, hiding auth failures from clients.
/// Checkpoints/restore/backup are SQLite-specific (see
/// `memvault_core::storage::backend`) — fetch the concrete handle or fail
/// with a clear error instead of silently no-op'ing on the markdown backend.
fn require_sqlite(
    state: &AppState,
) -> Result<&Arc<SqliteStore>, (StatusCode, Json<ApiResponse<()>>)> {
    state.sqlite_store.as_ref().ok_or_else(|| {
        http_error(MemVaultError::InvalidInput(
            "this feature requires the sqlite backend, not the markdown backend".to_string(),
        ))
    })
}

fn http_error(err: MemVaultError) -> (StatusCode, Json<ApiResponse<()>>) {
    let status = match &err {
        MemVaultError::NotFound(_) => StatusCode::NOT_FOUND,
        MemVaultError::Auth(_) => StatusCode::UNAUTHORIZED,
        MemVaultError::InvalidInput(_) => StatusCode::BAD_REQUEST,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    };
    (
        status,
        Json(ApiResponse {
            ok: false,
            data: None,
            error: Some(err.to_string()),
        }),
    )
}

/// Header carrying the agent id for admin-style routes that have no natural
/// agent_id in their body/query (delete, dedup/decay/promote, compliance, ...).
/// Falls back to `DEFAULT_ADMIN_AGENT` so unconfigured deployments keep working.
const ADMIN_AGENT_HEADER: &str = "x-memvault-agent-id";
const API_KEY_HEADER: &str = "x-memvault-api-key";
const DEFAULT_ADMIN_AGENT: &str = "admin";

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|v| v.to_str().ok())
}

/// Authenticate an admin-style request against the agent identified by
/// `X-MemVault-Agent-Id` (default `"admin"`) using `X-MemVault-Api-Key`.
///
/// Delegates to [`MemoryRouter::authenticate_admin`]: a no-op while no agent
/// has a registered key (back-compat default), but once any key is configured
/// the caller must name a *registered, keyed* agent — otherwise a caller could
/// bypass the admin key by sending an unregistered `X-MemVault-Agent-Id`.
fn authenticate_admin(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<(), (StatusCode, Json<ApiResponse<()>>)> {
    let agent_id = header_str(headers, ADMIN_AGENT_HEADER).unwrap_or(DEFAULT_ADMIN_AGENT);
    let api_key = header_str(headers, API_KEY_HEADER);
    state
        .router
        .authenticate_admin(agent_id, api_key)
        .map_err(http_error)?;
    Ok(())
}

/// Resolve agent credentials from headers and/or the request body. Header
/// values win when present; body values keep the legacy contract working —
/// agent endpoints must not silently ignore header credentials while admin
/// endpoints read them from headers (M3).
fn agent_credentials<'a>(
    headers: &'a HeaderMap,
    body_agent_id: Option<&'a str>,
    body_api_key: Option<&'a str>,
) -> (Option<&'a str>, Option<&'a str>) {
    (
        header_str(headers, ADMIN_AGENT_HEADER).or(body_agent_id),
        header_str(headers, API_KEY_HEADER).or(body_api_key),
    )
}

/// Full JSON representation of a memory, shared by every handler that returns
/// memory records (list/search/update) so clients see a consistent shape —
/// list/search previously returned partial, inconsistent field sets.
///
/// Enums go through their serde wire format (`"MUST"`, `"fact"`, `"L1"`) —
/// the same casing MCP tool output and every persisted payload use. They
/// used to be `format!("{:?}")` Debug strings (`"Must"`, `"Fact"`), a
/// REST-only dialect that silently broke exact-comparison consumers (the
/// dashboard's MUST forget gate, v0.6.8 report). Input parsing was and stays
/// case-insensitive ([`parse_priority`] / [`parse_memory_type`]).
pub(crate) fn memory_to_json(m: &Memory) -> serde_json::Value {
    serde_json::json!({
        "id": m.id,
        "content": m.content,
        "instruction": m.instruction,
        "priority": m.priority,
        "type": m.memory_type,
        "tags": m.tags,
        "namespace": m.namespace,
        "layer": m.layer,
        "human_reviewed": m.human_reviewed,
        // Read-only property of the persisted write, never registry-inferred.
        "identity_verified": m.identity_verified,
        "ai_generated": m.ai_generated,
        "confidence": m.confidence,
        "access_count": m.access_count,
        "decay_score": m.decay_score,
        "created_at": m.created_at,
        "updated_at": m.updated_at,
        "occurred_at": m.occurred_at,
        // Both were missing from the REST view: `expires_at` is new (§9.6) and
        // `archived_at` is pre-existing — the field drove the auto-forget
        // retention sweep but was invisible to the Dashboard, so a reviewer
        // could not tell why a memory had been archived or when.
        "expires_at": m.expires_at,
        "archived_at": m.archived_at,
        "source_agent": m.source_agent.id,
        "visibility": m.visibility.as_str(),
        "superseded_by": m.superseded_by,
        // Needed by the review UI, and it is the only field that distinguishes a
        // pending proposal from a near-duplicate draft: same namespace,
        // near-identical content, both unreviewed — but approving a proposal
        // archives its target, which approving a draft does not. That
        // consequence has to be visible before the click, not after.
        //
        // Emitted once. It appeared twice here (each copy carrying its own
        // justification comment, i.e. the same change merged from two branches).
        // serde_json's Map made the second overwrite the first with the same
        // value, so it was harmless at runtime — and it stays undetectable at
        // runtime, because the collapse happens before anything can count it.
        // `test_memory_json_matches_the_wire_contract` pins the key *set*; a
        // doubled literal is a source-level defect that only review catches.
        "proposes_supersede_of": m.proposes_supersede_of,
        "skill_meta": m.skill_meta.as_ref().map(|sm| serde_json::json!({
            "trigger": sm.trigger,
            "steps": sm.steps,
            "verification": sm.verification,
            "version": sm.version,
        })),
        "friction_evidence": m.friction_evidence,
        "fact_assertion": m.fact_assertion,
        // Read-only evidence of server ownership/suspension, not write authority.
        "fact_management": m.fact_management,
    })
}

// --- Handlers ---

async fn health() -> &'static str {
    "ok"
}

async fn metrics_handler(State(state): State<AppState>) -> impl IntoResponse {
    state.metrics_handle.render()
}

async fn save_memory(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<SaveRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<ApiResponse<()>>)> {
    // Capture actual key-authentication proof separately from the optional
    // public identity-recording policy applied by WriteActor.
    let (agent_id, api_key) = agent_credentials(
        &headers,
        Some(req.agent_id.as_str()),
        req.api_key.as_deref(),
    );
    let actual_agent_id = agent_id.unwrap_or(req.agent_id.as_str()).to_string();
    let (_, key_authenticated) = state
        .router
        .authenticate_write_key_checked(&actual_agent_id, api_key)
        .map_err(http_error)?;
    let actor = WriteActor::authenticated(
        &actual_agent_id,
        key_authenticated,
        state.router.identity_recording(),
    );

    let priority = parse_priority(&req.priority)?;
    let memory_type = parse_memory_type(&req.r#type)?;
    let visibility = req
        .visibility
        .as_deref()
        .map(parse_visibility)
        .transpose()?;

    let mut mem = Memory::new(
        memory_type,
        req.content,
        priority,
        SourceAgent {
            id: actual_agent_id,
            agent_type: req.agent_type,
            session_id: None,
        },
    );
    mem.namespace = req.namespace;
    mem.instruction = req.instruction;
    mem.tags = req.tags;
    mem.fact_assertion = req
        .fact_assertion
        .map(TryInto::try_into)
        .transpose()
        .map_err(http_error)?;
    // Allow a direct human save (e.g. Web Dashboard "New Memory") to skip the
    // review queue. Absent fields keep `Memory::new` defaults.
    mem.human_reviewed = req.human_reviewed.unwrap_or(mem.human_reviewed);
    mem.ai_generated = req.ai_generated.unwrap_or(mem.ai_generated);

    // Skill metadata (parity with the MCP save_memory tool): a skill saved
    // without its trigger/steps is inert — trigger matching has nothing to
    // match and injection has no procedure to render.
    if req.skill_trigger.is_some()
        || !req.skill_steps.is_empty()
        || req.skill_verification.is_some()
    {
        mem.skill_meta = Some(memvault_core::models::SkillMeta {
            trigger: req.skill_trigger,
            steps: req.skill_steps,
            verification: req.skill_verification,
            version: 1,
        });
    }
    if let Some(visibility) = visibility {
        mem.visibility = visibility;
    }
    apply_timestamps(
        &mut mem,
        req.occurred_at.as_deref(),
        req.expires_at.as_deref(),
    )
    .map_err(http_error)?;
    let report = state
        .write_service()
        .save(mem, &actor, req.force_insert, req.fact_write.into())
        .await
        .map_err(http_error)?;
    let mut result = report.to_json();
    if let Some(object) = result.as_object_mut() {
        object.remove("status");
        object.insert("action".to_string(), serde_json::json!(report.status()));
    }
    if report.refused() {
        let status = if report.unsupported() {
            StatusCode::BAD_REQUEST
        } else {
            StatusCode::CONFLICT
        };
        return Ok((
            status,
            Json(ApiResponse {
                ok: false,
                data: Some(result),
                error: Some(report.reason().unwrap_or(report.status()).to_string()),
            }),
        ));
    }
    Ok((StatusCode::OK, ApiResponse::success(result)))
}

async fn record_outcome(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<OutcomeRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<ApiResponse<()>>)> {
    let (agent_id, api_key) = agent_credentials(
        &headers,
        Some(req.agent_id.as_str()),
        req.api_key.as_deref(),
    );
    state
        .router
        .authenticate_write(agent_id.unwrap_or(req.agent_id.as_str()), api_key)
        .map_err(http_error)?;

    let status = match OutcomeStatus::parse(&req.status) {
        Some(s) => s,
        None => {
            return Err((
                StatusCode::BAD_REQUEST,
                Json(ApiResponse {
                    ok: false,
                    data: None,
                    error: Some(format!(
                        "invalid status '{}' — expected success, failure, or partial",
                        req.status
                    )),
                }),
            ));
        }
    };

    let mut tags = req.tags;
    if status == OutcomeStatus::Success
        && memvault_core::outcome_inference::is_low_value_explicit_success(&req.task)
    {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(ApiResponse {
                ok: false,
                data: None,
                error: Some(
                    "success outcome rejected: task summary is too short or question-only; provide a concrete task description, a cause/result, or use transcript/infer_outcome capture"
                        .to_string(),
                ),
            }),
        ));
    }
    if req.session_id.is_none()
        && !tags
            .iter()
            .any(|tag| tag == memvault_core::episode::UNATTRIBUTED_TAG)
    {
        tags.push(memvault_core::episode::UNATTRIBUTED_TAG.to_string());
    }

    let input = memvault_core::episode::OutcomeInput {
        outcome_provenance: None,
        task: req.task,
        status,
        cause: req.cause,
        task_type: req.task_type,
        skill_id: req.skill_id,
        tags,
        namespace: req.namespace,
        source_agent: SourceAgent {
            id: req.agent_id,
            agent_type: req.agent_type,
            session_id: req.session_id,
        },
    };

    // Same boot-race guard as the save path (MCP `save_memory` / `record_outcome`).
    let embedder = state.embedder.get_timeout(EMBED_WRITE_WAIT).await;
    let recorded = memvault_core::episode::record_outcome(
        state.store.as_ref(),
        input.clone(),
        embedder.as_deref(),
    )
    .await
    .map_err(http_error)?;

    // A duplicate (same session/task/status/cause already on record) wrote no
    // new episode — skip reflection/effectiveness so the original outcome's
    // lesson is not distilled or judged a second time.
    let duplicate_of = recorded.duplicate_of.clone();
    let throttled = recorded.throttled;
    let llm = state.llm_extractor.get().await;

    // Reflection is best-effort: a failed lesson must not lose the outcome.
    let mut lesson_json = serde_json::Value::Null;
    if recorded.written() {
        match memvault_core::reflection::reflect_and_store(
            state.store.as_ref(),
            &recorded.memory.id,
            input.clone().into(),
            llm.as_deref(),
            embedder.as_deref(),
        )
        .await
        {
            Ok(Some(record)) => {
                lesson_json = serde_json::json!({
                    "lesson": record.lesson,
                    "source": format!("{:?}", record.source).to_lowercase(),
                    "memory_id": record.lesson_memory.id,
                    "escalation_hint": record.escalation_hint,
                    "recurrence_update": record.recurrence_update.as_ref().map(|u| serde_json::json!({
                        "draft_memory_id": u.draft_memory_id,
                        "old_lesson_memory_id": u.old_lesson_memory_id,
                    })),
                });
            }
            Ok(None) => {}
            Err(e) => warn!(error = %e, "lesson reflection failed; outcome kept"),
        }
    }

    // Effectiveness: pair this outcome against recent pending injections for
    // the same agent (see `crates/memvault-core/src/effectiveness.rs`).
    // Best-effort — no judge configured means 0 judged, never fabricated.
    let mut effectiveness_judged = 0usize;
    if recorded.written()
        && let Some(ref cs) = state.compliance
    {
        match memvault_core::effectiveness::judge_recent_injections(
            cs,
            state.store.as_ref(),
            llm.as_deref(),
            &input,
        )
        .await
        {
            Ok(n) => effectiveness_judged = n,
            Err(e) => warn!(error = %e, "effectiveness judging failed; outcome kept"),
        }
    }

    if recorded.written() {
        metrics::counter!("memvault_outcomes_recorded_total").increment(1);
    }
    Ok(ApiResponse::success(serde_json::json!({
        "id": recorded.memory.id,
        "outcome": recorded.memory.content,
        "embedded": recorded.embedded,
        "duplicate_of": duplicate_of,
        "throttled": throttled,
        "status": recorded.recording_status(),
        "lesson": lesson_json,
        "effectiveness_judged": effectiveness_judged,
        "flagged_skills": recorded.flagged_skills,
        "skill_draft_id": recorded.skill_draft_id,
    })))
}

async fn supersede_memory(
    State(state): State<AppState>,
    headers: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
    Json(req): Json<SupersedeRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<ApiResponse<()>>)> {
    authenticate_admin(&state, &headers)?;
    state
        .store
        .supersede(&id, &req.replacement_id)
        .await
        .map_err(http_error)?;
    Ok(ApiResponse::success(serde_json::json!({
        "superseded": id,
        "replacement_id": req.replacement_id,
    })))
}

#[derive(Deserialize)]
struct ProposeEditRequest {
    /// Exact text to replace; must occur exactly once in the target field.
    old_text: String,
    new_text: String,
    /// `content` (default) or `instruction`.
    #[serde(default = "default_content_field")]
    field: String,
    /// Proposing agent, recorded as provenance.
    #[serde(default = "default_unknown")]
    agent_id: String,
    /// API key for agent authentication (required if agent has a registered key)
    api_key: Option<String>,
}

fn default_content_field() -> String {
    "content".to_string()
}

#[derive(Deserialize)]
struct WithdrawEditRequest {
    /// Proposing agent; must match the proposal's recorded source agent.
    #[serde(default = "default_unknown")]
    agent_id: String,
    /// API key for agent authentication (required if agent has a registered key)
    api_key: Option<String>,
}

/// Create a pending edit proposal for a memory.
///
/// Authenticates as an **agent**, not an admin — deliberately. The point of the
/// mechanism is that an agent can propose a correction to a memory it did not
/// author; requiring admin here would make the endpoint useless to the only
/// caller that needs it. The admin gate sits on approval
/// (`approve_memory`), which is where the destructive action happens.
async fn propose_memory_edit(
    State(state): State<AppState>,
    headers: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
    Json(req): Json<ProposeEditRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<ApiResponse<()>>)> {
    let (header_agent, api_key) = agent_credentials(
        &headers,
        Some(req.agent_id.as_str()),
        req.api_key.as_deref(),
    );
    let proposer = header_agent.unwrap_or(req.agent_id.as_str()).to_string();
    // The profile is discarded here on purpose: proposal trust is deliberately
    // *not* inherited from the proposer's registration. The pending memory is
    // written `identity_verified=false` regardless, because §13.7's gate is about
    // what entitles a memory to bind — and an agent vouching for its own rewrite
    // of a binding instruction is exactly what must not self-certify.
    state
        .router
        .authenticate_write(&proposer, api_key)
        .map_err(http_error)?;

    let field = memvault_core::proposal::EditField::parse(&req.field).map_err(http_error)?;
    let proposal = memvault_core::proposal::propose_text_edit(
        state.store.as_ref(),
        &id,
        &req.old_text,
        &req.new_text,
        field,
        memvault_core::models::SourceAgent {
            id: proposer,
            agent_type: "rest".to_string(),
            session_id: None,
        },
    )
    .await
    .map_err(http_error)?;

    Ok(ApiResponse::success(serde_json::json!({
        "status": "pending_review",
        "proposal_id": proposal.proposal_id,
        "target_id": proposal.target_id,
        "field": proposal.field.as_str(),
        "before": proposal.before,
        "after": proposal.after,
        // Stated explicitly rather than implied: nothing was overwritten, and a
        // caller that assumed otherwise would not retry.
        "target_modified": false,
        // True when the edited field was `content` but the `instruction` — the
        // field injection actually renders as the directive — still contains the
        // old text. Such an edit looks successful and changes nothing.
        "directive_still_says_old": proposal.directive_still_says_old,
    })))
}

/// Withdraw a pending edit proposal as its proposer.
///
/// Agent-authenticated like proposing, not admin-authenticated like review: this
/// is the proposer's own undo, and it cannot touch the target. The core function
/// enforces that `agent_id` is the recorded proposer and that the row is still
/// pending; a reviewer rejecting someone else's proposal uses the inbox path.
async fn withdraw_memory_edit(
    State(state): State<AppState>,
    headers: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
    Json(req): Json<WithdrawEditRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<ApiResponse<()>>)> {
    let (header_agent, api_key) = agent_credentials(
        &headers,
        Some(req.agent_id.as_str()),
        req.api_key.as_deref(),
    );
    let requester = header_agent.unwrap_or(req.agent_id.as_str()).to_string();
    state
        .router
        .authenticate_write(&requester, api_key)
        .map_err(http_error)?;

    let withdrawn = memvault_core::proposal::withdraw(state.store.as_ref(), &id, &requester)
        .await
        .map_err(http_error)?;
    Ok(ApiResponse::success(serde_json::json!({
        "status": "withdrawn",
        "proposal_id": withdrawn.proposal_id,
        "target_id": withdrawn.target_id,
        "target_modified": false,
    })))
}

/// Admin-only inverse of an edit approval. The id is the approved replacement
/// (the proposal id), not the original target.
async fn revert_memory_approval(
    State(state): State<AppState>,
    headers: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Result<impl IntoResponse, (StatusCode, Json<ApiResponse<()>>)> {
    authenticate_admin(&state, &headers)?;
    let reverted = memvault_core::proposal::revert_approval(state.store.as_ref(), &id)
        .await
        .map_err(http_error)?;
    let output = if reverted.already_reverted {
        serde_json::json!({
            "status": "already_reverted",
            "replacement_id": reverted.replacement_id,
            "target_id": reverted.target_id,
        })
    } else {
        serde_json::json!({
            "status": "reverted",
            "replacement_id": reverted.replacement_id,
            "target_id": reverted.target_id,
            "restored": reverted.restored.as_ref().map(memory_to_json),
        })
    };
    Ok(ApiResponse::success(output))
}

async fn list_episodes(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<std::collections::HashMap<String, String>>,
) -> Result<impl IntoResponse, (StatusCode, Json<ApiResponse<()>>)> {
    authenticate_admin(&state, &headers)?;

    let status = match params.get("status") {
        Some(s) => match OutcomeStatus::parse(s) {
            Some(st) => Some(st),
            None => {
                return Err((
                    StatusCode::BAD_REQUEST,
                    Json(ApiResponse {
                        ok: false,
                        data: None,
                        error: Some(format!(
                            "invalid status '{}' — expected success, failure, or partial",
                            s
                        )),
                    }),
                ));
            }
        },
        None => None,
    };

    let limit = params
        .get("limit")
        .and_then(|l| l.parse::<usize>().ok())
        .unwrap_or(50)
        .min(500);

    let filter = EpisodeFilter {
        task_type: params.get("task_type").cloned(),
        status,
        namespace: params.get("namespace").cloned(),
        session_id: params.get("session_id").cloned(),
        limit,
    };

    let episodes = state
        .store
        .list_episodes(filter)
        .await
        .map_err(http_error)?;

    let data: Vec<serde_json::Value> = episodes
        .iter()
        .map(|e| {
            serde_json::json!({
                "memory_id": e.memory_id,
                "task": e.task,
                "task_type": e.task_type,
                "status": e.status.as_str(),
                "cause": e.cause,
                "lesson": e.lesson,
                "lesson_memory_id": e.lesson_memory_id,
                "occurred_at": e.occurred_at,
            })
        })
        .collect();

    Ok(ApiResponse::success(serde_json::json!({
        "episodes": data,
        "count": data.len(),
    })))
}

async fn search_memories(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<SearchRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<ApiResponse<()>>)> {
    let (agent_id, api_key) =
        agent_credentials(&headers, req.agent_id.as_deref(), req.api_key.as_deref());
    // Read path: `MEMVAULT_AUTH_SCOPE` decides whether a key is required.
    // Under the default `all`, omitting agent_id is no longer an auth bypass.
    state
        .router
        .authenticate_read(agent_id, api_key)
        .map_err(http_error)?;

    let mode = req.mode.to_lowercase();
    if !matches!(mode.as_str(), "keyword" | "semantic" | "hybrid") {
        return Err(bad_request(format!(
            "invalid mode '{}': expected keyword, semantic, or hybrid",
            req.mode
        )));
    }

    // top_k=0 is the caller's explicit "no memories" cap — short-circuit
    // before the embedder warm-up wait and any embedding call so that
    // keyword / semantic / hybrid(含 hybrid→keyword 降级)uniformly return
    // an empty result list, matching MCP search_memory.
    if req.top_k == 0 {
        let mut diagnostics = HeaderMap::new();
        diagnostics.insert(
            "x-memvault-search-mode",
            HeaderValue::from_static("not-executed"),
        );
        diagnostics.insert(
            "x-memvault-search-fallback",
            HeaderValue::from_static("top_k_zero"),
        );
        return Ok((
            diagnostics,
            ApiResponse::success(Vec::<serde_json::Value>::new()),
        ));
    }

    // Upper-bound the caller-supplied top_k before it sizes any candidate
    // set, merge buffer, or result allocation — an unbounded usize from the
    // request body must not control how much memory is allocated
    // (CWE-770/789). Same bound the storage backends apply internally.
    let top_k = req.top_k.min(MAX_TOP_K);
    // Default-off MAB experiment: wider candidate union + reserved keyword
    // anchors, then rerank and truncate back to top_k.
    let anchor_policy = memvault_core::hybrid::AnchorPolicy::from_env(top_k);

    // 检索模式分发对齐 MCP search_memory:keyword / semantic / hybrid。
    // 先决定最终模式:semantic/hybrid 需要 embedder,不可用时**真正**降级执行
    // keyword 检索(而非返回空结果),并在响应中如实上报 search_mode。
    // Bounded readiness wait(mirrors MCP search_memory):此前用 ready()
    // 采样一次,provider 预热窗口(进程启动后 ~250ms)内到达的 semantic/
    // hybrid 请求会静默降级为 keyword。等待加入 single-flight 构建,与
    // 写路径同预算(EMBED_WRITE_WAIT);真冷启动(下载模型)超时后仍诚实
    // 降级并上报 search_mode。
    let embedder_ready = if mode == "semantic" || mode == "hybrid" {
        state
            .embedder
            .get_timeout(memvault_core::embedding::EMBED_WRITE_WAIT)
            .await
    } else {
        None
    };
    let mut fallback_reason = None;
    let mut actual_mode = if (mode == "semantic" || mode == "hybrid") && embedder_ready.is_none() {
        fallback_reason = Some("embedding_provider_unavailable");
        "keyword"
    } else {
        mode.as_str()
    };

    // Parse the point-in-time axis up front: a malformed stamp must be a clear
    // 400, not a silently-ignored filter that returns current truth labelled as
    // history.
    let as_of = match req.as_of.as_deref() {
        None => None,
        Some(s) => Some(
            chrono::DateTime::parse_from_rfc3339(s)
                .map_err(|e| {
                    http_error(memvault_core::error::MemVaultError::InvalidInput(format!(
                        "as_of must be an RFC3339 timestamp (e.g. 2026-08-01T00:00:00Z): {e}"
                    )))
                })?
                .with_timezone(&chrono::Utc),
        ),
    };

    // Event-time window, parsed and validated up front: an inverted window
    // matches nothing, and returning an empty result for it would be correct and
    // completely unhelpful — the caller would go looking for a data problem.
    let occurred_from =
        memvault_core::models::parse_optional_stamp(req.occurred_from.as_deref(), "occurred_from")
            .map_err(|e| http_error(memvault_core::error::MemVaultError::InvalidInput(e)))?;
    let occurred_to =
        memvault_core::models::parse_optional_stamp(req.occurred_to.as_deref(), "occurred_to")
            .map_err(|e| http_error(memvault_core::error::MemVaultError::InvalidInput(e)))?;
    memvault_core::models::check_occurred_window(occurred_from, occurred_to)
        .map_err(|e| http_error(memvault_core::error::MemVaultError::InvalidInput(e)))?;

    // Both retrieval channels select eligible candidates using the same query.
    // Only the opt-in hybrid anchor experiment widens the candidate set; all
    // other modes keep their historical top_k candidate count.
    let retrieval_k = if actual_mode == "hybrid" {
        anchor_policy.candidate_k
    } else {
        top_k
    };
    let search_query = SearchQuery {
        query: req.query.clone(),
        top_k: retrieval_k,
        namespace: req.namespace.clone(),
        as_of,
        occurred_from,
        occurred_to,
        ..SearchQuery::new(String::new())
    };

    let mut keyword_results = if actual_mode != "semantic" {
        state
            .store
            .search(search_query.clone())
            .await
            .map_err(http_error)?
            .results
    } else {
        Vec::new()
    };

    let mut vector_scan = None;
    let vector_results = if actual_mode != "keyword" {
        // Resolved with the bounded warm-up wait above — a vector mode
        // reaching this branch always has a provider.
        if let Some(ref embedder) = embedder_ready {
            match embedder.embed(std::slice::from_ref(&req.query)).await {
                Ok(embeddings) if !embeddings.is_empty() => {
                    let outcome = state
                        .store
                        .vector_search_query(&embeddings[0], &search_query)
                        .await
                        .map_err(http_error)?;
                    vector_scan = Some((
                        outcome.requested_top_k,
                        outcome.processed_candidates,
                        outcome.scan_limit,
                        outcome.scan_incomplete,
                    ));
                    outcome.results
                }
                result => {
                    fallback_reason = Some(if result.is_err() {
                        "query_embedding_failed"
                    } else {
                        "query_embedding_empty"
                    });
                    if actual_mode == "semantic" {
                        keyword_results = state
                            .store
                            .search(search_query.clone())
                            .await
                            .map_err(http_error)?
                            .results;
                    }
                    actual_mode = "keyword";
                    Vec::new()
                }
            }
        } else {
            Vec::new()
        }
    } else {
        Vec::new()
    };

    let (candidates, anchor_ids) = match actual_mode {
        "keyword" => (keyword_results, Vec::new()),
        "semantic" => (vector_results, Vec::new()),
        _ => {
            let anchored = memvault_core::hybrid::HybridMerger::merge_anchored(
                keyword_results,
                vector_results,
                top_k,
                0.4,
                0.6,
                anchor_policy,
            );
            (anchored.candidates, anchored.anchor_ids)
        }
    };

    // Mirror MCP's search_memory: apply the same overlap/recency/authority
    // signals after merge instead of returning raw FTS/RRF order. For a
    // point-in-time query the reference instant is `as_of`, so "recent" means
    // recent relative to the moment being asked about.
    let rerank_reference = as_of.unwrap_or_else(chrono::Utc::now);
    let ranked = state
        .reranker
        .rerank(&req.query, candidates, &rerank_reference);

    // Confidence floor: applied to the final reranked scores, so callers can
    // tell "nothing relevant" (empty list) from "top_k padded with weak
    // matches". Unset keeps the pre-existing return-everything behavior.
    let ranked: Vec<_> = match req.min_score {
        Some(min) => ranked.into_iter().filter(|r| r.score >= min).collect(),
        None => ranked,
    };
    // The experiment may hand the reranker more than top_k candidates and
    // reserves keyword anchors through the final truncation.
    let results = memvault_core::hybrid::HybridMerger::reserve_anchors(&ranked, &anchor_ids, top_k);

    metrics::counter!("memvault_searches_total").increment(1);

    // C5: optionally expand each result's one-hop relation neighborhood.
    let mut relations_by_id: std::collections::HashMap<String, Vec<serde_json::Value>> =
        std::collections::HashMap::new();
    if req.expand_relations {
        for r in &results {
            let rels =
                memvault_core::relations::collect_relations(state.store.as_ref(), &r.memory.id)
                    .await;
            if !rels.is_empty() {
                relations_by_id.insert(
                    r.memory.id.clone(),
                    rels.iter()
                        .map(|rel| {
                            serde_json::json!({
                                "subject_id": rel.subject_id,
                                "predicate": rel.predicate,
                                "object_id": rel.object_id,
                                "object_text": rel.object_text,
                                "line": memvault_core::relations::relation_line(
                                    &r.memory.content, rel
                                ),
                            })
                        })
                        .collect(),
                );
            }
        }
    }

    let output: Vec<serde_json::Value> = results
        .iter()
        .map(|r| {
            let sources = r.hit_sources.iter().map(|h| h.tag()).collect::<Vec<_>>();
            let mut obj = serde_json::json!({
                "memory": memory_to_json(&r.memory),
                "score": r.score,
                "search_mode": actual_mode,
                "fallback_reason": fallback_reason,
                "hit_sources": sources,
            });
            if req.expand_relations
                && let Some(rels) = relations_by_id.get(&r.memory.id)
            {
                obj["relations"] = serde_json::json!(rels);
            }
            // Emitted only on a point-in-time search, so the field's presence
            // doubles as "this result was time-travelled" — same contract as
            // `SearchResult::as_of_source`. Without it a caller could not tell a
            // reconstructed state from a current one, which is the one thing an
            // `as_of` result must never be ambiguous about.
            if let Some(ref src) = r.as_of_source {
                obj["as_of_source"] = serde_json::to_value(src).unwrap_or_default();
            }
            obj
        })
        .collect();

    // Headers keep diagnostics visible even when the legacy data array is empty.
    let mut diagnostics = HeaderMap::new();
    if let Ok(value) = HeaderValue::from_str(actual_mode) {
        diagnostics.insert("x-memvault-search-mode", value);
    }
    if let Some(reason) = fallback_reason {
        diagnostics.insert(
            "x-memvault-search-fallback",
            HeaderValue::from_static(reason),
        );
    }
    if let Some((requested, processed, limit, incomplete)) = vector_scan {
        for (name, value) in [
            ("x-memvault-vector-requested-top-k", requested.to_string()),
            (
                "x-memvault-vector-processed-candidates",
                processed.to_string(),
            ),
            ("x-memvault-vector-scan-limit", limit.to_string()),
            ("x-memvault-vector-scan-incomplete", incomplete.to_string()),
        ] {
            if let Ok(value) = HeaderValue::from_str(&value) {
                diagnostics.insert(name, value);
            }
        }
    }
    Ok((diagnostics, ApiResponse::success(output)))
}

async fn session_start(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<SessionQuery>,
    Json(req): Json<SessionRequest>,
) -> Result<axum::response::Response, (StatusCode, Json<ApiResponse<()>>)> {
    run_session_start(state, headers, q, req).await
}

/// Backwards-compatible hook fallback. Older bundled hooks (and hand-written
/// curl fallbacks) used `GET /api/session?output=plain`; the route used to be
/// POST-only, so those callers received an empty 405 body. This entry point
/// accepts query parameters and returns the same payload as POST, while a
/// missing identity now produces an explicit 400 JSON error rather than an
/// empty response.
async fn session_start_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<SessionQuery>,
) -> Result<axum::response::Response, (StatusCode, Json<ApiResponse<()>>)> {
    let agent_id = q
        .agent_id
        .clone()
        .or_else(|| header_str(&headers, ADMIN_AGENT_HEADER).map(str::to_string));
    let Some(agent_id) = agent_id.filter(|id| !id.trim().is_empty()) else {
        return Err(bad_request(
            "GET /api/session requires `agent_id` in the query string or an \
             X-MemVault-Agent-Id header; POST /api/session accepts it in the JSON body"
                .to_string(),
        ));
    };
    let req = SessionRequest {
        agent_id,
        agent_type: q.agent_type.clone(),
        context_hint: q.context_hint.clone(),
        project: q.project.clone(),
        format: q.format.clone(),
        disclosure: q.disclosure.clone(),
        api_key: None,
    };
    run_session_start(state, headers, q, req).await
}

async fn run_session_start(
    state: AppState,
    headers: HeaderMap,
    q: SessionQuery,
    req: SessionRequest,
) -> Result<axum::response::Response, (StatusCode, Json<ApiResponse<()>>)> {
    let plain = q.output.as_deref() == Some("plain");
    let disclosure = q
        .disclosure
        .as_deref()
        .or(req.disclosure.as_deref())
        .map(memvault_core::router::SessionDisclosure::parse)
        .transpose()
        .map_err(http_error)?
        .unwrap_or(memvault_core::router::SessionDisclosure::Flat);

    // Authenticate the agent
    let (agent_id, api_key) = agent_credentials(
        &headers,
        Some(req.agent_id.as_str()),
        req.api_key.as_deref(),
    );
    let agent_id = agent_id.unwrap_or(req.agent_id.as_str());
    state
        .router
        .authenticate_read(Some(agent_id), api_key)
        .map_err(http_error)?;

    // Feature F: honor the agent's canonical injection channel — when memory
    // for this agent is delivered by another channel, skip the session
    // injection so the same memory is not delivered twice.
    if !state.router.channel_allows(agent_id, InjectChannel::Mcp) {
        if plain {
            return Ok(plain_text_response(String::new()));
        }
        let canonical = state
            .router
            .inject_channel_for(agent_id)
            .map(|c| c.as_str())
            .unwrap_or("unknown");
        return Ok(ApiResponse::success(serde_json::json!({
            "formatted": String::new(),
            "count": 0,
            "format": "none",
            "disclosure": "none",
            "agent_profile": agent_id,
            "results": [],
            "conflicts": [],
            "skipped": [],
            "skipped_channel": canonical,
            "note": format!(
                "Memory for agent '{}' is injected via the '{}' channel; skipping session injection to avoid duplication.",
                agent_id, canonical
            ),
        }))
        .into_response());
    }

    // Feature D: weight a multi-turn context hint by recency so retrieval is
    // conditioned on the recent context, not a flat string.
    let context_key = req
        .context_hint
        .as_deref()
        .map(memvault_core::query_expand::weight_turns_by_recency);
    let (injection, layered) = match disclosure {
        memvault_core::router::SessionDisclosure::Flat => {
            let injection = state
                .router
                .session_start(agent_id, context_key.as_deref(), req.project.as_deref())
                .await
                .map_err(http_error)?;
            (injection, None)
        }
        memvault_core::router::SessionDisclosure::Layered => {
            let output = state
                .router
                .session_start_layered(agent_id, context_key.as_deref(), req.project.as_deref())
                .await
                .map_err(http_error)?;
            let formatted = state.router.format_layered_instructions(&output);
            let overflow_count = output.overflow_count;
            let overflow_summaries = output.overflow_summaries.clone();
            let injection = memvault_core::router::SessionInjection {
                results: output.injected,
                skipped: output.skipped,
                degraded: output.degraded,
            };
            (
                injection,
                Some((formatted, overflow_count, overflow_summaries)),
            )
        }
    };

    metrics::counter!("memvault_sessions_started_total").increment(1);
    let mut response = render_session(&state, &req, agent_id, &injection).await;
    response["disclosure"] = serde_json::json!(disclosure.as_str());
    // `flat` is the cross-channel contract, not just a hint: when the caller
    // did not explicitly request an alternate wire format, replace the legacy
    // per-agent REST formatter with the exact core renderer used by the CLI and
    // MCP `disclosure=flat`. Keeping the old rendering here made `formatted`
    // differ between channels despite the documented byte-for-byte guarantee.
    if disclosure == memvault_core::router::SessionDisclosure::Flat && req.format.is_none() {
        response["formatted"] =
            serde_json::json!(state.router.format_flat_injection(&injection).await);
    }
    if let Some((formatted, overflow_count, overflow_summaries)) = layered {
        response["formatted"] = serde_json::json!(formatted);
        response["overflow_count"] = serde_json::json!(overflow_count);
        response["overflow_summaries"] = serde_json::json!(overflow_summaries);
    }

    // Track actual injections under the same identity that was authenticated.
    if let Some(ref cs) = state.compliance {
        let sid = format!("inj_{}", Uuid::new_v4().simple());
        for r in &injection.results {
            let _ = cs
                .record_injection_with_snapshot(
                    &sid,
                    &r.memory.id,
                    &r.memory.priority,
                    agent_id,
                    Some(r.memory.injection_rule_text()),
                )
                .await;
        }
        response["inject_session_id"] = serde_json::json!(sid);
    }

    if plain {
        return Ok(plain_text_response(
            response["formatted"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
        ));
    }
    Ok(ApiResponse::success(response).into_response())
}

/// Operational diagnostic selection for a desired profile, not an injection.
async fn session_preview(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<SessionQuery>,
    Json(req): Json<SessionRequest>,
) -> Result<axum::response::Response, (StatusCode, Json<ApiResponse<()>>)> {
    authenticate_admin(&state, &headers)?;
    let context_key = req
        .context_hint
        .as_deref()
        .map(memvault_core::query_expand::weight_turns_by_recency);
    let injection = state
        .router
        .session_preview(
            &req.agent_id,
            context_key.as_deref(),
            req.project.as_deref(),
        )
        .await
        .map_err(http_error)?;
    let mut response = render_session(&state, &req, &req.agent_id, &injection).await;
    response["mode"] = serde_json::json!("preview");
    if q.output.as_deref() == Some("plain") {
        return Ok(plain_text_response(
            response["formatted"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
        ));
    }
    Ok(ApiResponse::success(response).into_response())
}

async fn render_session(
    state: &AppState,
    req: &SessionRequest,
    agent_id: &str,
    injection: &memvault_core::router::SessionInjection,
) -> serde_json::Value {
    let results = &injection.results;
    let profile = state.router.get_agent_profile(agent_id);
    let format = req
        .format
        .as_deref()
        .map(|f| match f {
            "xml" => InjectFormat::Xml,
            "system_prompt" => InjectFormat::SystemPrompt,
            "markdown" => InjectFormat::Markdown,
            _ => InjectFormat::MustRef,
        })
        .unwrap_or_else(|| agent_adapt::best_format_for_agent(&profile.agent_type));

    // Parity with the MCP `session_start` tool and the CLI `session-start`
    // command: when the injected set contains an active `contradicts` pair,
    // the shared [MEMORY CONFLICT] warning rides along in `formatted` (so
    // both the JSON consumers and the plain hook-output path see it) and the
    // structured pairs are exposed as `conflicts` — the same
    // detection/rendering implementation, byte-identical text.
    let conflicts = state.router.collect_conflicts(results).await;
    let mut formatted = agent_adapt::format_memories(results, format);
    formatted.push_str(&state.router.render_conflicts(results, &conflicts));

    serde_json::json!({
        "formatted": formatted,
        "count": results.len(),
        "format": format!("{:?}", format),
        "agent_profile": profile.id,
        // Structured injected set, same shape as the /api/search endpoint's
        // result items. The dashboard's Agent-injection preview reads this
        // field; without it the UI only saw count/formatted and rendered
        // "Nothing to inject" for non-empty previews (v0.6.8 report).
        "results": results
            .iter()
            .map(|r| {
                serde_json::json!({
                    "memory": memory_to_json(&r.memory),
                    "score": r.score,
                    "search_mode": "session",
                    "hit_sources": r.hit_sources.iter().map(|h| h.tag()).collect::<Vec<_>>(),
                })
            })
            .collect::<Vec<_>>(),
        // Active contradicts pairs among the injected set (see ConflictNotice).
        "conflicts": conflicts,
        // Why candidates were NOT injected — auditable injection decisions.
        "skipped": injection
            .skipped
            .iter()
            .map(|s| serde_json::json!({ "id": s.id, "reason": format!("{}", s.reason) }))
            .collect::<Vec<_>>(),
        // Memories that WERE injected but in shortened form to fit the token
        // budget (`crate::disclosure`). Reported separately from `skipped`
        // because the two are different outcomes and a dashboard that folded
        // them together would show a delivered-but-abbreviated rule as a dropped
        // one. The abbreviated text itself also carries a ` […]` marker, so an
        // agent reading the injection can tell without this field.
        "degraded": injection
            .degraded
            .iter()
            .map(|d| serde_json::json!({ "id": d.id, "level": d.level.as_str() }))
            .collect::<Vec<_>>(),
    })
}

async fn list_memories(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<ListQuery>,
) -> Result<impl IntoResponse, (StatusCode, Json<ApiResponse<()>>)> {
    authenticate_admin(&state, &headers)?;

    let memories = state
        .store
        .list(params.namespace.as_deref(), params.limit, params.offset)
        .await
        .map_err(http_error)?;

    let output: Vec<serde_json::Value> = memories.iter().map(memory_to_json).collect();

    Ok(ApiResponse::success(output))
}

async fn get_memory(
    State(state): State<AppState>,
    headers: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Result<impl IntoResponse, (StatusCode, Json<ApiResponse<()>>)> {
    authenticate_admin(&state, &headers)?;
    let memory = state.store.get(&id).await.map_err(http_error)?;
    Ok(ApiResponse::success(memory_to_json(&memory)))
}

async fn sync_memories_page(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<SyncPageQuery>,
) -> Result<impl IntoResponse, (StatusCode, Json<ApiResponse<()>>)> {
    authenticate_admin(&state, &headers)?;
    if params.limit == 0 {
        return Err(http_error(MemVaultError::InvalidInput(
            "sync page limit must be greater than zero".to_string(),
        )));
    }
    if let Some(cursor) = params.cursor.as_deref()
        && (cursor.is_empty() || cursor.len() > 1024 || cursor.chars().any(char::is_control))
    {
        return Err(http_error(MemVaultError::InvalidInput(
            "invalid sync cursor; restart enumeration".to_string(),
        )));
    }
    let page = state
        .store
        .sync_page(
            params.namespace.as_deref(),
            params.limit.min(MAX_TOP_K),
            params.cursor.as_deref(),
        )
        .await
        .map_err(http_error)?;
    Ok(ApiResponse::success(serde_json::json!({
        "records": page.records.iter().map(memory_to_json).collect::<Vec<_>>(),
        "next_cursor": page.next_cursor,
        "has_more": page.has_more,
        "total_count": page.total_count,
        "membership_digest": page.membership_digest,
    })))
}

async fn delete_memory(
    State(state): State<AppState>,
    headers: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Result<impl IntoResponse, (StatusCode, Json<ApiResponse<()>>)> {
    authenticate_admin(&state, &headers)?;

    state.store.delete(&id).await.map_err(http_error)?;
    Ok(ApiResponse::success(serde_json::json!({ "deleted": id })))
}

/// General-purpose patch for an existing memory. Every field is optional; omitted fields
/// are left untouched. Unlike `/api/inbox/{id}/edit`, this is not scoped to the review flow
/// and does not affect `human_reviewed`.
/// Distinguish three states per field:
/// - field absent        → `None`      (leave untouched)
/// - field set to `null` → `Some(None)` (clear the field, when clearable)
/// - field set          → `Some(Some(v))` (update with `v`)
///
/// Plain `Option<T>` cannot tell `null` apart from "absent", so clients like
/// the Obsidian plugin that send `instruction: patch.instruction || null`
/// silently failed to clear fields — the old value was retained forever.
fn deserialize_clearable<'de, D, T>(d: D) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    Option<T>: Deserialize<'de>,
{
    Ok(Some(Option::<T>::deserialize(d)?))
}

#[derive(Deserialize)]
struct UpdateRequest {
    #[serde(default, deserialize_with = "deserialize_clearable")]
    content: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_clearable")]
    instruction: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_clearable")]
    priority: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_clearable")]
    r#type: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_clearable")]
    tags: Option<Option<Vec<String>>>,
    #[serde(default, deserialize_with = "deserialize_clearable")]
    namespace: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_clearable")]
    layer: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_clearable")]
    skill_trigger: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_clearable")]
    skill_steps: Option<Option<Vec<String>>>,
    #[serde(default, deserialize_with = "deserialize_clearable")]
    skill_verification: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_clearable")]
    visibility: Option<Option<String>>,
    /// Valid-time bound (RFC3339). A value sets it, explicit `null` lifts it,
    /// omitted leaves it untouched — the same clearable tri-state as every other
    /// field in this request.
    #[serde(default, deserialize_with = "deserialize_clearable")]
    expires_at: Option<Option<String>>,
    /// Event-time (RFC3339). A value sets it, explicit `null` clears it, omitted
    /// leaves it untouched.
    #[serde(default, deserialize_with = "deserialize_clearable")]
    occurred_at: Option<Option<String>>,
    /// Explicit replacement metadata is validated but never reactivates management.
    #[serde(default, deserialize_with = "deserialize_clearable")]
    fact_assertion: Option<Option<FactAssertionInput>>,
}

fn bad_request(msg: String) -> (StatusCode, Json<ApiResponse<()>>) {
    (
        StatusCode::BAD_REQUEST,
        Json(ApiResponse {
            ok: false,
            data: None,
            error: Some(msg),
        }),
    )
}

/// Parse a priority string, rejecting unknown values with a 400 instead of
/// silently degrading a MUST memory to Reference.
fn parse_priority(v: &str) -> Result<Priority, (StatusCode, Json<ApiResponse<()>>)> {
    match v.to_uppercase().as_str() {
        "MUST" => Ok(Priority::Must),
        "REFERENCE" => Ok(Priority::Reference),
        "BACKGROUND" => Ok(Priority::Background),
        _ => Err(bad_request(format!("invalid priority: {v}"))),
    }
}

/// Parse a memory-type field, rejecting unknown values with a 400 instead of
/// silently turning a typed memory into a Fact.
fn parse_memory_type(v: &str) -> Result<MemoryType, (StatusCode, Json<ApiResponse<()>>)> {
    match v.to_lowercase().as_str() {
        "preference" => Ok(MemoryType::Preference),
        "episode" => Ok(MemoryType::Episode),
        "entity" => Ok(MemoryType::Entity),
        "skill" => Ok(MemoryType::Skill),
        "fact" => Ok(MemoryType::Fact),
        _ => Err(bad_request(format!("invalid memory type: {v}"))),
    }
}

fn parse_visibility(v: &str) -> Result<Visibility, (StatusCode, Json<ApiResponse<()>>)> {
    match v.to_lowercase().as_str() {
        "scoped" => Ok(Visibility::Scoped),
        "shared" => Ok(Visibility::Shared),
        _ => Err(bad_request(format!("invalid visibility: {v}"))),
    }
}

fn parse_memory_layer(v: &str) -> Result<MemoryLayer, (StatusCode, Json<ApiResponse<()>>)> {
    match v.to_uppercase().as_str() {
        "L0" => Ok(MemoryLayer::L0),
        "L1" => Ok(MemoryLayer::L1),
        "L2" => Ok(MemoryLayer::L2),
        "L3" => Ok(MemoryLayer::L3),
        _ => Err(bad_request(format!("invalid layer: {v}"))),
    }
}

async fn update_memory(
    State(state): State<AppState>,
    headers: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
    Json(req): Json<UpdateRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<ApiResponse<()>>)> {
    authenticate_admin(&state, &headers)?;

    let mut mem = state.store.get(&id).await.map_err(http_error)?;
    // The core store compares against its persisted guard and suspends on
    // semantic changes. Never copy management or verification from this body.
    if let Some(assertion) = req.fact_assertion {
        mem.fact_assertion = assertion
            .map(TryInto::try_into)
            .transpose()
            .map_err(http_error)?;
    }
    let old_embed_text = mem
        .instruction
        .clone()
        .unwrap_or_else(|| mem.content.clone());

    // Inner `Some(v)` updates a field; outer `Some(None)` clears it (when the
    // field is clearable); `None` (absent) leaves it untouched. `content` is
    // a non-nullable String, so an explicit null is a bad request, not a
    // silent no-op.
    match req.content {
        Some(Some(content)) => mem.content = content,
        Some(None) => return Err(bad_request("content cannot be cleared".to_string())),
        None => {}
    }
    if let Some(instruction) = req.instruction {
        mem.instruction = instruction;
    }
    let mut priority_changed = false;
    if let Some(Some(priority)) = req.priority {
        mem.priority = parse_priority(&priority)?;
        priority_changed = true;
    }
    if let Some(Some(t)) = req.r#type {
        mem.memory_type = parse_memory_type(&t)?;
    }
    if let Some(Some(tags)) = req.tags {
        mem.tags = tags;
    }
    if let Some(Some(namespace)) = req.namespace {
        mem.namespace = namespace;
    }
    if let Some(Some(layer)) = req.layer {
        // An explicitly supplied layer wins. Otherwise a priority-only update
        // must re-derive the layer: leaving it behind would keep a MUST on L2
        // (or a REFERENCE on L3) while injection ordering reads the layer.
        mem.layer = parse_memory_layer(&layer)?;
    } else if priority_changed {
        mem.layer = mem.priority.default_layer();
    }
    // Valid-time bound, using the same clearable tri-state as every other field
    // here: a value sets it, explicit `null` lifts it (turning a temporary fact
    // back into a permanent one), omitted leaves it alone. A malformed stamp is
    // a 400 rather than a silent `None`, which would quietly make a temporary
    // fact permanent.
    if let Some(stamp) = req.expires_at {
        mem.expires_at = match stamp {
            None => None,
            Some(s) => Some(
                chrono::DateTime::parse_from_rfc3339(&s)
                    .map_err(|e| {
                        http_error(memvault_core::error::MemVaultError::InvalidInput(format!(
                            "expires_at must be an RFC3339 timestamp (e.g. 2026-12-31T00:00:00Z), or null to clear: {e}"
                        )))
                    })?
                    .with_timezone(&chrono::Utc),
            ),
        };
    }
    // Event-time, same clearable tri-state. Kept a separate branch from
    // `expires_at` on purpose: the two are different axes (§9.6) and folding them
    // into one "set the timestamp" path is how a caller would end up changing
    // "when it happened" while meaning "until when it is true".
    if let Some(stamp) = req.occurred_at {
        mem.occurred_at = match stamp {
            None => None,
            Some(s) => Some(
                chrono::DateTime::parse_from_rfc3339(s.trim())
                    .map_err(|e| {
                        http_error(memvault_core::error::MemVaultError::InvalidInput(format!(
                            "occurred_at must be an RFC3339 timestamp (e.g. 2026-09-09T12:00:00Z), or null to clear: {e}"
                        )))
                    })?
                    .with_timezone(&chrono::Utc),
            ),
        };
    }
    // Existing procedures accept clear-only patches. Creating metadata still
    // requires substantive values: a plain fact edited with the dashboard's
    // null/empty skill fields must not acquire an empty procedure.
    let has_explicit_skill_fields = matches!(req.skill_trigger, Some(Some(ref s)) if !s.trim().is_empty())
        || matches!(req.skill_steps, Some(Some(ref s)) if !s.is_empty())
        || matches!(req.skill_verification, Some(Some(ref s)) if !s.trim().is_empty());
    if mem.skill_meta.is_some() || has_explicit_skill_fields {
        let had_meta = mem.skill_meta.is_some();
        let old_meta = mem.skill_meta.clone().unwrap_or_default();
        let mut meta = mem.skill_meta.take().unwrap_or_default();
        if let Some(trigger) = req.skill_trigger {
            meta.trigger = trigger;
        }
        if let Some(steps) = req.skill_steps {
            meta.steps = steps.unwrap_or_default();
        }
        if let Some(verification) = req.skill_verification {
            meta.verification = verification;
        }
        // Version evolution (B4): a real change to an EXISTING procedure
        // bumps the version and clears the needs-revision flag. First-time
        // skill definition stays at v1. memory_history already snapshots the
        // pre-edit row, so older versions stay restorable.
        if had_meta
            && (meta.trigger != old_meta.trigger
                || meta.steps != old_meta.steps
                || meta.verification != old_meta.verification)
        {
            meta.version = old_meta.version.saturating_add(1);
            mem.tags
                .retain(|t| t != memvault_core::models::NEEDS_REVISION_TAG);
        } else if !had_meta {
            meta.version = 1;
        }
        mem.skill_meta = Some(meta);
    }

    // Visibility: Some(Some(v)) sets it; Some(None) resets to scoped.
    if let Some(v) = req.visibility {
        mem.visibility = v
            .as_deref()
            .map(parse_visibility)
            .transpose()?
            .unwrap_or_default();
    }

    // A metadata-patch that switches an existing skill back to a plain type
    // must not leave `skill_meta` behind — the dashboard/stats otherwise
    // count an ordinary fact as procedural knowledge. Explicit skill fields
    // in this same request win.
    if mem.memory_type != MemoryType::Skill && !has_explicit_skill_fields {
        mem.skill_meta = None;
    }

    mem.updated_at = chrono::Utc::now();
    let updated = state.store.update(mem).await.map_err(http_error)?;

    // A content/instruction edit invalidates the old embedding. Re-embed the
    // updated text when possible; otherwise clear the stale vector so
    // semantic search cannot keep matching the *old* wording. A later
    // backfill picks the row up from its current content.
    let new_embed_text = updated
        .instruction
        .clone()
        .unwrap_or_else(|| updated.content.clone());
    if new_embed_text != old_embed_text {
        let provider = state.embedder.get_timeout(EMBED_WRITE_WAIT).await;
        let mut refreshed = false;
        if let Some(ref provider) = provider
            && let Ok(vectors) = provider.embed(std::slice::from_ref(&new_embed_text)).await
            && let Some(emb) = vectors.into_iter().next()
        {
            state
                .store
                .set_embedding(&updated.id, emb)
                .await
                .map_err(http_error)?;
            refreshed = true;
        }
        if !refreshed {
            let _ = state.store.clear_embedding(&updated.id).await;
        }
    }

    Ok(ApiResponse::success(memory_to_json(&updated)))
}

#[derive(Debug, Deserialize)]
struct ExtractRequest {
    text: String,
    /// "rule" (default, keyword pattern matching) or "llm" (semantic, uses
    /// the configured LLM extraction provider; degrades to rule-based with
    /// `fallback_used`/`fallback_reason` reported when no provider is
    /// configured or the LLM call fails).
    mode: Option<String>,
    /// Optional paired assistant/response text for mode="llm".
    assistant_text: Option<String>,
    /// Save extracted candidates straight to the store (always unreviewed —
    /// same review-inbox trust boundary as `import-skills`/`import-agent`).
    #[serde(default)]
    auto_save: bool,
    /// Who produced `text` (agent id / speaker name), recorded as
    /// `source_agent.id` on saved memories. Defaults to "dashboard" — the
    /// pre-existing hardcoded value — when absent.
    #[serde(default)]
    source_id: Option<String>,
    /// When the extracted facts actually happened in the source
    /// conversation (RFC 3339), stored as `occurred_at` on saved memories —
    /// distinct from `created_at` (ingestion time). Invalid input is a 400,
    /// never a silent drop.
    #[serde(default)]
    occurred_at: Option<String>,
    /// One caller-supplied assertion per extracted item, null for no assertion.
    fact_assertions: Option<Vec<Option<FactAssertionInput>>>,
    #[serde(default)]
    fact_write: FactWriteInput,
}

fn extracted_memory_to_json(e: &memvault_core::extractor::ExtractedMemory) -> serde_json::Value {
    serde_json::json!({
        "content": e.content,
        "instruction": e.instruction,
        // serde wire casing, consistent with memory_to_json ("preference"/"MUST")
        "type": e.memory_type,
        "priority": e.priority,
        "tags": e.tags,
        "confidence": e.confidence,
    })
}

async fn extract_memories(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<ExtractRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<ApiResponse<()>>)> {
    authenticate_admin(&state, &headers)?;

    let actual_id = header_str(&headers, ADMIN_AGENT_HEADER).unwrap_or(DEFAULT_ADMIN_AGENT);
    let (_, key_authenticated) = state
        .router
        .authenticate_write_key_checked(actual_id, header_str(&headers, API_KEY_HEADER))
        .map_err(http_error)?;
    let actor = WriteActor::authenticated(
        actual_id,
        key_authenticated,
        state.router.identity_recording(),
    );
    let mode = req.mode.as_deref().unwrap_or("rule");
    if !matches!(mode, "rule" | "llm") {
        return Err(bad_request(format!(
            "invalid mode '{mode}': expected rule or llm"
        )));
    }
    let fact_mode = req.fact_write.into();
    let assertions =
        extraction_assertions(req.fact_assertions, fact_mode, req.auto_save).map_err(http_error)?;
    memvault_core::models::parse_optional_stamp(req.occurred_at.as_deref(), "occurred_at")
        .map_err(|e| {
            http_error(MemVaultError::InvalidInput(
                e.replace("RFC3339", "RFC 3339"),
            ))
        })?;
    // 带覆盖面记账:rule 模式返回四桶计数,与 CLI/MCP 对齐,避免"偷偷丢段"。
    // llm 模式没有逐行覆盖率概念,coverage 为 null——除非降级到 rule(见下)。
    // LLM 契约(llm_extractor.rs trait doc):抽取失败必须非致命,降级到
    // 规则抽取而不是把整段输入静默丢掉。降级如实上报:fallback_used +
    // fallback_reason + coverage,绝不假装是干净的 llm 结果。
    let rule_outcome = || {
        let outcome = Extractor::extract_with_coverage(&req.text);
        let cov = outcome.coverage;
        let coverage_json = serde_json::json!({
            "input_lines": cov.input_lines,
            "empty_lines": cov.empty_lines,
            "extracted_lines": cov.extracted_lines,
            "no_signal_lines": cov.no_signal_lines,
        });
        (outcome.memories, Some(coverage_json))
    };
    let (extracted, coverage_json, fallback_used, fallback_reason): (
        Vec<memvault_core::extractor::ExtractedMemory>,
        Option<serde_json::Value>,
        bool,
        Option<String>,
    ) = match mode {
        "llm" => {
            // Lazy holder: probes the environment on first use and re-probes
            // after failures — see LazyLlmExtractor.
            let llm = state.llm_extractor.get().await;
            match llm.as_deref() {
                None => {
                    let reason =
                        "no_llm_extractor_configured: set MEMVAULT_LLM_EXTRACTION_PROVIDER \
                                  (and MEMVAULT_LLM_EXTRACTION_API_KEY / _MODEL as needed); \
                                  fell back to rule-based extraction"
                            .to_string();
                    warn!(%reason, "llm extraction unavailable");
                    let (extracted, coverage_json) = rule_outcome();
                    (extracted, coverage_json, true, Some(reason))
                }
                Some(llm) => {
                    let mut context = format!("User: {}", req.text);
                    if let Some(assistant_text) = req
                        .assistant_text
                        .as_deref()
                        .filter(|t| !t.trim().is_empty())
                    {
                        context.push_str("\nAssistant: ");
                        context.push_str(assistant_text);
                    }

                    match llm.extract(&context).await {
                        Ok(extracted) => (extracted, None, false, None),
                        Err(e) => {
                            let reason = format!("llm_extraction_error: {e}");
                            warn!(error = %e, "llm extraction failed; falling back to rule-based");
                            let (extracted, coverage_json) = rule_outcome();
                            (extracted, coverage_json, true, Some(reason))
                        }
                    }
                }
            }
        }
        _ => {
            let (extracted, coverage_json) = rule_outcome();
            (extracted, coverage_json, false, None)
        }
    };
    // Audit trail: a save that came out of the llm-requested-but-degraded
    // path must be distinguishable from an intentional rule-based call.
    let method = if fallback_used {
        "llm_fallback_rule"
    } else {
        mode
    };

    if assertions
        .as_ref()
        .is_some_and(|items| items.len() != extracted.len())
    {
        return Err(bad_request("fact_assertions must have exactly one entry per extracted item (null for no assertion)".into()));
    }
    let memories: Vec<serde_json::Value> = extracted
        .iter()
        .enumerate()
        .map(|(i, item)| {
            let mut json = extracted_memory_to_json(item);
            if let Some(assertions) = &assertions {
                json["fact_assertion"] = serde_json::json!(assertions[i]);
            }
            json
        })
        .collect();

    // Preserve the legacy origin label; only an exact match to the separately
    // authenticated actor can carry identity verification (never admin alone).
    let source = SourceAgent {
        id: req
            .source_id
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "dashboard".to_string()),
        agent_type: "web-dashboard".to_string(),
        session_id: None,
    };
    let service = state.write_service();
    let reports = if req.auto_save {
        let memories = extraction_memories(
            &extracted,
            &source,
            method,
            req.occurred_at.as_deref(),
            assertions.as_deref(),
            fact_mode,
        )
        .map_err(http_error)?;
        service
            .save_batch(memories, &actor, fact_mode)
            .await
            .map_err(http_error)?
    } else {
        Vec::new()
    };
    let saved_ids: Vec<_> = reports
        .iter()
        .map(|r| r.memory().map(|m| m.id.clone()))
        .collect();
    let writes: Vec<_> = reports.iter().map(|r| r.to_json()).collect();
    let mut relations = None;
    if mode == "llm"
        && !fallback_used
        && !reports.iter().any(|r| r.refused())
        && let Some(target) = reports.first()
    {
        let mut context = format!("User: {}", req.text);
        if let Some(text) = req
            .assistant_text
            .as_deref()
            .filter(|t| !t.trim().is_empty())
        {
            context.push_str("\nAssistant: ");
            context.push_str(text);
        }
        relations = service
            .process_relations(&state.llm_extractor, &context, &source, target)
            .await;
    }

    // Extracting without saving is a deliberate API contract, but returning
    // candidates with an empty `saved_ids` used to look like success to
    // integrations that forgot `auto_save=true`. Make the omission explicit
    // without changing the default (callers still opt in to persistence).
    let warning = (!req.auto_save && !extracted.is_empty()).then_some(
        "auto_save=false: extracted memories were returned but not persisted; \
         replay with auto_save=true or save them explicitly",
    );

    let result = serde_json::json!({
        "memories": memories,
        "coverage": coverage_json,
        "saved_ids": saved_ids,
        "writes": writes,
        "relations": relations,
        "fallback_used": fallback_used,
        "fallback_reason": fallback_reason,
        "warning": warning,
    });
    if let Some(refused) = reports.iter().find(|r| r.refused()) {
        let status = if refused.unsupported() {
            StatusCode::BAD_REQUEST
        } else {
            StatusCode::CONFLICT
        };
        return Ok((
            status,
            Json(ApiResponse {
                ok: false,
                data: Some(result),
                error: Some(refused.reason().unwrap_or(refused.status()).to_string()),
            }),
        ));
    }
    Ok((StatusCode::OK, ApiResponse::success(result)))
}

#[derive(Serialize)]
struct DashboardLayers {
    l0: usize,
    l1: usize,
    l2: usize,
    l3: usize,
}

#[derive(Serialize)]
struct DashboardStats {
    total: usize,
    must_count: usize,
    reference_count: usize,
    reviewed_count: usize,
    agents: Vec<String>,
    namespaces: Vec<String>,
    layers: DashboardLayers,
    skills: usize,
}

/// Aggregate stats for the Web Dashboard (aligns with the desktop view it replaces).
async fn get_dashboard_stats(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, (StatusCode, Json<ApiResponse<()>>)> {
    authenticate_admin(&state, &headers)?;

    let all = state.store.list(None, 10000, 0).await.map_err(http_error)?;

    let total = all.len();
    let must_count = all.iter().filter(|m| m.priority == Priority::Must).count();
    let reference_count = all
        .iter()
        .filter(|m| m.priority == Priority::Reference)
        .count();
    let reviewed_count = all.iter().filter(|m| m.human_reviewed).count();
    // Count by declared type, not by `skill_meta` presence — the two agree
    // today (skill_meta is only written for real skills, and the update path
    // clears it on type changes), but `memory_type` is the canonical field.
    let skills = all
        .iter()
        .filter(|m| m.memory_type == MemoryType::Skill)
        .count();

    let layers = DashboardLayers {
        l0: all.iter().filter(|m| m.layer == MemoryLayer::L0).count(),
        l1: all.iter().filter(|m| m.layer == MemoryLayer::L1).count(),
        l2: all.iter().filter(|m| m.layer == MemoryLayer::L2).count(),
        l3: all.iter().filter(|m| m.layer == MemoryLayer::L3).count(),
    };

    let mut agents: Vec<String> = all.iter().map(|m| m.source_agent.id.clone()).collect();
    agents.sort();
    agents.dedup();

    let mut namespaces: Vec<String> = all.iter().map(|m| m.namespace.clone()).collect();
    namespaces.sort();
    namespaces.dedup();

    Ok(ApiResponse::success(DashboardStats {
        total,
        must_count,
        reference_count,
        reviewed_count,
        agents,
        namespaces,
        layers,
        skills,
    }))
}

async fn run_dedup(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, (StatusCode, Json<ApiResponse<()>>)> {
    authenticate_admin(&state, &headers)?;

    let dedup = Deduplicator::new(state.store, None);
    let result = dedup.scan(None).await.map_err(http_error)?;
    Ok(ApiResponse::success(serde_json::json!({
        "unique": result.unique_count,
        "duplicates": result.duplicates.len(),
    })))
}

async fn run_decay(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, (StatusCode, Json<ApiResponse<()>>)> {
    authenticate_admin(&state, &headers)?;

    let compliance = state.compliance.clone();
    let mut dm = DecayManager::new(state.store.clone(), DecayConfig::default());
    let mut fm = ForgetManager::new(state.store, ForgetConfig::default());
    if let Some(compliance) = compliance {
        dm = dm.with_compliance(compliance.clone());
        fm = fm.with_compliance(compliance);
    }
    dm = dm.with_forget(Arc::new(fm));
    let report = dm.run_decay().await.map_err(http_error)?;
    Ok(ApiResponse::success(serde_json::json!({
        "updated": report.updated,
        "archived": report.archived,
        "expired_archived": report.expired_archived,
        "contradicted": report.contradicted,
        "harmful_flagged": report.harmful_flagged,
        "auto_forgotten": report.auto_forgotten,
    })))
}

#[derive(Deserialize, Default)]
struct ForgetRequest {
    /// Single memory id. Mutually exclusive with the criteria fields below
    /// — when set, every criteria field is ignored.
    id: Option<String>,
    /// Explicit id list pinning the erasure to EXACTLY these memories. The
    /// dashboard's bulk/auto-forget execute path sends the set the operator
    /// previewed and confirmed; without it the server re-evaluates the
    /// criteria at execute time and the matched set may have drifted since
    /// the preview (TOCTOU, C13) — erasing memories nobody confirmed. Like
    /// `id`, when set the criteria fields are ignored.
    ids: Option<Vec<String>>,
    namespace_prefix: Option<String>,
    namespace: Option<String>,
    agent_id: Option<String>,
    tag: Option<String>,
    r#type: Option<String>,
    before_days: Option<i64>,
    /// Matches `Memory.archived_at` — "archived more than N days ago". This
    /// is the same criterion the auto-forget sweep uses internally; set
    /// this (with `namespace_prefix: "archived:"`) to preview/run that
    /// sweep on demand from the dashboard without waiting for
    /// `MEMVAULT_FORGET_AUTO_ENABLED`'s background trigger.
    archived_before_days: Option<i64>,
    #[serde(default)]
    allow_must: bool,
    reason: Option<String>,
    /// Preview without purging. Defaults to `true` — forgetting is
    /// irreversible, so a caller must explicitly set this to `false` to
    /// execute.
    dry_run: Option<bool>,
}

/// Permanently erase (GDPR-style) one memory by id, or a bulk set matched
/// by criteria. Unlike `DELETE /api/memories/:id` (soft delete — a
/// `memory_history` snapshot survives forever and is restorable via
/// `/api/checkpoints/.../restore`), this also purges history snapshots and
/// any orphaned `compliance_events` rows, leaving only a content-hash audit
/// entry in `forgotten_log`.
async fn forget_memories(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<ForgetRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<ApiResponse<()>>)> {
    authenticate_admin(&state, &headers)?;

    // A misspelled or invented `type` must fail closed with a 400, never
    // silently degrade to "match all types" — that used to turn a single
    // typo into a full-namespace purge (H2).
    let memory_type = match req.r#type.as_deref() {
        None => None,
        Some(t) => match t.to_lowercase().as_str() {
            "preference" => Some(MemoryType::Preference),
            "fact" => Some(MemoryType::Fact),
            "episode" => Some(MemoryType::Episode),
            "entity" => Some(MemoryType::Entity),
            "skill" => Some(MemoryType::Skill),
            _ => {
                return Err((
                    StatusCode::BAD_REQUEST,
                    Json(ApiResponse {
                        ok: false,
                        data: None,
                        error: Some(format!(
                            "invalid type '{t}' — expected preference, fact, episode, entity, or skill"
                        )),
                    }),
                ));
            }
        },
    };

    let dry_run = req.dry_run.unwrap_or(true);
    let scope = if req.id.is_some() {
        ForgetScope::Manual
    } else {
        ForgetScope::Bulk
    };
    let pinned_ids = req.ids.unwrap_or_default();
    let criteria = ForgetCriteria {
        ids: req.id.into_iter().chain(pinned_ids).collect(),
        namespace: req.namespace,
        namespace_prefix: req.namespace_prefix,
        source_agent_id: req.agent_id,
        tag: req.tag,
        memory_type,
        updated_before: req
            .before_days
            .map(|d| chrono::Utc::now() - chrono::Duration::days(d)),
        archived_before: req
            .archived_before_days
            .map(|d| chrono::Utc::now() - chrono::Duration::days(d)),
    };
    let opts = ForgetOptions {
        scope,
        allow_must: req.allow_must,
        allow_shared: true,
        confirmed: !dry_run,
        reason: req.reason,
        requested_by: "rest:admin".to_string(),
    };

    let mut fm = ForgetManager::new(state.store.clone(), ForgetConfig::default());
    if let Some(compliance) = state.compliance.clone() {
        fm = fm.with_compliance(compliance);
    }

    if dry_run {
        let preview = fm.preview(&criteria, &opts).await.map_err(http_error)?;
        Ok(ApiResponse::success(serde_json::json!({
            "dry_run": true,
            "matched": preview.matched.iter().map(|c| serde_json::json!({
                "id": c.id,
                "namespace": c.namespace,
                "content_preview": c.content_preview,
            })).collect::<Vec<_>>(),
            "excluded": preview.excluded.iter().map(|c| serde_json::json!({
                "id": c.id,
                "reason": format!("{:?}", c.excluded_reason),
            })).collect::<Vec<_>>(),
        })))
    } else {
        let report = fm.execute(&criteria, &opts).await.map_err(http_error)?;
        Ok(ApiResponse::success(serde_json::json!({
            "dry_run": false,
            "purged": report.purged,
            // Matched but skipped (e.g. Must-protected without allow_must)
            // — without this, a single-id forget against a protected
            // memory looks like a silent no-op.
            "excluded": report.excluded,
            "failed": report.failed,
            "compliance_rows_purged": report.compliance_rows_purged,
        })))
    }
}

#[derive(Deserialize)]
struct ForgottenLogQuery {
    memory_id: Option<String>,
    #[serde(default = "default_forgotten_log_limit")]
    limit: usize,
}
fn default_forgotten_log_limit() -> usize {
    50
}

/// Audit trail for the forget feature — who erased what, when, why. Never
/// contains the erased content itself, only a content hash.
async fn get_forgotten_log(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<ForgottenLogQuery>,
) -> Result<impl IntoResponse, (StatusCode, Json<ApiResponse<()>>)> {
    authenticate_admin(&state, &headers)?;
    let entries = state
        .store
        .list_forgotten_log(params.memory_id.as_deref(), params.limit)
        .await
        .map_err(http_error)?;
    Ok(ApiResponse::success(entries))
}

/// Current auto-forget configuration (read fresh from `MEMVAULT_FORGET_*`
/// env vars, same as every other handler's `ForgetConfig::default()`) — so
/// the dashboard can show whether the background sweep is enabled and what
/// retention it would use, without guessing.
async fn get_forget_config(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, (StatusCode, Json<ApiResponse<()>>)> {
    authenticate_admin(&state, &headers)?;
    let config = ForgetConfig::default();
    Ok(ApiResponse::success(serde_json::json!({
        "auto_forget_enabled": config.auto_forget_enabled,
        "archived_retention_days": config.archived_retention_days,
        "must_exempt": config.must_exempt,
        "shared_exempt_from_auto": config.shared_exempt_from_auto,
    })))
}

#[derive(Deserialize, Default)]
struct PromoteRequest {
    namespace: Option<String>,
    min_l1: Option<usize>,
    min_l2: Option<usize>,
}

/// Which features degrade without an embedding provider configured — cheap,
/// no store access, instant (no `Doctor`-style scan needed).
async fn get_capabilities(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, (StatusCode, Json<ApiResponse<()>>)> {
    authenticate_admin(&state, &headers)?;

    let report = memvault_core::capabilities::capability_report(&state.embedder.try_get().await);
    Ok(ApiResponse::success(report))
}

#[derive(Serialize)]
struct StorageBackendResponse {
    backend: &'static str,
}

/// Which `MemoryStore` implementation is active — cheap, no store access.
/// The only place this distinction is otherwise visible to a client is an
/// error message from a sqlite-only endpoint (backup/checkpoints/restore)
/// after the fact; this lets the dashboard show it up front instead.
async fn get_storage_backend(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, (StatusCode, Json<ApiResponse<()>>)> {
    authenticate_admin(&state, &headers)?;

    let backend = if state.sqlite_store.is_some() {
        "sqlite"
    } else {
        "markdown"
    };
    Ok(ApiResponse::success(StorageBackendResponse { backend }))
}

/// Full read-only hygiene scan (dangling supersede/lesson pointers, stale
/// unarchived memories, live contradictions, near-duplicates, review
/// backlog, skills flagged for revision). Deterministic, no writes — but an
/// O(n) scan over the whole store, so it's a button the dashboard triggers
/// on demand rather than something polled on every page load.
async fn run_doctor(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, (StatusCode, Json<ApiResponse<()>>)> {
    authenticate_admin(&state, &headers)?;

    let report = Doctor::new(state.store).run().await.map_err(http_error)?;
    Ok(ApiResponse::success(report))
}

// --- Cold-start cross-agent memory import ---
//
// Wraps `memvault_core::agent_import` (same module the `memvault-cli import-agent`
// CLI command uses) for the dashboard. Detection reads files on *this
// server's* local filesystem — meaningful only when the dashboard is
// pointed at a `memvault-mcp` running on the same machine as the agent
// being imported from, same trust boundary as `/api/backup`.

#[derive(Deserialize)]
struct AgentImportRequest {
    agent: String,
    path: Option<String>,
    namespace: Option<String>,
    // Omitted by legacy callers to import all; an explicit selection never does.
    candidate_ids: Option<Vec<String>>,
}

fn prepare_agent_import_memory(mem: &mut Memory, agent_key: &str, namespace: Option<&str>) {
    mem.namespace = canonical_project_namespace(namespace.unwrap_or(&mem.namespace)).into_owned();
    // Use the same ID after re-parsing, regardless of file enumeration order.
    // Persist it as the memory ID so later previews still recognize the import
    // after editing the saved text or when it falls outside the dedup window.
    let identity = serde_json::json!([
        agent_key,
        mem.namespace,
        mem.memory_type,
        mem.content,
        mem.instruction
    ]);
    mem.id = format!(
        "agent-import-v1-{}",
        memvault_core::forget::content_fingerprint(&identity.to_string())
    );
}

async fn agent_import_already_saved(
    store: &dyn MemoryStore,
    dedup: &Deduplicator,
    mem: &Memory,
) -> memvault_core::error::Result<bool> {
    match store.get(&mem.id).await {
        Ok(_) => Ok(true),
        Err(MemVaultError::NotFound(_)) => Ok(dedup
            .check_duplicate(&mem.content, Some(&mem.namespace))
            .await?
            .is_some()),
        Err(err) => Err(err),
    }
}

type AdapterAndSource = (
    Box<dyn AgentMemorySource>,
    memvault_core::agent_import::DetectedSource,
);

/// Resolve `req.agent` to its adapter and run detection. Shared by preview/run.
fn detect_for_agent(
    req: &AgentImportRequest,
) -> Result<AdapterAndSource, (StatusCode, Json<ApiResponse<()>>)> {
    let adapter = memvault_core::agent_import::all_adapters()
        .into_iter()
        .find(|a| a.agent_key().eq_ignore_ascii_case(&req.agent))
        .ok_or_else(|| bad_request(format!("unknown agent: {}", req.agent)))?;

    let home = memvault_core::env_file::user_home().unwrap_or_else(|| PathBuf::from("."));
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));

    // A caller-supplied `path` bypasses the adapter's default (home-relative)
    // detection and reads files as the server user. `MEMVAULT_IMPORT_ROOTS`
    // is the opt-in hard boundary for that override.
    let override_path = match req.path.as_ref().map(PathBuf::from) {
        Some(p) => {
            let roots: Vec<PathBuf> = std::env::var("MEMVAULT_IMPORT_ROOTS")
                .map(|raw| std::env::split_paths(&raw).collect())
                .unwrap_or_default();
            Some(confine_import_path(&p, &roots).map_err(bad_request)?)
        }
        None => None,
    };

    let detected = adapter
        .detect(&home, &cwd, override_path.as_deref())
        .ok_or_else(|| {
            bad_request(format!(
                "{}: not detected on this machine (pass `path` to point at a memory file/dir manually)",
                adapter.display_name()
            ))
        })?;
    Ok((adapter, detected))
}

/// Canonicalize a caller-supplied agent-import `path` and, when `roots` is
/// non-empty, require it to live under one of them.
///
/// `roots` comes from `MEMVAULT_IMPORT_ROOTS` (path-list, `:`-separated on
/// unix). Empty → the override is allowed (the endpoint is admin-gated; this
/// is the opt-in confinement). Non-empty → a path outside every root is
/// rejected, so a leaked/over-broad admin credential cannot aim the importer
/// at arbitrary readable files. Canonicalization also resolves `..` and
/// symlinks, so a path that only *lexically* starts inside a root but escapes
/// via `..` is rejected.
fn confine_import_path(path: &std::path::Path, roots: &[PathBuf]) -> Result<PathBuf, String> {
    let canonical = std::fs::canonicalize(path)
        .map_err(|e| format!("invalid import path {}: {e}", path.display()))?;
    if roots.is_empty() {
        return Ok(canonical);
    }
    for root in roots {
        if let Ok(root_canon) = std::fs::canonicalize(root)
            && canonical.starts_with(&root_canon)
        {
            return Ok(canonical);
        }
    }
    Err(format!(
        "import path {} is outside MEMVAULT_IMPORT_ROOTS",
        canonical.display()
    ))
}

fn skipped_files_json(files_skipped: &[(PathBuf, String)]) -> Vec<serde_json::Value> {
    files_skipped
        .iter()
        .map(|(p, reason)| serde_json::json!({ "path": p.display().to_string(), "reason": reason }))
        .collect()
}

/// Probe every known agent's default locations; read-only, no parsing, no writes.
async fn agent_import_scan(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, (StatusCode, Json<ApiResponse<()>>)> {
    authenticate_admin(&state, &headers)?;

    let home = memvault_core::env_file::user_home().unwrap_or_else(|| PathBuf::from("."));
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));

    let results: Vec<serde_json::Value> = memvault_core::agent_import::all_adapters()
        .iter()
        .map(|adapter| {
            let detected = adapter.detect(&home, &cwd, None);
            serde_json::json!({
                "agent_key": adapter.agent_key(),
                "display_name": adapter.display_name(),
                "found": detected.is_some(),
                "paths": detected
                    .map(|d| d.paths.iter().map(|p| p.display().to_string()).collect::<Vec<_>>())
                    .unwrap_or_default(),
            })
        })
        .collect();

    Ok(ApiResponse::success(results))
}

/// Detect + parse + dedup-check one agent's memory files. Never writes.
async fn agent_import_preview(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<AgentImportRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<ApiResponse<()>>)> {
    authenticate_admin(&state, &headers)?;

    let (adapter, detected) = detect_for_agent(&req)?;
    let outcome = adapter.parse(&detected);
    let dedup = Deduplicator::new(state.store.clone(), state.embedder.try_get().await);

    let mut candidates = Vec::new();
    let mut seen = HashSet::new();
    for c in outcome.candidates {
        let mut mem = c.memory;
        prepare_agent_import_memory(&mut mem, adapter.agent_key(), req.namespace.as_deref());
        if !seen.insert(mem.id.clone())
            || agent_import_already_saved(state.store.as_ref(), &dedup, &mem)
                .await
                .map_err(http_error)?
        {
            continue;
        }
        candidates.push(serde_json::json!({
            "candidate_id": mem.id,
            "content": mem.content,
            "instruction": mem.instruction,
            // serde wire casing, consistent with memory_to_json
            "type": mem.memory_type,
            "priority": mem.priority,
            "tags": mem.tags,
            "confidence": mem.confidence,
            "namespace": mem.namespace,
            "raw_excerpt": c.raw_excerpt,
            "parse_confidence": format!("{:?}", c.confidence),
        }));
    }

    Ok(ApiResponse::success(serde_json::json!({
        "agent_key": adapter.agent_key(),
        "display_name": adapter.display_name(),
        "files_scanned": outcome.files_scanned,
        "files_skipped": skipped_files_json(&outcome.files_skipped),
        "candidates": candidates,
    })))
}

/// Detect + parse + dedup-check + save. Duplicates are skipped; everything
/// else lands at `priority=Reference`, `human_reviewed=false` — same trust
/// boundary as `import-skills`/`extract`, and there is deliberately no
/// `approve` param here (the CLI's `--approve` bypass is for the machine's
/// own operator, not exposed over the web).
async fn agent_import_run(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<AgentImportRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<ApiResponse<()>>)> {
    authenticate_admin(&state, &headers)?;

    let (adapter, detected) = detect_for_agent(&req)?;
    let outcome = adapter.parse(&detected);
    let mut requested = req
        .candidate_ids
        .map(|ids| ids.into_iter().collect::<HashSet<_>>());
    if requested.as_ref().is_some_and(HashSet::is_empty) {
        return Err(bad_request("select at least one import candidate".into()));
    }

    let mut to_import = Vec::new();
    for c in outcome.candidates {
        let mut mem = c.memory;
        prepare_agent_import_memory(&mut mem, adapter.agent_key(), req.namespace.as_deref());
        if requested.as_mut().is_none_or(|ids| ids.remove(&mem.id)) {
            to_import.push(mem);
        }
    }
    // Validate every selected ID before writing anything if files changed since preview.
    if requested.is_some_and(|ids| !ids.is_empty()) {
        return Err(bad_request(
            "import candidates changed; preview the source again".into(),
        ));
    }

    let dedup = Deduplicator::new(state.store.clone(), state.embedder.try_get().await);
    let mut imported = Vec::new();
    let mut processed_candidate_ids = Vec::new();
    let mut duplicates_skipped = 0usize;
    for mut mem in to_import {
        processed_candidate_ids.push(mem.id.clone());
        if agent_import_already_saved(state.store.as_ref(), &dedup, &mem)
            .await
            .map_err(http_error)?
        {
            duplicates_skipped += 1;
            continue;
        }
        // The adapters mark human-authored source files `ai_generated=false`.
        // That flag is also the `is_trusted()` bypass for the review gate, so
        // this admin endpoint (which has no approve parameter) must force the
        // imported bytes back to an unreviewed draft.
        mem.human_reviewed = false;
        mem.ai_generated = true;
        let saved = state.store.save(mem).await.map_err(http_error)?;
        metrics::counter!("memvault_memories_saved_total").increment(1);
        imported.push(serde_json::json!({ "id": saved.id, "content": saved.content }));
    }

    if !imported.is_empty() {
        spawn_post_import_backfill(&state);
    }

    Ok(ApiResponse::success(serde_json::json!({
        "agent_key": adapter.agent_key(),
        "display_name": adapter.display_name(),
        "files_scanned": outcome.files_scanned,
        "files_skipped": skipped_files_json(&outcome.files_skipped),
        "imported": imported,
        "processed_candidate_ids": processed_candidate_ids,
        "duplicates_skipped": duplicates_skipped,
    })))
}

// --- Export / Import ---
//
// One-shot, in-memory (no chunking/streaming) — same 100k-row cap as
// `Exporter`/`Importer` elsewhere. Fine for the vault sizes this tool
// targets; a very large vault would need a streaming variant, not built
// here.

fn default_export_format() -> String {
    "json".to_string()
}

#[derive(Deserialize)]
struct ExportQuery {
    #[serde(default = "default_export_format")]
    format: String,
    namespace: Option<String>,
}

/// `format=json` → `{"format":"json","content":"<json text>"}` (the exact
/// bytes `POST /api/import` with `format=json` expects back).
/// `format=markdown` → `{"format":"markdown","files":[{filename,content}]}`
/// (one file per memory, YAML-frontmatter format `Importer::parse_markdown` reads).
async fn export_memories(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<ExportQuery>,
) -> Result<impl IntoResponse, (StatusCode, Json<ApiResponse<()>>)> {
    authenticate_admin(&state, &headers)?;

    let exporter = memvault_core::io::Exporter::new(state.store);
    match params.format.as_str() {
        "markdown" | "md" => {
            let files = exporter
                .export_markdown(params.namespace.as_deref())
                .await
                .map_err(http_error)?;
            let files_json: Vec<_> = files
                .into_iter()
                .map(|(filename, content)| serde_json::json!({ "filename": filename, "content": content }))
                .collect();
            Ok(ApiResponse::success(
                serde_json::json!({ "format": "markdown", "files": files_json }),
            ))
        }
        _ => {
            let content = exporter
                .export_json(params.namespace.as_deref())
                .await
                .map_err(http_error)?;
            Ok(ApiResponse::success(
                serde_json::json!({ "format": "json", "content": content }),
            ))
        }
    }
}

#[derive(Deserialize)]
struct ImportFileInput {
    filename: String,
    content: String,
}

#[derive(Deserialize)]
struct ImportRequest {
    format: String,
    /// Required for `format=json` — the exact text `export` returned.
    content: Option<String>,
    /// Required for `format=markdown` — one entry per exported `.md` file.
    files: Option<Vec<ImportFileInput>>,
}

/// A single bad markdown file is reported in `skipped`, not a hard failure
/// for the whole batch — same "never silently drop, never all-or-nothing"
/// stance as `agent_import`/`extract`.
/// Imports write through the raw store, bypassing the router's embed-on-save
/// path, so freshly imported memories land vectorless and semantic search
/// misses them until the next server start. Kick the shared backfill (the
/// same one `run_rest_server` runs at startup) so they become searchable
/// without a restart. A no-op when the embedder is off — `get()` returns
/// `None` for a fixed-off/rate-limited provider — and deduped against a
/// concurrently running backfill by `state.backfill_guard`.
fn spawn_post_import_backfill(state: &AppState) {
    let store = state.store.clone();
    let embedder = state.embedder.clone();
    let guard = state.backfill_guard.clone();
    tokio::spawn(async move {
        if let Some(provider) = embedder.get().await {
            MemoryRouter::spawn_embedding_backfill(store, provider, guard);
        }
    });
}

async fn import_memories(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<ImportRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<ApiResponse<()>>)> {
    authenticate_admin(&state, &headers)?;

    match req.format.as_str() {
        "markdown" | "md" => {
            let files = req
                .files
                .ok_or_else(|| bad_request("markdown import requires `files`".to_string()))?;
            let mut imported = 0usize;
            let mut skipped = Vec::new();
            let importer = memvault_core::io::Importer::new(state.store.clone());
            for f in files {
                // Markdown import is a file-origin path too: apply the vault's
                // `MEMVAULT_MARKDOWN_TRUST_MODE` policy (owned by default,
                // quarantine strips upward trust claims). JSON import stays a
                // lossless backup/restore path and keeps its trust metadata.
                match importer.prepare_markdown(&f.content) {
                    Ok(mem) => match state.store.get(&mem.id).await {
                        Ok(_) => skipped.push(serde_json::json!({
                            "filename": f.filename,
                            "reason": "already exists"
                        })),
                        Err(MemVaultError::NotFound(_)) => {
                            state.store.save(mem).await.map_err(http_error)?;
                            imported += 1;
                        }
                        Err(e) => return Err(http_error(e)),
                    },
                    Err(e) => skipped.push(
                        serde_json::json!({ "filename": f.filename, "reason": e.to_string() }),
                    ),
                }
            }
            if imported > 0 {
                spawn_post_import_backfill(&state);
            }
            Ok(ApiResponse::success(
                serde_json::json!({ "imported": imported, "skipped": skipped }),
            ))
        }
        _ => {
            let content = req
                .content
                .ok_or_else(|| bad_request("json import requires `content`".to_string()))?;
            let importer = memvault_core::io::Importer::new(state.store.clone());
            let report = importer.import_json(&content).await.map_err(http_error)?;
            let skipped: Vec<serde_json::Value> = report
                .skipped
                .iter()
                .map(|id| serde_json::json!({ "filename": id, "reason": "already exists" }))
                .collect();
            if report.imported > 0 {
                spawn_post_import_backfill(&state);
            }
            Ok(ApiResponse::success(
                serde_json::json!({ "imported": report.imported, "skipped": skipped }),
            ))
        }
    }
}

/// Point-in-time SQLite snapshot (`VACUUM INTO`, safe against a live
/// WAL-mode DB) streamed back as a file download. Writes to a scratch temp
/// path on *this server's* filesystem and deletes it immediately after
/// reading it back — never left on disk, no accumulating backups dir to
/// manage.
async fn create_backup(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, (StatusCode, Json<ApiResponse<()>>)> {
    authenticate_admin(&state, &headers)?;

    let sqlite = require_sqlite(&state)?;
    let dest = std::env::temp_dir().join(format!("memvault-backup-{}.db", Uuid::new_v4().simple()));
    sqlite.backup_to(&dest).await.map_err(http_error)?;

    let bytes = tokio::fs::read(&dest).await.map_err(|e| {
        http_error(MemVaultError::Storage(format!(
            "failed to read backup file: {e}"
        )))
    })?;
    let _ = tokio::fs::remove_file(&dest).await;

    let filename = format!(
        "memvault-backup-{}.db",
        chrono::Utc::now().format("%Y%m%dT%H%M%SZ")
    );
    let content_disposition =
        HeaderValue::from_str(&format!("attachment; filename=\"{filename}\""))
            .map_err(|e| http_error(MemVaultError::Storage(e.to_string())))?;

    let mut resp_headers = HeaderMap::new();
    resp_headers.insert(
        axum::http::header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    resp_headers.insert(axum::http::header::CONTENT_DISPOSITION, content_disposition);

    Ok((resp_headers, bytes))
}

// --- Checkpoints / Restore ---

#[derive(Deserialize)]
struct CheckpointsQuery {
    #[serde(default = "default_checkpoints_limit")]
    limit: usize,
}
fn default_checkpoints_limit() -> usize {
    20
}

/// Recent edit history across the whole store (most recent first).
async fn list_all_checkpoints(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<CheckpointsQuery>,
) -> Result<impl IntoResponse, (StatusCode, Json<ApiResponse<()>>)> {
    authenticate_admin(&state, &headers)?;
    let entries = require_sqlite(&state)?
        .list_checkpoints(None, params.limit)
        .await
        .map_err(http_error)?;
    Ok(ApiResponse::success(entries))
}

/// Edit history for one memory (most recent first).
async fn list_memory_checkpoints(
    State(state): State<AppState>,
    headers: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
    Query(params): Query<CheckpointsQuery>,
) -> Result<impl IntoResponse, (StatusCode, Json<ApiResponse<()>>)> {
    authenticate_admin(&state, &headers)?;
    let entries = require_sqlite(&state)?
        .list_checkpoints(Some(&id), params.limit)
        .await
        .map_err(http_error)?;
    Ok(ApiResponse::success(entries))
}

/// Revert to a prior snapshot. Targeted by `history_id` (not `memory_id`) —
/// the revert itself is captured as a new history entry, so "undo the undo"
/// stays possible.
async fn restore_checkpoint(
    State(state): State<AppState>,
    headers: HeaderMap,
    axum::extract::Path(history_id): axum::extract::Path<i64>,
) -> Result<impl IntoResponse, (StatusCode, Json<ApiResponse<()>>)> {
    authenticate_admin(&state, &headers)?;
    let restored = require_sqlite(&state)?
        .restore_checkpoint(history_id)
        .await
        .map_err(http_error)?;
    Ok(ApiResponse::success(memory_to_json(&restored)))
}

// --- SOP skill import ---

fn default_sop_fallback_title() -> String {
    "imported-sop".to_string()
}

#[derive(Deserialize)]
struct ImportSkillsRequest {
    markdown: String,
    #[serde(default = "default_sop_fallback_title")]
    fallback_title: String,
    #[serde(default = "default_global")]
    namespace: String,
    /// Mark imported skills as human-reviewed (skip the inbox). Default false.
    #[serde(default)]
    approve: bool,
}

/// Bulk skill onboarding from a Markdown SOP document — same parser/shape
/// as the MCP `import_skills` tool (`sop::parse_sops`), ported 1:1 for the
/// dashboard rather than reimplemented.
async fn import_skills(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<ImportSkillsRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<ApiResponse<()>>)> {
    authenticate_admin(&state, &headers)?;

    let parsed = memvault_core::sop::parse_sops(&req.markdown, &req.fallback_title);

    let mut imported = Vec::new();
    for skill in &parsed.skills {
        let mut mem = Memory::new(
            MemoryType::Skill,
            skill.title.clone(),
            Priority::Reference,
            SourceAgent {
                id: "dashboard".to_string(),
                agent_type: "importer".to_string(),
                session_id: None,
            },
        );
        mem.namespace = req.namespace.clone();
        mem.tags = vec!["imported-sop".to_string()];
        mem.human_reviewed = req.approve;
        mem.skill_meta = Some(memvault_core::models::SkillMeta {
            trigger: skill.trigger.clone(),
            steps: skill.steps.clone(),
            verification: skill.verification.clone(),
            version: 1,
        });
        let saved = state.store.save(mem).await.map_err(http_error)?;
        imported.push(serde_json::json!({
            "title": skill.title,
            "id": saved.id,
            "steps": skill.steps.len(),
        }));
    }

    if !imported.is_empty() {
        spawn_post_import_backfill(&state);
    }

    Ok(ApiResponse::success(serde_json::json!({
        "imported": imported,
        "skipped_no_steps": parsed.skipped_no_steps,
    })))
}

/// Read-only view of the agent registry (`agents.yaml` or the built-in
/// defaults) — injection rules per agent, for ops visibility. `api_key` is
/// never returned, not even hashed; only whether one is configured.
async fn list_agents(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, (StatusCode, Json<ApiResponse<()>>)> {
    authenticate_admin(&state, &headers)?;

    let profiles: Vec<serde_json::Value> = state
        .router
        .list_agent_profiles()
        .iter()
        .map(|p| {
            serde_json::json!({
                "id": p.id,
                "agent_type": p.agent_type,
                "description": p.description,
                "inject_rules": {
                    "max_memories": p.inject_rules.max_memories,
                    "token_budget": p.inject_rules.token_budget,
                    "priority_order": p.inject_rules.priority_order,
                    "namespace_filter": p.inject_rules.namespace_filter,
                    "exclude_types": p.inject_rules.exclude_types,
                },
                "has_api_key": p.api_key.is_some(),
            })
        })
        .collect();

    Ok(ApiResponse::success(profiles))
}

async fn run_promote(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Option<Json<PromoteRequest>>,
) -> Result<impl IntoResponse, (StatusCode, Json<ApiResponse<()>>)> {
    authenticate_admin(&state, &headers)?;

    // Dashboard's runPromote() and the MCP tool call this with no JSON body;
    // accept an absent body (defaults) instead of rejecting with a 415.
    let PromoteRequest {
        namespace,
        min_l1,
        min_l2,
    } = body.map(|Json(r)| r).unwrap_or_default();
    let _ = namespace; // promote pipeline currently scans all namespaces
    let config = PromoteConfig {
        min_l1_for_l2: min_l1.unwrap_or(3),
        min_l2_for_l3: min_l2.unwrap_or(2),
        ..PromoteConfig::default()
    };
    let promoter = Promoter::new(state.store, config);
    let result = promoter.run().await.map_err(http_error)?;
    metrics::counter!("memvault_promote_runs_total").increment(1);
    Ok(ApiResponse::success(serde_json::json!({
        "promoted_to_l2": result.promoted_to_l2,
        "promoted_to_l3": result.promoted_to_l3,
        "consolidated_facts": result.consolidated_facts,
        "merged_entities": result.merged_entities,
        "excluded": {
            "expired": result.excluded.expired,
            "pending_proposal": result.excluded.pending_proposal,
        },
        "source_ids_consumed": result.source_ids_consumed,
    })))
}

#[derive(Deserialize)]
struct ConfirmReadRequest {
    memory_ids: Vec<String>,
}

/// Relation triples attached to one memory (`supports` / `contradicts` /
/// `sourced_from` / ...). REST counterpart of the `relations` field MCP
/// `list_inbox` already ships — the review path needs them visible, not
/// just the search path (removed design doc §10.4).
async fn get_memory_relations(
    State(state): State<AppState>,
    headers: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Result<impl IntoResponse, (StatusCode, Json<ApiResponse<()>>)> {
    authenticate_admin(&state, &headers)?;

    let relations = memvault_core::relations::collect_relations(state.store.as_ref(), &id).await;
    Ok(ApiResponse::success(serde_json::json!(relations)))
}

/// Memory evidence chain (L0 trace rows a memory was distilled from) plus
/// its evidence profile. REST counterpart of the MCP `get_memory_evidence`
/// tool — grounds a memory in the original session text it came from.
async fn get_memory_evidence(
    State(state): State<AppState>,
    headers: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Result<impl IntoResponse, (StatusCode, Json<ApiResponse<()>>)> {
    authenticate_admin(&state, &headers)?;

    let evidence = memvault_core::evidence::trace_evidence_chain(state.store.as_ref(), &id)
        .await
        .map_err(http_error)?;
    let summary = memvault_core::evidence::evidence_summary(state.store.as_ref(), &id)
        .await
        .map_err(http_error)?;
    let evidence_json: Vec<serde_json::Value> = evidence
        .iter()
        .map(|m| {
            serde_json::json!({
                "id": m.id,
                "content": m.content,
                "identity_verified": m.identity_verified,
                "fact_assertion": m.fact_assertion,
                "fact_management": m.fact_management,
                "agent_type": m.source_agent.agent_type,
                "session_id": m.source_agent.session_id,
                "created_at": m.created_at,
                "tags": m.tags,
            })
        })
        .collect();
    Ok(ApiResponse::success(serde_json::json!({
        "memory_id": id,
        "evidence_count": evidence_json.len(),
        "evidence": evidence_json,
        "summary": {
            "supports": summary.supports,
            "contradicts": summary.contradicts,
            "sources": summary.sources,
        },
    })))
}

async fn confirm_read(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<ConfirmReadRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<ApiResponse<()>>)> {
    authenticate_admin(&state, &headers)?;

    let confirmed = state
        .router
        .confirm_read(&req.memory_ids)
        .await
        .map_err(http_error)?;
    Ok(ApiResponse::success(serde_json::json!({
        "confirmed": confirmed,
    })))
}

// --- Inbox handlers ---

#[derive(Deserialize)]
struct InboxQuery {
    namespace: Option<String>,
    #[serde(default = "default_50")]
    limit: usize,
    #[serde(default)]
    offset: usize,
}

fn default_50() -> usize {
    50
}

async fn list_inbox(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<InboxQuery>,
) -> Result<impl IntoResponse, (StatusCode, Json<ApiResponse<()>>)> {
    authenticate_admin(&state, &headers)?;

    let memories = state
        .store
        .list_pending(params.namespace.as_deref(), params.limit, params.offset)
        .await
        .map_err(http_error)?;

    let total = memories.len();
    // A pending edit proposal is indistinguishable from a near-duplicate draft
    // without its target: same namespace, near-identical content, both unreviewed.
    // The target's current text is attached here — as the MCP `list_inbox` tool
    // does — so the reviewer can diff in one call instead of a lookup per
    // proposal, and so the consequence of each action is stated rather than left
    // to the reviewer knowing the mechanism. See DESIGN.md §9.3.1.
    let mut output: Vec<serde_json::Value> = Vec::with_capacity(total);
    for m in &memories {
        let mut item = memory_to_json(m);
        if let Some(target_id) = m.proposes_supersede_of.as_deref() {
            // `get` errors rather than returning None, so `.ok()` is what turns
            // "the target was purged or forgotten" into a renderable absence.
            let target = state.store.get(target_id).await.ok();
            item["proposal"] = serde_json::json!({
                "target_id": target_id,
                "target_content": target.as_ref().map(|t| &t.content),
                "target_instruction": target.as_ref().and_then(|t| t.instruction.as_ref()),
                "target_still_live": target.as_ref().is_some_and(|t| t.superseded_by.is_none()),
                "on_approve": "the target is superseded by this memory",
                "on_reject": "this proposal is deleted; the target never changed",
                "on_withdraw": "the proposing agent may delete its own proposal before review; the target never changes",
            });
        }
        output.push(item);
    }

    Ok(ApiResponse::success(serde_json::json!({
        "memories": output,
        "total": total,
    })))
}

#[derive(Deserialize)]
struct InboxEditRequest {
    edited_content: Option<String>,
    edited_instruction: Option<String>,
}

async fn approve_memory(
    State(state): State<AppState>,
    headers: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Result<impl IntoResponse, (StatusCode, Json<ApiResponse<()>>)> {
    authenticate_admin(&state, &headers)?;

    // Routed through `proposal::approve` rather than flipping the flag inline, so
    // that approving a pending edit proposal also supersedes its target. Doing it
    // inline would leave two live near-identical memories and no record that one
    // was meant to replace the other.
    let outcome = memvault_core::proposal::approve(state.store.as_ref(), &id)
        .await
        .map_err(http_error)?;
    Ok(ApiResponse::success(serde_json::json!({
        "approved": outcome.approved_id(),
        // Present only when this approval consumed a proposal link, so the caller
        // can tell "a draft was approved" from "a memory was replaced".
        "superseded_target": outcome.superseded_target,
    })))
}

async fn reject_memory(
    State(state): State<AppState>,
    headers: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Result<impl IntoResponse, (StatusCode, Json<ApiResponse<()>>)> {
    authenticate_admin(&state, &headers)?;

    let mem = state.store.get(&id).await.map_err(http_error)?;
    if mem.human_reviewed {
        return Err(bad_request(format!(
            "memory {id} is already approved; use DELETE /api/memories/{id} instead"
        )));
    }
    state.store.delete(&id).await.map_err(http_error)?;
    Ok(ApiResponse::success(serde_json::json!({ "rejected": id })))
}

async fn edit_memory(
    State(state): State<AppState>,
    headers: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
    Json(req): Json<InboxEditRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<ApiResponse<()>>)> {
    authenticate_admin(&state, &headers)?;

    let mut mem = state.store.get(&id).await.map_err(http_error)?;
    if let Some(content) = req.edited_content {
        mem.content = content;
    }
    if let Some(instruction) = req.edited_instruction {
        mem.instruction = Some(instruction);
    }
    // `approve_memory` rather than `approve`: the reviewer's edits are already
    // applied to `mem`, and re-fetching would write a second `memory_history`
    // snapshot for one human decision — noise in the audit trail this depends on.
    let outcome = memvault_core::proposal::approve_memory(state.store.as_ref(), mem)
        .await
        .map_err(http_error)?;
    Ok(ApiResponse::success(serde_json::json!({
        "edited": outcome.approved_id(),
        "superseded_target": outcome.superseded_target,
    })))
}

// --- Compliance endpoints ---

#[derive(Deserialize)]
struct ComplianceSessionQuery {
    session_id: String,
}

#[derive(Deserialize)]
struct ComplianceSummaryQuery {
    agent_id: Option<String>,
    #[serde(default = "default_10")]
    limit: usize,
}

async fn list_learned_actions(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, (StatusCode, Json<ApiResponse<()>>)> {
    authenticate_admin(&state, &headers)?;
    let log = state
        .compliance
        .ok_or_else(|| api_error("Compliance tracking is not enabled"))?;
    let memories = state.store.list_actions().await.map_err(http_error)?;
    let mut rows = Vec::with_capacity(memories.len());
    for memory in &memories {
        rows.push(
            memvault_core::learning::describe_action(memory, &log)
                .await
                .map_err(http_error)?,
        );
    }
    memvault_core::learning::analyze_actions(&mut rows);
    if let Some(store) = state.sqlite_store {
        memvault_core::learning::assess_revisions(&store, &log, &memories, &mut rows)
            .await
            .map_err(http_error)?;
    }
    Ok(ApiResponse::success(rows))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ActionRevision {
    snapshot: String,
}

async fn propose_action_revision(
    State(state): State<AppState>,
    headers: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
    Json(body): Json<ActionRevision>,
) -> Result<impl IntoResponse, (StatusCode, Json<ApiResponse<()>>)> {
    authenticate_admin(&state, &headers)?;
    let agent = header_str(&headers, ADMIN_AGENT_HEADER).unwrap_or(DEFAULT_ADMIN_AGENT);
    let log = state
        .compliance
        .ok_or_else(|| api_error("Compliance tracking is not enabled"))?;
    let proposal_id = memvault_core::learning::propose_revision(
        state.store.as_ref(),
        &log,
        &id,
        &body.snapshot,
        agent,
    )
    .await
    .map_err(http_error)?;
    Ok(ApiResponse::success(
        serde_json::json!({"proposal_id":proposal_id}),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ActionPause {
    paused: bool,
}

async fn pause_learned_action(
    State(state): State<AppState>,
    headers: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
    Json(body): Json<ActionPause>,
) -> Result<impl IntoResponse, (StatusCode, Json<ApiResponse<()>>)> {
    authenticate_admin(&state, &headers)?;
    let log = state
        .compliance
        .ok_or_else(|| api_error("Compliance tracking is not enabled"))?;
    let memory = state.store.get(&id).await.map_err(http_error)?;
    memvault_core::learning::set_paused(&memory, &log, body.paused)
        .await
        .map_err(http_error)?;
    Ok(ApiResponse::success(
        serde_json::json!({"paused": body.paused}),
    ))
}

async fn get_compliance_session(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<ComplianceSessionQuery>,
) -> Result<impl IntoResponse, (StatusCode, Json<ApiResponse<()>>)> {
    authenticate_admin(&state, &headers)?;

    let cs = state
        .compliance
        .ok_or_else(|| api_error("Compliance tracking is not enabled"))?;
    let report = cs
        .get_report(&params.session_id)
        .await
        .map_err(http_error)?;
    Ok(ApiResponse::success(serde_json::json!(report)))
}

async fn get_compliance_summary(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<ComplianceSummaryQuery>,
) -> Result<impl IntoResponse, (StatusCode, Json<ApiResponse<()>>)> {
    authenticate_admin(&state, &headers)?;

    let cs = state
        .compliance
        .ok_or_else(|| api_error("Compliance tracking is not enabled"))?;
    let summary = cs
        .get_summary(params.agent_id.as_deref(), params.limit)
        .await
        .map_err(http_error)?;
    Ok(ApiResponse::success(serde_json::json!(summary)))
}

#[derive(Deserialize)]
struct EffectivenessQuery {
    agent_id: Option<String>,
    #[serde(default = "default_10")]
    limit: usize,
}

/// Automatic effectiveness judgments (useful/neutral/harmful/insufficient_context),
/// judged from `record_outcome` pairing — independent of manual `report_compliance`.
async fn get_effectiveness_report(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<EffectivenessQuery>,
) -> Result<impl IntoResponse, (StatusCode, Json<ApiResponse<()>>)> {
    authenticate_admin(&state, &headers)?;

    let cs = state
        .compliance
        .ok_or_else(|| api_error("Compliance tracking is not enabled"))?;
    let summary = cs
        .get_effectiveness_report(params.agent_id.as_deref(), params.limit)
        .await
        .map_err(http_error)?;
    Ok(ApiResponse::success(serde_json::json!(summary)))
}

/// Whether `origin` is a genuine loopback web origin (`localhost`, `127.0.0.1`
/// or `[::1]`, any port, http or https).
///
/// Matches on the *parsed host*, deliberately not a string prefix: the old
/// `starts_with("http://localhost")` check also accepted
/// `http://localhost.evil.com` / `http://127.0.0.1.evil.com`, so a page the
/// attacker controls on a subdomain of an attacker-owned domain could read the
/// local API's responses via CORS.
fn is_loopback_origin(origin: &str) -> bool {
    let Ok(uri) = origin.parse::<axum::http::Uri>() else {
        return false;
    };
    if !matches!(uri.scheme_str(), Some("http") | Some("https")) {
        return false;
    }
    match uri.host() {
        // `Uri::host` keeps the brackets on an IPv6 literal.
        Some(host) => {
            let host = host.trim_start_matches('[').trim_end_matches(']');
            host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1" || host == "::1"
        }
        None => false,
    }
}

/// Build the CORS layer. Defaults to localhost-only (127.0.0.1 / localhost, any port) to
/// support local MCP clients (Obsidian, VS Code) without opening the API to arbitrary origins.
/// Set `MEMVAULT_CORS_ORIGIN` to a comma-separated origin list, or `*` to explicitly allow all
/// origins (not recommended outside trusted networks).
fn build_cors_layer() -> CorsLayer {
    match std::env::var("MEMVAULT_CORS_ORIGIN") {
        Ok(val) if val.trim() == "*" => {
            tracing::warn!(
                "MEMVAULT_CORS_ORIGIN=* — REST API accepts requests from any origin. \
                 Only use this on trusted networks."
            );
            CorsLayer::permissive()
        }
        Ok(val) => {
            let origins: Vec<_> = val
                .split(',')
                .filter_map(|s| s.trim().parse().ok())
                .collect();
            CorsLayer::new()
                .allow_origin(origins)
                .allow_methods(tower_http::cors::AllowMethods::any())
                .allow_headers(tower_http::cors::AllowHeaders::any())
        }
        Err(_) => {
            tracing::warn!(
                "MEMVAULT_CORS_ORIGIN not set — defaulting to localhost-only CORS. \
                 Set MEMVAULT_CORS_ORIGIN for remote access."
            );
            CorsLayer::new()
                .allow_origin(tower_http::cors::AllowOrigin::predicate(|origin, _| {
                    origin.to_str().map(is_loopback_origin).unwrap_or(false)
                }))
                .allow_methods(tower_http::cors::AllowMethods::any())
                .allow_headers(tower_http::cors::AllowHeaders::any())
        }
    }
    .expose_headers([
        axum::http::HeaderName::from_static("x-memvault-search-mode"),
        axum::http::HeaderName::from_static("x-memvault-search-fallback"),
        axum::http::HeaderName::from_static("x-memvault-vector-requested-top-k"),
        axum::http::HeaderName::from_static("x-memvault-vector-processed-candidates"),
        axum::http::HeaderName::from_static("x-memvault-vector-scan-limit"),
        axum::http::HeaderName::from_static("x-memvault-vector-scan-incomplete"),
    ])
}

/// Build the REST API router.
///
/// `backfill_guard` must be the *same* guard the caller's startup backfill
/// uses (see `run_rest_server`) so import-triggered and startup-triggered
/// passes dedup against each other.
#[allow(clippy::too_many_arguments)]
pub fn build_rest_router(
    store: Arc<dyn MemoryStore>,
    sqlite_store: Option<Arc<SqliteStore>>,
    router: Arc<MemoryRouter>,
    compliance: Option<Arc<ComplianceStore>>,
    metrics_handle: PrometheusHandle,
    embedder: LazyEmbedder,
    llm_extractor: memvault_core::llm_extractor::LazyLlmExtractor,
    backfill_guard: Arc<std::sync::atomic::AtomicBool>,
) -> Router {
    let state = AppState {
        store,
        sqlite_store,
        router,
        compliance,
        metrics_handle,
        embedder,
        reranker: MultiSignalReranker::new(RerankConfig::default()),
        llm_extractor,
        backfill_guard,
    };

    Router::new()
        .route("/health", get(health))
        .route("/api/health", get(api_health))
        .route("/metrics", get(metrics_handler))
        .route("/api/memories", get(list_memories))
        .route("/api/sync/memories", get(sync_memories_page))
        .route("/api/memories", post(save_memory))
        .route("/api/outcome", post(record_outcome))
        .route("/api/episodes", get(list_episodes))
        .route("/api/memories/{id}/supersede", post(supersede_memory))
        .route("/api/memories/{id}/propose-edit", post(propose_memory_edit))
        .route(
            "/api/memories/{id}/withdraw-edit",
            post(withdraw_memory_edit),
        )
        .route(
            "/api/memories/{id}/revert-approval",
            post(revert_memory_approval),
        )
        .route("/api/memories/{id}/relations", get(get_memory_relations))
        .route("/api/memories/{id}/evidence", get(get_memory_evidence))
        .route(
            "/api/memories/{id}",
            get(get_memory).delete(delete_memory).put(update_memory),
        )
        .route("/api/search", post(search_memories))
        .route("/api/session", get(session_start_get).post(session_start))
        .route("/api/session/preview", post(session_preview))
        .route("/api/extract", post(extract_memories))
        .route("/api/dedup", post(run_dedup))
        .route("/api/decay", post(run_decay))
        .route("/api/forget", post(forget_memories))
        .route("/api/forgotten-log", get(get_forgotten_log))
        .route("/api/forget/config", get(get_forget_config))
        .route("/api/doctor", get(run_doctor))
        .route("/api/capabilities", get(get_capabilities))
        .route("/api/system/backend", get(get_storage_backend))
        .route("/api/agents/import/scan", get(agent_import_scan))
        .route("/api/agents/import/preview", post(agent_import_preview))
        .route("/api/agents/import/run", post(agent_import_run))
        .route("/api/export", get(export_memories))
        .route("/api/import", post(import_memories))
        .route("/api/backup", post(create_backup))
        .route("/api/checkpoints", get(list_all_checkpoints))
        .route(
            "/api/checkpoints/{history_id}/restore",
            post(restore_checkpoint),
        )
        .route(
            "/api/memories/{id}/checkpoints",
            get(list_memory_checkpoints),
        )
        .route("/api/skills/import", post(import_skills))
        .route("/api/agents", get(list_agents))
        .route("/api/promote", post(run_promote))
        .route("/api/stats", get(get_dashboard_stats))
        .route("/api/confirm-read", post(confirm_read))
        // Inbox review endpoints
        .route("/api/learned-actions", get(list_learned_actions))
        .route(
            "/api/learned-actions/{id}/propose-revision",
            post(propose_action_revision),
        )
        .route(
            "/api/learned-actions/{id}/pause",
            post(pause_learned_action),
        )
        .route("/api/inbox", get(list_inbox))
        .route("/api/inbox/{id}/approve", post(approve_memory))
        .route("/api/inbox/{id}/reject", post(reject_memory))
        .route("/api/inbox/{id}/edit", post(edit_memory))
        // Compliance endpoints
        .route("/api/compliance/session", get(get_compliance_session))
        .route("/api/compliance/summary", get(get_compliance_summary))
        .route("/api/effectiveness", get(get_effectiveness_report))
        .layer(build_cors_layer())
        .with_state(state)
}

/// Mount a built Web Dashboard (Vite `dist/`) at the server root with SPA
/// fallback to `index.html`. Kept as a separate helper (not part of
/// `build_rest_router`) so existing route tests stay untouched; `/api/*`,
/// `/health` and `/metrics` specific routes always take precedence.
pub fn attach_web_assets(app: Router, dir: PathBuf) -> Router {
    if !dir.is_dir() {
        warn!(
            "--serve-web: {} is not a directory; web dashboard not served",
            dir.display()
        );
    }
    // axum 0.8 disallows nest_service at "/" — use fallback_service instead:
    // matched API routes win, everything else falls through to ServeDir, and
    // unknown paths (SPA client routes) fall back to index.html (ServeDir.fallback
    // serves index.html for any unmatched request, unlike not_found_service which
    // only triggers for file-not-found). Unknown `/api/*` requests do NOT take
    // the SPA fallback: an API client hitting a typo'd endpoint must get a 404
    // JSON response, not a 200 `index.html` it cannot parse.
    let serve = ServeDir::new(&dir).fallback(ServeFile::new(dir.join("index.html")));
    let spa = Router::new()
        .fallback_service(serve)
        .layer(axum::middleware::from_fn(spa_api_fallback_guard));
    app.fallback_service(spa)
}

/// Guard for the SPA fallback: any unmatched `/api/*` request must not be
/// answered with the dashboard's `index.html` (HTTP 200 + HTML would silently
/// mask a typo'd or missing API route from JSON clients). Returns a plain 404
/// JSON envelope like the other API errors instead, and passes everything
/// else to the SPA/static fallback untouched.
async fn spa_api_fallback_guard(
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    if req.uri().path().starts_with("/api/") {
        return (
            StatusCode::NOT_FOUND,
            axum::Json(serde_json::json!({
                "ok": false,
                "error": {
                    "code": 404,
                    "message": "unknown API route",
                }
            })),
        )
            .into_response();
    }
    next.run(req).await
}

/// Where the REST server gets the Web Dashboard's static assets from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WebSource {
    /// The `dist/` baked into the binary at compile time (default: no
    /// `--serve-web` flag and no `MEMVAULT_SERVE_WEB` env). Kept in sync with
    /// `dashboard/src` via `scripts/sync-dashboard-assets.sh` and a CI drift
    /// check.
    Embedded,
    /// A `dist/` directory on disk (`--serve-web <dir>` wins over
    /// `MEMVAULT_SERVE_WEB`).
    Dir(PathBuf),
}

// The dashboard dist/ checked into the crate at assets/web (a build artifact,
// synced from dashboard/). Embedded at compile time in release builds; debug
// builds read from disk (rust-embed default), so local dev rebuilds stay fast
// while the same code path is exercised in tests.
#[derive(rust_embed::RustEmbed)]
#[folder = "assets/web"]
struct DashboardAssets;

fn embedded_response(key: &str) -> axum::response::Response {
    match DashboardAssets::get(key) {
        Some(file) => {
            let mime = mime_guess::from_path(key).first_or_octet_stream();
            (
                StatusCode::OK,
                [(
                    axum::http::header::CONTENT_TYPE,
                    HeaderValue::from_str(mime.as_ref())
                        .unwrap_or(HeaderValue::from_static("application/octet-stream")),
                )],
                file.data,
            )
                .into_response()
        }
        None => (StatusCode::NOT_FOUND, "dashboard asset not found").into_response(),
    }
}

async fn embedded_dashboard_handler(uri: axum::http::Uri) -> axum::response::Response {
    let raw = uri.path().trim_start_matches('/');
    let key = if raw.is_empty() { "index.html" } else { raw };
    // SPA fallback: unmatched client routes serve index.html, mirroring
    // ServeDir.fallback in attach_web_assets.
    if key == "index.html" || DashboardAssets::get(key).is_some() {
        embedded_response(key)
    } else {
        embedded_response("index.html")
    }
}

/// Serve the dist/ baked into the binary, with the same precedence rules as
/// `attach_web_assets` (API routes win, SPA fallback for unknown paths).
pub fn attach_embedded_web_assets(app: Router) -> Router {
    let spa = Router::new()
        .fallback(get(embedded_dashboard_handler))
        .layer(axum::middleware::from_fn(spa_api_fallback_guard));
    app.fallback_service(spa)
}

/// Runtime files owned by the auto-managed (`--auto-port`) server instance,
/// so `memvault-cli server status|stop` and the installers can find it.
#[derive(Debug, Clone)]
pub struct RuntimeFiles {
    pub pid_file: std::path::PathBuf,
    pub port_file: std::path::PathBuf,
}

/// How `run_rest_server` returned: it bound a socket and served, or it found
/// an existing MemVault instance on the preferred port and adopted it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestRun {
    Serving,
    AlreadyRunning,
}

/// `GET /api/health` — a MemVault identity endpoint. Kept separate from the
/// bare `/health` (`"ok"`) so existence probes stay neutral while
/// `--auto-port` adoption and `memvault-cli server status` can positively
/// identify a MemVault server.
async fn api_health(State(state): State<AppState>) -> axum::Json<serde_json::Value> {
    // Process liveness is not the same as semantic readiness: a lazy native
    // embedder can still be downloading after the port binds, so this
    // endpoint reports the distinction explicitly (bare `/health` remains the
    // neutral load-balancer probe).
    axum::Json(serde_json::json!({
        "status": "ok",
        "service": "memvault-mcp",
        "version": env!("CARGO_PKG_VERSION"),
        "embedding_ready": state.embedder.try_get().await.is_some(),
        "embedding_expected": state.embedder.expects_embedding().await,
    }))
}

/// Run the REST API server.
#[allow(clippy::too_many_arguments)]
pub async fn run_rest_server(
    store: Arc<dyn MemoryStore>,
    sqlite_store: Option<Arc<SqliteStore>>,
    router: Arc<MemoryRouter>,
    compliance: Option<Arc<ComplianceStore>>,
    embedder: LazyEmbedder,
    llm_extractor: memvault_core::llm_extractor::LazyLlmExtractor,
    port: u16,
    serve_web: WebSource,
    auto_port: bool,
    runtime: Option<RuntimeFiles>,
) -> anyhow::Result<RestRun> {
    let metrics_handle = crate::metrics_setup::install_recorder();
    // A write that lands before the lazy embedder finishes warming up is
    // persisted vectorless; unlike the MCP stdio handshake there is no
    // `on_initialized` hook on the REST transport, so wait for the same
    // provider and run the shared backfill here. This is what turns a
    // startup-race NULL embedding into a real vector later.
    //
    // ONE guard for the whole process, shared with the import endpoints via
    // AppState: an import landing while the startup warm-up backfill is
    // still running must dedup against it, not run a second concurrent
    // pass re-embedding the same rows (wasted provider calls; on a
    // rate-limited provider, avoidable 429s).
    let backfill_guard = Arc::new(std::sync::atomic::AtomicBool::new(false));
    {
        let backfill_store = store.clone();
        let backfill_embedder = embedder.clone();
        let startup_guard = backfill_guard.clone();
        tokio::spawn(async move {
            if let Some(provider) = backfill_embedder.get().await {
                MemoryRouter::spawn_embedding_backfill(backfill_store, provider, startup_guard);
            }
        });
    }
    // The HTTP transport is the only long-lived host for the compliance
    // consumer. Clone the pieces before `build_rest_router` consumes them,
    // then start the worker only after this process actually owns a port
    // (adoption of an existing server must not create a second consumer).
    let worker = compliance.clone().map(|compliance| {
        (
            store.clone(),
            compliance,
            // The judge may use a different (stronger, thinking-enabled)
            // model than extraction. Without judge-specific env vars this
            // falls back to the normal extraction provider.
            memvault_core::llm_extractor::LazyLlmExtractor::compliance_judge_from_env(),
        )
    });

    let app = build_rest_router(
        store,
        sqlite_store,
        router,
        compliance,
        metrics_handle,
        embedder,
        llm_extractor,
        backfill_guard,
    );
    let app = match serve_web {
        WebSource::Dir(ref dir) => attach_web_assets(app, dir.clone()),
        WebSource::Embedded => attach_embedded_web_assets(app),
    };

    let mut addr = std::net::SocketAddr::from(([127, 0, 0, 1], 0));
    let mut candidate = port;
    let max_candidate = port.saturating_add(memvault_core::local_server::PORT_SEARCH_RANGE);
    loop {
        addr.set_port(candidate);
        match tokio::net::TcpListener::bind(addr).await {
            Ok(listener) => {
                if let Some(files) = &runtime {
                    persist_runtime(files, candidate, std::process::id());
                }
                if let Some((worker_store, worker_compliance, worker_llm)) = worker {
                    crate::compliance_worker::spawn_compliance_worker(
                        worker_store,
                        worker_compliance,
                        worker_llm,
                    );
                }
                info!("MemVault REST API listening on http://{}", addr);
                info!("Web dashboard served at http://{}", addr);
                axum::serve(listener, app)
                    .with_graceful_shutdown(crate::shutdown::shutdown_signal())
                    .await?;
                return Ok(RestRun::Serving);
            }
            Err(e) if auto_port && e.kind() == std::io::ErrorKind::AddrInUse => {
                // Someone owns the port. A strictly older build is replaced
                // so an upgrade cannot silently leave the previous process
                // unmanaged while this launchd job exits 0. Same/newer builds
                // are adopted (concurrent `server start`, brew + CLI, …);
                // otherwise move on to the next candidate.
                if let Some(health) = memvault_core::local_server::probe_health(candidate).await {
                    let current_version = env!("CARGO_PKG_VERSION");
                    if memvault_core::local_server::should_replace_older(
                        health.version.as_deref(),
                        current_version,
                    ) {
                        let running_version = health.version.as_deref().unwrap_or("unknown");
                        info!(
                            port = candidate,
                            running_version,
                            current_version,
                            "replacing the older MemVault instance before binding"
                        );
                        if let Err(error) =
                            memvault_core::local_server::stop_managed_instance_on_port(candidate)
                                .await
                        {
                            anyhow::bail!(
                                "port {candidate} serves MemVault {running_version}, but replacing \
                                 it with {current_version} failed: {error}. Refusing to adopt the \
                                 older instance; the service manager can retry."
                            );
                        }
                        // The port should now be free. Re-enter the bind loop
                        // on the same candidate so this process — not the old
                        // detached one — becomes the supervised server.
                        continue;
                    }
                    info!(
                        "port {} already serves MemVault {}; adopting the running instance",
                        candidate,
                        health.version.as_deref().unwrap_or("unknown")
                    );
                    if let Some(files) = &runtime {
                        persist_port_only(files, candidate);
                    }
                    return Ok(RestRun::AlreadyRunning);
                }
                if candidate >= max_candidate {
                    anyhow::bail!(
                        "ports {}..={} are all in use by foreign processes; \
                         pick a free port with --port",
                        port,
                        max_candidate
                    );
                }
                warn!(
                    "port {} is in use by a foreign process; trying {}",
                    candidate,
                    candidate + 1
                );
                candidate += 1;
            }
            Err(e) => return Err(e.into()),
        }
    }
}

/// Write pid/port runtime files (best-effort; failures only log) and create
/// the MemVault home directory when needed.
fn persist_runtime(files: &RuntimeFiles, port: u16, pid: u32) {
    if let Some(dir) = files.pid_file.parent()
        && let Err(e) = std::fs::create_dir_all(dir)
    {
        warn!("could not create {}: {}", dir.display(), e);
        return;
    }
    let write = |path: &std::path::Path, value: String| match std::fs::write(path, value) {
        Ok(()) => {}
        Err(e) => warn!("could not write {}: {}", path.display(), e),
    };
    write(&files.pid_file, pid.to_string());
    write(&files.port_file, port.to_string());
}

/// When adopting a running instance we do not know its PID — only the port is
/// refreshed, leaving any existing pid file intact so `server stop` keeps
/// working against the original process.
fn persist_port_only(files: &RuntimeFiles, port: u16) {
    if let Some(dir) = files.port_file.parent()
        && let Err(e) = std::fs::create_dir_all(dir)
    {
        warn!("could not create {}: {}", dir.display(), e);
        return;
    }
    if let Err(e) = std::fs::write(&files.port_file, port.to_string()) {
        warn!("could not write {}: {}", files.port_file.display(), e);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use memvault_core::auth::AuthScope;

    /// Resolved from the crate root, not from `../../contracts/…` relative to
    /// the process cwd: `cargo test` is invoked from the workspace root, from
    /// the crate directory, and from CI's `working-directory`, and a contract
    /// test that only passes from one of those is worse than no test.
    const WIRE_CONTRACT_PATH: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../contracts/memory-json-keys.json"
    );

    #[derive(Deserialize)]
    struct WireContract {
        keys: Vec<String>,
        #[allow(dead_code)] // consumed by the TypeScript side, asserted absent here
        renames: std::collections::BTreeMap<String, String>,
        omitted_from_wire: Vec<String>,
    }

    fn load_wire_contract() -> WireContract {
        let raw = std::fs::read_to_string(WIRE_CONTRACT_PATH)
            .unwrap_or_else(|e| panic!("cannot read {WIRE_CONTRACT_PATH}: {e}"));
        serde_json::from_str(&raw).expect("contracts/memory-json-keys.json is malformed")
    }

    /// A `Memory` with every field populated.
    ///
    /// Six fields carry `skip_serializing_if`, so a `Memory::new` default would
    /// serialise without them and the struct-coverage assertion below would pass
    /// vacuously — reporting 22 fields covered when 6 were simply never emitted.
    /// Anything added to this fixture must also be added to the manifest, in
    /// `keys` or `omitted_from_wire`; that is the assertion's whole purpose.
    fn fully_populated_memory() -> Memory {
        let when = chrono::DateTime::parse_from_rfc3339("2026-08-14T09:00:00Z")
            .expect("valid rfc3339")
            .with_timezone(&chrono::Utc);
        let mut m = Memory::new(
            MemoryType::Skill,
            "wire contract fixture".to_string(),
            Priority::Must,
            SourceAgent {
                id: "contract-test".to_string(),
                agent_type: "test".to_string(),
                session_id: Some("session-1".to_string()),
            },
        );
        m.instruction = Some("prefer the explicit form".to_string());
        m.namespace = "project:contract".to_string();
        m.confidence = 0.75;
        m.tags = vec!["contract".to_string()];
        m.created_at = when;
        m.updated_at = when;
        m.ai_generated = true;
        m.human_reviewed = true;
        m.decay_score = 0.25;
        m.access_count = 3;
        m.last_read_at = Some(when);
        m.occurred_at = Some(when);
        m.layer = MemoryLayer::L3;
        m.skill_meta = Some(SkillMeta {
            trigger: Some("on deploy".to_string()),
            steps: vec!["build".to_string(), "ship".to_string()],
            verification: Some("smoke test passes".to_string()),
            version: 2,
        });
        m.visibility = Visibility::Shared;
        m.superseded_by = Some("mem_successor".to_string());
        m.identity_verified = true;
        m.corroborating_agents = vec!["agent-a".to_string(), "agent-b".to_string()];
        m.source_trace_ids = vec!["mem_trace_0".to_string()];
        m.friction_evidence = Some("user pushed back twice".to_string());
        m.archived_at = Some(when);
        m.expires_at = Some(when);
        m.proposes_supersede_of = Some("mem_target".to_string());
        m.fact_assertion = Some(
            serde_json::from_value(serde_json::json!({
                "key": "fixture/account/quota", "value": "5", "source_namespace": "fixture:v1",
                "source_order": 5, "cardinality": "single",
            }))
            .unwrap(),
        );
        // Trusted codec fixture only: public requests cannot supply this mark.
        m.fact_management = Some(
            serde_json::from_value(serde_json::json!({
                "record_id": m.id, "producer_id": "contract-test", "namespace": "project:contract",
                "source_namespace": "fixture:v1", "key": "fixture/account/quota", "source_order": 5,
                "state": "suspended",
            }))
            .unwrap(),
        );
        m
    }

    /// The producer half of the wire contract in `contracts/memory-json-keys.json`.
    ///
    /// The consumer half is `obsidian-plugin/src/contract.test.ts`, which asserts
    /// the same manifest against the plugin's `RemoteMemory`. Two tests and one
    /// manifest, rather than one test comparing the two implementations, because
    /// the two run in different toolchains and neither CI job can see the other's
    /// types. The manifest is the shared thing they can both read.
    ///
    /// What this does NOT catch: a key literal emitted twice inside the `json!`
    /// macro. `serde_json::Map` collapses the duplicate before anything can count
    /// it, so the emitted object looks identical either way — that defect is only
    /// visible in the source. (`proposes_supersede_of` was duplicated here once.)
    #[test]
    fn test_memory_json_matches_the_wire_contract() {
        let contract = load_wire_contract();

        // The manifest must itself be canonical: sorted and duplicate-free. Both
        // tests compare against it as an ordered list, so an unsorted manifest
        // would report spurious mismatches, and a doubled entry would be a
        // silent no-op on one side.
        for (name, list) in [
            ("keys", &contract.keys),
            ("omitted_from_wire", &contract.omitted_from_wire),
        ] {
            let mut sorted = list.clone();
            sorted.sort();
            assert_eq!(list, &sorted, "manifest `{name}` must be sorted");
            let unique: std::collections::BTreeSet<&String> = list.iter().collect();
            assert_eq!(
                unique.len(),
                list.len(),
                "manifest `{name}` must not contain duplicates"
            );
        }
        assert!(
            contract
                .keys
                .iter()
                .all(|k| !contract.omitted_from_wire.contains(k)),
            "a field cannot be both exposed and omitted"
        );

        // 1. `memory_to_json` emits exactly the contracted keys.
        let emitted = memory_to_json(&fully_populated_memory());
        let obj = emitted
            .as_object()
            .expect("memory_to_json returns a JSON object");
        let mut actual: Vec<String> = obj.keys().cloned().collect();
        actual.sort();
        assert_eq!(
            actual, contract.keys,
            "memory_to_json no longer matches contracts/memory-json-keys.json. \
             If the change is intentional, update the manifest and the \
             Obsidian plugin's RemoteMemory in the same commit — the plugin \
             reads this payload by field name and an unannounced rename \
             arrives there as `undefined`."
        );

        // 2. Every field on the `Memory` struct is accounted for — either
        //    exposed on the wire or recorded as a deliberate omission. This is
        //    the axis with no reflection to lean on, which is why the fixture
        //    populates all 28 fields rather than using a default.
        let struct_value =
            serde_json::to_value(fully_populated_memory()).expect("Memory serialises");
        let struct_keys: std::collections::BTreeSet<String> = struct_value
            .as_object()
            .expect("Memory serialises to an object")
            .keys()
            .cloned()
            .collect();
        let mut accounted: std::collections::BTreeSet<String> =
            contract.keys.iter().cloned().collect();
        accounted.extend(contract.omitted_from_wire.iter().cloned());
        let unaccounted: Vec<&String> = struct_keys.difference(&accounted).collect();
        let phantom: Vec<&String> = accounted.difference(&struct_keys).collect();
        assert!(
            unaccounted.is_empty() && phantom.is_empty(),
            "the wire manifest and the Memory struct disagree.\n\
             struct fields in neither `keys` nor `omitted_from_wire`: {unaccounted:?}\n\
             manifest entries that are not struct fields: {phantom:?}\n\
             A new Memory field must be added to one of the two lists — leaving \
             it out of both is how a field stays invisible to every client \
             without anyone deciding that."
        );

        // The struct's own serde rename must agree with the wire rename, or the
        // two lists above would both be right about different field names.
        assert!(
            struct_keys.contains("type") && !struct_keys.contains("memory_type"),
            "Memory::memory_type must serialise as `type`"
        );
    }

    #[tokio::test]
    async fn embedded_dashboard_serves_index_and_falls_back() {
        // index.html exists; an unknown SPA route maps back to it.
        let index = embedded_response("index.html");
        assert_eq!(index.status(), StatusCode::OK);
        let fallback =
            embedded_dashboard_handler("/review-inbox".parse().expect("valid uri")).await;
        assert_eq!(fallback.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn api_health_identifies_memvault() {
        let app = spawn_app(false).await;
        let resp = app
            .client
            .get(format!("{}/api/health", app.base))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["status"], "ok");
        assert_eq!(body["service"], "memvault-mcp");
        assert!(body["version"].is_string());
    }

    /// The port-lifecycle tests share this lock: each one takes the whole
    /// `PORT_TEST_BASES`-backed block below, so they must not overlap. The
    /// guard is held across awaits by design, so the lint is allowed on them.
    static PORT_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Serializes tests that redirect `MEMVAULT_HOME`, because the takeover
    /// path reads the pid file from that directory.
    static HOME_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Private port blocks for the port-lifecycle tests, deliberately outside
    /// every platform's ephemeral range (Linux `32768-60999`, macOS
    /// `49152-65535`) and away from the default `3777`.
    ///
    /// `run_rest_server` walks `preferred..=preferred + PORT_SEARCH_RANGE` and
    /// *adopts* any candidate already answering a MemVault health probe. Every
    /// other REST test in this binary serves the real router on an OS-assigned
    /// ephemeral port (`spawn_app`, `spawn_app_with_embedder`, …), so drawing
    /// the preferred port from the ephemeral range lets the scan land on a
    /// sibling's live server and return `RestRun::AlreadyRunning` — or fight
    /// for an occupied port mid-scan. Pinning the block below keeps the scan
    /// seeing only the fakes this test spawned.
    const PORT_TEST_BASES: [u16; 4] = [20_000, 28_000, 29_000, 30_000];

    /// Return the first base whose whole `base..=base + PORT_SEARCH_RANGE`
    /// block is bindable right now, so a lifecycle test never shares a port
    /// with a sibling test (or a stray local app). Panics if all are taken.
    fn reserve_free_port_block() -> u16 {
        for base in PORT_TEST_BASES {
            let end = base + memvault_core::local_server::PORT_SEARCH_RANGE;
            let all_free =
                (base..=end).all(|p| std::net::TcpListener::bind(("127.0.0.1", p)).is_ok());
            if all_free {
                return base;
            }
        }
        panic!("no free port block for the port-lifecycle tests");
    }

    /// Shareable REST components for `run_rest_server` lifecycle tests.
    type RestComponents = (
        Arc<dyn MemoryStore>,
        Option<Arc<SqliteStore>>,
        Arc<MemoryRouter>,
    );
    fn rest_components() -> RestComponents {
        let store = Arc::new(SqliteStore::in_memory().unwrap());
        let router = Arc::new(MemoryRouter::new(store.clone()));
        (store.clone(), Some(store), router)
    }

    /// A tiny localhost HTTP server that answers `body` with `status_line`
    /// and then idles, holding the port for the duration of the task.
    fn spawn_foreign_server(
        port: u16,
        body: &'static str,
        status_line: &'static str,
    ) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
            let Ok(listener) = tokio::net::TcpListener::bind(addr).await else {
                return;
            };
            let response = format!(
                "{status_line}\r\ncontent-type: application/json\r\n\
                 content-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            for _ in 0..16 {
                let Ok((mut stream, _)) = listener.accept().await else {
                    continue;
                };
                // Drain the request first: closing a socket while the client's
                // request is still unread makes the kernel send a RST, and the
                // client reports `Canceled(UnexpectedMessage)` for a probe that
                // was in fact answered.
                let mut request = Vec::new();
                let mut buf = [0u8; 1024];
                while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                    match stream.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => request.extend_from_slice(&buf[..n]),
                    }
                }
                let _ = stream.write_all(response.as_bytes()).await;
                let _ = stream.shutdown().await;
            }
        })
    }

    /// Yield until every port in `start..=end` is taken by a spawned fake.
    ///
    /// Same hazard as [`wait_until_port_taken`]: a port the fakes have not
    /// bound yet would let `run_rest_server` bind it and serve until a
    /// shutdown signal, so the caller must not proceed on a partial block.
    async fn wait_until_whole_range_taken(start: u16, end: u16) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if (start..=end).all(|p| std::net::TcpListener::bind(("127.0.0.1", p)).is_err()) {
                return;
            }
            if std::time::Instant::now() >= deadline {
                panic!("the fake foreign servers never bound {start}..={end}");
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }

    /// Wait until `port` is really taken by a spawned fake server.
    ///
    /// The fakes bind inside their task, and `run_rest_server` treats a *free*
    /// preferred port as "start serving": that path runs until a shutdown
    /// signal, so a missed sleep wedges the caller forever — and, because the
    /// auto-port tests share `PORT_LOCK`, every sibling test with it.
    async fn wait_until_port_taken(port: u16) {
        for _ in 0..200 {
            if std::net::TcpListener::bind(("127.0.0.1", port)).is_err() {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("the fake foreign server never bound port {port}");
    }

    fn temp_runtime_files(tag: &str) -> RuntimeFiles {
        let dir = std::env::temp_dir().join(format!(
            "memvault_mcp_runtime_{tag}_{}",
            Uuid::new_v4().simple()
        ));
        RuntimeFiles {
            pid_file: dir.join("mcp.pid"),
            port_file: dir.join("mcp.port"),
        }
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn auto_port_adopts_existing_memvault_instance() {
        let _port_lock = PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let port = reserve_free_port_block();
        let _server = spawn_foreign_server(
            port,
            r#"{"status":"ok","service":"memvault-mcp","version":"9.9.9"}"#,
            "HTTP/1.1 200 OK",
        );
        wait_until_port_taken(port).await;
        let files = temp_runtime_files("adopt");
        let (store, sqlite_store, router) = rest_components();
        // Guarded by the wall clock: if the branch under test is missed,
        // `run_rest_server` binds a free port and serves until a shutdown
        // signal — the test must fail here, not hang CI.
        let out = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            run_rest_server(
                store,
                sqlite_store,
                router,
                None,
                memvault_core::embedding::LazyEmbedder::fixed(None),
                memvault_core::llm_extractor::LazyLlmExtractor::from_env(),
                port,
                WebSource::Embedded,
                true,
                Some(files.clone()),
            ),
        )
        .await
        .expect("run_rest_server must adopt the running instance, not start serving")
        .unwrap();
        assert_eq!(out, RestRun::AlreadyRunning);
        assert_eq!(
            std::fs::read_to_string(&files.port_file).unwrap(),
            port.to_string()
        );
    }

    /// An older healthy instance must not be silently adopted: when the newer
    /// binary cannot verify/replace it, `run_rest_server` fails so launchd can
    /// retry instead of exiting 0 and leaving the old process unsupervised.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn auto_port_refuses_to_adopt_an_older_instance_it_cannot_replace() {
        let _port_lock = PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _home_lock = HOME_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let port = reserve_free_port_block();
        let _server = spawn_foreign_server(
            port,
            r#"{"status":"ok","service":"memvault-mcp","version":"0.0.1"}"#,
            "HTTP/1.1 200 OK",
        );
        wait_until_port_taken(port).await;

        let dir = std::env::temp_dir().join(format!("mv_mcp_takeover_{:x}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let original = std::env::var_os("MEMVAULT_HOME");
        unsafe { std::env::set_var("MEMVAULT_HOME", &dir) }

        let (store, sqlite_store, router) = rest_components();
        let err = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            run_rest_server(
                store,
                sqlite_store,
                router,
                None,
                memvault_core::embedding::LazyEmbedder::fixed(None),
                memvault_core::llm_extractor::LazyLlmExtractor::from_env(),
                port,
                WebSource::Embedded,
                true,
                None,
            ),
        )
        .await
        .expect("a failed takeover must return promptly, not start serving")
        .expect_err("an older instance without a pid file must not be adopted");
        assert!(
            err.to_string()
                .contains("Refusing to adopt the older instance"),
            "unexpected error: {err}"
        );

        match original {
            Some(v) => unsafe { std::env::set_var("MEMVAULT_HOME", v) },
            None => unsafe { std::env::remove_var("MEMVAULT_HOME") },
        }
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn auto_port_moves_past_foreign_process() {
        let _port_lock = PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let port = reserve_free_port_block();
        let _server = spawn_foreign_server(
            port,
            r#"{"status":"ok","service":"not-memvault"}"#,
            "HTTP/1.1 200 OK",
        );
        wait_until_port_taken(port).await;
        let files = temp_runtime_files("skip");
        let files_in_task = files.clone();
        let (store, sqlite_store, router) = rest_components();
        let task = tokio::spawn(async move {
            run_rest_server(
                store,
                sqlite_store,
                router,
                None,
                memvault_core::embedding::LazyEmbedder::fixed(None),
                memvault_core::llm_extractor::LazyLlmExtractor::from_env(),
                port,
                WebSource::Embedded,
                true,
                Some(files_in_task),
            )
            .await
        });

        // Wait for the port file, then confirm the real server is up on port+1.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut bound: Option<u16> = None;
        while std::time::Instant::now() < deadline {
            if let Ok(raw) = std::fs::read_to_string(&files.port_file)
                && let Ok(p) = raw.trim().parse::<u16>()
            {
                bound = Some(p);
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert!(
            bound.is_some() && bound != Some(port),
            "server should skip the foreign port (port {port})"
        );
        let info = memvault_core::local_server::probe_health(bound.unwrap())
            .await
            .expect("server responds");
        assert_eq!(info.service, "memvault-mcp");
        task.abort();
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn auto_port_gives_up_when_the_whole_range_is_taken() {
        let _port_lock = PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // Occupy the preferred port plus the whole search range with foreign
        // servers to force the exhaustion branch. `reserve_free_port_block`
        // hands back a block no sibling test is using, and the fakes are all
        // bound before the server under test starts, so it can only ever see
        // taken ports — it must report the exhausted range, not bind and serve.
        let start = reserve_free_port_block();
        // run_rest_server probes `port..=port+PORT_SEARCH_RANGE` (inclusive),
        // so the occupied range has to cover all of those.
        let end = start + memvault_core::local_server::PORT_SEARCH_RANGE;
        let _servers: Vec<_> = (start..=end)
            .map(|p| spawn_foreign_server(p, "nope", "HTTP/1.1 200 OK"))
            .collect();
        wait_until_whole_range_taken(start, end).await;
        let (store, sqlite_store, router) = rest_components();
        let err = tokio::time::timeout(
            std::time::Duration::from_secs(30),
            run_rest_server(
                store,
                sqlite_store,
                router,
                None,
                memvault_core::embedding::LazyEmbedder::fixed(None),
                memvault_core::llm_extractor::LazyLlmExtractor::from_env(),
                start,
                WebSource::Embedded,
                true,
                None,
            ),
        )
        .await
        .expect("run_rest_server must report the exhausted range, not start serving")
        .expect_err("exhausted range must error");
        assert!(
            err.to_string().contains("all in use"),
            "unexpected error: {err}"
        );
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn non_auto_port_still_fails_on_busy_port() {
        let _port_lock = PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let port = reserve_free_port_block();
        let _server = spawn_foreign_server(port, "nope", "HTTP/1.1 200 OK");
        wait_until_port_taken(port).await;
        let (store, sqlite_store, router) = rest_components();
        let err = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            run_rest_server(
                store,
                sqlite_store,
                router,
                None,
                memvault_core::embedding::LazyEmbedder::fixed(None),
                memvault_core::llm_extractor::LazyLlmExtractor::from_env(),
                port,
                WebSource::Embedded,
                false,
                None,
            ),
        )
        .await
        .expect("a busy port without --auto-port must error, not start serving")
        .expect_err("busy port must be an error without --auto-port");
        let msg = err.to_string().to_lowercase();
        let is_addr_in_use = err
            .downcast_ref::<std::io::Error>()
            .is_some_and(|e| e.kind() == std::io::ErrorKind::AddrInUse);
        assert!(
            is_addr_in_use
                || msg.contains("address already in use")
                || msg.contains("addr in use")
                // Windows reports WSAEADDRINUSE with this wording.
                || msg.contains("only one usage of each socket address"),
            "unexpected error: {msg}"
        );
    }

    use metrics_exporter_prometheus::PrometheusHandle;

    /// The Prometheus recorder can only be installed once per process.
    /// Share a single handle across all tests via OnceLock.
    static METRICS: std::sync::OnceLock<PrometheusHandle> = std::sync::OnceLock::new();
    fn metrics() -> PrometheusHandle {
        METRICS
            .get_or_init(crate::metrics_setup::install_recorder)
            .clone()
    }

    struct TestApp {
        base: String,
        client: reqwest::Client,
    }

    /// Build an in-memory app and serve it on an ephemeral, localhost-only port.
    async fn spawn_app(with_compliance: bool) -> TestApp {
        let store = Arc::new(SqliteStore::in_memory().unwrap());
        let router = Arc::new(MemoryRouter::new(store.clone()));
        let compliance = if with_compliance {
            let db = std::env::temp_dir().join(format!(
                "memvault_mcp_compliance_{}.db",
                Uuid::new_v4().simple()
            ));
            Some(ComplianceStore::new(&db.to_string_lossy()).expect("compliance store"))
        } else {
            None
        };
        let sqlite_store = Some(store.clone());
        let app = build_rest_router(
            store,
            sqlite_store,
            router,
            compliance,
            metrics(),
            memvault_core::embedding::LazyEmbedder::fixed(None),
            memvault_core::llm_extractor::LazyLlmExtractor::fixed(None),
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
        );
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            // graceful shutdown future never resolves during the test; the task is
            // cancelled when the test runtime shuts down.
            let _ = axum::serve(listener, app).await;
        });
        TestApp {
            base: format!("http://127.0.0.1:{}", addr.port()),
            client: reqwest::Client::new(),
        }
    }

    /// Stub embedding provider for backfill tests — one fixed dim-3 vector
    /// per input text.
    struct FakeEmbedder;

    #[async_trait::async_trait]
    impl memvault_core::embedding::EmbeddingProvider for FakeEmbedder {
        async fn embed(&self, texts: &[String]) -> memvault_core::error::Result<Vec<Vec<f32>>> {
            Ok(texts.iter().map(|_| vec![0.1, 0.2, 0.3]).collect())
        }

        fn dimension(&self) -> usize {
            3
        }
    }

    /// Like `spawn_app`, but with a caller-chosen embedder and a handle to
    /// the backing store so tests can assert on stored embeddings.
    async fn spawn_app_with_embedder(
        embedder: memvault_core::embedding::LazyEmbedder,
    ) -> (TestApp, Arc<SqliteStore>) {
        let store = Arc::new(SqliteStore::in_memory().unwrap());
        let router = Arc::new(MemoryRouter::new(store.clone()));
        let app = build_rest_router(
            store.clone(),
            Some(store.clone()),
            router,
            None,
            metrics(),
            embedder,
            memvault_core::llm_extractor::LazyLlmExtractor::fixed(None),
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
        );
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (
            TestApp {
                base: format!("http://127.0.0.1:{}", addr.port()),
                client: reqwest::Client::new(),
            },
            store,
        )
    }

    #[tokio::test]
    async fn test_import_json_backfills_embeddings_without_restart() {
        // 回归:POST /api/import 走裸 store 写入,绕过 embed-on-save;导入后
        // 必须自动踢一次共享 backfill,运行中的 server 不重启即可语义检索
        // 到新导入记忆。
        let (app, store) = spawn_app_with_embedder(memvault_core::embedding::LazyEmbedder::fixed(
            Some(Arc::new(FakeEmbedder)),
        ))
        .await;

        // Build the payload from a real export so the import format is
        // exactly what `GET /api/export?format=json` produces.
        let src = Arc::new(SqliteStore::in_memory().unwrap());
        src.save(Memory::new(
            MemoryType::Fact,
            "imported fact needing a vector".to_string(),
            Priority::Reference,
            SourceAgent {
                id: "t".to_string(),
                agent_type: "g".to_string(),
                session_id: None,
            },
        ))
        .await
        .unwrap();
        let content = memvault_core::io::Exporter::new(src)
            .export_json(None)
            .await
            .unwrap();

        let resp = app
            .client
            .post(format!("{}/api/import", app.base))
            .json(&serde_json::json!({ "format": "json", "content": content }))
            .send()
            .await
            .unwrap();
        assert!(resp.status().is_success());
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["data"]["imported"], 1);

        for _ in 0..100 {
            if store.list_without_embedding(10).await.unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(
            store.list_without_embedding(10).await.unwrap().is_empty(),
            "import must kick the embedding backfill; the imported memory stayed vectorless"
        );
    }

    #[tokio::test]
    async fn test_search_semantic_waits_for_warming_embedder() {
        // 回归(复查发现):启动初期的预热窗口(~250ms)内,semantic 请求
        // 曾采样一次 ready() 后静默降级 keyword。现在应有界等待预热完成
        // 并返回真正的向量结果(search_mode 如实上报)。
        let (app, store) =
            spawn_app_with_embedder(memvault_core::embedding::LazyEmbedder::delayed(
                Arc::new(FakeEmbedder),
                std::time::Duration::from_millis(40),
            ))
            .await;

        let mem = Memory::new(
            MemoryType::Fact,
            "vector me".to_string(),
            Priority::Reference,
            SourceAgent {
                id: "t".to_string(),
                agent_type: "g".to_string(),
                session_id: None,
            },
        );
        let id = mem.id.clone();
        store.save(mem).await.unwrap();
        store.set_embedding(&id, vec![0.1, 0.2, 0.3]).await.unwrap();

        let resp = app
            .client
            .post(format!("{}/api/search", app.base))
            .json(&serde_json::json!({ "query": "vector", "mode": "semantic" }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        let body: serde_json::Value = resp.json().await.unwrap();
        let results = body["data"].as_array().unwrap();
        assert!(
            !results.is_empty(),
            "semantic search must find the embedded memory"
        );
        assert_eq!(
            results[0]["search_mode"], "semantic",
            "a semantic query during warm-up must wait, not silently degrade to keyword"
        );
    }

    #[tokio::test]
    async fn test_stats_counts_skills_by_memory_type() {
        // 回归:skills 计数口径是 memory_type == Skill。携带遗留 skill_meta
        // 的普通 fact 不得计入;真技能必须计入(两行都有 skill_meta,只有
        // 类型能区分)。
        let (app, store) =
            spawn_app_with_embedder(memvault_core::embedding::LazyEmbedder::fixed(None)).await;

        let agent = SourceAgent {
            id: "t".to_string(),
            agent_type: "g".to_string(),
            session_id: None,
        };
        let mut skill = Memory::new(
            MemoryType::Skill,
            "deploy sop".to_string(),
            Priority::Reference,
            agent.clone(),
        );
        skill.skill_meta = Some(memvault_core::models::SkillMeta {
            trigger: None,
            steps: vec!["one".to_string()],
            verification: None,
            version: 1,
        });
        store.save(skill).await.unwrap();

        let mut legacy_fact = Memory::new(
            MemoryType::Fact,
            "fact with stale skill_meta".to_string(),
            Priority::Reference,
            agent,
        );
        legacy_fact.skill_meta = Some(memvault_core::models::SkillMeta {
            trigger: None,
            steps: vec![],
            verification: None,
            version: 1,
        });
        store.save(legacy_fact).await.unwrap();

        let resp = app
            .client
            .get(format!("{}/api/stats", app.base))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["data"]["total"], 2);
        assert_eq!(
            body["data"]["skills"], 1,
            "skills must count memory_type == Skill, not skill_meta presence"
        );
    }

    /// Same as `spawn_app`, but registers an "admin" agent with the given API key,
    /// so admin-only routes (list/delete/update/inbox/dedup/decay/promote/compliance)
    /// require `X-MemVault-Api-Key` to match.
    #[tokio::test]
    async fn test_save_reports_embedded_flag() {
        // P1 回归:POST /api/memories 响应必须含 `embedded`(无 embedder 时为 false)。
        let app = spawn_app(false).await;
        let (status, body) = save(
            &app,
            serde_json::json!({ "content": "embedded flag check" }),
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(body["data"]["embedded"], serde_json::json!(false));
        // No provider is expected here (fixed `None` holder, embeddings
        // deliberately off), so the omission is final, not pending backfill.
        assert_eq!(body["data"]["vector_pending"], serde_json::json!(false));
    }

    #[tokio::test]
    async fn test_search_emits_search_mode_and_hit_sources() {
        // P2 回归:REST 检索必须带 `search_mode` + `hit_sources`(vs:VS Code 等客户端依赖)。
        let app = spawn_app(false).await;
        save(&app, serde_json::json!({ "content": "沙箱环境部署完成了" })).await;

        let resp = app
            .client
            .post(format!("{}/api/search", app.base))
            .json(&serde_json::json!({ "query": "沙箱" }))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        let results = body["data"].as_array().unwrap();
        assert!(!results.is_empty());
        assert_eq!(results[0]["search_mode"], "keyword");
        let hit_sources = results[0]["hit_sources"].as_array().unwrap();
        assert!(
            hit_sources
                .iter()
                .any(|h| h.as_str().unwrap().starts_with("kw#")),
            "keyword search must tag a kw# source, got {:?}",
            hit_sources
        );
    }

    #[tokio::test]
    async fn test_search_min_score_filters_weak_matches() {
        // min_score 是置信度下限:高于所有候选 → 空列表(不是错误);
        // 省略 → 行为不变(back-compat)。
        let app = spawn_app(false).await;
        save(&app, serde_json::json!({ "content": "沙箱环境部署完成了" })).await;

        // Unset: unchanged behavior, result present with a score.
        let resp = app
            .client
            .post(format!("{}/api/search", app.base))
            .json(&serde_json::json!({ "query": "沙箱" }))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        let results = body["data"].as_array().unwrap();
        assert_eq!(results.len(), 1);
        let score = results[0]["score"].as_f64().unwrap();

        // Floor below the candidate: still returned.
        let resp = app
            .client
            .post(format!("{}/api/search", app.base))
            .json(&serde_json::json!({ "query": "沙箱", "min_score": score / 2.0 }))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["data"].as_array().unwrap().len(), 1);

        // Floor above every candidate: empty list, not an error.
        let resp = app
            .client
            .post(format!("{}/api/search", app.base))
            .json(&serde_json::json!({ "query": "沙箱", "min_score": score + 0.5 }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["ok"], true);
        assert!(body["data"].as_array().unwrap().is_empty());
    }

    #[tokio::test]
    async fn test_search_expand_relations_after_consolidation() {
        // End-to-end C3→C5: consolidate two near-identical facts (creating
        // consolidated_from provenance relations), then verify search with
        // expand_relations surfaces them.
        let app = spawn_app(false).await;
        // force_insert: this test deliberately seeds near-identical rows for
        // consolidation — delta-write would (correctly) merge them.
        save(
            &app,
            serde_json::json!({ "content": "the checkout service uses PostgreSQL 15", "force_insert": true }),
        )
        .await;
        save(
            &app,
            serde_json::json!({ "content": "the checkout service uses PostgreSQL 15.", "force_insert": true }),
        )
        .await;

        // Promote consolidates the two facts and records provenance relations.
        let resp = app
            .client
            .post(format!("{}/api/promote", app.base))
            .json(&serde_json::json!({}))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["data"]["consolidated_facts"], 1);

        // Search without expand_relations → no relations key.
        let resp = app
            .client
            .post(format!("{}/api/search", app.base))
            .json(&serde_json::json!({ "query": "checkout PostgreSQL" }))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        let results = body["data"].as_array().unwrap();
        assert!(results.iter().all(|r| r.get("relations").is_none()));

        // Search with expand_relations → the consolidated fact carries its
        // consolidated_from provenance.
        let resp = app
            .client
            .post(format!("{}/api/search", app.base))
            .json(&serde_json::json!({ "query": "checkout PostgreSQL", "expand_relations": true }))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        let results = body["data"].as_array().unwrap();
        let with_relations: Vec<&serde_json::Value> = results
            .iter()
            .filter(|r| r.get("relations").is_some())
            .collect();
        assert!(
            !with_relations.is_empty(),
            "the consolidated fact must expose its relations"
        );
        let rels = with_relations[0]["relations"].as_array().unwrap();
        assert!(
            rels.iter()
                .any(|rel| rel["predicate"] == "consolidated_from")
        );
    }

    #[tokio::test]
    async fn test_search_hybrid_without_provider_falls_back_to_keyword() {
        // 语义/混合模式在无 embedder 时必须优雅降级为 keyword 并如实上报 search_mode,
        // 而不是报错或假装做了语义检索(MCP 同规则)。
        let app = spawn_app(false).await;
        save(&app, serde_json::json!({ "content": "深色主题界面" })).await;

        for mode in ["semantic", "hybrid"] {
            let resp = app
                .client
                .post(format!("{}/api/search", app.base))
                .json(&serde_json::json!({ "query": "深色", "mode": mode }))
                .send()
                .await
                .unwrap();
            let body: serde_json::Value = resp.json().await.unwrap();
            assert!(body["ok"].as_bool().unwrap());
            let results = body["data"].as_array().unwrap();
            assert!(!results.is_empty());
            // 降级:实际走 keyword,并在每条结果上如实标注
            for r in results {
                assert_eq!(r["search_mode"], "keyword");
                assert!(r["hit_sources"].is_array());
            }
        }
    }

    async fn spawn_app_with_admin_key(admin_key: &str) -> TestApp {
        let store = Arc::new(SqliteStore::in_memory().unwrap());
        let router = Arc::new(MemoryRouter::with_registry(
            store.clone(),
            vec![AgentProfile {
                id: "admin".to_string(),
                agent_type: "general-assistant".to_string(),
                description: "admin".to_string(),
                inject_rules: InjectRules::default(),
                api_key: Some(admin_key.to_string()),
                inject_channel: None,
            }],
        ));
        let sqlite_store = Some(store.clone());
        let app = build_rest_router(
            store,
            sqlite_store,
            router,
            None,
            metrics(),
            memvault_core::embedding::LazyEmbedder::fixed(None),
            memvault_core::llm_extractor::LazyLlmExtractor::fixed(None),
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
        );
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        TestApp {
            base: format!("http://127.0.0.1:{}", addr.port()),
            client: reqwest::Client::new(),
        }
    }

    async fn spawn_app_with_keyed_agent(
        agent_id: &str,
        api_key: &str,
        scope: AuthScope,
    ) -> TestApp {
        let store = Arc::new(SqliteStore::in_memory().unwrap());
        let router = Arc::new(
            MemoryRouter::with_registry(
                store.clone(),
                vec![AgentProfile {
                    id: agent_id.to_string(),
                    agent_type: "coding-assistant".to_string(),
                    description: "keyed test agent".to_string(),
                    inject_rules: InjectRules::default(),
                    api_key: Some(api_key.to_string()),
                    inject_channel: None,
                }],
            )
            .with_auth_scope(scope),
        );
        let app = build_rest_router(
            store.clone(),
            Some(store),
            router,
            None,
            metrics(),
            memvault_core::embedding::LazyEmbedder::fixed(None),
            memvault_core::llm_extractor::LazyLlmExtractor::fixed(None),
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
        );
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        TestApp {
            base: format!("http://127.0.0.1:{}", addr.port()),
            client: reqwest::Client::new(),
        }
    }

    async fn save(
        app: &TestApp,
        body: serde_json::Value,
    ) -> (reqwest::StatusCode, serde_json::Value) {
        let resp = app
            .client
            .post(format!("{}/api/memories", app.base))
            .json(&body)
            .send()
            .await
            .unwrap();
        let status = resp.status();
        let json = resp.json().await.unwrap();
        (status, json)
    }

    /// Save through an explicitly authenticated agent. Admin-key fixtures use
    /// this to seed data before exercising the endpoint under test.
    async fn save_authenticated(
        app: &TestApp,
        body: serde_json::Value,
        agent_id: &str,
        api_key: &str,
    ) -> (reqwest::StatusCode, serde_json::Value) {
        let resp = app
            .client
            .post(format!("{}/api/memories", app.base))
            .header(ADMIN_AGENT_HEADER, agent_id)
            .header(API_KEY_HEADER, api_key)
            .json(&body)
            .send()
            .await
            .unwrap();
        let status = resp.status();
        let json = resp.json().await.unwrap();
        (status, json)
    }

    fn save_body(content: &str) -> serde_json::Value {
        serde_json::json!({ "content": content })
    }

    /// Markdown-backed counterpart to `spawn_app` — proves `AppState.store`'s
    /// `Arc<dyn MemoryStore>` generalization actually works over the REST
    /// API with the markdown backend, not just that it compiles.
    async fn spawn_app_markdown(dir: &std::path::Path) -> TestApp {
        let store: Arc<dyn MemoryStore> = Arc::new(
            memvault_core::storage::markdown::MarkdownStore::open(dir)
                .await
                .unwrap(),
        );
        let router = Arc::new(MemoryRouter::new(store.clone()));
        let app = build_rest_router(
            store,
            None,
            router,
            None,
            metrics(),
            memvault_core::embedding::LazyEmbedder::fixed(None),
            memvault_core::llm_extractor::LazyLlmExtractor::fixed(None),
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
        );
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        TestApp {
            base: format!("http://127.0.0.1:{}", addr.port()),
            client: reqwest::Client::new(),
        }
    }

    #[tokio::test]
    async fn test_save_and_search_against_markdown_backend() {
        let dir = std::env::temp_dir().join(format!(
            "memvault_mcp_rest_markdown_{}",
            Uuid::new_v4().simple()
        ));
        let app = spawn_app_markdown(&dir).await;

        let (status, saved) = save(&app, save_body("rest over markdown backend")).await;
        assert!(status.is_success());
        assert!(saved["ok"].as_bool().unwrap());

        let resp = app
            .client
            .post(format!("{}/api/search", app.base))
            .json(&serde_json::json!({ "query": "markdown backend", "mode": "keyword" }))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        let results = body["data"].as_array().unwrap();
        assert!(
            results
                .iter()
                .any(|r| r["memory"]["content"] == "rest over markdown backend"),
            "saved memory must be found over the REST API against the markdown backend"
        );

        let md_files: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.path().extension().is_some_and(|ext| ext == "md"))
            .collect();
        assert_eq!(md_files.len(), 1);

        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn test_outcome_records_episode() {
        let app = spawn_app(false).await;
        let resp = app
            .client
            .post(format!("{}/api/outcome", app.base))
            .json(&serde_json::json!({
                "task": "deploy the dashboard",
                "status": "failure",
                "cause": "missing env var",
                "task_type": "deploy",
                "agent_id": "tester",
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["ok"], true);
        assert_eq!(body["data"]["embedded"], false);
        assert!(
            body["data"]["outcome"]
                .to_string()
                .contains("deploy the dashboard")
        );
        // Rule-based reflection (no LLM configured in tests): the stated
        // cause yields a lesson with source "rule".
        assert_eq!(body["data"]["lesson"]["source"], "rule");
        assert!(
            body["data"]["lesson"]["lesson"]
                .to_string()
                .contains("missing env var")
        );
    }

    #[tokio::test]
    async fn test_outcome_rejects_low_value_success() {
        let app = spawn_app(false).await;
        let resp = app
            .client
            .post(format!("{}/api/outcome", app.base))
            .json(&serde_json::json!({
                "task": "改标注",
                "status": "success",
                "agent_id": "tester",
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 400);
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["ok"], false);
        assert!(
            body["error"]
                .as_str()
                .unwrap_or_default()
                .contains("success outcome rejected")
        );
    }

    #[tokio::test]
    async fn test_outcome_rejects_invalid_status() {
        let app = spawn_app(false).await;
        let resp = app
            .client
            .post(format!("{}/api/outcome", app.base))
            .json(&serde_json::json!({
                "task": "deploy",
                "status": "maybe",
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 400);
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["ok"], false);
    }

    #[tokio::test]
    async fn test_list_episodes_returns_recorded_outcomes() {
        let app = spawn_app(false).await;
        for (task, status) in [
            ("deploy a", "failure"),
            ("deploy the billing service", "success"),
        ] {
            let resp = app
                .client
                .post(format!("{}/api/outcome", app.base))
                .json(&serde_json::json!({
                    "task": task,
                    "status": status,
                    "task_type": "deploy",
                    "cause": "test cause",
                }))
                .send()
                .await
                .unwrap();
            assert_eq!(resp.status(), 200);
        }

        // All episodes.
        let resp = app
            .client
            .get(format!("{}/api/episodes", app.base))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["data"]["count"], 2);

        // Filter by status.
        let resp = app
            .client
            .get(format!("{}/api/episodes?status=failure", app.base))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["data"]["count"], 1);
        assert_eq!(body["data"]["episodes"][0]["task"], "deploy a");
        // The failure had a cause, so rule reflection attached a lesson.
        assert!(body["data"]["episodes"][0]["lesson"].is_string());
    }

    #[tokio::test]
    async fn test_list_episodes_rejects_invalid_status() {
        let app = spawn_app(false).await;
        let resp = app
            .client
            .get(format!("{}/api/episodes?status=bogus", app.base))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 400);
    }

    #[tokio::test]
    async fn test_memory_relations_endpoint_returns_envelope() {
        let app = spawn_app(false).await;
        // Unknown id: collect_relations yields an empty list, not an error —
        // the endpoint is a thin read-only wrapper over the relation store.
        let resp = app
            .client
            .get(format!("{}/api/memories/nonexistent/relations", app.base))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        let json: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(json["ok"], true);
        assert_eq!(json["data"], serde_json::json!([]));
    }

    #[tokio::test]
    async fn test_memory_evidence_endpoint_unknown_id_is_404() {
        let app = spawn_app(false).await;
        // Evidence is a single-point lookup: an unknown memory is 404,
        // unlike relations (symmetric both ends) which answer empty.
        let resp = app
            .client
            .get(format!("{}/api/memories/nonexistent/evidence", app.base))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 404);
    }

    #[tokio::test]
    async fn test_health_returns_ok() {
        let app = spawn_app(false).await;
        let resp = app
            .client
            .get(format!("{}/health", app.base))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        assert_eq!(resp.text().await.unwrap(), "ok");
    }

    #[tokio::test]
    async fn test_metrics_endpoint_renders() {
        let app = spawn_app(false).await;
        // Record through the same metrics facade the handlers use. The recorder
        // is process-wide and installed once, so without our own sample this
        // test depends on whichever sibling tests happened to run first.
        metrics::counter!("memvault_metrics_probe_total").increment(1);
        let resp = app
            .client
            .get(format!("{}/metrics", app.base))
            .send()
            .await
            .unwrap();
        assert!(resp.status().is_success());
        assert!(resp.text().await.unwrap().contains("memvault"));
    }

    struct InputContractEmbedder {
        calls: Arc<std::sync::atomic::AtomicUsize>,
    }

    #[async_trait::async_trait]
    impl memvault_core::embedding::EmbeddingProvider for InputContractEmbedder {
        async fn embed(&self, texts: &[String]) -> memvault_core::error::Result<Vec<Vec<f32>>> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(texts.iter().map(|_| vec![0.1, 0.2, 0.3]).collect())
        }

        fn dimension(&self) -> usize {
            3
        }
    }

    #[tokio::test]
    async fn test_save_rejects_invalid_enums_without_writing_or_embedding() {
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (app, store) =
            spawn_app_with_embedder(LazyEmbedder::fixed(Some(Arc::new(InputContractEmbedder {
                calls: calls.clone(),
            }))))
            .await;
        for field in ["priority", "type", "visibility"] {
            for value in ["INVALID", ""] {
                let mut input = serde_json::json!({
                    "content": "owned REST input contract fixture", "force_insert": true,
                });
                input[field] = serde_json::json!(value);
                let (status, body) = save(&app, input).await;
                assert_eq!(status, 400, "{field}: {body}");
                assert_eq!(body["ok"], false);
                assert!(body["error"].as_str().unwrap().contains(field));
                assert!(store.list(None, 100, 0).await.unwrap().is_empty());
                assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
            }
        }
    }

    #[tokio::test]
    async fn test_search_rejects_invalid_mode_before_retrieval_even_with_zero_cap() {
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (app, store) =
            spawn_app_with_embedder(LazyEmbedder::fixed(Some(Arc::new(InputContractEmbedder {
                calls: calls.clone(),
            }))))
            .await;
        let fixture = store
            .save(Memory::new(
                MemoryType::Fact,
                "owned REST searchable enumfixture".to_string(),
                Priority::Reference,
                SourceAgent {
                    id: "fixture".to_string(),
                    agent_type: "test".to_string(),
                    session_id: None,
                },
            ))
            .await
            .unwrap();
        for top_k in [0, 10] {
            for mode in ["INVALID", ""] {
                let response = app
                    .client
                    .post(format!("{}/api/search", app.base))
                    .json(&serde_json::json!({
                        "query": "enumfixture", "mode": mode, "top_k": top_k,
                    }))
                    .send()
                    .await
                    .unwrap();
                assert_eq!(response.status(), 400);
                let body: serde_json::Value = response.json().await.unwrap();
                assert_eq!(body["ok"], false);
                assert!(body["error"].as_str().unwrap().contains("mode"));
                let row = store.get(&fixture.id).await.unwrap();
                assert_eq!(row.access_count, fixture.access_count);
                assert_eq!(row.last_read_at, fixture.last_read_at);
                assert_eq!(row.updated_at, fixture.updated_at);
                assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
            }
        }
    }

    #[tokio::test]
    async fn test_extract_rejects_invalid_mode_without_auto_save_or_embedding() {
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (app, store) =
            spawn_app_with_embedder(LazyEmbedder::fixed(Some(Arc::new(InputContractEmbedder {
                calls: calls.clone(),
            }))))
            .await;
        for auto_save in [false, true] {
            for mode in ["INVALID", ""] {
                let response = app
                    .client
                    .post(format!("{}/api/extract", app.base))
                    .json(&serde_json::json!({
                        "text": "I prefer owned REST input contract fixtures",
                        "mode": mode, "auto_save": auto_save,
                    }))
                    .send()
                    .await
                    .unwrap();
                assert_eq!(response.status(), 400);
                let body: serde_json::Value = response.json().await.unwrap();
                assert_eq!(body["ok"], false);
                assert!(body["error"].as_str().unwrap().contains("mode"));
                assert!(store.list(None, 100, 0).await.unwrap().is_empty());
                assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
            }
        }
    }

    #[tokio::test]
    async fn test_update_rejects_invalid_visibility_without_mutating_memory() {
        let (app, store) = spawn_app_with_embedder(LazyEmbedder::fixed(None)).await;
        let (status, body) = save(
            &app,
            serde_json::json!({
                "content": "owned visibility fixture", "visibility": "shared",
            }),
        )
        .await;
        assert_eq!(status, 200);
        let id = body["data"]["id"].as_str().unwrap();
        let before = store.get(id).await.unwrap();
        for visibility in ["INVALID", ""] {
            let response = app
                .client
                .put(format!("{}/api/memories/{id}", app.base))
                .json(&serde_json::json!({"visibility": visibility}))
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), 400);
            let body: serde_json::Value = response.json().await.unwrap();
            assert!(body["error"].as_str().unwrap().contains("visibility"));
            let after = store.get(id).await.unwrap();
            assert_eq!(after.visibility, before.visibility);
            assert_eq!(after.updated_at, before.updated_at);
        }
    }

    #[tokio::test]
    async fn test_search_mode_defaults_and_case_aliases_are_preserved() {
        let app = spawn_app(false).await;
        for mode in [None, Some("Keyword"), Some("SEMANTIC"), Some("Hybrid")] {
            let mut input = serde_json::json!({"query": "owned fixture", "top_k": 0});
            if let Some(mode) = mode {
                input["mode"] = serde_json::json!(mode);
            }
            let response = app
                .client
                .post(format!("{}/api/search", app.base))
                .json(&input)
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), 200);
            let body: serde_json::Value = response.json().await.unwrap();
            assert_eq!(body["data"], serde_json::json!([]));
        }
    }

    #[tokio::test]
    async fn test_save_enum_defaults_and_case_aliases_are_preserved() {
        let (app, store) = spawn_app_with_embedder(LazyEmbedder::fixed(None)).await;
        let (status, body) = save(
            &app,
            serde_json::json!({
                "content": "owned default enum fixture",
            }),
        )
        .await;
        assert_eq!(status, 200);
        let row = store
            .get(body["data"]["id"].as_str().unwrap())
            .await
            .unwrap();
        assert_eq!(row.priority, Priority::Reference);
        assert_eq!(row.memory_type, MemoryType::Fact);
        assert_eq!(row.visibility, Visibility::Scoped);
        for (priority, memory_type, visibility) in [
            ("must", "PREFERENCE", "Shared"),
            ("Reference", "Fact", "SCOPED"),
            ("background", "EPISODE", "Shared"),
            ("MUST", "Entity", "SCOPED"),
            ("REFERENCE", "Skill", "Shared"),
        ] {
            let (status, body) = save(
                &app,
                serde_json::json!({
                    "content": format!("owned alias fixture {memory_type}"),
                    "priority": priority, "type": memory_type, "visibility": visibility,
                    "force_insert": true,
                }),
            )
            .await;
            assert_eq!(status, 200, "{body}");
            let row = store
                .get(body["data"]["id"].as_str().unwrap())
                .await
                .unwrap();
            assert_eq!(
                serde_json::to_value(row.priority).unwrap(),
                priority.to_uppercase()
            );
            assert_eq!(
                serde_json::to_value(row.memory_type).unwrap(),
                memory_type.to_lowercase()
            );
            assert_eq!(
                serde_json::to_value(row.visibility).unwrap(),
                visibility.to_lowercase()
            );
        }
    }

    #[tokio::test]
    async fn test_extract_mode_default_and_canonical_modes_are_preserved() {
        let (app, store) = spawn_app_with_embedder(LazyEmbedder::fixed(None)).await;
        for mode in [None, Some("rule"), Some("llm")] {
            let mut input = serde_json::json!({"text": "I prefer owned deterministic fixtures"});
            if let Some(mode) = mode {
                input["mode"] = serde_json::json!(mode);
            }
            let response = app
                .client
                .post(format!("{}/api/extract", app.base))
                .json(&input)
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), 200);
            let body: serde_json::Value = response.json().await.unwrap();
            assert!(body["data"]["coverage"].is_object());
            assert_eq!(body["data"]["fallback_used"], mode == Some("llm"));
            assert!(store.list(None, 100, 0).await.unwrap().is_empty());
        }
    }

    #[tokio::test]
    async fn test_save_memory_with_defaults() {
        let app = spawn_app(false).await;
        let (status, body) = save(&app, save_body("prefers Python")).await;
        assert_eq!(status, 200);
        assert_eq!(body["ok"], true);
        let id = body["data"]["id"].as_str().unwrap();
        assert!(id.starts_with("mem_"));
    }

    #[tokio::test]
    async fn test_save_accepts_occurred_at_on_the_direct_path() {
        // Event-time used to be settable only through the *extraction* endpoints,
        // so a dated transcript ingested by direct save lost its dates and the
        // `occurred_from`/`occurred_to` window had nothing to select on.
        let app = spawn_app(false).await;
        let (status, body) = save(
            &app,
            serde_json::json!({
                "content": "the database was migrated in march",
                "occurred_at": "2026-03-10T09:30:00Z",
            }),
        )
        .await;
        assert_eq!(status, 200);
        let id = body["data"]["id"].as_str().unwrap();

        let resp = app
            .client
            .get(format!("{}/api/memories", app.base))
            .send()
            .await
            .unwrap();
        let listed: serde_json::Value = resp.json().await.unwrap();
        let mem = listed["data"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["id"].as_str() == Some(id))
            .expect("the saved memory must be listed");
        assert_eq!(
            mem["occurred_at"].as_str(),
            Some("2026-03-10T09:30:00Z"),
            "event-time must survive the direct save path"
        );
        assert_ne!(
            mem["created_at"].as_str(),
            mem["occurred_at"].as_str(),
            "ingest-time and event-time are separate axes (§9.6)"
        );
    }

    #[tokio::test]
    async fn test_save_rejects_a_malformed_occurred_at() {
        // An error rather than a silent `None`: a mistyped date that quietly
        // became "no date" would lose the axis with no signal, and nothing
        // downstream could tell it had ever been supplied.
        let app = spawn_app(false).await;
        let (status, body) = save(
            &app,
            serde_json::json!({
                "content": "some dated fact",
                "occurred_at": "march the tenth",
            }),
        )
        .await;
        assert_eq!(status, 400, "{body}");
        assert!(
            body["error"].as_str().unwrap().contains("occurred_at"),
            "{body}"
        );
    }

    #[tokio::test]
    async fn test_save_treats_a_blank_occurred_at_as_absent() {
        // A caller that round-trips every field sends `""` for the ones it has no
        // value for; that must mean "not supplied", not "parse error".
        let app = spawn_app(false).await;
        let (status, _) = save(
            &app,
            serde_json::json!({ "content": "an undated fact", "occurred_at": "   " }),
        )
        .await;
        assert_eq!(status, 200);
    }

    #[tokio::test]
    async fn test_search_rejects_an_inverted_event_time_window() {
        let app = spawn_app(false).await;
        let resp = app
            .client
            .post(format!("{}/api/search", app.base))
            .json(&serde_json::json!({
                "query": "anything",
                "mode": "keyword",
                "occurred_from": "2026-06-01T00:00:00Z",
                "occurred_to": "2026-01-01T00:00:00Z",
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 400);
        let body: serde_json::Value = resp.json().await.unwrap();
        assert!(
            body["error"].as_str().unwrap().contains("occurred_from"),
            "an inverted window must be reported, not answered with an empty \
             result the caller would debug as missing data: {body}"
        );
    }

    #[tokio::test]
    async fn test_save_memory_parses_priority_and_type() {
        let app = spawn_app(false).await;
        let (status, _) = save(
            &app,
            serde_json::json!({
                "content": "always run tests",
                "priority": "MUST",
                "type": "preference",
                "namespace": "project:myapp",
                "instruction": "run before every commit",
                "tags": ["testing"],
            }),
        )
        .await;
        assert_eq!(status, 200);

        let resp = app
            .client
            .get(format!("{}/api/memories?namespace=project:myapp", app.base))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        let items = body["data"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["priority"], "MUST");
        assert_eq!(items[0]["type"], "preference");
        assert_eq!(items[0]["instruction"], "run before every commit");
        assert_eq!(items[0]["tags"], serde_json::json!(["testing"]));
    }

    #[tokio::test]
    async fn test_save_memory_background_and_skill_types() {
        let app = spawn_app(false).await;
        let (status, _) = save(
            &app,
            serde_json::json!({ "content": "deploy steps", "priority": "BACKGROUND", "type": "skill" }),
        )
        .await;
        assert_eq!(status, 200);

        let resp = app
            .client
            .get(format!("{}/api/memories", app.base))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        let items = body["data"].as_array().unwrap();
        assert_eq!(items[0]["priority"], "BACKGROUND");
        assert_eq!(items[0]["type"], "skill");
    }

    #[tokio::test]
    async fn test_search_roundtrip_and_filters() {
        let app = spawn_app(false).await;
        save(
            &app,
            serde_json::json!({ "content": "likes matcha", "namespace": "global" }),
        )
        .await;
        save(
            &app,
            serde_json::json!({ "content": "dislikes coffee", "namespace": "project:other" }),
        )
        .await;

        // namespace filter
        let resp = app
            .client
            .post(format!("{}/api/search", app.base))
            .json(&serde_json::json!({ "query": "likes", "namespace": "global" }))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        let results = body["data"].as_array().unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0]["memory"]["content"], "likes matcha");

        // top_k + wrong-key auth is tolerated for unregistered agents
        let resp = app
            .client
            .post(format!("{}/api/search", app.base))
            .json(&serde_json::json!({ "query": "es", "top_k": 1, "agent_id": "bob" }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
    }

    /// top_k=0 is the caller's explicit "no memories" cap: every mode must
    /// return an empty result list — not an error, and not one leaked row
    /// (the old keyword-mode clamp-to-1 behavior). Mirrors MCP search_memory.
    #[tokio::test]
    async fn test_search_top_k_zero_returns_empty() {
        let app = spawn_app(false).await;
        save(
            &app,
            serde_json::json!({ "content": "prefers short answers in chinese", "namespace": "global" }),
        )
        .await;

        // No embedder in this app: "hybrid" exercises the degraded
        // hybrid→keyword path — the one that historically leaked a row.
        for mode in ["keyword", "semantic", "hybrid"] {
            let resp = app
                .client
                .post(format!("{}/api/search", app.base))
                .json(&serde_json::json!({
                    "query": "chinese",
                    "top_k": 0,
                    "mode": mode,
                    "namespace": "global",
                }))
                .send()
                .await
                .unwrap();
            assert_eq!(resp.status(), 200, "mode={mode} top_k=0 must succeed");
            let body: serde_json::Value = resp.json().await.unwrap();
            assert_eq!(body["ok"], true);
            let results = body["data"].as_array().unwrap();
            assert!(
                results.is_empty(),
                "mode={mode} with top_k=0 must return [], got: {body}"
            );
        }

        // Positive control: the same query with a normal top_k still finds it.
        let resp = app
            .client
            .post(format!("{}/api/search", app.base))
            .json(&serde_json::json!({
                "query": "chinese",
                "top_k": 5,
                "mode": "keyword",
                "namespace": "global",
            }))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        let results = body["data"].as_array().unwrap();
        assert_eq!(results.len(), 1, "top_k=5 must still return the match");
    }

    /// A caller-supplied top_k of `usize::MAX` must not size any allocation
    /// (CWE-770/789, code-scanning #16): every mode clamps to `MAX_TOP_K`
    /// up front and returns the actual matches — no panic, no OOM, no
    /// multi-gigabyte candidate buffer.
    #[tokio::test]
    async fn test_search_huge_top_k_is_clamped() {
        let app = spawn_app(false).await;
        save(
            &app,
            serde_json::json!({ "content": "prefers clamped top_k", "namespace": "global" }),
        )
        .await;

        for mode in ["keyword", "semantic", "hybrid"] {
            let resp = app
                .client
                .post(format!("{}/api/search", app.base))
                .json(&serde_json::json!({
                    "query": "clamped",
                    "top_k": usize::MAX,
                    "mode": mode,
                    "namespace": "global",
                }))
                .send()
                .await
                .unwrap();
            assert_eq!(resp.status(), 200, "mode={mode} huge top_k must succeed");
            let body: serde_json::Value = resp.json().await.unwrap();
            assert_eq!(body["ok"], true);
            let results = body["data"].as_array().unwrap();
            assert_eq!(
                results.len(),
                1,
                "mode={mode} with top_k=usize::MAX must return just the match, got: {body}"
            );
        }
    }

    #[tokio::test]
    async fn test_search_response_nests_memory_with_full_fields() {
        // Regression test: VS Code / Obsidian both expect `{ memory: {...}, score }`,
        // not a flat record — and `memory` needs layer/skill_meta/namespace/etc,
        // not just content/instruction/priority/tags.
        let app = spawn_app(false).await;
        save(
            &app,
            serde_json::json!({
                "content": "deploy checklist",
                "priority": "MUST",
                "type": "skill",
                "namespace": "project:x",
            }),
        )
        .await;

        let resp = app
            .client
            .post(format!("{}/api/search", app.base))
            .json(&serde_json::json!({ "query": "deploy" }))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        let results = body["data"].as_array().unwrap();
        assert_eq!(results.len(), 1);
        let mem = &results[0]["memory"];
        assert_eq!(mem["content"], "deploy checklist");
        assert_eq!(mem["priority"], "MUST");
        assert_eq!(mem["type"], "skill");
        assert_eq!(mem["namespace"], "project:x");
        assert_eq!(mem["layer"], "L3");
        assert!(mem["human_reviewed"].is_boolean());
        assert!(mem["updated_at"].is_string());
        assert!(results[0]["score"].is_number());
    }

    /// Regression: REST used to return raw merge order while MCP's
    /// search_memory applied the reranker's authority-tier signal — same
    /// query, different ranking depending on transport.
    #[tokio::test]
    async fn test_search_reranks_by_authority_tier() {
        let app = spawn_app(false).await;
        save(&app, save_body("authority signal check")).await;
        // force_insert: the rerank test needs two rows with identical content.
        save(
            &app,
            serde_json::json!({
                "content": "authority signal check",
                "tags": ["decision"],
                "force_insert": true,
            }),
        )
        .await;

        let resp = app
            .client
            .post(format!("{}/api/search", app.base))
            .json(&serde_json::json!({ "query": "authority signal check" }))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        let results = body["data"].as_array().unwrap();
        assert_eq!(results.len(), 2);
        assert_eq!(
            results[0]["memory"]["tags"],
            serde_json::json!(["decision"]),
            "decision-tagged memory should rank first: {}",
            body
        );
    }

    #[tokio::test]
    async fn test_list_memories_returns_full_fields() {
        // Regression test: list previously omitted layer/skill_meta/access_count/
        // decay_score/created_at/updated_at, which every client's `Memory` type expects.
        let app = spawn_app(false).await;
        save(
            &app,
            serde_json::json!({ "content": "full fields check", "priority": "REFERENCE" }),
        )
        .await;

        let resp = app
            .client
            .get(format!("{}/api/memories", app.base))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        let items = body["data"].as_array().unwrap();
        let mem = &items[0];
        assert_eq!(mem["layer"], "L2");
        assert!(mem["access_count"].is_number());
        assert!(mem["decay_score"].is_number());
        assert!(mem["created_at"].is_string());
        assert!(mem["updated_at"].is_string());
        assert!(mem["skill_meta"].is_null());
    }

    #[tokio::test]
    async fn test_list_memories_pagination() {
        let app = spawn_app(false).await;
        for i in 0..5 {
            // force_insert: after tokenize these contents are identical
            // (single digits dropped); pagination needs five distinct rows.
            save(
                &app,
                serde_json::json!({ "content": format!("memory {}", i), "force_insert": true }),
            )
            .await;
        }
        let resp = app
            .client
            .get(format!("{}/api/memories?limit=3", app.base))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["data"].as_array().unwrap().len(), 3);
    }

    fn transport_fixture_state() -> AppState {
        let mut state = session_fixture_state(InjectChannel::Mcp);
        state.router = Arc::new(MemoryRouter::new(state.store.clone()));
        state.embedder = LazyEmbedder::fixed(Some(Arc::new(FakeEmbedder)));
        state.compliance = None;
        state
    }

    fn transport_fixture_memory(id: &str, content: &str) -> Memory {
        let mut memory = Memory::new(
            MemoryType::Fact,
            content.to_string(),
            Priority::Reference,
            SourceAgent {
                id: "fixture".to_string(),
                agent_type: "test".to_string(),
                session_id: None,
            },
        );
        memory.id = id.to_string();
        memory
    }

    async fn transport_fixture_search(
        state: &AppState,
        body: serde_json::Value,
    ) -> (HeaderMap, serde_json::Value) {
        let response = search_memories(
            State(state.clone()),
            HeaderMap::new(),
            Json(serde_json::from_value(body).unwrap()),
        )
        .await
        .unwrap_or_else(|(status, Json(error))| {
            panic!("search failed ({status}): {:?}", error.error)
        })
        .into_response();
        assert_eq!(response.status(), StatusCode::OK);
        let headers = response.headers().clone();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        (headers, serde_json::from_slice(&bytes).unwrap())
    }

    #[tokio::test]
    async fn test_query_aware_search_filters_before_fusion_and_refills_semantic() {
        let state = transport_fixture_state();
        let stamp = |s: &str| {
            chrono::DateTime::parse_from_rfc3339(s)
                .unwrap()
                .with_timezone(&chrono::Utc)
        };
        let mut fact = transport_fixture_memory("mem_fact", "fixturekeyword fact");
        fact.namespace = "project:filter".to_string();
        fact.occurred_at = Some(stamp("2020-03-10T00:00:00Z"));
        state.store.save(fact.clone()).await.unwrap();
        for i in 0..8 {
            let mut skill =
                transport_fixture_memory(&format!("mem_skill_{i}"), "unrelated procedure");
            skill.memory_type = MemoryType::Skill;
            skill.namespace = fact.namespace.clone();
            skill.occurred_at = Some(stamp("2020-04-10T00:00:00Z"));
            state
                .store
                .save_with_embedding(skill, vec![0.1, 0.2, 0.3])
                .await
                .unwrap();
        }
        let query = serde_json::json!({
            "query": "fixturekeyword", "mode": "hybrid", "top_k": 1, "namespace": "project:Filter",
            "occurred_from": "2020-03-01T00:00:00Z", "occurred_to": "2020-03-31T23:59:59Z",
        });
        let (headers, hybrid) = transport_fixture_search(&state, query.clone()).await;
        assert_eq!(hybrid["data"].as_array().unwrap().len(), 1);
        assert_eq!(hybrid["data"][0]["memory"]["id"], fact.id);
        assert_eq!(
            hybrid["data"][0]["hit_sources"],
            serde_json::json!(["kw#1"])
        );
        assert_eq!(headers["x-memvault-vector-scan-incomplete"], "false");

        state
            .store
            .set_embedding(&fact.id, vec![0.3, 0.2, 0.1])
            .await
            .unwrap();
        let mut query = query;
        query["mode"] = serde_json::json!("semantic");
        let (headers, semantic) = transport_fixture_search(&state, query).await;
        assert_eq!(semantic["data"].as_array().unwrap().len(), 1);
        assert_eq!(semantic["data"][0]["memory"]["id"], fact.id);
        assert_eq!(
            semantic["data"][0]["hit_sources"],
            serde_json::json!(["vec#1"])
        );
        assert_eq!(headers["x-memvault-search-mode"], "semantic");
        assert_eq!(headers["x-memvault-vector-requested-top-k"], "1");
        assert_eq!(state.store.get(&fact.id).await.unwrap().access_count, 0);
    }

    #[tokio::test]
    async fn test_query_aware_search_preserves_historical_keyword_and_vector_sources() {
        let state = transport_fixture_state();
        let stamp = |s: &str| {
            chrono::DateTime::parse_from_rfc3339(s)
                .unwrap()
                .with_timezone(&chrono::Utc)
        };
        let mut fact = transport_fixture_memory("mem_history_fact", "historicneedle original fact");
        fact.namespace = "project:past".to_string();
        fact.created_at = stamp("2020-01-01T00:00:00Z");
        fact.updated_at = fact.created_at;
        fact.occurred_at = Some(stamp("2020-03-10T00:00:00Z"));
        state
            .store
            .save_with_embedding(fact.clone(), vec![0.3, 0.2, 0.1])
            .await
            .unwrap();
        let mut current = fact.clone();
        current.content = "replacement wording".to_string();
        current.namespace = "project:present".to_string();
        current.occurred_at = Some(stamp("2020-04-10T00:00:00Z"));
        state.store.update(current).await.unwrap();
        state
            .store
            .set_embedding(&fact.id, vec![0.3, 0.2, 0.1])
            .await
            .unwrap();
        let mut later = transport_fixture_memory("mem_later", "historicneedle future fact");
        later.namespace = fact.namespace.clone();
        later.created_at = stamp("2021-01-01T00:00:00Z");
        later.updated_at = later.created_at;
        later.occurred_at = fact.occurred_at;
        state
            .store
            .save_with_embedding(later, vec![0.1, 0.2, 0.3])
            .await
            .unwrap();
        for mode in ["semantic", "hybrid"] {
            let (_, response) = transport_fixture_search(&state, serde_json::json!({
                "query": "historicneedle", "mode": mode, "top_k": 1, "namespace": "project:Past",
                "as_of": "2020-06-01T00:00:00Z", "occurred_from": "2020-03-01T00:00:00Z",
                "occurred_to": "2020-03-31T23:59:59Z",
            })).await;
            let rows = response["data"].as_array().unwrap();
            assert_eq!(rows.len(), 1, "mode={mode}: {response}");
            assert_eq!(rows[0]["memory"]["id"], fact.id);
            assert_eq!(rows[0]["memory"]["content"], fact.content);
            assert_eq!(rows[0]["memory"]["namespace"], fact.namespace);
            assert!(rows[0]["as_of_source"].is_object());
            let sources = rows[0]["hit_sources"].as_array().unwrap();
            assert!(sources.contains(&serde_json::json!("vec#1")));
            if mode == "hybrid" {
                assert!(
                    sources.contains(&serde_json::json!("hist-kw#1")),
                    "{sources:?}"
                );
                assert!(!sources.contains(&serde_json::json!("kw#1")));
            }
        }
    }

    #[tokio::test]
    async fn test_query_aware_search_reports_incomplete_scan_with_zero_hits() {
        let state = transport_fixture_state();
        for i in 0..=memvault_core::storage::MAX_VECTOR_SCAN_CANDIDATES {
            let memory = transport_fixture_memory(&format!("mem_scan_{i:04}"), "dimension fixture");
            state
                .store
                .save_with_embedding(memory, vec![1.0, 0.0])
                .await
                .unwrap();
        }
        let (headers, response) = transport_fixture_search(
            &state,
            serde_json::json!({
                "query": "missing", "mode": "semantic", "top_k": 1,
            }),
        )
        .await;
        assert_eq!(response["data"], serde_json::json!([]));
        assert_eq!(headers["x-memvault-search-mode"], "semantic");
        assert!(!headers.contains_key("x-memvault-search-fallback"));
        assert_eq!(headers["x-memvault-vector-requested-top-k"], "1");
        assert_eq!(headers["x-memvault-vector-processed-candidates"], "2000");
        assert_eq!(headers["x-memvault-vector-scan-limit"], "2000");
        assert_eq!(headers["x-memvault-vector-scan-incomplete"], "true");
        let (headers, zero) = transport_fixture_search(
            &state,
            serde_json::json!({
                "query": "missing", "mode": "semantic", "top_k": 0,
            }),
        )
        .await;
        assert_eq!(zero["data"], serde_json::json!([]));
        assert_eq!(headers["x-memvault-search-mode"], "not-executed");
        assert!(!headers.contains_key("x-memvault-vector-scan-incomplete"));
    }

    fn sync_fixture_url(app: &TestApp, pairs: &[(&str, &str)]) -> reqwest::Url {
        let mut url = reqwest::Url::parse(&format!("{}/api/sync/memories", app.base)).unwrap();
        for (key, value) in pairs {
            url.query_pairs_mut().append_pair(key, value);
        }
        url
    }

    #[tokio::test]
    async fn test_sync_page_http_membership_cursor_clamp_and_record_contract() {
        let (app, store) = spawn_app_with_embedder(LazyEmbedder::fixed(None)).await;
        for i in 0..=MAX_TOP_K {
            let mut memory = transport_fixture_memory(&format!("mem_sync_{i:04}"), "sync record");
            memory.namespace = "project:sync".to_string();
            if i == 0 {
                memory.priority = Priority::Must;
                memory.memory_type = MemoryType::Skill;
                memory.skill_meta = Some(SkillMeta {
                    trigger: Some("fixture".to_string()),
                    steps: vec!["step".to_string()],
                    verification: None,
                    version: 1,
                });
                memory.proposes_supersede_of = Some("mem_absent_target".to_string());
                memory.expires_at = Some(chrono::Utc::now() - chrono::Duration::days(1));
            }
            store.save(memory).await.unwrap();
        }
        let first: serde_json::Value = app
            .client
            .get(sync_fixture_url(
                &app,
                &[("namespace", "project:Sync"), ("limit", "999999")],
            ))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let data = &first["data"];
        assert_eq!(first["ok"], true);
        assert_eq!(data["records"].as_array().unwrap().len(), MAX_TOP_K);
        assert_eq!(data["total_count"], MAX_TOP_K + 1);
        assert_eq!(data["has_more"], true);
        assert_eq!(data["membership_digest"].as_str().unwrap().len(), 64);
        let record = &data["records"][0];
        assert_eq!(record["id"], "mem_sync_0000");
        assert_eq!(record["priority"], "MUST");
        assert_eq!(record["type"], "skill");
        assert_eq!(record["source_agent"], "fixture");
        assert_eq!(record["proposes_supersede_of"], "mem_absent_target");
        assert!(record["expires_at"].is_string());
        let persisted = store.get("mem_sync_0000").await.unwrap();
        assert_eq!(record, &memory_to_json(&persisted));
        assert_eq!(persisted.access_count, 0);
        let cursor = data["next_cursor"].as_str().unwrap();
        assert_eq!(cursor.len(), 67);
        assert!(cursor.is_ascii());
        let second: serde_json::Value = app
            .client
            .get(sync_fixture_url(
                &app,
                &[
                    ("namespace", "project:sync"),
                    ("limit", "1000"),
                    ("cursor", cursor),
                ],
            ))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(second["data"]["records"].as_array().unwrap().len(), 1);
        assert_eq!(second["data"]["records"][0]["id"], "mem_sync_1000");
        assert_eq!(second["data"]["has_more"], false);
        assert_eq!(second["data"]["next_cursor"], serde_json::Value::Null);
        assert_eq!(second["data"]["total_count"], data["total_count"]);
        assert_eq!(
            second["data"]["membership_digest"],
            data["membership_digest"]
        );
        let legacy: serde_json::Value = app
            .client
            .get(format!(
                "{}/api/memories?limit=1&namespace=project:sync",
                app.base
            ))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(legacy["data"].as_array().unwrap().len(), 1);

        let wrong_namespace = app
            .client
            .get(sync_fixture_url(
                &app,
                &[("namespace", "project:other"), ("cursor", cursor)],
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(wrong_namespace.status(), StatusCode::BAD_REQUEST);
        let mut inserted = transport_fixture_memory("mem_added", "added sync record");
        inserted.namespace = "project:sync".to_string();
        store.save(inserted).await.unwrap();
        let after_insert: serde_json::Value = app
            .client
            .get(format!(
                "{}/api/sync/memories?namespace=project:sync&limit=1",
                app.base
            ))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(after_insert["data"]["total_count"], MAX_TOP_K + 2);
        assert_ne!(
            after_insert["data"]["membership_digest"],
            data["membership_digest"]
        );
        store.delete("mem_added").await.unwrap();
        let after_delete: serde_json::Value = app
            .client
            .get(format!(
                "{}/api/sync/memories?namespace=project:sync&limit=1",
                app.base
            ))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(after_delete["data"]["total_count"], MAX_TOP_K + 1);
        assert_eq!(
            after_delete["data"]["membership_digest"],
            data["membership_digest"]
        );
    }

    #[tokio::test]
    async fn test_sync_page_http_auth_and_invalid_cursors() {
        let app = spawn_app_with_admin_key("sync-test-key").await;
        for agent in ["admin", "unregistered"] {
            let response = app
                .client
                .get(sync_fixture_url(&app, &[("cursor", "missing")]))
                .header(ADMIN_AGENT_HEADER, agent)
                .header(API_KEY_HEADER, "wrong-key")
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        }
        for cursor in ["", "missing", "invalid\nvalue", &"界".repeat(1025)] {
            let response = app
                .client
                .get(sync_fixture_url(&app, &[("cursor", cursor)]))
                .header(API_KEY_HEADER, "sync-test-key")
                .send()
                .await
                .unwrap();
            assert_eq!(
                response.status(),
                StatusCode::BAD_REQUEST,
                "cursor={cursor:?}"
            );
        }
        let response = app
            .client
            .get(format!("{}/api/sync/memories?limit=0", app.base))
            .header(API_KEY_HEADER, "sync-test-key")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let empty: serde_json::Value = app
            .client
            .get(format!("{}/api/sync/memories", app.base))
            .header(API_KEY_HEADER, "sync-test-key")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(empty["data"]["records"], serde_json::json!([]));
        assert_eq!(empty["data"]["has_more"], false);
        assert_eq!(empty["data"]["total_count"], 0);
        assert_eq!(
            empty["data"]["membership_digest"].as_str().unwrap().len(),
            64
        );
    }

    #[tokio::test]
    async fn test_sync_page_http_opaque_cursor_supports_unicode_long_and_control_ids() {
        let (app, store) = spawn_app_with_embedder(LazyEmbedder::fixed(None)).await;
        let mut ids = vec![
            "mem_界".to_string(),
            "mem_龍".to_string(),
            format!("mem_{}", "界".repeat(1025)),
            "mem_control\nvalue".to_string(),
            "mem_control\u{0000}value".to_string(),
        ];
        ids.sort();
        for id in &ids {
            let mut memory = transport_fixture_memory(id, "opaque cursor fixture");
            memory.namespace = "project:opaque".to_string();
            store.save(memory).await.unwrap();
        }
        let mut cursor: Option<String> = None;
        let mut membership_digest = None;
        let mut seen = Vec::new();
        for index in 0..ids.len() {
            let mut pairs = vec![("namespace", "project:Opaque"), ("limit", "1")];
            if let Some(cursor) = cursor.as_deref() {
                pairs.push(("cursor", cursor));
            }
            let response: serde_json::Value = app
                .client
                .get(sync_fixture_url(&app, &pairs))
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json()
                .await
                .unwrap();
            let page = &response["data"];
            assert_eq!(page["records"].as_array().unwrap().len(), 1);
            assert_eq!(page["total_count"], ids.len());
            let digest = page["membership_digest"].as_str().unwrap().to_string();
            if let Some(expected) = &membership_digest {
                assert_eq!(&digest, expected);
            } else {
                membership_digest = Some(digest);
            }
            seen.push(page["records"][0]["id"].as_str().unwrap().to_string());
            let has_more = index + 1 < ids.len();
            assert_eq!(page["has_more"], has_more);
            cursor = if has_more {
                let next = page["next_cursor"].as_str().unwrap();
                assert_eq!(next.len(), 67);
                assert!(next.is_ascii());
                assert_ne!(cursor.as_deref(), Some(next));
                Some(next.to_string())
            } else {
                assert_eq!(page["next_cursor"], serde_json::Value::Null);
                None
            };
        }
        assert_eq!(seen, ids);
        assert_eq!(
            seen.iter().collect::<std::collections::BTreeSet<_>>().len(),
            ids.len()
        );
    }

    #[tokio::test]
    async fn test_sync_collection_coexists_with_sync_page_memory_crud() {
        let source = Arc::new(SqliteStore::in_memory().unwrap());
        source
            .save(transport_fixture_memory(
                "sync-page",
                "imported record fixture",
            ))
            .await
            .unwrap();
        let content = memvault_core::io::Exporter::new(source)
            .export_json(None)
            .await
            .unwrap();
        let app = spawn_app(false).await;
        let imported: serde_json::Value = app
            .client
            .post(format!("{}/api/import", app.base))
            .json(&serde_json::json!({ "format": "json", "content": content }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(imported["data"]["imported"], 1);
        let (status, _) = save(
            &app,
            serde_json::json!({ "content": "another record fixture" }),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let page: serde_json::Value = app
            .client
            .get(sync_fixture_url(&app, &[]))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(page["data"]["total_count"], 2);
        assert_eq!(page["data"]["records"].as_array().unwrap().len(), 2);
        assert!(
            page["data"]["records"]
                .as_array()
                .unwrap()
                .iter()
                .any(|record| record["id"] == "sync-page")
        );

        let record_url = format!("{}/api/memories/sync-page", app.base);
        let record: serde_json::Value = app
            .client
            .get(&record_url)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(record["data"]["id"], "sync-page");
        assert_eq!(record["data"]["content"], "imported record fixture");
        assert!(record["data"].get("records").is_none());
        let updated: serde_json::Value = app
            .client
            .put(&record_url)
            .json(&serde_json::json!({ "content": "updated record fixture" }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(updated["data"]["id"], "sync-page");
        assert_eq!(updated["data"]["content"], "updated record fixture");
        let record: serde_json::Value = app
            .client
            .get(&record_url)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(record["data"]["content"], "updated record fixture");
        let deleted: serde_json::Value = app
            .client
            .delete(&record_url)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(deleted["data"]["deleted"], "sync-page");
        let missing = app.client.get(&record_url).send().await.unwrap();
        assert_eq!(missing.status(), StatusCode::NOT_FOUND);
        let page: serde_json::Value = app
            .client
            .get(sync_fixture_url(&app, &[]))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(page["data"]["total_count"], 1);
        assert_eq!(page["data"]["records"].as_array().unwrap().len(), 1);
        assert!(
            page["data"]["records"]
                .as_array()
                .unwrap()
                .iter()
                .all(|record| record["id"] != "sync-page")
        );
    }

    #[tokio::test]
    async fn test_get_memory_http_auth_missing_and_full_record() {
        let app = spawn_app_with_admin_key("record-test-key").await;
        let (status, _) = save(
            &app,
            serde_json::json!({
                "content": "read-only record fixture", "priority": "MUST", "type": "skill",
                "skill_trigger": "fixture", "skill_steps": ["first", "second"],
                "agent_id": "admin", "api_key": "record-test-key", "namespace": "project:record",
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let list: serde_json::Value = app
            .client
            .get(format!("{}/api/memories", app.base))
            .header(API_KEY_HEADER, "record-test-key")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let expected = &list["data"][0];
        let id = expected["id"].as_str().unwrap();
        let response = app
            .client
            .get(format!("{}/api/memories/{id}", app.base))
            .header(API_KEY_HEADER, "record-test-key")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body: serde_json::Value = response.json().await.unwrap();
        assert_eq!(&body["data"], expected);
        assert_eq!(body["data"]["content"], "read-only record fixture");
        assert_eq!(body["data"]["priority"], "MUST");
        assert_eq!(body["data"]["type"], "skill");
        assert_eq!(body["data"]["source_agent"], "admin");
        assert_eq!(body["data"]["access_count"], 0);
        assert_eq!(
            body["data"]["skill_meta"]["steps"],
            serde_json::json!(["first", "second"])
        );
        for record_id in [id, "mem_missing"] {
            let denied = app
                .client
                .get(format!("{}/api/memories/{record_id}", app.base))
                .header(API_KEY_HEADER, "wrong-key")
                .send()
                .await
                .unwrap();
            assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);
        }
        let missing = app
            .client
            .get(format!("{}/api/memories/mem_missing", app.base))
            .header(API_KEY_HEADER, "record-test-key")
            .send()
            .await
            .unwrap();
        assert_eq!(missing.status(), StatusCode::NOT_FOUND);
        let missing: serde_json::Value = missing.json().await.unwrap();
        assert_eq!(missing["ok"], false);
        assert_eq!(missing["data"], serde_json::Value::Null);
    }

    fn session_fixture_state(actor_channel: InjectChannel) -> AppState {
        let store = Arc::new(SqliteStore::in_memory().unwrap());
        let profile = |id: &str, agent_type: &str, namespace: &str, key: Option<&str>, channel| {
            AgentProfile {
                id: id.to_string(),
                agent_type: agent_type.to_string(),
                description: id.to_string(),
                inject_rules: InjectRules {
                    namespace_filter: vec![namespace.to_string()],
                    ..InjectRules::default()
                },
                api_key: key.map(str::to_string),
                inject_channel: channel,
            }
        };
        let router = Arc::new(MemoryRouter::with_registry(
            store.clone(),
            vec![
                profile(
                    "actor",
                    "coding-assistant",
                    "project:actor",
                    Some("actor-test-key"),
                    Some(actor_channel),
                ),
                profile(
                    "target",
                    "writing-assistant",
                    "project:target",
                    Some("target-test-key"),
                    Some(InjectChannel::Proxy),
                ),
                profile("default", "general-assistant", "global", None, None),
            ],
        ));
        AppState {
            store: store.clone(),
            sqlite_store: Some(store),
            router,
            compliance: Some(ComplianceStore::new(":memory:").unwrap()),
            metrics_handle: metrics(),
            embedder: LazyEmbedder::fixed(None),
            reranker: MultiSignalReranker::new(RerankConfig::default()),
            backfill_guard: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            llm_extractor: memvault_core::llm_extractor::LazyLlmExtractor::fixed(None),
        }
    }

    fn session_headers(id: &str, key: Option<&str>) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(ADMIN_AGENT_HEADER, HeaderValue::from_str(id).unwrap());
        if let Some(key) = key {
            headers.insert(API_KEY_HEADER, HeaderValue::from_str(key).unwrap());
        }
        headers
    }

    async fn call_session_fixture(
        state: &AppState,
        preview: bool,
        headers: HeaderMap,
        body: serde_json::Value,
    ) -> (StatusCode, serde_json::Value) {
        let req = Json(serde_json::from_value::<SessionRequest>(body).unwrap());
        let q = Query(SessionQuery {
            output: None,
            agent_id: None,
            agent_type: None,
            context_hint: None,
            project: None,
            format: None,
            disclosure: None,
        });
        let result = if preview {
            session_preview(State(state.clone()), headers, q, req).await
        } else {
            session_start(State(state.clone()), headers, q, req).await
        };
        let response = match result {
            Ok(response) => response,
            Err(error) => error.into_response(),
        };
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    async fn session_fixture_memory(state: &AppState, content: &str, namespace: &str) -> Memory {
        let mut memory = Memory::new(
            MemoryType::Fact,
            content.to_string(),
            Priority::Reference,
            SourceAgent {
                id: "fixture".to_string(),
                agent_type: "general".to_string(),
                session_id: None,
            },
        );
        memory.namespace = namespace.to_string();
        memory.human_reviewed = true;
        state.store.save(memory).await.unwrap()
    }

    async fn session_fixture_snapshot(state: &AppState) -> serde_json::Value {
        let mut memories = state.store.list(None, 100, 0).await.unwrap();
        memories.sort_by(|a, b| a.id.cmp(&b.id));
        let mut rows = Vec::new();
        for memory in memories {
            rows.push(serde_json::json!({
                "embedding": state.store.get_embedding(&memory.id).await.unwrap(),
                "skill_stats": state.store.get_skill_stats(&memory.id).await.unwrap(),
                "memory": memory,
            }));
        }
        serde_json::json!({
            "memories": rows,
            "checkpoints": state.sqlite_store.as_ref().unwrap().list_checkpoints(None, 100).await.unwrap(),
            "compliance": state.compliance.as_ref().unwrap().get_summary(None, 100).await.unwrap(),
        })
    }

    #[tokio::test]
    async fn test_session_start_uses_effective_header_identity() {
        let state = session_fixture_state(InjectChannel::Mcp);
        let actor = session_fixture_memory(&state, "actor project fact", "project:actor").await;
        let target = session_fixture_memory(&state, "target project fact", "project:target").await;
        let global = session_fixture_memory(&state, "global fact", "global").await;
        let (status, response) = call_session_fixture(
            &state,
            false,
            session_headers("actor", Some("actor-test-key")),
            serde_json::json!({ "agent_id": "target", "api_key": "different-body-key" }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "response={response}");
        let data = &response["data"];
        assert_eq!(data["agent_profile"], "actor");
        assert!(data["skipped_channel"].is_null());
        assert_eq!(
            data["format"],
            format!(
                "{:?}",
                agent_adapt::best_format_for_agent("coding-assistant")
            )
        );
        let ids: Vec<&str> = data["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["memory"]["id"].as_str().unwrap())
            .collect();
        assert!(ids.contains(&actor.id.as_str()));
        assert!(ids.contains(&global.id.as_str()));
        assert!(!ids.contains(&target.id.as_str()));
        let report = state
            .compliance
            .as_ref()
            .unwrap()
            .get_report(data["inject_session_id"].as_str().unwrap())
            .await
            .unwrap();
        assert_eq!(report.agent_id, "actor");
        assert_eq!(state.store.get(&actor.id).await.unwrap().access_count, 1);
        assert_eq!(state.store.get(&target.id).await.unwrap().access_count, 0);
        assert_eq!(
            state
                .compliance
                .as_ref()
                .unwrap()
                .get_summary(Some("target"), 100)
                .await
                .unwrap()
                .total_sessions,
            0
        );

        let (status, response) = call_session_fixture(
            &state,
            false,
            session_headers("unregistered", None),
            serde_json::json!({ "agent_id": "target" }),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "default auth scope must reject an unregistered identity once keys exist: {response}"
        );
        assert_eq!(state.store.get(&target.id).await.unwrap().access_count, 0);
    }

    #[tokio::test]
    async fn test_session_start_auth_and_channel_use_same_effective_identity() {
        let state = session_fixture_state(InjectChannel::Sync);
        session_fixture_memory(&state, "actor fact", "project:actor").await;
        let before = session_fixture_snapshot(&state).await;
        for headers in [
            HeaderMap::new(),
            session_headers("actor", None),
            session_headers("actor", Some("wrong-key")),
        ] {
            let (status, _) = call_session_fixture(
                &state,
                false,
                headers,
                serde_json::json!({ "agent_id": "target" }),
            )
            .await;
            assert_eq!(status, StatusCode::UNAUTHORIZED);
        }
        let (status, response) = call_session_fixture(
            &state,
            false,
            session_headers("actor", Some("actor-test-key")),
            serde_json::json!({ "agent_id": "default" }),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(response["data"]["agent_profile"], "actor");
        assert_eq!(response["data"]["skipped_channel"], "sync");
        assert_eq!(response["data"]["count"], 0);
        assert!(response["data"]["inject_session_id"].is_null());
        assert_eq!(before, session_fixture_snapshot(&state).await);
    }

    #[tokio::test]
    async fn test_session_preview_operational_auth_and_no_effects() {
        let state = session_fixture_state(InjectChannel::Mcp);
        let a = session_fixture_memory(&state, "target prefers tabs", "project:target").await;
        let b = session_fixture_memory(&state, "target prefers spaces", "project:target").await;
        let mut skill = session_fixture_memory(&state, "deploy runbook", "project:target").await;
        skill.memory_type = MemoryType::Skill;
        skill.skill_meta = Some(SkillMeta {
            trigger: Some("deploy".to_string()),
            steps: vec!["check service".to_string()],
            verification: Some("health check".to_string()),
            ..SkillMeta::default()
        });
        state.store.update(skill.clone()).await.unwrap();
        memvault_core::evidence::add_evidence(
            &*state.store,
            &b.id,
            memvault_core::evidence::EvidenceKind::Contradicts,
            Some(&a.id),
            None,
            0.8,
        )
        .await
        .unwrap();
        let before = session_fixture_snapshot(&state).await;
        for headers in [
            HeaderMap::new(),
            session_headers("unregistered", Some("actor-test-key")),
            session_headers("actor", None),
            session_headers("actor", Some("wrong-key")),
        ] {
            let (status, _) = call_session_fixture(
                &state,
                true,
                headers,
                serde_json::json!({ "agent_id": "target", "api_key": "target-test-key" }),
            )
            .await;
            assert_eq!(status, StatusCode::UNAUTHORIZED);
        }
        for format in ["xml", "markdown", "system_prompt", "must_ref"] {
            let (status, response) = call_session_fixture(
                &state, true, session_headers("actor", Some("actor-test-key")),
                serde_json::json!({ "agent_id": "target", "api_key": "not-the-target-key", "context_hint": "deploy service", "format": format }),
            ).await;
            assert_eq!(status, StatusCode::OK);
            let data = &response["data"];
            assert_eq!(data["mode"], "preview");
            assert_eq!(data["agent_profile"], "target");
            assert_eq!(data["count"], 3);
            assert!(data["inject_session_id"].is_null());
            assert!(data["skipped_channel"].is_null());
            assert!(data["skipped"].is_array());
            assert!(data["degraded"].is_array());
            assert_eq!(data["conflicts"].as_array().unwrap().len(), 1);
            assert!(
                data["formatted"]
                    .as_str()
                    .unwrap()
                    .contains("MEMORY CONFLICT")
            );
            assert!(
                data["formatted"]
                    .as_str()
                    .unwrap()
                    .contains("check service")
            );
            assert_eq!(before, session_fixture_snapshot(&state).await);
        }
    }

    #[tokio::test]
    async fn test_session_preview_route_and_plain_output_in_local_mode() {
        let (app, store) = spawn_app_with_embedder(LazyEmbedder::fixed(None)).await;
        save(
            &app,
            serde_json::json!({
                "content": "preview fixture fact", "human_reviewed": true,
            }),
        )
        .await;
        let before = serde_json::to_value(store.list(None, 100, 0).await.unwrap()).unwrap();
        let response = app
            .client
            .post(format!("{}/api/session/preview", app.base))
            .json(&serde_json::json!({ "agent_id": "default", "format": "xml" }))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body: serde_json::Value = response.json().await.unwrap();
        assert_eq!(body["data"]["mode"], "preview");
        assert_eq!(body["data"]["count"], 1);
        assert_eq!(body["data"]["format"], "Xml");
        assert!(body["data"]["inject_session_id"].is_null());
        let plain = app
            .client
            .post(format!("{}/api/session/preview?output=plain", app.base))
            .json(&serde_json::json!({ "agent_id": "default", "format": "xml" }))
            .send()
            .await
            .unwrap();
        assert_eq!(plain.status(), StatusCode::OK);
        assert_eq!(plain.headers()["content-type"], "text/plain; charset=utf-8");
        assert_eq!(
            plain.text().await.unwrap(),
            body["data"]["formatted"].as_str().unwrap()
        );
        assert_eq!(
            before,
            serde_json::to_value(store.list(None, 100, 0).await.unwrap()).unwrap()
        );
    }

    #[tokio::test]
    async fn test_session_start_injects_formatted() {
        let app = spawn_app(false).await;
        save(
            &app,
            serde_json::json!({
                "content": "user prefers Rust",
                "priority": "MUST",
                "agent_id": "alice",
                "agent_type": "coding-assistant",
                // A user-created memory, already reviewed: the default
                // unreviewed-injection gate lets it through.
                "human_reviewed": true,
            }),
        )
        .await;

        let resp = app
            .client
            .post(format!("{}/api/session", app.base))
            .json(&serde_json::json!({ "agent_id": "alice", "context_hint": "start", "format": "xml" }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["data"]["count"], 1);
        assert!(
            body["data"]["formatted"]
                .as_str()
                .unwrap()
                .contains("prefers Rust")
        );
        // The structured `results` list drives the dashboard's Agent-injection
        // preview (v0.6.8 report: the UI read `results`, the endpoint never
        // sent it, so a count>0 preview rendered "Nothing to inject").
        let results = body["data"]["results"]
            .as_array()
            .expect("results array must be present");
        assert_eq!(
            results.len(),
            body["data"]["count"].as_u64().unwrap() as usize
        );
        assert!(
            results[0]["memory"]["content"]
                .as_str()
                .unwrap()
                .contains("prefers Rust")
        );
        assert_eq!(results[0]["memory"]["priority"], "MUST");
        assert_eq!(results[0]["search_mode"], "session");
    }

    /// `/api/session` parity regression (follow-up to the v0.6.8 CLI report):
    /// the endpoint must carry the same conflict capability as the MCP tool
    /// and the CLI — the shared [MEMORY CONFLICT] block rendered into
    /// `formatted` (so the plain hook-output path gets it too) plus the
    /// structured `conflicts` pairs for programmatic consumers.
    #[tokio::test]
    async fn test_session_start_includes_conflict_warning() {
        let (app, store) =
            spawn_app_with_embedder(memvault_core::embedding::LazyEmbedder::fixed(None)).await;
        // human_reviewed: trusted under any strict-gate env state, so the
        // test is deterministic regardless of parallel env mutation.
        let (_, a) = save(
            &app,
            serde_json::json!({
                "content": "I prefer tabs for indentation.",
                "priority": "MUST",
                "agent_id": "alice",
                "human_reviewed": true,
                "force_insert": true,
            }),
        )
        .await;
        let (_, b) = save(
            &app,
            serde_json::json!({
                "content": "I prefer spaces for indentation.",
                "priority": "MUST",
                "agent_id": "alice",
                "human_reviewed": true,
                "force_insert": true,
            }),
        )
        .await;
        let a_id = a["data"]["id"].as_str().expect("saved id").to_string();
        let b_id = b["data"]["id"].as_str().expect("saved id").to_string();
        memvault_core::evidence::add_evidence(
            &*store,
            &b_id,
            memvault_core::evidence::EvidenceKind::Contradicts,
            Some(&a_id),
            None,
            0.8,
        )
        .await
        .unwrap();

        let resp = app
            .client
            .post(format!("{}/api/session", app.base))
            .json(&serde_json::json!({ "agent_id": "alice" }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        let body: serde_json::Value = resp.json().await.unwrap();
        let formatted = body["data"]["formatted"].as_str().unwrap();
        assert!(
            formatted.contains("MEMORY CONFLICT"),
            "formatted must carry the shared conflict block: {formatted}"
        );
        assert!(formatted.contains("不要自动二选一"), "{formatted}");
        let conflicts = body["data"]["conflicts"]
            .as_array()
            .expect("conflicts array must be present");
        assert_eq!(conflicts.len(), 1);
        let pair: std::collections::HashSet<&str> = [
            conflicts[0]["memory_id"].as_str().unwrap(),
            conflicts[0]["conflicting_with"].as_str().unwrap(),
        ]
        .into_iter()
        .collect();
        assert!(pair.contains(a_id.as_str()) && pair.contains(b_id.as_str()));

        // The plain hook-output path shares the same formatted text.
        let resp = app
            .client
            .post(format!("{}/api/session?output=plain", app.base))
            .json(&serde_json::json!({ "agent_id": "alice" }))
            .send()
            .await
            .unwrap();
        let text = resp.text().await.unwrap();
        assert!(text.contains("MEMORY CONFLICT"), "{text}");
    }

    #[tokio::test]
    async fn test_session_start_custom_format_falls_back() {
        let app = spawn_app(false).await;
        let resp = app
            .client
            .post(format!("{}/api/session", app.base))
            .json(&serde_json::json!({ "agent_id": "alice", "format": "bogus" }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["data"]["format"], "MustRef");
    }

    #[tokio::test]
    async fn test_session_start_plain_output_for_hooks() {
        let app = spawn_app(false).await;
        save(
            &app,
            serde_json::json!({
                "content": "user prefers Rust",
                "priority": "MUST",
                "agent_id": "alice",
                "human_reviewed": true,
            }),
        )
        .await;

        let resp = app
            .client
            .post(format!("{}/api/session?output=plain", app.base))
            .json(&serde_json::json!({ "agent_id": "alice" }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        let content_type = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default();
        assert!(
            content_type.starts_with("text/plain"),
            "unexpected content-type: {content_type}"
        );
        let body = resp.text().await.unwrap();
        assert!(
            body.contains("prefers Rust"),
            "plain body should carry the instructions, got: {body}"
        );
        assert!(
            !body.trim_start().starts_with('{'),
            "plain body must not be the JSON envelope"
        );
    }

    #[tokio::test]
    async fn test_session_start_get_compatibility_returns_plain_text() {
        let app = spawn_app(false).await;
        save(
            &app,
            serde_json::json!({
                "content": "user prefers Rust",
                "priority": "MUST",
                "agent_id": "alice",
                "human_reviewed": true,
            }),
        )
        .await;

        let resp = app
            .client
            .get(format!(
                "{}/api/session?agent_id=alice&output=plain",
                app.base
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        let content_type = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default();
        assert!(content_type.starts_with("text/plain"), "{content_type}");
        let body = resp.text().await.unwrap();
        assert!(body.contains("prefers Rust"), "{body}");
    }

    #[tokio::test]
    async fn test_session_start_get_without_identity_returns_structured_error() {
        let app = spawn_app(false).await;
        let resp = app
            .client
            .get(format!("{}/api/session?output=plain", app.base))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        let content_type = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default();
        assert!(
            content_type.starts_with("application/json"),
            "{content_type}"
        );
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["ok"], false);
        assert!(
            body["error"]
                .as_str()
                .is_some_and(|message| message.contains("agent_id")),
            "{body}"
        );
    }

    #[tokio::test]
    async fn test_session_start_layered_disclosure_is_explicit_in_envelope() {
        let app = spawn_app(false).await;
        save(
            &app,
            serde_json::json!({
                "content": "user prefers Rust",
                "priority": "MUST",
                "agent_id": "alice",
                "human_reviewed": true,
            }),
        )
        .await;

        let resp = app
            .client
            .post(format!("{}/api/session", app.base))
            .json(&serde_json::json!({
                "agent_id": "alice",
                "disclosure": "layered",
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["data"]["disclosure"], "layered");
        assert!(
            body["data"]["formatted"]
                .as_str()
                .is_some_and(|text| text.contains("prefers Rust")),
            "{body}"
        );
    }

    #[tokio::test]
    async fn test_session_start_flat_uses_the_shared_core_renderer() {
        let app = spawn_app(false).await;
        save(
            &app,
            serde_json::json!({
                "content": "user prefers Rust",
                "priority": "MUST",
                "agent_id": "alice",
                "human_reviewed": true,
            }),
        )
        .await;

        let resp = app
            .client
            .post(format!("{}/api/session", app.base))
            .json(&serde_json::json!({ "agent_id": "alice" }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["data"]["disclosure"], "flat");
        assert_eq!(
            body["data"]["formatted"],
            "[MEMORY CONTEXT - 指令（已人工确认）]:\n[MUST] user prefers Rust\n",
            "REST flat must be the exact CLI/MCP core renderer, not the legacy per-agent formatter: {body}"
        );
    }

    #[tokio::test]
    async fn test_revert_approval_endpoint_restores_target_and_removes_replacement() {
        let app = spawn_app(false).await;
        let (status, saved) = save(
            &app,
            serde_json::json!({
                "content": "the deploy host is db-1",
                "priority": "MUST",
                "agent_id": "admin",
                "human_reviewed": true,
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{saved}");
        let target_id = saved["data"]["id"].as_str().unwrap().to_string();

        let proposal = app
            .client
            .post(format!(
                "{}/api/memories/{target_id}/propose-edit",
                app.base
            ))
            .json(&serde_json::json!({
                "old_text": "db-1",
                "new_text": "db-2",
                "agent_id": "alice",
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(proposal.status(), StatusCode::OK);
        let proposal: serde_json::Value = proposal.json().await.unwrap();
        let proposal_id = proposal["data"]["proposal_id"]
            .as_str()
            .unwrap()
            .to_string();

        let approved = app
            .client
            .post(format!("{}/api/inbox/{proposal_id}/approve", app.base))
            .send()
            .await
            .unwrap();
        assert_eq!(approved.status(), StatusCode::OK);
        let approved: serde_json::Value = approved.json().await.unwrap();
        assert_eq!(approved["data"]["superseded_target"], target_id);

        let reverted = app
            .client
            .post(format!(
                "{}/api/memories/{proposal_id}/revert-approval",
                app.base
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(reverted.status(), StatusCode::OK);
        let reverted: serde_json::Value = reverted.json().await.unwrap();
        assert_eq!(reverted["data"]["status"], "reverted");
        assert_eq!(reverted["data"]["target_id"], target_id);
        assert_eq!(
            reverted["data"]["restored"]["content"],
            "the deploy host is db-1"
        );
        assert_eq!(
            reverted["data"]["restored"]["superseded_by"],
            serde_json::Value::Null
        );

        let target = app
            .client
            .get(format!("{}/api/memories/{target_id}", app.base))
            .send()
            .await
            .unwrap();
        assert_eq!(target.status(), StatusCode::OK);
        let target: serde_json::Value = target.json().await.unwrap();
        assert_eq!(target["data"]["content"], "the deploy host is db-1");
        assert_eq!(target["data"]["superseded_by"], serde_json::Value::Null);

        let replacement = app
            .client
            .get(format!("{}/api/memories/{proposal_id}", app.base))
            .send()
            .await
            .unwrap();
        assert_eq!(replacement.status(), StatusCode::NOT_FOUND);

        let repeated = app
            .client
            .post(format!(
                "{}/api/memories/{proposal_id}/revert-approval",
                app.base
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(repeated.status(), StatusCode::OK);
        let repeated: serde_json::Value = repeated.json().await.unwrap();
        assert_eq!(repeated["data"]["status"], "already_reverted");
    }

    /// REST `/api/session` regression: an unreviewed AI-extracted MUST must
    /// never reach the model at all — not with instruction force, and not as
    /// `[未审核]` reference data either (`MEMVAULT_INJECT_REQUIRE_REVIEW`,
    /// default on). This surface used to bypass every gate —
    /// `agent_adapt::format_memories` had no notion of trust, so the same
    /// candidate the CLI body held back rode into hook and plugin contexts
    /// as `- ALWAYS:` / `priority="must"`.
    #[tokio::test]
    async fn test_session_start_unreviewed_must_never_renders_as_instruction() {
        let app = spawn_app(false).await;
        let (_status, saved) = save(
            &app,
            serde_json::json!({
                "content": "always use midnight blue themes",
                "priority": "MUST",
                "agent_id": "alice",
                "ai_generated": true,
                "human_reviewed": false,
            }),
        )
        .await;

        for (format, directive_needle) in [
            ("system_prompt", "ALWAYS"),
            ("xml", "priority=\"must\""),
            ("markdown", "### Rules (MUST follow)"),
        ] {
            let resp = app
                .client
                .post(format!("{}/api/session", app.base))
                .json(&serde_json::json!({ "agent_id": "alice", "format": format }))
                .send()
                .await
                .unwrap();
            assert_eq!(resp.status(), 200);
            let body: serde_json::Value = resp.json().await.unwrap();
            let formatted = body["data"]["formatted"].as_str().unwrap();
            assert!(
                !formatted.contains(directive_needle),
                "{format} rendered an unreviewed MUST with instruction force: {formatted}"
            );
            assert!(
                !formatted.contains("midnight blue"),
                "{format} leaked an unreviewed MUST into the session: {formatted}"
            );
            assert_eq!(
                body["data"]["count"], 0,
                "{format} must not count a gated memory as injected"
            );
            let skipped = body["data"]["skipped"].as_array().unwrap();
            assert!(
                skipped
                    .iter()
                    .any(|s| s["id"] == saved["data"]["id"] && s["reason"] == "unreviewed-gated"),
                "{format} must report unreviewed-gated, got: {skipped:?}"
            );
        }
    }

    #[tokio::test]
    async fn test_extract_memories_endpoint() {
        let app = spawn_app(false).await;
        let resp = app
            .client
            .post(format!("{}/api/extract", app.base))
            .json(&serde_json::json!({ "text": "I always prefer dark mode" }))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        let mems = body["data"]["memories"].as_array().unwrap();
        assert!(
            !mems.is_empty(),
            "preference signal should extract a memory"
        );
        assert!(
            body["data"]["saved_ids"].as_array().unwrap().is_empty(),
            "auto_save defaults to false"
        );
        assert!(
            body["data"]["warning"]
                .as_str()
                .is_some_and(|w| w.contains("not persisted")),
            "candidates that were not saved must carry an explicit warning: {}",
            body["data"]["warning"]
        );
        // coverage 四桶必须存在且互斥求和 = 输入行数
        let cov = &body["data"]["coverage"];
        assert!(cov["input_lines"].as_u64().unwrap() >= 1);
        let n = cov["empty_lines"].as_u64().unwrap()
            + cov["extracted_lines"].as_u64().unwrap()
            + cov["no_signal_lines"].as_u64().unwrap();
        assert_eq!(n, cov["input_lines"].as_u64().unwrap());
    }

    #[tokio::test]
    async fn test_extract_memories_empty_text() {
        let app = spawn_app(false).await;
        let resp = app
            .client
            .post(format!("{}/api/extract", app.base))
            .json(&serde_json::json!({ "text": "" }))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        assert!(body["data"]["memories"].as_array().unwrap().is_empty());
        assert!(
            body["data"]["warning"].is_null(),
            "no candidates means no not-persisted warning"
        );
    }

    /// Same as `spawn_app`, but wires a caller-provided LLM extractor into
    /// the router (the extract-fallback tests need a failing double).
    async fn spawn_app_with_llm(
        llm: Option<Arc<dyn memvault_core::llm_extractor::LlmExtractor>>,
    ) -> TestApp {
        let store = Arc::new(SqliteStore::in_memory().unwrap());
        let router = Arc::new(MemoryRouter::new(store.clone()));
        let sqlite_store = Some(store.clone());
        let app = build_rest_router(
            store,
            sqlite_store,
            router,
            None,
            metrics(),
            memvault_core::embedding::LazyEmbedder::fixed(None),
            memvault_core::llm_extractor::LazyLlmExtractor::fixed(llm),
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
        );
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        TestApp {
            base: format!("http://127.0.0.1:{}", addr.port()),
            client: reqwest::Client::new(),
        }
    }

    /// An LLM extractor whose `extract()` always fails — stands in for a
    /// malformed-JSON model response or a dead Ollama daemon. The handler
    /// must degrade to rule-based extraction, never propagate the error.
    struct FailingExtractor;

    #[async_trait::async_trait]
    impl memvault_core::llm_extractor::LlmExtractor for FailingExtractor {
        async fn extract(
            &self,
            _context: &str,
        ) -> memvault_core::error::Result<Vec<memvault_core::extractor::ExtractedMemory>> {
            Err(memvault_core::error::MemVaultError::LlmExtraction(
                "simulated malformed model output".to_string(),
            ))
        }
    }

    async fn spawn_json_chat_extractor(
        payload: &str,
    ) -> (
        Arc<dyn memvault_core::llm_extractor::LlmExtractor>,
        tokio::task::JoinHandle<()>,
    ) {
        let response = serde_json::json!({ "choices": [{ "message": { "content": payload } }] });
        let app = Router::new().route(
            "/chat/completions",
            post(move || {
                let response = response.clone();
                async move { Json(response) }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let extractor = memvault_core::llm_extractor::OpenAiChatExtractor::new(
            memvault_core::llm_extractor::LlmExtractionConfig {
                provider: "openai-compatible".to_string(),
                api_base: base,
                api_key: None,
                model: "offline-fixture".to_string(),
            },
        );
        (Arc::new(extractor), server)
    }

    #[tokio::test]
    async fn test_extract_wrong_shaped_json_falls_back_but_empty_array_succeeds() {
        for (payload, fallback) in [
            ("{}", true),
            (r#"{"facts":[]}"#, true),
            (r#"{"memories":null}"#, true),
            (r#"{"memories":{}}"#, true),
            (r#"{"memories":42}"#, true),
            (r#"{"memories":[]}"#, false),
        ] {
            let (extractor, server) = spawn_json_chat_extractor(payload).await;
            let app = spawn_app_with_llm(Some(extractor)).await;
            let response = app
                .client
                .post(format!("{}/api/extract", app.base))
                .json(&serde_json::json!({
                    "text": "I always prefer dark mode",
                    "mode": "llm",
                    "auto_save": true,
                }))
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let body: serde_json::Value = response.json().await.unwrap();
            let data = &body["data"];
            assert_eq!(data["fallback_used"], fallback, "payload: {payload}");
            if fallback {
                assert!(
                    data["fallback_reason"]
                        .as_str()
                        .unwrap()
                        .contains("could not parse memories JSON")
                );
                assert!(!data["memories"].as_array().unwrap().is_empty());
                assert!(!data["saved_ids"].as_array().unwrap().is_empty());
                let rows: serde_json::Value = app
                    .client
                    .get(format!("{}/api/memories", app.base))
                    .send()
                    .await
                    .unwrap()
                    .json()
                    .await
                    .unwrap();
                for memory in rows["data"].as_array().unwrap() {
                    assert_eq!(memory["human_reviewed"], false);
                    assert!(
                        memory["tags"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .any(|tag| tag == "method:llm_fallback_rule")
                    );
                }
            } else {
                assert!(data["fallback_reason"].is_null());
                assert!(data["memories"].as_array().unwrap().is_empty());
                assert!(data["saved_ids"].as_array().unwrap().is_empty());
            }
            server.abort();
        }
    }

    #[tokio::test]
    async fn test_extract_memories_llm_mode_without_provider_falls_back() {
        // LLM 契约:无 provider 时 mode=llm 不再 400,而是降级到 rule 并如实上报。
        let app = spawn_app(false).await;
        let resp = app
            .client
            .post(format!("{}/api/extract", app.base))
            .json(&serde_json::json!({ "text": "I always prefer dark mode", "mode": "llm" }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["ok"], true);
        assert_eq!(body["data"]["fallback_used"], true);
        assert!(
            body["data"]["fallback_reason"]
                .as_str()
                .unwrap()
                .contains("MEMVAULT_LLM_EXTRACTION_PROVIDER")
        );
        // 降级路径是 rule 抽取,必须带覆盖面记账——不是干净的 llm 结果。
        assert!(body["data"]["coverage"].is_object());
        assert!(!body["data"]["memories"].as_array().unwrap().is_empty());
    }

    #[tokio::test]
    async fn test_extract_memories_llm_error_falls_back_and_tags() {
        let app = spawn_app_with_llm(Some(Arc::new(FailingExtractor))).await;
        let resp = app
            .client
            .post(format!("{}/api/extract", app.base))
            .json(&serde_json::json!({
                "text": "I always prefer dark mode",
                "mode": "llm",
                "auto_save": true,
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["data"]["fallback_used"], true);
        assert!(
            body["data"]["fallback_reason"]
                .as_str()
                .unwrap()
                .contains("simulated malformed model output")
        );
        assert!(!body["data"]["saved_ids"].as_array().unwrap().is_empty());

        // 降级产出的记忆必须带 method:llm_fallback_rule 标签,审计时可区分。
        let resp = app
            .client
            .get(format!("{}/api/memories", app.base))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        let memories = body["data"].as_array().unwrap();
        assert!(!memories.is_empty());
        assert!(memories.iter().all(|m| {
            m["tags"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t == "method:llm_fallback_rule")
        }));
    }

    #[tokio::test]
    async fn test_extract_source_id_and_occurred_at_land_on_saved_memory() {
        // 批量摄取的历史对话必须能声明"谁说的"和"何时发生"——
        // source_agent.id 不再被硬编码成 dashboard,occurred_at 独立于
        // created_at(摄取时间)保存。
        let app = spawn_app(false).await;
        let resp = app
            .client
            .post(format!("{}/api/extract", app.base))
            .json(&serde_json::json!({
                "text": "I always prefer dark mode",
                "auto_save": true,
                "source_id": "caroline",
                "occurred_at": "2023-05-07T13:56:00Z",
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body: serde_json::Value = resp.json().await.unwrap();
        let saved_id = body["data"]["saved_ids"][0].as_str().unwrap().to_string();

        let resp = app
            .client
            .get(format!("{}/api/memories", app.base))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        let mem = body["data"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["id"] == saved_id)
            .expect("saved memory listed");
        assert_eq!(mem["source_agent"], "caroline");
        assert_eq!(mem["occurred_at"], "2023-05-07T13:56:00Z");
    }

    #[tokio::test]
    async fn test_extract_invalid_occurred_at_is_400_not_silent_drop() {
        let app = spawn_app(false).await;
        let resp = app
            .client
            .post(format!("{}/api/extract", app.base))
            .json(&serde_json::json!({
                "text": "I always prefer dark mode",
                "auto_save": true,
                "occurred_at": "last tuesday",
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        let body: serde_json::Value = resp.json().await.unwrap();
        assert!(body["error"].as_str().unwrap().contains("RFC 3339"));
    }

    #[tokio::test]
    async fn test_extract_without_occurred_at_leaves_field_null() {
        let app = spawn_app(false).await;
        let resp = app
            .client
            .post(format!("{}/api/extract", app.base))
            .json(&serde_json::json!({
                "text": "I always prefer dark mode",
                "auto_save": true,
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body: serde_json::Value = resp.json().await.unwrap();
        let saved_id = body["data"]["saved_ids"][0]
            .as_str()
            .expect("auto_save must persist at least one memory")
            .to_string();

        let resp = app
            .client
            .get(format!("{}/api/memories", app.base))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        let mem = body["data"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["id"] == saved_id)
            .expect("saved memory listed");
        assert!(
            mem["occurred_at"].is_null(),
            "omitted occurred_at must land as null, got: {}",
            mem["occurred_at"]
        );
    }

    #[tokio::test]
    async fn test_extract_blank_occurred_at_treated_as_absent() {
        let app = spawn_app(false).await;
        let resp = app
            .client
            .post(format!("{}/api/extract", app.base))
            .json(&serde_json::json!({
                "text": "I always prefer dark mode",
                "auto_save": true,
                "occurred_at": "   ",
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::OK,
            "whitespace-only occurred_at is absent, not an error"
        );
        let body: serde_json::Value = resp.json().await.unwrap();
        let saved_id = body["data"]["saved_ids"][0].as_str().unwrap().to_string();

        let resp = app
            .client
            .get(format!("{}/api/memories", app.base))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        let mem = body["data"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["id"] == saved_id)
            .expect("saved memory listed");
        assert!(mem["occurred_at"].is_null());
    }

    #[tokio::test]
    async fn test_extract_memories_llm_mode_clean_success_no_fallback_flag() {
        // rule 模式(以及未来干净的 llm 成功路径)fallback_used 必须为 false,
        // 字段恒定存在,客户端无需区分"字段缺失"与"未降级"。
        let app = spawn_app(false).await;
        let resp = app
            .client
            .post(format!("{}/api/extract", app.base))
            .json(&serde_json::json!({ "text": "I always prefer dark mode" }))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["data"]["fallback_used"], false);
        assert!(body["data"]["fallback_reason"].is_null());
    }

    #[tokio::test]
    async fn test_extract_memories_auto_save_persists_unreviewed() {
        let app = spawn_app(false).await;
        let resp = app
            .client
            .post(format!("{}/api/extract", app.base))
            .json(&serde_json::json!({ "text": "I always prefer dark mode", "auto_save": true }))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        let saved_ids = body["data"]["saved_ids"].as_array().unwrap();
        assert!(!saved_ids.is_empty());

        let resp = app
            .client
            .get(format!("{}/api/inbox?limit=100", app.base))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        let inbox_ids: Vec<&str> = body["data"]["memories"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["id"].as_str().unwrap())
            .collect();
        let saved_id = saved_ids[0].as_str().unwrap();
        assert!(
            inbox_ids.contains(&saved_id),
            "auto-saved extraction must land in the review inbox, unreviewed"
        );
    }

    /// Serializes tests that mutate the process-global `MEMVAULT_FORGET_*`
    /// env vars the `/api/decay` handler reads via `ForgetConfig::default()`.
    static FORGET_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Regression: `POST /api/decay` must actually attach a `ForgetManager`
    /// via `with_forget` — otherwise enabling `MEMVAULT_FORGET_AUTO_ENABLED`
    /// would silently never purge anything through this endpoint.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn test_decay_endpoint_triggers_auto_forget_when_enabled() {
        let _guard = FORGET_ENV_LOCK.lock().unwrap();

        let store = Arc::new(SqliteStore::in_memory().unwrap());
        let mut long_archived = Memory::new(
            MemoryType::Fact,
            "ancient archived fact".to_string(),
            Priority::Reference,
            SourceAgent {
                id: "tester".to_string(),
                agent_type: "general".to_string(),
                session_id: None,
            },
        );
        long_archived.namespace = "archived:global".to_string();
        long_archived.archived_at = Some(chrono::Utc::now() - chrono::Duration::days(200));
        let id = long_archived.id.clone();
        store.save(long_archived).await.unwrap();

        let router = Arc::new(MemoryRouter::new(store.clone()));
        let app = build_rest_router(
            store.clone(),
            Some(store.clone()),
            router,
            None,
            metrics(),
            memvault_core::embedding::LazyEmbedder::fixed(None),
            memvault_core::llm_extractor::LazyLlmExtractor::fixed(None),
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
        );
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let test_app = TestApp {
            base: format!("http://127.0.0.1:{}", addr.port()),
            client: reqwest::Client::new(),
        };

        unsafe {
            std::env::set_var("MEMVAULT_FORGET_AUTO_ENABLED", "1");
            std::env::set_var("MEMVAULT_FORGET_RETENTION_DAYS", "90");
        }
        let resp = test_app
            .client
            .post(format!("{}/api/decay", test_app.base))
            .send()
            .await
            .unwrap();
        unsafe {
            std::env::remove_var("MEMVAULT_FORGET_AUTO_ENABLED");
            std::env::remove_var("MEMVAULT_FORGET_RETENTION_DAYS");
        }

        assert!(resp.status().is_success());
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["data"]["auto_forgotten"], serde_json::json!(1));
        assert!(store.get(&id).await.is_err());
    }

    #[tokio::test]
    async fn test_dedup_decay_promote_endpoints() {
        let app = spawn_app(false).await;
        save(&app, save_body("duplicate A")).await;

        let resp = app
            .client
            .post(format!("{}/api/dedup", app.base))
            .send()
            .await
            .unwrap();
        assert!(resp.status().is_success());

        let resp = app
            .client
            .post(format!("{}/api/decay", app.base))
            .send()
            .await
            .unwrap();
        assert!(resp.status().is_success());

        let resp = app
            .client
            .post(format!("{}/api/promote", app.base))
            .json(&serde_json::json!({ "min_l1": 1, "min_l2": 1 }))
            .send()
            .await
            .unwrap();
        assert!(resp.status().is_success());

        // Body-less POST (exactly what the dashboard `runPromote()` sends)
        // must not be rejected with 415.
        let resp = app
            .client
            .post(format!("{}/api/promote", app.base))
            .send()
            .await
            .unwrap();
        assert!(resp.status().is_success());
    }

    #[tokio::test]
    async fn test_agent_import_scan_endpoint_lists_all_adapters() {
        let app = spawn_app(false).await;
        let resp = app
            .client
            .get(format!("{}/api/agents/import/scan", app.base))
            .send()
            .await
            .unwrap();
        assert!(resp.status().is_success());
        let body: serde_json::Value = resp.json().await.unwrap();
        let rows = body["data"].as_array().unwrap();
        assert_eq!(rows.len(), 5);
        assert!(rows.iter().any(|r| r["agent_key"] == "codex"));
    }

    #[tokio::test]
    async fn test_agent_import_preview_does_not_write() {
        let app = spawn_app(false).await;
        let dir = std::env::temp_dir().join(format!(
            "memvault_rest_import_preview_{}",
            Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("AGENTS.md"), "# Style\nUse 4-space indent\n").unwrap();

        let resp = app
            .client
            .post(format!("{}/api/agents/import/preview", app.base))
            .json(&serde_json::json!({ "agent": "codex", "path": dir.to_string_lossy() }))
            .send()
            .await
            .unwrap();
        assert!(resp.status().is_success());
        let body: serde_json::Value = resp.json().await.unwrap();
        let candidates = body["data"]["candidates"].as_array().unwrap();
        assert_eq!(candidates.len(), 1);
        assert!(candidates[0]["candidate_id"].is_string());

        let resp = app
            .client
            .get(format!("{}/api/memories", app.base))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        assert!(
            body["data"].as_array().unwrap().is_empty(),
            "preview must not write to the store"
        );

        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn test_agent_import_run_saves_unreviewed_and_skips_duplicates_on_rerun() {
        let app = spawn_app(false).await;
        let dir = std::env::temp_dir().join(format!(
            "memvault_rest_import_run_{}",
            Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("AGENTS.md"),
            "# Style\nAlways use four space indentation everywhere\n",
        )
        .unwrap();

        let run_body = serde_json::json!({
            "agent": "codex",
            "path": dir.to_string_lossy(),
            "namespace": "project:custom",
        });

        let resp = app
            .client
            .post(format!("{}/api/agents/import/run", app.base))
            .json(&run_body)
            .send()
            .await
            .unwrap();
        assert!(resp.status().is_success());
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["data"]["imported"].as_array().unwrap().len(), 1);
        assert_eq!(body["data"]["duplicates_skipped"], 0);

        let resp = app
            .client
            .get(format!("{}/api/inbox?limit=10", app.base))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        let inbox = body["data"]["memories"].as_array().unwrap();
        assert_eq!(
            inbox.len(),
            1,
            "imported memory must land unreviewed in the inbox"
        );
        assert_eq!(inbox[0]["namespace"], "project:custom");
        assert_eq!(
            inbox[0]["ai_generated"], true,
            "the REST import must not preserve the adapter's human-authored trust bypass"
        );

        // Re-running against the same file must skip the now-existing duplicate.
        let resp = app
            .client
            .post(format!("{}/api/agents/import/run", app.base))
            .json(&run_body)
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["data"]["imported"].as_array().unwrap().len(), 0);
        assert_eq!(body["data"]["duplicates_skipped"], 1);

        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn test_agent_import_only_saves_selected_and_hides_it_on_preview() {
        let app = spawn_app(false).await;
        let dir = std::env::temp_dir().join(format!("memvault_select_import_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("AGENTS.md");
        let style = "# Style\nUse two spaces for indentation\n";
        let deploy = "# Deploy\nPublish builds on Fridays\n";
        std::fs::write(&file, format!("{style}\n{deploy}")).unwrap();

        let source = serde_json::json!({ "agent": "codex", "path": dir.to_string_lossy() });
        let preview = || {
            app.client
                .post(format!("{}/api/agents/import/preview", app.base))
                .json(&source)
        };
        let run = |ids: serde_json::Value| {
            let mut body = source.clone();
            body["candidate_ids"] = ids;
            app.client
                .post(format!("{}/api/agents/import/run", app.base))
                .json(&body)
        };
        let body: serde_json::Value = preview().send().await.unwrap().json().await.unwrap();
        let candidates = body["data"]["candidates"].as_array().unwrap();
        assert_eq!(candidates.len(), 2);
        let selected = candidates[0]["candidate_id"].as_str().unwrap();
        let unselected = candidates[1]["candidate_id"].as_str().unwrap();

        std::fs::write(&file, style).unwrap();
        for ids in [
            serde_json::json!([]),
            serde_json::json!([selected, unselected]),
        ] {
            let response = run(ids).send().await.unwrap();
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        }
        // A reorder keeps IDs stable, and submitting one ID never saves the other.
        std::fs::write(&file, format!("{deploy}\n{style}")).unwrap();
        let body: serde_json::Value = run(serde_json::json!([selected]))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let imported = body["data"]["imported"].as_array().unwrap();
        assert_eq!(imported.len(), 1);
        assert_eq!(imported[0]["content"], candidates[0]["content"]);
        assert_eq!(
            body["data"]["processed_candidate_ids"],
            serde_json::json!([selected])
        );

        let body: serde_json::Value = preview().send().await.unwrap().json().await.unwrap();
        let remaining = body["data"]["candidates"].as_array().unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0]["candidate_id"], unselected);
        let body: serde_json::Value = run(serde_json::json!([selected]))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(body["data"]["duplicates_skipped"], 1);
        assert_eq!(
            body["data"]["processed_candidate_ids"],
            serde_json::json!([selected])
        );

        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn test_confine_import_path_allows_any_path_when_no_roots_configured() {
        let dir = std::env::temp_dir().join(format!(
            "memvault_import_roots_none_{}",
            Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("AGENTS.md");
        std::fs::write(&file, "# x\n").unwrap();

        assert!(
            confine_import_path(&file, &[]).is_ok(),
            "unset allow-list must stay permissive (admin-gated endpoint)"
        );
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn test_confine_import_path_enforces_configured_roots() {
        let allowed = std::env::temp_dir().join(format!(
            "memvault_import_roots_allowed_{}",
            Uuid::new_v4().simple()
        ));
        let other = std::env::temp_dir().join(format!(
            "memvault_import_roots_other_{}",
            Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(allowed.join("nested")).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let inside = allowed.join("nested/AGENTS.md");
        std::fs::write(&inside, "# x\n").unwrap();
        let outside = other.join("AGENTS.md");
        std::fs::write(&outside, "# x\n").unwrap();

        let roots = vec![allowed.clone()];
        assert!(
            confine_import_path(&inside, &roots).is_ok(),
            "a path inside a configured root must be allowed"
        );
        assert!(
            confine_import_path(&outside, &roots).is_err(),
            "a path outside every configured root must be rejected"
        );
        // Lexical escape (`nested/../..`) must not slip past the check.
        let escapes = allowed.join("nested/../../..");
        assert!(
            confine_import_path(&escapes, &roots).is_err(),
            "a `..` escape must be rejected after canonicalization"
        );

        std::fs::remove_dir_all(allowed).ok();
        std::fs::remove_dir_all(other).ok();
    }

    #[tokio::test]
    async fn test_agent_import_unknown_agent_is_bad_request() {
        let app = spawn_app(false).await;
        let resp = app
            .client
            .post(format!("{}/api/agents/import/run", app.base))
            .json(&serde_json::json!({ "agent": "no-such-agent" }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn test_agent_import_not_detected_is_bad_request() {
        let app = spawn_app(false).await;
        let empty_dir = std::env::temp_dir().join(format!(
            "memvault_rest_import_empty_{}",
            Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&empty_dir).unwrap();
        let resp = app
            .client
            .post(format!("{}/api/agents/import/preview", app.base))
            .json(&serde_json::json!({ "agent": "codex", "path": empty_dir.to_string_lossy() }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        std::fs::remove_dir_all(empty_dir).ok();
    }

    #[tokio::test]
    async fn test_export_import_json_roundtrip() {
        let app = spawn_app(false).await;
        save(&app, save_body("roundtrip me")).await;

        let resp = app
            .client
            .get(format!("{}/api/export?format=json", app.base))
            .send()
            .await
            .unwrap();
        assert!(resp.status().is_success());
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["data"]["format"], "json");
        let content = body["data"]["content"].as_str().unwrap().to_string();
        assert!(content.contains("roundtrip me"));

        // Importing the exact export output into a fresh store must restore it.
        let app2 = spawn_app(false).await;
        let resp = app2
            .client
            .post(format!("{}/api/import", app2.base))
            .json(&serde_json::json!({ "format": "json", "content": content }))
            .send()
            .await
            .unwrap();
        assert!(resp.status().is_success());
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["data"]["imported"], 1);

        let resp = app2
            .client
            .get(format!("{}/api/memories", app2.base))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["data"][0]["content"], "roundtrip me");
    }

    #[tokio::test]
    async fn test_import_same_store_skips_existing_ids() {
        // Importing an export back into the very store it came from must
        // succeed (idempotent), reporting the already-existing ids as skipped
        // instead of failing on the UNIQUE constraint.
        let app = spawn_app(false).await;
        save(&app, save_body("idempotent roundtrip")).await;

        let resp = app
            .client
            .get(format!("{}/api/export?format=json", app.base))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        let content = body["data"]["content"].as_str().unwrap().to_string();

        let resp = app
            .client
            .post(format!("{}/api/import", app.base))
            .json(&serde_json::json!({ "format": "json", "content": content }))
            .send()
            .await
            .unwrap();
        assert!(resp.status().is_success());
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["data"]["imported"], 0);
        assert_eq!(body["data"]["skipped"][0]["reason"], "already exists");

        let resp = app
            .client
            .get(format!("{}/api/memories", app.base))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["data"].as_array().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn test_export_import_markdown_roundtrip() {
        let app = spawn_app(false).await;
        save(&app, save_body("markdown roundtrip")).await;

        let resp = app
            .client
            .get(format!("{}/api/export?format=markdown", app.base))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        let files = body["data"]["files"].as_array().unwrap().clone();
        assert_eq!(files.len(), 1);

        let app2 = spawn_app(false).await;
        let resp = app2
            .client
            .post(format!("{}/api/import", app2.base))
            .json(&serde_json::json!({ "format": "markdown", "files": files }))
            .send()
            .await
            .unwrap();
        assert!(resp.status().is_success());
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["data"]["imported"], 1);
        assert!(body["data"]["skipped"].as_array().unwrap().is_empty());
    }

    #[tokio::test]
    async fn test_import_markdown_reports_bad_file_without_failing_the_batch() {
        let app = spawn_app(false).await;
        let resp = app
            .client
            .post(format!("{}/api/import", app.base))
            .json(&serde_json::json!({
                "format": "markdown",
                "files": [{ "filename": "broken.md", "content": "no frontmatter here" }],
            }))
            .send()
            .await
            .unwrap();
        assert!(resp.status().is_success());
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["data"]["imported"], 0);
        let skipped = body["data"]["skipped"].as_array().unwrap();
        assert_eq!(skipped.len(), 1);
        assert_eq!(skipped[0]["filename"], "broken.md");
    }

    #[tokio::test]
    async fn test_backup_endpoint_returns_a_valid_sqlite_file() {
        let app = spawn_app(false).await;
        save(&app, save_body("back me up")).await;

        let resp = app
            .client
            .post(format!("{}/api/backup", app.base))
            .send()
            .await
            .unwrap();
        assert!(resp.status().is_success());
        assert_eq!(
            resp.headers().get("content-type").unwrap(),
            "application/octet-stream"
        );
        let disposition = resp
            .headers()
            .get("content-disposition")
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        assert!(disposition.contains("memvault-backup-") && disposition.contains(".db"));

        let bytes = resp.bytes().await.unwrap();
        assert!(!bytes.is_empty());
        // SQLite files start with this fixed 16-byte magic header.
        assert_eq!(&bytes[0..16], b"SQLite format 3\0");
    }

    #[tokio::test]
    async fn test_checkpoints_and_restore_roundtrip() {
        let app = spawn_app(false).await;
        let (_status, saved) = save(&app, save_body("version 1")).await;
        let id = saved["data"]["id"].as_str().unwrap().to_string();

        // Edit it once so a history row exists to restore back to.
        let resp = app
            .client
            .put(format!("{}/api/memories/{}", app.base, id))
            .json(&serde_json::json!({ "content": "version 2" }))
            .send()
            .await
            .unwrap();
        assert!(resp.status().is_success());

        let resp = app
            .client
            .get(format!("{}/api/memories/{}/checkpoints", app.base, id))
            .send()
            .await
            .unwrap();
        assert!(resp.status().is_success());
        let body: serde_json::Value = resp.json().await.unwrap();
        let entries = body["data"].as_array().unwrap();
        assert_eq!(
            entries.len(),
            1,
            "one history row snapshotting version 1 before the edit"
        );
        assert_eq!(entries[0]["memory_id"], id);
        let history_id = entries[0]["history_id"].as_i64().unwrap();

        let resp = app
            .client
            .get(format!("{}/api/checkpoints", app.base))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        assert!(!body["data"].as_array().unwrap().is_empty());

        let resp = app
            .client
            .post(format!(
                "{}/api/checkpoints/{}/restore",
                app.base, history_id
            ))
            .send()
            .await
            .unwrap();
        assert!(resp.status().is_success());
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["data"]["content"], "version 1");

        // Confirm the store itself was actually reverted, not just the response.
        let resp = app
            .client
            .get(format!("{}/api/memories", app.base))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["data"][0]["content"], "version 1");
    }

    #[tokio::test]
    async fn test_restore_unknown_history_id_is_not_found() {
        let app = spawn_app(false).await;
        let resp = app
            .client
            .post(format!(
                "{}/api/checkpoints/{}/restore",
                app.base, 999_999_999
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn test_import_skills_endpoint_parses_and_saves() {
        let app = spawn_app(false).await;
        let markdown = "# Deploy the dashboard\n\
trigger: user asks to deploy\n\
1. Build the frontend\n\
2. Run the release script\n\
verification: check the health endpoint\n";

        let resp = app
            .client
            .post(format!("{}/api/skills/import", app.base))
            .json(&serde_json::json!({ "markdown": markdown }))
            .send()
            .await
            .unwrap();
        assert!(resp.status().is_success());
        let body: serde_json::Value = resp.json().await.unwrap();
        let imported = body["data"]["imported"].as_array().unwrap();
        assert_eq!(imported.len(), 1);
        assert_eq!(imported[0]["title"], "Deploy the dashboard");
        assert_eq!(imported[0]["steps"], 2);

        // Default `approve=false` lands the skill in the review inbox.
        let resp = app
            .client
            .get(format!("{}/api/inbox?limit=10", app.base))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        let inbox = body["data"]["memories"].as_array().unwrap();
        assert_eq!(inbox.len(), 1);
        assert_eq!(inbox[0]["type"], "skill");
    }

    #[tokio::test]
    async fn test_list_agents_redacts_api_key() {
        let app = spawn_app_with_admin_key("s3cr3t-plaintext").await;

        let resp = app
            .client
            .get(format!("{}/api/agents", app.base))
            .header(API_KEY_HEADER, "s3cr3t-plaintext")
            .send()
            .await
            .unwrap();
        assert!(resp.status().is_success());
        let raw = resp.text().await.unwrap();
        assert!(
            !raw.contains("s3cr3t-plaintext"),
            "the api_key value must never appear in the response body"
        );
        assert!(
            !raw.contains("\"api_key\""),
            "the raw api_key field must be omitted entirely (only the derived has_api_key is allowed)"
        );

        let body: serde_json::Value = serde_json::from_str(&raw).unwrap();
        let profiles = body["data"].as_array().unwrap();
        let admin = profiles.iter().find(|p| p["id"] == "admin").unwrap();
        assert_eq!(admin["has_api_key"], true);
        assert!(admin["inject_rules"]["max_memories"].is_number());
    }

    #[tokio::test]
    async fn test_list_agents_includes_default_profile_without_key() {
        let app = spawn_app(false).await;
        let resp = app
            .client
            .get(format!("{}/api/agents", app.base))
            .send()
            .await
            .unwrap();
        assert!(resp.status().is_success());
        let body: serde_json::Value = resp.json().await.unwrap();
        let profiles = body["data"].as_array().unwrap();
        assert!(!profiles.is_empty());
        assert!(profiles.iter().all(|p| p["has_api_key"] == false));
    }

    #[tokio::test]
    async fn test_doctor_endpoint_reports_pending_review() {
        let app = spawn_app(false).await;
        // A freshly saved memory (no human_reviewed override) lands pending review.
        save(&app, save_body("needs a look")).await;

        let resp = app
            .client
            .get(format!("{}/api/doctor", app.base))
            .send()
            .await
            .unwrap();
        assert!(resp.status().is_success());
        let body: serde_json::Value = resp.json().await.unwrap();
        assert!(body["data"]["total_memories"].as_u64().unwrap() >= 1);
        let findings = body["data"]["findings"].as_array().unwrap();
        let pending = findings
            .iter()
            .find(|f| f["check"] == "pending_review")
            .expect("pending_review finding must be present");
        assert!(pending["count"].as_u64().unwrap() >= 1);
    }

    #[tokio::test]
    async fn test_capabilities_endpoint_without_embedder() {
        let app = spawn_app(false).await;
        let resp = app
            .client
            .get(format!("{}/api/capabilities", app.base))
            .send()
            .await
            .unwrap();
        assert!(resp.status().is_success());
        let body: serde_json::Value = resp.json().await.unwrap();
        let rows = body["data"].as_array().unwrap();
        assert_eq!(rows.len(), 6);
        assert!(rows.iter().any(|r| r["available"] == true));
        assert!(rows.iter().any(|r| r["available"] == false));
    }

    #[tokio::test]
    async fn test_storage_backend_endpoint_reports_sqlite() {
        let app = spawn_app(false).await;
        let resp = app
            .client
            .get(format!("{}/api/system/backend", app.base))
            .send()
            .await
            .unwrap();
        assert!(resp.status().is_success());
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["data"]["backend"], "sqlite");
    }

    #[tokio::test]
    async fn test_storage_backend_endpoint_reports_markdown() {
        let dir = std::env::temp_dir().join(format!(
            "memvault_mcp_rest_backend_md_{}",
            Uuid::new_v4().simple()
        ));
        let app = spawn_app_markdown(&dir).await;
        let resp = app
            .client
            .get(format!("{}/api/system/backend", app.base))
            .send()
            .await
            .unwrap();
        assert!(resp.status().is_success());
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["data"]["backend"], "markdown");

        std::fs::remove_dir_all(dir).ok();
    }

    /// Regression: a markdown-backend import must not let a memory `id` with
    /// `../` escape the vault directory (arbitrary write/delete outside it).
    #[tokio::test]
    async fn test_markdown_import_rejects_traversal_ids() {
        let base = std::env::temp_dir().join(format!(
            "memvault_mcp_rest_md_traversal_{}",
            Uuid::new_v4().simple()
        ));
        let dir = base.join("vault");
        std::fs::create_dir_all(&dir).unwrap();
        let app = spawn_app_markdown(&dir).await;

        // `../memvault_traversal_escape` would resolve here if not rejected.
        let escape = base.join("memvault_traversal_escape.md");
        let evil = "---\nid: ../memvault_traversal_escape\ntype: fact\npriority: REFERENCE\n---\n\npwned\n";
        let resp = app
            .client
            .post(format!("{}/api/import", app.base))
            .json(&serde_json::json!({
                "format": "markdown",
                "files": [{ "filename": "evil.md", "content": evil }],
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::BAD_REQUEST,
            "an id that escapes the vault must be rejected"
        );
        assert!(
            !escape.exists(),
            "a traversal id must not create a file outside the vault"
        );

        std::fs::remove_dir_all(base).ok();
    }

    #[tokio::test]
    async fn test_confirm_read_and_delete() {
        let app = spawn_app(false).await;
        let (_status, saved) = save(&app, save_body("to read")).await;
        let id = saved["data"]["id"].as_str().unwrap().to_string();

        let resp = app
            .client
            .post(format!("{}/api/confirm-read", app.base))
            .json(&serde_json::json!({ "memory_ids": [id] }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.json::<serde_json::Value>().await.unwrap()["ok"], true);

        let resp = app
            .client
            .delete(format!("{}/api/memories/{}", app.base, id))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
    }

    #[tokio::test]
    async fn test_update_memory_partial_patch_preserves_other_fields() {
        let app = spawn_app(false).await;
        let (_status, saved) = save(
            &app,
            serde_json::json!({
                "content": "original content",
                "priority": "REFERENCE",
                "tags": ["a", "b"],
            }),
        )
        .await;
        let id = saved["data"]["id"].as_str().unwrap().to_string();

        let resp = app
            .client
            .put(format!("{}/api/memories/{}", app.base, id))
            .json(&serde_json::json!({ "priority": "MUST" }))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["ok"], true);
        assert_eq!(body["data"]["priority"], "MUST");
        // untouched fields survive the patch
        assert_eq!(body["data"]["content"], "original content");
        assert_eq!(body["data"]["tags"], serde_json::json!(["a", "b"]));
    }

    #[tokio::test]
    async fn test_save_memory_with_skill_meta() {
        let app = spawn_app(false).await;
        let (status, saved) = save(
            &app,
            serde_json::json!({
                "content": "deploy runbook",
                "type": "skill",
                "skill_trigger": "deploy",
                "skill_steps": ["check env", "push"],
                "skill_verification": "health check",
            }),
        )
        .await;
        assert_eq!(status, 200);
        let id = saved["data"]["id"].as_str().unwrap().to_string();

        // Save responses are minimal — refetch via list to verify skill_meta.
        let resp = app
            .client
            .get(format!("{}/api/memories", app.base))
            .send()
            .await
            .unwrap();
        let list: serde_json::Value = resp.json().await.unwrap();
        let mem = list["data"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["id"] == id)
            .expect("saved skill must be listed")
            .clone();
        assert_eq!(mem["skill_meta"]["trigger"], "deploy");
        assert_eq!(mem["skill_meta"]["version"], 1);
        assert_eq!(mem["skill_meta"]["steps"].as_array().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn test_save_memory_visibility_roundtrip_and_default() {
        let app = spawn_app(false).await;
        // Default → scoped.
        let (_s, saved) = save(&app, serde_json::json!({ "content": "scoped fact" })).await;
        let scoped_id = saved["data"]["id"].as_str().unwrap().to_string();
        // Explicit → shared.
        let (_s, saved) = save(
            &app,
            serde_json::json!({ "content": "team pool fact", "visibility": "shared" }),
        )
        .await;
        let shared_id = saved["data"]["id"].as_str().unwrap().to_string();

        let resp = app
            .client
            .get(format!("{}/api/memories", app.base))
            .send()
            .await
            .unwrap();
        let list: serde_json::Value = resp.json().await.unwrap();
        let arr = list["data"].as_array().unwrap();
        let scoped = arr.iter().find(|m| m["id"] == scoped_id).unwrap();
        let shared = arr.iter().find(|m| m["id"] == shared_id).unwrap();
        assert_eq!(scoped["visibility"], "scoped");
        assert_eq!(shared["visibility"], "shared");
    }

    #[tokio::test]
    async fn test_update_memory_sets_and_clears_skill_meta() {
        let app = spawn_app(false).await;
        let (_status, saved) = save(&app, save_body("deploy process")).await;
        let id = saved["data"]["id"].as_str().unwrap().to_string();

        let resp = app
            .client
            .put(format!("{}/api/memories/{}", app.base, id))
            .json(&serde_json::json!({
                "type": "skill",
                "skill_trigger": "deploy",
                "skill_steps": ["build", "test", "push"],
                "skill_verification": "health check passes",
            }))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["ok"], true);
        assert_eq!(body["data"]["type"], "skill");

        // fetch via list to confirm the memory still resolves after the patch
        let resp = app
            .client
            .get(format!("{}/api/memories", app.base))
            .send()
            .await
            .unwrap();
        let list: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(list["data"][0]["id"], id);
    }

    /// Regression: the Web Dashboard's `updateMemory` always round-trips
    /// `skill_trigger/skill_steps/skill_verification` as explicit `null` on
    /// every edit, skill or not (`dashboard/src/api.ts`). Editing a plain
    /// fact through that shape must not stamp it with a default
    /// `skill_meta` — explicit-null-on-all-three must read as "no skill
    /// intent", not "has skill fields".
    #[tokio::test]
    async fn test_update_memory_editing_fact_with_null_skill_fields_stays_a_fact() {
        let app = spawn_app(false).await;
        let (_status, saved) = save(&app, save_body("plain fact, never a skill")).await;
        let id = saved["data"]["id"].as_str().unwrap().to_string();

        let resp = app
            .client
            .put(format!("{}/api/memories/{}", app.base, id))
            .json(&serde_json::json!({
                "content": "plain fact, edited",
                "priority": "REFERENCE",
                "type": "fact",
                "tags": [],
                "skill_trigger": null,
                "skill_steps": null,
                "skill_verification": null,
            }))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["ok"], true);
        assert_eq!(body["data"]["type"], "fact");
        assert!(
            body["data"]["skill_meta"].is_null(),
            "editing a plain fact must not create a default skill_meta: {}",
            body["data"]["skill_meta"]
        );
    }

    async fn skill_patch_fixture(
        app: &TestApp,
        id: &str,
        patch: serde_json::Value,
    ) -> serde_json::Value {
        let response = app
            .client
            .put(format!("{}/api/memories/{id}", app.base))
            .json(&patch)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body: serde_json::Value = response.json().await.unwrap();
        assert_eq!(body["ok"], true);
        body["data"].clone()
    }

    #[tokio::test]
    async fn test_update_memory_clear_only_skill_fields_and_repeated_noops() {
        for (patch, trigger, steps, verification) in [
            (
                serde_json::json!({ "skill_trigger": null }),
                serde_json::Value::Null,
                serde_json::json!(["build", "test"]),
                serde_json::json!("health check"),
            ),
            (
                serde_json::json!({ "skill_steps": [] }),
                serde_json::json!("deploy"),
                serde_json::json!([]),
                serde_json::json!("health check"),
            ),
            (
                serde_json::json!({ "skill_steps": null }),
                serde_json::json!("deploy"),
                serde_json::json!([]),
                serde_json::json!("health check"),
            ),
            (
                serde_json::json!({ "skill_verification": null }),
                serde_json::json!("deploy"),
                serde_json::json!(["build", "test"]),
                serde_json::Value::Null,
            ),
            (
                serde_json::json!({ "skill_trigger": null, "skill_steps": [], "skill_verification": null }),
                serde_json::Value::Null,
                serde_json::json!([]),
                serde_json::Value::Null,
            ),
        ] {
            let app = spawn_app(false).await;
            let (status, saved) = save(
                &app,
                serde_json::json!({
                    "content": "deploy runbook",
                    "type": "skill",
                    "skill_trigger": "deploy",
                    "skill_steps": ["build", "test"],
                    "skill_verification": "health check",
                    "human_reviewed": true,
                    "namespace": "project:patch",
                    "tags": ["needs-revision", "preserved"],
                }),
            )
            .await;
            assert_eq!(status, StatusCode::OK);
            let id = saved["data"]["id"].as_str().unwrap();
            let edited = skill_patch_fixture(&app, id, patch.clone()).await;
            assert_eq!(edited["skill_meta"]["trigger"], trigger);
            assert_eq!(edited["skill_meta"]["steps"], steps);
            assert_eq!(edited["skill_meta"]["verification"], verification);
            assert_eq!(edited["skill_meta"]["version"], 2);
            assert_eq!(edited["type"], "skill");
            assert_eq!(edited["human_reviewed"], true);
            assert_eq!(edited["namespace"], "project:patch");
            assert_eq!(edited["tags"], serde_json::json!(["preserved"]));
            // A no-op must not bump the procedure or clear a later revision flag.
            skill_patch_fixture(
                &app,
                id,
                serde_json::json!({ "tags": ["needs-revision", "preserved"] }),
            )
            .await;
            for _ in 0..2 {
                let repeated = skill_patch_fixture(&app, id, patch.clone()).await;
                assert_eq!(repeated["skill_meta"], edited["skill_meta"]);
                assert_eq!(
                    repeated["tags"],
                    serde_json::json!(["needs-revision", "preserved"])
                );
            }
        }
    }

    #[tokio::test]
    async fn test_update_memory_mixed_skill_clear_set_and_demotion() {
        let app = spawn_app(false).await;
        let (_, saved) = save(
            &app,
            serde_json::json!({
                "content": "deploy runbook",
                "type": "skill",
                "skill_trigger": "deploy",
                "skill_steps": ["build"],
                "skill_verification": "health check",
            }),
        )
        .await;
        let id = saved["data"]["id"].as_str().unwrap();
        let edited = skill_patch_fixture(
            &app,
            id,
            serde_json::json!({
                "skill_trigger": null, "skill_steps": ["build", "test"],
            }),
        )
        .await;
        assert!(edited["skill_meta"]["trigger"].is_null());
        assert_eq!(
            edited["skill_meta"]["steps"],
            serde_json::json!(["build", "test"])
        );
        assert_eq!(edited["skill_meta"]["verification"], "health check");
        assert_eq!(edited["skill_meta"]["version"], 2);
        let demoted = skill_patch_fixture(&app, id, serde_json::json!({
            "type": "fact", "skill_trigger": null, "skill_steps": [], "skill_verification": null,
        })).await;
        assert_eq!(demoted["type"], "fact");
        assert!(demoted["skill_meta"].is_null());
    }

    #[tokio::test]
    async fn test_update_memory_empty_skill_fields_do_not_create_metadata() {
        for memory_type in ["fact", "skill"] {
            for patch in [
                serde_json::json!({ "skill_trigger": null, "skill_steps": null, "skill_verification": null }),
                serde_json::json!({ "skill_trigger": null, "skill_steps": [], "skill_verification": null }),
                serde_json::json!({ "skill_trigger": "", "skill_steps": [], "skill_verification": " " }),
            ] {
                let app = spawn_app(false).await;
                let (_, saved) = save(
                    &app,
                    serde_json::json!({ "content": "plain memory", "type": memory_type }),
                )
                .await;
                let id = saved["data"]["id"].as_str().unwrap();
                let edited = skill_patch_fixture(&app, id, patch).await;
                assert_eq!(edited["type"], memory_type);
                assert!(edited["skill_meta"].is_null());
            }
        }
    }

    #[tokio::test]
    async fn test_update_memory_skill_version_evolution() {
        let app = spawn_app(false).await;
        // Create a skill with the needs-revision flag (as a failed task would).
        let (_status, saved) = save(&app, save_body("deploy process")).await;
        let id = saved["data"]["id"].as_str().unwrap().to_string();
        let resp = app
            .client
            .put(format!("{}/api/memories/{}", app.base, id))
            .json(&serde_json::json!({
                "type": "skill",
                "tags": ["needs-revision", "deploy"],
                "skill_trigger": "deploy",
                "skill_steps": ["build", "push"],
            }))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(
            body["data"]["skill_meta"]["version"], 1,
            "first definition is v1"
        );

        // Human revises the steps → version bumps, flag clears.
        let resp = app
            .client
            .put(format!("{}/api/memories/{}", app.base, id))
            .json(&serde_json::json!({
                "skill_steps": ["build", "test", "push"],
            }))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["data"]["skill_meta"]["version"], 2);
        let tags: Vec<&str> = body["data"]["tags"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t.as_str().unwrap())
            .collect();
        assert!(!tags.contains(&"needs-revision"), "edit clears the flag");
        assert!(tags.contains(&"deploy"), "other tags preserved");

        // No-op edit (same steps) → no bump.
        let resp = app
            .client
            .put(format!("{}/api/memories/{}", app.base, id))
            .json(&serde_json::json!({
                "skill_steps": ["build", "test", "push"],
            }))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(
            body["data"]["skill_meta"]["version"], 2,
            "unchanged edit must not bump"
        );
    }

    #[tokio::test]
    async fn test_update_memory_layer_and_namespace() {
        let app = spawn_app(false).await;
        let (_status, saved) = save(&app, save_body("layer test")).await;
        let id = saved["data"]["id"].as_str().unwrap().to_string();

        let resp = app
            .client
            .put(format!("{}/api/memories/{}", app.base, id))
            .json(&serde_json::json!({ "layer": "L3", "namespace": "project:foo" }))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["data"]["layer"], "L3");
        assert_eq!(body["data"]["namespace"], "project:foo");
    }

    #[tokio::test]
    async fn test_update_memory_missing_returns_error() {
        let app = spawn_app(false).await;
        let resp = app
            .client
            .put(format!("{}/api/memories/mem_nope", app.base))
            .json(&serde_json::json!({ "content": "x" }))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["ok"], false);
    }

    /// Regression: `UpdateRequest` used plain `Option`, so `instruction: null`
    /// was indistinguishable from the field being absent — the Obsidian plugin
    /// sends `instruction: patch.instruction || null`, which silently kept the
    /// old instruction when the user cleared it.
    #[tokio::test]
    async fn test_update_memory_can_clear_instruction_with_null() {
        let app = spawn_app(false).await;
        let (_status, saved) = save(&app, save_body("clear me")).await;
        let id = saved["data"]["id"].as_str().unwrap().to_string();

        // 1. set an instruction
        let resp = app
            .client
            .put(format!("{}/api/memories/{}", app.base, id))
            .json(&serde_json::json!({ "instruction": "do the thing" }))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["ok"], true);
        assert_eq!(body["data"]["instruction"], "do the thing");

        // 2. clear it with null
        let resp = app
            .client
            .put(format!("{}/api/memories/{}", app.base, id))
            .json(&serde_json::json!({ "instruction": null }))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["ok"], true);
        let inst = body["data"]["instruction"].clone();
        assert!(inst.is_null(), "instruction should be cleared, got {inst}");
    }

    /// Regression: unknown enum strings used to be silently coerced (MUST → Reference,
    /// any type → Fact). They must now surface as a 400.
    #[tokio::test]
    async fn test_update_memory_rejects_invalid_values_with_400() {
        let app = spawn_app(false).await;
        let (_status, saved) = save(&app, save_body("base")).await;
        let id = saved["data"]["id"].as_str().unwrap().to_string();

        for (field, value) in [
            ("priority", "MUSTT"),
            ("type", "not-a-type"),
            ("layer", "L9"),
        ] {
            let resp = app
                .client
                .put(format!("{}/api/memories/{}", app.base, id))
                .json(&serde_json::json!({ field: value }))
                .send()
                .await
                .unwrap();
            assert_eq!(
                resp.status(),
                reqwest::StatusCode::BAD_REQUEST,
                "field {field}={value} should be rejected"
            );
            let body: serde_json::Value = resp.json().await.unwrap();
            assert_eq!(body["ok"], false);
        }
    }

    #[tokio::test]
    async fn test_update_memory_content_null_returns_400() {
        // `content` is a non-nullable String; an explicit null used to be a
        // silent no-op instead of a 400, unlike priority/type/layer.
        let app = spawn_app(false).await;
        let (_status, saved) = save(&app, save_body("base")).await;
        let id = saved["data"]["id"].as_str().unwrap().to_string();

        let resp = app
            .client
            .put(format!("{}/api/memories/{}", app.base, id))
            .json(&serde_json::json!({ "content": null }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), reqwest::StatusCode::BAD_REQUEST);
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["ok"], false);
    }

    #[tokio::test]
    async fn test_save_rejects_blank_content() {
        // A missing `content` field is already a 422 from serde; an *empty*
        // (or whitespace-only) body used to sail through and be saved as a
        // blank row. It must be a 400 and must not reach the store.
        let app = spawn_app(false).await;
        for content in ["", "   ", "\n\t  "] {
            let (status, body) = save(&app, save_body(content)).await;
            assert_eq!(
                status,
                reqwest::StatusCode::BAD_REQUEST,
                "content {content:?} should be rejected, got {body}"
            );
            assert_eq!(body["ok"], false);
        }

        // Nothing was persisted — the store is still empty.
        let resp = app
            .client
            .get(format!("{}/api/memories", app.base))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        assert!(body["data"].as_array().unwrap().is_empty());
    }

    #[tokio::test]
    async fn test_update_memory_blank_content_returns_400() {
        let app = spawn_app(false).await;
        let (_status, saved) = save(&app, save_body("original content")).await;
        let id = saved["data"]["id"].as_str().unwrap().to_string();

        let resp = app
            .client
            .put(format!("{}/api/memories/{}", app.base, id))
            .json(&serde_json::json!({ "content": "   " }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), reqwest::StatusCode::BAD_REQUEST);
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["ok"], false);

        // The rejected write must not have blanked the existing content.
        let resp = app
            .client
            .get(format!("{}/api/memories", app.base))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["data"][0]["content"], "original content");
    }

    #[tokio::test]
    async fn test_delete_missing_returns_error() {
        let app = spawn_app(false).await;
        let resp = app
            .client
            .delete(format!("{}/api/memories/mem_nope", app.base))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["ok"], false);
        assert!(body["error"].as_str().is_some());
    }

    #[tokio::test]
    async fn test_inbox_flow() {
        let app = spawn_app(false).await;
        let (_status, saved) = save(&app, save_body("pending review")).await;
        let id = saved["data"]["id"].as_str().unwrap().to_string();

        let resp = app
            .client
            .get(format!("{}/api/inbox", app.base))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["data"]["total"], 1);

        // approve
        let resp = app
            .client
            .post(format!("{}/api/inbox/{}/approve", app.base, id))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.json::<serde_json::Value>().await.unwrap()["ok"], true);

        // reject a second memory
        let (_status, saved2) = save(&app, save_body("to reject")).await;
        let id2 = saved2["data"]["id"].as_str().unwrap().to_string();
        let resp = app
            .client
            .post(format!("{}/api/inbox/{}/reject", app.base, id2))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);

        // edit a third memory
        let (_status, saved3) = save(&app, save_body("to edit")).await;
        let id3 = saved3["data"]["id"].as_str().unwrap().to_string();
        let resp = app
            .client
            .post(format!("{}/api/inbox/{}/edit", app.base, id3))
            .json(&serde_json::json!({ "edited_content": "edited now" }))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["ok"], true);
        assert_eq!(body["data"]["edited"], id3);
    }

    #[tokio::test]
    async fn test_inbox_attaches_the_proposal_target_for_diffing() {
        // The Dashboard reviews through this endpoint, and a proposal is
        // indistinguishable from a near-duplicate draft without its target: same
        // namespace, near-identical content, both unreviewed. Shipping the
        // target's text here is what makes the review decidable in one call
        // instead of a lookup per proposal (§9.3.1).
        let app = spawn_app(false).await;
        let (_status, saved) = save(&app, save_body("always run migrations before deploy")).await;
        let target_id = saved["data"]["id"].as_str().unwrap().to_string();

        let resp = app
            .client
            .post(format!(
                "{}/api/memories/{}/propose-edit",
                app.base, target_id
            ))
            .json(&serde_json::json!({
                "old_text": "before deploy",
                "new_text": "only after approval",
                "agent_id": "claude-code",
            }))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["ok"], true, "{body}");
        assert_eq!(body["data"]["target_modified"], false);
        let proposal_id = body["data"]["proposal_id"].as_str().unwrap().to_string();

        let resp = app
            .client
            .get(format!("{}/api/inbox", app.base))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        let memories = body["data"]["memories"].as_array().unwrap();

        let proposal = memories
            .iter()
            .find(|m| m["id"].as_str() == Some(proposal_id.as_str()))
            .expect("the proposal must be in the inbox");
        assert_eq!(
            proposal["proposes_supersede_of"].as_str(),
            Some(target_id.as_str()),
            "the link must be visible so the UI can label it"
        );
        assert_eq!(
            proposal["proposal"]["target_id"].as_str(),
            Some(target_id.as_str())
        );
        assert_eq!(
            proposal["proposal"]["target_content"].as_str(),
            Some("always run migrations before deploy"),
            "the target's current text must ship with the listing"
        );
        assert_eq!(
            proposal["proposal"]["target_still_live"].as_bool(),
            Some(true)
        );
        // The consequence of each action is stated in the payload rather than
        // left to the reviewer knowing the mechanism.
        assert!(
            proposal["proposal"]["on_approve"]
                .as_str()
                .unwrap()
                .contains("superseded")
        );
        assert!(
            proposal["proposal"]["on_reject"]
                .as_str()
                .unwrap()
                .contains("never changed")
        );

        // An ordinary draft must not grow a proposal block, or every item in the
        // inbox would look like a pending edit.
        let target = memories
            .iter()
            .find(|m| m["id"].as_str() == Some(target_id.as_str()))
            .expect("the target is unreviewed too, so it is also listed");
        assert!(target["proposal"].is_null());
        assert!(target["proposes_supersede_of"].is_null());

        // Approving through REST supersedes the target and reports it.
        let resp = app
            .client
            .post(format!("{}/api/inbox/{}/approve", app.base, proposal_id))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(
            body["data"]["superseded_target"].as_str(),
            Some(target_id.as_str()),
            "the reviewer must be told a different memory was replaced"
        );
    }

    #[tokio::test]
    async fn test_proposer_can_withdraw_a_pending_proposal_over_rest() {
        let app = spawn_app(false).await;
        let (_status, saved) = save(&app, save_body("always run migrations before deploy")).await;
        let target_id = saved["data"]["id"].as_str().unwrap().to_string();

        let resp = app
            .client
            .post(format!(
                "{}/api/memories/{}/propose-edit",
                app.base, target_id
            ))
            .json(&serde_json::json!({
                "old_text": "before deploy",
                "new_text": "only after approval",
                "agent_id": "claude-code",
            }))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        let proposal_id = body["data"]["proposal_id"].as_str().unwrap().to_string();

        let resp = app
            .client
            .post(format!(
                "{}/api/memories/{}/withdraw-edit",
                app.base, proposal_id
            ))
            .json(&serde_json::json!({ "agent_id": "someone-else" }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 400, "a non-proposer must be refused");

        let resp = app
            .client
            .post(format!(
                "{}/api/memories/{}/withdraw-edit",
                app.base, proposal_id
            ))
            .json(&serde_json::json!({ "agent_id": "claude-code" }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["data"]["status"], "withdrawn");
        assert_eq!(body["data"]["target_id"].as_str(), Some(target_id.as_str()));
        assert_eq!(body["data"]["target_modified"], false);

        let resp = app
            .client
            .get(format!("{}/api/memories/{}", app.base, target_id))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(
            body["data"]["content"].as_str(),
            Some("always run migrations before deploy"),
            "withdrawing a proposal must never change the target"
        );
    }

    #[tokio::test]
    async fn test_inbox_approve_missing_returns_error() {
        let app = spawn_app(false).await;
        let resp = app
            .client
            .post(format!("{}/api/inbox/mem_missing/approve", app.base))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["ok"], false);
    }

    /// Regression: `/api/inbox/{id}/reject` must refuse an already-approved
    /// memory instead of silently deleting it — same guard `review_memory`
    /// (MCP) already has, now applied to the REST inbox endpoint too.
    #[tokio::test]
    async fn test_inbox_reject_refuses_already_approved_memory() {
        let app = spawn_app(false).await;
        let (_status, saved) = save(&app, save_body("already trusted")).await;
        let id = saved["data"]["id"].as_str().unwrap().to_string();

        let resp = app
            .client
            .post(format!("{}/api/inbox/{}/approve", app.base, id))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.json::<serde_json::Value>().await.unwrap()["ok"], true);

        let resp = app
            .client
            .post(format!("{}/api/inbox/{}/reject", app.base, id))
            .send()
            .await
            .unwrap();
        let status = resp.status();
        let body: serde_json::Value = resp.json().await.unwrap();
        assert!(status.is_client_error(), "expected 4xx, got {status}");
        assert_eq!(body["ok"], false);

        let resp = app
            .client
            .get(format!("{}/api/memories?limit=50", app.base))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        let ids: Vec<&str> = body["data"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["id"].as_str().unwrap())
            .collect();
        assert!(
            ids.contains(&id.as_str()),
            "the approved memory must survive the refused reject"
        );
    }

    #[tokio::test]
    async fn test_compliance_flow_when_enabled() {
        let app = spawn_app(true).await;
        save(
            &app,
            serde_json::json!({
                "content": "must rule",
                "priority": "MUST",
                "agent_id": "eve",
                "human_reviewed": true,
            }),
        )
        .await;

        let resp = app
            .client
            .post(format!("{}/api/session", app.base))
            .json(&serde_json::json!({ "agent_id": "eve" }))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        let sid = body["data"]["inject_session_id"]
            .as_str()
            .unwrap()
            .to_string();

        let resp = app
            .client
            .get(format!(
                "{}/api/compliance/session?session_id={}",
                app.base, sid
            ))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        assert!(body["data"]["inject_session_id"].is_string());

        let resp = app
            .client
            .get(format!("{}/api/compliance/summary", app.base))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        assert!(body["data"]["total_sessions"].as_u64().unwrap() >= 1);
    }

    #[tokio::test]
    async fn test_compliance_errors_when_disabled() {
        let app = spawn_app(false).await;
        let resp = app
            .client
            .get(format!(
                "{}/api/compliance/session?session_id=inj_x",
                app.base
            ))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["ok"], false);
        assert!(body["error"].as_str().unwrap().contains("not enabled"));
    }

    #[tokio::test]
    async fn test_effectiveness_report_reachable_when_enabled() {
        let app = spawn_app(true).await;
        save(
            &app,
            serde_json::json!({
                "content": "always set ENV_VAR before deploy",
                "agent_id": "eve",
                "human_reviewed": true,
            }),
        )
        .await;
        app.client
            .post(format!("{}/api/session", app.base))
            .json(&serde_json::json!({ "agent_id": "eve" }))
            .send()
            .await
            .unwrap();

        // No LLM judge configured in this harness, so nothing gets judged —
        // this checks the endpoint itself, not the judging logic (that's
        // covered by memvault_core::effectiveness's own unit tests).
        let resp = app
            .client
            .get(format!("{}/api/effectiveness?agent_id=eve", app.base))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["ok"], true);
        assert_eq!(body["data"]["unjudged"].as_u64().unwrap(), 1);
    }

    #[tokio::test]
    async fn test_effectiveness_report_errors_when_disabled() {
        let app = spawn_app(false).await;
        let resp = app
            .client
            .get(format!("{}/api/effectiveness", app.base))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["ok"], false);
        assert!(body["error"].as_str().unwrap().contains("not enabled"));
    }

    #[tokio::test]
    async fn learned_action_management_requires_admin_and_tracking() {
        let app = spawn_app_with_admin_key("fixture-key").await;
        let url = format!("{}/api/learned-actions", app.base);
        for request in [
            app.client.get(&url),
            app.client
                .post(format!("{url}/missing/propose-revision"))
                .json(&serde_json::json!({"snapshot":"old"})),
            app.client
                .post(format!("{url}/missing/pause"))
                .json(&serde_json::json!({"paused":true})),
        ] {
            let response = request.send().await.unwrap();
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        }
        let app = spawn_app(false).await;
        let body: serde_json::Value = app
            .client
            .get(format!("{}/api/learned-actions", app.base))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(body["error"].as_str().unwrap().contains("not enabled"));
        let app = spawn_app(true).await;
        let url = format!("{}/api/learned-actions", app.base);
        let body: serde_json::Value = app
            .client
            .get(&url)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(body["data"], serde_json::json!([]));
        let response = app
            .client
            .post(format!("{url}/missing/pause"))
            .json(&serde_json::json!({"paused":true}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn test_admin_route_rejects_missing_or_wrong_key_when_registered() {
        let app = spawn_app_with_admin_key("s3cr3t").await;

        // no header at all
        let resp = app
            .client
            .get(format!("{}/api/memories", app.base))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["ok"], false);

        // wrong key
        let resp = app
            .client
            .get(format!("{}/api/memories", app.base))
            .header(API_KEY_HEADER, "wrong-key")
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["ok"], false);
    }

    #[tokio::test]
    async fn test_admin_route_accepts_correct_key() {
        let app = spawn_app_with_admin_key("s3cr3t").await;

        let resp = app
            .client
            .get(format!("{}/api/memories", app.base))
            .header(API_KEY_HEADER, "s3cr3t")
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["ok"], true);
    }

    #[tokio::test]
    async fn test_search_rejects_anonymous_call_once_a_key_is_registered() {
        let app = spawn_app_with_keyed_agent("tester", "s3cr3t", AuthScope::All).await;

        let resp = app
            .client
            .post(format!("{}/api/search", app.base))
            .json(&serde_json::json!({ "query": "Rust" }))
            .send()
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            401,
            "omitting agent_id must not bypass a configured key"
        );

        let resp = app
            .client
            .post(format!("{}/api/search", app.base))
            .header(ADMIN_AGENT_HEADER, "tester")
            .header(API_KEY_HEADER, "s3cr3t")
            .json(&serde_json::json!({ "query": "Rust", "agent_id": "tester" }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
    }

    #[tokio::test]
    async fn test_writes_scope_allows_keyless_read_but_pins_named_keyed_agent() {
        let app = spawn_app_with_keyed_agent("tester", "s3cr3t", AuthScope::Writes).await;

        let resp = app
            .client
            .post(format!("{}/api/search", app.base))
            .json(&serde_json::json!({ "query": "Rust" }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200, "writes scope keeps reads keyless");

        let resp = app
            .client
            .post(format!("{}/api/search", app.base))
            .json(&serde_json::json!({ "query": "Rust", "agent_id": "tester" }))
            .send()
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            401,
            "naming a keyed agent must still require its key"
        );

        let resp = app
            .client
            .post(format!("{}/api/search", app.base))
            .header(API_KEY_HEADER, "s3cr3t")
            .json(&serde_json::json!({ "query": "Rust", "agent_id": "tester" }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
    }

    #[tokio::test]
    async fn test_update_priority_only_rederives_layer() {
        let app = spawn_app(false).await;
        let saved = app
            .client
            .post(format!("{}/api/memories", app.base))
            .json(&serde_json::json!({
                "content": "priority layer probe",
                "priority": "REFERENCE",
                "agent_id": "alice",
                "human_reviewed": true,
                "force_insert": true,
            }))
            .send()
            .await
            .unwrap();
        let saved: serde_json::Value = saved.json().await.unwrap();
        let id = saved["data"]["id"].as_str().unwrap().to_string();

        let resp = app
            .client
            .put(format!("{}/api/memories/{}", app.base, id))
            .json(&serde_json::json!({ "priority": "MUST" }))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["data"]["priority"], "MUST");
        assert_eq!(
            body["data"]["layer"], "L3",
            "a priority-only update must re-derive the layer"
        );

        let resp = app
            .client
            .put(format!("{}/api/memories/{}", app.base, id))
            .json(&serde_json::json!({ "priority": "MUST", "layer": "L1" }))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(
            body["data"]["layer"], "L1",
            "an explicit layer must win over the priority-derived one"
        );
    }

    /// M3: agent-facing routes previously ignored `X-MemVault-Api-Key` (the
    /// admin contract) and only honored body credentials. Both contracts
    /// must work on the same server.
    #[tokio::test]
    async fn test_agent_route_accepts_header_credentials_when_registered() {
        let app = spawn_app_with_admin_key("s3cr3t").await;

        // Header credentials on /api/session — no api_key in the body.
        let resp = app
            .client
            .post(format!("{}/api/session", app.base))
            .header(ADMIN_AGENT_HEADER, "admin")
            .header(API_KEY_HEADER, "s3cr3t")
            .json(&serde_json::json!({
                "agent_id": "admin",
                "context_hint": "header credentials",
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            200,
            "header key must authenticate /api/session"
        );
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["ok"], true);

        // Body credentials on /api/memories still work (legacy contract).
        let resp = app
            .client
            .post(format!("{}/api/memories", app.base))
            .json(&serde_json::json!({
                "agent_id": "admin",
                "content": "body-key save survives",
                "priority": "REFERENCE",
                "type": "fact",
                "api_key": "s3cr3t",
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200, "body key must still authenticate");
    }

    /// Regression: once an admin key is configured, an *unregistered* agent id
    /// must not fall through to unauthenticated mode — otherwise any caller
    /// could bypass the admin key by sending a made-up `X-MemVault-Agent-Id`.
    #[tokio::test]
    async fn test_admin_route_rejects_unregistered_agent_id_when_key_configured() {
        let app = spawn_app_with_admin_key("s3cr3t").await;

        let resp = app
            .client
            .get(format!("{}/api/memories", app.base))
            .header(ADMIN_AGENT_HEADER, "invented-agent")
            .header(API_KEY_HEADER, "s3cr3t")
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(
            body["ok"], false,
            "an unregistered agent id must not bypass the admin key"
        );

        // The registered admin id + key still works.
        let resp = app
            .client
            .get(format!("{}/api/memories", app.base))
            .header(ADMIN_AGENT_HEADER, "admin")
            .header(API_KEY_HEADER, "s3cr3t")
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["ok"], true);
    }

    #[tokio::test]
    async fn test_admin_route_dedup_requires_key_when_registered() {
        let app = spawn_app_with_admin_key("s3cr3t").await;

        let resp = app
            .client
            .post(format!("{}/api/dedup", app.base))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["ok"], false);

        let resp = app
            .client
            .post(format!("{}/api/dedup", app.base))
            .header(API_KEY_HEADER, "s3cr3t")
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["ok"], true);
    }

    #[tokio::test]
    async fn test_confirm_read_requires_admin_key_when_registered() {
        let app = spawn_app_with_admin_key("s3cr3t").await;
        let (status, saved) =
            save_authenticated(&app, save_body("read me"), "admin", "s3cr3t").await;
        assert_eq!(status, StatusCode::OK);
        let id = saved["data"]["id"].as_str().unwrap().to_string();

        let resp = app
            .client
            .post(format!("{}/api/confirm-read", app.base))
            .json(&serde_json::json!({ "memory_ids": [id] }))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(
            body["ok"], false,
            "confirm-read without a key must be rejected"
        );
    }

    #[tokio::test]
    async fn test_extract_requires_admin_key_when_registered() {
        let app = spawn_app_with_admin_key("s3cr3t").await;

        let resp = app
            .client
            .post(format!("{}/api/extract", app.base))
            .json(&serde_json::json!({ "text": "I always prefer dark mode" }))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["ok"], false, "extract without a key must be rejected");

        let resp = app
            .client
            .post(format!("{}/api/extract", app.base))
            .header(API_KEY_HEADER, "s3cr3t")
            .json(&serde_json::json!({ "text": "I always prefer dark mode" }))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["ok"], true);
    }

    #[tokio::test]
    async fn test_admin_routes_stay_open_when_no_admin_key_registered() {
        // Default registry (used by every other test in this module) has no
        // "admin" agent key configured — admin routes must keep working
        // unauthenticated, preserving back-compat with existing deployments.
        let app = spawn_app(false).await;
        let resp = app
            .client
            .get(format!("{}/api/memories", app.base))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["ok"], true);
    }

    #[tokio::test]
    async fn test_cors_allows_localhost_origin() {
        let app = spawn_app(false).await;
        let resp = app
            .client
            .get(format!("{}/health", app.base))
            .header("Origin", "http://localhost:3000")
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        assert!(
            resp.headers().contains_key("access-control-allow-origin"),
            "allowed origin must receive a CORS header"
        );
    }

    // CORS layer reads MEMVAULT_CORS_ORIGIN from a process-global env var at
    // router-build time, so these tests must not run concurrently and must
    // clean up the env var afterwards.
    static CORS_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn assert_cors_origin(origin: &str, expected: Option<&str>) {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let app = spawn_app(false).await;
            let resp = app
                .client
                .get(format!("{}/health", app.base))
                .header("Origin", origin)
                .send()
                .await
                .unwrap();
            match expected {
                Some(ok) => assert_eq!(
                    resp.headers()
                        .get("access-control-allow-origin")
                        .and_then(|v| v.to_str().ok()),
                    Some(ok),
                    "origin {origin} should be allowed with header {ok}"
                ),
                None => assert!(
                    !resp.headers().contains_key("access-control-allow-origin"),
                    "origin {origin} must NOT get a CORS header"
                ),
            }
        });
    }

    // `std::env::set_var`/`remove_var` are `unsafe` on current toolchains; these
    // tests own the env var exclusively via `CORS_LOCK` and always clean up.
    fn set_cors_env(v: Option<&str>) {
        unsafe {
            match v {
                Some(val) => std::env::set_var("MEMVAULT_CORS_ORIGIN", val),
                None => std::env::remove_var("MEMVAULT_CORS_ORIGIN"),
            }
        }
    }

    #[test]
    fn test_cors_default_allows_only_localhost() {
        let _g = CORS_LOCK.lock().unwrap();
        set_cors_env(None);
        assert_cors_origin("http://localhost:3000", Some("http://localhost:3000"));
        assert_cors_origin("http://127.0.0.1:8080", Some("http://127.0.0.1:8080"));
        assert_cors_origin("http://evil.example.com", None);
        set_cors_env(None);
    }

    /// Regression: the localhost allow-list must compare the parsed host, not a
    /// string prefix — `http://localhost.evil.com` *starts with*
    /// `http://localhost` but is an attacker-controlled origin.
    #[test]
    fn test_cors_default_rejects_lookalike_localhost_origins() {
        let _g = CORS_LOCK.lock().unwrap();
        set_cors_env(None);
        assert_cors_origin("http://localhost.evil.com", None);
        assert_cors_origin("http://localhost.evil.com:3000", None);
        assert_cors_origin("http://127.0.0.1.evil.com", None);
        assert_cors_origin("http://localhostevil.com", None);
        assert_cors_origin("http://evil.example.com/localhost", None);
        set_cors_env(None);
    }

    #[test]
    fn test_is_loopback_origin_parses_host_exactly() {
        for ok in [
            "http://localhost",
            "http://localhost:3777",
            "https://localhost:3000",
            "http://127.0.0.1:8080",
            "https://127.0.0.1",
            "http://[::1]:3000",
        ] {
            assert!(is_loopback_origin(ok), "{ok} must be treated as loopback");
        }
        for bad in [
            "http://localhost.evil.com",
            "http://127.0.0.1.evil.com",
            "http://localhostevil.com",
            "http://evil.example.com",
            "null",
            "file:///tmp/x",
            "ftp://localhost",
        ] {
            assert!(
                !is_loopback_origin(bad),
                "{bad} must NOT be treated as loopback"
            );
        }
    }

    #[test]
    fn test_cors_wildcard_allows_any_origin() {
        let _g = CORS_LOCK.lock().unwrap();
        set_cors_env(Some("*"));
        assert_cors_origin("http://localhost:5173", Some("*"));
        assert_cors_origin("https://evil.example.com", Some("*"));
        set_cors_env(None);
    }

    #[test]
    fn test_cors_origin_list_allowlist_only() {
        let _g = CORS_LOCK.lock().unwrap();
        set_cors_env(Some("http://app.example.com, http://localhost:3000"));
        assert_cors_origin("http://app.example.com", Some("http://app.example.com"));
        assert_cors_origin("http://localhost:3000", Some("http://localhost:3000"));
        assert_cors_origin("http://not-listed.example.com", None);
        set_cors_env(None);
    }

    /// Regression: write routes with a registered admin key must reject a
    /// missing/wrong key with 401 (was 500 before http_error mapping).
    #[tokio::test]
    async fn test_put_delete_reject_wrong_admin_key_with_401() {
        let app = spawn_app_with_admin_key("s3cr3t").await;
        let (status, saved) =
            save_authenticated(&app, save_body("protect me"), "admin", "s3cr3t").await;
        assert_eq!(status, StatusCode::OK);
        let id = saved["data"]["id"].as_str().unwrap().to_string();

        // wrong key -> 401
        let resp = app
            .client
            .put(format!("{}/api/memories/{}", app.base, id))
            .header("X-MemVault-Api-Key", "wrong")
            .json(&serde_json::json!({ "priority": "MUST" }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), reqwest::StatusCode::UNAUTHORIZED);

        let resp = app
            .client
            .delete(format!("{}/api/memories/{}", app.base, id))
            .header("X-MemVault-Api-Key", "wrong")
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), reqwest::StatusCode::UNAUTHORIZED);
    }

    /// Admin-key-gated like DELETE/PUT /api/memories/:id — missing/wrong
    /// key must be rejected with 401, not silently allowed or 500.
    #[tokio::test]
    async fn test_forget_endpoint_requires_admin_key() {
        let app = spawn_app_with_admin_key("s3cr3t").await;
        let (status, saved) =
            save_authenticated(&app, save_body("protect me from forget"), "admin", "s3cr3t").await;
        assert_eq!(status, StatusCode::OK);
        let id = saved["data"]["id"].as_str().unwrap().to_string();

        let resp = app
            .client
            .post(format!("{}/api/forget", app.base))
            .header("X-MemVault-Api-Key", "wrong")
            .json(&serde_json::json!({ "id": id, "dry_run": false }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), reqwest::StatusCode::UNAUTHORIZED);
    }

    /// dry_run defaults to true and must not purge anything — the caller
    /// has to explicitly opt into execution.
    #[tokio::test]
    async fn test_forget_dry_run_returns_preview_without_purging() {
        let app = spawn_app(false).await;
        let (_status, saved) = save(&app, save_body("forget me")).await;
        let id = saved["data"]["id"].as_str().unwrap().to_string();

        let resp = app
            .client
            .post(format!("{}/api/forget", app.base))
            .json(&serde_json::json!({ "id": id }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["data"]["dry_run"], serde_json::json!(true));
        assert_eq!(body["data"]["matched"].as_array().unwrap().len(), 1);

        // Still there — dry-run must not have purged it.
        let resp = app
            .client
            .get(format!("{}/api/memories", app.base))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        let ids: Vec<&str> = body["data"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["id"].as_str().unwrap())
            .collect();
        assert!(ids.contains(&id.as_str()));

        // Now execute for real.
        let resp = app
            .client
            .post(format!("{}/api/forget", app.base))
            .json(&serde_json::json!({ "id": id, "dry_run": false }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["data"]["purged"], serde_json::json!([id]));
    }

    #[tokio::test]
    async fn test_forget_bulk_namespace_prefix() {
        let app = spawn_app(false).await;
        save(&app, save_body("will stay")).await;
        let (_status, archived) = save(
            &app,
            serde_json::json!({ "content": "will be bulk-forgotten", "namespace": "archived:global" }),
        )
        .await;
        let archived_id = archived["data"]["id"].as_str().unwrap().to_string();

        let resp = app
            .client
            .post(format!("{}/api/forget", app.base))
            .json(&serde_json::json!({ "namespace_prefix": "archived:", "dry_run": false }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["data"]["purged"], serde_json::json!([archived_id]));
    }

    /// C13 regression: an execute pinned with `ids` purges EXACTLY the
    /// confirmed set — a memory that starts matching the original criteria
    /// between preview and execute must survive. Before pinned ids, the
    /// server re-evaluated the criteria at execute time, so a drifted set
    /// was purged on a confirmation that never covered it.
    #[tokio::test]
    async fn test_forget_pinned_ids_purge_exactly_the_confirmed_set() {
        let app = spawn_app(false).await;
        let (_status, first) = save(
            &app,
            serde_json::json!({ "content": "archived before preview", "namespace": "archived:global" }),
        )
        .await;
        let first_id = first["data"]["id"].as_str().unwrap().to_string();

        // Operator previews the criteria set: [first_id].
        let resp = app
            .client
            .post(format!("{}/api/forget", app.base))
            .json(&serde_json::json!({ "namespace_prefix": "archived:", "dry_run": true }))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        let matched: Vec<String> = body["data"]["matched"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["id"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(matched, vec![first_id.clone()]);

        // Drift: a NEW memory starts matching the same criteria after the
        // preview but before the execute.
        save(
            &app,
            serde_json::json!({ "content": "archived after preview", "namespace": "archived:global" }),
        )
        .await;

        // Execute pinned to the previewed ids.
        let resp = app
            .client
            .post(format!("{}/api/forget", app.base))
            .json(&serde_json::json!({
                "namespace_prefix": "archived:",
                "ids": matched,
                "dry_run": false,
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["data"]["purged"], serde_json::json!([first_id]));

        // The drifted-in memory must have survived; the pinned one is gone.
        let resp = app
            .client
            .get(format!("{}/api/memories", app.base))
            .send()
            .await
            .unwrap();
        let body: serde_json::Value = resp.json().await.unwrap();
        let contents: Vec<&str> = body["data"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["content"].as_str().unwrap())
            .collect();
        assert!(contents.contains(&"archived after preview"));
        assert!(!contents.contains(&"archived before preview"));
    }

    /// Regression: executing forget against a Must-protected memory must
    /// report it as `excluded`, not just silently return an empty
    /// `purged` with no explanation.
    #[tokio::test]
    async fn test_forget_execute_reports_excluded_must_protected() {
        let app = spawn_app(false).await;
        let (_status, saved) = save(
            &app,
            serde_json::json!({ "content": "must rule", "priority": "MUST" }),
        )
        .await;
        let id = saved["data"]["id"].as_str().unwrap().to_string();

        let resp = app
            .client
            .post(format!("{}/api/forget", app.base))
            .json(&serde_json::json!({ "id": id, "dry_run": false }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["data"]["purged"], serde_json::json!([]));
        assert_eq!(
            body["data"]["excluded"],
            serde_json::json!([[id, "must-protected"]])
        );
    }

    /// A typo'd `type` must fail closed with a 400, not degrade into a
    /// no-filter criteria that purges every type in the namespace (H2).
    #[tokio::test]
    async fn test_forget_invalid_type_returns_400_and_purges_nothing() {
        let app = spawn_app(false).await;
        let (_status, saved) = save(
            &app,
            serde_json::json!({
                "content": "fact to protect",
                "type": "fact",
                "priority": "REFERENCE",
            }),
        )
        .await;
        let id = saved["data"]["id"].as_str().unwrap().to_string();
        let (_status, _saved_pref) = save(
            &app,
            serde_json::json!({
                "content": "preference to protect",
                "type": "preference",
                "priority": "REFERENCE",
            }),
        )
        .await;

        let resp = app
            .client
            .post(format!("{}/api/forget", app.base))
            .json(&serde_json::json!({ "type": "skils", "dry_run": false }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 400);
        let body: serde_json::Value = resp.json().await.unwrap();
        assert!(
            body["error"]
                .as_str()
                .unwrap_or_default()
                .contains("invalid type"),
            "error: {}",
            body
        );

        // Nothing was purged — both memories still exist.
        let resp = app
            .client
            .get(format!("{}/api/memories", app.base))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        let list: serde_json::Value = resp.json().await.unwrap();
        let ids: Vec<String> = list["data"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["id"].as_str().unwrap_or_default().to_string())
            .collect();
        assert!(ids.contains(&id), "fact must survive: {ids:?}");
        assert_eq!(ids.len(), 2, "{ids:?}");
    }

    /// `archived_before_days` mirrors the auto-forget sweep's own criterion
    /// (`Memory.archived_at`), letting the dashboard preview/run that sweep
    /// on demand — distinct from `before_days` (`updated_at`).
    #[tokio::test]
    async fn test_forget_archived_before_days_matches_only_old_archives() {
        let store = Arc::new(SqliteStore::in_memory().unwrap());

        let mut old_archived = Memory::new(
            MemoryType::Fact,
            "ancient archived fact".to_string(),
            Priority::Reference,
            SourceAgent {
                id: "tester".to_string(),
                agent_type: "general".to_string(),
                session_id: None,
            },
        );
        old_archived.namespace = "archived:global".to_string();
        old_archived.archived_at = Some(chrono::Utc::now() - chrono::Duration::days(200));
        let old_id = old_archived.id.clone();
        store.save(old_archived).await.unwrap();

        let mut recent_archived = Memory::new(
            MemoryType::Fact,
            "recently archived fact".to_string(),
            Priority::Reference,
            SourceAgent {
                id: "tester".to_string(),
                agent_type: "general".to_string(),
                session_id: None,
            },
        );
        recent_archived.namespace = "archived:global".to_string();
        recent_archived.archived_at = Some(chrono::Utc::now() - chrono::Duration::days(5));
        store.save(recent_archived).await.unwrap();

        let router = Arc::new(MemoryRouter::new(store.clone()));
        let app = build_rest_router(
            store.clone(),
            Some(store.clone()),
            router,
            None,
            metrics(),
            memvault_core::embedding::LazyEmbedder::fixed(None),
            memvault_core::llm_extractor::LazyLlmExtractor::fixed(None),
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
        );
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let test_app = TestApp {
            base: format!("http://127.0.0.1:{}", addr.port()),
            client: reqwest::Client::new(),
        };

        let resp = test_app
            .client
            .post(format!("{}/api/forget", test_app.base))
            .json(&serde_json::json!({
                "namespace_prefix": "archived:",
                "archived_before_days": 90,
                "dry_run": false,
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["data"]["purged"], serde_json::json!([old_id]));
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn test_forget_config_endpoint_reports_defaults() {
        let _guard = FORGET_ENV_LOCK.lock().unwrap();
        let app = spawn_app(false).await;
        let resp = app
            .client
            .get(format!("{}/api/forget/config", app.base))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        let body: serde_json::Value = resp.json().await.unwrap();
        // Defaults when no MEMVAULT_FORGET_* env vars are set.
        assert_eq!(
            body["data"]["auto_forget_enabled"],
            serde_json::json!(false)
        );
        assert_eq!(
            body["data"]["archived_retention_days"],
            serde_json::json!(90)
        );
        assert_eq!(body["data"]["must_exempt"], serde_json::json!(true));
    }

    #[tokio::test]
    async fn test_forgotten_log_endpoint_returns_entries() {
        let app = spawn_app(false).await;
        let (_status, saved) = save(&app, save_body("to be logged")).await;
        let id = saved["data"]["id"].as_str().unwrap().to_string();

        app.client
            .post(format!("{}/api/forget", app.base))
            .json(&serde_json::json!({ "id": id, "dry_run": false, "reason": "test erasure" }))
            .send()
            .await
            .unwrap();

        let resp = app
            .client
            .get(format!("{}/api/forgotten-log", app.base))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        let body: serde_json::Value = resp.json().await.unwrap();
        let entries = body["data"].as_array().unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0]["memory_id"], serde_json::json!(id));
        assert_eq!(entries[0]["reason"], serde_json::json!("test erasure"));
        assert!(!entries[0]["content_hash"].as_str().unwrap().is_empty());
    }

    /// NotFound on update/delete now surfaces as 404 (was 500).
    #[tokio::test]
    async fn test_update_missing_returns_404() {
        let app = spawn_app(false).await;
        let resp = app
            .client
            .put(format!("{}/api/memories/mem_nope", app.base))
            .json(&serde_json::json!({ "content": "x" }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), reqwest::StatusCode::NOT_FOUND);
    }

    /// /api/stats aggregates MUST/REFERENCE counts and layer distribution.
    #[tokio::test]
    async fn test_stats_endpoint_counts() {
        let app = spawn_app(false).await;
        save(
            &app,
            serde_json::json!({ "content": "must rule", "priority": "MUST" }),
        )
        .await;
        save(
            &app,
            serde_json::json!({ "content": "ref fact", "priority": "REFERENCE" }),
        )
        .await;

        let resp = app
            .client
            .get(format!("{}/api/stats", app.base))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        let body: serde_json::Value = resp.json().await.unwrap();
        let d = &body["data"];
        assert_eq!(d["total"], 2);
        assert_eq!(d["must_count"], 1);
        assert_eq!(d["reference_count"], 1);
        assert_eq!(d["skills"], 0);
        // MUST maps to L3, REFERENCE maps to L2 via Memory::new
        assert!(d["layers"]["l2"].as_u64().unwrap() >= 1);
        assert!(d["layers"]["l3"].as_u64().unwrap() >= 1);
        assert!(
            d["namespaces"]
                .as_array()
                .unwrap()
                .contains(&"global".into())
        );
    }

    /// User-created memories can skip the review queue via human_reviewed=true.
    #[tokio::test]
    async fn test_save_human_reviewed_override_skips_inbox() {
        let app = spawn_app(false).await;
        let (status, body) = save(
            &app,
            serde_json::json!({
                "content": "hand-entered",
                "human_reviewed": true,
                "ai_generated": false,
            }),
        )
        .await;
        assert_eq!(status, 200);
        let id = body["data"]["id"].as_str().unwrap();

        let resp = app
            .client
            .get(format!("{}/api/memories", app.base))
            .send()
            .await
            .unwrap();
        let json: serde_json::Value = resp.json().await.unwrap();
        let mem = json["data"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["id"] == id)
            .unwrap();
        assert_eq!(mem["human_reviewed"], true);
        assert_eq!(mem["ai_generated"], false);
    }

    /// GET /api/memories honors the offset parameter for pagination.
    #[tokio::test]
    async fn test_list_memories_respects_offset() {
        let app = spawn_app(false).await;
        for i in 0..5 {
            // force_insert: identical after tokenize; offset test needs rows.
            save(
                &app,
                serde_json::json!({ "content": format!("mem {}", i), "force_insert": true }),
            )
            .await;
        }

        let first = app
            .client
            .get(format!("{}/api/memories?limit=3", app.base))
            .send()
            .await
            .unwrap();
        let first_json: serde_json::Value = first.json().await.unwrap();
        let page0 = first_json["data"].as_array().unwrap().clone();
        assert_eq!(page0.len(), 3);

        let second = app
            .client
            .get(format!("{}/api/memories?limit=3&offset=3", app.base))
            .send()
            .await
            .unwrap();
        let second_json: serde_json::Value = second.json().await.unwrap();
        let page1 = second_json["data"].as_array().unwrap().clone();
        assert_eq!(page1.len(), 2);

        let id0: std::collections::HashSet<&str> =
            page0.iter().map(|m| m["id"].as_str().unwrap()).collect();
        for m in &page1 {
            assert!(!id0.contains(m["id"].as_str().unwrap()), "pages overlap");
        }
    }

    /// /api/stats requires the registered admin API key when one is configured.
    #[tokio::test]
    async fn test_stats_requires_admin_key_when_registered() {
        let app = spawn_app_with_admin_key("s3cr3t").await;

        let unauth = app
            .client
            .get(format!("{}/api/stats", app.base))
            .send()
            .await
            .unwrap();
        assert_eq!(unauth.status(), reqwest::StatusCode::UNAUTHORIZED);
        let unauth_body: serde_json::Value = unauth.json().await.unwrap();
        assert_eq!(unauth_body["ok"], false);

        let auth = app
            .client
            .get(format!("{}/api/stats", app.base))
            .header("X-MemVault-Api-Key", "s3cr3t")
            .send()
            .await
            .unwrap();
        assert_eq!(auth.status(), 200);
        let auth_body: serde_json::Value = auth.json().await.unwrap();
        assert_eq!(auth_body["ok"], true);
    }

    /// A built SPA (dist/) is served at / with fallback to index.html while
    /// /api/* routes keep taking precedence.
    #[tokio::test]
    async fn test_web_assets_served_with_api_routes_alive() {
        // temp dir with an index.html behaving like a Vite build
        let dir =
            std::env::temp_dir().join(format!("memvault_mcp_web_{}", Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("index.html"), "<div id=root>memvault</div>").unwrap();

        let store = Arc::new(SqliteStore::in_memory().unwrap());
        let router = Arc::new(MemoryRouter::new(store.clone()));
        let sqlite_store = Some(store.clone());
        let app = build_rest_router(
            store,
            sqlite_store,
            router,
            None,
            metrics(),
            memvault_core::embedding::LazyEmbedder::fixed(None),
            memvault_core::llm_extractor::LazyLlmExtractor::fixed(None),
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
        );
        let app = attach_web_assets(app, dir.clone());
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let client = reqwest::Client::new();
        let base = format!("http://127.0.0.1:{}", addr.port());

        // / returns index

        let root = client.get(&base).send().await.unwrap();
        assert_eq!(root.status(), 200);
        assert!(root.text().await.unwrap().contains("memvault"));

        // SPA fallback: unknown routes return index.html

        let deep = client
            .get(format!("{}/memories/xyz", base))
            .send()
            .await
            .unwrap();
        assert_eq!(deep.status(), 200);
        assert!(deep.text().await.unwrap().contains("memvault"));

        // API routes still take precedence

        let api = client
            .get(format!("{}/api/stats", base))
            .send()
            .await
            .unwrap();
        let api_json: serde_json::Value = api.json().await.unwrap();
        assert_eq!(api_json["ok"], true);

        // Unknown /api/* must NOT take the SPA fallback: JSON clients get a
        // machine-readable 404, not an HTML 200.
        let miss = client
            .get(format!("{}/api/definitely-missing", base))
            .send()
            .await
            .unwrap();
        assert_eq!(miss.status(), reqwest::StatusCode::NOT_FOUND);
        let miss_json: serde_json::Value = miss.json().await.unwrap();
        assert_eq!(miss_json["ok"], false);
        assert_eq!(miss_json["error"]["code"], 404);

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Unknown `/api/*` must fail closed with a JSON 404 on the embedded
    /// (no `--serve-web`) mode too — never serve `index.html`.
    #[tokio::test]
    async fn test_embedded_web_api_unknown_route_is_json_404() {
        let store = Arc::new(SqliteStore::in_memory().unwrap());
        let router = Arc::new(MemoryRouter::new(store.clone()));
        let sqlite_store = Some(store.clone());
        let app = build_rest_router(
            store,
            sqlite_store,
            router,
            None,
            metrics(),
            memvault_core::embedding::LazyEmbedder::fixed(None),
            memvault_core::llm_extractor::LazyLlmExtractor::fixed(None),
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
        );
        let app = attach_embedded_web_assets(app);
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let client = reqwest::Client::new();
        let base = format!("http://127.0.0.1:{}", addr.port());

        // Client SPA routes still serve index.html.
        let spa = client
            .get(format!("{}/review-inbox", base))
            .send()
            .await
            .unwrap();
        assert_eq!(spa.status(), 200);
        assert!(spa.text().await.unwrap().contains("memvault"));

        // …while an unknown API route is a JSON 404.
        let miss = client
            .get(format!("{}/api/definitely-missing", base))
            .send()
            .await
            .unwrap();
        assert_eq!(miss.status(), reqwest::StatusCode::NOT_FOUND);
        let miss_json: serde_json::Value = miss.json().await.unwrap();
        assert_eq!(miss_json["ok"], false);
        assert_eq!(miss_json["error"]["code"], 404);
    }

    /// Full system lifecycle over real HTTP: save → failed outcome (rule
    /// lesson) → episode listing → supersede a stale fact → search excludes
    /// the superseded memory → decay cycle → stats stay consistent.
    #[tokio::test]
    async fn test_e2e_full_memory_lifecycle() {
        let app = spawn_app(false).await;

        // 1. Save a fact that will later be superseded.
        let (_status, saved) = save(
            &app,
            serde_json::json!({
                "content": "the checkout service uses PostgreSQL 15",
                "priority": "REFERENCE",
                "namespace": "global",
            }),
        )
        .await;
        assert_eq!(saved["ok"], true);
        let old_id = saved["data"]["id"].as_str().unwrap().to_string();

        // 2. Record a failed outcome → rule-based lesson is distilled.
        let resp = app
            .client
            .post(format!("{}/api/outcome", app.base))
            .json(&serde_json::json!({
                "task": "deploy the checkout service",
                "status": "failure",
                "cause": "DB migration ran out of disk space",
                "task_type": "deploy",
                "agent_id": "tester",
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["ok"], true);
        assert_eq!(body["data"]["lesson"]["source"], "rule");
        let lesson_id = body["data"]["lesson"]["memory_id"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(
            !lesson_id.is_empty(),
            "a failure with cause must yield a lesson"
        );

        // 3. The episode (with lesson) is queryable.
        let resp = app
            .client
            .get(format!("{}/api/episodes?task_type=deploy", app.base))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["data"]["count"], 1);
        assert_eq!(
            body["data"]["episodes"][0]["task"],
            "deploy the checkout service"
        );
        assert!(body["data"]["episodes"][0]["lesson"].is_string());

        // 4. Supersede the stale fact with a corrected one.
        // force_insert: "PostgreSQL 16" vs "PostgreSQL 15" is a corrected
        // FACT, not a residual — supersede is the right flow for it, so the
        // new row must not be absorbed by delta-write.
        let (_status, saved) = save(
            &app,
            serde_json::json!({ "content": "the checkout service uses PostgreSQL 16", "force_insert": true }),
        )
        .await;
        let new_id = saved["data"]["id"].as_str().unwrap().to_string();
        let resp = app
            .client
            .post(format!("{}/api/memories/{}/supersede", app.base, old_id))
            .json(&serde_json::json!({ "replacement_id": new_id }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);

        // 5. Search surfaces the replacement, never the superseded fact.
        let resp = app
            .client
            .post(format!("{}/api/search", app.base))
            .json(&serde_json::json!({ "query": "checkout service", "top_k": 10 }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        let body: serde_json::Value = resp.json().await.unwrap();
        let results = body["data"].as_array().unwrap();
        assert!(
            !results.iter().any(|r| r["memory"]["id"] == old_id),
            "superseded memory must be excluded from search: {}",
            body
        );
        assert!(
            results.iter().any(|r| r["memory"]["id"] == new_id),
            "replacement memory must be searchable"
        );

        // 6. Decay cycle runs over the store.
        let resp = app
            .client
            .post(format!("{}/api/decay", app.base))
            .send()
            .await
            .unwrap();
        assert!(resp.status().is_success());

        // 7. Stats remain consistent after the full flow.
        let resp = app
            .client
            .get(format!("{}/api/stats", app.base))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        let body: serde_json::Value = resp.json().await.unwrap();
        let total = body["data"]["total"].as_u64().unwrap();
        assert!(
            total >= 3,
            "expected fact+episode+lesson(+replacement), got {total}"
        );
    }
}
