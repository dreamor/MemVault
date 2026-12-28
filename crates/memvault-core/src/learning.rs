//! Opt-in, project-scoped selection of one reviewed action for a task.
mod assessment;
pub(crate) use assessment::{Cohort, ExecutionMetrics, Interruptions};
pub use assessment::{DifficultyComparison, RevisionAssessment, assess_revisions};
mod evolution;
pub use evolution::{Suggestion, analyze_actions, propose_revision};
mod hook;
pub use hook::capture_tool_event;

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::compliance::ComplianceStore;
use crate::error::{MemVaultError, Result};
use crate::models::{InjectChannel, Memory, NEEDS_REVISION_TAG};
use crate::router::MemoryRouter;

/// Extract only a complete, explicit correction. Preserve the original sentence
/// for review; never turn a guessed condition into an unconditional instruction.
pub fn propose_action(
    project: &str,
    sentence: &str,
    source: crate::models::SourceAgent,
) -> Option<Memory> {
    use crate::models::{MemoryType, Priority};
    use regex::Regex;
    use std::sync::LazyLock;
    static PATTERNS: LazyLock<[Regex; 2]> = LazyLock::new(|| {
        [
        Regex::new(r"^When running ([a-z0-9_]+) in ([a-z0-9_]+) with ([a-z0-9_]+)(?: unless ([a-z0-9_]+))?, always ([^.,;!?。；，！？]+)\.?$").expect("English action grammar"),
        Regex::new(r"^在([a-z0-9_]+)环境运行([a-z0-9_]+)时，如果([a-z0-9_]+)(?:且不是([a-z0-9_]+))?，始终([^.,;!?。；，！？]+)。?$").expect("Chinese action grammar"),
    ]
    });
    let text = sentence.trim();
    let namespace = crate::router::project_namespace(Some(project))?;
    if project.trim().is_empty()
        || matches!(namespace.as_str(), "project:" | "project:*")
        || text.len() > 1000
        || text.chars().any(char::is_control)
        || !crate::sensitive::scan(text).is_empty()
    {
        return None;
    }
    // A deictic correction ("here") does not identify a component. Require a
    // separate positive observation from the host; project equality alone is insufficient.
    let make_draft = |tag: String| {
        let mut draft = Memory::new(MemoryType::Fact, text.into(), Priority::Reference, source);
        draft.namespace = namespace;
        draft.tags = vec![tag, "review:required".into(), "method:conditional".into()];
        draft.ai_generated = true;
        draft.human_reviewed = false;
        Some(draft)
    };
    if test_correction(text).is_some() {
        return make_draft("learn:local:edit:+changes:+same_context".into());
    }
    let (task, env, captures) = if let Some(c) = PATTERNS[0].captures(text) {
        (1, 2, c)
    } else {
        (2, 1, PATTERNS[1].captures(text)?)
    };
    let action = captures[5].trim().to_lowercase();
    if action.is_empty()
        || action
            .split_whitespace()
            .any(|s| matches!(s, "if" | "unless" | "except" | "when" | "until"))
        || [
            "only for ",
            "only in ",
            "only on ",
            "only with ",
            "only after ",
            "only before ",
        ]
        .iter()
        .any(|phrase| action.contains(phrase))
        || ["如果", "除非", "除了", "仅当", "但是"]
            .iter()
            .any(|word| action.contains(word))
    {
        return None;
    }
    let mut tag = format!(
        "learn:{}:{}:+{}",
        &captures[env], &captures[task], &captures[3]
    );
    if let Some(exception) = captures.get(4) {
        if exception.as_str() == &captures[3] {
            return None;
        }
        tag.push_str(":-");
        tag.push_str(exception.as_str());
    }
    make_draft(tag)
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskState {
    pub task_id: Option<String>,
    /// Optional host rating made before execution, never a trigger or ranking input.
    pub difficulty: Option<String>,
    pub project: String,
    pub environment: String,
    pub task: String,
    pub facts: BTreeMap<String, Option<bool>>,
}

// A single tag survives the CLI's comma-delimited --tags round trip.
// learn:<environment>:<task>:+required:-exception
pub(crate) fn conditions(memory: &Memory) -> impl Iterator<Item = &str> {
    memory.tags.iter().filter_map(|t| t.strip_prefix("learn:"))
}

#[derive(Debug, Serialize)]
pub struct ActionScope {
    pub namespace: String,
    pub environment: String,
    pub task: String,
    pub required: Vec<String>,
    pub exceptions: Vec<String>,
}

impl TaskState {
    pub fn allows(&self, memory: &Memory) -> bool {
        self.matched_scope(memory).is_some()
    }

    fn matched_scope(&self, memory: &Memory) -> Option<ActionScope> {
        if !memory.human_reviewed
            || memory.superseded_by.is_some()
            || memory.archived_at.is_some()
            || memory.proposes_supersede_of.is_some()
            || memory.is_expired_at(chrono::Utc::now())
            || memory.tags.iter().any(|t| t == NEEDS_REVISION_TAG)
            || memory.injection_rule_text().trim().is_empty()
            || [&self.project, &self.environment, &self.task]
                .iter()
                .any(|s| s.trim().is_empty())
            || crate::router::project_namespace(Some(&self.project)).as_deref()
                != Some(&memory.namespace)
            || matches!(memory.namespace.as_str(), "project:" | "project:*")
        {
            return None;
        }
        let scope = parse_scope(memory)?;
        (scope.environment == self.environment
            && scope.task == self.task
            && scope
                .required
                .iter()
                .all(|k| self.facts.get(k) == Some(&Some(true)))
            && scope
                .exceptions
                .iter()
                .all(|k| self.facts.get(k) == Some(&Some(false))))
        .then_some(scope)
    }
}

fn parse_scope(memory: &Memory) -> Option<ActionScope> {
    let mut rules = conditions(memory);
    let (Some(raw), None) = (rules.next(), rules.next()) else {
        return None;
    };
    let mut fields = raw.split(':');
    let environment = fields.next()?.to_owned();
    let task = fields.next()?.to_owned();
    if environment.trim().is_empty()
        || task.trim().is_empty()
        || !memory.namespace.starts_with("project:")
        || matches!(memory.namespace.as_str(), "project:" | "project:*")
    {
        return None;
    }
    let mut required = Vec::new();
    let mut exceptions = Vec::new();
    for field in fields {
        let (name, keys) = if let Some(key) = field.strip_prefix('+') {
            (key, &mut required)
        } else {
            (field.strip_prefix('-')?, &mut exceptions)
        };
        if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            return None;
        }
        keys.push(name.to_owned());
    }
    (!required.is_empty() && !required.iter().any(|k| exceptions.contains(k))).then(|| {
        ActionScope {
            namespace: memory.namespace.clone(),
            environment,
            task,
            required,
            exceptions,
        }
    })
}

