//! Background consumer for durable SessionEnd compliance jobs.
//!
//! Codex clamps `SessionEnd` commands to three seconds, so the hook must only
//! enqueue. This worker runs in the long-lived REST server, reads the host
//! transcript, and performs the LLM judgment outside that timeout budget.
//! Every failure path degrades to an explicit `unknown` verdict instead of
//! leaving rows pending or inventing compliance.

use std::future::Future;
use std::io::SeekFrom;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use memvault_core::compliance::{
    ComplianceFinalizeJob, ComplianceStatus, ComplianceStore, JobLease, LeaseWrite,
};
use memvault_core::compliance_judge::{self, FinalizeAttempt, FinalizeReport};
use memvault_core::llm_extractor::LazyLlmExtractor;
use memvault_core::session_transcript::{self, TranscriptRoots};
use memvault_core::storage::MemoryStore;
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tracing::{debug, info, warn};

/// A job may make one LLM call per injected rule. The old `SessionEnd`
/// three-second budget is gone; this deadline bounds a wedged provider while
/// still allowing normal remote-model latency.
// A session can inject several MUST rules; with a thinking-enabled judge each
// verdict takes tens of seconds, so a 90 s cap closed healthy jobs as unknown
// before they finished. This leaves generous headroom while still bounding a
// wedged provider.
pub const DEFAULT_JOB_TIMEOUT_SECS: u64 = 300;
const DEFAULT_POLL_INTERVAL_MS: u64 = 1_000;
const STALE_RUNNING_AFTER_SECS: i64 = 600;
/// Keep a live worker's lease comfortably inside the stale threshold. A job
/// that is still making progress must never be reclaimed just because one
/// LLM call (or a long judge batch) takes longer than the threshold.
const LEASE_HEARTBEAT_SECS: u64 = 30;
/// Reap during the worker loop as well as at startup. A service restarted
/// before a crashed job crossed the 600s threshold must recover it later
/// without another manual restart.
const REAP_INTERVAL_SECS: u64 = 60;
const IDLE_SCAN_INTERVAL: Duration = Duration::from_secs(300);
const IDLE_FINALIZE_AFTER: Duration = Duration::from_secs(6 * 3600);
const MISSING_TRANSCRIPT_GRACE: Duration = Duration::from_secs(24 * 3600);
const IDLE_SCAN_PAGE: usize = 32;
const MAX_TRANSCRIPT_TAIL_BYTES: u64 = 512 * 1024;

fn env_u64(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(default)
}

/// Per-job deadline. Set `MEMVAULT_COMPLIANCE_WORKER_TIMEOUT_SECS` to tune it;
/// values of zero fall back to the default rather than disabling the safety
/// net.
pub fn job_timeout_from_env() -> Duration {
    Duration::from_secs(env_u64(
        "MEMVAULT_COMPLIANCE_WORKER_TIMEOUT_SECS",
        DEFAULT_JOB_TIMEOUT_SECS,
    ))
}

fn poll_interval_from_env() -> Duration {
    Duration::from_millis(env_u64(
        "MEMVAULT_COMPLIANCE_WORKER_POLL_MS",
        DEFAULT_POLL_INTERVAL_MS,
    ))
}

/// Read only the tail of a rollout. Codex transcripts can be very large; the
/// compliance judge only needs the final turns anyway.
async fn read_transcript(path: &str) -> Option<String> {
    let mut file = tokio::fs::File::open(path).await.ok()?;
    let len = file.metadata().await.ok()?.len();
    if len > MAX_TRANSCRIPT_TAIL_BYTES {
        file.seek(SeekFrom::Start(len - MAX_TRANSCRIPT_TAIL_BYTES))
            .await
            .ok()?;
    }
    let mut bytes = Vec::with_capacity(len.min(MAX_TRANSCRIPT_TAIL_BYTES) as usize);
    file.read_to_end(&mut bytes).await.ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

async fn transcript_for_job(
    job: &ComplianceFinalizeJob,
    roots: &TranscriptRoots,
) -> Option<String> {
    // The enqueue hook snapshots the tail while the host is still running.
    // Prefer it: the live file may have been moved (Codex archives a rollout
    // into `archived_sessions/`) or deleted between enqueue and this worker.
    if let Some(tail) = job
        .transcript_tail
        .as_deref()
        .filter(|tail| !tail.trim().is_empty())
    {
        return Some(tail.to_string());
    }

    if let Some(path) = job.transcript_path.as_deref()
        && let Some(transcript) = read_transcript(path).await
    {
        return Some(transcript);
    }

    // Fallback for jobs enqueued before the snapshot existed, or when the
    // hook could not read the file. Host-specific discovery lives in core so
    // the worker stays agent-agnostic.
    let resolved = session_transcript::resolve_with_roots(
        &job.agent_id,
        job.transcript_path.as_deref(),
        Some(&job.host_session_id),
        roots,
    )?;
    if job
        .transcript_path
        .as_deref()
        .is_some_and(|path| std::path::Path::new(path) == resolved.as_path())
    {
        return None;
    }
    read_transcript(&resolved.to_string_lossy()).await
}

/// Run `work` while extending the job lease on a fixed interval. This keeps
/// `updated_at` fresh for the stale-running reaper, so a slow-but-alive job
/// is not requeued and judged a second time. The heartbeat is in-process
/// (no extra task) and stops as soon as the work future resolves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LeaseRun<T> {
    Completed(T),
    LeaseLost,
}

async fn with_lease_heartbeat<F, T>(
    compliance: &ComplianceStore,
    job_id: i64,
    lease_token: &str,
    interval: Duration,
    work: F,
) -> LeaseRun<T>
where
    F: Future<Output = T>,
{
    let heartbeat = async {
        let mut ticker = tokio::time::interval(interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            match compliance.heartbeat_finalize_job(job_id, lease_token).await {
                Ok(true) => {}
                Ok(false) => {
                    // Dropping `work` cancels the in-flight judge future. The
                    // leased write methods are the second barrier: even a
                    // write racing this tick is rejected by SQL.
                    warn!(
                        job_id,
                        "compliance job lease was lost while work was still running; cancelling"
                    );
                    return;
                }
                Err(error) => warn!(
                    job_id,
                    error = %error,
                    "failed to extend compliance job lease"
                ),
            }
        }
    };

    run_with_lease(work, heartbeat).await
}

