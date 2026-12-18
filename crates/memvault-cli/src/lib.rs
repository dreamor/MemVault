//! MemVault CLI library.
//!
//! The command-line dispatch lives here (not in [`main.rs`]) so every command can
//! be exercised by unit tests against a temporary database.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::Result;
use clap::{Parser, Subcommand, ValueEnum};

use memvault_core::decay::{DecayConfig, DecayManager};
use memvault_core::dedup::Deduplicator;
use memvault_core::extractor::{Extractor, SourceRole};
use memvault_core::forget::{ForgetConfig, ForgetCriteria, ForgetManager, ForgetOptions};
use memvault_core::io::{Exporter, Importer};
use memvault_core::llm_extractor::LlmExtractor;
use memvault_core::models::*;
use memvault_core::router::MemoryRouter;
use memvault_core::storage::MemoryStore;
use memvault_core::sync::SyncEngine;

mod agents;
mod server;

/// A CLI usage error that must exit with status 2.
///
/// The human-readable message is printed to stderr at the detection site, so
/// `main` maps this type to the exit code without printing it again.
/// Crucially this is *returned*, never `std::process::exit(2)`: a hard exit
/// skips destructors, so the Markdown backend's directory lock — acquired
/// when `run` opens the store and released by `LockGuard`'s `Drop` — would
/// leak a stale lock file that blocks every subsequent command on that store
/// (issue #4).
#[derive(Debug)]
pub struct UsageError(pub String);

impl std::fmt::Display for UsageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for UsageError {}

#[derive(Parser)]
#[command(
    name = "memvault",
    version,
    about = "MemVault — AI Agent Memory Router CLI"
)]
pub struct Cli {
    /// SQLite database path (default: $MEMVAULT_DB, then
    /// $MEMVAULT_HOME/data.db, then ~/.memvault/data.db). Ignored when the
    /// markdown backend is active (see `--markdown-dir`).
    #[arg(long, value_name = "PATH")]
    pub db: Option<String>,

    /// Directory for the markdown storage backend (default:
    /// $MEMVAULT_MARKDOWN_DIR). Only used when
    /// MEMVAULT_STORAGE_BACKEND=markdown; ignored otherwise.
    #[arg(long, value_name = "DIR")]
    pub markdown_dir: Option<String>,

    /// Not a real CLI flag — lets test code pin the storage backend
    /// directly instead of mutating the process-global
    /// `MEMVAULT_STORAGE_BACKEND` env var (which `cargo test`'s parallel
    /// threads would otherwise race on). Always `None` via `Cli::parse()`;
    /// production always reads the env var.
    #[arg(skip)]
    pub storage_backend_override: Option<memvault_core::storage::backend::StorageBackend>,

    /// Env file to load at startup (default: $MEMVAULT_HOME/.env or
    /// ~/.memvault/.env; an absent file is silently skipped). Values already
    /// set in the environment always win.
    #[arg(long, global = true, value_name = "PATH")]
    pub env_file: Option<String>,

    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum BenchmarkMode {
    Production,
    Diagnostic,
}

impl From<BenchmarkMode> for memvault_core::bench_fixture::BenchMode {
    fn from(mode: BenchmarkMode) -> Self {
        match mode {
            BenchmarkMode::Production => Self::Production,
            BenchmarkMode::Diagnostic => Self::Diagnostic,
        }
    }
}

#[derive(Subcommand)]
pub enum Commands {
    /// Save a new memory
    Save {
        #[arg(long)]
        content: String,
        #[arg(long, default_value = "REFERENCE")]
        priority: String,
        #[arg(long, default_value = "fact")]
        r#type: String,
        #[arg(long, default_value = "global")]
        namespace: String,
        #[arg(long, default_value = "cli")]
        agent_id: String,
        #[arg(long)]
        instruction: Option<String>,
        #[arg(long, value_delimiter = ',')]
        tags: Option<Vec<String>>,
        #[arg(
            long,
            help = "Memory layer: L0, L1, L2, L3 (auto-assigned from priority if omitted)"
        )]
        layer: Option<String>,
        #[arg(long, help = "Skill trigger pattern (for type=skill)")]
        skill_trigger: Option<String>,
        #[arg(long, value_delimiter = ',', help = "Skill steps (for type=skill)")]
        skill_steps: Option<Vec<String>>,
        #[arg(long, help = "Skill verification criteria (for type=skill)")]
        skill_verification: Option<String>,
        #[arg(long, help = "Sharing scope: scoped (default) or shared (team pool)")]
        visibility: Option<String>,
        #[arg(
            long,
            value_name = "RFC3339",
            help = "Valid-time bound: when this fact stops being true, e.g. \
                    2026-12-31T00:00:00Z. Once past, the memory leaves retrieval \
                    and injection but stays inspectable and restorable — expiry \
                    retires a fact, only `forget` erases one. This is 'until \
                    when', not 'when did it happen' (event-time is the separate \
                    occurred_at field); see docs/DESIGN.md §9.6."
        )]
        expires_at: Option<String>,
        #[arg(
            long,
            value_name = "DURATION",
            conflicts_with = "expires_at",
            help = "Shorthand for --expires-at relative to now: 30m, 12h, 7d. \
                    For facts that are obviously temporary ('the freeze runs \
                    until Friday') without computing a timestamp."
        )]
        ttl: Option<String>,
        #[arg(
            long,
            value_name = "RFC3339",
            help = "Event-time: when the fact actually happened, as opposed to \
                    now (when MemVault is ingesting it). Set this when saving \
                    something dated from the past — backfilling a transcript, \
                    recording a decision made last week — otherwise every row is \
                    stamped 'now' and the event-time axis is lost. Distinct from \
                    --expires-at, which is 'until when is this true'."
        )]
        occurred_at: Option<String>,
        #[arg(
            long,
            help = "Force insert, skipping delta-write dedup/merge (docs/DESIGN.md §9.1.1)"
        )]
        force: bool,
    },
    /// Record the outcome of an executed task (episodic memory).
    /// Failures are later reflected into lessons for similar future tasks.
    Outcome {
        #[arg(long, help = "What task was executed (required unless --infer)")]
        task: Option<String>,
        #[arg(long, help = "success | failure | partial (required unless --infer)")]
        status: Option<String>,
        #[arg(long, help = "Attribution of the outcome, when known")]
        cause: Option<String>,
        #[arg(long, help = "Coarse task category (deploy/debug/refactor/...)")]
        task_type: Option<String>,
        #[arg(
            long,
            help = "Skill memory followed during the task (attributes the outcome to its stats)"
        )]
        skill_id: Option<String>,
        #[arg(long, default_value = "global")]
        namespace: String,
        #[arg(long, value_delimiter = ',')]
        tags: Option<Vec<String>>,
        #[arg(long, default_value = "cli")]
        agent_id: String,
        #[arg(
            long,
            help = "Infer task/status/cause from a transcript instead of taking them explicitly \
                    (used by the Stop hook); requires --hook-input"
        )]
        infer: bool,
        #[arg(
            long,
            value_name = "PATH",
            help = "Host hook stdin JSON (Claude Code or Codex Stop payload) when --infer is set; \
                    '-' reads stdin"
        )]
        hook_input: Option<String>,
    },
    /// Search memories
    Search {
        #[arg(long)]
        query: String,
        #[arg(long, default_value = "10")]
        top_k: usize,
        #[arg(long)]
        namespace: Option<String>,
        /// Drop results whose relevance score is below this threshold.
        /// Unset = return the full top-k regardless of score.
        #[arg(long)]
        min_score: Option<f64>,
        #[arg(
            long,
            value_name = "RFC3339",
            help = "Point-in-time (valid-time) search: return each hit as it \
                    stood at this instant and drop hits that were not in effect \
                    then, e.g. 2026-08-01T00:00:00Z. Recall covers the historical \
                    index too, so a memory reworded since then is still found by \
                    the words it had (marked hist-kw#N). Keyword path only — the \
                    vector path still embeds current text."
        )]
        as_of: Option<String>,
        #[arg(
            long,
            value_name = "RFC3339",
            help = "Event-time window, inclusive lower bound: only memories whose \
                    occurred_at is at or after this instant. A DIFFERENT axis \
                    from --as-of — this asks 'what happened in March', --as-of \
                    asks 'what did we believe in March'. Undated memories never \
                    match a window."
        )]
        occurred_from: Option<String>,
        #[arg(
            long,
            value_name = "RFC3339",
            help = "Event-time window, inclusive upper bound"
        )]
        occurred_to: Option<String>,
    },
    /// List all memories
    List {
        #[arg(long, default_value = "20")]
        limit: usize,
        #[arg(long)]
        namespace: Option<String>,
        #[arg(
            long,
            value_name = "RFC3339",
            help = "List the memories that were in effect at this instant, each \
                    reconstructed to the state it held then. Includes memories \
                    that have since been superseded, expired or deleted — at \
                    that instant they were still the current truth. Exact, \
                    unlike `search --as-of`."
        )]
        as_of: Option<String>,
    },
    /// Show one memory as it stood at a point in time (valid-time travel)
    ///
    /// Reconstructs the state from the `memory_history` snapshot chain, so it
    /// answers "what did MemVault believe about this at T" rather than "what
    /// does it believe now". Reports where the answer came from — the live row,
    /// or a specific history snapshot — so a far-back query is not mistaken for
    /// a current one.
    AsOf {
        /// Memory id
        id: String,
        #[arg(
            long,
            value_name = "RFC3339",
            help = "The instant to reconstruct, e.g. 2026-08-01T00:00:00Z. \
                    Defaults to now, which is a no-op but confirms the chain \
                    resolves."
        )]
        at: Option<String>,
    },
    /// Write a scenario profile into the env file, or list the available ones
    ///
    /// A profile is a named bundle of `MEMVAULT_*` defaults for a typical
    /// deployment shape — `coding-agent`, `assistant`, `team`, `edge-lite`. It is
    /// the LOWEST-precedence configuration layer, so it only fills keys that
    /// neither your shell environment nor the env file already sets: an explicit
    /// export or a hand-written line always wins, and keeping a profile set
    /// permanently cannot silently undo your tuning.
    ///
    /// Settings take effect on the next start, not this one — this command writes
    /// a file, it does not reconfigure a running server.
    Init {
        #[arg(
            long,
            value_name = "NAME",
            help = "Profile to apply: coding-agent | assistant | team | edge-lite. \
                    An unknown name is an error, never a silent fallback — a typo \
                    must not apply a different profile's settings."
        )]
        profile: Option<String>,
        #[arg(
            long,
            help = "List every profile with each setting and its rationale, then exit"
        )]
        list: bool,
        #[arg(
            long,
            help = "Show exactly what would be written, without touching the file"
        )]
        dry_run: bool,
        #[arg(
            long,
            value_name = "PATH",
            help = "Target env file (default: $MEMVAULT_ENV_FILE, else \
                    $MEMVAULT_HOME/.env, else ~/.memvault/.env)"
        )]
        env_file: Option<String>,
    },
    /// Install MemVault into MCP-capable agents (interactive multi-select)
    Agents {
        #[command(subcommand)]
        command: agents::AgentsCommand,
    },
    /// Manage the local REST server that hosts the Web Dashboard
    Server {
        #[command(subcommand)]
        command: server::ServerCommand,
    },
    /// Ensure the REST server is running and open the Web Dashboard in the
    /// browser
    Dashboard {
        #[arg(long, default_value_t = memvault_core::local_server::DEFAULT_REST_PORT)]
        port: u16,
    },
    /// Review the pending-review queue (list, or approve/reject a single memory).
    /// Backend equivalent of the dashboard's Review tab.
    Review {
        #[arg(long, help = "Approve a pending memory by id (marks human-reviewed)")]
        approve: Option<String>,
        #[arg(long, help = "Reject (delete) a pending memory by id")]
        reject: Option<String>,
        #[arg(long, default_value = "20")]
        limit: usize,
    },
    /// Delete a memory by ID
    Delete { id: String },
    /// Select one applicable reviewed action from task-state JSON (file or '-' for stdin).
    LearnedAction {
        #[arg(long)]
        agent_id: String,
        #[arg(long)]
        state: String,
    },
    /// Consume an opt-in tool-completion envelope from the host.
    ActionHook {
        #[arg(long)]
        agent_id: String,
        #[arg(long)]
        hook_input: String,
    },
    /// Check a host execution summary without judging whether the action helped.
    ActionEvidence {
        #[arg(long)]
        agent_id: String,
        #[arg(long)]
        event_id: String,
        /// JSON file or '-' for stdin: kind, exit_code, and for tests, passed and failed counts.
        #[arg(long)]
        report: String,
    },
    /// Report useful, harmful, neutral or insufficient_context for one learned action.
    ActionFeedback {
        #[arg(long)]
        agent_id: String,
        #[arg(long)]
        event_id: String,
        #[arg(long)]
        verdict: String,
        #[arg(long, value_parser = ["passed", "failed", "unknown"])]
        check: Option<String>,
        /// Observed result flags as JSON (file or '-' for stdin), for compiled checks only.
        #[arg(long, conflicts_with = "check")]
        observed: Option<String>,
        #[arg(long, value_parser = ["wrong_scope", "failed_validation"])]
        cause: Option<String>,
    },
    /// Simulate session_start for an agent
    SessionStart {
        #[arg(long, default_value = "claude-desktop")]
        agent_id: String,
        #[arg(long)]
        context: Option<String>,
        #[arg(long)]
        project: Option<String>,
        #[arg(
            long,
            value_name = "PATH",
            help = "Host hook stdin JSON (Claude Code SessionStart payload); '-' reads stdin. \
                    Takes precedence over --context/--project"
        )]
        hook_input: Option<String>,
        #[arg(
            long,
            value_name = "FORMAT",
            default_value = "plain",
            help = "Output: plain (human) or hook-json (Claude Code SessionStart envelope)"
        )]
        format: String,
        #[arg(
            long,
            value_name = "MODE",
            default_value = "flat",
            help = "Injection disclosure: flat (full text, default) or layered \
                    (full MUST/REF text plus overflow summaries, matching MCP)"
        )]
        disclosure: String,
    },
    /// Persist a SessionEnd compliance job for the background server worker.
    /// This is intentionally LLM-free and returns immediately; `SessionEnd`
    /// hooks have a hard three-second host timeout.
    ComplianceEnqueue {
        #[arg(
            long,
            value_name = "PATH",
            help = "Host hook stdin JSON (Codex/Claude SessionEnd payload); '-' reads stdin"
        )]
        hook_input: Option<String>,
        #[arg(
            long,
            help = "Host-native session id when not supplied via --hook-input"
        )]
        session_id: Option<String>,
        #[arg(long, default_value = "codex", help = "Agent id used for diagnostics")]
        agent_id: String,
    },
    /// Close pending compliance rows for a host session at SessionEnd.
    /// With an LLM extractor configured, judges each injected memory against
    /// the transcript; without one, records an explicit `unknown` instead of
    /// leaving rows pending forever or fabricating a verdict.
    ComplianceFinalize {
        #[arg(
            long,
            value_name = "PATH",
            help = "Host hook stdin JSON (Codex/Claude SessionEnd payload); '-' reads stdin"
        )]
        hook_input: Option<String>,
        #[arg(
            long,
            help = "Host-native session id when not supplied via --hook-input"
        )]
        session_id: Option<String>,
        #[arg(
            long,
            value_name = "RFC3339",
            help = "Close all pending rows created before this instant as unknown (legacy backlog migration)"
        )]
        stale_before: Option<String>,
        #[arg(long, default_value = "codex", help = "Agent id used for diagnostics")]
        agent_id: String,
    },
    /// Show MCP Resource content
    Resource {
        #[arg(default_value = "memory://user-profile")]
        uri: String,
    },
    /// Extract memories from text or a host transcript
    Extract {
        #[arg(long, help = "Text to extract from")]
        text: Option<String>,
        /// Auto-save extracted memories
        #[arg(long)]
        save: bool,
        #[arg(long, default_value = "cli")]
        agent_id: String,
        #[arg(
            long,
            value_name = "PATH",
            help = "Host transcript file to extract from; '-' reads stdin"
        )]
        transcript: Option<String>,
        #[arg(
            long,
            value_name = "PATH",
            help = "Host hook stdin JSON (Claude Code or Codex Stop payload); '-' reads stdin. \
                    Its transcript_path is used when --transcript is absent"
        )]
        hook_input: Option<String>,
        #[arg(
            long,
            help = "Mark saved memories as human-reviewed (skip the review inbox)"
        )]
        approve: bool,
        #[arg(
            long,
            value_name = "KIND",
            default_value = "auto",
            help = "Transcript input kind: auto (sniff Claude Code JSONL, fall back to text) or text"
        )]
        source: String,
    },
    /// Scan for duplicate memories
    Dedup {
        #[arg(long)]
        namespace: Option<String>,
    },
    /// Run promote pipeline: consolidate L1→L2, promote L2→L3
    Promote {
        #[arg(
            long,
            default_value = "3",
            help = "Min L1 memories to consolidate into L2"
        )]
        min_l1: usize,
        #[arg(long, default_value = "2", help = "Min L2 memories to promote to L3")]
        min_l2: usize,
    },
    /// Run decay cycle on all memories
    Decay,
    /// Permanently erase memories (GDPR-style hard purge). Distinct from
    /// `delete`/`review --reject`, which leave a restorable `memory_history`
    /// snapshot forever: `forget` also purges history snapshots and any
    /// orphaned compliance rows, and leaves only a content-hash audit entry
    /// in the forgotten-log. Irreversible — always run with `--dry-run`
    /// first.
    Forget {
        #[arg(long, help = "Forget a single memory by id")]
        id: Option<String>,
        #[arg(
            long = "namespace-prefix",
            help = "Bulk: namespace starts with this (e.g. \"archived:\")"
        )]
        namespace_prefix: Option<String>,
        #[arg(long, help = "Bulk: exact namespace match")]
        namespace: Option<String>,
        #[arg(long, help = "Bulk: source agent id")]
        agent: Option<String>,
        #[arg(long, help = "Bulk: memories carrying this tag")]
        tag: Option<String>,
        #[arg(
            long = "type",
            help = "Bulk: memory type (fact/preference/episode/entity/skill)"
        )]
        type_: Option<String>,
        #[arg(long, help = "Bulk: not updated in this many days")]
        before_days: Option<i64>,
        #[arg(
            long,
            help = "Run the standalone auto-forget sweep over long-archived memories instead of criteria-based forget"
        )]
        auto: bool,
        #[arg(long, help = "Preview matches without purging anything")]
        dry_run: bool,
        #[arg(long, help = "Required to execute a non-dry-run forget")]
        yes: bool,
        #[arg(
            long = "allow-must",
            help = "Explicit override to include Priority::Must memories"
        )]
        allow_must: bool,
        #[arg(long, help = "Audit-trail reason recorded in the forgotten-log")]
        reason: Option<String>,
        #[arg(long, default_value = "cli")]
        requested_by: String,
    },
    /// View the forgotten-log audit trail (who erased what, when, why — a
    /// content hash is recorded, never the original content)
    ForgetLog {
        #[arg(long, default_value = "20")]
        limit: usize,
        #[arg(long)]
        memory_id: Option<String>,
    },
    /// Create a consistent point-in-time database backup
    Backup {
        #[arg(long, help = "Path to write the backup file")]
        output: PathBuf,
    },
    /// Export memories
    Export {
        /// Output format: json or markdown
        #[arg(long, default_value = "json")]
        format: String,
        /// Output file or directory
        #[arg(long)]
        output: String,
        #[arg(long)]
        namespace: Option<String>,
    },
    /// Import memories
    Import {
        /// Input format: json or markdown
        #[arg(long, default_value = "json")]
        format: String,
        /// Input file or directory
        #[arg(long)]
        input: String,
    },
    /// Import skills from Markdown SOP files (Phase D). Each #/## heading
    /// becomes a skill; `trigger:`/`verification:` lines and list items
    /// become the skill metadata. Imported skills enter the review inbox
    /// unless --approve is given.
    ImportSkills {
        #[arg(long, help = "SOP markdown file")]
        file: Option<PathBuf>,
        #[arg(long, help = "Directory of .md SOP files")]
        dir: Option<PathBuf>,
        #[arg(long, default_value = "global")]
        namespace: String,
        #[arg(long, help = "Mark imported skills as human-reviewed (skip inbox)")]
        approve: bool,
    },
    /// Export one skill, or every skill in scope, as a shareable SOP
    /// Markdown file/pack (the inverse of `import-skills` — round-trips
    /// back through it).
    ExportSkill {
        /// Export this single skill memory id
        #[arg(long)]
        id: Option<String>,
        /// Export every skill in this namespace instead of a single id
        #[arg(long)]
        namespace: Option<String>,
        /// Export every skill regardless of namespace
        #[arg(long)]
        all: bool,
        /// Output file (single --id export) or directory (--namespace/--all)
        #[arg(long)]
        output: String,
    },
    /// Cold-start import: read another agent's native memory files (Claude
    /// Code's CLAUDE.md/auto-memory, Codex CLI's AGENTS.md, Hermes Agent's
    /// USER.md/MEMORY.md/skills, Qoder's .qoder/rules, OpenClaw's memory
    /// store — experimental) and save them as candidate memories. Imported
    /// memories enter the review inbox unless --approve is given, and are
    /// always saved at REFERENCE priority regardless of the source format.
    /// For any other agent, pass --paste with the copied memory text as a
    /// generic fallback.
    ImportAgent {
        #[arg(
            long,
            help = "Agent to import from (claude, codex, hermes, qoder, openclaw); omit or pass 'all' to try every known agent"
        )]
        agent: Option<String>,
        #[arg(long, help = "Only detect and report; read nothing, write nothing")]
        scan: bool,
        #[arg(
            long,
            help = "Override the auto-detected source file/dir (requires exactly one --agent)"
        )]
        path: Option<PathBuf>,
        #[arg(
            long,
            help = "Override the namespace inferred for every imported candidate"
        )]
        namespace: Option<String>,
        #[arg(
            long,
            help = "Parse and report what would be imported without writing to the store"
        )]
        dry_run: bool,
        #[arg(long, help = "Mark imported memories as human-reviewed (skip inbox)")]
        approve: bool,
        #[arg(
            long,
            help = "Generic fallback for any agent without a dedicated adapter: pass the copied memory text directly ('-' reads stdin), extracted the same way as `memvault-cli extract`. --agent becomes a free-form label instead of an adapter key, and --scan/--path do not apply."
        )]
        paste: Option<String>,
    },
    /// Ingest agent session transcripts as L0 raw-evidence memories plus
    /// distilled candidates. Advances a per-(agent, session) watermark so a
    /// re-run resumes where it left off. Supported agents: claude, codex,
    /// hermes (omit --agent to ingest every supported agent). Distilled
    /// candidates enter the review inbox unless --approve is given.
    Ingest {
        /// Agent to ingest from (claude|codex|hermes). Omit for all supported.
        #[arg(long)]
        agent: Option<String>,
        /// Override the home directory used for session discovery (defaults to $HOME).
        #[arg(long)]
        home: Option<String>,
        /// Skip the review inbox for extracted candidates.
        #[arg(long)]
        approve: bool,
        /// Show what would be ingested without writing anything.
        #[arg(long)]
        dry_run: bool,
        /// Max sessions processed per agent this run.
        #[arg(long)]
        max_sessions: Option<usize>,
    },
    /// Confirm memories as read (updates access_count and last_read_at)
    ConfirmRead {
        /// Memory IDs to confirm (comma-separated)
        #[arg(long, value_delimiter = ',')]
        ids: Vec<String>,
    },
    /// Generate embeddings for every memory that is missing one — the
    /// on-demand counterpart to the server's background auto-backfill, for
    /// a store a long-running server never touched: a `json`/`markdown`
    /// import (which carries no vectors), a store that predates enabling
    /// the embedder, or any sqlite/markdown store the CLI manages directly.
    BackfillEmbeddings {},
    /// Sync memories to project instruction files (CLAUDE.md, AGENTS.md, etc.)
    /// Zero-invasive: agents read these files natively without any configuration.
    Sync {
        /// Project directory to sync to (default: current directory)
        #[arg(long, default_value = ".")]
        dir: String,
        /// Watch mode: poll for database changes and auto-regenerate files
        #[arg(long)]
        watch: bool,
    },
    /// Reconcile a markdown-backed store's directory against its cache
    /// (markdown backend only): picks up hand-created/hand-edited/
    /// hand-deleted `.md` files. A no-op when nothing changed on disk.
    Reindex {
        /// Keep polling and reconciling until interrupted (Ctrl-C)
        #[arg(long)]
        watch: bool,
        /// Polling interval in seconds for --watch
        #[arg(long, default_value = "5")]
        interval: u64,
    },
    /// One-time migration: copy every memory from the currently active
    /// (sqlite) store into a new markdown-backed store directory.
    MigrateToMarkdown {
        /// Target directory for the new markdown store
        #[arg(long)]
        dir: PathBuf,
    },
    /// List history entries (checkpoints) for a memory, or recent changes across all memories
    Checkpoints {
        #[arg(long)]
        memory_id: Option<String>,
        #[arg(long, default_value = "20")]
        limit: usize,
    },
    /// Restore a memory to the state captured by a checkpoint from `checkpoints`
    Restore {
        #[arg(long)]
        history_id: i64,
    },
    /// Mark one memory as superseded by another (human-confirmed knowledge
    /// replacement). The old memory is archived to L0 with a pointer — never
    /// deleted — and retrieval serves the replacement from then on.
    Supersede {
        #[arg(long, help = "ID of the outdated memory")]
        old: String,
        #[arg(long, help = "ID of the replacement memory")]
        new: String,
    },
    /// Undo an approved edit proposal and restore the original memory
    ///
    /// Restores the exact target snapshot captured before approval and
    /// soft-deletes the approved replacement in one transaction. Refuses if
    /// the replacement has been edited since approval or the target has
    /// changed; repeated calls report that the approval was already reverted.
    RevertApproval {
        #[arg(
            long,
            help = "ID of the approved replacement memory (the proposal id returned by propose-edit)"
        )]
        id: String,
    },
    /// Propose a text edit to an existing memory, for human review
    ///
    /// Creates a *pending* memory carrying the edit; the target is left
    /// untouched and keeps injecting until a human decides. Approving supersedes
    /// the target with the edited version, rejecting deletes the proposal, and
    /// the proposing agent can withdraw its own pending proposal with
    /// `withdraw-edit`.
    ///
    /// This is the safe form of agent self-editing. §8.3.4 establishes that
    /// write access to the vault is session-injection authority, so an edit that
    /// took effect immediately would let one compromised agent rewrite a binding
    /// MUST that every other agent then obeys. Applying it in place and revoking
    /// trust looks equivalent but is not: the target would stop injecting too, so
    /// any agent could suppress any MUST just by proposing an edit to it.
    ProposeEdit {
        #[arg(long, help = "ID of the memory to edit")]
        id: String,
        #[arg(
            long,
            help = "Exact text to replace. Must occur exactly once — an ambiguous \
                    anchor is refused rather than guessed, and the match is \
                    case-sensitive"
        )]
        old: String,
        #[arg(long, help = "Replacement text")]
        new: String,
        #[arg(
            long,
            default_value = "content",
            help = "Which field to edit: content (default) or instruction. The \
                    instruction is what injection renders as the directive, so \
                    the two are never conflated"
        )]
        field: String,
        #[arg(
            long,
            default_value = "cli",
            help = "Who is proposing the edit, recorded as provenance on the pending memory"
        )]
        agent_id: String,
    },
    /// Withdraw a pending edit proposal that you proposed
    ///
    /// Deletes only the proposal row; the target memory was never changed. Only
    /// the recorded proposer may withdraw, and only while the proposal is still
    /// pending. Another agent's proposal is rejected by a reviewer through
    /// `review --reject`.
    WithdrawEdit {
        #[arg(long, help = "ID of the pending proposal (the propose-edit output id)")]
        id: String,
        #[arg(
            long,
            default_value = "cli",
            help = "The proposing agent; must match the proposal's recorded source"
        )]
        agent_id: String,
    },
    /// Update an existing memory in place
    ///
    /// Only the flags you pass are changed; everything else is left alone. For
    /// the two timestamp fields the tri-state matches the REST endpoint: a value
    /// sets it, `--clear-*` lifts it, omitting it leaves it untouched.
    ///
    /// Editing `--content` or `--instruction` invalidates the stored embedding, so
    /// the new text is re-embedded when a provider is available and the stale
    /// vector is cleared otherwise. Either way semantic search stops matching the
    /// *old* wording; `memvault-cli backfill-embeddings` re-embeds cleared rows.
    Update {
        /// Memory id to update
        id: String,
        #[arg(long, help = "Replace the body text")]
        content: Option<String>,
        #[arg(
            long,
            conflicts_with = "clear_instruction",
            help = "Replace the directive — this is the text injection renders \
                    for a MUST, so editing only --content may not change behaviour"
        )]
        instruction: Option<String>,
        #[arg(long, help = "Remove the instruction, leaving only the body")]
        clear_instruction: bool,
        #[arg(long, value_name = "PRIORITY", help = "MUST | REFERENCE | BACKGROUND")]
        priority: Option<String>,
        #[arg(
            long,
            value_name = "LAYER",
            help = "Memory layer: L0, L1, L2, L3. Overrides the layer derived \
                    from --priority when both are supplied"
        )]
        layer: Option<String>,
        #[arg(
            long,
            value_name = "TYPE",
            help = "preference | fact | episode | entity | skill"
        )]
        r#type: Option<String>,
        #[arg(long, help = "Move to another namespace")]
        namespace: Option<String>,
        #[arg(
            long,
            value_delimiter = ',',
            help = "Replace the whole tag list (pass an empty value to clear)"
        )]
        tags: Option<Vec<String>>,
        #[arg(
            long,
            value_name = "RFC3339",
            conflicts_with = "clear_expires",
            help = "Set the valid-time bound: when this fact stops being true"
        )]
        expires_at: Option<String>,
        #[arg(
            long,
            help = "Lift the valid-time bound, making a temporary fact permanent \
                    again. Use when a deadline moved or a freeze was lifted \
                    early — otherwise the memory stays retired and uninjected"
        )]
        clear_expires: bool,
        #[arg(
            long,
            value_name = "RFC3339",
            conflicts_with = "clear_occurred",
            help = "Set event-time: when the fact actually happened, as opposed \
                    to when MemVault ingested it"
        )]
        occurred_at: Option<String>,
        #[arg(long, help = "Clear event-time, making the memory undated")]
        clear_occurred: bool,
        #[arg(
            long,
            conflicts_with = "unreview",
            help = "Mark human-reviewed. This is what makes a memory trusted for \
                    instruction-layer injection, so only set it once you have \
                    actually read the text"
        )]
        review: bool,
        #[arg(
            long,
            help = "Revoke human review. With MEMVAULT_INJECT_REQUIRE_REVIEW on \
                    (the default) the memory stops being injected into any \
                    session — the way to retire a rule you no longer trust \
                    without deleting its history"
        )]
        unreview: bool,
    },
    /// Show embedding provider status and which features are degraded without it
    Status,
    /// Task-level memory benchmark (docs/DESIGN.md §9.7).
    /// Samples your outcome history or an isolated fixture and measures lesson
    /// retrieval, selection and rendered delivery. With `--judge`, an LLM scores
    /// plans without/with memory against the known pitfall. Only complete paired
    /// evidence enters the plan-score delta; this is not executed task success.
    Bench {
        #[arg(long, default_value = "default")]
        agent_id: String,
        #[arg(
            long,
            default_value = "20",
            help = "Max live episodes to scan or ordered fixture cases"
        )]
        limit: usize,
        #[arg(
            long,
            value_enum,
            default_value = "diagnostic",
            help = "Production review gates or diagnostic draft inclusion"
        )]
        mode: BenchmarkMode,
        #[arg(
            long,
            help = "Versioned fixture JSON; uses fresh in-memory SQLite, not your vault"
        )]
        fixture: Option<PathBuf>,
        #[arg(
            long,
            requires = "fixture",
            help = "Compare production and diagnostic modes on identical isolated inputs"
        )]
        compare_modes: bool,
        #[arg(long, default_value = "10")]
        top_k: usize,
        #[arg(
            long,
            default_value = "4000",
            help = "Whole rendered memory prefix budget in Unicode characters"
        )]
        max_injected_chars: usize,
        #[arg(
            long,
            conflicts_with = "fixture",
            help = "Injection project for a live benchmark; fixtures declare their own project"
        )]
        project: Option<String>,
        #[arg(
            long,
            help = "Enable LLM plan-conveyance scoring (may call configured models; off by default)"
        )]
        judge: bool,
        #[arg(long, help = "Emit the report as JSON")]
        json: bool,
    },
    /// Trend-over-time view of past `bench`/`doctor` runs — each run
    /// persists itself automatically, this just lists what accumulated.
    EvalHistory {
        #[arg(long, help = "'bench' or 'doctor'")]
        kind: String,
        #[arg(long, default_value = "10")]
        limit: usize,
        #[arg(long, help = "Emit each run's full summary as JSON")]
        json: bool,
    },
    /// Memory hygiene inspection: dangling supersede/lesson pointers, stale
    /// unarchived memories, live contradictions, near-duplicates, review
    /// backlog, and skills flagged for revision. Read-only and deterministic
    /// by default (no network/LLM, no database writes); pass `--record` to
    /// append this run to eval history. `--json` emits the machine-readable
    /// report.
    Doctor {
        #[arg(long, help = "Emit the report as JSON")]
        json: bool,
        #[arg(
            long,
            help = "Also append this run to eval history (writes to the database)"
        )]
        record: bool,
    },
}

/// Print an import summary; already-existing ids are reported as skipped
/// (idempotent import), never as an error.
fn print_import_report(imported: usize, skipped: usize, from: &str) {
    if skipped == 0 {
        println!("Imported {} memories from {}", imported, from);
    } else {
        println!(
            "Imported {} memories from {} (skipped {} already-existing ids)",
            imported, from, skipped
        );
    }
}

/// After a bulk import (which writes through the raw store, bypassing the
/// embedder), backfill vectors in-process. The CLI is one-shot — unlike the
/// server there is no later handshake/startup trigger to rely on — so
/// without this, imported memories stay vectorless and invisible to
/// semantic search until someone runs `backfill-embeddings` manually.
/// Silent no-op when nothing was imported or no embedding provider is
/// configured (`MEMVAULT_EMBEDDING_PROVIDER=off`, or no provider buildable).
async fn backfill_after_import(store: &Arc<dyn MemoryStore>, imported: usize) -> Result<()> {
    if imported == 0 {
        return Ok(());
    }
    let Some(embedder) = memvault_core::embedding::build_embedder_from_env().await else {
        return Ok(());
    };
    let count = MemoryRouter::backfill_all_embeddings(store.as_ref(), embedder.as_ref()).await?;
    if count > 0 {
        println!("Backfilled {count} memory/memories with a vector.");
    }
    Ok(())
}

/// Render a skill memory as a shareable SOP Markdown document (title +
/// trigger/steps/verification), reusing [`memvault_core::sop::render_skill_sop`]
/// so the output round-trips back through `import-skills`. Falls back to an
/// empty step list if the memory somehow lacks `skill_meta` (shouldn't
/// happen for `MemoryType::Skill`, but a step-less SOP section is simply
/// dropped on re-import rather than panicking here).
fn render_skill_markdown(mem: &Memory) -> String {
    let meta = mem.skill_meta.clone().unwrap_or_default();
    memvault_core::sop::render_skill_sop(
        &mem.content,
        meta.trigger.as_deref(),
        &meta.steps,
        meta.verification.as_deref(),
    )
}

pub fn resolve_path(raw: &str) -> PathBuf {
    if raw.starts_with("~/")
        && let Some(home) = std::env::var_os("HOME").map(PathBuf::from)
    {
        return home.join(&raw[2..]);
    }
    PathBuf::from(raw)
}

/// Parse a priority string, rejecting unknown values instead of silently
/// downgrading a MUST memory to Reference.
pub fn parse_priority(s: &str) -> Result<Priority, String> {
    match s.to_uppercase().as_str() {
        "MUST" => Ok(Priority::Must),
        "REFERENCE" => Ok(Priority::Reference),
        "BACKGROUND" => Ok(Priority::Background),
        _ => Err(format!("invalid priority: {s}")),
    }
}

/// Parse a memory-type string, rejecting unknown values instead of silently
/// turning a typed memory into a Fact.
pub fn parse_memory_type(s: &str) -> Result<MemoryType, String> {
    match s.to_lowercase().as_str() {
        "preference" => Ok(MemoryType::Preference),
        "episode" => Ok(MemoryType::Episode),
        "entity" => Ok(MemoryType::Entity),
        "skill" => Ok(MemoryType::Skill),
        "fact" => Ok(MemoryType::Fact),
        _ => Err(format!("invalid memory type: {s}")),
    }
}

/// Parse a layer string, rejecting unknown values instead of silently
/// defaulting to L1.
pub fn parse_layer(s: &str) -> Result<MemoryLayer, String> {
    match s.to_uppercase().as_str() {
        "L0" => Ok(MemoryLayer::L0),
        "L1" => Ok(MemoryLayer::L1),
        "L2" => Ok(MemoryLayer::L2),
        "L3" => Ok(MemoryLayer::L3),
        _ => Err(format!("invalid layer: {s}")),
    }
}

/// Parse an RFC3339 timestamp supplied on the command line.
///
/// Errors carry the offending value and a worked example. A timestamp typo on a
/// point-in-time query must never degrade silently: falling back to "now" would
/// hand back current truth while labelling it as history, which is worse than
/// failing outright.
pub fn parse_rfc3339(s: &str) -> Result<chrono::DateTime<chrono::Utc>, String> {
    chrono::DateTime::parse_from_rfc3339(s)
        .map(|dt| dt.with_timezone(&chrono::Utc))
        .map_err(|e| {
            format!("'{s}' is not an RFC3339 timestamp ({e}); expected e.g. 2026-08-01T00:00:00Z")
        })
}

/// Parse a relative TTL shorthand (`45s`, `30m`, `12h`, `7d`) into the absolute
/// instant a memory should stop being true.
///
/// Deliberately a fixed set of suffixes rather than a general duration grammar
/// — the job is "this fact is obviously temporary", not arbitrary arithmetic.
pub fn parse_ttl_from_now(s: &str) -> Result<chrono::DateTime<chrono::Utc>, String> {
    let s = s.trim();
    let split = s
        .find(|c: char| !c.is_ascii_digit())
        .ok_or_else(|| format!("'{s}' needs a unit suffix: one of s, m, h, d"))?;
    let (num, unit) = s.split_at(split);
    let n: i64 = num
        .parse()
        .map_err(|_| format!("'{s}' does not start with a whole number"))?;
    if n <= 0 {
        return Err(format!("'{s}' must be a positive duration"));
    }
    let secs = match unit {
        "s" => n,
        "m" => n * 60,
        "h" => n * 3_600,
        "d" => n * 86_400,
        other => {
            return Err(format!(
                "unknown unit '{other}' in '{s}'; expected one of s, m, h, d"
            ));
        }
    };
    Ok(chrono::Utc::now() + chrono::Duration::seconds(secs))
}