fn test_suite(text: &str) -> Option<&'static str> {
    use regex::Regex;
    use std::sync::LazyLock;
    static CORRECTION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
        r"^(?:(?:又犯这个错误了[，。])?(?:以后|下次)(?:改完这里|修改这里后|改完这块)(?:，)?(?:记得|别忘了|一定要)(?:跑|运行)(集成|单元)测试[。！]?",
        r"|(?i:(?:next time|from now on),? (?:after (?:editing|changing) this|when you change this),? (?:remember to |don't forget to )?run (?:the )?(integration|unit) tests[.!]?))$"
    )).expect("bounded test correction")
    });
    let c = CORRECTION.captures(text)?;
    let suite = c.get(1).or_else(|| c.get(2))?.as_str();
    Some(
        if suite == "集成" || suite.eq_ignore_ascii_case("integration") {
            "integration"
        } else {
            "unit"
        },
    )
}

fn test_correction(text: &str) -> Option<&'static str> {
    Some(match test_suite(text)? {
        "integration" => {
            "Run the project's integration tests for the confirmed changed component. Verify the suite ran, no tests failed and the process exited successfully."
        }
        _ => {
            "Run the project's unit tests for the confirmed changed component. Verify the suite ran, no tests failed and the process exited successfully."
        }
    })
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecutionReport {
    pub task_success: Option<bool>,
    pub duration_ms: Option<u32>,
    pub kind: String,
    pub exit_code: Option<i32>,
    pub passed: Option<u32>,
    pub failed: Option<u32>,
}