/// Poll the work and heartbeat futures concurrently. A heartbeat that waits
/// for the same store mutex as `work` must never stop `work` from being
/// polled: doing that inline used to deadlock when the mutex granted the lock
/// to `work` while the selected heartbeat branch was the only future being
/// awaited.
async fn run_with_lease<F, T, H>(work: F, heartbeat: H) -> LeaseRun<T>
where
    F: Future<Output = T>,
    H: Future<Output = ()>,
{
    tokio::pin!(work);
    tokio::pin!(heartbeat);
    tokio::select! {
        biased;
        result = &mut work => LeaseRun::Completed(result),
        _ = &mut heartbeat => LeaseRun::LeaseLost,
    }
}

/// Whether the periodic reaper is due. Split out so the worker loop's
/// scheduling can be tested without sleeping for the production interval.
fn reap_due(last_reap: Instant, now: Instant, interval: Duration) -> bool {
    now.saturating_duration_since(last_reap) >= interval
}

/// Reap stale `running` jobs when the interval has elapsed. Returns 0 when
/// this call was not due, otherwise the number of jobs requeued.
async fn maybe_reap_stale_jobs(
    compliance: &ComplianceStore,
    stale_after: chrono::Duration,
    interval: Duration,
    last_reap: &mut Instant,
) -> anyhow::Result<usize> {
    let now = Instant::now();
    if !reap_due(*last_reap, now, interval) {
        return Ok(0);
    }
    // Advance before the database call: a transient error should wait for
    // the next interval instead of retrying on every one-second poll.
    *last_reap = now;
    Ok(compliance.reap_stale_finalize_jobs(stale_after).await?)
}

async fn finalize_unknown(
    compliance: &ComplianceStore,
    job: &ComplianceFinalizeJob,
    lease: JobLease<'_>,
    reason: &str,
) -> anyhow::Result<LeaseWrite> {
    Ok(compliance
        .finalize_pending_for_host_session_upto_leased(
            lease,
            &job.host_session_id,
            job.batch_max_seq,
            ComplianceStatus::Unknown,
            None,
            Some(reason),
        )
        .await?)
}

async fn finish_after_unknown(
    compliance: &ComplianceStore,
    job: &ComplianceFinalizeJob,
    lease: JobLease<'_>,
    reason: &str,
) -> anyhow::Result<()> {
    match finalize_unknown(compliance, job, lease, reason).await {
        Ok(LeaseWrite::Applied(finalized)) => {
            match compliance
                .complete_finalize_job(
                    job.id,
                    lease.lease_token,
                    Some(&format!(
                        "{reason}; {finalized} pending row(s) closed as unknown"
                    )),
                )
                .await?
            {
                Some(status) => info!(
                    job_id = job.id,
                    agent = %job.agent_id,
                    finalized,
                    reason,
                    %status,
                    "compliance job completed with unknown fallback"
                ),
                None => warn!(
                    job_id = job.id,
                    "compliance job lease was lost before the unknown fallback completed"
                ),
            }
            Ok(())
        }
        Ok(LeaseWrite::LeaseLost) => {
            warn!(
                job_id = job.id,
                reason, "compliance job lease was lost before the unknown fallback"
            );
            Ok(())
        }
        Err(error) => {
            let detail = format!("{reason}; unknown fallback failed: {error}");
            match compliance
                .fail_finalize_job(job.id, lease.lease_token, &detail)
                .await
            {
                Ok(true) => {}
                Ok(false) => warn!(
                    job_id = job.id,
                    "compliance job lease was lost before the failure could be recorded"
                ),
                Err(fail_error) => warn!(
                    job_id = job.id,
                    error = %fail_error,
                    "failed to record compliance job failure"
                ),
            }
            Err(error)
        }
    }
}

/// Process at most one queued job. Returns `true` when a job was claimed,
/// whether it ultimately produced verdicts or an explicit unknown fallback.
pub async fn process_next_compliance_job(
    store: &dyn MemoryStore,
    compliance: &ComplianceStore,
    llm: &LazyLlmExtractor,
    timeout: Duration,
) -> anyhow::Result<bool> {
    process_next_compliance_job_with_roots(
        store,
        compliance,
        llm,
        timeout,
        &TranscriptRoots::from_env(),
    )
    .await
}