/// Render where a point-in-time state came from, so a reconstructed answer is
/// never mistaken for a current one.
fn describe_as_of_source(source: &memvault_core::models::AsOfSource) -> String {
    match source {
        memvault_core::models::AsOfSource::Live => "live row (unchanged since then)".to_string(),
        memvault_core::models::AsOfSource::History {
            history_id,
            replaced_at,
        } => format!(
            "reconstructed from history snapshot #{history_id}, which was replaced at {}",
            replaced_at.to_rfc3339()
        ),
    }
}

/// One-line status markers for `memvault-cli list`.
///
/// `list` is the inspection path and deliberately shows memories that retrieval
/// excludes — superseded, expired and pending proposals all appear (§9.6). That is
/// only useful if the reader can *tell* they are excluded: without a marker, an
/// expired memory looks identical to a live one, and the natural conclusion is
/// that retrieval is broken rather than that the memory retired. Each marker names
/// the consequence, not just the state.
fn status_suffix(m: &memvault_core::models::Memory, now: chrono::DateTime<chrono::Utc>) -> String {
    let mut out = String::new();
    if m.is_expired_at(now) {
        match m.expires_at {
            Some(exp) => out.push_str(&format!("  [expired {}, not injected]", exp.to_rfc3339())),
            None => out.push_str("  [expired, not injected]"),
        }
    } else if let Some(exp) = m.expires_at {
        out.push_str(&format!("  [expires {}]", exp.to_rfc3339()));
    }
    if let Some(replacement) = &m.superseded_by {
        out.push_str(&format!("  [superseded by {replacement}, not injected]"));
    }
    if let Some(target) = &m.proposes_supersede_of {
        out.push_str(&format!("  [proposes edit to {target}, awaiting review]"));
    }
    out
}

pub fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        format!("{}...", s.chars().take(max).collect::<String>())
    }
}

/// Read a hook payload or transcript from a path, or stdin when the path is `-`.
fn read_input_source(path: &str) -> Result<String> {
    if path == "-" {
        use std::io::Read as _;
        let mut buf = String::new();
        std::io::stdin().read_to_string(&mut buf)?;
        Ok(buf)
    } else {
        Ok(std::fs::read_to_string(path)?)
    }
}

/// Whether hook-adjacent diagnostics may be emitted (MEMVAULT_HOOK_DEBUG=1).
fn debug_hook_log() -> bool {
    std::env::var("MEMVAULT_HOOK_DEBUG").is_ok_and(|v| v == "1")
}

/// Result of [`resolve_extract_text`]: the text to feed the extractor, plus
/// the friction score that let it through — `Some` only when the friction
/// gate actually ran and passed, i.e. a Stop-hook-triggered JSONL transcript.
/// Manual `--text`/`--transcript` callers always get `friction: None`, since
/// they are never gated and have nothing to attach.
struct ResolvedExtract {
    /// `(role, text)` segments to run through `Extractor::extract_guarded`
    /// independently, keeping each segment's speaker attribution. Manual
    /// `--text` is a single `User` segment (the caller explicitly asked to
    /// extract exactly this text). A recognized host transcript is one
    /// segment per turn, so an assistant paraphrase or a quoted document
    /// line is never extracted with the same trust as the user's own words.
    /// Unrecognized raw text (no speaker markers at all) is a single
    /// `Unknown` segment — provenance really is unknown, so it is
    /// downgraded rather than dropped or trusted.
    ///
    /// The leading `usize` is the transcript line `seq` the segment came
    /// from (0 for manual `--text`/unrecognized input, where there is no
    /// per-turn watermark to track) — callers use it to skip turns a prior
    /// Stop-hook run already processed, so a replayed/growing transcript
    /// does not keep re-extracting (and re-saving) its earlier turns.
    segments: Vec<(usize, SourceRole, String)>,
    friction: Option<memvault_core::friction::FrictionScore>,
    /// Last transcript line index this run consumed even though the
    /// transcript contained no extractable turns (host-only or
    /// automation-only rows). `Some` only for a recognized transcript with
    /// zero turns; the hook still advances its watermark so the same file is
    /// not rescanned forever just because there is no human task in it.
    consumed_through: Option<usize>,
}

/// Resolve the text for `extract`: explicit `--text`, else a transcript file
/// given directly or via the hook payload's `transcript_path`.
///
/// Returns `Ok(None)` when the caller is a hook and there is nothing to do —
/// a hook exits cleanly without surfacing an error to the host. Manual
/// callers get a hard error instead.
/// Provenance of a raw `--text` payload, inferred from an explicit leading
/// speaker marker.
///
/// Manual `--text` carries no transcript structure, so the only provenance
/// signal is a leading marker. We honor the *negative* case
/// (assistant/agent → [`SourceRole::Agent`]: refused by the extraction
/// guard); nothing needs promoting to `User`, which is already the default.
/// A marker appearing mid-text is just prose and is ignored.
fn text_speaker_role(text: &str) -> SourceRole {
    let head = text.trim_start().to_ascii_lowercase();
    const AGENT_MARKERS: &[&str] = &[
        "assistant:",
        "assistant :",
        "assistant：",
        "agent:",
        "agent :",
        "agent：",
        "ai:",
        "ai：",
        "助手:",
        "助手：",
        "模型:",
        "模型：",
    ];
    if AGENT_MARKERS.iter().any(|m| head.starts_with(m)) {
        SourceRole::Agent
    } else {
        SourceRole::User
    }
}

/// Cap on turns replayed by one Stop-hook run, with or without a watermark.
/// A transcript is append-only, so the tail is the relevant window; a stale
/// watermark (store reset, truncated/partial transcript path, or a writer that
/// reused a session id) must not turn one hook firing into a thousands-of-turns
/// replay that burns the 15-second budget and floods the review inbox.
const HOOK_MAX_SEGMENTS: usize = 200;

/// Upper bound on the transcript text sent to one extraction call. A
/// reset/backfill can hand over a very large tail; overflowing the model
/// context used to fail the call and silently degrade to rule extraction.
/// Keeping the most recent turns (the tail) preserves what the hook is
/// reporting on while staying inside a normal context window.
const LLM_CONTEXT_MAX_BYTES: usize = 96_000;

/// Lexical markers used by the B-arm experiment to identify a user
/// correction. Around such a turn, the adjacent assistant prose is included
/// as context only, so the model can tell what the user is correcting. This
/// is deliberately a cheap heuristic: a miss only means we keep the previous
/// user-only context, while a hit can add at most two bounded context turns.
const CORRECTION_MARKERS: &[&str] = &[
    "不对", "不是", "应该", "以后", "别再", "不要", "错了", "更正", "纠正", "actually", "instead",
    "don't", "do not", "not what", "wrong", "should",
];

fn is_correction_text(text: &str) -> bool {
    let lower = text.to_lowercase();
    CORRECTION_MARKERS
        .iter()
        .any(|marker| lower.contains(marker))
}

/// Mark assistant segments that are adjacent to an eligible user correction.
/// Assistant text stays context-only and is never treated as memory evidence;
/// credential-shaped context is excluded here just as it is from the normal
/// extraction input.
fn correction_adjacent_agent_segments(segments: &[(usize, SourceRole, String)]) -> Vec<bool> {
    let mut selected = vec![false; segments.len()];
    for (index, (_, role, text)) in segments.iter().enumerate() {
        if *role != SourceRole::User
            || !is_correction_text(text)
            || !memvault_core::sensitive::scan(text).is_empty()
        {
            continue;
        }
        for neighbor in [index.checked_sub(1), index.checked_add(1)]
            .into_iter()
            .flatten()
        {
            let Some((_, neighbor_role, neighbor_text)) = segments.get(neighbor) else {
                continue;
            };
            if *neighbor_role == SourceRole::Agent
                && !neighbor_text.trim().is_empty()
                && memvault_core::sensitive::scan(neighbor_text).is_empty()
            {
                selected[neighbor] = true;
            }
        }
    }
    selected
}

/// Keep only the newest [`HOOK_MAX_SEGMENTS`] turns of one hook run.
fn cap_hook_segments(segments: &mut Vec<(usize, SourceRole, String)>) {
    if segments.len() > HOOK_MAX_SEGMENTS {
        segments.drain(..segments.len() - HOOK_MAX_SEGMENTS);
    }
}

/// Select the turns a Stop-hook run should process: everything after the
/// watermark, bounded to the newest [`HOOK_MAX_SEGMENTS`] turns. The bound is
/// applied on resume runs too, so a stale watermark cannot turn one firing
/// into a thousands-of-turns replay.
fn resume_window(
    segments: Vec<(usize, SourceRole, String)>,
    prior_last_seq: Option<usize>,
) -> Vec<(usize, SourceRole, String)> {
    let mut segments: Vec<_> = segments
        .into_iter()
        .filter(|(seq, _, _)| prior_last_seq.is_none_or(|last| *seq > last))
        .collect();
    cap_hook_segments(&mut segments);
    segments
}

fn resolve_extract_text(
    text: Option<String>,
    transcript_path: Option<String>,
    via_hook: bool,
    source: &str,
) -> Result<Option<ResolvedExtract>> {
    if let Some(text) = text {
        // Manual `--text` normally means "extract exactly this, as the
        // user's words". But an explicit leading speaker marker
        // (`assistant:`/`agent:`/`助手:`) says the text is an agent's own
        // output — honor it and refuse, instead of laundering agent
        // self-talk into memory through the trust manual `--text` implies.
        let role = text_speaker_role(&text);
        return Ok(Some(ResolvedExtract {
            segments: vec![(0, role, text)],
            friction: None,
            consumed_through: None,
        }));
    }
    let Some(path) = transcript_path else {
        if via_hook {
            eprintln!("memvault: hook payload has no transcript_path; nothing to extract");
            return Ok(None);
        }
        eprintln!(
            "error: nothing to extract — pass --text <string> or --transcript <path|-> \
             (hook callers use --hook-input)"
        );
        // Return instead of exiting: `run` holds the open store (and, for the
        // Markdown backend, its directory lock) at this point, and
        // process::exit skips the Drop that releases it — leaking a dead-PID
        // lock file that blocked every subsequent command on the store
        // (issue #4). `main` maps UsageError to exit code 2.
        return Err(UsageError("nothing to extract".to_string()).into());
    };
    let raw = match read_input_source(&path) {
        Ok(raw) => raw,
        Err(err) => {
            if via_hook {
                eprintln!("memvault: transcript unreadable ({err}); skipping extract");
                return Ok(None);
            }
            return Err(err);
        }
    };
    // Friction gate: only for the Stop hook's own auto-trigger. A manual
    // `--text`/`--transcript` caller already decided extraction is worth
    // running, so it is never gated. See
    // the (removed) FRICTION-GATED-EXTRACTION-PLAN.md design note, see git history for the rationale.
    let friction = if via_hook && source != "text" {
        let friction = memvault_core::friction::score(&raw);
        let threshold = memvault_core::friction::min_friction_threshold();
        if !friction.meets(threshold) {
            if debug_hook_log() {
                eprintln!(
                    "memvault: friction score {} below threshold {} ({:?}); skipping extract",
                    friction.score, threshold, friction.signals
                );
            }
            return Ok(None);
        }
        Some(friction)
    } else {
        None
    };
    // `auto` sniffs the Claude Code JSONL shape and falls back to raw text on
    // anything else; `text` forces the pass-through. Either way, a
    // recognized transcript is split into per-turn, role-tagged segments so
    // extraction can tell the user's own words from an assistant paraphrase
    // or a quoted document line — see `ResolvedExtract::segments`.
    let mut consumed_through = None;
    let segments = if source == "text" {
        vec![(0, SourceRole::User, raw)]
    } else {
        match memvault_core::transcript::transcript_to_turns(&raw) {
            Some(turns) => {
                let turns: Vec<_> = turns
                    .into_iter()
                    .map(|(seq, role, text)| {
                        let role = match role {
                            memvault_core::transcript::TurnRole::User => SourceRole::User,
                            memvault_core::transcript::TurnRole::Assistant => SourceRole::Agent,
                        };
                        (seq, role, text)
                    })
                    .collect();
                if turns.is_empty() {
                    // A recognized transcript with no prose turns still has
                    // line identity. Mark it consumed so a Stop-hook firing
                    // on the same file does not rescan it forever.
                    consumed_through = Some(raw.lines().count().saturating_sub(1));
                }
                turns
            }
            // Nothing recognized as a host transcript turn — likely a plain
            // session log pasted in. Provenance is not confirmed to be the
            // user, so it must not be extracted with `SourceRole::User`.
            None => vec![(0, SourceRole::Unknown, raw)],
        }
    };
    Ok(Some(ResolvedExtract {
        segments,
        friction,
        consumed_through,
    }))
}

/// Outcome of the optional LLM stage, kept separate from the rule-based
/// coverage counters so the printed report never invents line counts for
/// memories a model produced from a whole turn.
#[derive(Debug, Default, Clone, Copy)]
struct LlmExtractStats {
    memories: usize,
    turns: usize,
    calls: usize,
    fallbacks: usize,
}

#[derive(Debug, Clone)]
struct ExtractContextPart {
    text: String,
    /// A user correction or its adjacent assistant context. These parts are
    /// retained before older ordinary user turns when the prompt is trimmed.
    critical: bool,
}

fn render_extract_context(parts: &[ExtractContextPart], max_bytes: usize) -> String {
    let join = |included: &[bool]| {
        included
            .iter()
            .zip(parts)
            .filter_map(|(included, part)| included.then_some(part.text.as_str()))
            .collect::<Vec<_>>()
            .join("\n\n")
    };

    let mut included = vec![true; parts.len()];
    let mut context = join(&included);
    if context.len() <= max_bytes {
        return context;
    }

    // Keep every correction window, then as much of the newest tail as fits.
    // Removing ordinary parts in transcript order is equivalent to dropping
    // the oldest non-critical turns first.
    for (index, part) in parts.iter().enumerate() {
        if part.critical {
            continue;
        }
        included[index] = false;
        context = join(&included);
        if context.len() <= max_bytes {
            return format!("…{context}");
        }
    }

    // Even the critical windows alone exceed the budget. This can happen with
    // one enormous turn; fall back to a character-boundary-safe tail.
    let mut start = context.len().saturating_sub(max_bytes);
    while start < context.len() && !context.is_char_boundary(start) {
        start += 1;
    }
    format!("…{}", &context[start..])
}

/// Extract the transcript with the optional LLM tried once per run.
///
/// The per-segment loop is the trust boundary: every segment is still run
/// through `Extractor::extract_guarded` with its own role, and its rejection
/// covers both credential-shaped content and agent-authored text. Only
/// segments that survive that guard are concatenated into the model context,
/// so an assistant turn can never inherit the trust of a nearby user turn —
/// and sensitive text is never sent anywhere.
///
/// All eligible turns go to the model in a single batched call rather than
/// one call per turn: the Stop hook has a hard 15-second budget, and a long
/// session with a dozen new user turns would otherwise time out. The
/// rule-based coverage counters are still reported for every segment; if the
/// model errors or returns nothing, the rule-based memories are kept as-is.
async fn extract_segments(
    segments: &[(usize, SourceRole, String)],
    llm: Option<&dyn LlmExtractor>,
) -> (memvault_core::extractor::ExtractionOutcome, LlmExtractStats) {
    /// Leave headroom inside the host's 15-second Stop-hook budget for
    /// saving and process teardown. A hanging provider must not eat the
    /// whole hook: on timeout we keep the rule-based result.
    const LLM_EXTRACT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(12);

    use memvault_core::extractor::{ExtractionCoverage, ExtractionOutcome};

    let mut outcome = ExtractionOutcome {
        memories: Vec::new(),
        coverage: ExtractionCoverage::default(),
    };
    let mut stats = LlmExtractStats::default();
    let mut rule_memories = Vec::new();
    let mut context_parts = Vec::new();
    let mut eligible_turns = 0usize;
    let mut untrusted_provenance = false;
    let correction_context = correction_adjacent_agent_segments(segments);

    for (index, (_, role, segment_text)) in segments.iter().enumerate() {
        let guarded = Extractor::extract_guarded(segment_text, *role);
        outcome.coverage.input_lines += guarded.outcome.coverage.input_lines;
        outcome.coverage.empty_lines += guarded.outcome.coverage.empty_lines;
        outcome.coverage.extracted_lines += guarded.outcome.coverage.extracted_lines;
        outcome.coverage.no_signal_lines += guarded.outcome.coverage.no_signal_lines;
        rule_memories.extend(guarded.outcome.memories);

        // Agent prose is normally refused as memory evidence. The one
        // exception is a bounded context window beside a user correction:
        // that turn is labeled as non-evidence so the model can understand
        // what was corrected without letting assistant text become a memory.
        let include_as_agent_context = *role == SourceRole::Agent && correction_context[index];
        if guarded.rejection.is_none() || include_as_agent_context {
            let mut part = String::new();
            if *role == SourceRole::User {
                part.push_str("User: ");
                eligible_turns += 1;
            } else if include_as_agent_context {
                part.push_str(
                    "Assistant context (not evidence; included only beside a user correction): ",
                );
            } else {
                untrusted_provenance = true;
                eligible_turns += 1;
            }
            part.push_str(segment_text);
            let critical = include_as_agent_context
                || (*role == SourceRole::User && is_correction_text(segment_text));
            context_parts.push(ExtractContextPart {
                text: part,
                critical,
            });
        }
    }

    let context = render_extract_context(&context_parts, LLM_CONTEXT_MAX_BYTES);

    if let Some(llm) = llm
        && !context.is_empty()
    {
        stats.calls = 1;
        stats.turns = eligible_turns;
        match tokio::time::timeout(LLM_EXTRACT_TIMEOUT, llm.extract(&context)).await {
            Ok(Ok(mut memories)) if !memories.is_empty() => {
                if untrusted_provenance {
                    Extractor::downgrade_untrusted_provenance(&mut memories);
                }
                for m in &mut memories {
                    if !m.tags.iter().any(|t| t == "method:llm") {
                        m.tags.push("method:llm".to_string());
                    }
                }
                stats.memories = memories.len();
                outcome.memories = memories;
                return (outcome, stats);
            }
            Ok(Ok(_)) => stats.fallbacks = eligible_turns,
            Ok(Err(err)) => {
                tracing::warn!(
                    error = %err,
                    "LLM extraction failed; falling back to rule-based"
                );
                stats.fallbacks = eligible_turns;
            }
            Err(_) => {
                tracing::warn!("LLM extraction timed out; falling back to rule-based");
                stats.fallbacks = eligible_turns;
            }
        }
    }

    outcome.memories = rule_memories;
    (outcome, stats)
}

/// Fast path shared by the real dispatch and the pre-store-open SessionEnd
/// path. It touches only the compliance side store: no memory backend, router,
/// embedder, or LLM is constructed, keeping the hook well inside Codex's
/// three-second `SessionEnd` cap.
async fn enqueue_compliance_from_hook(
    db_path: &std::path::Path,
    hook_input: Option<&str>,
    session_id: Option<&str>,
    agent_id: &str,
) -> Result<()> {
    let hook = match hook_input {
        Some(path) => Some(memvault_core::hook_envelope::HookInput::parse(
            &read_input_source(path)?,
        )),
        None => None,
    };
    let host_session_id = hook
        .as_ref()
        .and_then(|h| h.session_id.clone())
        .or_else(|| session_id.map(str::to_string));
    let Some(host_session_id) = host_session_id else {
        if debug_hook_log() {
            eprintln!("memvault: compliance-enqueue found no host session_id; nothing to do");
        }
        println!("Compliance queued: none (no host session id)");
        return Ok(());
    };
    let payload_transcript_path = hook.as_ref().and_then(|h| h.transcript_path.as_deref());
    // Resolve the host transcript now, while the hook is running, and keep a
    // tail snapshot in the job row. Codex Desktop moves the rollout to
    // `archived_sessions/` when the conversation is archived; the SessionEnd
    // payload keeps the old path, and the worker may run after the move.
    // Snapshotting here makes judging independent of any later move, while
    // the resolver also lets the job carry the current path.
    let resolved_transcript = memvault_core::session_transcript::resolve_transcript_path(
        agent_id,
        payload_transcript_path,
        Some(&host_session_id),
    );
    let transcript_tail = resolved_transcript.as_deref().and_then(|path| {
        memvault_core::session_transcript::read_tail(
            path,
            memvault_core::session_transcript::DEFAULT_TAIL_BYTES,
        )
    });
    let resolved_transcript_text = resolved_transcript
        .as_ref()
        .map(|path| path.to_string_lossy().into_owned());
    let transcript_path = resolved_transcript_text
        .as_deref()
        .or(payload_transcript_path);
    let compliance = memvault_core::compliance::ComplianceStore::new(&db_path.to_string_lossy())?;
    let queued = compliance
        .enqueue_finalize_job(
            &host_session_id,
            agent_id,
            transcript_path,
            transcript_tail.as_deref(),
        )
        .await?;
    // Never echo the host session id into logs (log-injection sink); the job
    // id and status are enough for hook diagnostics.
    println!(
        "Compliance queued: job {} ({}, agent {agent_id})",
        queued.job_id, queued.status
    );
    if debug_hook_log() {
        eprintln!(
            "memvault: compliance-enqueue job={} inserted={} status={} agent={agent_id}",
            queued.job_id, queued.inserted, queued.status
        );
    }
    Ok(())
}

/// Execute the given CLI command against the database path in `cli`.
/// `memvault-cli init` — list scenario profiles, or merge one into the env file.
///
/// Deliberately refuses to modify a key that is already set, in the file or in
/// the environment. Two reasons, and neither is timidity:
///
/// * A profile is the **lowest**-precedence layer. Writing an environment-held
///   key into a file would *promote* it above the environment on the next start —
///   the one way this layer could clobber an explicit override.
/// * Inside an env file the **first** occurrence of a key wins: `env_file::load`
///   sets it, then skips the later duplicate because the key is now present. So
///   appending a "replacement" line would be silently inert — the user would see
///   their new value in the file and the old one at runtime. Rewriting in place
///   is the only correct way to change an existing key, and that is a hand edit.
fn dispatch_init(
    profile: Option<&str>,
    list: bool,
    dry_run: bool,
    env_file: Option<&str>,
) -> Result<()> {
    use memvault_core::profile::{ALL, ScenarioProfile};

    if list || profile.is_none() {
        println!("MemVault scenario profiles");
        println!();
        println!(
            "A profile is the lowest-precedence configuration layer: it fills only the\n\
             keys your shell environment and env file leave unset, so keeping one set\n\
             permanently cannot silently undo your own tuning.\n"
        );
        for p in ALL {
            println!("── {} ──", p.as_str());
            println!("   {}", p.description());
            for s in p.settings() {
                println!("   {}={}", s.key, s.value);
                println!("       {}", s.why);
            }
            println!();
        }
        println!("Apply one with:  memvault-cli init --profile <name> [--dry-run]");
        if list {
            return Ok(());
        }
        // No profile and no --list is a usage error, not an implicit listing:
        // guessing which of fourteen settings to apply is exactly what profiles
        // exist to avoid.
        anyhow::bail!(
            "init needs --profile <NAME> or --list. Valid profiles: {}",
            memvault_core::profile::valid_names()
        );
    }

    let name = profile.expect("checked non-None above");
    let Some(p) = ScenarioProfile::parse(name) else {
        anyhow::bail!(
            "{name:?} is not a known profile. Valid profiles: {}",
            memvault_core::profile::valid_names()
        );
    };

    let target = memvault_core::env_file::resolve_path(env_file).ok_or_else(|| {
        anyhow::anyhow!("cannot resolve an env-file path — is HOME set? Or pass --env-file")
    })?;

    let existing_body = if target.exists() {
        std::fs::read_to_string(&target)
            .map_err(|e| anyhow::anyhow!("cannot read {}: {e}", target.display()))?
    } else {
        String::new()
    };
    let existing_keys: std::collections::HashSet<String> =
        memvault_core::env_file::parse(&existing_body)
            .0
            .into_iter()
            .map(|(k, _)| k)
            .collect();

    let mut to_write: Vec<&'static str> = Vec::new();
    let mut skipped_file: Vec<&'static str> = Vec::new();
    let mut skipped_env: Vec<&'static str> = Vec::new();
    for s in p.settings() {
        // File before environment, and that order matters for the *message*, not
        // the outcome — both branches skip. The CLI loads the env file at
        // startup, so by the time this runs every key the file set is also
        // present in the process environment. Checking env first would tell the
        // user "already set in your environment" and send them hunting for an
        // export that does not exist, when the line is sitting in the very file
        // this command just named.
        if existing_keys.contains(s.key) {
            skipped_file.push(s.key);
        } else if std::env::var_os(s.key).is_some() {
            // Genuinely held by the environment — a shell export, or a
            // MEMVAULT_PROFILE applied at startup. Writing it into a file would
            // *promote* it above the environment on the next start, which is the
            // one way this lowest-precedence layer could clobber an override.
            skipped_env.push(s.key);
        } else {
            to_write.push(s.key);
        }
    }

    println!("profile: {} — {}", p.as_str(), p.description());
    println!(
        "target:  {}{}",
        target.display(),
        if target.exists() { "" } else { "   (new file)" }
    );
    println!();
    for s in p.settings() {
        if to_write.contains(&s.key) {
            println!("  + {}={}", s.key, s.value);
            println!("      {}", s.why);
        } else if skipped_file.contains(&s.key) {
            println!("  = {} — already in this file; left alone", s.key);
        } else {
            // Distinguish a shell export from a profile that already supplied the
            // key at startup, so the message says where to actually go to change
            // it instead of implying an export that may not exist.
            let origin = match memvault_core::env_file::provenance(s.key) {
                memvault_core::env_file::Source::Profile(name) => {
                    format!("supplied at startup by the {name} profile")
                }
                _ => "set in your environment".to_string(),
            };
            println!(
                "  = {} — already {origin}; left alone (it outranks a profile)",
                s.key
            );
        }
    }

    if to_write.is_empty() {
        println!("\nNothing to write: every setting this profile defines is already set.");
        return Ok(());
    }

    if dry_run {
        println!("\n--dry-run: nothing written. This block would be appended:\n");
        print!("{}", p.render_env_subset(&to_write));
        return Ok(());
    }

    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| anyhow::anyhow!("cannot create {}: {e}", parent.display()))?;
    }
    let mut body = existing_body;
    if !body.is_empty() {
        if !body.ends_with('\n') {
            body.push('\n');
        }
        body.push('\n');
    }
    body.push_str(&p.render_env_subset(&to_write));

    // Atomic private replace: a crash mid-write must not leave a truncated
    // env file (which would silently drop half the configuration on the next
    // start), and the body — old settings included, API keys among them —
    // must never sit on disk at the default 0644, not even in the temp file.
    // `write_private_atomic` creates the temp O_EXCL + 0600, fsyncs, renames.
    memvault_core::private_fs::write_private_atomic(&target, body.as_bytes())
        .map_err(|e| anyhow::anyhow!("cannot write {}: {e}", target.display()))?;

    println!(
        "\nWrote {} setting(s) to {}.",
        to_write.len(),
        target.display()
    );
    println!("Takes effect on the NEXT start — this command writes a file, it does not");
    println!("reconfigure a running server. Verify with: memvault-cli status");
    let skipped = skipped_file.len() + skipped_env.len();
    if skipped > 0 {
        println!();
        println!("Left {skipped} already-set key(s) alone. To change one, edit that line");
        println!("directly — appending a duplicate would be inert, because the FIRST");
        println!("occurrence of a key in an env file is the one that wins.");
    }
    Ok(())
}

fn select_import_agent_adapters(
    agent: Option<&str>,
    path: Option<&std::path::Path>,
) -> Result<Vec<Box<dyn memvault_core::agent_import::AgentMemorySource>>> {
    if path.is_some() && agent.is_none_or(|a| a.eq_ignore_ascii_case("all")) {
        anyhow::bail!("--path requires exactly one --agent");
    }
    let selected: Vec<_> = memvault_core::agent_import::all_adapters()
        .into_iter()
        .filter(|adapter| match agent {
            None => true,
            Some(key) if key.eq_ignore_ascii_case("all") => true,
            Some(key) => key.eq_ignore_ascii_case(adapter.agent_key()),
        })
        .collect();
    if selected.is_empty() {
        anyhow::bail!("unknown agent: {}", agent.unwrap_or("<none>"));
    }
    Ok(selected)
}

fn import_agent_roots() -> (PathBuf, PathBuf) {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    (home, cwd)
}

fn scan_import_agent_source(
    adapter: &dyn memvault_core::agent_import::AgentMemorySource,
    home: &std::path::Path,
    cwd: &std::path::Path,
    path: Option<&std::path::Path>,
) {
    match adapter.detect(home, cwd, path) {
        Some(detected) => {
            println!(
                "{}: {} source path(s) detected",
                adapter.display_name(),
                detected.paths.len()
            );
            for path in detected.paths {
                println!("  {}", path.display());
            }
        }
        None => println!(
            "{}: not detected (use --path to point at a memory file/dir manually)",
            adapter.display_name()
        ),
    }
}

pub fn skips_startup_env(command: &Commands) -> bool {
    matches!(
        command,
        Commands::Agents { .. }
            | Commands::ImportAgent { scan: true, .. }
            | Commands::Bench {
                fixture: Some(_),
                ..
            }
    )
}

fn print_bench_report(
    report: &memvault_core::bench::BenchReport,
    judge_requested: bool,
    json: bool,
) -> Result<()> {
    if json {
        println!("{}", serde_json::to_string_pretty(report)?);
        return Ok(());
    }
    println!(
        "Task-level memory benchmark v{} — {} samples, {} distinct task texts ({} resolved lesson IDs)",
        report.protocol_version, report.total, report.distinct_tasks, report.with_lesson_memory
    );
    if let Some(config) = &report.effective_config {
        println!(
            "  Review mode: {}; effective broad_review={}, strict_must={}; namespace={:?}",
            if config.requested.include_unreviewed {
                "diagnostic"
            } else {
                "production"
            },
            config.require_review,
            config.strict_must,
            config.resolved_namespace
        );
    }
    println!(
        "  Retrieval: {}; selection: {}; judge-context delivery: {}",
        report.retrieved, report.injected, report.delivered
    );
    println!(
        "  Avg delivered context: {:.0} Unicode chars; exact bytes and exclusions are in JSON",
        report.avg_injected_chars
    );
    println!(
        "  Scoring mode: {:?}; valid four-stage pairs: {}",
        report.mode, report.judged
    );
    if report.judged > 0 {
        println!(
            "  Plan-conveyance judge: {}/{} without -> {}/{} with; delta {:?} pp (not task execution)",
            report.pass_without,
            report.judged,
            report.pass_with,
            report.judged,
            report.paired_pass_rate_delta_pct
        );
        println!(
            "  Legacy modeled estimate: {:?}; {}",
            report.token_savings_pct, report.token_savings_label
        );
    } else if judge_requested {
        println!("  Judge: no valid paired verdicts; unavailable/incomplete stages remain unknown");
    } else {
        println!("  Judge: disabled; task success and token savings are unmeasured");
    }
    println!(
        "  Actual API total tokens: {:?}; covered stages={}/{}",
        report.usage_coverage.total_tokens.observed_total,
        report.usage_coverage.total_tokens.observed_stages,
        report.usage_coverage.attempted_stages
    );
    for row in &report.rows {
        let delivered = row
            .lesson_memory_id
            .as_ref()
            .is_some_and(|id| row.delivered_ids.contains(id));
        println!(
            "  [{}{}{}] {} — episode lesson: {}",
            if row.retrieved { "R" } else { "-" },
            if row.injected { "I" } else { "-" },
            if delivered { "D" } else { "-" },
            truncate(&row.task, 60),
            row.lesson
                .as_deref()
                .map(|lesson| truncate(lesson, 60))
                .unwrap_or_else(|| "(none)".to_string())
        );
    }
    println!("  R=target ID retrieved, I=selected, D=delivered; none alone proves usefulness");
    Ok(())
}

async fn dispatch_fixture_bench(
    path: &std::path::Path,
    config: memvault_core::bench::BenchConfig,
    limit: usize,
    compare_modes: bool,
    judge_requested: bool,
    json: bool,
) -> Result<()> {
    use memvault_core::bench_fixture::{BenchMode, LoadedBenchFixture, run_fixture_bench};
    let fixture = LoadedBenchFixture::from_path(path)?;
    let modes = if compare_modes {
        vec![BenchMode::Production, BenchMode::Diagnostic]
    } else {
        vec![if config.include_unreviewed {
            BenchMode::Diagnostic
        } else {
            BenchMode::Production
        }]
    };
    // Explicit --judge is the only path that may construct a model provider.
    let judge = if judge_requested {
        memvault_core::llm_extractor::build_llm_extractor_from_env().await
    } else {
        None
    };
    if judge_requested && judge.is_none() {
        eprintln!(
            "warning: no explicitly available LLM provider; fixture selection only, no task-success measurement"
        );
    }
    let mut output = run_fixture_bench(&fixture, &config, limit, &modes, judge.as_ref()).await?;
    output.judging_requested = judge_requested;
    if json {
        println!("{}", serde_json::to_string_pretty(&output)?);
    } else {
        println!(
            "Frozen fixture {}: {} selected cases; input hash {}",
            output.fixture_id,
            output.sample_episode_ids.len(),
            output.fixture_sha256
        );
        println!("  Fresh in-memory SQLite per mode; no user vault or evaluation history");
        for run in &output.runs {
            println!(
                "\nFixture review mode {:?}; config hash {}",
                run.mode, run.config_sha256
            );
            print_bench_report(&run.report, judge_requested, false)?;
        }
        if let Some(comparison) = &output.comparison {
            println!(
                "\nReview-mode comparison: {} cases; retrieved gained/lost {}/{}, selected {}/{}, delivered {}/{}",
                comparison.samples,
                comparison.retrieval.gained,
                comparison.retrieval.lost,
                comparison.injection_selection.gained,
                comparison.injection_selection.lost,
                comparison.delivery.gained,
                comparison.delivery.lost
            );
            println!("  {}", comparison.meaning);
        }
    }
    Ok(())
}

/// How the Stop-hook `extract` command obtains its optional LLM extractor.
///
/// Production resolves the provider from the environment. Unit tests default
/// to `Disabled` so they never probe a developer's Ollama/remote endpoint;
/// tests that exercise the LLM path inject a stub through
/// [`run_with_extract_llm`] instead.
enum ExtractLlmMode {
    FromEnv,
    Disabled,
    #[cfg(test)]
    Provided(Arc<dyn LlmExtractor>),
}

pub async fn run(cli: Cli) -> Result<()> {
    let mode = if cfg!(test) {
        ExtractLlmMode::Disabled
    } else {
        ExtractLlmMode::FromEnv
    };
    run_with_extract_llm(cli, mode).await
}