fn evidence_kind(snapshot: &str) -> Option<&'static str> {
    if let Some(suite) = test_suite(directive(snapshot)) {
        return Some(suite);
    }
    let spec = compile_check(snapshot)?;
    if !spec.expected {
        return None;
    }
    match spec.fact.as_str() {
        "command_succeeded" => Some("command"),
        "tests_passed" => Some("tests"),
        "unit_tests_passed" => Some("unit"),
        "integration_tests_passed" => Some("integration"),
        _ => None,
    }
}

#[derive(Debug, Serialize)]
pub struct EvidenceResult {
    pub check: &'static str,
    pub recorded: bool,
    pub next_step: &'static str,
}

/// Host observations verify execution, not the causal value of an action.
pub async fn record_evidence(
    log: &ComplianceStore,
    agent: &str,
    event: &str,
    report: ExecutionReport,
) -> Result<EvidenceResult> {
    record_bound_evidence(log, agent, event, report, None, None).await
}

async fn record_bound_evidence(
    log: &ComplianceStore,
    agent: &str,
    event: &str,
    report: ExecutionReport,
    binding: Option<&str>,
    failure: Option<&str>,
) -> Result<EvidenceResult> {
    let (snapshot, existing) = log.pending_action_snapshot(agent, event).await?;
    if existing.is_some() || evidence_kind(&snapshot) != Some(report.kind.as_str()) {
        return Err(MemVaultError::InvalidInput(
            "unexpected or duplicate action evidence".into(),
        ));
    }
    let outcome = match (
        report.kind.as_str(),
        report.exit_code,
        report.passed,
        report.failed,
    ) {
        ("command", exit, None, None) => exit.map(|code| code == 0),
        ("command", ..) => {
            return Err(MemVaultError::InvalidInput(
                "command evidence cannot include test counts".into(),
            ));
        }
        (_, Some(code), Some(passed), Some(failed)) if passed > 0 || failed > 0 => {
            Some(code == 0 && failed == 0)
        }
        _ => None,
    };
    let Some(passed) = outcome else {
        return Ok(EvidenceResult {
            check: "unknown",
            recorded: false,
            next_step: "collect_evidence",
        });
    };
    let check = if passed { "passed" } else { "failed" };
    log.save_action_result(
        agent,
        event,
        check,
        binding,
        failure,
        (report.duration_ms, report.task_success),
    )
    .await?;
    Ok(EvidenceResult {
        check,
        recorded: true,
        next_step: if passed {
            "await_feedback"
        } else {
            "correct_then_recheck"
        },
    })
}

#[derive(Debug, Serialize)]
pub struct EvidenceWindow {
    pub deliveries: i64,
    pub verified: i64,
    pub failed: i64,
    pub coverage: Option<f64>,
    pub pass_rate: Option<f64>,
}