async fn process_next_compliance_job_with_roots(
    store: &dyn MemoryStore,
    compliance: &ComplianceStore,
    llm: &LazyLlmExtractor,
    timeout: Duration,
    roots: &TranscriptRoots,
) -> anyhow::Result<bool> {
    // Refuse to claim a job while the judge overrides are unusable. The
    // unknown fallback further down is terminal (a rotated transcript cannot
    // be re-judged), so a config typo must leave both the job queued and its
    // pending rows untouched until the operator fixes the env file.
    if let Some(problem) = memvault_core::llm_extractor::compliance_judge_config_problem() {
        anyhow::bail!("compliance judge configuration is invalid: {problem}");
    }
    let Some(job) = compliance.claim_next_finalize_job().await? else {
        return Ok(false);
    };
    let job_id = job.id;
    let Some(lease_token) = job.lease_token.clone() else {
        anyhow::bail!("claimed compliance job {job_id} has no lease token");
    };
    let heartbeat_token = lease_token.clone();
    let outcome = with_lease_heartbeat(
        compliance,
        job_id,
        &heartbeat_token,
        Duration::from_secs(LEASE_HEARTBEAT_SECS),
        async move {
            let lease = JobLease {
                job_id,
                lease_token: &lease_token,
            };
            let pending = compliance
                .pending_compliance_for_host_session_upto(&job.host_session_id, job.batch_max_seq)
                .await?;
            if pending.is_empty() {
                if compliance
                    .complete_finalize_job(job.id, &lease_token, Some("no pending compliance rows"))
                    .await?
                    .is_none()
                {
                    warn!(
                        job_id = job.id,
                        "compliance job lease was lost before an empty batch completed"
                    );
                }
                debug!(job_id = job.id, "compliance job had no pending rows");
                return Ok(true);
            }

            let Some(transcript) = transcript_for_job(&job, roots).await else {
                finish_after_unknown(
                    compliance,
                    &job,
                    lease,
                    "compliance worker could not read the session transcript",
                )
                .await?;
                return Ok(true);
            };
            if transcript.trim().is_empty() {
                finish_after_unknown(
                    compliance,
                    &job,
                    lease,
                    "compliance worker found an empty session transcript",
                )
                .await?;
                return Ok(true);
            }

            let judged = tokio::time::timeout(timeout, async {
                let judge = llm.get().await;
                let has_judge = judge.is_some();
                let mut total = FinalizeReport::default();
                loop {
                    let remaining = compliance
                        .pending_compliance_for_host_session_upto(
                            &job.host_session_id,
                            job.batch_max_seq,
                        )
                        .await?
                        .len();
                    if remaining == 0 {
                        break;
                    }
                    let attempt = compliance_judge::finalize_host_session_upto_leased(
                        compliance,
                        store,
                        judge.as_deref(),
                        &job.host_session_id,
                        &transcript,
                        job.batch_max_seq,
                        lease,
                    )
                    .await?;
                    let batch = match attempt {
                        FinalizeAttempt::Completed(batch) => batch,
                        FinalizeAttempt::LeaseLost => {
                            return Ok((has_judge, FinalizeAttempt::LeaseLost));
                        }
                    };
                    total.judged += batch.judged;
                    total.unknown += batch.unknown;
                    // The judge caps one pass at 20 rows; loop for larger batches.
                    // A zero-progress pass can only mean there was nothing left to
                    // judge, so stop rather than spin.
                    if batch.judged + batch.unknown == 0 {
                        break;
                    }
                }
                Ok::<_, memvault_core::error::MemVaultError>((
                    has_judge,
                    FinalizeAttempt::Completed(total),
                ))
            })
            .await;

            match judged {
                Ok(Ok((has_judge, FinalizeAttempt::Completed(report)))) => {
                    let remaining = compliance
                        .pending_compliance_for_host_session_upto(
                            &job.host_session_id,
                            job.batch_max_seq,
                        )
                        .await?
                        .len();
                    if remaining > 0 {
                        warn!(
                            job_id = job.id,
                            remaining,
                            "compliance worker made no further progress; applying unknown fallback"
                        );
                        finish_after_unknown(
                            compliance,
                            &job,
                            lease,
                            "compliance worker stopped with pending rows; closed as unknown",
                        )
                        .await?;
                        return Ok(true);
                    }
                    let note = if has_judge {
                        None
                    } else {
                        Some(
                            "no LLM compliance judge configured; pending rows finalized as unknown",
                        )
                    };
                    if compliance
                        .complete_finalize_job(job.id, &lease_token, note)
                        .await?
                        .is_none()
                    {
                        warn!(
                            job_id = job.id,
                            "compliance job lease was lost before completion"
                        );
                    }
                    info!(
                        job_id = job.id,
                        agent = %job.agent_id,
                        judged = report.judged,
                        unknown = report.unknown,
                        "compliance job completed"
                    );
                    Ok(true)
                }
                Ok(Ok((_has_judge, FinalizeAttempt::LeaseLost))) => {
                    warn!(
                        job_id = job.id,
                        "compliance job lease was lost while judging; stopped before completion"
                    );
                    Ok(true)
                }
                Ok(Err(error)) => {
                    warn!(
                        job_id = job.id,
                        error = %error,
                        "compliance job failed; applying unknown fallback"
                    );
                    finish_after_unknown(
                        compliance,
                        &job,
                        lease,
                        "compliance judge failed; pending rows closed as unknown",
                    )
                    .await?;
                    Ok(true)
                }
                Err(_) => {
                    warn!(
                        job_id = job.id,
                        timeout_secs = timeout.as_secs_f64(),
                        "compliance job deadline exceeded; applying unknown fallback"
                    );
                    finish_after_unknown(
                        compliance,
                        &job,
                        lease,
                        "compliance worker deadline exceeded; pending rows closed as unknown",
                    )
                    .await?;
                    Ok(true)
                }
            }
        },
    )
    .await;

    match outcome {
        LeaseRun::Completed(result) => result,
        LeaseRun::LeaseLost => Ok(true),
    }
}

async fn recover_idle_finalize_jobs(
    compliance: &ComplianceStore,
    roots: TranscriptRoots,
    after_host: &mut String,
    idle_for: Duration,
) -> memvault_core::error::Result<()> {
    let cutoff = SystemTime::now() - idle_for;
    let before = chrono::DateTime::<chrono::Utc>::from(cutoff);
    let missing_cutoff = cutoff.min(SystemTime::now() - MISSING_TRANSCRIPT_GRACE);
    let candidates = compliance
        .idle_finalize_candidates(before, after_host, IDLE_SCAN_PAGE)
        .await?;
    *after_host = if candidates.len() == IDLE_SCAN_PAGE {
        candidates
            .last()
            .map(|(host, _)| host.clone())
            .unwrap_or_default()
    } else {
        String::new()
    };
    // Transcript discovery walks host directories. Keep it off the async runtime.
    let snapshots = tokio::task::spawn_blocking(move || {
        candidates
            .into_iter()
            .filter_map(|(host, agent)| {
                let Some(path) =
                    session_transcript::resolve_with_roots(&agent, None, Some(&host), &roots)
                else {
                    return Some((host, agent, None));
                };
                let modified = path.metadata().ok()?.modified().ok()?;
                if modified >= cutoff {
                    return None;
                }
                let tail =
                    session_transcript::read_tail(&path, session_transcript::DEFAULT_TAIL_BYTES);
                if path.metadata().ok()?.modified().ok()? != modified {
                    return None;
                }
                match tail {
                    Some(tail) => Some((host, agent, Some((path, tail)))),
                    None if modified < missing_cutoff => Some((host, agent, None)),
                    None => None,
                }
            })
            .collect::<Vec<_>>()
    })
    .await
    .map_err(|error| memvault_core::error::MemVaultError::Storage(error.to_string()))?;
    for (host, agent, snapshot) in snapshots {
        if let Some((path, tail)) = snapshot {
            if compliance
                .enqueue_idle_finalize_job(&host, &agent, before, &path.to_string_lossy(), &tail)
                .await?
            {
                debug!(agent, "queued compliance finalize for idle host transcript");
            }
        } else {
            let count = compliance
                .close_idle_without_transcript(&host, &agent, missing_cutoff.into())
                .await?;
            if count > 0 {
                debug!(
                    agent,
                    count, "closed idle compliance rows without a transcript"
                );
            }
        }
    }
    Ok(())
}