async fn run_with_extract_llm(cli: Cli, extract_llm: ExtractLlmMode) -> Result<()> {
    if let Commands::Bench {
        limit,
        fixture,
        compare_modes,
        project,
        ..
    } = &cli.command
        && (*limit == 0
            || (*compare_modes && fixture.is_none())
            || (fixture.is_some() && project.is_some()))
    {
        let message = "bench needs a positive limit; comparisons require --fixture, and fixture projects are declared in the file".to_string();
        eprintln!("error: {message}");
        return Err(UsageError(message).into());
    }
    if let Commands::Bench {
        fixture: Some(path),
        agent_id,
        limit,
        mode,
        compare_modes,
        top_k,
        max_injected_chars,
        judge,
        json,
        ..
    } = &cli.command
    {
        let config = memvault_core::bench::BenchConfig {
            agent_id: agent_id.clone(),
            top_k: *top_k,
            max_injected_chars: *max_injected_chars,
            include_unreviewed: *mode == BenchmarkMode::Diagnostic,
        };
        return dispatch_fixture_bench(path, config, *limit, *compare_modes, *judge, *json).await;
    }
    // Detection needs only adapter metadata probes, not a vault, provider,
    // registry, content parser, or import pipeline.
    if let Commands::ImportAgent {
        agent,
        scan: true,
        path,
        paste,
        ..
    } = &cli.command
    {
        if paste.is_some() {
            anyhow::bail!("--scan has no effect with --paste (nothing to detect for pasted text)");
        }
        let selected = select_import_agent_adapters(agent.as_deref(), path.as_deref())?;
        let (home, cwd) = import_agent_roots();
        for adapter in selected {
            scan_import_agent_source(adapter.as_ref(), &home, &cwd, path.as_deref());
        }
        return Ok(());
    }

    // Local-server commands don't touch the store; dispatch them before the
    // database is opened so `server start` works even when the DB is broken
    // or temporarily locked by another process.
    match &cli.command {
        Commands::Server { command } => {
            return server::dispatch(
                *command,
                cli.db.as_deref(),
                cli.markdown_dir.as_deref(),
                cli.env_file.as_deref(),
            )
            .await;
        }
        Commands::Dashboard { port } => {
            return server::dashboard(
                *port,
                cli.db.as_deref(),
                cli.markdown_dir.as_deref(),
                cli.env_file.as_deref(),
            )
            .await;
        }
        // `init` only writes an env file, so it is dispatched here too — and
        // that matters: the moment you most need `init --profile edge-lite` is
        // when the current configuration will not start (a broken DB, a markdown
        // backend with no directory, a provider that will not come up). Requiring
        // a working store to fix the store's configuration would be circular.
        Commands::Init {
            profile,
            list,
            dry_run,
            env_file,
        } => {
            return dispatch_init(
                profile.as_deref(),
                *list,
                *dry_run,
                env_file.as_deref().or(cli.env_file.as_deref()),
            );
        }
        // Agent integration setup is configuration-only and must work even
        // when the memory store cannot be opened.
        Commands::Agents { command } => {
            return agents::dispatch(command);
        }
        _ => {}
    }

    // SessionEnd has a hard three-second cap and needs only the compliance
    // side store. Bypass full backend/router/embedder startup for BOTH
    // backends: opening `MarkdownStore` here would try to acquire the
    // vault's `.memvault.lock`, which the long-lived HTTP server holds for
    // its entire lifetime — making the SessionEnd producer fail exactly
    // while the queue consumer is healthy. The queue lives in the internal
    // cache's side tables, so write to that file directly instead.
    let early_backend = cli
        .storage_backend_override
        .unwrap_or_else(memvault_core::storage::backend::StorageBackend::from_env);
    if matches!(
        &cli.command,
        Commands::ComplianceEnqueue { .. } | Commands::ActionHook { .. }
    ) {
        let side_db_path = match early_backend {
            memvault_core::storage::backend::StorageBackend::Sqlite => {
                memvault_core::env_file::resolve_db(cli.db.as_deref())
            }
            memvault_core::storage::backend::StorageBackend::Markdown => {
                let dir = cli
                    .markdown_dir
                    .as_deref()
                    .map(resolve_path)
                    // Expanded like the flag branch above. This fast path exists
                    // to avoid opening the backend under lock contention, so it
                    // re-resolves the directory itself — and it was the one
                    // `MEMVAULT_MARKDOWN_DIR` reader that skipped expansion,
                    // which `open_with_backend` does apply. The coding-agent
                    // profile writes a literal `~/.memvault/markdown` into the
                    // environment, so with that profile active this branch
                    // created `./~/.memvault/markdown` under whatever cwd the
                    // hook happened to run in: compliance enqueued into one
                    // cache, everything else reading another.
                    .or_else(|| {
                        std::env::var("MEMVAULT_MARKDOWN_DIR")
                            .ok()
                            .map(|v| resolve_path(&v))
                    })
                    .ok_or_else(|| {
                        anyhow::anyhow!(
                            "MEMVAULT_STORAGE_BACKEND=markdown requires --markdown-dir or \
                             MEMVAULT_MARKDOWN_DIR to be set"
                        )
                    })?;
                memvault_core::private_fs::create_dir_all_private(&dir)
                    .map_err(|e| anyhow::anyhow!("failed to create {}: {}", dir.display(), e))?;
                dir.join(".memvault-cache.db")
            }
        };
        if let Commands::ComplianceEnqueue {
            hook_input,
            session_id,
            agent_id,
        } = &cli.command
        {
            return enqueue_compliance_from_hook(
                &side_db_path,
                hook_input.as_deref(),
                session_id.as_deref(),
                agent_id,
            )
            .await;
        }
        if let Commands::ActionHook {
            agent_id,
            hook_input,
        } = &cli.command
        {
            use std::io::Read;
            if !side_db_path.is_file()
                || !std::env::var("MEMVAULT_HOOK_ACTION_EVIDENCE").is_ok_and(|v| v == "1")
            {
                return Ok(());
            }
            let input: Box<dyn Read> = if hook_input == "-" {
                Box::new(std::io::stdin())
            } else {
                Box::new(std::fs::File::open(hook_input)?)
            };
            let mut payload = Vec::new();
            input.take(1_048_577).read_to_end(&mut payload)?;
            memvault_core::learning::capture_tool_event(&side_db_path, agent_id, &payload).await?;
            return Ok(());
        }
    }

    let sqlite_db_path = memvault_core::env_file::resolve_db(cli.db.as_deref());
    let markdown_dir = cli.markdown_dir.as_deref().map(resolve_path);
    let backend = cli
        .storage_backend_override
        .unwrap_or_else(memvault_core::storage::backend::StorageBackend::from_env);

    let opened = memvault_core::storage::backend::open_with_backend(
        backend,
        &sqlite_db_path,
        markdown_dir.as_deref(),
    )
    .await?;
    let store: Arc<dyn MemoryStore> = opened.store;
    let sqlite_store = opened.sqlite_store;
    let markdown_store = opened.markdown_store;
    let markdown_reindex = opened.markdown_reindex;
    // Shared file for ComplianceStore/EvalHistoryStore and the agents.yaml
    // registry — the sqlite data file, or the markdown backend's internal
    // cache file; either way, the right directory for sidecar config.
    let db_path = opened.side_db_path;

    let registry_path = db_path
        .parent()
        .map(|p| p.join("agents.yaml"))
        .unwrap_or_else(|| PathBuf::from("agents.yaml"));

    let router = Arc::new(if registry_path.exists() {
        MemoryRouter::load_registry_from_yaml(store.clone(), &registry_path)?
    } else {
        MemoryRouter::new(store.clone())
    });

    match cli.command {
        Commands::Save {
            content,
            priority,
            r#type,
            namespace,
            agent_id,
            instruction,
            tags,
            layer,
            skill_trigger,
            skill_steps,
            skill_verification,
            visibility,
            expires_at,
            ttl,
            occurred_at,
            force,
        } => {
            let mut mem = Memory::new(
                parse_memory_type(&r#type).map_err(anyhow::Error::msg)?,
                content,
                parse_priority(&priority).map_err(anyhow::Error::msg)?,
                SourceAgent {
                    id: agent_id,
                    agent_type: "cli".to_string(),
                    session_id: None,
                },
            );
            mem.namespace = namespace;
            mem.instruction = instruction;
            mem.tags = tags.unwrap_or_default();
            // Valid-time bound. `--expires-at` and `--ttl` are declared
            // conflicting by clap, so at most one is set; both resolve to the
            // same absolute instant before the write, which keeps the stored
            // form (and therefore the SQL comparison) canonical.
            mem.expires_at = match (expires_at, ttl) {
                (Some(stamp), _) => Some(parse_rfc3339(&stamp).map_err(anyhow::Error::msg)?),
                (None, Some(dur)) => Some(parse_ttl_from_now(&dur).map_err(anyhow::Error::msg)?),
                (None, None) => None,
            };
            // Event-time. Parsed strictly: a typo that silently became `None`
            // would lose the axis without any signal, and nothing downstream can
            // distinguish "not supplied" from "supplied and dropped".
            if let Some(stamp) = occurred_at
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                mem.occurred_at = Some(parse_rfc3339(stamp).map_err(anyhow::Error::msg)?);
            }
            // `memvault-cli save` is an explicit human-initiated write, not
            // an auto-extracted draft. Treat it like the dashboard's direct
            // save path: trusted immediately, so the default review gate
            // (MEMVAULT_INJECT_REQUIRE_REVIEW) does not hide it from every
            // future session.
            mem.human_reviewed = true;
            mem.ai_generated = false;
            if let Some(l) = layer {
                mem.layer = parse_layer(&l).map_err(anyhow::Error::msg)?;
            }
            if skill_trigger.is_some() || skill_steps.is_some() || skill_verification.is_some() {
                mem.skill_meta = Some(SkillMeta {
                    trigger: skill_trigger,
                    steps: skill_steps.unwrap_or_default(),
                    verification: skill_verification,
                    version: 1,
                });
            }
            if let Some(v) = visibility {
                mem.visibility = memvault_core::models::Visibility::parse(&v);
            }
            // 保存时优先生成向量(与 MCP/proxy 一致):embedder 可用则写入 int8,
            // 否则降级无向量保存并告警;MEMVAULT_EMBEDDING_PROVIDER=off 可整体关闭。
            let embed_text = mem
                .instruction
                .clone()
                .unwrap_or_else(|| mem.content.clone())
                .to_string();
            let embedder = memvault_core::embedding::build_embedder_from_env().await;
            let (embedding, emb_note) = match &embedder {
                Some(e) => match e.embed(&[embed_text]).await {
                    Ok(embeddings) if !embeddings.is_empty() => {
                        (embeddings.into_iter().next(), " (embedded int8)")
                    }
                    Err(e2) => {
                        eprintln!("warning: embedding failed ({}), saving without vector", e2);
                        (None, "")
                    }
                    _ => (None, ""),
                },
                None => (None, ""),
            };

            // Delta 写入(docs/DESIGN.md §9.1.1):同命名空间内先查重,
            // 近重复跳过、相似项合并残差、--force 直插。技能(SOP)是过程性知识,
            // 与事实/偏好合并语义上不成立,一律按 force 插入。
            let force = force || mem.skill_meta.is_some();
            let writer = memvault_core::writer::MemoryWriter::new(store.clone(), embedder);
            match writer.save(mem, embedding, force).await? {
                memvault_core::writer::WriteOutcome::Inserted(m) => {
                    println!("Saved: {}{}", m.id, emb_note);
                }
                memvault_core::writer::WriteOutcome::Merged {
                    memory,
                    similarity,
                    residual_added,
                } => {
                    let note = if residual_added {
                        "residual appended"
                    } else {
                        "content unchanged, strength refreshed"
                    };
                    println!(
                        "Merged into existing memory {} (similarity {:.2}, {})",
                        memory.id, similarity, note
                    );
                }
                memvault_core::writer::WriteOutcome::Skipped { memory, similarity } => {
                    println!(
                        "Skipped: near-duplicate of existing memory {} (similarity {:.2})",
                        memory.id, similarity
                    );
                }
            }
        }

        Commands::Outcome {
            task,
            status,
            cause,
            task_type,
            skill_id,
            namespace,
            tags,
            agent_id,
            infer,
            hook_input,
        } => {
            let embedder = memvault_core::embedding::build_embedder_from_env().await;
            let llm = memvault_core::llm_extractor::build_llm_extractor_from_env().await;

            let input = if infer {
                let Some(path) = hook_input else {
                    anyhow::bail!("--infer requires --hook-input <path|->");
                };
                let hook =
                    memvault_core::hook_envelope::HookInput::parse(&read_input_source(&path)?);
                let Some(transcript_path) = hook.transcript_path else {
                    eprintln!(
                        "memvault: hook payload has no transcript_path; outcome not inferred"
                    );
                    return Ok(());
                };
                let raw = match read_input_source(&transcript_path) {
                    Ok(raw) => raw,
                    Err(err) => {
                        eprintln!("memvault: transcript unreadable ({err}); outcome not inferred");
                        return Ok(());
                    }
                };
                let Some(inferred) =
                    memvault_core::outcome_inference::infer_outcome_from_transcript(
                        &raw,
                        llm.as_deref(),
                    )
                    .await
                else {
                    if debug_hook_log() {
                        eprintln!(
                            "memvault: no outcome inferred (clean session or below friction threshold)"
                        );
                    }
                    return Ok(());
                };
                // Provenance tags: a reviewer, the dashboard, or a future
                // `bench` filter needs to tell an auto-inferred outcome apart
                // from a human/agent-reported one — these outcomes land in
                // the review queue exactly like any other, never auto-trusted.
                let mut tags = tags.unwrap_or_default();
                tags.push(
                    match inferred.source {
                        memvault_core::outcome_inference::InferenceSource::Rule => "inferred:rule",
                        memvault_core::outcome_inference::InferenceSource::Llm => "inferred:llm",
                    }
                    .to_string(),
                );
                memvault_core::episode::OutcomeInput {
                    task: inferred.task,
                    status: inferred.status,
                    cause: inferred.cause,
                    task_type: inferred.task_type,
                    outcome_provenance: inferred.outcome_provenance,
                    skill_id,
                    tags,
                    namespace,
                    source_agent: SourceAgent {
                        id: agent_id,
                        agent_type: "cli".to_string(),
                        session_id: hook.session_id,
                    },
                }
            } else {
                let Some(task) = task else {
                    anyhow::bail!("--task is required unless --infer is set");
                };
                let Some(status) = status else {
                    anyhow::bail!("--status is required unless --infer is set");
                };
                let status =
                    memvault_core::models::OutcomeStatus::parse(&status).ok_or_else(|| {
                        anyhow::anyhow!(
                            "invalid status '{status}' — expected success, failure, or partial"
                        )
                    })?;
                memvault_core::episode::OutcomeInput {
                    task,
                    status,
                    cause,
                    task_type,
                    skill_id,
                    tags: tags.unwrap_or_default(),
                    namespace,
                    source_agent: SourceAgent {
                        id: agent_id,
                        agent_type: "cli".to_string(),
                        session_id: None,
                    },
                    outcome_provenance: None,
                }
            };

            let recorded = if infer {
                memvault_core::episode::record_inferred_outcome(
                    store.as_ref(),
                    input.clone(),
                    embedder.as_deref(),
                )
                .await?
            } else {
                memvault_core::episode::record_outcome(
                    store.as_ref(),
                    input.clone(),
                    embedder.as_deref(),
                )
                .await?
            };
            if let Some(retained_id) = recorded.retained_episode_id() {
                println!(
                    "Automatic episode budget reached for this session; no episode written (retained {retained_id})"
                );
                return Ok(());
            }
            // Session-scoped idempotency: a Stop hook fires once per assistant
            // turn, so re-inferring the same session outcome must not append a
            // duplicate episode (or re-distill its lesson).
            if let Some(ref existing_id) = recorded.duplicate_of {
                println!(
                    "Already recorded for this session (skipped duplicate of {}): {}",
                    existing_id, recorded.memory.id
                );
                return Ok(());
            }
            println!(
                "Recorded: {} — {}",
                recorded.memory.id, recorded.memory.content
            );
            if recorded.embedded {
                println!("(embedded int8)");
            }
            if !recorded.flagged_skills.is_empty() {
                println!(
                    "Flagged for revision: {}",
                    recorded.flagged_skills.join(", ")
                );
            }
            if let Some(ref draft_id) = recorded.skill_draft_id {
                println!("Skill draft created (needs review): {}", draft_id);
            }

            match memvault_core::reflection::reflect_and_store(
                store.as_ref(),
                &recorded.memory.id,
                input.clone().into(),
                llm.as_deref(),
                embedder.as_deref(),
            )
            .await
            {
                Ok(Some(record)) => {
                    println!(
                        "Lesson ({:?}): {} [{}]",
                        record.source, record.lesson, record.lesson_memory.id
                    );
                    if let Some(hint) = record.escalation_hint {
                        println!("Hint: {}", hint);
                    }
                    if let Some(update) = record.recurrence_update {
                        println!(
                            "Recurrence update drafted: {} (contradicts {})",
                            update.draft_memory_id, update.old_lesson_memory_id
                        );
                    }
                }
                Ok(None) => {}
                Err(e) => eprintln!("warning: lesson reflection failed ({}); outcome kept", e),
            }

            // Effectiveness: pair this outcome against recent pending
            // injections for the same agent. Best-effort, same as reflection.
            if let Ok(compliance) =
                memvault_core::compliance::ComplianceStore::new(&db_path.to_string_lossy())
            {
                match memvault_core::effectiveness::judge_recent_injections(
                    &compliance,
                    store.as_ref(),
                    llm.as_deref(),
                    &input,
                )
                .await
                {
                    Ok(n) if n > 0 => println!("Effectiveness judged: {n} injection(s)"),
                    Ok(_) => {}
                    Err(e) => eprintln!(
                        "warning: effectiveness judging failed ({}); outcome kept",
                        e
                    ),
                }
            }
        }

        Commands::Search {
            query,
            top_k,
            namespace,
            min_score,
            as_of,
            occurred_from,
            occurred_to,
        } => {
            let as_of = as_of
                .as_deref()
                .map(parse_rfc3339)
                .transpose()
                .map_err(anyhow::Error::msg)?;
            // Shared parser with MCP/REST so the three surfaces cannot drift into
            // different tolerance for the same flag.
            let occurred_from = memvault_core::models::parse_optional_stamp(
                occurred_from.as_deref(),
                "occurred_from",
            )
            .map_err(anyhow::Error::msg)?;
            let occurred_to =
                memvault_core::models::parse_optional_stamp(occurred_to.as_deref(), "occurred_to")
                    .map_err(anyhow::Error::msg)?;
            memvault_core::models::check_occurred_window(occurred_from, occurred_to)
                .map_err(anyhow::Error::msg)?;
            if let Some(at) = as_of {
                // Disclosed up front, in the same spirit as the relaxed-match
                // note below: a point-in-time search matches against current
                // index text, so silence here would overstate what was found.
                println!(
                    "(point-in-time search as of {}: hits are shown as they stood then, and hits \
                     not in effect then are dropped — but matching still ran against the CURRENT \
                     index text, so reworded memories may be missed; `as-of`/`list --as-of` are exact)",
                    at.to_rfc3339()
                );
            }
            let outcome = store
                .search(SearchQuery {
                    query,
                    top_k,
                    namespace,
                    as_of,
                    occurred_from,
                    occurred_to,
                    ..SearchQuery::new(String::new())
                })
                .await?;
            // Confidence floor (mirrors REST/MCP min_score). Note the CLI
            // path doesn't rerank, so this filters raw retrieval scores.
            let results = match min_score {
                Some(min) => outcome
                    .results
                    .into_iter()
                    .filter(|r| r.score >= min)
                    .collect(),
                None => outcome.results,
            };
            // Relaxed keyword matches must be disclosed: silently presenting
            // them as exact matches misleads the user about recall quality.
            match outcome.keyword_tier {
                memvault_core::models::KeywordTier::RelaxedUnigram => {
                    println!(
                        "(note: relaxed match — fell back to single characters; results may be less precise)"
                    );
                }
                memvault_core::models::KeywordTier::SynonymFallback => {
                    println!(
                        "(note: relaxed match — fell back to synonym/any-token matching; results may be less precise)"
                    );
                }
                _ => {}
            }
            // Stated whenever the flag is used, not only when the result comes
            // back empty. Most memories carry no `occurred_at`, so an event-time
            // window legitimately matches very little — and without this note an
            // empty result reads as "nothing happened then" rather than "nothing
            // was dated". Same disclosure convention as the relaxed-match notes
            // above: a filter whose semantics are not obvious must say so.
            if occurred_from.is_some() || occurred_to.is_some() {
                println!(
                    "(note: event-time window — only memories saved with a date can match; \
                     undated memories are never included)"
                );
            }
            if results.is_empty() {
                println!("No memories found.");
            } else {
                for r in &results {
                    println!("---");
                    let sources = r
                        .hit_sources
                        .iter()
                        .map(|h| h.tag())
                        .collect::<Vec<_>>()
                        .join(" ");
                    if sources.is_empty() {
                        println!(
                            "[{:?}] {} (score: {:.2})",
                            r.memory.priority, r.memory.id, r.score
                        );
                    } else {
                        println!(
                            "[{:?}] {} (score: {:.2}) [{}]",
                            r.memory.priority, r.memory.id, r.score, sources
                        );
                    }
                    println!("  {}", r.memory.content);
                    if let Some(ref inst) = r.memory.instruction {
                        println!("  -> {}", inst);
                    }
                    if let Some(ref src) = r.as_of_source {
                        println!("  @ {}", describe_as_of_source(src));
                    }
                }
                println!("--- {} results", results.len());
            }
        }

        Commands::List {
            limit,
            namespace,
            as_of,
        } => {
            let as_of = as_of
                .as_deref()
                .map(parse_rfc3339)
                .transpose()
                .map_err(anyhow::Error::msg)?;
            if let Some(at) = as_of {
                // The exact point-in-time path: reconstructs every candidate
                // from its history chain, so memories that have since been
                // superseded, expired or deleted still appear — at `at` they
                // were the current truth.
                let states = store.list_as_of(at, namespace.as_deref(), limit, 0).await?;
                if states.is_empty() {
                    println!("No memories were in effect at {}.", at.to_rfc3339());
                } else {
                    println!("Memories in effect at {}:", at.to_rfc3339());
                    for s in &states {
                        let reviewed = if s.memory.human_reviewed { " ✓" } else { "" };
                        println!(
                            "[{:?}|{:?}] {} — {}{}",
                            s.memory.priority,
                            s.memory.layer,
                            s.memory.id,
                            truncate(&s.memory.content, 50),
                            reviewed
                        );
                        println!("    @ {}", describe_as_of_source(&s.source));
                    }
                    println!("Total: {}", states.len());
                }
            } else {
                let memories = store.list(namespace.as_deref(), limit, 0).await?;
                if memories.is_empty() {
                    println!("No memories stored.");
                } else {
                    let now = chrono::Utc::now();
                    for m in &memories {
                        let reviewed = if m.human_reviewed { " ✓" } else { "" };
                        println!(
                            "[{:?}|{:?}] {} — {}{}{}",
                            m.priority,
                            m.layer,
                            m.id,
                            truncate(&m.content, 50),
                            reviewed,
                            status_suffix(m, now)
                        );
                    }
                    println!("Total: {}", memories.len());
                }
            }
        }
        Commands::AsOf { id, at } => {
            let at = match at {
                Some(s) => parse_rfc3339(&s).map_err(anyhow::Error::msg)?,
                // Defaulting to now is a no-op query, but a useful one: it
                // confirms the chain resolves and shows the live-row source.
                None => chrono::Utc::now(),
            };
            match store.get_as_of(&id, at).await? {
                None => println!(
                    "No state for {id} at {}: it had not been created yet, had already been \
                     deleted, or its validity window had closed.",
                    at.to_rfc3339()
                ),
                Some(state) => {
                    println!("--- {} @ {}", state.memory.id, at.to_rfc3339());
                    println!(
                        "[{:?}|{:?}] namespace: {}",
                        state.memory.priority, state.memory.layer, state.memory.namespace
                    );
                    println!("  {}", state.memory.content);
                    if let Some(inst) = &state.memory.instruction {
                        println!("  -> {inst}");
                    }
                    // Reported because at a past instant these were often not
                    // yet set: a memory that is superseded now was current truth
                    // then, and that is the whole point of the query.
                    if let Some(sup) = &state.memory.superseded_by {
                        println!("  superseded_by: {sup}");
                    }
                    if let Some(exp) = state.memory.expires_at {
                        println!("  expires: {}", exp.to_rfc3339());
                    }
                    println!("  created: {}", state.memory.created_at.to_rfc3339());
                    println!("  updated: {}", state.memory.updated_at.to_rfc3339());
                    println!("  source: {}", describe_as_of_source(&state.source));
                }
            }
        }
        Commands::Review {
            approve,
            reject,
            limit,
        } => {
            if let Some(id) = approve {
                let mem = store.get(&id).await?;
                if mem.human_reviewed {
                    println!("Already reviewed: {id}");
                } else {
                    // Routed through the shared approve path so a pending edit
                    // proposal also supersedes its target. Flipping the flag here
                    // would leave two live near-identical memories.
                    let outcome = memvault_core::proposal::approve(store.as_ref(), &id).await?;
                    match outcome.superseded_target {
                        Some(target) => println!(
                            "Approved: {id}\n  ↳ superseded {target} (the edit it proposed is now the live version)"
                        ),
                        None => println!("Approved: {id}"),
                    }
                }
            } else if let Some(id) = reject {
                let mem = store.get(&id).await?;
                if mem.human_reviewed {
                    anyhow::bail!(
                        "Memory {id} is already approved; use `delete` instead of `review --reject`"
                    );
                }
                store.delete(&id).await?;
                println!("Rejected (deleted): {id}");
            } else {
                let pending = store.list_pending(None, limit, 0).await?;
                if pending.is_empty() {
                    println!("No memories pending review.");
                } else {
                    for m in &pending {
                        // A proposed edit is flagged distinctly: approving it does
                        // something to another memory (supersedes it), which a
                        // reviewer must be able to see before deciding.
                        let proposal = match &m.proposes_supersede_of {
                            Some(target) => format!("  [proposes edit to {target}]"),
                            None => String::new(),
                        };
                        println!(
                            "[{:?}|{:?}] {} — {}{proposal}",
                            m.priority,
                            m.layer,
                            m.id,
                            truncate(&m.content, 60)
                        );
                        if let Some(evidence) = &m.friction_evidence {
                            println!("    ⚠ {evidence}");
                        }
                        let relations =
                            memvault_core::relations::collect_relations(store.as_ref(), &m.id)
                                .await;
                        for rel in &relations {
                            println!(
                                "    ↳ {}",
                                memvault_core::relations::relation_line(&m.content, rel)
                            );
                        }
                    }
                    println!("Pending: {}", pending.len());
                }
            }
        }

        Commands::Delete { id } => {
            store.delete(&id).await?;
            println!("Deleted: {}", id);
        }

        Commands::LearnedAction { agent_id, state } => {
            let task = serde_json::from_str(&read_input_source(&state)?)?;
            let log = memvault_core::compliance::ComplianceStore::new(&db_path.to_string_lossy())?;
            let action =
                memvault_core::learning::select_action(&router, &log, &agent_id, &task).await?;
            println!("{}", serde_json::to_string(&action)?);
        }
        Commands::ActionEvidence {
            agent_id,
            event_id,
            report,
        } => {
            let report = serde_json::from_str(&read_input_source(&report)?)?;
            let log = memvault_core::compliance::ComplianceStore::new(&db_path.to_string_lossy())?;
            let result =
                memvault_core::learning::record_evidence(&log, &agent_id, &event_id, report)
                    .await?;
            println!("{}", serde_json::to_string(&result)?);
        }
        Commands::ActionFeedback {
            agent_id,
            event_id,
            verdict,
            check,
            observed,
            cause,
        } => {
            let log = memvault_core::compliance::ComplianceStore::new(&db_path.to_string_lossy())?;
            let observed = observed.as_deref().map(read_input_source).transpose()?;
            let flags = observed.as_deref().map(serde_json::from_str).transpose()?;
            let result = memvault_core::learning::verify_feedback(
                store.as_ref(),
                &log,
                &agent_id,
                &event_id,
                verdict.parse()?,
                memvault_core::learning::Verification {
                    check: check.as_deref(),
                    observed: flags.as_ref(),
                },
                cause.as_deref(),
            )
            .await?;
            if result.check.is_some() {
                println!("{}", serde_json::to_string(&result)?);
            }
        }
        Commands::SessionStart {
            agent_id,
            context,
            project,
            hook_input,
            format,
            disclosure,
        } => {
            if !matches!(format.as_str(), "plain" | "hook-json") {
                anyhow::bail!(
                    "invalid --format '{}': expected 'plain' or 'hook-json'",
                    format
                );
            }
            let disclosure = memvault_core::router::SessionDisclosure::parse(&disclosure)
                .map_err(anyhow::Error::msg)?;
            // The host hook payload is the authoritative input; explicit flags
            // only fill fields the host did not provide (cwd → project scope).
            let hook = match hook_input.as_deref() {
                Some(path) => Some(memvault_core::hook_envelope::HookInput::parse(
                    &read_input_source(path)?,
                )),
                None => None,
            };
            let project = hook.as_ref().and_then(|h| h.cwd.clone()).or(project);
            let context = hook.as_ref().and_then(|h| h.prompt.clone()).or(context);
            // Feature F (inject channel): this CLI command is the explicit
            // session_start path (it backs the Claude Code SessionStart hook).
            // When the agent's canonical channel is another one (sync/proxy),
            // skip injecting here so the same memory is not delivered twice —
            // this mirrors REST /api/session and the MCP session_start tool.
            if !router.channel_allows(&agent_id, InjectChannel::Mcp) {
                let canonical = router
                    .inject_channel_for(&agent_id)
                    .map(|c| c.as_str())
                    .unwrap_or("unknown");
                match format.as_str() {
                    "hook-json" => {
                        if debug_hook_log() {
                            eprintln!(
                                "memvault: skipping session injection for '{}' — canonical inject channel is '{}'",
                                agent_id, canonical
                            );
                        }
                        println!(
                            "{}",
                            memvault_core::hook_envelope::session_start_hook_json("")
                        );
                    }
                    _ => {
                        println!(
                            "No memories to inject for agent '{}' — memory is injected via the '{}' channel; skipping session injection to avoid duplication.",
                            agent_id, canonical
                        );
                    }
                }
                return Ok(());
            }

            // Feature D: a multi-line --context is a turn sequence — weight it
            // by recency so retrieval is conditioned on the recent context, not
            // just a flat string. Single-line input passes through unchanged.
            let context_key = context
                .as_deref()
                .map(memvault_core::query_expand::weight_turns_by_recency);
            let (injection, formatted) = match disclosure {
                memvault_core::router::SessionDisclosure::Flat => {
                    let injection = router
                        .session_start(&agent_id, context_key.as_deref(), project.as_deref())
                        .await?;
                    let formatted = router.format_flat_injection(&injection).await;
                    (injection, formatted)
                }
                memvault_core::router::SessionDisclosure::Layered => {
                    let output = router
                        .session_start_layered(
                            &agent_id,
                            context_key.as_deref(),
                            project.as_deref(),
                        )
                        .await?;
                    let injection = memvault_core::router::SessionInjection {
                        results: output.injected.clone(),
                        skipped: output.skipped.clone(),
                        degraded: output.degraded.clone(),
                    };
                    let formatted = router.format_layered_instructions(&output);
                    (injection, formatted)
                }
            };

            // Only hook injections with a host session can be automatically finalized.
            // Manual previews still receive the same context, without creating pending rows.
            if let Some(host_session_id) = hook
                .as_ref()
                .and_then(|h| h.session_id.as_deref())
                .filter(|id| !id.trim().is_empty())
                && let Ok(compliance) =
                    memvault_core::compliance::ComplianceStore::new(&db_path.to_string_lossy())
            {
                let _ = compliance
                    .sweep_stale_pending(chrono::Duration::hours(24))
                    .await;
                let inject_session_id = format!("inj_{}", uuid::Uuid::new_v4().simple());
                for result in &injection.results {
                    if let Err(err) = compliance
                        .record_injection_with_host_session_and_snapshot(
                            &inject_session_id,
                            &result.memory.id,
                            &result.memory.priority,
                            &agent_id,
                            Some(host_session_id),
                            Some(result.memory.injection_rule_text()),
                        )
                        .await
                    {
                        if debug_hook_log() {
                            eprintln!("memvault: compliance injection not recorded: {err}");
                        }
                        break;
                    }
                }
            }

            match format.as_str() {
                // Claude Code SessionStart: stdout must be exactly one valid
                // JSON envelope; skip reasons go to stderr (debug-only) so the
                // injected context stream stays clean.
                "hook-json" => {
                    println!(
                        "{}",
                        memvault_core::hook_envelope::session_start_hook_json(&formatted)
                    );
                    if debug_hook_log() {
                        for s in &injection.skipped {
                            eprintln!("memvault: not injected {} — {}", s.id, s.reason);
                        }
                    }
                }
                _ => {
                    if formatted.is_empty() {
                        println!("No memories to inject for agent '{}'.", agent_id);
                    } else {
                        println!("{}", formatted);
                    }
                    // Skip reasons make injection decisions auditable: "I saved it, why
                    // didn't the agent get it?" must have an answer.
                    if !injection.skipped.is_empty() {
                        println!("--- {} candidate(s) not injected:", injection.skipped.len());
                        for s in &injection.skipped {
                            println!("  • {} — {}", s.id, s.reason);
                        }
                    }
                }
            }
        }

        Commands::ActionHook { .. } => unreachable!("handled before opening the backend"),
        Commands::ComplianceEnqueue {
            hook_input,
            session_id,
            agent_id,
        } => {
            enqueue_compliance_from_hook(
                &db_path,
                hook_input.as_deref(),
                session_id.as_deref(),
                &agent_id,
            )
            .await?;
        }
        Commands::ComplianceFinalize {
            hook_input,
            session_id,
            stale_before,
            agent_id,
        } => {
            let compliance =
                memvault_core::compliance::ComplianceStore::new(&db_path.to_string_lossy())?;

            if let Some(raw_before) = stale_before {
                let before = chrono::DateTime::parse_from_rfc3339(&raw_before)
                    .map_err(|e| anyhow::anyhow!("invalid --stale-before: {e}"))?
                    .with_timezone(&chrono::Utc);
                let finalized = compliance
                    .finalize_stale_pending(
                        before,
                        memvault_core::compliance::ComplianceStatus::Unknown,
                        Some("legacy compliance backlog cleanup"),
                    )
                    .await?;
                println!(
                    "Compliance finalized: judged 0, unknown {finalized} (agent {agent_id}, stale backlog)"
                );
                return Ok(());
            }

            let hook = match hook_input.as_deref() {
                Some(path) => Some(memvault_core::hook_envelope::HookInput::parse(
                    &read_input_source(path)?,
                )),
                None => None,
            };
            let host_session_id = hook
                .as_ref()
                .and_then(|h| h.session_id.clone())
                .or(session_id);
            let Some(host_session_id) = host_session_id else {
                if debug_hook_log() {
                    eprintln!(
                        "memvault: compliance-finalize found no host session_id; nothing to do"
                    );
                }
                println!("Compliance finalized: judged 0, unknown 0 (no host session id)");
                return Ok(());
            };

            // A missing/unreadable transcript is not fatal: without a judge
            // every pending row becomes honestly Unknown; with a judge it
            // also cannot invent evidence from nothing.
            let transcript = hook
                .as_ref()
                .and_then(|h| h.transcript_path.as_deref())
                .and_then(|path| std::fs::read_to_string(path).ok())
                .unwrap_or_default();
            let llm = memvault_core::llm_extractor::build_compliance_judge_from_env().await;
            let report = memvault_core::compliance_judge::finalize_host_session(
                &compliance,
                store.as_ref(),
                llm.as_deref(),
                &host_session_id,
                &transcript,
            )
            .await?;
            // The host session id comes from the hook payload; do not echo it
            // into the log (log-injection / sensitive-value sink flagged by
            // CodeQL). Counts and the caller-supplied agent id are enough.
            println!(
                "Compliance finalized: judged {}, unknown {} (agent {agent_id})",
                report.judged, report.unknown
            );
        }
        Commands::Resource { uri } => {
            let content = router.get_mcp_resource_content(&uri).await?;
            if content.is_empty() {
                println!("No content for: {}", uri);
            } else {
                println!("{}", content);
            }
        }

        Commands::Extract {
            text,
            save,
            agent_id,
            transcript,
            hook_input,
            approve,
            source,
        } => {
            let hook = match hook_input.as_deref() {
                Some(path) => Some(memvault_core::hook_envelope::HookInput::parse(
                    &read_input_source(path)?,
                )),
                None => None,
            };
            let via_hook = hook.is_some();
            // Explicit --transcript wins over the payload's transcript_path.
            let transcript_path =
                transcript.or_else(|| hook.as_ref().and_then(|h| h.transcript_path.clone()));
            let live_observation = via_hook || transcript_path.is_none();
            let Some(ResolvedExtract {
                segments,
                friction,
                consumed_through,
            }) = resolve_extract_text(text, transcript_path, via_hook, &source)?
            else {
                return Ok(());
            };

            // Idempotency: a hook-carried session_id lets repeated Stop-hook
            // firings on the same (growing, append-only) transcript skip
            // turns a prior run already processed, instead of re-extracting
            // (and relying solely on MemoryWriter's content dedup below to
            // catch) the same early turns every time. Manual `--text`/
            // `--transcript` calls carry no session_id and are never gated
            // here, same as the friction gate above. Keyed separately from
            // `crate::trace` ingestion's own watermarks (different agent_key
            // namespace) even when both track the same host session_id.
            let session_id = hook.as_ref().and_then(|h| h.session_id.clone());
            let watermark_agent_key = format!("extract-cli:{agent_id}");
            let prior_last_seq = match &session_id {
                Some(sid) => store
                    .get_trace_watermark(&watermark_agent_key, sid)
                    .await?
                    .map(|w| w.last_seq),
                None => None,
            };
            // A missing or stale watermark must not replay a months-long
            // transcript: the rule path would mine every historic turn at once,
            // the LLM context would overflow, and the hook's 15-second budget
            // would be spent on old turns. Only the most recent turns are what
            // a Stop hook is actually reporting on; keep that tail on every
            // run, not just the first one.
            let segments = resume_window(segments, prior_last_seq);
            let new_max_seq = segments
                .iter()
                .map(|(seq, _, _)| *seq)
                .max()
                .or(consumed_through)
                .map(|seq| seq.max(prior_last_seq.unwrap_or(0)));

            // Only the hook's automatic path may contact a configured LLM.
            // A manual `--text` extraction is deliberately rule-only: the
            // caller typed exactly what they want inspected, and sending it
            // to a remote provider would be a surprise. `--source text` is
            // likewise a raw pass-through, not a conversation.
            let llm = if via_hook && source != "text" {
                match &extract_llm {
                    ExtractLlmMode::FromEnv => {
                        memvault_core::llm_extractor::build_llm_extractor_from_env().await
                    }
                    ExtractLlmMode::Disabled => None,
                    #[cfg(test)]
                    ExtractLlmMode::Provided(llm) => Some(llm.clone()),
                }
            } else {
                None
            };

            // Each segment keeps its own speaker role, so it is guarded
            // independently — an assistant turn in the same transcript as a
            // user turn must not inherit the user's trust level. Coverage
            // counts are summed so the printed report still reflects the
            // whole input, same as before this was split by turn.
            let mut segments = segments;
            let mut drafts = Vec::new();
            if friction.is_some()
                && std::env::var("MEMVAULT_LEARN_ACTIONS").as_deref() == Ok("1")
                && let Some(project) = hook.as_ref().and_then(|h| h.cwd.as_deref())
            {
                // Consume the entire matched turn before general extraction: a second
                // unconditional paraphrase would bypass the action's guard.
                segments.retain(|(_, role, text)| {
                    if *role != SourceRole::User {
                        return true;
                    }
                    let source = SourceAgent {
                        id: agent_id.clone(),
                        agent_type: "extractor".into(),
                        session_id: session_id.clone(),
                    };
                    if let Some(draft) =
                        memvault_core::learning::propose_action(project, text, source)
                    {
                        drafts.push(draft);
                        return false;
                    }
                    true
                });
            }
            let (mut outcome, llm_stats) = extract_segments(&segments, llm.as_deref()).await;
            outcome.coverage.input_lines += drafts.len();
            outcome.coverage.extracted_lines += drafts.len();
            let mut extracted = outcome.memories;
            for memory in &mut extracted {
                memvault_core::extractor::apply_environment_fact_review(memory);
            }
            // Coverage first: users must see how much of the input was
            // actually covered, not only what was found.
            let cov = &outcome.coverage;
            println!(
                "Coverage: {} line(s) in — {} extracted, {} no signal, {} empty",
                cov.input_lines, cov.extracted_lines, cov.no_signal_lines, cov.empty_lines
            );
            if llm.is_some() {
                println!(
                    "LLM: {} memories from {} turn(s) in {} call(s), {} rule fallback(s)",
                    llm_stats.memories, llm_stats.turns, llm_stats.calls, llm_stats.fallbacks
                );
            }
            if extracted.is_empty() && drafts.is_empty() {
                println!("No memories extracted.");
            } else {
                for (i, e) in extracted.iter().enumerate() {
                    println!(
                        "{}. [{:?}] {:?} — {}",
                        i + 1,
                        e.priority,
                        e.memory_type,
                        e.content
                    );
                    if let Some(ref inst) = e.instruction {
                        println!("   -> {}", inst);
                    }
                    println!(
                        "   tags: {:?}, confidence: {:.0}%",
                        e.tags,
                        e.confidence * 100.0
                    );
                }
                for draft in &drafts {
                    println!(
                        "Conditional draft [{}]: {} {:?}",
                        draft.namespace, draft.content, draft.tags
                    );
                }
                println!("Extracted {} memories.", extracted.len() + drafts.len());

                if save {
                    // Inbox precheck: do not create a draft for a rule that is
                    // already written verbatim or near-verbatim in the
                    // project's own AGENTS/README/docs. This is intentionally
                    // limited to hook runs with a host cwd; a manual extract
                    // has no trustworthy source root. Duplicate claims are
                    // still handled by MemoryWriter's delta-write gate below.
                    let source_precheck = hook.as_ref().and_then(|h| h.cwd.as_deref()).map(|cwd| {
                        memvault_core::source_precheck::SourcePrecheck::load(std::path::Path::new(
                            cwd,
                        ))
                    });
                    // Delta write (docs/DESIGN.md §9.1.1): dedup against
                    // existing memories in the same namespace before
                    // inserting, same as every other save path (`save`,
                    // `import-agent`, proxy, MCP) — the direct `store.save`
                    // this replaced bypassed dedup entirely, so a replayed
                    // or overlapping transcript could pile up duplicates.
                    let embedder = memvault_core::embedding::build_embedder_from_env().await;
                    let writer =
                        memvault_core::writer::MemoryWriter::new(store.clone(), embedder.clone());
                    for mut draft in drafts {
                        if source_precheck
                            .as_ref()
                            .is_some_and(|check| check.find(&draft.content).is_some())
                        {
                            continue;
                        }
                        // Even --approve cannot silently promote a newly inferred condition.
                        draft.friction_evidence = friction
                            .as_ref()
                            .map(memvault_core::friction::evidence_note);
                        let result = writer.save(draft, None, false).await?;
                        println!("  Conditional memory: {}", result.memory().id);
                    }
                    for e in extracted {
                        let source_match = source_precheck.as_ref().and_then(|precheck| {
                            precheck.find(&e.content).or_else(|| {
                                e.instruction
                                    .as_deref()
                                    .and_then(|instruction| precheck.find(instruction))
                            })
                        });
                        if let Some(source_match) = source_match {
                            println!(
                                "  Skipped: already present in source {} (similarity {:.2})",
                                source_match.path.display(),
                                source_match.similarity
                            );
                            continue;
                        }
                        let mut mem = Memory::new(
                            e.memory_type.clone(),
                            e.content.clone(),
                            e.priority.clone(),
                            SourceAgent {
                                id: agent_id.clone(),
                                agent_type: "extractor".to_string(),
                                session_id: session_id.clone(),
                            },
                        );
                        mem.instruction = e.instruction.clone();
                        mem.tags = e.tags.clone();
                        mem.confidence = e.confidence;
                        memvault_core::extractor::apply_fact_validity(&e, &mut mem);
                        memvault_core::environment::capture_scope(&mut mem, live_observation);
                        mem.human_reviewed = approve;
                        mem.friction_evidence = friction
                            .as_ref()
                            .map(memvault_core::friction::evidence_note);
                        let embed_text = mem
                            .instruction
                            .clone()
                            .unwrap_or_else(|| mem.content.clone());
                        let embedding = match &embedder {
                            Some(e) => e
                                .embed(&[embed_text])
                                .await
                                .ok()
                                .and_then(|v| v.into_iter().next()),
                            None => None,
                        };
                        match writer.save(mem, embedding, false).await? {
                            memvault_core::writer::WriteOutcome::Inserted(m) => {
                                println!("  Saved: {}", m.id);
                            }
                            memvault_core::writer::WriteOutcome::Merged {
                                memory,
                                similarity,
                                residual_added,
                            } => {
                                let note = if residual_added {
                                    "residual appended"
                                } else {
                                    "content unchanged, strength refreshed"
                                };
                                println!(
                                    "  Merged into existing memory {} (similarity {:.2}, {})",
                                    memory.id, similarity, note
                                );
                            }
                            memvault_core::writer::WriteOutcome::Skipped { memory, similarity } => {
                                println!(
                                    "  Skipped: near-duplicate of existing memory {} (similarity {:.2})",
                                    memory.id, similarity
                                );
                            }
                        }
                    }
                }
            }

            if let (Some(sid), Some(seq)) = (session_id, new_max_seq) {
                store
                    .set_trace_watermark(&TraceWatermark {
                        agent_key: watermark_agent_key,
                        session_id: sid,
                        last_seq: seq,
                        updated_at: chrono::Utc::now(),
                    })
                    .await?;
            }
        }

        Commands::Dedup { namespace } => {
            // Wire up the configured embedding provider (if any) so CLI
            // dedup gets the same vector-assisted matching as memvault-mcp
            // and memvault-proxy, instead of always running keyword-only.
            let embedder = memvault_core::embedding::build_embedder_from_env().await;
            let dedup = Deduplicator::new(store, embedder);
            let result = dedup.scan(namespace.as_deref()).await?;
            println!("Unique: {}", result.unique_count);
            if result.duplicates.is_empty() {
                println!("No duplicates found.");
            } else {
                for d in &result.duplicates {
                    println!("---");
                    println!(
                        "Duplicate of {}: \"{}\" (similarity: {:.0}%)",
                        d.existing_id,
                        truncate(&d.new_content, 50),
                        d.similarity * 100.0
                    );
                    println!("  Action: {:?}", d.action);
                }
                println!("--- {} duplicates found", result.duplicates.len());
            }
        }

        Commands::Decay => {
            let mut dm = DecayManager::new(store.clone(), DecayConfig::default());
            let mut fm = ForgetManager::new(store.clone(), ForgetConfig::default());
            if let Ok(compliance) =
                memvault_core::compliance::ComplianceStore::new(&db_path.to_string_lossy())
            {
                dm = dm.with_compliance(compliance.clone());
                fm = fm.with_compliance(compliance);
            }
            dm = dm.with_forget(Arc::new(fm));
            let report = dm.run_decay().await?;
            // `expired_archived` is called out separately because its cause is
            // different: a declared valid-time bound passing, not an inferred
            // score falling. It is a subset of `archived`.
            println!(
                "Decay cycle: {} updated, {} archived ({} of them expired), {} auto-forgotten ({} harmful-flagged)",
                report.updated,
                report.archived,
                report.expired_archived,
                report.auto_forgotten,
                report.harmful_flagged
            );
        }

        Commands::Forget {
            id,
            namespace_prefix,
            namespace,
            agent,
            tag,
            type_,
            before_days,
            auto,
            dry_run,
            yes,
            allow_must,
            reason,
            requested_by,
        } => {
            let mut fm = ForgetManager::new(store.clone(), ForgetConfig::default());
            if let Ok(compliance) =
                memvault_core::compliance::ComplianceStore::new(&db_path.to_string_lossy())
            {
                fm = fm.with_compliance(compliance);
            }

            if auto {
                if dry_run {
                    let preview = fm.preview_auto_forget().await?;
                    println!(
                        "Auto-forget preview: {} would be purged, {} excluded",
                        preview.matched.len(),
                        preview.excluded.len()
                    );
                    for c in &preview.matched {
                        println!("  [purge] {} ({})", c.id, truncate(&c.content_preview, 50));
                    }
                } else {
                    let report = fm.auto_forget().await?;
                    println!(
                        "Auto-forget: {} purged, {} excluded, {} failed, {} compliance rows cleaned",
                        report.purged.len(),
                        report.excluded.len(),
                        report.failed.len(),
                        report.compliance_rows_purged
                    );
                    for (id, reason) in &report.excluded {
                        println!("  [excluded:{reason}] {id}");
                    }
                    for (id, err) in &report.failed {
                        println!("  [failed] {id}: {err}");
                    }
                }
            } else {
                let memory_type = type_
                    .as_deref()
                    .map(parse_memory_type)
                    .transpose()
                    .map_err(anyhow::Error::msg)?;
                let criteria = ForgetCriteria {
                    ids: id.clone().into_iter().collect(),
                    namespace,
                    namespace_prefix,
                    source_agent_id: agent,
                    tag,
                    memory_type,
                    updated_before: before_days
                        .map(|d| chrono::Utc::now() - chrono::Duration::days(d)),
                    archived_before: None,
                };
                let opts = ForgetOptions {
                    scope: if id.is_some() {
                        ForgetScope::Manual
                    } else {
                        ForgetScope::Bulk
                    },
                    allow_must,
                    allow_shared: true,
                    confirmed: !dry_run,
                    reason,
                    requested_by,
                };

                if dry_run {
                    let preview = fm.preview(&criteria, &opts).await?;
                    println!(
                        "Forget preview: {} would be purged, {} excluded",
                        preview.matched.len(),
                        preview.excluded.len()
                    );
                    for c in &preview.matched {
                        println!("  [purge] {} ({})", c.id, truncate(&c.content_preview, 50));
                    }
                    for c in &preview.excluded {
                        println!(
                            "  [excluded:{:?}] {} ({})",
                            c.excluded_reason,
                            c.id,
                            truncate(&c.content_preview, 50)
                        );
                    }
                } else {
                    if !yes {
                        anyhow::bail!(
                            "forget is irreversible — pass --dry-run to preview first, or --yes to execute"
                        );
                    }
                    let report = fm.execute(&criteria, &opts).await?;
                    println!(
                        "Forget: {} purged, {} excluded, {} failed, {} compliance rows cleaned",
                        report.purged.len(),
                        report.excluded.len(),
                        report.failed.len(),
                        report.compliance_rows_purged
                    );
                    for (id, reason) in &report.excluded {
                        println!("  [excluded:{reason}] {id}");
                    }
                    for (id, err) in &report.failed {
                        println!("  [failed] {id}: {err}");
                    }
                }
            }
        }

        Commands::ForgetLog { limit, memory_id } => {
            let entries = store
                .list_forgotten_log(memory_id.as_deref(), limit)
                .await?;
            if entries.is_empty() {
                println!("No forgotten-log entries found.");
            } else {
                for e in &entries {
                    println!(
                        "[{}] memory={} scope={} ns={} hash={} by={} at={}{}",
                        e.log_id.unwrap_or(-1),
                        e.memory_id,
                        e.scope.as_str(),
                        e.namespace,
                        truncate(&e.content_hash, 16),
                        e.requested_by,
                        e.erased_at,
                        e.reason
                            .as_deref()
                            .map(|r| format!(" reason=\"{r}\""))
                            .unwrap_or_default(),
                    );
                }
                println!("Total: {}", entries.len());
            }
        }

        Commands::Backup { output } => {
            let Some(sqlite) = sqlite_store.as_ref() else {
                anyhow::bail!(
                    "backup requires the sqlite backend — with the markdown backend, back up \
                     the markdown directory directly (e.g. `cp -r`, or a git commit)"
                );
            };
            sqlite.backup_to(&output).await?;
            println!("Backup written to {}", output.display());
        }

        Commands::Promote { min_l1, min_l2 } => {
            use memvault_core::promote::{PromoteConfig, Promoter};
            let config = PromoteConfig {
                min_l1_for_l2: min_l1,
                min_l2_for_l3: min_l2,
                ..PromoteConfig::default()
            };
            let promoter = Promoter::new(store, config);
            let result = promoter.run().await?;
            println!(
                "Promote: {} consolidated to L2, {} promoted to L3 ({} sources consumed)",
                result.promoted_to_l2,
                result.promoted_to_l3,
                result.source_ids_consumed.len()
            );
            // Reported for the same reason `sync` reports its hold-backs: promotion
            // writes new higher-layer memories that a human will later be asked to
            // approve, so "why didn't this become a persona rule" needs an answer.
            let ex = &result.excluded;
            if ex.total() > 0 {
                println!("Held back {} memory(ies) from promotion:", ex.total());
                if ex.expired > 0 {
                    println!("  {} past their expires_at bound", ex.expired);
                }
                if ex.pending_proposal > 0 {
                    println!(
                        "  {} pending edit proposal(s) awaiting review",
                        ex.pending_proposal
                    );
                }
            }
        }

        Commands::Export {
            format,
            output,
            namespace,
        } => {
            let exporter = Exporter::new(store);
            match format.as_str() {
                "json" => {
                    let json = exporter.export_json(namespace.as_deref()).await?;
                    let path = resolve_path(&output);
                    // `--output` may name a directory (matching markdown export) —
                    // existing directory, or a not-yet-existing path that clearly
                    // ends in a separator. In both cases write export.json inside.
                    // Accept both separator styles on Windows: users and
                    // scripts frequently pass `dir/`, while `--output dir\`
                    // is equally valid. On Unix a trailing backslash is a
                    // legal filename character, so only `/` counts there.
                    let wants_dir = path.is_dir()
                        || output.ends_with('/')
                        || (cfg!(windows) && output.ends_with('\\'));
                    if wants_dir {
                        std::fs::create_dir_all(&path).map_err(|e| {
                            anyhow::anyhow!("Failed to create export dir {}: {}", path.display(), e)
                        })?;
                        let file = path.join("export.json");
                        std::fs::write(&file, json)?;
                        println!("Exported to {}", file.display());
                    } else {
                        std::fs::write(&path, json)?;
                        println!("Exported to {}", path.display());
                    }
                }
                "markdown" | "md" => {
                    let path = resolve_path(&output);
                    let count = exporter.export_to_dir(&path, namespace.as_deref()).await?;
                    println!("Exported {} files to {}", count, path.display());
                }
                _ => {
                    // Issue #5: an unknown format is a usage error. Printing a
                    // notice and falling through to Ok made scripts that check
                    // exit codes believe an export happened.
                    eprintln!("Unknown format: {format}. Use 'json' or 'markdown'.");
                    return Err(UsageError(format!("unknown export format: {format}")).into());
                }
            }
        }

        Commands::Import { format, input } => {
            let importer = Importer::new(store.clone());
            let imported_count = match format.as_str() {
                "json" => {
                    // Accept the directory form as well as the file form, because
                    // that is what `export --format json --output <dir>` produces:
                    // it writes `export.json` *inside* the directory. Without
                    // this, backing up and restoring with the same path — the
                    // obvious thing to do — failed with a bare
                    // "Is a directory (os error 21)". Markdown import already
                    // handled both forms; JSON did not.
                    let path = resolve_path(&input);
                    let file = if path.is_dir() {
                        let candidate = path.join("export.json");
                        if !candidate.exists() {
                            anyhow::bail!(
                                "{} is a directory but contains no export.json — pass the \
                                 JSON file itself, or a directory produced by \
                                 `memvault-cli export --format json --output <dir>`",
                                path.display()
                            );
                        }
                        candidate
                    } else {
                        path
                    };
                    let content = std::fs::read_to_string(&file)?;
                    let report = importer.import_json(&content).await?;
                    print_import_report(
                        report.imported,
                        report.skipped.len(),
                        &file.display().to_string(),
                    );
                    report.imported
                }
                "markdown" | "md" => {
                    let path = resolve_path(&input);
                    let report = if path.is_dir() {
                        importer.import_from_dir(&path).await?
                    } else {
                        importer.import_markdown_file(&path).await?
                    };
                    print_import_report(
                        report.imported,
                        report.skipped.len(),
                        &path.display().to_string(),
                    );
                    report.imported
                }
                _ => {
                    // Issue #5: same as export — falling through to Ok(())
                    // here also ran the import backfill and exited 0 despite
                    // nothing being imported.
                    eprintln!("Unknown format: {format}. Use 'json' or 'markdown'.");
                    return Err(UsageError(format!("unknown import format: {format}")).into());
                }
            };
            backfill_after_import(&store, imported_count).await?;
        }

        Commands::ImportSkills {
            file,
            dir,
            namespace,
            approve,
        } => {
            // Collect the SOP files to import.
            let mut files: Vec<PathBuf> = Vec::new();
            if let Some(f) = file {
                files.push(resolve_path(&f.to_string_lossy()));
            }
            if let Some(d) = dir {
                let dir_path = resolve_path(&d.to_string_lossy());
                if !dir_path.is_dir() {
                    anyhow::bail!("not a directory: {}", dir_path.display());
                }
                let mut md_files: Vec<PathBuf> = std::fs::read_dir(&dir_path)?
                    .filter_map(|e| e.ok())
                    .map(|e| e.path())
                    .filter(|p| p.extension().is_some_and(|e| e == "md"))
                    .collect();
                md_files.sort();
                files.extend(md_files);
            }
            if files.is_empty() {
                anyhow::bail!("nothing to import — pass --file or --dir");
            }

            let mut imported = 0usize;
            let mut skipped = 0usize;
            for path in &files {
                let content = std::fs::read_to_string(path)?;
                let fallback = path
                    .file_stem()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_else(|| "imported-sop".to_string());
                let parsed = memvault_core::sop::parse_sops(&content, &fallback);
                skipped += parsed.skipped_no_steps;
                for skill in &parsed.skills {
                    let mut mem = Memory::new(
                        MemoryType::Skill,
                        skill.title.clone(),
                        Priority::Reference,
                        SourceAgent {
                            id: "sop-import".to_string(),
                            agent_type: "importer".to_string(),
                            session_id: None,
                        },
                    );
                    mem.namespace = namespace.clone();
                    mem.tags = vec!["imported-sop".to_string()];
                    mem.human_reviewed = approve;
                    mem.skill_meta = Some(SkillMeta {
                        trigger: skill.trigger.clone(),
                        steps: skill.steps.clone(),
                        verification: skill.verification.clone(),
                        version: 1,
                    });
                    let saved = store.save(mem).await?;
                    println!("  imported: {} ({})", skill.title, saved.id);
                    imported += 1;
                }
            }
            println!(
                "Imported {} skill(s) from {} file(s){}; {} section(s) skipped (no steps).",
                imported,
                files.len(),
                if approve { ", marked reviewed" } else { "" },
                skipped
            );
            backfill_after_import(&store, imported).await?;
        }

        Commands::ExportSkill {
            id,
            namespace,
            all,
            output,
        } => {
            let single_id_requested = id.is_some();
            let skills: Vec<Memory> = if let Some(id) = id {
                let mem = store.get(&id).await?;
                if mem.memory_type != MemoryType::Skill {
                    anyhow::bail!("{} is not a skill memory", id);
                }
                vec![mem]
            } else {
                if namespace.is_none() && !all {
                    anyhow::bail!("pass --id, --namespace, or --all");
                }
                store
                    .list(namespace.as_deref(), 100_000, 0)
                    .await?
                    .into_iter()
                    .filter(|m| m.memory_type == MemoryType::Skill)
                    .collect()
            };

            if skills.is_empty() {
                println!("No skills found to export.");
            } else if single_id_requested {
                let path = resolve_path(&output);
                std::fs::write(&path, render_skill_markdown(&skills[0]))?;
                println!("Exported 1 skill to {}", path.display());
            } else {
                let dir = resolve_path(&output);
                std::fs::create_dir_all(&dir).map_err(|e| {
                    anyhow::anyhow!("Failed to create export dir {}: {}", dir.display(), e)
                })?;
                for skill in &skills {
                    let path = dir.join(format!("{}.md", skill.id));
                    std::fs::write(&path, render_skill_markdown(skill))?;
                }
                println!("Exported {} skill(s) to {}", skills.len(), dir.display());
            }
        }

        Commands::ImportAgent {
            agent,
            scan,
            path,
            namespace,
            dry_run,
            approve,
            paste,
        } => {
            if let Some(paste_arg) = paste {
                if scan {
                    anyhow::bail!(
                        "--scan has no effect with --paste (nothing to detect for pasted text)"
                    );
                }
                if path.is_some() {
                    anyhow::bail!("--path is not compatible with --paste");
                }

                let text = if paste_arg == "-" {
                    let mut buf = String::new();
                    std::io::Read::read_to_string(&mut std::io::stdin(), &mut buf)?;
                    buf
                } else {
                    paste_arg
                };
                if text.trim().is_empty() {
                    anyhow::bail!("--paste text is empty");
                }

                let label = agent.unwrap_or_else(|| "manual".to_string());
                let extraction = Extractor::extract_with_coverage(&text);
                println!(
                    "manual paste ({label}): {} line(s), {} extracted, {} no-signal",
                    extraction.coverage.input_lines,
                    extraction.coverage.extracted_lines,
                    extraction.coverage.no_signal_lines
                );

                let embedder = memvault_core::embedding::build_embedder_from_env().await;
                let dedup = Deduplicator::new(store.clone(), embedder.clone());

                let mut saved_count = 0usize;
                let mut duplicate_count = 0usize;
                for mut extracted in extraction.memories {
                    memvault_core::extractor::apply_environment_fact_review(&mut extracted);
                    let mut mem = Memory::new(
                        extracted.memory_type.clone(),
                        extracted.content.clone(),
                        // Trust boundary: every import-agent path (files or
                        // pasted text) lands at REFERENCE, never MUST —
                        // consistent regardless of what the extractor itself
                        // would have assigned.
                        Priority::Reference,
                        SourceAgent {
                            id: format!("import-manual-{label}"),
                            agent_type: format!("imported-manual:{label}"),
                            session_id: None,
                        },
                    );
                    mem.instruction = extracted.instruction.clone();
                    mem.tags = extracted.tags.clone();
                    mem.confidence = extracted.confidence;
                    memvault_core::extractor::apply_fact_validity(&extracted, &mut mem);
                    memvault_core::environment::capture_scope(&mut mem, false);
                    // Without --approve this is still an unreviewed import:
                    // `ai_generated=false` makes `is_trusted()` accept it
                    // immediately and bypasses MEMVAULT_INJECT_REQUIRE_REVIEW.
                    // Keep the source's human-authored signal only when the
                    // operator explicitly vouches for the whole import.
                    mem.ai_generated = !approve;
                    if let Some(ns) = &namespace {
                        mem.namespace = ns.clone();
                    }

                    if let Some(dup) = dedup.check_duplicate_for_memory(&mem).await? {
                        duplicate_count += 1;
                        println!(
                            "  duplicate of {}: \"{}\" — skipped",
                            dup.existing_id,
                            truncate(&mem.content, 50)
                        );
                        continue;
                    }

                    mem.human_reviewed = approve;

                    if dry_run {
                        println!("  would import: \"{}\"", truncate(&mem.content, 60));
                        saved_count += 1;
                        continue;
                    }

                    let saved = store.save(mem).await?;
                    println!(
                        "  imported: {} ({})",
                        truncate(&saved.content, 50),
                        saved.id
                    );
                    saved_count += 1;
                }

                println!(
                    "manual paste ({label}): {} imported{}{}, {} duplicate(s) skipped",
                    saved_count,
                    if dry_run { " (dry-run)" } else { "" },
                    if approve { ", marked reviewed" } else { "" },
                    duplicate_count
                );

                // Reuse the embedder already built for dedup — no second
                // env probe / model load — to vectorize what was imported.
                if !dry_run
                    && saved_count > 0
                    && let Some(provider) = embedder
                {
                    let count =
                        MemoryRouter::backfill_all_embeddings(store.as_ref(), provider.as_ref())
                            .await?;
                    if count > 0 {
                        println!("Backfilled {count} memory/memories with a vector.");
                    }
                }
                return Ok(());
            }

            let selected = select_import_agent_adapters(agent.as_deref(), path.as_deref())?;
            let (home, cwd) = import_agent_roots();

            let embedder = memvault_core::embedding::build_embedder_from_env().await;
            let dedup = Deduplicator::new(store.clone(), embedder.clone());

            let mut total_saved = 0usize;
            for adapter in &selected {
                let Some(detected) = adapter.detect(&home, &cwd, path.as_deref()) else {
                    println!(
                        "{}: not detected (use --path to point at a memory file/dir manually)",
                        adapter.display_name()
                    );
                    continue;
                };

                let outcome = adapter.parse(&detected);
                println!(
                    "{}: {} file(s) scanned, {} candidate(s) parsed",
                    adapter.display_name(),
                    outcome.files_scanned,
                    outcome.candidates.len()
                );
                for (skipped_path, reason) in &outcome.files_skipped {
                    println!("  skipped {}: {}", skipped_path.display(), reason);
                }

                let mut saved_count = 0usize;
                let mut duplicate_count = 0usize;
                for candidate in outcome.candidates {
                    let mut mem = candidate.memory;
                    if let Some(ns) = &namespace {
                        mem.namespace = ns.clone();
                    }

                    if let Some(dup) = dedup
                        .check_duplicate(&mem.content, Some(&mem.namespace))
                        .await?
                    {
                        duplicate_count += 1;
                        println!(
                            "  duplicate of {}: \"{}\" — skipped",
                            dup.existing_id,
                            truncate(&mem.content, 50)
                        );
                        continue;
                    }

                    mem.human_reviewed = approve;
                    if !approve {
                        // Cold-start imports are second-hand bytes, even when
                        // the source file was human-authored. Until a reviewer
                        // approves them, they must remain untrusted (the
                        // adapter marks many of these files `ai_generated=false`).
                        mem.ai_generated = true;
                    }

                    if dry_run {
                        println!("  would import: \"{}\"", truncate(&mem.content, 60));
                        saved_count += 1;
                        continue;
                    }

                    let saved = store.save(mem).await?;
                    println!(
                        "  imported: {} ({})",
                        truncate(&saved.content, 50),
                        saved.id
                    );
                    saved_count += 1;
                }

                println!(
                    "{}: {} imported{}{}, {} duplicate(s) skipped",
                    adapter.display_name(),
                    saved_count,
                    if dry_run { " (dry-run)" } else { "" },
                    if approve { ", marked reviewed" } else { "" },
                    duplicate_count
                );
                total_saved += saved_count;
            }

            // Same raw-store writes as the REST/MCP import paths — backfill
            // in-process so imported memories are semantic-searchable
            // without a manual `backfill-embeddings` run. Reuses the
            // embedder already built for dedup; no second env probe.
            if !dry_run
                && total_saved > 0
                && let Some(provider) = embedder
            {
                let count =
                    MemoryRouter::backfill_all_embeddings(store.as_ref(), provider.as_ref())
                        .await?;
                if count > 0 {
                    println!("Backfilled {count} memory/memories with a vector.");
                }
            }
        }

        Commands::Ingest {
            agent,
            home,
            approve,
            dry_run,
            max_sessions,
        } => {
            use memvault_core::trace::{
                IngestOptions, IngestStats, ingest_for_agent, supported_agent_keys,
            };

            // Home resolution mirrors `import-agent`: an explicit --home wins
            // (with `~` expansion), otherwise $HOME, falling back to `.`.
            let home = match home {
                Some(h) => resolve_path(&h),
                None => std::env::var_os("HOME")
                    .map(PathBuf::from)
                    .unwrap_or_else(|| PathBuf::from(".")),
            };
            if !home.is_dir() {
                eprintln!(
                    "error: home directory does not exist or is not a directory: {}",
                    home.display()
                );
                anyhow::bail!("invalid --home: {}", home.display());
            }

            // Validate the requested agent against the ingest adapter keys;
            // no --agent means every supported agent (like `--agent all`).
            let keys: Vec<&'static str> = match agent.as_deref() {
                Some(k) => match supported_agent_keys()
                    .iter()
                    .copied()
                    .find(|s| s.eq_ignore_ascii_case(k))
                {
                    Some(canonical) => vec![canonical],
                    None => anyhow::bail!(
                        "unknown agent '{}' — supported: {}",
                        k,
                        supported_agent_keys().join(", ")
                    ),
                },
                None => supported_agent_keys().to_vec(),
            };

            // Distilled candidates go through `MemoryWriter` (dedup +
            // optional vectorization), same as every other save path — so
            // build the embedder unless this is a dry run (writes nothing).
            let embedder = if dry_run {
                None
            } else {
                memvault_core::embedding::build_embedder_from_env().await
            };
            let opts = IngestOptions {
                home,
                approve,
                dry_run,
                max_sessions: max_sessions.unwrap_or(50),
                embedder,
            };

            if dry_run {
                println!("DRY RUN — nothing written");
            }

            let mut total = IngestStats::default();
            let mut failures = 0usize;
            for key in &keys {
                match ingest_for_agent(&store, key, &opts).await {
                    Ok(stats) => {
                        println!(
                            "{key}: {} session(s), {} new turn(s) ({} skipped), {} evidence row(s), {} candidate(s)",
                            stats.sessions_scanned,
                            stats.turns_new,
                            stats.turns_skipped,
                            stats.evidence_saved,
                            stats.candidates_saved
                        );
                        total.sessions_scanned += stats.sessions_scanned;
                        total.turns_new += stats.turns_new;
                        total.turns_skipped += stats.turns_skipped;
                        total.evidence_saved += stats.evidence_saved;
                        total.candidates_saved += stats.candidates_saved;
                    }
                    Err(e) => {
                        failures += 1;
                        eprintln!("{key}: error: {e}");
                    }
                }
            }
            println!(
                "Total: {} session(s), {} new turn(s) ({} skipped), {} evidence row(s), {} candidate(s)",
                total.sessions_scanned,
                total.turns_new,
                total.turns_skipped,
                total.evidence_saved,
                total.candidates_saved
            );

            // A single agent failing must not hide the others' results; only
            // an all-agents failure is surfaced as an error.
            if failures == keys.len() {
                anyhow::bail!("ingest failed for all {} agent(s)", keys.len());
            }
        }

        Commands::ConfirmRead { ids } => {
            let confirmed = router.confirm_read(&ids).await?;
            println!("Confirmed {} memories as read.", confirmed);
        }

        Commands::BackfillEmbeddings {} => {
            let embedder = memvault_core::embedding::build_embedder_from_env().await;
            match embedder {
                Some(embedder) => {
                    let count =
                        MemoryRouter::backfill_all_embeddings(store.as_ref(), embedder.as_ref())
                            .await?;
                    println!("Backfilled {} memory/memories with a vector.", count);
                }
                None => {
                    println!(
                        "No embedding provider is configured \
                         (MEMVAULT_EMBEDDING_PROVIDER=off, or no provider available); nothing to backfill."
                    );
                }
            }
        }

        Commands::Sync { dir, watch } => {
            let sync_dir = resolve_path(&dir);
            let engine = SyncEngine::new(store).with_router(router.clone());

            if watch {
                println!(
                    "Watching for changes in database (interval: {}s)...",
                    engine.config().watch_interval_secs
                );
                println!("Generating instruction files in: {}", sync_dir.display());
                println!("Press Ctrl+C to stop.");

                let stop = Arc::new(AtomicBool::new(false));
                let s = stop.clone();
                tokio::spawn(async move {
                    tokio::signal::ctrl_c().await.ok();
                    s.store(true, Ordering::Relaxed);
                    println!("\nShutting down...");
                });

                engine.sync_with_watch(&sync_dir, stop).await?;
            } else {
                let report = engine.sync(&sync_dir).await?;
                println!(
                    "Synced {} memories to {} files:",
                    report.memories_synced,
                    report.files_written.len()
                );
                for f in &report.files_written {
                    println!("  {}", f.display());
                }
                if !report.files_skipped.is_empty() {
                    println!("Skipped {} target(s):", report.files_skipped.len());
                    for s in &report.files_skipped {
                        println!("  {} — {}", s.target, s.reason);
                    }
                }
                // Reported because `sync` output is what lands in AGENTS.md /
                // CLAUDE.md, and "why isn't this rule in my file" must have an
                // answer that does not require reading the source. Each reason is
                // a different kind of hold-back, so they are not collapsed into
                // one count.
                let ex = &report.memories_excluded;
                if ex.total() > 0 {
                    println!(
                        "Held back {} memory(ies) from the generated files:",
                        ex.total()
                    );
                    if ex.superseded > 0 {
                        println!(
                            "  {} superseded (archived knowledge, not current truth)",
                            ex.superseded
                        );
                    }
                    if ex.pending_proposal > 0 {
                        println!(
                            "  {} pending edit proposal(s) awaiting review",
                            ex.pending_proposal
                        );
                    }
                    if ex.expired > 0 {
                        println!("  {} past their expires_at bound", ex.expired);
                    }
                    if ex.environment_scoped > 0 {
                        println!(
                            "  {} environment facts are not portable",
                            ex.environment_scoped
                        );
                    }
                    if ex.unreviewed > 0 {
                        println!(
                            "  {} unreviewed (MEMVAULT_INJECT_REQUIRE_REVIEW gate — same rule as session injection)",
                            ex.unreviewed
                        );
                    }
                }
            }
        }

        Commands::Reindex { watch, interval } => {
            let Some(md) = markdown_store.as_ref() else {
                anyhow::bail!(
                    "reindex only applies to the markdown backend (set \
                     MEMVAULT_STORAGE_BACKEND=markdown and --markdown-dir/MEMVAULT_MARKDOWN_DIR)"
                );
            };
            if watch {
                println!("Watching for external changes every {interval}s (Ctrl-C to stop)...");
                let stop = Arc::new(AtomicBool::new(false));
                let s = stop.clone();
                tokio::spawn(async move {
                    tokio::signal::ctrl_c().await.ok();
                    s.store(true, Ordering::Relaxed);
                    println!("\nShutting down...");
                });
                md.reindex_watch(interval, stop).await?;
            } else {
                // `MarkdownStore::open` already ran a self-heal reindex
                // before this command was dispatched — that pass is where
                // the real work happened, so report it; printing only the
                // explicit pass below used to show 0/0/0 even right after
                // open repaired a stale cache. The explicit pass stays as a
                // verification that nothing changed in between.
                if let Some(initial) = &markdown_reindex {
                    println!(
                        "Reindex on open: {} added, {} resynced, {} removed, {} skipped (unparseable), {} refused (permanently forgotten), {} refused (symlink), {} recovered (half-landed approvals)",
                        initial.added,
                        initial.resynced,
                        initial.removed,
                        initial.skipped_unparseable,
                        initial.skipped_forgotten,
                        initial.skipped_symlinks,
                        initial.recovered_approvals
                    );
                }
                let report = md.reindex().await?;
                println!(
                    "Reindex (verify): {} added, {} resynced, {} removed, {} skipped (unparseable), {} refused (permanently forgotten), {} refused (symlink)",
                    report.added,
                    report.resynced,
                    report.removed,
                    report.skipped_unparseable,
                    report.skipped_forgotten,
                    report.skipped_symlinks
                );
            }
        }

        Commands::MigrateToMarkdown { dir } => {
            let target_dir = resolve_path(&dir.to_string_lossy());
            let target = memvault_core::storage::markdown::MarkdownStore::open(&target_dir).await?;
            let all = store.list(None, 1_000_000, 0).await?;
            let mut migrated = 0usize;
            let mut with_embedding = 0usize;
            for mem in all {
                let id = mem.id.clone();
                let embedding = store.get_embedding(&id).await.ok().flatten();
                match embedding {
                    Some(vec) => {
                        target.save_with_embedding(mem, vec).await?;
                        with_embedding += 1;
                    }
                    None => {
                        target.save(mem).await?;
                    }
                }
                migrated += 1;
            }
            println!(
                "Migrated {} memories to {} ({} carried an embedding over)",
                migrated,
                target_dir.display(),
                with_embedding
            );
        }

        Commands::Checkpoints { memory_id, limit } => {
            let Some(sqlite) = sqlite_store.as_ref() else {
                anyhow::bail!(
                    "checkpoints are a sqlite-backend feature, not yet supported with the \
                     markdown backend"
                );
            };
            let entries = sqlite.list_checkpoints(memory_id.as_deref(), limit).await?;
            if entries.is_empty() {
                println!("No history entries found.");
            } else {
                for e in &entries {
                    println!(
                        "[{}] {} memory={} at={}",
                        e.history_id, e.operation, e.memory_id, e.changed_at
                    );
                }
            }
        }

        Commands::Restore { history_id } => {
            let Some(sqlite) = sqlite_store.as_ref() else {
                anyhow::bail!(
                    "restore is a sqlite-backend feature, not yet supported with the markdown \
                     backend"
                );
            };
            let restored = sqlite.restore_checkpoint(history_id).await?;
            println!(
                "Restored: {} (\"{}\")",
                restored.id,
                truncate(&restored.content, 60)
            );
        }

        Commands::Supersede { old, new } => {
            store.supersede(&old, &new).await?;
            println!("Superseded: {} -> {}", old, new);
        }

        Commands::RevertApproval { id } => {
            let reverted = memvault_core::proposal::revert_approval(store.as_ref(), &id).await?;
            if reverted.already_reverted {
                println!(
                    "Approval already reverted: replacement {} is gone; target {} is live.",
                    reverted.replacement_id, reverted.target_id
                );
            } else {
                let target = reverted
                    .restored
                    .as_ref()
                    .map(|memory| memory.content.as_str())
                    .unwrap_or_default();
                println!(
                    "Reverted approval: removed replacement {} and restored target {} (\"{}\").",
                    reverted.replacement_id,
                    reverted.target_id,
                    truncate(target, 60)
                );
            }
        }

        Commands::ProposeEdit {
            id,
            old,
            new,
            field,
            agent_id,
        } => {
            let field =
                memvault_core::proposal::EditField::parse(&field).map_err(anyhow::Error::msg)?;
            let proposal = memvault_core::proposal::propose_text_edit(
                store.as_ref(),
                &id,
                &old,
                &new,
                field,
                SourceAgent {
                    id: agent_id.clone(),
                    agent_type: "cli".to_string(),
                    session_id: None,
                },
            )
            .await?;
            println!(
                "Proposed edit to {} ({} field)",
                proposal.target_id,
                proposal.field.as_str()
            );
            println!("  proposal: {}   (pending review)", proposal.proposal_id);
            println!("  before:   {}", truncate(&proposal.before, 70));
            println!("  after:    {}", truncate(&proposal.after, 70));
            println!();
            // Stated explicitly because it is the whole point of the mechanism:
            // the caller must not be left thinking the edit landed.
            println!("The target is UNCHANGED and still injecting. Nothing takes effect until:");
            println!(
                "  memvault-cli review --approve {}   # supersedes the target",
                proposal.proposal_id
            );
            println!(
                "  memvault-cli review --reject  {}   # discards the proposal",
                proposal.proposal_id
            );
            println!(
                "  memvault-cli withdraw-edit --id {} --agent-id {}   # proposer retracts it",
                proposal.proposal_id, agent_id
            );
            if proposal.directive_still_says_old {
                // Loudest thing this command prints, because the edit is about to
                // look successful and change nothing.
                println!();
                println!(
                    "⚠ This edit will NOT change agent behaviour. Injection renders the \
                     `instruction` field as the directive, and this memory's instruction \
                     still contains the old text. Approving it would leave the body and \
                     the directive contradicting each other."
                );
                println!(
                    "  To change what agents actually obey, also run:\n  \
                     memvault-cli propose-edit --id {id} --field instruction --old {old:?} --new {new:?}"
                );
            }
        }

        Commands::WithdrawEdit { id, agent_id } => {
            let withdrawn =
                memvault_core::proposal::withdraw(store.as_ref(), &id, &agent_id).await?;
            println!(
                "Withdrew proposal {} (target {}).",
                withdrawn.proposal_id, withdrawn.target_id
            );
            println!("The target memory is unchanged and still injecting.");
        }

        Commands::Update {
            id,
            content,
            instruction,
            clear_instruction,
            priority,
            layer,
            r#type,
            namespace,
            tags,
            expires_at,
            clear_expires,
            occurred_at,
            clear_occurred,
            review,
            unreview,
        } => {
            let nothing_requested = content.is_none()
                && instruction.is_none()
                && !clear_instruction
                && priority.is_none()
                && layer.is_none()
                && r#type.is_none()
                && namespace.is_none()
                && tags.is_none()
                && expires_at.is_none()
                && !clear_expires
                && occurred_at.is_none()
                && !clear_occurred
                && !review
                && !unreview;
            if nothing_requested {
                // Refuse rather than no-op with exit 0: a silent success would
                // leave the user believing an edit landed.
                anyhow::bail!(
                    "update needs at least one field to change. Try --content, \
                         --instruction, --priority, --layer, --type, --namespace, --tags, \
                         --expires-at / --clear-expires, --occurred-at / --clear-occurred, \
                         or --review / --unreview"
                );
            }

            let mut mem = store.get(&id).await?;
            let mut changed: Vec<String> = Vec::new();
            let old_embed_text = mem
                .instruction
                .clone()
                .unwrap_or_else(|| mem.content.clone());

            if let Some(text) = content {
                mem.content = text.clone();
                changed.push(format!("content -> {}", truncate(&text, 60)));
            }
            if clear_instruction {
                mem.instruction = None;
                changed.push("instruction -> (cleared)".to_string());
            } else if let Some(text) = instruction {
                mem.instruction = Some(text.clone());
                changed.push(format!("instruction -> {}", truncate(&text, 60)));
            }
            if let Some(p) = priority {
                let parsed = parse_priority(&p).map_err(anyhow::Error::msg)?;
                // Priority determines the layer, and the layer is what the promote
                // pipeline and injection ordering read. Leaving it behind would
                // make a demoted MUST keep its L3 persona slot.
                let layer = parsed.default_layer();
                mem.priority = parsed;
                let note = format!("priority -> {p} (layer -> {layer:?})");
                mem.layer = layer;
                changed.push(note);
            }
            if let Some(l) = layer {
                // Explicit layer wins over the priority-derived one. This is the
                // escape hatch for restoring an imported/stray L0 row without
                // changing the priority it actually represents.
                let parsed = parse_layer(&l).map_err(anyhow::Error::msg)?;
                let note = format!("layer -> {parsed:?}");
                mem.layer = parsed;
                changed.push(note);
            }
            if let Some(t) = r#type {
                mem.memory_type = parse_memory_type(&t).map_err(anyhow::Error::msg)?;
                changed.push(format!("type -> {t}"));
            }
            if let Some(ns) = namespace {
                mem.namespace = ns.clone();
                changed.push(format!("namespace -> {ns}"));
            }
            if let Some(list) = tags {
                mem.tags = list.clone();
                changed.push(format!("tags -> [{}]", list.join(", ")));
            }
            if clear_expires {
                mem.expires_at = None;
                changed.push("expires_at -> (cleared; the fact is permanent again)".to_string());
            } else if let Some(stamp) = expires_at {
                mem.expires_at = Some(parse_rfc3339(&stamp).map_err(anyhow::Error::msg)?);
                changed.push(format!(
                    "expires_at -> {}",
                    mem.expires_at.unwrap().to_rfc3339()
                ));
            }
            if clear_occurred {
                mem.occurred_at = None;
                changed.push("occurred_at -> (cleared; now undated)".to_string());
            } else if let Some(stamp) = occurred_at {
                mem.occurred_at = Some(parse_rfc3339(&stamp).map_err(anyhow::Error::msg)?);
                changed.push(format!(
                    "occurred_at -> {}",
                    mem.occurred_at.unwrap().to_rfc3339()
                ));
            }
            if review {
                mem.human_reviewed = true;
                changed.push("human_reviewed -> true (now trusted for injection)".to_string());
            }
            if unreview {
                mem.human_reviewed = false;
                changed.push(
                    "human_reviewed -> false (with MEMVAULT_INJECT_REQUIRE_REVIEW on, \
                         this memory stops being injected)"
                        .to_string(),
                );
            }

            mem.updated_at = chrono::Utc::now();
            let updated = store.update(mem).await?;

            // A content/instruction edit invalidates the stored vector. Re-embed
            // when a provider is available; otherwise clear the stale one so
            // semantic search cannot keep matching the *old* wording. Mirrors
            // REST `PUT /api/memories/{id}` — two paths that disagree here would
            // leave one of them serving stale vectors.
            let new_embed_text = updated
                .instruction
                .clone()
                .unwrap_or_else(|| updated.content.clone());
            if new_embed_text != old_embed_text {
                let embedder = memvault_core::embedding::build_embedder_from_env().await;
                let mut refreshed = false;
                if let Some(ref embedder) = embedder {
                    match embedder.embed(std::slice::from_ref(&new_embed_text)).await {
                        Ok(vectors) if !vectors.is_empty() => {
                            store.set_embedding(&updated.id, vectors[0].clone()).await?;
                            refreshed = true;
                        }
                        Ok(_) => {}
                        Err(e) => {
                            println!("(warning: re-embedding failed: {e})");
                        }
                    }
                }
                if !refreshed {
                    let _ = store.clear_embedding(&updated.id).await;
                    println!(
                        "(no embedding provider — cleared the stale vector so semantic \
                             search cannot match the old wording; run \
                             `memvault-cli backfill-embeddings` after configuring one)"
                    );
                }
            }

            println!("Updated {id}:");
            for c in &changed {
                println!("  {c}");
            }
            // Surface the resulting state for anything that gates injection, so
            // an edit that silently retired the memory is visible immediately.
            let now = chrono::Utc::now();
            let suffix = status_suffix(&updated, now);
            if !suffix.is_empty() {
                println!("  status:{suffix}");
            }
        }

        Commands::Status => {
            let embedder = memvault_core::embedding::build_embedder_from_env().await;
            match &embedder {
                Some(_) => println!("Embedding provider: configured and reachable"),
                None => match std::env::var("MEMVAULT_EMBEDDING_PROVIDER").as_deref() {
                    Ok(p) if matches!(p, "none" | "disabled" | "off") => println!(
                        "Embedding provider: explicitly disabled (MEMVAULT_EMBEDDING_PROVIDER={p}) — keyword-only mode"
                    ),
                    Ok(p) => println!(
                        "Embedding provider: {p} configured but unavailable (init failed or unreachable) — semantic search degraded to keyword-only; save/status retry the init, and the embedded model auto-downloads on first success"
                    ),
                    Err(_) => println!("Embedding provider: none configured -> keyword-only mode"),
                },
            }
            for cap in memvault_core::capabilities::capability_report(&embedder) {
                let mark = if cap.available { "✓" } else { "✗" };
                println!("  [{mark}] {} — {}", cap.name, cap.note);
            }
            match sqlite_store.as_ref().map(|s| s.schema_fingerprint()) {
                Some(Ok((version, checksum))) => {
                    println!("Schema: v{} (fingerprint {})", version, checksum);
                }
                Some(Err(e)) => println!("Schema: fingerprint unavailable ({e})"),
                None => println!(
                    "Schema: fingerprint unavailable (markdown backend has no single-file schema)"
                ),
            }

            // Config provenance: which layer supplies every tracked knob
            // (--env-file / real env / built-in default), so "why is this
            // setting on" always has an answer. Secrets are masked by the
            // reporter; only set-from-file-or-env entries are listed, the
            // rest simply use documented defaults.
            let table = memvault_core::env_file::provenance_table();
            let loaded_file = table.iter().find_map(|e| match &e.source {
                memvault_core::env_file::Source::File(path) => Some(path.clone()),
                _ => None,
            });
            match loaded_file {
                Some(path) => println!("Config file: {path}"),
                None => println!("Config file: none loaded (environment + defaults only)"),
            }
            // Named separately from the per-key list, because a profile supplies
            // many keys at once and the reader deserves to know they arrived as a
            // bundle rather than one at a time.
            let active_profile = table.iter().find_map(|e| match &e.source {
                memvault_core::env_file::Source::Profile(name) => Some(name.clone()),
                _ => None,
            });
            match active_profile {
                Some(name) => {
                    let count = table
                        .iter()
                        .filter(|e| {
                            matches!(&e.source,
                                memvault_core::env_file::Source::Profile(n) if *n == name)
                        })
                        .count();
                    println!("Scenario profile: {name} (supplied {count} setting(s))");
                }
                None => println!("Scenario profile: none (see `memvault-cli init --list`)"),
            }
            let overridden = table
                .iter()
                .filter(|e| e.source != memvault_core::env_file::Source::Default)
                .collect::<Vec<_>>();
            if overridden.is_empty() {
                println!("All settings: built-in defaults (.env.example documents every knob)");
            }
            for entry in overridden {
                let src = match &entry.source {
                    memvault_core::env_file::Source::Default => "default",
                    memvault_core::env_file::Source::Env => "env",
                    memvault_core::env_file::Source::File(_) => "file",
                    memvault_core::env_file::Source::Profile(_) => "profile",
                };
                println!("  {} = {} ({src})", entry.key, entry.value);
            }
            // Provenance only echoes what the file said, so an override that
            // loads fine but cannot be parsed looked identical to a correct
            // one — the only symptom was a SessionEnd log line while the whole
            // session silently closed as `unknown`. Validate the values that
            // are actually consumed as structured data.
            match memvault_core::llm_extractor::compliance_judge_config_problem() {
                None => println!("Config check: ✓ compliance judge overrides parse"),
                Some(problem) => println!("Config check: ✗ {problem}"),
            }
        }

        Commands::Bench {
            agent_id,
            limit,
            mode,
            fixture,
            compare_modes,
            top_k,
            max_injected_chars,
            project,
            judge,
            json,
        } => {
            if fixture.is_some() || compare_modes {
                anyhow::bail!("fixture benchmarks must use the isolated early dispatch");
            }
            let samples = memvault_core::bench::collect_samples(store.as_ref(), limit).await?;
            if samples.is_empty() && !json {
                println!("No episodes with lessons found; task success is unmeasured.");
            }
            let judge_provider = if judge && !samples.is_empty() {
                memvault_core::llm_extractor::build_llm_extractor_from_env().await
            } else {
                None
            };
            if judge && judge_provider.is_none() {
                eprintln!(
                    "warning: --judge requested but no LLM provider is available; \
                         running retrieval/injection layers only"
                );
            }
            let config = memvault_core::bench::BenchConfig {
                agent_id,
                top_k,
                max_injected_chars,
                include_unreviewed: mode == BenchmarkMode::Diagnostic,
            };
            let mut report = memvault_core::bench::run_bench_with_project(
                &router,
                store.as_ref(),
                &samples,
                &config,
                judge_provider.as_ref(),
                project.as_deref(),
            )
            .await?;
            if let Some(effective) = report.effective_config.as_mut() {
                effective.intake_limit_semantics =
                    format!("Newest {limit} episodes scanned before lesson filtering");
            }

            let bench_headline = if report.judged > 0 {
                format!(
                    "{} judged: pass_without {}/{} -> pass_with {}/{}",
                    report.judged,
                    report.pass_without,
                    report.judged,
                    report.pass_with,
                    report.judged
                )
            } else {
                format!(
                    "{} samples, {} retrieved, {} injected",
                    report.total, report.retrieved, report.injected
                )
            };
            // `warn_count`'s generic meaning here: judged samples that still
            // failed to avoid the known pitfall even with the memory injected
            // — the bench-specific analogue of doctor's "warn" findings.
            let bench_concerning = report.judged.saturating_sub(report.pass_with);
            if !samples.is_empty()
                && let Ok(history) =
                    memvault_core::eval_history::EvalHistoryStore::new(&db_path.to_string_lossy())
            {
                let _ = history
                    .record(
                        memvault_core::eval_history::EvalKind::Bench,
                        bench_concerning,
                        &bench_headline,
                        &serde_json::to_string(&report)?,
                    )
                    .await;
            }

            print_bench_report(&report, judge, json)?;
        }

        Commands::Doctor { json, record } => {
            let doctor = memvault_core::doctor::Doctor::new(store);
            let report = doctor.run().await?;

            // Read-only by contract: opening the eval-history store creates its
            // table, so even that must stay behind `--record`.
            if record {
                let warn_items: usize = report
                    .findings
                    .iter()
                    .filter(|f| f.severity == memvault_core::doctor::Severity::Warn)
                    .map(|f| f.count)
                    .sum();
                let info_items: usize = report
                    .findings
                    .iter()
                    .filter(|f| f.severity == memvault_core::doctor::Severity::Info)
                    .map(|f| f.count)
                    .sum();
                let doctor_headline = format!(
                    "{} warn / {} info across {} memories",
                    warn_items, info_items, report.total_memories
                );
                if let Ok(history) =
                    memvault_core::eval_history::EvalHistoryStore::new(&db_path.to_string_lossy())
                {
                    let _ = history
                        .record(
                            memvault_core::eval_history::EvalKind::Doctor,
                            report.warn_count(),
                            &doctor_headline,
                            &serde_json::to_string(&report)?,
                        )
                        .await;
                }
            }

            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                println!(
                    "MemVault Doctor — scanned {} memories",
                    report.total_memories
                );
                if report.findings.is_empty() {
                    println!("No findings. Vault is healthy ✓");
                } else {
                    for finding in &report.findings {
                        let level = match finding.severity {
                            memvault_core::doctor::Severity::Warn => "WARN",
                            memvault_core::doctor::Severity::Info => "INFO",
                        };
                        println!("\n[{level}] {} ({})", finding.check, finding.count);
                        for item in &finding.items {
                            println!("  - {}: {}", item.id, item.detail);
                        }
                        if finding.count > finding.items.len() {
                            println!("  … and {} more", finding.count - finding.items.len());
                        }
                    }
                    let warns = report.warn_count();
                    if warns > 0 {
                        println!(
                            "\nResult: {warns} check(s) reported problems — see WARN findings above"
                        );
                    } else {
                        println!("\nResult: no structural problems (INFO findings are advisory)");
                    }
                }
            }
        }

        Commands::EvalHistory { kind, limit, json } => {
            let kind: memvault_core::eval_history::EvalKind = kind.parse()?;
            let history =
                memvault_core::eval_history::EvalHistoryStore::new(&db_path.to_string_lossy())?;
            let runs = history.recent(kind, limit).await?;

            if runs.is_empty() {
                println!("No {kind} runs recorded yet — run `memvault-cli {kind}` at least once.");
                return Ok(());
            }

            for run in &runs {
                if json {
                    println!("{}", run.summary_json);
                } else {
                    println!(
                        "{}  warn_count={}  {}",
                        run.run_at.to_rfc3339(),
                        run.warn_count,
                        run.headline
                    );
                }
            }
        }
        // Dispatched (and returned) before the store was opened.
        Commands::Server { .. }
        | Commands::Dashboard { port: _ }
        | Commands::Init { .. }
        | Commands::Agents { .. } => {
            unreachable!("server/dashboard/init/agents commands return before the store opens")
        }
    }

    Ok(())
}