impl EvidenceWindow {
    pub(crate) fn new(deliveries: i64, verified: i64, failed: i64) -> Self {
        Self {
            deliveries,
            verified,
            failed,
            coverage: (deliveries > 0).then_some(verified as f64 / deliveries as f64),
            pass_rate: (verified > 0).then(|| (verified - failed) as f64 / verified as f64),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct ActionStats {
    pub repeated_failure: bool,
    pub evidence_30d: EvidenceWindow,
    pub evidence_7d: EvidenceWindow,
    pub evidence_previous_7d: EvidenceWindow,
    pub reports: i64,
    pub useful: i64,
    pub harmful: i64,
    pub passed: i64,
    pub failed: i64,
    pub unknown: i64,
}

impl ActionStats {
    pub(crate) fn review_signals(&self) -> Vec<&'static str> {
        let mut signals = Vec::new();
        if self.repeated_failure {
            signals.push("review_repeated_test_failure");
        }
        let current = &self.evidence_7d;
        let previous = &self.evidence_previous_7d;
        // Compare integer counts to avoid rounding at the 25 percentage point boundary.
        if current.verified >= 4
            && previous.verified >= 4
            && current.failed >= 2
            && 4 * (i128::from(current.failed) * i128::from(previous.verified)
                - i128::from(previous.failed) * i128::from(current.verified))
                >= i128::from(current.verified) * i128::from(previous.verified)
        {
            signals.push("review_pass_rate_drop");
        }
        signals
    }
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct ResultCheck {
    pub fact: String,
    pub expected: bool,
}

const SCOPE_GUARD: &str =
    "Confirm the exact affected component with the user first. If scope is uncertain, abstain.";
const VALIDATION_GUARD: &str = "Reproduce the failure in isolation and verify the proposed change against the regression test before applying it. Stop if verification fails.";

// Only our own reviewed safeguards may precede the complete directive.
fn directive(mut text: &str) -> &str {
    while let Some((prefix, rest)) = text.split_once('\n') {
        if !matches!(prefix, SCOPE_GUARD | VALIDATION_GUARD) {
            break;
        }
        text = rest;
    }
    text
}

pub(crate) fn compile_check(text: &str) -> Option<ResultCheck> {
    use regex::Regex;
    use std::sync::LazyLock;
    static CHECK: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
        r"^(?:When running [a-z0-9_]+ in [a-z0-9_]+ with [a-z0-9_]+(?: unless [a-z0-9_]+)?, always verify result ([a-z][a-z0-9_]*) is (true|false)\.?",
        r"|在[a-z0-9_]+环境运行[a-z0-9_]+时，如果[a-z0-9_]+(?:且不是[a-z0-9_]+)?，始终验证结果([a-z][a-z0-9_]*)为(真|假)。?)$"
    )).expect("explicit result verification grammar")
    });
    let caps = CHECK.captures(directive(text))?;
    Some(ResultCheck {
        fact: caps.get(1).or_else(|| caps.get(3))?.as_str().to_owned(),
        expected: matches!(caps.get(2).or_else(|| caps.get(4))?.as_str(), "true" | "真"),
    })
}

#[derive(Debug, Serialize)]
pub struct LearnedAction {
    pub review_signals: Vec<&'static str>,
    pub evidence_kind: Option<&'static str>,
    pub result_check: Option<ResultCheck>,
    pub stats: ActionStats,
    pub scope: ActionScope,
    pub downranked: bool,
    pub memory_id: String,
    pub rule: String,
    pub event_id: String,
    pub verification: String,
}

#[derive(Debug, Serialize)]
pub struct FeedbackResult {
    pub next_step: &'static str,
    pub proposal_id: Option<String>,
    pub check: Option<String>,
}

pub struct Verification<'a> {
    pub check: Option<&'a str>,
    pub observed: Option<&'a BTreeMap<String, Option<bool>>>,
}

/// A failed test alone is not a causal verdict. Only explicit, corroborated
/// failure categories produce a guardrail proposal, never an invented fix.
pub async fn feedback(
    store: &dyn crate::storage::MemoryStore,
    log: &ComplianceStore,
    agent: &str,
    event: &str,
    verdict: crate::compliance::EffectivenessVerdict,
    check: Option<&str>,
    cause: Option<&str>,
) -> Result<FeedbackResult> {
    verify_feedback(
        store,
        log,
        agent,
        event,
        verdict,
        Verification {
            check,
            observed: None,
        },
        cause,
    )
    .await
}