/// Spawn the single background consumer owned by the REST server process.
/// stdio MCP processes are short-lived, so they deliberately do not start a
/// second consumer that would compete for the same durable queue.
pub fn spawn_compliance_worker(
    store: Arc<dyn MemoryStore>,
    compliance: Arc<ComplianceStore>,
    llm: LazyLlmExtractor,
) -> tokio::task::JoinHandle<()> {
    let timeout = job_timeout_from_env();
    let poll_interval = poll_interval_from_env();
    let idle_recovery_enabled = std::env::var("MEMVAULT_HOOK_COMPLIANCE")
        .ok()
        .is_none_or(|value| value.is_empty() || value == "1");
    tokio::spawn(async move {
        let stale_after = chrono::Duration::seconds(STALE_RUNNING_AFTER_SECS);
        let reap_interval = Duration::from_secs(REAP_INTERVAL_SECS);
        let mut last_reap = Instant::now();
        let mut next_idle_scan = Instant::now();
        let mut idle_cursor = String::new();
        // Only re-log when the broken value changes; otherwise a misconfigured
        // judge would warn once per poll interval for as long as the server runs.
        let mut last_config_problem: Option<String> = None;
        match compliance.reap_stale_finalize_jobs(stale_after).await {
            Ok(0) => {}
            Ok(count) => warn!(count, "requeued stale compliance finalize jobs"),
            Err(error) => warn!(error = %error, "failed to reap stale compliance jobs"),
        }

        loop {
            if idle_recovery_enabled && Instant::now() >= next_idle_scan {
                next_idle_scan = Instant::now() + IDLE_SCAN_INTERVAL;
                if let Err(error) = recover_idle_finalize_jobs(
                    compliance.as_ref(),
                    TranscriptRoots::from_env(),
                    &mut idle_cursor,
                    IDLE_FINALIZE_AFTER,
                )
                .await
                {
                    warn!(%error, "idle compliance recovery scan failed");
                }
            }
            match maybe_reap_stale_jobs(
                compliance.as_ref(),
                stale_after,
                reap_interval,
                &mut last_reap,
            )
            .await
            {
                Ok(0) => {}
                Ok(count) => warn!(count, "requeued stale compliance finalize jobs"),
                Err(error) => warn!(error = %error, "failed to reap stale compliance jobs"),
            }
            if let Some(problem) = memvault_core::llm_extractor::compliance_judge_config_problem() {
                if last_config_problem.as_deref() != Some(problem.as_str()) {
                    warn!(
                        problem = %problem,
                        "compliance judge configuration is invalid; queued jobs are left \
                         untouched until it is fixed (pending verdicts are not burned as unknown)"
                    );
                    last_config_problem = Some(problem);
                }
                tokio::time::sleep(poll_interval).await;
                continue;
            }
            last_config_problem = None;
            match process_next_compliance_job(store.as_ref(), compliance.as_ref(), &llm, timeout)
                .await
            {
                Ok(true) => {}
                Ok(false) => tokio::time::sleep(poll_interval).await,
                Err(error) => {
                    warn!(error = %error, "compliance worker iteration failed");
                    tokio::time::sleep(poll_interval).await;
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use memvault_core::error::Result as CoreResult;
    use memvault_core::extractor::ExtractedMemory;
    use memvault_core::llm_extractor::{ChatEvidence, ChatEvidenceStatus, LlmExtractor};
    use memvault_core::models::{Memory, MemoryType, Priority, SourceAgent};
    use memvault_core::storage::sqlite::SqliteStore;
    use std::path::Path;

    struct FixedJudge(&'static str);

    #[async_trait]
    impl LlmExtractor for FixedJudge {
        async fn extract(&self, _context: &str) -> CoreResult<Vec<ExtractedMemory>> {
            Ok(Vec::new())
        }

        async fn json_chat(&self, _system: &str, _user: &str) -> CoreResult<Option<String>> {
            Ok(Some(self.0.to_string()))
        }

        async fn json_chat_evidence(&self, _system: &str, _user: &str) -> ChatEvidence {
            let mut evidence = ChatEvidence::not_attempted("test fixture");
            evidence.status = ChatEvidenceStatus::Response;
            evidence.reason = None;
            evidence.text = Some(self.0.to_string());
            evidence.finish_reason = Some("stop".to_string());
            evidence
        }
    }

    struct SlowJudge;

    /// Restore a process-global variable after a test. Edition 2024 marks
    /// `set_var`/`remove_var` unsafe; each test below owns a distinct key (or
    /// the only reader of a fixed key), so the mutation cannot leak into a
    /// parallel assertion.
    struct EnvGuard {
        key: &'static str,
        old: Option<String>,
    }

    impl EnvGuard {
        fn set(key: &'static str, value: &str) -> Self {
            let old = std::env::var(key).ok();
            unsafe { std::env::set_var(key, value) };
            Self { key, old }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            match &self.old {
                Some(value) => unsafe { std::env::set_var(self.key, value) },
                None => unsafe { std::env::remove_var(self.key) },
            }
        }
    }

    #[async_trait]
    impl LlmExtractor for SlowJudge {
        async fn extract(&self, _context: &str) -> CoreResult<Vec<ExtractedMemory>> {
            Ok(Vec::new())
        }

        async fn json_chat(&self, _system: &str, _user: &str) -> CoreResult<Option<String>> {
            tokio::time::sleep(Duration::from_millis(200)).await;
            Ok(Some(r#"{"status":"followed"}"#.to_string()))
        }
    }

    #[tokio::test]
    async fn idle_recovery_requires_an_old_readable_rollout() {
        let fixture = fixture(None).await;
        let home = std::env::temp_dir().join(format!("memvault-idle-{}", uuid::Uuid::new_v4()));
        let sessions = home.join("sessions");
        std::fs::create_dir_all(&sessions).unwrap();
        let old = SystemTime::now() - IDLE_FINALIZE_AFTER - Duration::from_secs(60);
        for host in ["host-stale", "host-active", "host-missing", "host-expired"] {
            fixture
                .compliance
                .record_injection_with_host_session(
                    host,
                    "rule",
                    &Priority::Must,
                    "codex",
                    Some(host),
                )
                .await
                .unwrap();
            if matches!(host, "host-stale" | "host-active") {
                let path = sessions.join(format!("rollout-2026-01-01-{host}.jsonl"));
                std::fs::write(&path, "{\"type\":\"response_item\"}\n").unwrap();
                if host == "host-stale" {
                    // Windows exposes `set_modified` through the file-time API,
                    // which requires a handle opened for writing; a read-only
                    // `File::open` fails with "Access is denied" there.
                    std::fs::OpenOptions::new()
                        .write(true)
                        .open(path)
                        .unwrap()
                        .set_modified(old)
                        .unwrap();
                }
            }
        }
        {
            let conn = rusqlite::Connection::open(&fixture.path).unwrap();
            conn.execute("UPDATE compliance_events SET created_at = ?1 WHERE host_session_id != 'host-worker'", [chrono::DateTime::<chrono::Utc>::from(old).to_rfc3339()]).unwrap();
            let expired = SystemTime::now() - MISSING_TRANSCRIPT_GRACE - Duration::from_secs(60);
            conn.execute("UPDATE compliance_events SET created_at = ?1 WHERE host_session_id = 'host-expired'", [chrono::DateTime::<chrono::Utc>::from(expired).to_rfc3339()]).unwrap();
        }
        let roots = TranscriptRoots {
            codex_home: Some(home.clone()),
            ..Default::default()
        };
        recover_idle_finalize_jobs(
            &fixture.compliance,
            roots,
            &mut String::new(),
            IDLE_FINALIZE_AFTER,
        )
        .await
        .unwrap();
        std::fs::remove_dir_all(home).unwrap();
        let conn = rusqlite::Connection::open(&fixture.path).unwrap();
        for (host, expected) in [
            ("host-expired", "unknown"),
            ("host-missing", "pending"),
            ("host-active", "pending"),
        ] {
            let status: String = conn
                .query_row(
                    "SELECT status FROM compliance_events WHERE host_session_id = ?1",
                    [host],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(status, expected, "{host}");
        }
        let first = fixture
            .compliance
            .claim_next_finalize_job()
            .await
            .unwrap()
            .unwrap();
        assert_eq!(first.host_session_id, "host-worker");
        let recovered = fixture
            .compliance
            .claim_next_finalize_job()
            .await
            .unwrap()
            .unwrap();
        assert_eq!(recovered.host_session_id, "host-stale");
        assert!(recovered.transcript_tail.is_some());
        assert!(
            fixture
                .compliance
                .claim_next_finalize_job()
                .await
                .unwrap()
                .is_none()
        );
    }

    struct Fixture {
        store: Arc<SqliteStore>,
        compliance: Arc<ComplianceStore>,
        path: std::path::PathBuf,
        transcript_path: Option<std::path::PathBuf>,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.path);
            if let Some(path) = &self.transcript_path {
                let _ = std::fs::remove_file(path);
            }
        }
    }

    async fn fixture(transcript: Option<&str>) -> Fixture {
        let path = std::env::temp_dir().join(format!(
            "memvault-compliance-worker-{}.db",
            uuid::Uuid::new_v4()
        ));
        let store = Arc::new(SqliteStore::new(Path::new(&path)).unwrap());
        let compliance = ComplianceStore::new(path.to_str().unwrap()).unwrap();
        let mut memory = Memory::new(
            MemoryType::Preference,
            "Always reply to the user in Chinese.".to_string(),
            Priority::Must,
            SourceAgent {
                id: "codex".to_string(),
                agent_type: "coding-assistant".to_string(),
                session_id: None,
            },
        );
        memory.human_reviewed = true;
        store.save(memory).await.unwrap();
        compliance
            .record_injection_with_host_session(
                "inject-1",
                &store.list(None, 1, 0).await.unwrap()[0].id,
                &Priority::Must,
                "codex",
                Some("host-worker"),
            )
            .await
            .unwrap();

        let transcript_path = transcript.map(|text| {
            let path = std::env::temp_dir()
                .join(format!("memvault-rollout-{}.jsonl", uuid::Uuid::new_v4()));
            std::fs::write(&path, text).unwrap();
            path
        });
        compliance
            .enqueue_finalize_job(
                "host-worker",
                "codex",
                transcript_path
                    .as_ref()
                    .map(|path| path.to_string_lossy().to_string())
                    .as_deref(),
                None,
            )
            .await
            .unwrap();

        Fixture {
            store,
            compliance,
            path,
            transcript_path,
        }
    }

    async fn process(fixture: &Fixture, judge: Option<Arc<dyn LlmExtractor>>, ms: u64) -> bool {
        process_with_roots(
            fixture,
            judge,
            ms,
            &TranscriptRoots {
                user_home: None,
                codex_home: None,
                claude_config_dir: None,
            },
        )
        .await
    }

    async fn process_with_roots(
        fixture: &Fixture,
        judge: Option<Arc<dyn LlmExtractor>>,
        ms: u64,
        roots: &TranscriptRoots,
    ) -> bool {
        process_next_compliance_job_with_roots(
            fixture.store.as_ref(),
            fixture.compliance.as_ref(),
            &LazyLlmExtractor::fixed(judge),
            Duration::from_millis(ms),
            roots,
        )
        .await
        .unwrap()
    }

    fn finalize_job(path: Option<&str>, tail: Option<&str>) -> ComplianceFinalizeJob {
        ComplianceFinalizeJob {
            id: 1,
            host_session_id: "host-worker".to_string(),
            agent_id: "codex".to_string(),
            transcript_path: path.map(str::to_string),
            transcript_tail: tail.map(str::to_string),
            status: memvault_core::compliance::FinalizeJobStatus::Queued,
            attempts: 0,
            available_at: String::new(),
            last_error: None,
            created_at: String::new(),
            updated_at: String::new(),
            lease_token: None,
            batch_max_seq: 0,
        }
    }

    #[test]
    fn env_u64_ignores_missing_invalid_and_zero_values() {
        let key = "MEMVAULT_TEST_COMPLIANCE_ENV_U64";
        let _guard = EnvGuard::set(key, "0");
        assert_eq!(
            env_u64(key, 42),
            42,
            "zero must fall back instead of disabling a safety bound"
        );
        unsafe { std::env::set_var(key, "17") };
        assert_eq!(env_u64(key, 42), 17);
        unsafe { std::env::set_var(key, "not-a-number") };
        assert_eq!(env_u64(key, 42), 42);
        unsafe { std::env::remove_var(key) };
        assert_eq!(env_u64(key, 42), 42);
    }

    #[test]
    fn job_timeout_and_poll_interval_read_env_with_zero_fallback() {
        let timeout_key = "MEMVAULT_COMPLIANCE_WORKER_TIMEOUT_SECS";
        let poll_key = "MEMVAULT_COMPLIANCE_WORKER_POLL_MS";
        let _timeout = EnvGuard::set(timeout_key, "7");
        let _poll = EnvGuard::set(poll_key, "25");
        assert_eq!(job_timeout_from_env(), Duration::from_secs(7));
        assert_eq!(poll_interval_from_env(), Duration::from_millis(25));

        unsafe {
            std::env::set_var(timeout_key, "0");
            std::env::set_var(poll_key, "0");
        }
        assert_eq!(
            job_timeout_from_env(),
            Duration::from_secs(DEFAULT_JOB_TIMEOUT_SECS)
        );
        assert_eq!(
            poll_interval_from_env(),
            Duration::from_millis(DEFAULT_POLL_INTERVAL_MS)
        );
    }

    /// A long rollout must not be read whole: the judge only needs the final
    /// turns, and a multi-gigabyte transcript would otherwise be buffered
    /// before the request is even built.
    #[tokio::test]
    async fn read_transcript_keeps_only_the_final_window() {
        let path = std::env::temp_dir().join(format!(
            "memvault-large-rollout-{}.jsonl",
            uuid::Uuid::new_v4()
        ));
        let mut content = String::from("HEAD-MARKER\n");
        content.push_str(&"x".repeat(MAX_TRANSCRIPT_TAIL_BYTES as usize + 4096));
        content.push_str("\nTAIL-MARKER");
        std::fs::write(&path, &content).unwrap();

        let tail = read_transcript(path.to_str().unwrap())
            .await
            .expect("an oversized transcript still has a readable tail");
        assert!(!tail.contains("HEAD-MARKER"), "the head must be skipped");
        assert!(tail.contains("TAIL-MARKER"));
        assert!(tail.len() as u64 <= MAX_TRANSCRIPT_TAIL_BYTES);
        std::fs::remove_file(path).ok();
    }

    /// The enqueue hook snapshots the tail because Codex may move or delete
    /// the rollout. The snapshot must win over a still-readable path so the
    /// worker judges exactly the transcript the hook captured.
    #[tokio::test]
    async fn transcript_for_job_prefers_the_snapshot_over_the_live_file() {
        let path = std::env::temp_dir().join(format!(
            "memvault-snapshot-priority-{}.jsonl",
            uuid::Uuid::new_v4()
        ));
        std::fs::write(&path, "LIVE-FILE-TEXT").unwrap();
        let job = finalize_job(path.to_str(), Some("SNAPSHOT-TEXT"));
        let resolved = transcript_for_job(&job, &TranscriptRoots::default())
            .await
            .unwrap();
        assert_eq!(resolved, "SNAPSHOT-TEXT");
        std::fs::remove_file(path).ok();
    }

    /// Jobs enqueued without a snapshot fall back to host-specific discovery,
    /// so a moved rollout is still found by session id.
    #[tokio::test]
    async fn transcript_for_job_discovers_a_moved_rollout_by_session_id() {
        let codex_home =
            std::env::temp_dir().join(format!("memvault-fallback-home-{}", uuid::Uuid::new_v4()));
        let sessions = codex_home.join("sessions/2026/01/01");
        std::fs::create_dir_all(&sessions).unwrap();
        let moved = sessions.join("rollout-2026-01-01-host-worker.jsonl");
        std::fs::write(&moved, "DISCOVERED-TEXT").unwrap();

        let job = finalize_job(Some("/nonexistent/old-location.jsonl"), None);
        let roots = TranscriptRoots {
            codex_home: Some(codex_home.clone()),
            ..Default::default()
        };
        let resolved = transcript_for_job(&job, &roots).await.unwrap();
        assert_eq!(resolved, "DISCOVERED-TEXT");
        std::fs::remove_dir_all(codex_home).ok();
    }

    /// When the original path is still the thing discovery resolves to, but
    /// reading it failed, the worker must stop rather than retry the same
    /// unreadable file forever.
    #[cfg(unix)]
    #[tokio::test]
    async fn transcript_for_job_returns_none_when_resolution_repeats_the_path() {
        use std::os::unix::fs::PermissionsExt;

        let path = std::env::temp_dir().join(format!(
            "memvault-unreadable-rollout-{}.jsonl",
            uuid::Uuid::new_v4()
        ));
        std::fs::write(&path, "UNREADABLE-TEXT").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
        // Running as root bypasses the mode bits, so the branch cannot be
        // exercised; skip rather than assert a false positive.
        if std::fs::File::open(&path).is_ok() {
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
            std::fs::remove_file(path).ok();
            return;
        }

        let job = finalize_job(path.to_str(), None);
        assert!(
            transcript_for_job(&job, &TranscriptRoots::default())
                .await
                .is_none()
        );
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::remove_file(path).ok();
    }

    #[tokio::test]
    async fn worker_records_followed_verdict() {
        let fixture = fixture(Some("assistant: 我用中文回答。")).await;
        assert!(
            process(
                &fixture,
                Some(Arc::new(FixedJudge(
                    r#"{"status":"followed","quote":"我用中文回答。","reason":"used Chinese"}"#
                ))),
                1_000,
            )
            .await
        );
        let report = fixture.compliance.get_report("inject-1").await.unwrap();
        assert_eq!(report.must_followed, 1);
        assert_eq!(report.pending, 0);
        assert_eq!(report.compliance_rate, Some(1.0));
    }

    #[tokio::test]
    async fn worker_without_provider_records_unknown() {
        let fixture = fixture(Some("assistant: 我用中文回答。")).await;
        assert!(process(&fixture, None, 1_000).await);
        let report = fixture.compliance.get_report("inject-1").await.unwrap();
        assert_eq!(report.pending, 0);
        assert_eq!(report.must_followed, 0);
        assert_eq!(
            report.compliance_rate, None,
            "no judge must never look like 100% compliance"
        );
    }

    #[test]
    fn default_job_timeout_leaves_room_for_a_thinking_judge_batch() {
        // Four injected MUST rules at ~30 s each exceeded the old 90 s cap.
        assert_eq!(DEFAULT_JOB_TIMEOUT_SECS, 300);
    }

    #[tokio::test]
    async fn worker_timeout_records_unknown() {
        let fixture = fixture(Some("assistant: 我用中文回答。")).await;
        assert!(process(&fixture, Some(Arc::new(SlowJudge)), 10).await);
        let report = fixture.compliance.get_report("inject-1").await.unwrap();
        assert_eq!(report.pending, 0);
        assert_eq!(report.compliance_rate, None);
        let duplicate = fixture
            .compliance
            .enqueue_finalize_job("host-worker", "codex", None, None)
            .await
            .unwrap();
        assert_eq!(duplicate.job_id, 1);
        assert!(!duplicate.inserted);
        assert_eq!(
            duplicate.status,
            memvault_core::compliance::FinalizeJobStatus::Done
        );
    }

    #[tokio::test]
    async fn worker_invalid_judge_output_records_unknown() {
        let fixture = fixture(Some("assistant: 我用中文回答。")).await;
        assert!(process(&fixture, Some(Arc::new(FixedJudge("not-json"))), 1_000,).await);
        let report = fixture.compliance.get_report("inject-1").await.unwrap();
        assert_eq!(report.pending, 0);
        assert_eq!(report.compliance_rate, None);
    }

    #[tokio::test]
    async fn missing_transcript_records_unknown() {
        let fixture = fixture(None).await;
        assert!(
            process(
                &fixture,
                Some(Arc::new(FixedJudge(r#"{"status":"followed"}"#))),
                1_000,
            )
            .await
        );
        let report = fixture.compliance.get_report("inject-1").await.unwrap();
        assert_eq!(report.pending, 0);
        assert_eq!(report.compliance_rate, None);
    }

    /// Regression for the real archived-session failure (job 125): Codex
    /// Desktop moved the rollout into `archived_sessions/` after the hook
    /// enqueued the job, while the job still held the old `sessions/` path.
    /// The worker must resolve the moved file instead of closing as unknown.
    #[tokio::test]
    async fn archived_transcript_path_still_records_followed() {
        let fixture = fixture(Some("assistant: 我用中文回答。")).await;
        let original = fixture.transcript_path.clone().unwrap();
        let codex_home =
            std::env::temp_dir().join(format!("memvault-codex-home-{}", uuid::Uuid::new_v4()));
        let archived_dir = codex_home.join("archived_sessions");
        std::fs::create_dir_all(&archived_dir).unwrap();
        let archived = archived_dir.join(original.file_name().unwrap());
        std::fs::rename(&original, &archived).unwrap();

        let roots = TranscriptRoots {
            user_home: None,
            codex_home: Some(codex_home.clone()),
            claude_config_dir: None,
        };
        assert!(
            process_with_roots(
                &fixture,
                Some(Arc::new(FixedJudge(
                    r#"{"status":"followed","quote":"我用中文回答。","reason":"used Chinese"}"#
                ))),
                1_000,
                &roots,
            )
            .await
        );
        let report = fixture.compliance.get_report("inject-1").await.unwrap();
        assert_eq!(report.must_followed, 1);
        assert_eq!(report.pending, 0);
        assert_eq!(report.compliance_rate, Some(1.0));

        std::fs::remove_dir_all(codex_home).ok();
    }

    /// The enqueue hook snapshots the tail, so the worker must not need the
    /// original file at all once that snapshot exists.
    #[tokio::test]
    async fn snapshot_tail_is_used_when_transcript_file_is_gone() {
        let fixture = fixture(None).await;
        fixture
            .compliance
            .enqueue_finalize_job(
                "host-worker",
                "codex",
                None,
                Some("assistant: 我用中文回答。"),
            )
            .await
            .unwrap();

        assert!(
            process(
                &fixture,
                Some(Arc::new(FixedJudge(
                    r#"{"status":"followed","quote":"我用中文回答。","reason":"used Chinese"}"#
                ))),
                1_000,
            )
            .await
        );
        let report = fixture.compliance.get_report("inject-1").await.unwrap();
        assert_eq!(report.must_followed, 1);
        assert_eq!(report.pending, 0);
    }

    #[tokio::test]
    async fn worker_drains_more_than_one_judge_batch() {
        let fixture = fixture(Some("assistant: 我用中文回答。")).await;
        let memory_id = fixture.store.list(None, 1, 0).await.unwrap()[0].id.clone();
        // The judge caps one pass at 20 rows. Add enough duplicates that only
        // the worker's loop (not a single finalize call) closes all of them.
        for _ in 0..24 {
            fixture
                .compliance
                .record_injection_with_host_session(
                    "inject-batch",
                    &memory_id,
                    &Priority::Must,
                    "codex",
                    Some("host-worker"),
                )
                .await
                .unwrap();
        }
        assert!(
            process(
                &fixture,
                Some(Arc::new(FixedJudge(r#"{"status":"followed"}"#))),
                5_000,
            )
            .await
        );
        assert!(
            fixture
                .compliance
                .pending_compliance_for_host_session("host-worker")
                .await
                .unwrap()
                .is_empty(),
            "worker must loop past the per-pass judge cap"
        );
    }

    /// Regression (#7): a consumer that restarts before a crashed job's
    /// 600s threshold must still recover it later. Reaping now happens in
    /// the long-running loop, not only at startup; the same store instance
    /// can requeue the stale job without a second restart.
    #[tokio::test]
    async fn periodic_reaper_requeues_stale_running_job_without_restart() {
        let fixture = fixture(Some("done")).await;
        let claimed = fixture
            .compliance
            .claim_next_finalize_job()
            .await
            .unwrap()
            .expect("fixture job must be claimable");

        let mut last_reap = Instant::now();
        let skipped = maybe_reap_stale_jobs(
            fixture.compliance.as_ref(),
            chrono::Duration::zero(),
            Duration::from_secs(3600),
            &mut last_reap,
        )
        .await
        .unwrap();
        assert_eq!(skipped, 0, "a reap before the interval is not due");
        assert!(
            fixture
                .compliance
                .claim_next_finalize_job()
                .await
                .unwrap()
                .is_none(),
            "the still-fresh running job must not be requeued early"
        );

        let reaped = maybe_reap_stale_jobs(
            fixture.compliance.as_ref(),
            chrono::Duration::zero(),
            Duration::ZERO,
            &mut last_reap,
        )
        .await
        .unwrap();
        assert_eq!(reaped, 1, "the loop must requeue the stale job");
        let reclaimed = fixture
            .compliance
            .claim_next_finalize_job()
            .await
            .unwrap()
            .expect("the requeued job must be claimable without a restart");
        assert_eq!(reclaimed.id, claimed.id);
        assert_eq!(reclaimed.attempts, 2);
    }

    /// Companion to the reaper: a legitimately slow job keeps extending its
    /// lease, so the periodic sweep does not mistake "still working" for
    /// "crashed" and run the same judge twice.
    #[tokio::test]
    async fn heartbeat_keeps_a_slow_job_out_of_the_stale_reaper() {
        let fixture = fixture(Some("done")).await;
        let claimed = fixture
            .compliance
            .claim_next_finalize_job()
            .await
            .unwrap()
            .expect("fixture job must be claimable");
        let lease_token = claimed.lease_token.clone().unwrap();
        let expired = (chrono::Utc::now() - chrono::Duration::minutes(2)).to_rfc3339();
        {
            let conn = rusqlite::Connection::open(&fixture.path).unwrap();
            conn.execute(
                "UPDATE compliance_finalize_jobs SET updated_at = ?1 WHERE id = ?2",
                rusqlite::params![expired, claimed.id],
            )
            .unwrap();
            conn.execute_batch(
                "CREATE TABLE observed_heartbeats (updated_at TEXT NOT NULL);
                 CREATE TRIGGER observe_heartbeat AFTER UPDATE OF updated_at
                 ON compliance_finalize_jobs WHEN NEW.status = 'running'
                 BEGIN INSERT INTO observed_heartbeats VALUES (NEW.updated_at); END;",
            )
            .unwrap();
        }

        // Observe multiple actual lease extensions while work is still pending.
        // A 50ms post-completion deadline races scheduler stalls under parallel CI.
        let result = tokio::time::timeout(
            Duration::from_secs(10),
            with_lease_heartbeat(
                fixture.compliance.as_ref(),
                claimed.id,
                &lease_token,
                Duration::from_millis(20),
                async {
                    loop {
                        let count: i64 = {
                            let conn = rusqlite::Connection::open(&fixture.path).unwrap();
                            conn.query_row("SELECT count(*) FROM observed_heartbeats", [], |row| {
                                row.get(0)
                            })
                            .unwrap()
                        };
                        if count >= 3 {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                    let reaped = fixture
                        .compliance
                        .reap_stale_finalize_jobs(chrono::Duration::minutes(1))
                        .await
                        .unwrap();
                    assert_eq!(
                        reaped, 0,
                        "an active heartbeat must renew the expired lease"
                    );
                    7
                },
            ),
        )
        .await
        .expect("work must observe periodic heartbeats without waiting indefinitely");
        assert_eq!(result, LeaseRun::Completed(7));

        // Positive control: the same job becomes reapable once its lease is old.
        {
            let conn = rusqlite::Connection::open(&fixture.path).unwrap();
            conn.execute(
                "UPDATE compliance_finalize_jobs SET updated_at = ?1 WHERE id = ?2",
                rusqlite::params![expired, claimed.id],
            )
            .unwrap();
        }
        assert_eq!(
            fixture
                .compliance
                .reap_stale_finalize_jobs(chrono::Duration::minutes(1))
                .await
                .unwrap(),
            1
        );
    }

    /// When a newer worker owns the job, the heartbeat must stop the old
    /// worker's future instead of letting it finish the judge call and write
    /// verdicts for rows it no longer owns.
    #[tokio::test]
    async fn lost_lease_cancels_in_flight_work() {
        let fixture = fixture(Some("done")).await;
        let worker_a = fixture
            .compliance
            .claim_next_finalize_job()
            .await
            .unwrap()
            .expect("fixture job must be claimable");
        fixture
            .compliance
            .reap_stale_finalize_jobs(chrono::Duration::zero())
            .await
            .unwrap();
        let worker_b = fixture
            .compliance
            .claim_next_finalize_job()
            .await
            .unwrap()
            .expect("replacement worker must claim the job");
        let token_b = worker_b.lease_token.clone().unwrap();

        let started = Instant::now();
        let outcome = with_lease_heartbeat(
            fixture.compliance.as_ref(),
            worker_a.id,
            worker_a.lease_token.as_deref().unwrap(),
            Duration::from_millis(10),
            async {
                tokio::time::sleep(Duration::from_secs(5)).await;
                7
            },
        )
        .await;
        assert!(matches!(outcome, LeaseRun::LeaseLost));
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "lease loss must cancel the work promptly, not wait for it to finish"
        );

        assert_eq!(
            fixture
                .compliance
                .complete_finalize_job(worker_b.id, &token_b, None)
                .await
                .unwrap(),
            Some(memvault_core::compliance::FinalizeJobStatus::Queued),
            "the replacement still owns and can finish the job"
        );
    }

    /// Work and the heartbeat contend for the same store mutex. The heartbeat
    /// must keep being polled in parallel with work; awaiting its lock acquisition
    /// inside a selected `select!` branch can deadlock when the mutex grants the
    /// lock to the (unpolled) work future.
    #[tokio::test]
    async fn shared_lock_does_not_starve_work_behind_the_heartbeat() {
        let lock = Arc::new(tokio::sync::Mutex::new(()));
        let guard = lock.clone().lock_owned().await;

        let work_lock = lock.clone();
        let work = async move {
            let _guard = work_lock.lock().await;
            7
        };
        let heartbeat_lock = lock.clone();
        let heartbeat = async move {
            loop {
                let _guard = heartbeat_lock.lock().await;
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            drop(guard);
        });

        let result = tokio::time::timeout(Duration::from_secs(2), run_with_lease(work, heartbeat))
            .await
            .expect("heartbeat must not block work on a shared lock");
        assert_eq!(result, LeaseRun::Completed(7));
    }

    #[tokio::test]
    async fn stale_worker_unknown_fallback_is_a_noop() {
        let fixture = fixture(Some("done")).await;
        let worker_a = fixture
            .compliance
            .claim_next_finalize_job()
            .await
            .unwrap()
            .expect("fixture job must be claimable");
        fixture
            .compliance
            .reap_stale_finalize_jobs(chrono::Duration::zero())
            .await
            .unwrap();
        let worker_b = fixture
            .compliance
            .claim_next_finalize_job()
            .await
            .unwrap()
            .expect("replacement worker must claim the job");
        let token_b = worker_b.lease_token.clone().unwrap();

        finish_after_unknown(
            fixture.compliance.as_ref(),
            &worker_a,
            JobLease {
                job_id: worker_a.id,
                lease_token: worker_a.lease_token.as_deref().unwrap(),
            },
            "stale fallback",
        )
        .await
        .unwrap();

        assert_eq!(
            fixture
                .compliance
                .get_report("inject-1")
                .await
                .unwrap()
                .pending,
            1,
            "the stale fallback must not close the replacement's pending row"
        );
        assert_eq!(
            fixture
                .compliance
                .complete_finalize_job(worker_b.id, &token_b, None)
                .await
                .unwrap(),
            Some(memvault_core::compliance::FinalizeJobStatus::Queued)
        );
    }

    #[tokio::test]
    async fn idle_worker_returns_false() {
        let fixture = fixture(Some("done")).await;
        assert!(process(&fixture, None, 1_000).await);
        assert!(!process(&fixture, None, 1_000).await);
    }
}