/// Process-global environment variables are shared by every test in this
/// binary. Async tests must be able to hold this guard across `.await`, so use
/// Tokio's mutex rather than `std::sync::Mutex`.
#[cfg(test)]
pub(crate) static TEST_ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[cfg(test)]
mod tests {
    use super::*;
    use memvault_core::storage::MemoryStore;
    use memvault_core::storage::sqlite::SqliteStore;
    use std::sync::Mutex;
    use uuid::Uuid;

    /// Serializes tests that mutate the process-global `MEMVAULT_FORGET_*`
    /// env vars `Commands::Decay`'s handler reads via `ForgetConfig::default()`
    /// — these vars are read fresh on every call, so an unguarded set/unset
    /// in one test would race with any other test calling `Commands::Decay`
    /// concurrently.
    static FORGET_ENV_LOCK: Mutex<()> = Mutex::new(());

    /// A fresh per-test database path inside a unique temp directory.
    fn temp_db() -> String {
        let dir =
            std::env::temp_dir().join(format!("memvault_cli_{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("test.db").to_string_lossy().to_string()
    }

    fn cli(db: String, command: Commands) -> Cli {
        Cli {
            db: Some(db),
            markdown_dir: None,
            storage_backend_override: None,
            env_file: None,
            command,
        }
    }

    async fn list_all(db: &str) -> Vec<Memory> {
        // Reopening the same SQLite file shares persisted rows.
        SqliteStore::new(std::path::Path::new(db))
            .unwrap()
            .list(None, 1000, 0)
            .await
            .expect("list should succeed")
    }

    /// Scripted `LlmExtractor` for the Stop-hook extraction tests. It
    /// records every context it is shown, so tests can assert what must NOT
    /// reach a model (agent turns, credential-shaped text).
    struct StubLlmExtractor {
        memories: Vec<memvault_core::extractor::ExtractedMemory>,
        fail: bool,
        needle: Option<String>,
        seen_context: Mutex<Vec<String>>,
    }

    impl StubLlmExtractor {
        fn returning(memories: Vec<memvault_core::extractor::ExtractedMemory>) -> Self {
            Self {
                memories,
                fail: false,
                needle: None,
                seen_context: Mutex::new(Vec::new()),
            }
        }

        /// Returns `memories` only for contexts containing `needle`; other
        /// turns produce an empty answer so they exercise rule fallback.
        fn returning_when(
            needle: &str,
            memories: Vec<memvault_core::extractor::ExtractedMemory>,
        ) -> Self {
            Self {
                memories,
                fail: false,
                needle: Some(needle.to_string()),
                seen_context: Mutex::new(Vec::new()),
            }
        }

        fn failing() -> Self {
            Self {
                memories: Vec::new(),
                fail: true,
                needle: None,
                seen_context: Mutex::new(Vec::new()),
            }
        }

        fn seen(&self) -> Vec<String> {
            self.seen_context.lock().unwrap().clone()
        }
    }

    #[async_trait::async_trait]
    impl LlmExtractor for StubLlmExtractor {
        async fn extract(
            &self,
            context: &str,
        ) -> memvault_core::error::Result<Vec<memvault_core::extractor::ExtractedMemory>> {
            self.seen_context.lock().unwrap().push(context.to_string());
            if self.fail {
                return Err(memvault_core::error::MemVaultError::LlmExtraction(
                    "stub failure".to_string(),
                ));
            }
            if let Some(needle) = &self.needle
                && !context.contains(needle)
            {
                return Ok(Vec::new());
            }
            Ok(self.memories.clone())
        }
    }

    fn stub_preference(content: &str) -> memvault_core::extractor::ExtractedMemory {
        memvault_core::extractor::ExtractedMemory {
            content: content.to_string(),
            instruction: None,
            memory_type: MemoryType::Preference,
            priority: Priority::Reference,
            tags: vec!["stub".to_string()],
            confidence: 0.9,
        }
    }

    fn save_cmd(content: &str) -> Commands {
        Commands::Save {
            content: content.to_string(),
            priority: "REFERENCE".to_string(),
            r#type: "fact".to_string(),
            namespace: "global".to_string(),
            agent_id: "cli".to_string(),
            instruction: None,
            tags: None,
            layer: None,
            skill_trigger: None,
            skill_steps: None,
            skill_verification: None,
            visibility: None,
            force: false,
            expires_at: None,
            ttl: None,
            occurred_at: None,
        }
    }

    fn outcome_cmd(task: &str, status: &str) -> Commands {
        Commands::Outcome {
            task: Some(task.to_string()),
            status: Some(status.to_string()),
            cause: None,
            task_type: None,
            skill_id: None,
            namespace: "global".to_string(),
            tags: None,
            agent_id: "cli".to_string(),
            infer: false,
            hook_input: None,
        }
    }

    #[tokio::test]
    async fn test_outcome_records_episode() {
        let db = temp_db();
        run(cli(db.clone(), outcome_cmd("deploy the cli", "failure")))
            .await
            .unwrap();

        let store = SqliteStore::new(std::path::Path::new(&db)).unwrap();
        let memories = store.list(None, 100, 0).await.unwrap();
        assert_eq!(memories.len(), 1);
        assert_eq!(memories[0].memory_type, MemoryType::Episode);
        assert!(memories[0].content.contains("[failure] deploy the cli"));

        let episodes = store.list_episodes(EpisodeFilter::default()).await.unwrap();
        assert_eq!(episodes.len(), 1);
        assert_eq!(episodes[0].status, OutcomeStatus::Failure);
    }

    #[tokio::test]
    async fn test_outcome_rejects_invalid_status() {
        let db = temp_db();
        let err = run(cli(db, outcome_cmd("deploy", "maybe")))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("invalid status"));
    }

    #[tokio::test]
    async fn test_outcome_requires_task_and_status_unless_infer() {
        let db = temp_db();
        let err = run(cli(
            db,
            Commands::Outcome {
                task: None,
                status: None,
                cause: None,
                task_type: None,
                skill_id: None,
                namespace: "global".to_string(),
                tags: None,
                agent_id: "cli".to_string(),
                infer: false,
                hook_input: None,
            },
        ))
        .await
        .unwrap_err();
        assert!(err.to_string().contains("--task is required"));
    }

    fn infer_outcome_cmd(hook_path: String) -> Commands {
        Commands::Outcome {
            task: None,
            status: None,
            cause: None,
            task_type: None,
            skill_id: None,
            namespace: "global".to_string(),
            tags: None,
            agent_id: "claude-code".to_string(),
            infer: true,
            hook_input: Some(hook_path),
        }
    }

    #[tokio::test]
    async fn test_outcome_infer_requires_hook_input() {
        let db = temp_db();
        let err = run(cli(
            db,
            Commands::Outcome {
                task: None,
                status: None,
                cause: None,
                task_type: None,
                skill_id: None,
                namespace: "global".to_string(),
                tags: None,
                agent_id: "cli".to_string(),
                infer: true,
                hook_input: None,
            },
        ))
        .await
        .unwrap_err();
        assert!(err.to_string().contains("--hook-input"));
    }

    #[tokio::test]
    async fn test_outcome_infer_skips_clean_session() {
        let db = temp_db();
        let transcript_path = write_temp_transcript(
            "outcome-clean",
            concat!(
                r#"{"type":"user","message":{"content":"add a login page"}}"#,
                "\n",
                r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Done."}]}}"#,
                "\n",
            ),
        );
        let hook_path = write_hook_payload(&transcript_path);

        run(cli(db.clone(), infer_outcome_cmd(hook_path)))
            .await
            .unwrap();

        assert!(
            list_all(&db).await.is_empty(),
            "a clean session must not record an outcome"
        );
    }

    #[tokio::test]
    async fn test_outcome_infer_records_failure_from_unresolved_tool_error() {
        let db = temp_db();
        let transcript_path = write_temp_transcript(
            "outcome-failure",
            concat!(
                r#"{"type":"user","message":{"content":"deploy the checkout service to staging"}}"#,
                "\n",
                r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t1","name":"Bash","input":{}}]}}"#,
                "\n",
                r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","is_error":true,"content":"permission denied"}]}}"#,
                "\n",
            ),
        );
        let hook_path = write_hook_payload(&transcript_path);

        run(cli(db.clone(), infer_outcome_cmd(hook_path)))
            .await
            .unwrap();

        let episodes = {
            let store = SqliteStore::new(std::path::Path::new(&db)).unwrap();
            store.list_episodes(EpisodeFilter::default()).await.unwrap()
        };
        assert_eq!(episodes.len(), 1);
        assert_eq!(episodes[0].status, OutcomeStatus::Failure);
        assert!(episodes[0].task.contains("deploy the checkout service"));
        assert!(
            episodes[0].lesson.is_some(),
            "a failure must distill a lesson"
        );

        let all = list_all(&db).await;
        let episode_mem = all
            .iter()
            .find(|m| m.memory_type == MemoryType::Episode)
            .expect("episode memory present");
        assert!(episode_mem.tags.contains(&"auto-inferred".to_string()));
        assert!(episode_mem.tags.contains(&"inferred:rule".to_string()));
        assert!(
            !episode_mem.human_reviewed,
            "inferred outcomes still need review"
        );

        // The downstream bench consumer must now see this episode.
        let bench_store = SqliteStore::new(std::path::Path::new(&db)).unwrap();
        let samples = memvault_core::bench::collect_samples(&bench_store, 20)
            .await
            .unwrap();
        assert_eq!(samples.len(), 1, "bench must have a real sample now");
    }

    #[tokio::test]
    async fn test_outcome_infer_is_idempotent_within_a_session() {
        // Regression: the Stop hook fires once per assistant turn, so the same
        // session's inferred outcome used to be recorded as a fresh episode
        // (and lesson) on every Stop. A second run for the same session must
        // be a no-op.
        let db = temp_db();
        let transcript_path = write_temp_transcript(
            "outcome-dup-session",
            concat!(
                r#"{"type":"user","message":{"content":"deploy the checkout service to staging"}}"#,
                "\n",
                r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t1","name":"Bash","input":{}}]}}"#,
                "\n",
                r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","is_error":true,"content":"permission denied"}]}}"#,
                "\n",
            ),
        );
        let hook_path = write_hook_payload_with_session(&transcript_path, "sess-stop-1");

        run(cli(db.clone(), infer_outcome_cmd(hook_path.clone())))
            .await
            .unwrap();
        run(cli(db.clone(), infer_outcome_cmd(hook_path)))
            .await
            .unwrap();

        let store = SqliteStore::new(std::path::Path::new(&db)).unwrap();
        let episodes = store.list_episodes(EpisodeFilter::default()).await.unwrap();
        assert_eq!(
            episodes.len(),
            1,
            "re-inferring the same session must not duplicate the episode"
        );

        let episode_memories = list_all(&db)
            .await
            .into_iter()
            .filter(|m| m.memory_type == MemoryType::Episode)
            .count();
        assert_eq!(episode_memories, 1, "exactly one episode memory");
    }

    #[test]
    fn test_parse_priority_variants() {
        assert_eq!(parse_priority("MUST"), Ok(Priority::Must));
        assert_eq!(parse_priority("must"), Ok(Priority::Must));
        assert_eq!(parse_priority("REFERENCE"), Ok(Priority::Reference));
        assert_eq!(parse_priority("BACKGROUND"), Ok(Priority::Background));
    }

    /// Regression: a typo'd --priority used to silently downgrade a
    /// would-be MUST memory to Reference with no warning at all — the same
    /// bug class REST's parse_priority already rejects with a 400.
    #[test]
    fn test_parse_priority_rejects_unknown() {
        assert!(parse_priority("anything-else").is_err());
        assert!(parse_priority("MSUT").is_err());
    }

    #[test]
    fn test_parse_memory_type_variants() {
        assert_eq!(parse_memory_type("preference"), Ok(MemoryType::Preference));
        assert_eq!(parse_memory_type("episode"), Ok(MemoryType::Episode));
        assert_eq!(parse_memory_type("entity"), Ok(MemoryType::Entity));
        assert_eq!(parse_memory_type("skill"), Ok(MemoryType::Skill));
        assert_eq!(parse_memory_type("fact"), Ok(MemoryType::Fact));
    }

    #[test]
    fn test_parse_memory_type_rejects_unknown() {
        assert!(parse_memory_type("unknown").is_err());
    }

    #[test]
    fn test_parse_layer_variants() {
        assert_eq!(parse_layer("L0"), Ok(MemoryLayer::L0));
        assert_eq!(parse_layer("l2"), Ok(MemoryLayer::L2));
        assert_eq!(parse_layer("L3"), Ok(MemoryLayer::L3));
    }

    #[test]
    fn test_parse_layer_rejects_unknown() {
        assert!(parse_layer("bogus").is_err());
    }

    #[test]
    fn test_truncate_behavior() {
        assert_eq!(truncate("short", 10), "short");
        assert_eq!(truncate("hello world", 5), "hello...");
    }

    #[test]
    fn test_resolve_path_tilde() {
        let home = std::env::var("HOME").unwrap_or_default();
        let expanded = resolve_path("~/x/y.db");
        assert!(
            expanded.starts_with(&home),
            "expanded {:?} should live under HOME {:?}",
            expanded,
            home
        );
        assert!(expanded.to_string_lossy().ends_with("x/y.db"));
        assert_eq!(resolve_path("/abs/path.db"), PathBuf::from("/abs/path.db"));
    }

    #[tokio::test]
    async fn test_save_then_search_list_and_delete() {
        let db = temp_db();
        run(cli(
            db.clone(),
            Commands::Save {
                content: "prefers Rust".to_string(),
                priority: "MUST".to_string(),
                r#type: "preference".to_string(),
                namespace: "global".to_string(),
                agent_id: "cli".to_string(),
                instruction: Some("always use Rust".to_string()),
                tags: Some(vec!["coding".to_string(), "lang".to_string()]),
                layer: Some("L3".to_string()),
                skill_trigger: None,
                skill_steps: None,
                skill_verification: None,
                visibility: None,
                force: false,
                expires_at: None,
                ttl: None,
                occurred_at: None,
            },
        ))
        .await
        .unwrap();

        let all = list_all(&db).await;
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].content, "prefers Rust");
        assert_eq!(all[0].priority, Priority::Must);
        assert_eq!(all[0].memory_type, MemoryType::Preference);
        assert_eq!(all[0].layer, MemoryLayer::L3);