pub async fn verify_feedback(
    store: &dyn crate::storage::MemoryStore,
    log: &ComplianceStore,
    agent: &str,
    event: &str,
    verdict: crate::compliance::EffectivenessVerdict,
    verification: Verification<'_>,
    cause: Option<&str>,
) -> Result<FeedbackResult> {
    use crate::compliance::EffectivenessVerdict::{Harmful, Useful};
    let (snapshot, evidence) = log.pending_action_snapshot(agent, event).await?;
    let check = if let Some(recorded) = evidence.as_deref() {
        if verification.observed.is_some() || verification.check.is_some() {
            return Err(MemVaultError::InvalidInput(
                "cannot override recorded action evidence".into(),
            ));
        }
        Some(recorded)
    } else {
        match (compile_check(&snapshot), verification.observed, verification.check) {
        (None, None, check) => check,
        (Some(spec), Some(flags), None) => Some(match flags.get(&spec.fact).copied().flatten() {
            Some(actual) if actual == spec.expected => "passed",
            Some(_) => "failed",
            None => "unknown",
        }),
        _ => return Err(MemVaultError::InvalidInput(
            "result_check requires observed flags instead of check; prose accepts only manual checks".into(),
        )),
    }
    };
    if !matches!(check, None | Some("passed" | "failed" | "unknown"))
        || (verdict == Useful && matches!(check, Some("failed" | "unknown")))
        || (cause.is_some() && (verdict != Harmful || check != Some("failed")))
    {
        return Err(MemVaultError::InvalidInput(
            "invalid check/verdict; a cause requires harmful and a failed check".into(),
        ));
    }
    let safeguard = match cause {
        Some("wrong_scope") => SCOPE_GUARD,
        Some("failed_validation") => VALIDATION_GUARD,
        None => "",
        _ => {
            return Err(MemVaultError::InvalidInput(
                "expected wrong_scope or failed_validation".into(),
            ));
        }
    };
    let repeated = log
        .record_action_feedback(agent, event, verdict, check, cause)
        .await?;
    let mut result = FeedbackResult {
        check: check.map(str::to_owned),
        next_step: match (verdict, check) {
            (Harmful, _) => "stop_and_review",
            (_, Some("failed")) => "correct_then_recheck",
            (_, Some("unknown")) => "collect_evidence",
            _ => "recorded",
        },
        proposal_id: None,
    };
    if let Some((id, snapshot)) = repeated {
        // The verdict has already committed. Never ask the caller to replay it
        // if the target was edited, deleted, or the proposal store is unavailable.
        match propose_safeguard(store, &id, &snapshot, agent, safeguard).await {
            Ok(proposal) => result.proposal_id = proposal,
            Err(_) => result.next_step = "recorded_revision_unavailable",
        }
    }
    Ok(result)
}

async fn propose_safeguard(
    store: &dyn crate::storage::MemoryStore,
    id: &str,
    snapshot: &str,
    agent: &str,
    safeguard: &str,
) -> Result<Option<String>> {
    use crate::proposal::{EditField, propose_text_edit};
    let target = store.get(id).await?;
    if !target.human_reviewed
        || target.injection_rule_text() != snapshot
        || target.archived_at.is_some()
        || target.superseded_by.is_some()
        || target.is_expired_at(chrono::Utc::now())
        || conditions(&target).count() != 1
        || snapshot.contains(safeguard)
    {
        return Ok(None);
    }
    let mut offset = 0;
    loop {
        let pending = store
            .list_pending(Some(&target.namespace), 100, offset)
            .await?;
        if pending
            .iter()
            .any(|m| m.proposes_supersede_of.as_deref() == Some(id))
        {
            return Ok(None);
        }
        if pending.len() < 100 {
            break;
        }
        offset += pending.len();
    }
    let field = if target.instruction.is_some() {
        EditField::Instruction
    } else {
        EditField::Content
    };
    let proposal = propose_text_edit(
        store,
        id,
        snapshot,
        &format!("{safeguard}\n{snapshot}"),
        field,
        crate::models::SourceAgent {
            id: agent.into(),
            agent_type: "action-feedback".into(),
            session_id: None,
        },
    )
    .await?;
    Ok(Some(proposal.proposal_id))
}

/// Use preview so rejected candidates do not gain access credit. Only an explicit
/// verdict for the same rule snapshot can affect the next selection.
pub async fn select_action(
    router: &MemoryRouter,
    log: &ComplianceStore,
    agent: &str,
    state: &TaskState,
) -> Result<Option<LearnedAction>> {
    if agent.trim().is_empty() || !router.channel_allows(agent, InjectChannel::Mcp) {
        return Err(MemVaultError::InvalidInput(
            "expected an agent on the MCP injection channel".into(),
        ));
    }
    if !matches!(
        state.difficulty.as_deref(),
        None | Some("easy" | "medium" | "hard")
    ) {
        return Err(MemVaultError::InvalidInput(
            "difficulty must be easy, medium or hard".into(),
        ));
    }
    let task_key = state
        .task_id
        .as_deref()
        .map(|s| {
            use sha2::{Digest, Sha256};
            let id = uuid::Uuid::parse_str(s)
                .map_err(|_| MemVaultError::InvalidInput("task_id must be a UUID".into()))?;
            Ok::<_, MemVaultError>(hex::encode(Sha256::digest(id.as_bytes())))
        })
        .transpose()?;
    let hits = router.action_preview(agent, state).await?;
    use crate::models::InjectSkipReason;
    let incomplete = !hits.degraded.is_empty()
        || hits.skipped.iter().any(|s| {
            matches!(
                s.reason,
                InjectSkipReason::TokenBudgetExceeded
                    | InjectSkipReason::MaxMemoriesExceeded
                    | InjectSkipReason::LessonQuotaExceeded
                    | InjectSkipReason::SkillQuotaExceeded
            )
        });
    let mut requirements = BTreeMap::new();
    let mut best = None;
    let mut best_score = i64::MIN;
    for hit in hits.results {
        let memory = hit.memory;
        if hits.degraded.iter().any(|d| d.id == memory.id) {
            continue;
        }
        let stats = log
            .action_counts(&memory.id, memory.injection_rule_text())
            .await?;
        if stats.harmful >= 2 || log.action_paused(&memory.id).await? {
            continue;
        }
        let result_check = compile_check(memory.injection_rule_text());
        if let Some(spec) = &result_check {
            // A text-only edit must not silently change the rule's trigger.
            let parsed = propose_action(
                &state.project,
                directive(memory.injection_rule_text()),
                memory.source_agent.clone(),
            );
            if !parsed.is_some_and(|draft| conditions(&draft).eq(conditions(&memory))) {
                return Err(MemVaultError::InvalidInput(
                    "result check scope changed; stop and review".into(),
                ));
            }
            if incomplete {
                return Err(MemVaultError::InvalidInput(
                    "incomplete action preview; review before proceeding".into(),
                ));
            }
            if requirements
                .insert(spec.fact.clone(), spec.expected)
                .is_some_and(|old| old != spec.expected)
            {
                return Err(MemVaultError::InvalidInput(format!(
                    "conflicting result requirements for {}; stop and review",
                    spec.fact
                )));
            }
        }
        // Preserve router order on ties; never use ranking to resolve a contradiction.
        let score = stats.useful.min(3) - 4 * stats.harmful;
        if score > best_score {
            best = Some((memory, stats, result_check));
            best_score = score;
        }
    }
    let Some((memory, stats, result_check)) = best else {
        return Ok(None);
    };
    let Some(scope) = state.matched_scope(&memory) else {
        return Ok(None);
    };
    let rule = memory.injection_rule_text().to_owned();
    let session = format!("learn:{}", uuid::Uuid::new_v4());
    let event_id = log
        .record_delivery(
            &session,
            &memory.id,
            &memory.priority,
            agent,
            None,
            (
                Some(&rule),
                state.difficulty.as_deref(),
                task_key.as_deref(),
            ),
        )
        .await?;
    let evidence_kind = evidence_kind(&rule);
    let verification = verification_text(&memory, result_check.as_ref());
    Ok(Some(LearnedAction {
        review_signals: stats.review_signals(),
        evidence_kind,
        result_check,
        stats,
        scope,
        downranked: best_score < 0,
        memory_id: memory.id,
        rule,
        event_id,
        verification,
    }))
}