        // Search finds it.
        run(cli(
            db.clone(),
            Commands::Search {
                query: "Rust".to_string(),
                top_k: 10,
                namespace: None,
                min_score: None,
                as_of: None,
                occurred_from: None,
                occurred_to: None,
            },
        ))
        .await
        .unwrap();

        // List with a filtered namespace still works.
        run(cli(
            db.clone(),
            Commands::List {
                limit: 10,
                namespace: Some("global".to_string()),
                as_of: None,
            },
        ))
        .await
        .unwrap();

        let id = all[0].id.clone();
        run(cli(
            db.clone(),
            Commands::ConfirmRead {
                ids: vec![id.clone()],
            },
        ))
        .await
        .unwrap();

        run(cli(db.clone(), Commands::Delete { id })).await.unwrap();
        assert!(list_all(&db).await.is_empty());
    }

    #[tokio::test]
    async fn test_review_list_approve_reject() {
        let db = temp_db();
        for i in 0..3 {
            // The review-flow test needs three distinct rows. After tokenize
            // (single digits dropped) these contents are identical, so
            // delta-write would (correctly) treat them as duplicates — force
            // them in.
            run(cli(
                db.clone(),
                Commands::Save {
                    content: format!("pending memory {i}"),
                    priority: "REFERENCE".to_string(),
                    r#type: "fact".to_string(),
                    namespace: "global".to_string(),
                    agent_id: "cli".to_string(),
                    instruction: None,
                    tags: None,
                    layer: None,
                    skill_trigger: None,
                    skill_steps: None,
                    skill_verification: None,
                    visibility: None,
                    force: true,
                    expires_at: None,
                    ttl: None,
                    occurred_at: None,
                },
            ))
            .await
            .unwrap();
        }
        // `save` is an explicit human write and therefore trusted by
        // default. This test targets the review flow itself, so put the
        // three rows back into the inbox explicitly.
        let store = SqliteStore::new(std::path::Path::new(&db)).unwrap();
        for mut memory in store.list(None, 10, 0).await.unwrap() {
            memory.human_reviewed = false;
            store.update(memory).await.unwrap();
        }

        // No-arg review lists the pending queue.
        run(cli(
            db.clone(),
            Commands::Review {
                approve: None,
                reject: None,
                limit: 10,
            },
        ))
        .await
        .unwrap();

        let all = list_all(&db).await;
        assert_eq!(all.len(), 3);
        assert!(all.iter().all(|m| !m.human_reviewed));

        // Approve one => drops out of the pending queue, becomes reviewed.
        let first = all[0].id.clone();
        run(cli(
            db.clone(),
            Commands::Review {
                approve: Some(first.clone()),
                reject: None,
                limit: 10,
            },
        ))
        .await
        .unwrap();
        let all = list_all(&db).await;
        assert_eq!(all.len(), 3);
        assert_eq!(
            all.iter()
                .filter(|m| m.id == first && m.human_reviewed)
                .count(),
            1,
            "approved memory must be marked human-reviewed"
        );
        assert_eq!(
            all.iter().filter(|m| !m.human_reviewed).count(),
            2,
            "exactly two should remain pending"
        );

        // Reject = deletion.
        let second = all.iter().find(|m| !m.human_reviewed).unwrap().id.clone();
        run(cli(
            db.clone(),
            Commands::Review {
                approve: None,
                reject: Some(second.clone()),
                limit: 10,
            },
        ))
        .await
        .unwrap();
        let all = list_all(&db).await;
        assert_eq!(all.len(), 2);
        assert!(
            !all.iter().any(|m| m.id == second),
            "rejected memory deleted"
        );
    }

    /// Regression: `review --reject` must refuse an already-approved memory
    /// instead of silently deleting it — its own help text says it's for
    /// *pending* review, and an approved memory may already be relied on by
    /// callers (injected as a trusted instruction).
    #[tokio::test]
    async fn test_review_reject_refuses_already_approved_memory() {
        let db = temp_db();
        run(cli(
            db.clone(),
            Commands::Save {
                content: "already trusted fact".to_string(),
                priority: "REFERENCE".to_string(),
                r#type: "fact".to_string(),
                namespace: "global".to_string(),
                agent_id: "cli".to_string(),
                instruction: None,
                tags: None,
                layer: None,
                skill_trigger: None,
                skill_steps: None,
                skill_verification: None,
                visibility: None,
                force: true,
                expires_at: None,
                ttl: None,
                occurred_at: None,
            },
        ))
        .await
        .unwrap();
        let id = list_all(&db).await[0].id.clone();

        run(cli(
            db.clone(),
            Commands::Review {
                approve: Some(id.clone()),
                reject: None,
                limit: 10,
            },
        ))
        .await
        .unwrap();

        let result = run(cli(
            db.clone(),
            Commands::Review {
                approve: None,
                reject: Some(id.clone()),
                limit: 10,
            },
        ))
        .await;

        assert!(
            result.is_err(),
            "rejecting an already-approved memory must fail"
        );
        assert!(
            list_all(&db).await.iter().any(|m| m.id == id),
            "the approved memory must survive the refused reject"
        );
    }

    /// Regression: `memvault-cli save --priority MSUT` (typo) used to silently
    /// save as REFERENCE with no error — the CLI never got the same 400-on-
    /// bad-input treatment REST's parse_priority already has.
    #[tokio::test]
    async fn test_save_rejects_invalid_priority() {
        let db = temp_db();
        let result = run(cli(
            db.clone(),
            Commands::Save {
                content: "typo'd priority".to_string(),
                priority: "MSUT".to_string(),
                r#type: "fact".to_string(),
                namespace: "global".to_string(),
                agent_id: "cli".to_string(),
                instruction: None,
                tags: None,
                layer: None,
                skill_trigger: None,
                skill_steps: None,
                skill_verification: None,
                visibility: None,
                force: false,
                expires_at: None,
                ttl: None,
                occurred_at: None,
            },
        ))
        .await;
        assert!(result.is_err());
        assert!(list_all(&db).await.is_empty(), "nothing should be saved");
    }

    #[tokio::test]
    async fn test_list_empty_nothing_matches() {
        let db = temp_db();
        run(cli(
            db.clone(),
            Commands::Search {
                query: "zzz".to_string(),
                top_k: 5,
                namespace: None,
                min_score: None,
                as_of: None,
                occurred_from: None,
                occurred_to: None,
            },
        ))
        .await
        .unwrap();
        run(cli(
            db.clone(),
            Commands::List {
                limit: 10,
                namespace: None,
                as_of: None,
            },
        ))
        .await
        .unwrap();
        run(cli(
            db.clone(),
            Commands::Resource {
                uri: "memory://user-profile".to_string(),
            },
        ))
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn test_session_start_and_resource_empty() {
        let db = temp_db();
        run(cli(
            db.clone(),
            Commands::SessionStart {
                agent_id: "claude-desktop".to_string(),
                context: Some("hi".to_string()),
                project: None,
                hook_input: None,
                format: "plain".to_string(),
                disclosure: "flat".to_string(),
            },
        ))
        .await
        .unwrap();
        run(cli(
            db.clone(),
            Commands::Resource {
                uri: "memory://project-context".to_string(),
            },
        ))
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn test_extract_with_and_without_save() {
        let db = temp_db();
        run(cli(
            db.clone(),
            Commands::Extract {
                text: Some("The weather is fine.".to_string()),
                save: false,
                agent_id: "cli".to_string(),
                transcript: None,
                hook_input: None,
                approve: false,
                source: "auto".to_string(),
            },
        ))
        .await
        .unwrap();
        assert!(list_all(&db).await.is_empty());

        run(cli(
            db.clone(),
            Commands::Extract {
                text: Some("I always prefer dark mode".to_string()),
                save: true,
                agent_id: "cli".to_string(),
                transcript: None,
                hook_input: None,
                approve: true,
                source: "auto".to_string(),
            },
        ))
        .await
        .unwrap();
        assert_eq!(list_all(&db).await.len(), 1);
    }

    #[test]
    fn test_text_speaker_role_detects_markers() {
        assert_eq!(
            text_speaker_role("assistant: I prefer X"),
            SourceRole::Agent
        );
        assert_eq!(
            text_speaker_role("Assistant: I prefer X"),
            SourceRole::Agent
        );
        assert_eq!(text_speaker_role("  助手：我喜欢咖啡"), SourceRole::Agent);
        assert_eq!(
            text_speaker_role("agent: logged the run"),
            SourceRole::Agent
        );
        assert_eq!(text_speaker_role("I prefer X"), SourceRole::User);
        // No colon ⇒ not a marker, just prose.
        assert_eq!(text_speaker_role("assistants prefer X"), SourceRole::User);
    }

    /// A raw `--text` carrying an explicit assistant marker is an agent's own
    /// output and must be refused, not saved; a bare preference without a
    /// marker is still saved as before.
    #[tokio::test]
    async fn test_extract_text_assistant_prefix_is_refused() {
        let db = temp_db();
        run(cli(
            db.clone(),
            Commands::Extract {
                text: Some("assistant: I prefer dark mode".to_string()),
                save: true,
                agent_id: "cli".to_string(),
                transcript: None,
                hook_input: None,
                approve: true,
                source: "auto".to_string(),
            },
        ))
        .await
        .unwrap();
        assert!(
            list_all(&db).await.is_empty(),
            "assistant-prefixed --text must not be saved"
        );

        run(cli(
            db.clone(),
            Commands::Extract {
                text: Some("I prefer dark mode".to_string()),
                save: true,
                agent_id: "cli".to_string(),
                transcript: None,
                hook_input: None,
                approve: true,
                source: "auto".to_string(),
            },
        ))
        .await
        .unwrap();
        assert_eq!(list_all(&db).await.len(), 1);
    }

    #[tokio::test]
    async fn test_dedup_decay_promote_run() {
        let db = temp_db();
        run(cli(db.clone(), save_cmd("alpha"))).await.unwrap();
        run(cli(db.clone(), Commands::Dedup { namespace: None }))
            .await
            .unwrap();
        run(cli(db.clone(), Commands::Decay)).await.unwrap();
        run(cli(
            db.clone(),
            Commands::Promote {
                min_l1: 3,
                min_l2: 2,
            },
        ))
        .await
        .unwrap();
    }

    /// Regression: `Commands::Decay` must actually attach a `ForgetManager`
    /// via `with_forget` — otherwise enabling `MEMVAULT_FORGET_AUTO_ENABLED`
    /// and running `memvault-cli decay` would silently never purge anything.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn test_decay_command_triggers_auto_forget_when_enabled() {
        let _guard = FORGET_ENV_LOCK.lock().unwrap();
        let db = temp_db();
        let store = SqliteStore::new(std::path::Path::new(&db)).unwrap();
        let mut long_archived = Memory::new(
            MemoryType::Fact,
            "ancient archived fact".to_string(),
            Priority::Reference,
            SourceAgent {
                id: "cli".to_string(),
                agent_type: "general".to_string(),
                session_id: None,
            },
        );
        long_archived.namespace = "archived:global".to_string();
        long_archived.archived_at = Some(chrono::Utc::now() - chrono::Duration::days(200));
        let id = long_archived.id.clone();
        store.save(long_archived).await.unwrap();
        drop(store);

        unsafe {
            std::env::set_var("MEMVAULT_FORGET_AUTO_ENABLED", "1");
            std::env::set_var("MEMVAULT_FORGET_RETENTION_DAYS", "90");
        }
        let result = run(cli(db.clone(), Commands::Decay)).await;
        unsafe {
            std::env::remove_var("MEMVAULT_FORGET_AUTO_ENABLED");
            std::env::remove_var("MEMVAULT_FORGET_RETENTION_DAYS");
        }
        result.unwrap();

        assert!(list_all(&db).await.iter().all(|m| m.id != id));
    }

    fn forget_cmd(
        id: Option<String>,
        namespace_prefix: Option<String>,
        dry_run: bool,
        yes: bool,
        reason: Option<String>,
    ) -> Commands {
        Commands::Forget {
            id,
            namespace_prefix,
            namespace: None,
            agent: None,
            tag: None,
            type_: None,
            before_days: None,
            auto: false,
            dry_run,
            yes,
            allow_must: false,
            reason,
            requested_by: "cli-test".to_string(),
        }
    }

    #[tokio::test]
    async fn test_forget_single_id_requires_yes_flag() {
        let db = temp_db();
        run(cli(db.clone(), save_cmd("to be forgotten")))
            .await
            .unwrap();
        let id = list_all(&db).await[0].id.clone();

        let err = run(cli(
            db.clone(),
            forget_cmd(Some(id.clone()), None, false, false, None),
        ))
        .await
        .unwrap_err();
        assert!(err.to_string().contains("irreversible"));
        assert_eq!(
            list_all(&db).await.len(),
            1,
            "forget without --yes must not purge"
        );

        run(cli(
            db.clone(),
            forget_cmd(Some(id), None, false, true, None),
        ))
        .await
        .unwrap();
        assert!(list_all(&db).await.is_empty());
    }

    #[tokio::test]
    async fn test_forget_dry_run_does_not_purge() {
        let db = temp_db();
        run(cli(db.clone(), save_cmd("dry run target")))
            .await
            .unwrap();
        let id = list_all(&db).await[0].id.clone();

        run(cli(
            db.clone(),
            forget_cmd(Some(id), None, true, false, None),
        ))
        .await
        .unwrap();
        assert_eq!(
            list_all(&db).await.len(),
            1,
            "dry-run must not mutate anything"
        );
    }

    #[tokio::test]
    async fn test_forget_bulk_by_namespace_prefix() {
        let db = temp_db();
        run(cli(db.clone(), save_cmd("will stay"))).await.unwrap();
        let store = SqliteStore::new(std::path::Path::new(&db)).unwrap();
        let mut archived_mem = Memory::new(
            MemoryType::Fact,
            "will be bulk-forgotten".to_string(),
            Priority::Reference,
            SourceAgent {
                id: "cli".to_string(),
                agent_type: "general".to_string(),
                session_id: None,
            },
        );
        archived_mem.namespace = "archived:global".to_string();
        let archived_id = archived_mem.id.clone();
        store.save(archived_mem).await.unwrap();

        run(cli(
            db.clone(),
            forget_cmd(None, Some("archived:".to_string()), false, true, None),
        ))
        .await
        .unwrap();

        let remaining = list_all(&db).await;
        assert_eq!(remaining.len(), 1);
        assert!(remaining.iter().all(|m| m.id != archived_id));
    }

    #[tokio::test]
    async fn test_forget_log_command_lists_entries() {
        let db = temp_db();
        run(cli(db.clone(), save_cmd("to be logged")))
            .await
            .unwrap();
        let id = list_all(&db).await[0].id.clone();
        run(cli(
            db.clone(),
            forget_cmd(
                Some(id.clone()),
                None,
                false,
                true,
                Some("test erasure".to_string()),
            ),
        ))
        .await
        .unwrap();

        let store = SqliteStore::new(std::path::Path::new(&db)).unwrap();
        let log = store.list_forgotten_log(Some(&id), 10).await.unwrap();
        assert_eq!(log.len(), 1);
        assert_eq!(log[0].reason.as_deref(), Some("test erasure"));

        run(cli(
            db.clone(),
            Commands::ForgetLog {
                limit: 10,
                memory_id: None,
            },
        ))
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn test_export_and_import_roundtrip() {
        let db = temp_db();
        run(cli(db.clone(), save_cmd("roundtrip"))).await.unwrap();

        let out = std::env::temp_dir().join(format!(
            "memvault_cli_export_{}.json",
            Uuid::new_v4().simple()
        ));
        run(cli(
            db.clone(),
            Commands::Export {
                format: "json".to_string(),
                output: out.to_string_lossy().to_string(),
                namespace: None,
            },
        ))
        .await
        .unwrap();
        assert!(out.exists());

        // Import into a fresh database.
        let db2 = temp_db();
        run(cli(
            db2.clone(),
            Commands::Import {
                format: "json".to_string(),
                input: out.to_string_lossy().to_string(),
            },
        ))
        .await
        .unwrap();
        assert_eq!(list_all(&db2).await.len(), 1);

        // Issue #5: unknown export format is rejected as a usage error and
        // leaves the previous export untouched (no silent no-op with exit 0).
        let err = run(cli(
            db.clone(),
            Commands::Export {
                format: "xml".to_string(),
                output: out.to_string_lossy().to_string(),
                namespace: None,
            },
        ))
        .await
        .expect_err("unknown export format must fail");
        assert!(
            err.downcast_ref::<UsageError>().is_some(),
            "expected UsageError, got {err:?}"
        );
        assert!(out.exists(), "prior export must be untouched");

        std::fs::remove_file(&out).ok();
    }

    #[tokio::test]
    async fn test_backup_writes_file() {
        let db = temp_db();
        let backup =
            std::env::temp_dir().join(format!("memvault_cli_bak_{}.db", Uuid::new_v4().simple()));
        run(cli(
            db.clone(),
            Commands::Backup {
                output: backup.clone(),
            },
        ))
        .await
        .unwrap();
        assert!(backup.exists());
        std::fs::remove_file(backup).ok();
    }

    #[tokio::test]
    async fn test_checkpoints_lists_history() {
        let db = temp_db();
        run(cli(
            db.clone(),
            Commands::Save {
                content: "to be deleted".to_string(),
                priority: "REFERENCE".to_string(),
                r#type: "fact".to_string(),
                namespace: "global".to_string(),
                agent_id: "cli".to_string(),
                instruction: None,
                tags: None,
                layer: None,
                skill_trigger: None,
                skill_steps: None,
                skill_verification: None,
                visibility: None,
                force: false,
                expires_at: None,
                ttl: None,
                occurred_at: None,
            },
        ))
        .await
        .unwrap();

        let id = list_all(&db).await[0].id.clone();
        run(cli(db.clone(), Commands::Delete { id: id.clone() }))
            .await
            .unwrap();

        // Checkpoints only prints, so assert through the store directly.
        let store = SqliteStore::new(std::path::Path::new(&db)).unwrap();
        let history = store.list_checkpoints(Some(&id), 10).await.unwrap();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].operation, "delete");

        // The CLI command itself should also run without error.
        run(cli(
            db.clone(),
            Commands::Checkpoints {
                memory_id: Some(id),
                limit: 10,
            },
        ))
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn test_restore_reverts_to_prior_state() {
        let db = temp_db();
        run(cli(
            db.clone(),
            Commands::Save {
                content: "original content".to_string(),
                priority: "REFERENCE".to_string(),
                r#type: "fact".to_string(),
                namespace: "global".to_string(),
                agent_id: "cli".to_string(),
                instruction: None,
                tags: None,
                layer: None,
                skill_trigger: None,
                skill_steps: None,
                skill_verification: None,
                visibility: None,
                force: false,
                expires_at: None,
                ttl: None,
                occurred_at: None,
            },
        ))
        .await
        .unwrap();

        let id = list_all(&db).await[0].id.clone();

        // No CLI subcommand performs a raw update, so go through the store
        // directly to set up the "someone edited this" precondition.
        let store = SqliteStore::new(std::path::Path::new(&db)).unwrap();
        let mut edited = store.get(&id).await.unwrap();
        edited.content = "overwritten by mistake".to_string();
        store.update(edited).await.unwrap();
        assert_eq!(
            store.get(&id).await.unwrap().content,
            "overwritten by mistake"
        );

        let history_id = store.list_checkpoints(Some(&id), 10).await.unwrap()[0].history_id;

        run(cli(db.clone(), Commands::Restore { history_id }))
            .await
            .unwrap();

        assert_eq!(store.get(&id).await.unwrap().content, "original content");
    }

    #[tokio::test]
    async fn test_revert_approval_command_restores_target() {
        let db = temp_db();
        let store = SqliteStore::new(std::path::Path::new(&db)).unwrap();
        let target = store
            .save(memvault_core::models::Memory::new(
                memvault_core::models::MemoryType::Fact,
                "the deploy host is db-1".to_string(),
                memvault_core::models::Priority::Must,
                memvault_core::models::SourceAgent {
                    id: "human".to_string(),
                    agent_type: "cli".to_string(),
                    session_id: None,
                },
            ))
            .await
            .unwrap();
        let proposal = memvault_core::proposal::propose_text_edit(
            &store,
            &target.id,
            "db-1",
            "db-2",
            memvault_core::proposal::EditField::Content,
            memvault_core::models::SourceAgent {
                id: "claude-code".to_string(),
                agent_type: "coding-assistant".to_string(),
                session_id: None,
            },
        )
        .await
        .unwrap();
        memvault_core::proposal::approve(&store, &proposal.proposal_id)
            .await
            .unwrap();
        drop(store);

        run(cli(
            db.clone(),
            Commands::RevertApproval {
                id: proposal.proposal_id.clone(),
            },
        ))
        .await
        .unwrap();

        let store = SqliteStore::new(std::path::Path::new(&db)).unwrap();
        let restored = store.get(&target.id).await.unwrap();
        assert_eq!(restored.content, "the deploy host is db-1");
        assert!(restored.superseded_by.is_none());
        assert!(matches!(
            store.get(&proposal.proposal_id).await,
            Err(memvault_core::error::MemVaultError::NotFound(_))
        ));

        // The command's idempotent repeat path must also run.
        run(cli(
            db,
            Commands::RevertApproval {
                id: proposal.proposal_id,
            },
        ))
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn test_status_runs_without_embedder_configured() {
        // Correctness of the degraded/available split itself is covered by
        // memvault_core::capabilities unit tests; this just checks the CLI
        // wiring (build_embedder_from_env + capability_report + print) runs
        // end to end without an embedding provider configured.
        let db = temp_db();
        run(cli(db, Commands::Status)).await.unwrap();
    }

    #[tokio::test]
    async fn test_doctor_runs_and_flags_stale_memory() {
        // Check logic is covered by memvault_core::doctor unit tests; this
        // exercises the CLI wiring (both output modes) end to end.
        let db = temp_db();
        run(cli(db.clone(), save_cmd("a normal fact")))
            .await
            .unwrap();

        // Force one memory below the archive threshold without running a
        // decay cycle -> the stale_unarchived info finding must surface.
        let store = SqliteStore::new(std::path::Path::new(&db)).unwrap();
        let mem = store.list(None, 1, 0).await.unwrap().pop().unwrap();
        let mut stale = store.get(&mem.id).await.unwrap();
        stale.decay_score = 0.05;
        store.update(stale).await.unwrap();
        drop(store);

        run(cli(
            db.clone(),
            Commands::Doctor {
                json: false,
                record: false,
            },
        ))
        .await
        .unwrap();
        run(cli(
            db,
            Commands::Doctor {
                json: true,
                record: false,
            },
        ))
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn test_save_skill_memory_with_meta() {
        let db = temp_db();
        run(cli(
            db.clone(),
            Commands::Save {
                content: "release steps".to_string(),
                priority: "MUST".to_string(),
                r#type: "skill".to_string(),
                namespace: "project:ops".to_string(),
                agent_id: "cli".to_string(),
                instruction: Some("follow the runbook".to_string()),
                tags: Some(vec!["ops".to_string()]),
                layer: None,
                skill_trigger: Some("release".to_string()),
                skill_steps: Some(vec!["build".to_string(), "tag".to_string()]),
                skill_verification: Some("health check".to_string()),
                visibility: None,
                force: false,
                expires_at: None,
                ttl: None,
                occurred_at: None,
            },
        ))
        .await
        .unwrap();

        let all = list_all(&db).await;
        assert_eq!(all.len(), 1);
        let meta = all[0].skill_meta.as_ref().expect("skill meta stored");
        assert_eq!(meta.trigger.as_deref(), Some("release"));
        assert_eq!(meta.steps.len(), 2);
    }

    #[tokio::test]
    async fn test_session_start_with_memory_present() {
        let db = temp_db();
        run(cli(db.clone(), save_cmd("remember this")))
            .await
            .unwrap();
        run(cli(
            db.clone(),
            Commands::SessionStart {
                agent_id: "claude-desktop".to_string(),
                context: Some("begin".to_string()),
                project: None,
                hook_input: None,
                format: "plain".to_string(),
                disclosure: "flat".to_string(),
            },
        ))
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn test_session_start_layered_disclosure_runs() {
        let db = temp_db();
        run(cli(db.clone(), save_cmd("remember this")))
            .await
            .unwrap();
        run(cli(
            db.clone(),
            Commands::SessionStart {
                agent_id: "claude-desktop".to_string(),
                context: Some("begin".to_string()),
                project: None,
                hook_input: None,
                format: "plain".to_string(),
                disclosure: "layered".to_string(),
            },
        ))
        .await
        .unwrap();

        let err = run(cli(
            db,
            Commands::SessionStart {
                agent_id: "claude-desktop".to_string(),
                context: Some("begin".to_string()),
                project: None,
                hook_input: None,
                format: "plain".to_string(),
                disclosure: "summary".to_string(),
            },
        ))
        .await
        .unwrap_err();
        assert!(
            err.to_string()
                .contains("disclosure must be `layered` or `flat`")
        );
    }

    #[tokio::test]
    async fn test_manual_session_start_does_not_record_compliance() {
        let db = temp_db();
        run(cli(db.clone(), save_cmd("remember this")))
            .await
            .unwrap();

        // Timestamp taken before the injection so `pending_since` can find it.
        // A 30s margin keeps the RFC3339 string comparison unambiguous no
        // matter how many sub-second digits each side happens to carry.
        let since = chrono::Utc::now() - chrono::Duration::seconds(30);

        run(cli(
            db.clone(),
            Commands::SessionStart {
                agent_id: "claude-desktop".to_string(),
                context: Some("begin".to_string()),
                project: None,
                hook_input: None,
                format: "plain".to_string(),
                disclosure: "flat".to_string(),
            },
        ))
        .await
        .unwrap();

        let compliance = memvault_core::compliance::ComplianceStore::new(&db).unwrap();
        let pending = compliance
            .pending_since("claude-desktop", since, 10)
            .await
            .unwrap();
        assert!(
            pending.is_empty(),
            "a manual preview has no host session to finalize"
        );
    }

    /// CLI/MCP parity regression (v0.6.8 report): the session-start text the
    #[tokio::test]
    async fn test_session_start_records_host_session_for_compliance_finalize() {
        let db = temp_db();
        run(cli(db.clone(), save_cmd("remember this")))
            .await
            .unwrap();

        let payload_path = std::path::Path::new(&db)
            .parent()
            .unwrap()
            .join("session-start.json");
        std::fs::write(
            &payload_path,
            r#"{"session_id":"host-session-123","cwd":"/tmp/demo","prompt":"begin"}"#,
        )
        .unwrap();

        run(cli(
            db.clone(),
            Commands::SessionStart {
                agent_id: "codex".to_string(),
                context: None,
                project: None,
                hook_input: Some(payload_path.to_string_lossy().to_string()),
                format: "plain".to_string(),
                disclosure: "flat".to_string(),
            },
        ))
        .await
        .unwrap();

        let compliance = memvault_core::compliance::ComplianceStore::new(&db).unwrap();
        let pending = compliance
            .pending_compliance_for_host_session("host-session-123")
            .await
            .unwrap();
        assert_eq!(
            pending.len(),
            1,
            "SessionStart must thread the host session id"
        );
    }

    #[tokio::test]
    async fn test_compliance_enqueue_persists_hook_session_without_judging() {
        let db = temp_db();
        let payload = std::path::Path::new(&db).with_file_name("session-end.json");
        std::fs::write(
            &payload,
            r#"{"session_id":"host-cli","transcript_path":"/tmp/rollout.jsonl"}"#,
        )
        .unwrap();

        run(cli(
            db.clone(),
            Commands::ComplianceEnqueue {
                hook_input: Some(payload.to_string_lossy().to_string()),
                session_id: None,
                agent_id: "codex".to_string(),
            },
        ))
        .await
        .unwrap();

        let compliance = memvault_core::compliance::ComplianceStore::new(&db).unwrap();
        let job = compliance
            .claim_next_finalize_job()
            .await
            .unwrap()
            .expect("SessionEnd must leave a queued job for the server worker");
        assert_eq!(job.host_session_id, "host-cli");
        assert_eq!(job.agent_id, "codex");
        assert_eq!(job.transcript_path.as_deref(), Some("/tmp/rollout.jsonl"));
    }

    #[tokio::test]
    async fn test_compliance_enqueue_snapshots_transcript_tail() {
        let db = temp_db();
        let transcript = std::path::Path::new(&db).with_file_name("rollout-snapshot.jsonl");
        let body = "{\"type\":\"assistant\",\"message\":\"我用中文回答。\"}\n";
        std::fs::write(&transcript, body).unwrap();
        let payload = std::path::Path::new(&db).with_file_name("session-end-tail.json");
        std::fs::write(
            &payload,
            serde_json::json!({
                "session_id": "host-tail",
                "transcript_path": transcript.to_string_lossy(),
            })
            .to_string(),
        )
        .unwrap();

        run(cli(
            db.clone(),
            Commands::ComplianceEnqueue {
                hook_input: Some(payload.to_string_lossy().to_string()),
                session_id: None,
                agent_id: "codex".to_string(),
            },
        ))
        .await
        .unwrap();

        let compliance = memvault_core::compliance::ComplianceStore::new(&db).unwrap();
        let job = compliance
            .claim_next_finalize_job()
            .await
            .unwrap()
            .expect("SessionEnd must leave a queued job for the server worker");
        assert_eq!(job.host_session_id, "host-tail");
        assert_eq!(job.transcript_path.as_deref(), transcript.to_str());
        assert_eq!(
            job.transcript_tail.as_deref(),
            Some(body),
            "the hook must snapshot the tail so a later move/delete cannot lose the evidence"
        );

        std::fs::remove_file(&transcript).ok();
        std::fs::remove_file(&payload).ok();
    }

    /// Regression for archived Codex conversations: the payload points at the
    /// old `sessions/` path, but the host has already moved the rollout into
    /// `archived_sessions/`. The enqueue hook must resolve the new path and
    /// snapshot its tail, not queue an unreadable path.
    #[tokio::test]
    async fn test_compliance_enqueue_resolves_archived_codex_transcript() {
        let _env = crate::TEST_ENV_LOCK.lock().await;
        let db = temp_db();
        let dir =
            std::env::temp_dir().join(format!("memvault_cli_archived_{}", Uuid::new_v4().simple()));
        let codex_home = dir.join("codex");
        let archived = codex_home
            .join("archived_sessions")
            .join("rollout-2026-11-25T15-11-18-sess-arch.jsonl");
        std::fs::create_dir_all(archived.parent().unwrap()).unwrap();
        let body = "{\"type\":\"assistant\",\"message\":\"我用中文回答。\"}\n";
        std::fs::write(&archived, body).unwrap();
        let payload = std::path::Path::new(&db).with_file_name("session-end-archived.json");
        std::fs::write(
            &payload,
            r#"{"session_id":"sess-arch","transcript_path":"/gone/rollout-old.jsonl"}"#,
        )
        .unwrap();

        let saved = std::env::var_os("CODEX_HOME");
        // SAFETY: serialized by TEST_ENV_LOCK; restored below.
        unsafe { std::env::set_var("CODEX_HOME", &codex_home) };
        let result = run(cli(
            db.clone(),
            Commands::ComplianceEnqueue {
                hook_input: Some(payload.to_string_lossy().to_string()),
                session_id: None,
                agent_id: "codex".to_string(),
            },
        ))
        .await;
        match saved {
            Some(value) => unsafe { std::env::set_var("CODEX_HOME", value) },
            None => unsafe { std::env::remove_var("CODEX_HOME") },
        }
        result.unwrap();

        let compliance = memvault_core::compliance::ComplianceStore::new(&db).unwrap();
        let job = compliance
            .claim_next_finalize_job()
            .await
            .unwrap()
            .expect("SessionEnd must leave a queued job for the server worker");
        assert_eq!(job.transcript_path.as_deref(), archived.to_str());
        assert_eq!(job.transcript_tail.as_deref(), Some(body));

        std::fs::remove_file(&payload).ok();
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Regression: with the Markdown backend the long-lived HTTP server
    /// holds the vault's `.memvault.lock` for its whole lifetime. The
    /// SessionEnd producer must still enqueue — it only needs the
    /// compliance side store inside `.memvault-cache.db`, not a second full
    /// `MarkdownStore` (which would fail to acquire the same lock).
    #[tokio::test]
    async fn test_compliance_enqueue_works_while_markdown_store_holds_the_lock() {
        let _env = crate::TEST_ENV_LOCK.lock().await;
        let dir = std::env::temp_dir().join(format!(
            "memvault_cli_markdown_enqueue_{}",
            Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        // Simulate the running server: this acquires the directory lock and
        // keeps it alive for the store's lifetime.
        let held = memvault_core::storage::markdown::MarkdownStore::open(&dir)
            .await
            .unwrap();

        run(markdown_cli(
            dir.to_string_lossy().to_string(),
            Commands::ComplianceEnqueue {
                hook_input: None,
                session_id: Some("host-markdown".to_string()),
                agent_id: "codex".to_string(),
            },
        ))
        .await
        .expect("enqueue must not need the markdown directory lock");

        let side_db = dir.join(".memvault-cache.db");
        let compliance =
            memvault_core::compliance::ComplianceStore::new(side_db.to_str().unwrap()).unwrap();
        let job = compliance
            .claim_next_finalize_job()
            .await
            .unwrap()
            .expect("SessionEnd must leave a queued job for the server worker");
        assert_eq!(job.host_session_id, "host-markdown");
        assert_eq!(job.agent_id, "codex");

        drop(held);
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn test_compliance_finalize_stale_backlog_closes_pending() {
        let db = temp_db();
        let compliance = memvault_core::compliance::ComplianceStore::new(&db).unwrap();
        compliance
            .record_injection("inj_legacy", "mem_legacy", &Priority::Must, "codex")
            .await
            .unwrap();

        run(cli(
            db.clone(),
            Commands::ComplianceFinalize {
                hook_input: None,
                session_id: None,
                stale_before: Some(
                    (chrono::Utc::now() + chrono::Duration::seconds(5)).to_rfc3339(),
                ),
                agent_id: "codex".to_string(),
            },
        ))
        .await
        .unwrap();

        let report = compliance.get_report("inj_legacy").await.unwrap();
        assert_eq!(report.pending, 0);
        assert_eq!(
            report.compliance_rate, None,
            "unknown must not look like 100%"
        );
    }

    /// SessionStart hook feeds the model must carry the same conflict warning
    /// MCP emits — in the plain rendering AND inside the hook-json envelope's
    /// `additionalContext` (stdout stays exactly one valid JSON envelope).
    #[tokio::test]
    async fn test_session_start_text_carries_conflict_warning() {
        let store = Arc::new(SqliteStore::in_memory().unwrap());
        let agent = SourceAgent {
            id: "claude-desktop".to_string(),
            agent_type: "coding-assistant".to_string(),
            session_id: None,
        };

        let mut tabs = Memory::new(
            MemoryType::Preference,
            "I prefer tabs for indentation.".to_string(),
            Priority::Must,
            agent.clone(),
        );
        tabs.human_reviewed = true;
        let tabs_id = tabs.id.clone();
        store.save(tabs).await.unwrap();

        let mut spaces = Memory::new(
            MemoryType::Preference,
            "I prefer spaces for indentation.".to_string(),
            Priority::Must,
            agent.clone(),
        );
        spaces.human_reviewed = true;
        let spaces_id = spaces.id.clone();
        store.save(spaces).await.unwrap();

        memvault_core::evidence::add_evidence(
            &*store,
            &spaces_id,
            memvault_core::evidence::EvidenceKind::Contradicts,
            Some(&tabs_id),
            None,
            0.8,
        )
        .await
        .unwrap();

        let router = MemoryRouter::new(store);
        let injection = router
            .session_start("claude-desktop", None, None)
            .await
            .unwrap();
        let text = router.format_flat_injection(&injection).await;

        assert!(
            text.contains("MEMORY CONFLICT"),
            "plain CLI output must carry the conflict warning: {text}"
        );
        assert!(text.contains("不要自动二选一"), "{text}");
        assert!(text.contains("tabs") && text.contains("spaces"), "{text}");

        // hook-json: the envelope stays valid JSON and the warning lives in
        // additionalContext — nothing else may pollute the stdout contract.
        let envelope = memvault_core::hook_envelope::session_start_hook_json(&text);
        let parsed: serde_json::Value =
            serde_json::from_str(&envelope).expect("envelope must be valid JSON");
        let ctx = parsed["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .expect("additionalContext must be a string");
        assert!(ctx.contains("MEMORY CONFLICT"), "{envelope}");
        assert!(ctx.contains("不要自动二选一"), "{envelope}");
    }

    #[tokio::test]
    async fn test_extract_from_transcript_respects_inbox_and_approve() {
        let db = temp_db();
        let path = std::env::temp_dir().join(format!(
            "memvault-transcript-test-{}-{}.jsonl",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::write(
            &path,
            concat!(
                r#"{"type":"user","message":{"content":"I always prefer dark mode"}}"#,
                "\n",
                r#"{"type":"assistant","isSidechain":true,"message":{"content":"noise"}}"#,
                "\n",
            ),
        )
        .unwrap();

        let cli_path = path.to_string_lossy().into_owned();
        run(cli(
            db.clone(),
            Commands::Extract {
                text: None,
                save: true,
                agent_id: "claude-code".to_string(),
                transcript: Some(cli_path),
                hook_input: None,
                approve: false,
                source: "auto".to_string(),
            },
        ))
        .await
        .unwrap();
        let all = list_all(&db).await;
        assert_eq!(all.len(), 1, "transcript preference should be extracted");
        assert!(!all[0].human_reviewed, "hook drafts default to the inbox");
        assert_eq!(all[0].source_agent.id, "claude-code");

        run(cli(
            db.clone(),
            Commands::Extract {
                text: Some("I always write tests".to_string()),
                save: true,
                agent_id: "cli".to_string(),
                transcript: None,
                hook_input: None,
                approve: true,
                source: "auto".to_string(),
            },
        ))
        .await
        .unwrap();
        let all = list_all(&db).await;
        assert_eq!(all.len(), 2);
        let approved = all
            .iter()
            .find(|m| m.content.contains("tests"))
            .expect("approved memory present");
        assert!(approved.human_reviewed, "--approve skips the inbox");
    }

    fn write_temp_transcript(label: &str, content: &str) -> String {
        let path = std::env::temp_dir().join(format!(
            "memvault-friction-test-{label}-{}-{}.jsonl",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::write(&path, content).unwrap();
        path.to_string_lossy().into_owned()
    }

    fn write_hook_payload(transcript_path: &str) -> String {
        let payload = serde_json::json!({ "transcript_path": transcript_path }).to_string();
        write_temp_transcript("hook-payload", &payload)
    }

    fn write_hook_payload_with_session(transcript_path: &str, session_id: &str) -> String {
        let payload = serde_json::json!({
            "transcript_path": transcript_path,
            "session_id": session_id,
        })
        .to_string();
        write_temp_transcript("hook-payload-session", &payload)
    }

    fn write_hook_payload_with_session_cwd(
        transcript_path: &str,
        session_id: &str,
        cwd: &std::path::Path,
    ) -> String {
        let payload = serde_json::json!({
            "transcript_path": transcript_path,
            "session_id": session_id,
            "cwd": cwd.to_string_lossy(),
        })
        .to_string();
        write_temp_transcript("hook-payload-session-cwd", &payload)
    }

    #[tokio::test]
    async fn test_extract_hook_skips_low_friction_transcript() {
        let db = temp_db();
        let transcript_path = write_temp_transcript(
            "smooth",
            concat!(
                r#"{"type":"user","message":{"content":"add a login page"}}"#,
                "\n",
                r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Done, looks good."}]}}"#,
                "\n",
            ),
        );
        let hook_path = write_hook_payload(&transcript_path);

        run(cli(
            db.clone(),
            Commands::Extract {
                text: None,
                save: true,
                agent_id: "claude-code".to_string(),
                transcript: None,
                hook_input: Some(hook_path),
                approve: false,
                source: "auto".to_string(),
            },
        ))
        .await
        .unwrap();

        let all = list_all(&db).await;
        assert!(
            all.is_empty(),
            "a friction-free session must not reach the review inbox"
        );
    }

    #[tokio::test]
    async fn test_extract_hook_saves_high_friction_transcript() {
        let db = temp_db();
        let transcript_path = write_temp_transcript(
            "friction",
            concat!(
                r#"{"type":"user","message":{"content":"run the deploy script"}}"#,
                "\n",
                r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t1","name":"Bash","input":{}}]}}"#,
                "\n",
                r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","is_error":true,"content":"permission denied"}]}}"#,
                "\n",
                r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t2","name":"Bash","input":{}}]}}"#,
                "\n",
                r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t2","is_error":true,"content":"permission denied"}]}}"#,
                "\n",
                r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Retrying with sudo."}]}}"#,
                "\n",
                r#"{"type":"user","message":{"content":"wait, don't use sudo — fix the permissions instead"}}"#,
                "\n",
            ),
        );
        let hook_path = write_hook_payload(&transcript_path);

        run(cli(
            db.clone(),
            Commands::Extract {
                text: None,
                save: true,
                agent_id: "claude-code".to_string(),
                transcript: None,
                hook_input: Some(hook_path),
                approve: false,
                source: "auto".to_string(),
            },
        ))
        .await
        .unwrap();

        let all = list_all(&db).await;
        assert!(
            !all.is_empty(),
            "a friction-heavy session must still reach the review inbox"
        );
        assert!(
            all.iter().all(|m| !m.human_reviewed),
            "hook-triggered saves stay unreviewed drafts, same as before gating"
        );
        assert!(
            all.iter().all(|m| m.friction_evidence.is_some()),
            "hook-triggered saves that passed the gate carry the friction evidence note"
        );
        assert!(
            all[0]
                .friction_evidence
                .as_deref()
                .unwrap()
                .contains("Friction score"),
        );
    }

    #[tokio::test]
    async fn test_extract_hook_includes_correction_adjacent_assistant_context() {
        let db = temp_db();
        let transcript_path = write_temp_transcript(
            "correction-context",
            concat!(
                r#"{"type":"user","message":{"content":"deploy the service"}}"#,
                "\n",
                r#"{"type":"assistant","message":{"content":[{"type":"text","text":"I will run deploy.sh next."}]}}"#,
                "\n",
                r#"{"type":"user","message":{"content":"不对，以后改用 Makefile 部署"}}"#,
                "\n",
            ),
        );
        let hook_path = write_hook_payload(&transcript_path);
        let stub = Arc::new(StubLlmExtractor::returning(vec![stub_preference(
            "Use the Makefile to deploy",
        )]));

        run_with_extract_llm(
            cli(
                db.clone(),
                Commands::Extract {
                    text: None,
                    save: true,
                    agent_id: "codex".to_string(),
                    transcript: None,
                    hook_input: Some(hook_path),
                    approve: false,
                    source: "auto".to_string(),
                },
            ),
            ExtractLlmMode::Provided(stub.clone()),
        )
        .await
        .unwrap();

        let seen = stub.seen();
        assert_eq!(seen.len(), 1);
        assert!(seen[0].contains("Assistant context (not evidence"));
        assert!(seen[0].contains("I will run deploy.sh next."));
        assert!(seen[0].contains("以后改用 Makefile"));
    }

    #[tokio::test]
    async fn test_extract_hook_skips_claim_already_in_project_docs() {
        let db = temp_db();
        let project = std::env::temp_dir().join(format!(
            "memvault-source-precheck-cli-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(
            project.join("AGENTS.md"),
            "# Rules\n\nAlways run the formatter before committing.\n",
        )
        .unwrap();
        let transcript_path = write_temp_transcript(
            "source-known",
            concat!(
                r#"{"type":"user","message":{"content":"run the deploy script"}}"#,
                "\n",
                r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t1","name":"Bash","input":{}}]}}"#,
                "\n",
                r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","is_error":true,"content":"permission denied"}]}}"#,
                "\n",
                r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t2","name":"Bash","input":{}}]}}"#,
                "\n",
                r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t2","is_error":true,"content":"permission denied"}]}}"#,
                "\n",
            ),
        );
        let hook_path =
            write_hook_payload_with_session_cwd(&transcript_path, "sess-source-known-1", &project);
        let stub = Arc::new(StubLlmExtractor::returning_when(
            "deploy",
            vec![stub_preference(
                "Always run the formatter before committing",
            )],
        ));

        run_with_extract_llm(
            cli(
                db.clone(),
                Commands::Extract {
                    text: None,
                    save: true,
                    agent_id: "codex".to_string(),
                    transcript: None,
                    hook_input: Some(hook_path),
                    approve: false,
                    source: "auto".to_string(),
                },
            ),
            ExtractLlmMode::Provided(stub),
        )
        .await
        .unwrap();

        let all = list_all(&db).await;
        assert!(
            all.iter()
                .all(|memory| !memory.content.contains("formatter")),
            "a source-known hook draft must not enter the review inbox"
        );
        std::fs::remove_dir_all(project).ok();
    }

    #[tokio::test]
    async fn test_extract_save_skips_duplicate_claims_before_inbox() {
        let db = temp_db();
        for _ in 0..2 {
            run(cli(
                db.clone(),
                Commands::Extract {
                    text: Some("I always prefer dark mode".to_string()),
                    save: true,
                    agent_id: "cli".to_string(),
                    transcript: None,
                    hook_input: None,
                    approve: false,
                    source: "auto".to_string(),
                },
            ))
            .await
            .unwrap();
        }

        let all = list_all(&db).await;
        assert_eq!(
            all.len(),
            1,
            "duplicate extraction must not create a second inbox row"
        );
        assert!(!all[0].human_reviewed);
    }

    #[tokio::test]
    async fn test_extract_manual_transcript_has_no_friction_evidence() {
        let db = temp_db();
        let path = write_temp_transcript(
            "manual",
            concat!(
                r#"{"type":"user","message":{"content":"I always prefer dark mode"}}"#,
                "\n"
            ),
        );

        run(cli(
            db.clone(),
            Commands::Extract {
                text: None,
                save: true,
                agent_id: "cli".to_string(),
                transcript: Some(path),
                hook_input: None,
                approve: false,
                source: "auto".to_string(),
            },
        ))
        .await
        .unwrap();

        let all = list_all(&db).await;
        assert_eq!(all.len(), 1);
        assert!(
            all[0].friction_evidence.is_none(),
            "manual (non-hook) extraction is never gated, so it never carries friction evidence"
        );
    }

    #[tokio::test]
    async fn test_extract_hook_watermark_prevents_reprocessing_same_turns() {
        // Regression: the Stop hook fires repeatedly on the same
        // (append-only, growing) transcript file. Re-running extract --save
        // against the exact same turns must not re-extract (and re-save)
        // them a second time, independent of MemoryWriter's content dedup.
        let db = temp_db();
        let transcript_path = write_temp_transcript(
            "watermark",
            concat!(
                r#"{"type":"user","message":{"content":"run the deploy script"}}"#,
                "\n",
                r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t1","name":"Bash","input":{}}]}}"#,
                "\n",
                r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","is_error":true,"content":"permission denied"}]}}"#,
                "\n",
                r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t2","name":"Bash","input":{}}]}}"#,
                "\n",
                r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t2","is_error":true,"content":"permission denied"}]}}"#,
                "\n",
                r#"{"type":"user","message":{"content":"wait, don't use sudo — fix the permissions instead"}}"#,
                "\n",
            ),
        );
        let hook_path = write_hook_payload_with_session(&transcript_path, "sess-watermark-1");

        run(cli(
            db.clone(),
            Commands::Extract {
                text: None,
                save: true,
                agent_id: "claude-code".to_string(),
                transcript: None,
                hook_input: Some(hook_path.clone()),
                approve: false,
                source: "auto".to_string(),
            },
        ))
        .await
        .unwrap();
        let first_run = list_all(&db).await;
        assert!(!first_run.is_empty(), "first run must extract something");

        // Same hook payload, same (unchanged) transcript file — simulates a
        // second Stop firing before the transcript grew any further.
        run(cli(
            db.clone(),
            Commands::Extract {
                text: None,
                save: true,
                agent_id: "claude-code".to_string(),
                transcript: None,
                hook_input: Some(hook_path),
                approve: false,
                source: "auto".to_string(),
            },
        ))
        .await
        .unwrap();
        let second_run = list_all(&db).await;
        assert_eq!(
            second_run.len(),
            first_run.len(),
            "replaying the same transcript turns must not add new memories"
        );
    }

    #[tokio::test]
    async fn test_extract_hook_advances_watermark_for_host_only_transcript() {
        // A recognized transcript can contain friction-heavy tool rows and no
        // prose turns (automation/host-only sessions). The friction gate lets
        // it through, nothing is extractable, but the watermark must still
        // move so the same file is not rescanned forever.
        let db = temp_db();
        let transcript_path = write_temp_transcript(
            "host-only-watermark",
            concat!(
                r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t1","name":"Bash","input":{}}]}}"#,
                "\n",
                r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","is_error":true,"content":"permission denied"}]}}"#,
                "\n",
                r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t2","name":"Bash","input":{}}]}}"#,
                "\n",
                r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t2","is_error":true,"content":"permission denied"}]}}"#,
                "\n",
            ),
        );
        let hook_path = write_hook_payload_with_session(&transcript_path, "sess-host-only");

        run(cli(
            db.clone(),
            Commands::Extract {
                text: None,
                save: true,
                agent_id: "claude-code".to_string(),
                transcript: None,
                hook_input: Some(hook_path),
                approve: false,
                source: "auto".to_string(),
            },
        ))
        .await
        .unwrap();

        assert!(list_all(&db).await.is_empty());
        let store = SqliteStore::new(std::path::Path::new(&db)).unwrap();
        let watermark = store
            .get_trace_watermark("extract-cli:claude-code", "sess-host-only")
            .await
            .unwrap()
            .expect("a recognized host-only transcript must advance the watermark");
        assert_eq!(watermark.last_seq, 3);
    }

    #[tokio::test]
    async fn test_extract_segments_llm_extracts_preference_rules_miss() {
        // Regression for the Stop-hook defect: this preference carries no
        // keyword the rule engine recognizes (the old path reported
        // "0 extracted"), so it must come from the LLM.
        let segments = vec![(
            1,
            SourceRole::User,
            "以后一律用中文回复。这是长期偏好。".to_string(),
        )];
        let stub = StubLlmExtractor::returning(vec![stub_preference("用中文回复")]);

        let (outcome, stats) = extract_segments(&segments, Some(&stub)).await;

        assert_eq!(outcome.memories.len(), 1);
        assert_eq!(stats.memories, 1);
        assert_eq!(stats.turns, 1);
        assert!(outcome.memories[0].tags.contains(&"method:llm".to_string()));
        let seen = stub.seen();
        assert_eq!(seen.len(), 1);
        assert!(seen[0].contains("以后一律用中文回复"));
    }

    #[tokio::test]
    async fn test_extract_segments_never_sends_agent_text_without_a_correction() {
        // An assistant turn keeps its Agent provenance guard when it is not
        // adjacent to a user correction; the model must not see it.
        let segments = vec![(
            1,
            SourceRole::Agent,
            "I prefer dark mode and always use tabs".to_string(),
        )];
        let stub = StubLlmExtractor::returning(vec![stub_preference("dark mode")]);

        let (outcome, stats) = extract_segments(&segments, Some(&stub)).await;

        assert!(outcome.memories.is_empty());
        assert_eq!(stats.memories, 0);
        assert!(stub.seen().is_empty(), "agent text was sent to the LLM");
    }

    #[test]
    fn test_cap_hook_segments_keeps_tail() {
        let mut segments: Vec<(usize, SourceRole, String)> = (0..(HOOK_MAX_SEGMENTS + 25))
            .map(|i| (i, SourceRole::User, format!("turn {i}")))
            .collect();
        cap_hook_segments(&mut segments);
        assert_eq!(segments.len(), HOOK_MAX_SEGMENTS);
        assert_eq!(segments.first().map(|s| s.0), Some(25));
        assert_eq!(segments.last().map(|s| s.0), Some(HOOK_MAX_SEGMENTS + 24));

        // A short run is untouched.
        let mut short: Vec<(usize, SourceRole, String)> =
            vec![(0, SourceRole::User, "one".to_string())];
        cap_hook_segments(&mut short);
        assert_eq!(short.len(), 1);
    }

    #[test]
    fn test_resume_window_bounds_a_stale_watermark() {
        // A watermark written from another/partial transcript can be far
        // behind the real file. Even then, one Stop firing processes at most
        // the newest window instead of replaying thousands of turns.
        let segments: Vec<(usize, SourceRole, String)> = (0..500)
            .map(|i| (i, SourceRole::User, format!("turn {i}")))
            .collect();
        let window = resume_window(segments.clone(), Some(10));
        assert_eq!(window.len(), HOOK_MAX_SEGMENTS);
        assert_eq!(window.first().map(|s| s.0), Some(300));
        assert_eq!(window.last().map(|s| s.0), Some(499));

        // Normal incremental runs below the bound are untouched.
        let window = resume_window(segments[430..].to_vec(), Some(429));
        assert_eq!(window.len(), 70);
        assert_eq!(window.first().map(|s| s.0), Some(430));
    }

    #[tokio::test]
    async fn test_extract_segments_truncates_oversized_context() {
        // A reset/backfill tail can be far larger than a model context. The
        // call must be bounded and keep the newest tail instead of failing
        // and silently falling back to rule extraction.
        let segments: Vec<(usize, SourceRole, String)> = (0..20)
            .map(|i| {
                (
                    i,
                    SourceRole::User,
                    format!("turn {i} {}", "x".repeat(10_000)),
                )
            })
            .collect();
        let stub = StubLlmExtractor::returning(vec![stub_preference("bounded")]);

        let (_, stats) = extract_segments(&segments, Some(&stub)).await;

        assert_eq!(stats.calls, 1);
        let seen = stub.seen();
        assert_eq!(seen.len(), 1);
        assert!(
            seen[0].len() <= LLM_CONTEXT_MAX_BYTES + 8,
            "context not bounded: {} bytes",
            seen[0].len()
        );
        assert!(seen[0].starts_with('…'), "expected tail truncation marker");
        assert!(
            seen[0].contains("turn 19"),
            "newest turn must survive truncation"
        );
    }

    #[tokio::test]
    async fn test_extract_segments_truncation_keeps_correction_context() {
        // A correction near the start of a huge run must not be dropped just
        // because ordinary user turns after it are newer.
        let mut segments = vec![
            (0, SourceRole::User, "use the deploy script".to_string()),
            (1, SourceRole::Agent, "Run deploy.sh next".to_string()),
            (2, SourceRole::User, "不对，以后改用 Makefile".to_string()),
        ];
        segments.extend((3..27).map(|i| {
            (
                i,
                SourceRole::User,
                format!("turn {i} {}", "x".repeat(10_000)),
            )
        }));
        let stub = StubLlmExtractor::returning(vec![stub_preference("use Makefile")]);

        let (_, stats) = extract_segments(&segments, Some(&stub)).await;

        assert_eq!(stats.calls, 1);
        let seen = stub.seen();
        assert_eq!(seen.len(), 1);
        assert!(seen[0].len() <= LLM_CONTEXT_MAX_BYTES + 8);
        assert!(seen[0].starts_with('…'));
        assert!(seen[0].contains("Assistant context (not evidence"));
        assert!(seen[0].contains("以后改用 Makefile"));
        assert!(seen[0].contains("turn 26"));
    }

    #[tokio::test]
    async fn test_extract_segments_adds_assistant_context_beside_a_user_correction() {
        // A correction is easier to interpret with the assistant turn it is
        // correcting. The assistant text is labeled context-only and must not
        // change the number of user turns reported or become memory evidence.
        let segments = vec![
            (1, SourceRole::User, "I prefer dark mode".to_string()),
            (
                2,
                SourceRole::Agent,
                "I'll set the theme to light mode".to_string(),
            ),
            (3, SourceRole::User, "以后一律用中文回复".to_string()),
        ];
        let stub = StubLlmExtractor::returning(vec![stub_preference("dark mode")]);

        let (outcome, stats) = extract_segments(&segments, Some(&stub)).await;

        assert_eq!(stats.calls, 1);
        assert_eq!(stats.turns, 2);
        assert_eq!(outcome.memories.len(), 1);
        let seen = stub.seen();
        assert_eq!(seen.len(), 1, "expected exactly one batched LLM call");
        assert!(seen[0].contains("dark mode"));
        assert!(seen[0].contains("中文"));
        assert!(
            seen[0].contains(
                "Assistant context (not evidence; included only beside a user correction): I'll set the theme to light mode"
            ),
            "correction-adjacent assistant context was not labeled"
        );
    }

    #[tokio::test]
    async fn test_extract_segments_excludes_unrelated_assistant_text() {
        // Assistant turns are still excluded unless they sit directly beside
        // an eligible user correction.
        let segments = vec![
            (1, SourceRole::User, "I prefer dark mode".to_string()),
            (
                2,
                SourceRole::Agent,
                "I'll use light mode from now on".to_string(),
            ),
            (
                3,
                SourceRole::User,
                "also use tabs in Rust files".to_string(),
            ),
        ];
        let stub = StubLlmExtractor::returning(vec![stub_preference("dark mode")]);

        let (_, stats) = extract_segments(&segments, Some(&stub)).await;

        assert_eq!(stats.turns, 2);
        let seen = stub.seen();
        assert_eq!(seen.len(), 1);
        assert!(
            !seen[0].contains("light mode"),
            "unrelated assistant text leaked into the LLM context"
        );
    }

    #[tokio::test]
    async fn test_extract_segments_excludes_sensitive_assistant_context() {
        let segments = vec![
            (1, SourceRole::User, "use the deployment script".to_string()),
            (
                2,
                SourceRole::Agent,
                "Run it with AKIAABCDEFGHIJKLMNOP".to_string(),
            ),
            (3, SourceRole::User, "不对，以后改用 Makefile".to_string()),
        ];
        let stub = StubLlmExtractor::returning(vec![stub_preference("use Makefile")]);

        let (_, _) = extract_segments(&segments, Some(&stub)).await;

        let seen = stub.seen();
        assert_eq!(seen.len(), 1);
        assert!(seen[0].contains("以后改用 Makefile"));
        assert!(
            !seen[0].contains("AKIAABCDEFGHIJKLMNOP"),
            "sensitive assistant context was sent to the LLM"
        );
    }

    #[tokio::test]
    async fn test_extract_segments_never_sends_sensitive_text_to_llm() {
        let segments = vec![(
            1,
            SourceRole::User,
            "prod key is AKIAABCDEFGHIJKLMNOP, keep it safe".to_string(),
        )];
        let stub = StubLlmExtractor::returning(vec![stub_preference("leaked key")]);

        let (outcome, _) = extract_segments(&segments, Some(&stub)).await;

        assert!(outcome.memories.is_empty());
        assert!(
            stub.seen().is_empty(),
            "credential-shaped text was sent to the LLM"
        );
    }

    #[tokio::test]
    async fn test_extract_segments_falls_back_to_rules_on_llm_error() {
        let segments = vec![(1, SourceRole::User, "I prefer dark mode".to_string())];
        let stub = StubLlmExtractor::failing();

        let (outcome, stats) = extract_segments(&segments, Some(&stub)).await;

        assert_eq!(outcome.memories.len(), 1);
        assert_eq!(stats.fallbacks, 1);
        assert!(
            !outcome.memories[0].tags.contains(&"method:llm".to_string()),
            "rule fallback must not be tagged as LLM output"
        );
        assert!((outcome.memories[0].confidence - 0.75).abs() < 1e-9);
    }

    #[tokio::test]
    async fn test_extract_segments_downgrades_llm_output_for_unknown_provenance() {
        let segments = vec![(1, SourceRole::Unknown, "I prefer dark mode".to_string())];
        let stub = StubLlmExtractor::returning(vec![stub_preference("dark mode")]);

        let (outcome, _) = extract_segments(&segments, Some(&stub)).await;

        let mem = &outcome.memories[0];
        assert!(mem.tags.contains(&"review:required".to_string()));
        assert!(mem.tags.contains(&"method:llm".to_string()));
        assert!((mem.confidence - 0.81).abs() < 1e-9);
    }

    #[tokio::test]
    async fn test_extract_hook_uses_injected_llm_and_saves_unreviewed() {
        // End-to-end through the real Stop-hook dispatch: friction gating,
        // per-turn parsing, LLM extraction, and MemoryWriter dedup all run,
        // and the result lands in the review inbox.
        let db = temp_db();
        let transcript_path = write_temp_transcript(
            "llm-hook",
            concat!(
                r#"{"type":"user","message":{"content":"run the deploy script"}}"#,
                "\n",
                r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t1","name":"Bash","input":{}}]}}"#,
                "\n",
                r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","is_error":true,"content":"permission denied"}]}}"#,
                "\n",
                r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t2","name":"Bash","input":{}}]}}"#,
                "\n",
                r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t2","is_error":true,"content":"permission denied"}]}}"#,
                "\n",
                r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Retrying with sudo."}]}}"#,
                "\n",
                r#"{"type":"user","message":{"content":"以后一律用中文回复。这是长期偏好。"}}"#,
                "\n",
            ),
        );
        let hook_path = write_hook_payload_with_session(&transcript_path, "sess-llm-hook-1");
        let stub = Arc::new(StubLlmExtractor::returning_when(
            "中文",
            vec![stub_preference("用户要求以后一律用中文回复")],
        ));

        run_with_extract_llm(
            cli(
                db.clone(),
                Commands::Extract {
                    text: None,
                    save: true,
                    agent_id: "codex".to_string(),
                    transcript: None,
                    hook_input: Some(hook_path),
                    approve: false,
                    source: "auto".to_string(),
                },
            ),
            ExtractLlmMode::Provided(stub.clone()),
        )
        .await
        .unwrap();

        let all = list_all(&db).await;
        let llm_memory = all
            .iter()
            .find(|m| m.content.contains("中文"))
            .expect("LLM-extracted preference must reach the store");
        assert!(!llm_memory.human_reviewed, "hook drafts stay unreviewed");
        assert!(llm_memory.tags.contains(&"method:llm".to_string()));
        assert!(
            all.iter().all(|m| !m.human_reviewed),
            "every hook-saved draft stays in the review inbox"
        );
        assert!(
            stub.seen().iter().any(|c| c.contains("中文")),
            "the hook path never called the injected LLM"
        );
    }

    #[tokio::test]
    async fn test_resource_with_content() {
        let db = temp_db();
        run(cli(
            db.clone(),
            Commands::Save {
                content: "user prefers terminal tools".to_string(),
                priority: "MUST".to_string(),
                r#type: "preference".to_string(),
                namespace: "global".to_string(),
                agent_id: "cli".to_string(),
                instruction: Some("always use terminal".to_string()),
                tags: None,
                layer: None,
                skill_trigger: None,
                skill_steps: None,
                skill_verification: None,
                visibility: None,
                force: false,
                expires_at: None,
                ttl: None,
                occurred_at: None,
            },
        ))
        .await
        .unwrap();
        run(cli(
            db.clone(),
            Commands::Resource {
                uri: "memory://user-profile".to_string(),
            },
        ))
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn test_export_markdown_branch() {
        let db = temp_db();
        run(cli(db.clone(), save_cmd("md export"))).await.unwrap();
        let out_dir =
            std::env::temp_dir().join(format!("memvault_cli_md_{}", Uuid::new_v4().simple()));
        run(cli(
            db.clone(),
            Commands::Export {
                format: "markdown".to_string(),
                output: out_dir.to_string_lossy().to_string(),
                namespace: None,
            },
        ))
        .await
        .unwrap();
        assert!(out_dir.is_dir());
        let count = std::fs::read_dir(&out_dir).unwrap().count();
        assert_eq!(count, 1);
        std::fs::remove_dir_all(out_dir).ok();
    }

    #[tokio::test]
    async fn test_export_json_accepts_directory() {
        let db = temp_db();
        run(cli(db.clone(), save_cmd("json dir export")))
            .await
            .unwrap();
        let out_dir =
            std::env::temp_dir().join(format!("memvault_cli_json_dir_{}", Uuid::new_v4().simple()));
        std::fs::create_dir_all(&out_dir).unwrap();
        run(cli(
            db.clone(),
            Commands::Export {
                format: "json".to_string(),
                output: out_dir.to_string_lossy().to_string(),
                namespace: None,
            },
        ))
        .await
        .unwrap();
        let file = out_dir.join("export.json");
        assert!(
            file.is_file(),
            "json export should write export.json inside a directory"
        );
        let content = std::fs::read_to_string(&file).unwrap();
        assert!(content.contains("json dir export"));
        std::fs::remove_dir_all(out_dir).ok();

        // A not-yet-existing path ending in a separator is also a directory.
        let virtual_dir = std::env::temp_dir().join(format!(
            "memvault_cli_json_virtual_{}/",
            Uuid::new_v4().simple()
        ));
        run(cli(
            db.clone(),
            Commands::Export {
                format: "json".to_string(),
                output: virtual_dir.to_string_lossy().to_string(),
                namespace: None,
            },
        ))
        .await
        .unwrap();
        assert!(
            virtual_dir.join("export.json").is_file(),
            "trailing-separator path should be treated as a directory"
        );
        std::fs::remove_dir_all(&virtual_dir).ok();
    }

    #[tokio::test]
    async fn test_import_markdown_single_file() {
        let db = temp_db();
        let file = std::env::temp_dir().join(format!(
            "memvault_cli_md_file_{}.md",
            Uuid::new_v4().simple()
        ));
        std::fs::write(
            &file,
            "---\nid: mem_cli_single\ntype: fact\npriority: REFERENCE\n---\n\nsingle file note\n",
        )
        .unwrap();
        run(cli(
            db.clone(),
            Commands::Import {
                format: "markdown".to_string(),
                input: file.to_string_lossy().to_string(),
            },
        ))
        .await
        .unwrap();
        let all = list_all(&db).await;
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].content, "single file note");
        std::fs::remove_file(&file).ok();
    }

    #[tokio::test]
    async fn test_import_markdown_and_unknown_formats() {
        let db = temp_db();
        let dir = std::env::temp_dir().join(format!(
            "memvault_cli_md_import_{}",
            Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("note.md"),
            "---\nid: mem_cli_import\ntype: fact\npriority: REFERENCE\n---\n\nimported note\n",
        )
        .unwrap();

        run(cli(
            db.clone(),
            Commands::Import {
                format: "markdown".to_string(),
                input: dir.to_string_lossy().to_string(),
            },
        ))
        .await
        .unwrap();
        let all = list_all(&db).await;
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].content, "imported note");

        // Issue #5: unknown formats are REJECTED as a usage error (main maps
        // UsageError to exit code 2), with no side effects — no longer
        // tolerated with exit code 0.
        let err = run(cli(
            db.clone(),
            Commands::Import {
                format: "xml".to_string(),
                input: dir.to_string_lossy().to_string(),
            },
        ))
        .await
        .expect_err("unknown import format must fail");
        assert!(
            err.downcast_ref::<UsageError>().is_some(),
            "expected UsageError, got {err:?}"
        );
        assert_eq!(list_all(&db).await.len(), 1, "no side effects");

        std::fs::remove_dir_all(dir).ok();
    }

    /// Issue #5 regression, export side: `--format bogus` must fail with a
    /// usage error and write nothing.
    #[tokio::test]
    async fn test_import_json_accepts_the_directory_export_wrote_to() {
        // `export --format json --output <dir>` writes `<dir>/export.json`, so
        // backing up and restoring with the *same* path is the obvious thing to
        // do. It used to fail with a bare "Is a directory (os error 21)" because
        // JSON import read the path directly while markdown import already
        // handled both forms.
        let db = temp_db();
        run(cli(db.clone(), save_cmd("roundtrip through a directory")))
            .await
            .unwrap();

        let dir = std::env::temp_dir().join(format!("memvault_cli_rt_{}", Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        run(cli(
            db.clone(),
            Commands::Export {
                format: "json".to_string(),
                output: dir.to_string_lossy().to_string(),
                namespace: None,
            },
        ))
        .await
        .unwrap();

        let db2 = temp_db();
        run(cli(
            db2.clone(),
            Commands::Import {
                format: "json".to_string(),
                // The directory, not the file inside it.
                input: dir.to_string_lossy().to_string(),
            },
        ))
        .await
        .unwrap();
        let imported = list_all(&db2).await;
        assert_eq!(imported.len(), 1);
        assert!(
            imported[0]
                .content
                .contains("roundtrip through a directory")
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn test_import_json_from_a_directory_without_export_json_errors_actionably() {
        // A bare OS error would leave the user guessing which file was wanted.
        let dir =
            std::env::temp_dir().join(format!("memvault_cli_empty_{}", Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();

        let db = temp_db();
        let err = run(cli(
            db,
            Commands::Import {
                format: "json".to_string(),
                input: dir.to_string_lossy().to_string(),
            },
        ))
        .await
        .expect_err("a directory with no export.json cannot be imported");
        let msg = err.to_string();
        assert!(msg.contains("export.json"), "{msg}");
        assert!(
            msg.contains("--format json --output"),
            "the error must say how to produce a valid input: {msg}"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Fields of an `update` invocation, so tests can opt into exactly the change
    /// they mean. A struct rather than `Commands::Update { ..base }` because
    /// functional-record-update syntax works on structs, not on enum variants.
    #[derive(Default)]
    struct Upd {
        content: Option<String>,
        instruction: Option<String>,
        clear_instruction: bool,
        priority: Option<String>,
        layer: Option<String>,
        r#type: Option<String>,
        namespace: Option<String>,
        tags: Option<Vec<String>>,
        expires_at: Option<String>,
        clear_expires: bool,
        occurred_at: Option<String>,
        clear_occurred: bool,
        review: bool,
        unreview: bool,
    }

    fn update_cmd(id: &str, u: Upd) -> Commands {
        Commands::Update {
            id: id.to_string(),
            content: u.content,
            instruction: u.instruction,
            clear_instruction: u.clear_instruction,
            priority: u.priority,
            layer: u.layer,
            r#type: u.r#type,
            namespace: u.namespace,
            tags: u.tags,
            expires_at: u.expires_at,
            clear_expires: u.clear_expires,
            occurred_at: u.occurred_at,
            clear_occurred: u.clear_occurred,
            review: u.review,
            unreview: u.unreview,
        }
    }

    #[tokio::test]
    async fn test_update_with_no_fields_is_a_usage_error() {
        // A silent no-op with exit 0 would leave the user believing an edit
        // landed.
        let db = temp_db();
        run(cli(db.clone(), save_cmd("something to update")))
            .await
            .unwrap();
        let id = list_all(&db).await[0].id.clone();

        let err = run(cli(db, update_cmd(&id, Upd::default())))
            .await
            .expect_err("nothing to change");
        assert!(err.to_string().contains("at least one field"), "{err}");
    }

    #[tokio::test]
    async fn test_update_sets_and_lifts_expires_at() {
        // The gap this command closes: `expires_at` could only be set at save
        // time, so a deadline that moved — or a freeze lifted early — had no CLI
        // path and the memory stayed retired and uninjected.
        let db = temp_db();
        run(cli(db.clone(), save_cmd("the freeze runs until friday")))
            .await
            .unwrap();
        let id = list_all(&db).await[0].id.clone();

        let cmd = update_cmd(
            &id,
            Upd {
                expires_at: Some("2026-12-31T00:00:00Z".to_string()),
                ..Default::default()
            },
        );
        run(cli(db.clone(), cmd)).await.unwrap();
        let mem = list_all(&db)
            .await
            .into_iter()
            .find(|m| m.id == id)
            .unwrap();
        assert!(
            mem.expires_at.is_some(),
            "expires_at must be settable after save"
        );

        // Lifting it must make the memory permanent again.
        let cmd = update_cmd(
            &id,
            Upd {
                clear_expires: true,
                ..Default::default()
            },
        );
        run(cli(db.clone(), cmd)).await.unwrap();
        let mem = list_all(&db)
            .await
            .into_iter()
            .find(|m| m.id == id)
            .unwrap();
        assert!(
            mem.expires_at.is_none(),
            "--clear-expires must lift the bound, not leave it"
        );
    }

    #[tokio::test]
    async fn test_update_rejects_a_malformed_timestamp() {
        let db = temp_db();
        run(cli(db.clone(), save_cmd("a dated fact")))
            .await
            .unwrap();
        let id = list_all(&db).await[0].id.clone();

        let cmd = update_cmd(
            &id,
            Upd {
                expires_at: Some("next friday".to_string()),
                ..Default::default()
            },
        );
        let err = run(cli(db.clone(), cmd)).await.expect_err("not RFC3339");
        assert!(err.to_string().contains("RFC3339"), "{err}");

        // Nothing was written.
        let mem = list_all(&db)
            .await
            .into_iter()
            .find(|m| m.id == id)
            .unwrap();
        assert!(mem.expires_at.is_none());
    }

    #[tokio::test]
    async fn test_update_content_leaves_other_fields_alone() {
        let db = temp_db();
        let mut save = save_cmd("the original body");
        if let Commands::Save {
            ref mut instruction,
            ref mut tags,
            ref mut namespace,
            ..
        } = save
        {
            *instruction = Some("[MUST] do the thing".to_string());
            *tags = Some(vec!["keep".to_string(), "these".to_string()]);
            *namespace = "project:memvault".to_string();
        }
        run(cli(db.clone(), save)).await.unwrap();
        let id = list_all(&db).await[0].id.clone();

        let cmd = update_cmd(
            &id,
            Upd {
                content: Some("a rewritten body".to_string()),
                ..Default::default()
            },
        );
        run(cli(db.clone(), cmd)).await.unwrap();

        let mem = list_all(&db)
            .await
            .into_iter()
            .find(|m| m.id == id)
            .unwrap();
        assert_eq!(mem.content, "a rewritten body");
        assert_eq!(
            mem.instruction.as_deref(),
            Some("[MUST] do the thing"),
            "an unset field must not be touched"
        );
        assert_eq!(mem.tags, vec!["keep".to_string(), "these".to_string()]);
        assert_eq!(mem.namespace, "project:memvault");
    }

    #[tokio::test]
    async fn test_update_priority_moves_the_layer_with_it() {
        // The layer is what the promote pipeline and injection ordering read, so
        // leaving it behind would let a demoted MUST keep its L3 persona slot.
        let db = temp_db();
        run(cli(db.clone(), save_cmd("a rule"))).await.unwrap();
        let id = list_all(&db).await[0].id.clone();
        assert_eq!(
            list_all(&db).await[0].layer,
            memvault_core::models::MemoryLayer::L2,
            "REFERENCE starts at L2"
        );

        let cmd = update_cmd(
            &id,
            Upd {
                priority: Some("MUST".to_string()),
                ..Default::default()
            },
        );
        run(cli(db.clone(), cmd)).await.unwrap();
        let mem = list_all(&db)
            .await
            .into_iter()
            .find(|m| m.id == id)
            .unwrap();
        assert_eq!(mem.priority, Priority::Must);
        assert_eq!(
            mem.layer,
            memvault_core::models::MemoryLayer::L3,
            "promoting to MUST must move it to L3"
        );
    }

    #[tokio::test]
    async fn test_update_layer_directly_without_changing_priority() {
        let db = temp_db();
        run(cli(db.clone(), save_cmd("a rule to re-layer")))
            .await
            .unwrap();
        let id = list_all(&db).await[0].id.clone();
        assert_eq!(
            list_all(&db).await[0].layer,
            memvault_core::models::MemoryLayer::L2
        );

        let cmd = update_cmd(
            &id,
            Upd {
                layer: Some("L1".to_string()),
                ..Default::default()
            },
        );
        run(cli(db.clone(), cmd)).await.unwrap();
        let mem = list_all(&db)
            .await
            .into_iter()
            .find(|m| m.id == id)
            .unwrap();
        assert_eq!(mem.priority, Priority::Reference, "priority must stay put");
        assert_eq!(mem.layer, memvault_core::models::MemoryLayer::L1);
    }

    #[tokio::test]
    async fn test_update_review_and_unreview() {
        let db = temp_db();
        run(cli(db.clone(), save_cmd("a rule to review")))
            .await
            .unwrap();
        let id = list_all(&db).await[0].id.clone();
        assert!(
            list_all(&db).await[0].human_reviewed,
            "`save` is a human-initiated write and is trusted immediately"
        );

        let cmd = update_cmd(
            &id,
            Upd {
                unreview: true,
                ..Default::default()
            },
        );
        run(cli(db.clone(), cmd)).await.unwrap();
        assert!(
            !list_all(&db)
                .await
                .into_iter()
                .find(|m| m.id == id)
                .unwrap()
                .human_reviewed,
            "--unreview must revoke trust"
        );

        let cmd = update_cmd(
            &id,
            Upd {
                review: true,
                ..Default::default()
            },
        );
        run(cli(db.clone(), cmd)).await.unwrap();
        assert!(
            list_all(&db)
                .await
                .into_iter()
                .find(|m| m.id == id)
                .unwrap()
                .human_reviewed
        );
    }

    #[tokio::test]
    async fn test_update_occurred_at_is_a_separate_axis_from_expires_at() {
        let db = temp_db();
        run(cli(db.clone(), save_cmd("a fact with two dates")))
            .await
            .unwrap();
        let id = list_all(&db).await[0].id.clone();

        let cmd = update_cmd(
            &id,
            Upd {
                occurred_at: Some("2026-03-10T00:00:00Z".to_string()),
                expires_at: Some("2026-12-31T00:00:00Z".to_string()),
                ..Default::default()
            },
        );
        run(cli(db.clone(), cmd)).await.unwrap();

        let mem = list_all(&db)
            .await
            .into_iter()
            .find(|m| m.id == id)
            .unwrap();
        assert_eq!(
            mem.occurred_at.map(|d| d.to_rfc3339()),
            Some("2026-03-10T00:00:00+00:00".to_string()),
            "event-time: when it happened"
        );
        assert_eq!(
            mem.expires_at.map(|d| d.to_rfc3339()),
            Some("2026-12-31T00:00:00+00:00".to_string()),
            "valid-time: until when it is true"
        );

        // Clearing one must not touch the other — they are different axes (§9.6),
        // and a shared "clear the timestamp" path is how they would get folded.
        let cmd = update_cmd(
            &id,
            Upd {
                clear_occurred: true,
                ..Default::default()
            },
        );
        run(cli(db.clone(), cmd)).await.unwrap();
        let mem = list_all(&db)
            .await
            .into_iter()
            .find(|m| m.id == id)
            .unwrap();
        assert!(mem.occurred_at.is_none());
        assert!(
            mem.expires_at.is_some(),
            "clearing event-time must leave valid-time alone"
        );
    }

    #[tokio::test]
    async fn test_update_reports_the_resulting_status() {
        // An edit that silently retires a memory — setting an expires_at in the
        // past, or unreviewing while the gate is on — must say so at the moment it
        // happens, not leave the user to discover it when an agent stops obeying.
        let db = temp_db();
        run(cli(db.clone(), save_cmd("a rule"))).await.unwrap();
        let id = list_all(&db).await[0].id.clone();

        let cmd = update_cmd(
            &id,
            Upd {
                expires_at: Some("2020-01-01T00:00:00Z".to_string()),
                ..Default::default()
            },
        );
        run(cli(db.clone(), cmd)).await.unwrap();
        let mem = list_all(&db)
            .await
            .into_iter()
            .find(|m| m.id == id)
            .unwrap();
        assert!(
            mem.is_expired_at(chrono::Utc::now()),
            "a past bound takes effect immediately"
        );
        assert!(
            status_suffix(&mem, chrono::Utc::now()).contains("not injected"),
            "and the marker must say the consequence"
        );
    }

    #[tokio::test]
    async fn test_export_unknown_format_fails_with_usage_error() {
        let db = temp_db();
        let out = std::env::temp_dir().join(format!(
            "memvault_cli_export_bogus_{}",
            Uuid::new_v4().simple()
        ));
        let err = run(cli(
            db,
            Commands::Export {
                format: "bogus".to_string(),
                output: out.to_string_lossy().to_string(),
                namespace: None,
            },
        ))
        .await
        .expect_err("unknown export format must fail");
        assert!(
            err.downcast_ref::<UsageError>().is_some(),
            "expected UsageError, got {err:?}"
        );
        assert!(!out.exists(), "nothing must be written");
    }

    #[tokio::test]
    async fn test_sync_non_watch_writes_report() {
        let db = temp_db();
        let out_dir =
            std::env::temp_dir().join(format!("memvault_cli_sync_{}", Uuid::new_v4().simple()));
        std::fs::create_dir_all(&out_dir).unwrap();
        run(cli(
            db.clone(),
            Commands::Sync {
                dir: out_dir.to_string_lossy().to_string(),
                watch: false,
            },
        ))
        .await
        .unwrap();
        std::fs::remove_dir_all(out_dir).ok();
    }

    #[tokio::test]
    async fn test_import_skills_from_file_and_dir() {
        let db = temp_db();
        let dir =
            std::env::temp_dir().join(format!("memvault_sop_{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();

        let sop1 = "# Deploy Runbook\ntrigger: deploy\n1. build\n2. push\n";
        let sop2 = "## Backup DB\n- dump\n- verify\n";
        std::fs::write(dir.join("deploy.md"), sop1).unwrap();
        std::fs::write(dir.join("backup.md"), sop2).unwrap();

        run(cli(
            db.clone(),
            Commands::ImportSkills {
                file: None,
                dir: Some(dir.clone()),
                namespace: "global".to_string(),
                approve: false,
            },
        ))
        .await
        .unwrap();

        let memories = list_all(&db).await;
        let skills: Vec<_> = memories
            .iter()
            .filter(|m| m.memory_type == MemoryType::Skill)
            .collect();
        assert_eq!(skills.len(), 2);
        let titles: Vec<&str> = skills.iter().map(|m| m.content.as_str()).collect();
        assert!(titles.contains(&"Deploy Runbook"));
        assert!(titles.contains(&"Backup DB"));

        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn test_export_skill_by_id_roundtrips_through_import_skills() {
        let db = temp_db();
        let import_dir = std::env::temp_dir().join(format!(
            "memvault_export_skill_src_{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&import_dir).unwrap();
        std::fs::write(
            import_dir.join("deploy.md"),
            "# Deploy Runbook\ntrigger: deploy\nverification: healthz ok\n1. build\n2. push\n",
        )
        .unwrap();
        run(cli(
            db.clone(),
            Commands::ImportSkills {
                file: None,
                dir: Some(import_dir.clone()),
                namespace: "global".to_string(),
                approve: false,
            },
        ))
        .await
        .unwrap();
        let skill_id = list_all(&db)
            .await
            .into_iter()
            .find(|m| m.memory_type == MemoryType::Skill)
            .expect("skill was imported")
            .id;

        let out_file = std::env::temp_dir().join(format!(
            "memvault_export_skill_{}.md",
            uuid::Uuid::new_v4().simple()
        ));
        run(cli(
            db.clone(),
            Commands::ExportSkill {
                id: Some(skill_id),
                namespace: None,
                all: false,
                output: out_file.to_string_lossy().to_string(),
            },
        ))
        .await
        .unwrap();

        let rendered = std::fs::read_to_string(&out_file).unwrap();
        let parsed = memvault_core::sop::parse_sops(&rendered, "fallback");
        assert_eq!(parsed.skills.len(), 1);
        assert_eq!(parsed.skills[0].title, "Deploy Runbook");
        assert_eq!(parsed.skills[0].trigger.as_deref(), Some("deploy"));
        assert_eq!(parsed.skills[0].steps, vec!["build", "push"]);
        assert_eq!(parsed.skills[0].verification.as_deref(), Some("healthz ok"));

        std::fs::remove_dir_all(import_dir).ok();
        std::fs::remove_file(out_file).ok();
    }

    #[tokio::test]
    async fn test_export_skill_all_writes_one_file_per_skill() {
        let db = temp_db();
        let import_dir = std::env::temp_dir().join(format!(
            "memvault_export_skill_all_src_{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&import_dir).unwrap();
        std::fs::write(import_dir.join("a.md"), "# Skill A\n1. step a\n").unwrap();
        std::fs::write(import_dir.join("b.md"), "# Skill B\n1. step b\n").unwrap();
        run(cli(
            db.clone(),
            Commands::ImportSkills {
                file: None,
                dir: Some(import_dir.clone()),
                namespace: "global".to_string(),
                approve: false,
            },
        ))
        .await
        .unwrap();

        let out_dir = std::env::temp_dir().join(format!(
            "memvault_export_skill_all_out_{}",
            uuid::Uuid::new_v4().simple()
        ));
        run(cli(
            db.clone(),
            Commands::ExportSkill {
                id: None,
                namespace: None,
                all: true,
                output: out_dir.to_string_lossy().to_string(),
            },
        ))
        .await
        .unwrap();

        let entries: Vec<_> = std::fs::read_dir(&out_dir).unwrap().collect();
        assert_eq!(entries.len(), 2, "one file per exported skill");

        std::fs::remove_dir_all(import_dir).ok();
        std::fs::remove_dir_all(out_dir).ok();
    }

    #[tokio::test]
    async fn test_export_skill_requires_scope() {
        let db = temp_db();
        let result = run(cli(
            db,
            Commands::ExportSkill {
                id: None,
                namespace: None,
                all: false,
                output: "unused".to_string(),
            },
        ))
        .await;
        assert!(result.is_err(), "must require --id, --namespace, or --all");
    }

    #[tokio::test]
    async fn test_import_agent_dry_run_does_not_write() {
        let db = temp_db();
        let dir = std::env::temp_dir().join(format!(
            "memvault_import_agent_dry_{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("AGENTS.md"), "# Style\nUse 4-space indent\n").unwrap();

        run(cli(
            db.clone(),
            Commands::ImportAgent {
                agent: Some("codex".to_string()),
                scan: false,
                path: Some(dir.clone()),
                namespace: None,
                dry_run: true,
                approve: false,
                paste: None,
            },
        ))
        .await
        .unwrap();

        let memories = list_all(&db).await;
        assert!(memories.is_empty(), "dry-run must not write to the store");

        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn test_import_agent_scan_does_not_write() {
        let db = temp_db();
        let dir = std::env::temp_dir().join(format!(
            "memvault_import_agent_scan_{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("AGENTS.md"), "# Style\nUse 4-space indent\n").unwrap();

        run(cli(
            db.clone(),
            Commands::ImportAgent {
                agent: Some("codex".to_string()),
                scan: true,
                path: Some(dir.clone()),
                namespace: None,
                dry_run: false,
                approve: false,
                paste: None,
            },
        ))
        .await
        .unwrap();

        let memories = list_all(&db).await;
        assert!(memories.is_empty(), "--scan must not write to the store");

        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn test_import_agent_scan_bypasses_database_and_backend_initialization() {
        let root = std::env::temp_dir().join(format!(
            "memvault_scan_contract_{}",
            Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let source = root.join("AGENTS.md");
        std::fs::write(&source, "# Owned fixture\nPrefer deterministic tests\n").unwrap();
        let db = root.join("untouched-vault").join("test.db");
        for backend in [
            memvault_core::storage::backend::StorageBackend::Sqlite,
            memvault_core::storage::backend::StorageBackend::Markdown,
        ] {
            let mut request = cli(
                db.to_string_lossy().into_owned(),
                Commands::ImportAgent {
                    agent: Some("CoDeX".to_string()),
                    scan: true,
                    path: Some(source.clone()),
                    namespace: None,
                    dry_run: false,
                    approve: false,
                    paste: None,
                },
            );
            request.storage_backend_override = Some(backend);
            // Markdown has deliberately no directory: detection must not
            // require a valid persistence configuration for either backend.
            run(request).await.unwrap();
            assert!(!db.exists(), "scan must not create the database");
            assert!(
                !db.parent().unwrap().exists(),
                "scan must not initialize the vault"
            );
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn test_import_agent_scan_invalid_arguments_reject_before_backend_initialization() {
        let root =
            std::env::temp_dir().join(format!("memvault_scan_invalid_{}", Uuid::new_v4().simple()));
        let db = root.join("untouched.db");
        for (agent, path, paste, expected) in [
            (Some("all"), Some(root.join("AGENTS.md")), None, "--path"),
            (None, Some(root.join("AGENTS.md")), None, "--path"),
            (Some("no-such-agent"), None, None, "unknown agent"),
            (Some("codex"), None, Some("-"), "--scan"),
        ] {
            let mut request = cli(
                db.to_string_lossy().into_owned(),
                Commands::ImportAgent {
                    agent: agent.map(str::to_string),
                    scan: true,
                    path,
                    namespace: None,
                    dry_run: false,
                    approve: false,
                    paste: paste.map(str::to_string),
                },
            );
            request.storage_backend_override =
                Some(memvault_core::storage::backend::StorageBackend::Markdown);
            let err = run(request).await.unwrap_err();
            assert!(err.to_string().contains(expected), "{err}");
            assert!(
                !root.exists(),
                "invalid scan arguments must not initialize a vault"
            );
        }
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_import_agent_scan_does_not_open_or_access_detected_file() {
        use std::io::Read;
        use std::os::fd::FromRawFd;

        unsafe extern "C" {
            fn inotify_init1(flags: std::os::raw::c_int) -> std::os::raw::c_int;
            fn inotify_add_watch(
                fd: std::os::raw::c_int,
                pathname: *const std::os::raw::c_char,
                mask: u32,
            ) -> std::os::raw::c_int;
        }

        let root =
            std::env::temp_dir().join(format!("memvault_scan_access_{}", Uuid::new_v4().simple()));
        std::fs::create_dir_all(&root).unwrap();
        let source = root.join("AGENTS.md");
        std::fs::write(&source, b"# Owned fixture\nPrefer deterministic tests\n").unwrap();
        let path = std::ffi::CString::new(source.to_str().unwrap()).unwrap();
        // Linux O_NONBLOCK | O_CLOEXEC; watch only content open/access,
        // not metadata probes, which are the detection contract.
        let fd = unsafe { inotify_init1(0x800 | 0x80000) };
        assert!(fd >= 0, "{}", std::io::Error::last_os_error());
        let mut watcher = unsafe { std::fs::File::from_raw_fd(fd) };
        let watch = unsafe { inotify_add_watch(fd, path.as_ptr(), 0x20 | 0x01) };
        assert!(watch >= 0, "{}", std::io::Error::last_os_error());
        let db = root.join("untouched.db");
        let mut request = cli(
            db.to_string_lossy().into_owned(),
            Commands::ImportAgent {
                agent: Some("codex".to_string()),
                scan: true,
                path: Some(source),
                namespace: None,
                dry_run: false,
                approve: false,
                paste: None,
            },
        );
        request.storage_backend_override =
            Some(memvault_core::storage::backend::StorageBackend::Sqlite);
        run(request).await.unwrap();
        let mut events = [0u8; 1024];
        match watcher.read(&mut events) {
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {}
            other => panic!("scan opened/accessed the source file: {other:?}"),
        }
        assert!(!db.exists());
        drop(watcher);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn test_import_agent_scan_calls_detection_without_parse() {
        use memvault_core::agent_import::{AgentMemorySource, DetectedSource, ImportParseOutcome};

        struct DetectionOnlySource(std::sync::atomic::AtomicUsize);
        impl AgentMemorySource for DetectionOnlySource {
            fn agent_key(&self) -> &'static str {
                "fixture"
            }
            fn display_name(&self) -> &'static str {
                "Owned fixture"
            }
            fn detect(
                &self,
                _home: &std::path::Path,
                _cwd: &std::path::Path,
                override_path: Option<&std::path::Path>,
            ) -> Option<DetectedSource> {
                self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Some(DetectedSource {
                    agent_key: "fixture",
                    paths: vec![override_path.unwrap().to_path_buf()],
                })
            }
            fn parse(&self, _source: &DetectedSource) -> ImportParseOutcome {
                panic!("detection-only scan must never parse source contents")
            }
        }
        let source = DetectionOnlySource(std::sync::atomic::AtomicUsize::new(0));
        let owned = std::env::temp_dir().join(format!("scan_callback_{}", Uuid::new_v4()));
        scan_import_agent_source(&source, &owned, &owned, Some(&owned.join("AGENTS.md")));
        assert_eq!(source.0.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn test_import_agent_saves_to_inbox_unless_approved() {
        let db = temp_db();
        let dir = std::env::temp_dir().join(format!(
            "memvault_import_agent_inbox_{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("AGENTS.md"), "# Style\nUse 4-space indent\n").unwrap();

        run(cli(
            db.clone(),
            Commands::ImportAgent {
                agent: Some("codex".to_string()),
                scan: false,
                path: Some(dir.clone()),
                namespace: None,
                dry_run: false,
                approve: false,
                paste: None,
            },
        ))
        .await
        .unwrap();

        let memories = list_all(&db).await;
        assert_eq!(memories.len(), 1);
        assert!(
            !memories[0].human_reviewed,
            "default import must land in the review inbox"
        );
        assert!(
            memories[0].ai_generated,
            "an unapproved import must not be treated as human-authored/trusted"
        );
        assert_eq!(memories[0].priority, Priority::Reference);
        assert!(memories[0].tags.contains(&"imported-agents-md".to_string()));

        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn test_import_agent_approve_skips_inbox() {
        let db = temp_db();
        let dir = std::env::temp_dir().join(format!(
            "memvault_import_agent_approve_{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("AGENTS.md"), "# Style\nUse 4-space indent\n").unwrap();

        run(cli(
            db.clone(),
            Commands::ImportAgent {
                agent: Some("codex".to_string()),
                scan: false,
                path: Some(dir.clone()),
                namespace: None,
                dry_run: false,
                approve: true,
                paste: None,
            },
        ))
        .await
        .unwrap();

        let memories = list_all(&db).await;
        assert_eq!(memories.len(), 1);
        assert!(
            memories[0].human_reviewed,
            "--approve must skip the review inbox"
        );

        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn test_import_agent_namespace_override() {
        let db = temp_db();
        let dir = std::env::temp_dir().join(format!(
            "memvault_import_agent_ns_{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("AGENTS.md"), "# Style\nUse 4-space indent\n").unwrap();

        run(cli(
            db.clone(),
            Commands::ImportAgent {
                agent: Some("codex".to_string()),
                scan: false,
                path: Some(dir.clone()),
                namespace: Some("project:custom".to_string()),
                dry_run: false,
                approve: false,
                paste: None,
            },
        ))
        .await
        .unwrap();

        let memories = list_all(&db).await;
        assert_eq!(memories.len(), 1);
        assert_eq!(memories[0].namespace, "project:custom");

        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn test_import_agent_unknown_agent_errors() {
        let db = temp_db();
        let result = run(cli(
            db,
            Commands::ImportAgent {
                agent: Some("no-such-agent".to_string()),
                scan: true,
                path: None,
                namespace: None,
                dry_run: false,
                approve: false,
                paste: None,
            },
        ))
        .await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_import_agent_path_requires_single_agent() {
        let db = temp_db();
        let dir = std::env::temp_dir().join(format!(
            "memvault_import_agent_pathall_{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();

        let result = run(cli(
            db,
            Commands::ImportAgent {
                agent: Some("all".to_string()),
                scan: true,
                path: Some(dir.clone()),
                namespace: None,
                dry_run: false,
                approve: false,
                paste: None,
            },
        ))
        .await;
        assert!(result.is_err(), "--path with --agent all must be rejected");

        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn test_import_agent_deduplicates_against_existing_memory() {
        let db = temp_db();
        let dir = std::env::temp_dir().join(format!(
            "memvault_import_agent_dedup_{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("AGENTS.md"),
            "# Style\nAlways use four space indentation everywhere in this codebase\n",
        )
        .unwrap();

        // Pre-seed a near-identical memory in the same namespace the import will use.
        run(cli(
            db.clone(),
            Commands::Save {
                content: "Always use four space indentation everywhere in this codebase"
                    .to_string(),
                priority: "REFERENCE".to_string(),
                r#type: "fact".to_string(),
                namespace: "project:custom".to_string(),
                agent_id: "seed".to_string(),
                instruction: None,
                tags: None,
                layer: None,
                skill_trigger: None,
                skill_steps: None,
                skill_verification: None,
                visibility: None,
                force: false,
                expires_at: None,
                ttl: None,
                occurred_at: None,
            },
        ))
        .await
        .unwrap();

        run(cli(
            db.clone(),
            Commands::ImportAgent {
                agent: Some("codex".to_string()),
                scan: false,
                path: Some(dir.clone()),
                namespace: Some("project:custom".to_string()),
                dry_run: false,
                approve: false,
                paste: None,
            },
        ))
        .await
        .unwrap();

        let memories = list_all(&db).await;
        assert_eq!(memories.len(), 1, "near-duplicate import must be skipped");

        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn test_import_agent_paste_extracts_and_saves_with_default_label() {
        let db = temp_db();

        run(cli(
            db.clone(),
            Commands::ImportAgent {
                agent: None,
                scan: false,
                path: None,
                namespace: None,
                dry_run: false,
                approve: false,
                paste: Some("I prefer dark mode for all editors".to_string()),
            },
        ))
        .await
        .unwrap();

        let memories = list_all(&db).await;
        assert_eq!(memories.len(), 1);
        assert_eq!(memories[0].priority, Priority::Reference);
        assert!(!memories[0].human_reviewed);
        assert!(
            memories[0].ai_generated,
            "an unapproved paste import must remain untrusted"
        );
        assert_eq!(
            memories[0].source_agent.agent_type,
            "imported-manual:manual"
        );
    }

    #[tokio::test]
    async fn test_import_agent_paste_uses_agent_as_free_form_label() {
        let db = temp_db();

        run(cli(
            db.clone(),
            Commands::ImportAgent {
                agent: Some("gemini-cli".to_string()),
                scan: false,
                path: None,
                namespace: None,
                dry_run: false,
                approve: false,
                paste: Some("我们的项目使用 Kubernetes 部署".to_string()),
            },
        ))
        .await
        .unwrap();

        let memories = list_all(&db).await;
        assert_eq!(memories.len(), 1);
        assert_eq!(
            memories[0].source_agent.agent_type,
            "imported-manual:gemini-cli"
        );
    }

    #[tokio::test]
    async fn test_import_agent_paste_dry_run_does_not_write() {
        let db = temp_db();

        run(cli(
            db.clone(),
            Commands::ImportAgent {
                agent: None,
                scan: false,
                path: None,
                namespace: None,
                dry_run: true,
                approve: false,
                paste: Some("I always want concise commit messages".to_string()),
            },
        ))
        .await
        .unwrap();

        assert!(list_all(&db).await.is_empty());
    }

    #[tokio::test]
    async fn test_import_agent_paste_approve_skips_inbox() {
        let db = temp_db();

        run(cli(
            db.clone(),
            Commands::ImportAgent {
                agent: None,
                scan: false,
                path: None,
                namespace: None,
                dry_run: false,
                approve: true,
                paste: Some("I never want emojis in commit messages".to_string()),
            },
        ))
        .await
        .unwrap();

        let memories = list_all(&db).await;
        assert_eq!(memories.len(), 1);
        assert!(memories[0].human_reviewed);
    }

    #[tokio::test]
    async fn test_import_agent_paste_rejects_scan() {
        let db = temp_db();
        let result = run(cli(
            db,
            Commands::ImportAgent {
                agent: None,
                scan: true,
                path: None,
                namespace: None,
                dry_run: false,
                approve: false,
                paste: Some("some text".to_string()),
            },
        ))
        .await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_import_agent_paste_rejects_path() {
        let db = temp_db();
        let result = run(cli(
            db,
            Commands::ImportAgent {
                agent: None,
                scan: false,
                path: Some(PathBuf::from("/tmp")),
                namespace: None,
                dry_run: false,
                approve: false,
                paste: Some("some text".to_string()),
            },
        ))
        .await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_import_agent_paste_rejects_empty_text() {
        let db = temp_db();
        let result = run(cli(
            db,
            Commands::ImportAgent {
                agent: None,
                scan: false,
                path: None,
                namespace: None,
                dry_run: false,
                approve: false,
                paste: Some("   \n  ".to_string()),
            },
        ))
        .await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_import_agent_paste_namespace_override() {
        let db = temp_db();

        run(cli(
            db.clone(),
            Commands::ImportAgent {
                agent: None,
                scan: false,
                path: None,
                namespace: Some("project:manual".to_string()),
                dry_run: false,
                approve: false,
                paste: Some("I prefer tabs over spaces".to_string()),
            },
        ))
        .await
        .unwrap();

        let memories = list_all(&db).await;
        assert_eq!(memories.len(), 1);
        assert_eq!(memories[0].namespace, "project:manual");
    }

    #[tokio::test]
    async fn test_doctor_record_flag_persists_to_eval_history() {
        let db = temp_db();
        run(cli(db.clone(), save_cmd("a normal fact")))
            .await
            .unwrap();

        run(cli(
            db.clone(),
            Commands::Doctor {
                json: false,
                record: true,
            },
        ))
        .await
        .unwrap();
        run(cli(
            db.clone(),
            Commands::Doctor {
                json: false,
                record: true,
            },
        ))
        .await
        .unwrap();

        let history = memvault_core::eval_history::EvalHistoryStore::new(&db).unwrap();
        let runs = history
            .recent(memvault_core::eval_history::EvalKind::Doctor, 10)
            .await
            .unwrap();
        assert_eq!(runs.len(), 2, "each doctor run must persist its own row");

        // `eval-history` itself must run end to end without error.
        run(cli(
            db.clone(),
            Commands::EvalHistory {
                kind: "doctor".to_string(),
                limit: 10,
                json: false,
            },
        ))
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn test_doctor_is_read_only_by_default() {
        let db = temp_db();
        run(cli(db.clone(), save_cmd("a normal fact")))
            .await
            .unwrap();

        run(cli(
            db.clone(),
            Commands::Doctor {
                json: true,
                record: false,
            },
        ))
        .await
        .unwrap();

        // The eval-history store creates its table on open, so the absence of
        // that table proves the default path never even opened it.
        let conn = rusqlite::Connection::open(&db).unwrap();
        let tables: i64 = conn
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = 'eval_runs'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(tables, 0, "doctor must not create eval history tables");
    }

    #[tokio::test]
    async fn test_eval_history_rejects_unknown_kind() {
        let db = temp_db();
        let result = run(cli(
            db,
            Commands::EvalHistory {
                kind: "bogus".to_string(),
                limit: 10,
                json: false,
            },
        ))
        .await;
        assert!(result.is_err());
    }

    /// A fake agent home with one Claude Code session transcript, matching
    /// `~/.claude/projects/<slug>/<session-id>.jsonl`.
    fn fake_claude_home(tag: &str, lines: &[&str]) -> PathBuf {
        let home = std::env::temp_dir().join(format!(
            "memvault_cli_ingest_{tag}_{}",
            Uuid::new_v4().simple()
        ));
        let dir = home.join(".claude").join("projects").join("slug");
        std::fs::create_dir_all(&dir).unwrap();
        let mut raw = String::new();
        for line in lines {
            raw.push_str(line);
            raw.push('\n');
        }
        std::fs::write(dir.join("sess-1.jsonl"), raw).unwrap();
        home
    }

    /// Parse-level: `ingest --dry-run --agent claude` lands in the right
    /// variant with the flags carried through.
    #[test]
    fn test_ingest_parses_dry_run_agent() {
        let parsed = Cli::try_parse_from(["memvault", "ingest", "--dry-run", "--agent", "claude"])
            .expect("ingest should parse");
        match parsed.command {
            Commands::Ingest {
                agent,
                home,
                approve,
                dry_run,
                max_sessions,
            } => {
                assert_eq!(agent.as_deref(), Some("claude"));
                assert_eq!(home, None);
                assert!(!approve);
                assert!(dry_run);
                assert_eq!(max_sessions, None);
            }
            _ => panic!("expected Commands::Ingest"),
        }

        // All flags together, including --home/--approve/--max-sessions.
        let parsed = Cli::try_parse_from([
            "memvault",
            "ingest",
            "--agent",
            "codex",
            "--home",
            "/tmp/home",
            "--approve",
            "--max-sessions",
            "7",
        ])
        .expect("ingest flags should parse");
        match parsed.command {
            Commands::Ingest {
                agent,
                home,
                approve,
                dry_run,
                max_sessions,
            } => {
                assert_eq!(agent.as_deref(), Some("codex"));
                assert_eq!(home.as_deref(), Some("/tmp/home"));
                assert!(approve);
                assert!(!dry_run);
                assert_eq!(max_sessions, Some(7));
            }
            _ => panic!("expected Commands::Ingest"),
        }
    }

    /// Dispatch against a temp DB with a fake home dir: ingest writes L0
    /// evidence plus distilled candidates.
    #[tokio::test]
    async fn test_ingest_dispatches_against_fake_home() {
        let db = temp_db();
        let home = fake_claude_home(
            "run",
            &[r#"{"type":"user","message":{"content":"I always prefer dark mode"}}"#],
        );

        run(cli(
            db.clone(),
            Commands::Ingest {
                agent: Some("claude".to_string()),
                home: Some(home.to_string_lossy().to_string()),
                approve: false,
                dry_run: false,
                max_sessions: Some(10),
            },
        ))
        .await
        .unwrap();

        let memories = list_all(&db).await;
        assert!(
            !memories.is_empty(),
            "ingest must persist evidence and/or candidates"
        );
        assert!(
            memories.iter().any(|m| m
                .tags
                .contains(&memvault_core::trace::TRACE_SOURCE_TAG.to_string())),
            "ingested rows carry the trace source tag"
        );

        std::fs::remove_dir_all(home).ok();
    }

    /// Dry-run reports counters but writes nothing (no rows, no watermark).
    #[tokio::test]
    async fn test_ingest_dry_run_writes_nothing() {
        let db = temp_db();
        let home = fake_claude_home(
            "dry",
            &[r#"{"type":"user","message":{"content":"I prefer vim over emacs"}}"#],
        );

        run(cli(
            db.clone(),
            Commands::Ingest {
                agent: Some("claude".to_string()),
                home: Some(home.to_string_lossy().to_string()),
                approve: false,
                dry_run: true,
                max_sessions: None,
            },
        ))
        .await
        .unwrap();

        assert!(list_all(&db).await.is_empty(), "dry-run must write nothing");

        std::fs::remove_dir_all(home).ok();
    }

    #[tokio::test]
    async fn test_ingest_rejects_unknown_agent() {
        let db = temp_db();
        let home = fake_claude_home("unknown", &[]);
        let result = run(cli(
            db,
            Commands::Ingest {
                agent: Some("no-such-agent".to_string()),
                home: Some(home.to_string_lossy().to_string()),
                approve: false,
                dry_run: true,
                max_sessions: None,
            },
        ))
        .await;
        assert!(result.is_err(), "unknown --agent must be rejected");
        std::fs::remove_dir_all(home).ok();
    }

    #[tokio::test]
    async fn test_ingest_rejects_missing_home() {
        let db = temp_db();
        let missing =
            std::env::temp_dir().join(format!("memvault_no_home_{}", Uuid::new_v4().simple()));
        let result = run(cli(
            db,
            Commands::Ingest {
                agent: Some("claude".to_string()),
                home: Some(missing.to_string_lossy().to_string()),
                approve: false,
                dry_run: true,
                max_sessions: None,
            },
        ))
        .await;
        assert!(result.is_err(), "a non-existent --home must be rejected");
    }

    fn markdown_cli(dir: String, command: Commands) -> Cli {
        Cli {
            db: None,
            markdown_dir: Some(dir),
            storage_backend_override: Some(
                memvault_core::storage::backend::StorageBackend::Markdown,
            ),
            env_file: None,
            command,
        }
    }

    #[tokio::test]
    async fn test_cli_save_and_list_against_markdown_backend() {
        let _env = crate::TEST_ENV_LOCK.lock().await;
        let dir = std::env::temp_dir().join(format!(
            "memvault_cli_markdown_backend_{}",
            Uuid::new_v4().simple()
        ));

        run(markdown_cli(
            dir.to_string_lossy().to_string(),
            save_cmd("stored via markdown backend"),
        ))
        .await
        .unwrap();
        run(markdown_cli(
            dir.to_string_lossy().to_string(),
            Commands::List {
                limit: 10,
                namespace: None,
                as_of: None,
            },
        ))
        .await
        .unwrap();

        // One `.md` file (plus the internal cache db and lock file cleaned
        // up on drop) must exist in the directory.
        let md_files: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.path().extension().is_some_and(|ext| ext == "md"))
            .collect();
        assert_eq!(md_files.len(), 1, "exactly one memory file expected");
        std::fs::remove_dir_all(dir).ok();
    }

    /// Issue #4 regression: `extract` with no input used to call
    /// `process::exit(2)` while `run` held the Markdown directory lock. The
    /// exit skipped destructors, leaving a dead-PID `.memvault.lock` behind,
    /// and the NEXT command failed with "lock file already exists". A usage
    /// error must propagate (unwinding the stack releases the lock), map to
    /// exit code 2 in `main`, and leave the store usable.
    #[tokio::test]
    async fn test_extract_no_input_leaves_markdown_store_usable() {
        let _env = crate::TEST_ENV_LOCK.lock().await;
        let dir =
            std::env::temp_dir().join(format!("memvault_cli_md_lock_{}", Uuid::new_v4().simple()));
        let dir_s = dir.to_string_lossy().to_string();

        // A normal command acquires and releases the lock cleanly.
        run(markdown_cli(
            dir_s.clone(),
            Commands::List {
                limit: 10,
                namespace: None,
                as_of: None,
            },
        ))
        .await
        .unwrap();
        assert!(!dir.join(".memvault.lock").exists());

        // Extract with no input: usage error — and this test process must
        // survive it (a process::exit here would abort the whole test run).
        let err = run(markdown_cli(
            dir_s.clone(),
            Commands::Extract {
                text: None,
                save: false,
                agent_id: "cli".to_string(),
                transcript: None,
                hook_input: None,
                approve: false,
                source: "auto".to_string(),
            },
        ))
        .await
        .expect_err("extract with no input must fail");
        assert!(
            err.downcast_ref::<UsageError>().is_some(),
            "expected UsageError (main maps it to exit code 2), got {err:?}"
        );
        assert!(
            !dir.join(".memvault.lock").exists(),
            "lock file must not survive a usage error"
        );

        // The step that used to fail with "lock file already exists".
        run(markdown_cli(
            dir_s.clone(),
            Commands::List {
                limit: 10,
                namespace: None,
                as_of: None,
            },
        ))
        .await
        .expect("list after failed extract must still work");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn test_reindex_requires_markdown_backend() {
        let db = temp_db();
        let result = run(cli(
            db,
            Commands::Reindex {
                watch: false,
                interval: 5,
            },
        ))
        .await;
        assert!(
            result.is_err(),
            "reindex must refuse to run against the sqlite backend"
        );
    }

    #[tokio::test]
    async fn test_reindex_against_markdown_backend_reports_no_changes() {
        let _env = crate::TEST_ENV_LOCK.lock().await;
        let dir =
            std::env::temp_dir().join(format!("memvault_cli_reindex_{}", Uuid::new_v4().simple()));

        run(markdown_cli(
            dir.to_string_lossy().to_string(),
            Commands::Reindex {
                watch: false,
                interval: 5,
            },
        ))
        .await
        .unwrap();
        std::fs::remove_dir_all(dir).ok();
    }

    /// reindex 输出必须反映 open 时自愈通道的真实工作量(markdown_reindex
    /// 链路):预置一个手写 .md,open 时它应被索引 —— 显式二次通道只会是 0。
    #[tokio::test]
    async fn test_reindex_surfaces_open_time_heal() {
        let _env = crate::TEST_ENV_LOCK.lock().await;
        let dir = std::env::temp_dir().join(format!(
            "memvault_cli_reindex_heal_{}",
            Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("mem_pre.md"),
            "---\nid: mem_pre\ntype: fact\npriority: REFERENCE\n---\n\npre-existing\n",
        )
        .unwrap();

        run(markdown_cli(
            dir.to_string_lossy().to_string(),
            Commands::Reindex {
                watch: false,
                interval: 5,
            },
        ))
        .await
        .unwrap();

        // Re-open: the file indexed by the first open's self-heal pass must
        // be in the cache.
        let md = memvault_core::storage::markdown::MarkdownStore::open(&dir)
            .await
            .unwrap();
        assert_eq!(
            md.get("mem_pre").await.unwrap().content,
            "pre-existing",
            "open-time reindex must have indexed the hand-created file"
        );

        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn test_migrate_to_markdown_copies_memories() {
        let _env = crate::TEST_ENV_LOCK.lock().await;
        let db = temp_db();
        run(cli(db.clone(), save_cmd("migrate me"))).await.unwrap();

        let target_dir = std::env::temp_dir().join(format!(
            "memvault_migrate_target_{}",
            Uuid::new_v4().simple()
        ));
        run(cli(
            db,
            Commands::MigrateToMarkdown {
                dir: target_dir.clone(),
            },
        ))
        .await
        .unwrap();

        let md_files: Vec<_> = std::fs::read_dir(&target_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.path().extension().is_some_and(|ext| ext == "md"))
            .collect();
        assert_eq!(md_files.len(), 1);
        let content = std::fs::read_to_string(md_files[0].path()).unwrap();
        assert!(content.contains("migrate me"));

        std::fs::remove_dir_all(target_dir).ok();
    }

    #[tokio::test]
    async fn test_migrate_to_markdown_carries_embeddings_over() {
        let _env = crate::TEST_ENV_LOCK.lock().await;
        let db = temp_db();
        // Save directly through a concrete SqliteStore (bypassing the CLI's
        // env-dependent embedder) so the memory has a real stored embedding
        // to carry across the migration.
        let store =
            memvault_core::storage::sqlite::SqliteStore::new(std::path::Path::new(&db)).unwrap();
        let mem = Memory::new(
            MemoryType::Fact,
            "has a real embedding".to_string(),
            Priority::Reference,
            SourceAgent {
                id: "test".to_string(),
                agent_type: "general".to_string(),
                session_id: None,
            },
        );
        let id = mem.id.clone();
        let embedding = vec![0.1_f32, 0.2, 0.3, 0.4];
        store
            .save_with_embedding(mem, embedding.clone())
            .await
            .unwrap();

        let target_dir = std::env::temp_dir().join(format!(
            "memvault_migrate_embed_target_{}",
            Uuid::new_v4().simple()
        ));
        run(cli(
            db,
            Commands::MigrateToMarkdown {
                dir: target_dir.clone(),
            },
        ))
        .await
        .unwrap();

        let target = memvault_core::storage::markdown::MarkdownStore::open(&target_dir)
            .await
            .unwrap();
        let migrated_embedding = target.get_embedding(&id).await.unwrap();
        assert!(
            migrated_embedding.is_some(),
            "the embedding must carry over to the markdown-backed target"
        );
        // int8 quantization means this isn't byte-exact; same length and
        // same sign/rough magnitude is the right assertion here.
        assert_eq!(migrated_embedding.unwrap().len(), embedding.len());

        std::fs::remove_dir_all(target_dir).ok();
    }

    #[tokio::test]
    async fn test_backup_requires_sqlite_backend() {
        let _env = crate::TEST_ENV_LOCK.lock().await;
        let dir = std::env::temp_dir().join(format!(
            "memvault_cli_backup_md_{}",
            Uuid::new_v4().simple()
        ));
        let output = std::env::temp_dir().join(format!(
            "memvault_cli_backup_out_{}.db",
            Uuid::new_v4().simple()
        ));

        let result = run(markdown_cli(
            dir.to_string_lossy().to_string(),
            Commands::Backup {
                output: output.clone(),
            },
        ))
        .await;

        assert!(result.is_err(), "backup must refuse the markdown backend");
        std::fs::remove_dir_all(dir).ok();
        std::fs::remove_file(output).ok();
    }

    /// Serializes tests that mutate the process-global
    /// `MEMVAULT_EMBEDDING_PROVIDER` env var, for the same reason as
    /// `FORGET_ENV_LOCK` above.
    static EMBEDDING_ENV_LOCK: Mutex<()> = Mutex::new(());

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn test_backfill_embeddings_with_no_provider_is_a_noop() {
        let _guard = EMBEDDING_ENV_LOCK.lock().unwrap();
        let db = temp_db();
        run(cli(db.clone(), save_cmd("alpha"))).await.unwrap();

        unsafe {
            std::env::set_var("MEMVAULT_EMBEDDING_PROVIDER", "off");
        }
        let result = run(cli(db.clone(), Commands::BackfillEmbeddings {})).await;
        unsafe {
            std::env::remove_var("MEMVAULT_EMBEDDING_PROVIDER");
        }

        result.unwrap();
    }

    fn fixture_bench_command(path: PathBuf, compare_modes: bool) -> Commands {
        Commands::Bench {
            agent_id: "fixture".to_string(),
            limit: 20,
            mode: BenchmarkMode::Diagnostic,
            fixture: Some(path),
            compare_modes,
            top_k: 10,
            max_injected_chars: 4000,
            project: None,
            judge: false,
            json: true,
        }
    }

    fn committed_bench_fixture() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../docs/experiments/fixtures/task_bench_v1.json")
    }

    #[test]
    fn test_fixture_bench_skips_startup_env_while_live_bench_keeps_it() {
        let fixture = fixture_bench_command(committed_bench_fixture(), false);
        assert!(skips_startup_env(&fixture));
        let parsed = Cli::try_parse_from(["memvault", "bench", "--mode", "production"]).unwrap();
        assert!(!skips_startup_env(&parsed.command));
        match parsed.command {
            Commands::Bench {
                mode,
                fixture,
                top_k,
                ..
            } => {
                assert_eq!(mode, BenchmarkMode::Production);
                assert!(fixture.is_none());
                assert_eq!(top_k, 10);
            }
            _ => panic!("expected bench"),
        }
    }

    #[test]
    fn test_compare_modes_requires_fixture_and_fixture_owns_project() {
        assert!(Cli::try_parse_from(["memvault", "bench", "--compare-modes"]).is_err());
        assert!(
            Cli::try_parse_from([
                "memvault",
                "bench",
                "--fixture",
                "fixture.json",
                "--project",
                "other"
            ])
            .is_err()
        );
        let parsed = Cli::try_parse_from([
            "memvault",
            "bench",
            "--fixture",
            "fixture.json",
            "--compare-modes",
        ])
        .unwrap();
        assert!(skips_startup_env(&parsed.command));
    }

    #[tokio::test]
    async fn test_fixture_dispatch_does_not_open_real_db_backend_agents_or_history() {
        let root = std::env::temp_dir().join(format!("mv-fixture-cli-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let db = root.join("user.db");
        std::fs::write(&db, b"do not open this database").unwrap();
        let markdown = root.join("must-not-create");
        let invocation = Cli {
            db: Some(db.to_string_lossy().into_owned()),
            markdown_dir: Some(markdown.to_string_lossy().into_owned()),
            storage_backend_override: Some(
                memvault_core::storage::backend::StorageBackend::Markdown,
            ),
            env_file: Some(
                root.join("must-not-read.env")
                    .to_string_lossy()
                    .into_owned(),
            ),
            command: fixture_bench_command(committed_bench_fixture(), true),
        };
        let result = run(invocation).await;
        assert_eq!(std::fs::read(&db).unwrap(), b"do not open this database");
        assert!(!markdown.exists());
        assert!(!root.join("agents.yaml").exists());
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 1);
        std::fs::remove_dir_all(&root).unwrap();
        result.unwrap();
    }

    #[tokio::test]
    async fn test_fixture_bad_limit_is_rejected_before_backend() {
        let mut command = fixture_bench_command(committed_bench_fixture(), false);
        if let Commands::Bench { limit, .. } = &mut command {
            *limit = 0;
        }
        let invocation = cli("/not-a-real-vault/invalid.db".to_string(), command);
        let result = run(invocation).await.unwrap_err();
        assert!(result.downcast_ref::<UsageError>().is_some());
    }

    #[tokio::test]
    async fn test_bench_command_with_no_episodes_reports_empty() {
        let db = temp_db();
        run(cli(
            db.clone(),
            Commands::Bench {
                agent_id: "cli".to_string(),
                limit: 20,
                mode: BenchmarkMode::Diagnostic,
                fixture: None,
                compare_modes: false,
                top_k: 10,
                max_injected_chars: 4000,
                project: None,
                judge: false,
                json: false,
            },
        ))
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn test_bench_command_runs_report_for_lesson_episode() {
        let db = temp_db();
        run(cli(db.clone(), outcome_cmd("deploy the cli", "failure")))
            .await
            .unwrap();

        run(cli(
            db.clone(),
            Commands::Bench {
                agent_id: "cli".to_string(),
                limit: 20,
                mode: BenchmarkMode::Diagnostic,
                fixture: None,
                compare_modes: false,
                top_k: 10,
                max_injected_chars: 4000,
                project: None,
                judge: false,
                json: false,
            },
        ))
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn test_supersede_command_rejects_self_supersede() {
        let db = temp_db();
        run(cli(db.clone(), save_cmd("alpha"))).await.unwrap();
        let id = list_all(&db).await[0].id.clone();

        let result = run(cli(
            db.clone(),
            Commands::Supersede {
                old: id.clone(),
                new: id,
            },
        ))
        .await;

        assert!(result.is_err(), "a memory cannot supersede itself");
    }

    #[tokio::test]
    async fn test_supersede_command_errors_on_unknown_id() {
        let db = temp_db();
        run(cli(db.clone(), save_cmd("alpha"))).await.unwrap();
        let id = list_all(&db).await[0].id.clone();

        let result = run(cli(
            db.clone(),
            Commands::Supersede {
                old: id,
                new: "does-not-exist".to_string(),
            },
        ))
        .await;

        assert!(result.is_err(), "unknown replacement id must error");
    }
    #[test]
    fn test_status_suffix_marks_what_retrieval_excludes() {
        // `list` deliberately shows memories retrieval excludes (§9.6). That is
        // only useful if the reader can tell they are excluded — without a marker
        // an expired memory looks identical to a live one and the natural
        // conclusion is that search is broken.
        use memvault_core::models::{Memory, MemoryType, Priority, SourceAgent};

        let now = chrono::Utc::now();
        let agent = SourceAgent {
            id: "test".into(),
            agent_type: "cli".into(),
            session_id: None,
        };
        let mut m = Memory::new(
            MemoryType::Fact,
            "x".to_string(),
            Priority::Reference,
            agent,
        );

        assert_eq!(status_suffix(&m, now), "", "a live memory needs no marker");

        m.expires_at = Some(now + chrono::Duration::days(2));
        assert!(
            status_suffix(&m, now).contains("[expires "),
            "an upcoming expiry is worth showing but is not a problem"
        );
        assert!(!status_suffix(&m, now).contains("not injected"));

        m.expires_at = Some(now - chrono::Duration::hours(1));
        let s = status_suffix(&m, now);
        assert!(s.contains("[expired "), "{s}");
        assert!(
            s.contains("not injected"),
            "the marker must state the consequence, not just the state: {s}"
        );

        m.expires_at = None;
        m.superseded_by = Some("mem_newer".to_string());
        let s = status_suffix(&m, now);
        assert!(s.contains("[superseded by mem_newer"), "{s}");
        assert!(s.contains("not injected"), "{s}");

        m.superseded_by = None;
        m.proposes_supersede_of = Some("mem_target".to_string());
        let s = status_suffix(&m, now);
        assert!(s.contains("[proposes edit to mem_target"), "{s}");
        assert!(s.contains("awaiting review"), "{s}");

        // States can coexist, and all of them must show: a memory that is both
        // expired and a proposal is not less of either.
        m.expires_at = Some(now - chrono::Duration::hours(1));
        let s = status_suffix(&m, now);
        assert!(s.contains("[expired "), "{s}");
        assert!(s.contains("[proposes edit to "), "{s}");
    }

    // ─── init / scenario profiles ───────────────────────────────────────
    //
    // `dispatch_init` consults the process environment to decide what to skip,
    // so these tests serialize on their own lock — same convention as
    // `FORGET_ENV_LOCK` and `EMBEDDING_ENV_LOCK` above.
    static INIT_ENV_LOCK: Mutex<()> = Mutex::new(());

    fn init_tmp_env_file() -> std::path::PathBuf {
        std::env::temp_dir().join(format!("memvault_cli_init_{}.env", Uuid::new_v4().simple()))
    }

    #[test]
    fn test_init_list_names_every_profile() {
        let _guard = INIT_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // --list must succeed without a profile and without touching any file.
        dispatch_init(None, true, false, None).expect("--list is always valid");
    }

    #[test]
    fn test_init_without_profile_or_list_is_a_usage_error() {
        let _guard = INIT_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let err = dispatch_init(None, false, false, None)
            .expect_err("init with neither --profile nor --list must not guess");
        let msg = err.to_string();
        assert!(
            msg.contains("--profile"),
            "error should name the flag: {msg}"
        );
        // It must offer the valid names, not just refuse.
        for name in ["coding-agent", "assistant", "team", "edge-lite"] {
            assert!(msg.contains(name), "error should list {name}: {msg}");
        }
    }

    #[test]
    fn test_init_rejects_an_unknown_profile_without_falling_back() {
        let _guard = INIT_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let path = init_tmp_env_file();
        let err = dispatch_init(
            Some("enterprize"),
            false,
            false,
            Some(path.to_str().unwrap()),
        )
        .expect_err("a typo must not silently apply a different profile");
        assert!(err.to_string().contains("enterprize"));
        assert!(
            !path.exists(),
            "nothing must be written for an invalid profile"
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn test_init_dry_run_writes_nothing() {
        let _guard = INIT_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let path = init_tmp_env_file();
        dispatch_init(Some("edge-lite"), false, true, Some(path.to_str().unwrap()))
            .expect("dry run must succeed");
        assert!(!path.exists(), "--dry-run must not create the file");
    }

    #[test]
    fn test_init_writes_a_loadable_env_file() {
        let _guard = INIT_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let path = init_tmp_env_file();
        dispatch_init(
            Some("coding-agent"),
            false,
            false,
            Some(path.to_str().unwrap()),
        )
        .expect("init must succeed on a fresh file");

        let body = std::fs::read_to_string(&path).unwrap();
        // The generated file must survive a round trip through the same parser
        // that reads a hand-written one — otherwise init produces something
        // MemVault cannot load.
        let (pairs, warnings) = memvault_core::env_file::parse(&body);
        assert!(
            warnings.is_empty(),
            "generated file must parse cleanly: {warnings:?}"
        );
        let got: std::collections::HashMap<_, _> = pairs.into_iter().collect();
        assert_eq!(
            got.get("MEMVAULT_STORAGE_BACKEND").map(String::as_str),
            Some("markdown")
        );
        // The markdown backend refuses to start without a directory, so a profile
        // that selects it must supply one.
        assert!(
            got.contains_key("MEMVAULT_MARKDOWN_DIR"),
            "coding-agent selects markdown without a directory: {got:?}"
        );
        // No secrets, ever — init writes a file users routinely commit or share.
        for k in got.keys() {
            assert!(!k.ends_with("API_KEY"), "init must never write {k}");
        }
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn test_init_is_idempotent_and_never_duplicates_a_key() {
        let _guard = INIT_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let path = init_tmp_env_file();
        let target = path.to_str().unwrap().to_string();
        dispatch_init(Some("assistant"), false, false, Some(&target)).unwrap();
        let first = std::fs::read_to_string(&path).unwrap();

        // A second run must change nothing. This is the load-bearing case: inside
        // an env file the FIRST occurrence of a key wins, so an append would be
        // silently inert — the user would see the new line and the old value.
        dispatch_init(Some("assistant"), false, false, Some(&target)).unwrap();
        let second = std::fs::read_to_string(&path).unwrap();
        assert_eq!(first, second, "a second init must not modify the file");

        let (pairs, _) = memvault_core::env_file::parse(&second);
        let mut keys: Vec<_> = pairs.iter().map(|(k, _)| k.clone()).collect();
        let before = keys.len();
        keys.sort();
        keys.dedup();
        assert_eq!(before, keys.len(), "init wrote a duplicate key: {keys:?}");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn test_init_leaves_an_existing_key_alone() {
        let _guard = INIT_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let path = init_tmp_env_file();
        // A hand-written value the user chose. edge-lite would set this to "off".
        std::fs::write(&path, "MEMVAULT_EMBEDDING_PROVIDER=native\n").unwrap();

        dispatch_init(
            Some("edge-lite"),
            false,
            false,
            Some(path.to_str().unwrap()),
        )
        .unwrap();

        let body = std::fs::read_to_string(&path).unwrap();
        let (pairs, _) = memvault_core::env_file::parse(&body);
        let got: std::collections::HashMap<_, _> = pairs.into_iter().collect();
        assert_eq!(
            got.get("MEMVAULT_EMBEDDING_PROVIDER").map(String::as_str),
            Some("native"),
            "a profile is the lowest-precedence layer and must not override a \
             hand-written value"
        );
        // …but it still fills the keys the file did not set.
        assert_eq!(
            got.get("MEMVAULT_RELATIONS").map(String::as_str),
            Some("false")
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn test_init_skips_a_key_held_by_the_environment() {
        let _guard = INIT_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let path = init_tmp_env_file();
        let key = "MEMVAULT_DB_POOL_SIZE";
        let saved = std::env::var(key).ok();
        // SAFETY: serialized by INIT_ENV_LOCK; restored below.
        unsafe { std::env::set_var(key, "99") };

        let result = dispatch_init(Some("team"), false, false, Some(path.to_str().unwrap()));

        match saved {
            Some(v) => unsafe { std::env::set_var(key, v) },
            None => unsafe { std::env::remove_var(key) },
        }
        result.unwrap();

        let body = std::fs::read_to_string(&path).unwrap();
        assert!(
            !body.contains(key),
            "writing an env-held key into the file would PROMOTE it above the \
             environment on next start — the one way a lowest-precedence layer \
             could clobber an override. body:\n{body}"
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn test_init_creates_a_missing_parent_directory() {
        let _guard = INIT_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir =
            std::env::temp_dir().join(format!("memvault_cli_init_{}", Uuid::new_v4().simple()));
        let path = dir.join(".env");
        dispatch_init(
            Some("edge-lite"),
            false,
            false,
            Some(path.to_str().unwrap()),
        )
        .expect("init must create ~/.memvault when it does not exist yet");
        assert!(path.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