fn verification_text(memory: &Memory, result_check: Option<&ResultCheck>) -> String {
    let rule = memory.injection_rule_text();
    let verification = memory.skill_meta.as_ref().and_then(|meta| meta.verification.clone())
        .filter(|s| !s.trim().is_empty()).unwrap_or_else(|| {
            test_correction(rule.lines().last().unwrap_or_default()).unwrap_or(
                "Compare the result with the task's acceptance criteria. If evidence is missing, report unknown; do not infer success from execution alone."
            ).to_owned()
        });
    match (evidence_kind(rule), result_check) {
        (Some(kind), _) => format!(
            "{verification} Submit the {kind} execution summary via action_evidence. Do not infer usefulness from success."
        ),
        (None, Some(spec)) => format!(
            "Observe {} independently (expected {}). Report observed flags, not a manual check. {verification}",
            spec.fact, spec.expected
        ),
        (None, None) => verification,
    }
}

#[derive(Debug, Serialize)]
pub struct ActionOverview {
    pub assessment: Option<RevisionAssessment>,
    pub revision_history: Vec<RevisionAssessment>,
    pub baseline_delta_pp: Option<f64>,
    pub suggestions: Vec<Suggestion>,
    pub revision_preview: Option<String>,
    pub id: String,
    pub namespace: String,
    pub status: &'static str,
    pub paused: bool,
    pub rule: String,
    pub scope: Option<ActionScope>,
    pub verification: String,
    pub result_check: Option<ResultCheck>,
    pub evidence_kind: Option<&'static str>,
    pub stats: ActionStats,
    pub review_signals: Vec<&'static str>,
    pub superseded_by: Option<String>,
    pub proposes_supersede_of: Option<String>,
}

/// A management read must never create a delivery or inspect a host session.
pub async fn describe_action(m: &Memory, log: &ComplianceStore) -> Result<ActionOverview> {
    let rule = m.injection_rule_text();
    let stats = log.action_counts(&m.id, rule).await?;
    let paused = log.action_paused(&m.id).await?;
    let scope = parse_scope(m);
    let result_check = compile_check(rule);
    let drift = result_check.is_some()
        && !propose_action(
            m.namespace.trim_start_matches("project:"),
            directive(rule),
            m.source_agent.clone(),
        )
        .is_some_and(|draft| conditions(&draft).eq(conditions(m)));
    let status = if m.superseded_by.is_some() {
        "superseded"
    } else if m.archived_at.is_some() {
        "archived"
    } else if m.is_expired_at(chrono::Utc::now()) {
        "expired"
    } else if scope.is_none() || drift || rule.trim().is_empty() {
        "invalid"
    } else if !m.human_reviewed || m.proposes_supersede_of.is_some() {
        "pending"
    } else if m.tags.iter().any(|t| t == NEEDS_REVISION_TAG) {
        "revision"
    } else if stats.harmful >= 2 {
        "suspended"
    } else if paused {
        "paused"
    } else if stats.harmful > 0 {
        "downranked"
    } else {
        "active"
    };
    Ok(ActionOverview {
        assessment: None,
        revision_history: Vec::new(),
        baseline_delta_pp: None,
        suggestions: Vec::new(),
        revision_preview: None,
        id: m.id.clone(),
        namespace: m.namespace.clone(),
        status,
        paused,
        rule: rule.to_owned(),
        scope,
        verification: verification_text(m, result_check.as_ref()),
        result_check,
        evidence_kind: evidence_kind(rule),
        review_signals: stats.review_signals(),
        stats,
        superseded_by: m.superseded_by.clone(),
        proposes_supersede_of: m.proposes_supersede_of.clone(),
    })
}

pub async fn set_paused(m: &Memory, log: &ComplianceStore, paused: bool) -> Result<()> {
    if !matches!(
        describe_action(m, log).await?.status,
        "active" | "downranked" | "paused"
    ) {
        return Err(MemVaultError::InvalidInput(
            "expected a current, reviewed action".into(),
        ));
    }
    log.set_action_pause(&m.id, paused).await
}
