use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tracing::{debug, info, warn};

use crate::error::{MemVaultError, Result};
use crate::models::*;
use crate::router::MemoryRouter;
use crate::storage::MemoryStore;

// SyncState is implemented as a u64 hash via MemoryStore::sync_state_hash.

/// Safe generated-file guarantees for those targets had no
/// explicit marker and backing up any file that did have one
/// (the latter should be preferred over overwriting).
const CLAUDE_MARKER: &str = "# Memory Context";
const AGENTS_MARKER: &str = "# Project Instructions";
/// Timestamped backups kept per protected file in `.memvault-backups/`.
/// Every sync that finds a hand-written file in place writes a fresh backup;
/// without pruning the directory grows on every run for as long as the
/// conflict persists.
const BACKUPS_TO_KEEP: usize = 5;

/// The single registered agent each per-host sync target is generated for,
/// so `AgentProfile.inject_channel` can gate it the same way it gates `mcp`
/// and `proxy` (docs/DESIGN.md §6.1.3). `AGENTS.md` and `MEMORY-INDEX.md` have
/// no single owning host (AGENTS.md is a cross-tool standard, the index is a
/// catalog, not a delivery path) and are deliberately left ungated.
const TARGET_OWNERS: &[(&str, &str)] = &[
    ("CLAUDE.md", "claude-code"),
    (".cursorrules", "cursor"),
    (".clinerules", "cline"),
    (".github/copilot-instructions.md", "vscode"),
];

/// Detected project context for memory filtering.
#[derive(Debug, Clone)]
pub struct ProjectContext {
    pub name: String,
    pub tech_stack: Vec<String>,
    pub root: PathBuf,
}

/// Configuration for sync output.
#[derive(Debug, Clone)]
pub struct SyncConfig {
    pub generate_claude_md: bool,
    pub generate_agents_md: bool,
    pub generate_copilot: bool,
    pub generate_cursorrules: bool,
    pub generate_clinerules: bool,
    /// Lightweight catalog (type + priority + content-derived one-liner, no
    /// full text) — a cheap "scan the map first" artifact, distinct from the
    /// full-content generators above. See docs/PERSONAL-MEMORY-INSPIRATION.md.
    pub generate_index: bool,
    pub max_chars_compact: usize,
    pub max_chars_full: usize,
    /// Polling interval in seconds for --watch mode.
    pub watch_interval_secs: u64,
}

impl Default for SyncConfig {
    fn default() -> Self {
        Self {
            generate_claude_md: true,
            generate_agents_md: true,
            generate_copilot: true,
            generate_cursorrules: true,
            generate_clinerules: true,
            generate_index: true,
            max_chars_compact: 2000,
            max_chars_full: 6000,
            watch_interval_secs: 5,
        }
    }
}

pub struct SyncEngine {
    store: Arc<dyn MemoryStore>,
    config: SyncConfig,
    router: Option<Arc<MemoryRouter>>,
}

impl SyncEngine {
    pub fn new(store: Arc<dyn MemoryStore>) -> Self {
        Self {
            store,
            config: SyncConfig::default(),
            router: None,
        }
    }

    pub fn with_config(mut self, config: SyncConfig) -> Self {
        self.config = config;
        self
    }

    /// Wire in the agent registry so per-host targets can be gated by
    /// `inject_channel` (see `TARGET_OWNERS`). Without a router, every
    /// enabled target is written unconditionally — the pre-existing
    /// behavior.
    pub fn with_router(mut self, router: Arc<MemoryRouter>) -> Self {
        self.router = Some(router);
        self
    }

    pub fn config(&self) -> &SyncConfig {
        &self.config
    }

    /// `Some(reason)` when `target` has a registered owning agent that is
    /// pinned (via `inject_channel`) to a channel other than `sync`.
    fn channel_block_reason(&self, target: &str) -> Option<String> {
        let owner = TARGET_OWNERS
            .iter()
            .find(|(t, _)| *t == target)
            .map(|(_, owner)| *owner)?;
        let router = self.router.as_ref()?;
        if router.channel_allows(owner, InjectChannel::Sync) {
            None
        } else {
            Some(format!(
                "agent `{owner}` is configured for a different inject_channel (see agents.yaml)"
            ))
        }
    }

    /// Detect project context from the given directory.
    pub fn detect_project(dir: &Path) -> ProjectContext {
        let name = dir
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "project".to_string());

        let mut tech_stack = Vec::new();

        if dir.join("Cargo.toml").exists() {
            tech_stack.push("rust".to_string());
        }
        if dir.join("package.json").exists() {
            tech_stack.push("javascript".to_string());
            tech_stack.push("nodejs".to_string());
        }
        if dir.join("tsconfig.json").exists() {
            tech_stack.push("typescript".to_string());
        }
        if dir.join("pyproject.toml").exists()
            || dir.join("setup.py").exists()
            || dir.join("requirements.txt").exists()
        {
            tech_stack.push("python".to_string());
        }
        if dir.join("go.mod").exists() {
            tech_stack.push("go".to_string());
        }
        if dir.join("pom.xml").exists() || dir.join("build.gradle").exists() {
            tech_stack.push("java".to_string());
        }
        if dir.join("Gemfile").exists() {
            tech_stack.push("ruby".to_string());
        }
        if dir.join("docker-compose.yml").exists() || dir.join("Dockerfile").exists() {
            tech_stack.push("docker".to_string());
        }

        // Try to read package.json name
        if let Ok(content) = std::fs::read_to_string(dir.join("package.json"))
            && let Ok(pkg) = serde_json::from_str::<serde_json::Value>(&content)
            && let Some(n) = pkg.get("name").and_then(|v| v.as_str())
        {
            return ProjectContext {
                name: n.to_string(),
                tech_stack,
                root: dir.to_path_buf(),
            };
        }

        // Try Cargo.toml name
        if let Ok(content) = std::fs::read_to_string(dir.join("Cargo.toml")) {
            for line in content.lines() {
                if line.starts_with("name")
                    && let Some(n) = line.split('"').nth(1)
                {
                    return ProjectContext {
                        name: n.to_string(),
                        tech_stack,
                        root: dir.to_path_buf(),
                    };
                }
            }
        }

        ProjectContext {
            name,
            tech_stack,
            root: dir.to_path_buf(),
        }
    }

    /// Select memories relevant to this project context.
    pub async fn select_memories(&self, ctx: &ProjectContext) -> Result<Vec<SearchResult>> {
        Ok(self.select_memories_reporting(ctx).await?.0)
    }

    /// Same selection, also reporting what was deliberately held back and why.
    ///
    /// `list()` is the *inspection* path and filters nothing on purpose, so every
    /// exclusion that keeps a memory out of an agent's context has to be applied
    /// here as well. `sync` writes `AGENTS.md` / `CLAUDE.md` / `.cursor/rules/`,
    /// which Codex, Cursor and Aider read at session start — that makes it an
    /// **injection channel**, and an unfiltered one silently bypasses all of them:
    ///
    /// - superseded → archived knowledge (§14 Track C), i.e. the *previous* truth
    /// - pending proposal → a change awaiting review (§9.3.1), not current truth
    /// - expired → past its `expires_at` valid-time bound (§9.6)
    /// - unreviewed → §13.8's gate, the entire point of
    ///   `MEMVAULT_INJECT_REQUIRE_REVIEW`
    ///
    /// The review gate is *shared* with the MCP/REST injection path
    /// (`router::format::apply_unreviewed_gate`) rather than reimplemented, so the
    /// two channels cannot drift apart. The first three are structural and
    /// unconditional, matching the store's own retrieval filters.
    pub async fn select_memories_reporting(
        &self,
        ctx: &ProjectContext,
    ) -> Result<(Vec<SearchResult>, SyncExclusions)> {
        // Bound the working set pulled into memory for relevance scoring. Sync
        // is meant to surface a curated subset of memories, not a full data
        // dump — this cap keeps `list()` from becoming an unbounded table scan
        // as a vault's memory count grows.
        const MAX_SYNC_CANDIDATES: usize = 2000;
        let all = self.store.list(None, MAX_SYNC_CANDIDATES, 0).await?;
        if all.len() >= MAX_SYNC_CANDIDATES {
            warn!(
                cap = MAX_SYNC_CANDIDATES,
                "select_memories hit the candidate cap; some older memories may not be \
                 considered for sync. Consider archiving or running decay."
            );
        }

        let now = chrono::Utc::now();
        let mut excluded = SyncExclusions::default();
        let mut selected: Vec<SearchResult> = Vec::new();

        for mem in all {
            // Portable rule files have no runtime check for the observation scope.
            if crate::environment::is_environment_fact(&mem) {
                excluded.environment_scoped += 1;
                continue;
            }
            if mem.superseded_by.is_some() {
                excluded.superseded += 1;
                continue;
            }
            if mem.proposes_supersede_of.is_some() {
                excluded.pending_proposal += 1;
                continue;
            }
            if mem.is_expired_at(now) {
                excluded.expired += 1;
                continue;
            }
            let relevance = self.compute_project_relevance(&mem, ctx);
            if relevance > 0.1 {
                selected.push(SearchResult {
                    score: relevance,
                    memory: mem,
                    hit_sources: Vec::new(),
                    as_of_source: None,
                });
            }
        }

        // Shared with the session-injection path so the file channel and the MCP
        // channel apply the same trust rule. Duplicating the predicate here is how
        // the two would come to disagree.
        let mut gated: Vec<SkippedMemory> = Vec::new();
        crate::router::format::apply_unreviewed_gate(
            &mut selected,
            &mut gated,
            crate::router::format::require_review_enabled(),
        );
        excluded.unreviewed = gated.len();

        if excluded.total() > 0 {
            debug!(
                superseded = excluded.superseded,
                pending_proposal = excluded.pending_proposal,
                expired = excluded.expired,
                unreviewed = excluded.unreviewed,
                environment_scoped = excluded.environment_scoped,
                "sync held memories back from the generated instruction files"
            );
        }

        // Sort: MUST first, then by relevance
        selected.sort_by(|a, b| {
            let a_must = a.memory.priority == Priority::Must;
            let b_must = b.memory.priority == Priority::Must;
            match (a_must, b_must) {
                (true, false) => std::cmp::Ordering::Less,
                (false, true) => std::cmp::Ordering::Greater,
                _ => b
                    .score
                    .partial_cmp(&a.score)
                    .unwrap_or(std::cmp::Ordering::Equal),
            }
        });

        debug!(total = selected.len(), "memories selected for sync");
        Ok((selected, excluded))
    }

    fn compute_project_relevance(&self, mem: &Memory, ctx: &ProjectContext) -> f64 {
        // MUST always included
        if mem.priority == Priority::Must {
            return 1.0;
        }

        // Archived/decayed memories excluded
        if mem.decay_score < 0.3 || mem.namespace.starts_with("archived:") {
            return 0.0;
        }

        let mut score: f64 = 0.3; // base relevance

        // Project namespace match
        let project_ns =
            crate::models::canonical_project_namespace(&format!("project:{}", ctx.name))
                .into_owned();
        if mem.namespace == project_ns {
            score += 0.4;
        }

        // Tech stack tag match
        for tag in &mem.tags {
            let tag_lower = tag.to_lowercase();
            if ctx
                .tech_stack
                .iter()
                .any(|t| tag_lower.contains(t) || t.contains(&tag_lower))
            {
                score += 0.2;
                break;
            }
        }

        // Coding/style tags are broadly useful
        if mem.tags.iter().any(|t| t == "coding" || t == "style") {
            score += 0.1;
        }

        score.min(1.0)
    }

    /// Generate all instruction files in the project directory.
    pub async fn sync(&self, project_dir: &Path) -> Result<SyncReport> {
        let ctx = Self::detect_project(project_dir);
        info!(project = %ctx.name, tech_stack = ?ctx.tech_stack, "syncing memories to project files");

        let (memories, memories_excluded) = self.select_memories_reporting(&ctx).await?;

        let mut report = SyncReport {
            files_written: Vec::new(),
            memories_synced: memories.len(),
            files_skipped: Vec::new(),
            memories_excluded,
        };

        // Every known target is accounted for: written, or skipped WITH a
        // reason — a silent "just not generated" is what this prevents.
        let skip_if_disabled = |enabled: bool, target: &str, report: &mut SyncReport| {
            if !enabled {
                report.files_skipped.push(SyncSkip {
                    target: target.to_string(),
                    reason: "disabled in sync config".to_string(),
                });
            }
        };

        if self.config.generate_claude_md {
            if let Some(reason) = self.channel_block_reason("CLAUDE.md") {
                report.files_skipped.push(SyncSkip {
                    target: "CLAUDE.md".to_string(),
                    reason,
                });
            } else {
                let content = self.generate_claude_md(&memories);
                let path = project_dir.join("CLAUDE.md");
                self.record_write("CLAUDE.md", &path, &content, &mut report)?;
            }
        }
        skip_if_disabled(self.config.generate_claude_md, "CLAUDE.md", &mut report);

        if self.config.generate_agents_md {
            let content = self.generate_agents_md(&memories);
            let path = project_dir.join("AGENTS.md");
            self.record_write("AGENTS.md", &path, &content, &mut report)?;
        }
        skip_if_disabled(self.config.generate_agents_md, "AGENTS.md", &mut report);

        if self.config.generate_copilot {
            if let Some(reason) = self.channel_block_reason(".github/copilot-instructions.md") {
                report.files_skipped.push(SyncSkip {
                    target: ".github/copilot-instructions.md".to_string(),
                    reason,
                });
            } else {
                let content = self.generate_copilot_md(&memories);
                let dir = project_dir.join(".github");
                std::fs::create_dir_all(&dir).ok();
                let path = dir.join("copilot-instructions.md");
                self.record_write(
                    ".github/copilot-instructions.md",
                    &path,
                    &content,
                    &mut report,
                )?;
            }
        }
        skip_if_disabled(
            self.config.generate_copilot,
            ".github/copilot-instructions.md",
            &mut report,
        );

        if self.config.generate_cursorrules {
            if let Some(reason) = self.channel_block_reason(".cursorrules") {
                report.files_skipped.push(SyncSkip {
                    target: ".cursorrules".to_string(),
                    reason,
                });
            } else {
                let content = self.generate_cursorrules(&memories);
                let path = project_dir.join(".cursorrules");
                self.record_write(".cursorrules", &path, &content, &mut report)?;
            }
        }
        skip_if_disabled(
            self.config.generate_cursorrules,
            ".cursorrules",
            &mut report,
        );

        if self.config.generate_clinerules {
            if let Some(reason) = self.channel_block_reason(".clinerules") {
                report.files_skipped.push(SyncSkip {
                    target: ".clinerules".to_string(),
                    reason,
                });
            } else {
                let content = self.generate_clinerules(&memories);
                let path = project_dir.join(".clinerules");
                self.record_write(".clinerules", &path, &content, &mut report)?;
            }
        }
        skip_if_disabled(self.config.generate_clinerules, ".clinerules", &mut report);

        if self.config.generate_index {
            let content = self.generate_index_md(&memories);
            let path = project_dir.join("MEMORY-INDEX.md");
            self.record_write("MEMORY-INDEX.md", &path, &content, &mut report)?;
        }
        skip_if_disabled(self.config.generate_index, "MEMORY-INDEX.md", &mut report);

        info!(
            files = report.files_written.len(),
            memories = report.memories_synced,
            "sync complete"
        );
        Ok(report)
    }

    fn write_if_changed(&self, path: &Path, content: &str) -> Result<Option<String>> {
        let existing = if path.exists() {
            std::fs::read_to_string(path).unwrap_or_default()
        } else {
            String::new()
        };

        // Never clobber a hand-written file: a target that is not clearly
        // MemVault-generated gets a timestamped backup and is left in place.
        // (The old check inspected the *new* content, so a generated
        // CLAUDE.md/AGENTS.md always passed and overwrote whatever was there.)
        if path.exists() && existing != content && !Self::looks_generated(&existing) {
            let backup = Self::backup_file(path, &existing)?;
            println!(
                "Sync skipped {} because it does not have a MemVault marker; existing file preserved (backup: {}).",
                path.display(),
                backup.display()
            );
            return Ok(Some(format!(
                "Existing file does not have a MemVault marker; preserved (backup: {})",
                backup.display()
            )));
        }

        if existing == content {
            return Ok(None);
        }
        std::fs::write(path, content).map_err(|e| {
            MemVaultError::Storage(format!("Failed to write {}: {}", path.display(), e))
        })?;
        debug!(path = %path.display(), "file updated");
        Ok(None)
    }

    /// Whether an existing file carries a marker identifying it as a
    /// MemVault sync artifact. Used to distinguish regeneratable output from
    /// a user's own file with the same conventional name.
    ///
    /// Two layers of strictness, both earned from real false positives:
    /// only the first few non-blank lines are inspected (every generator
    /// emits its marker as the file's opening line(s)), and within those
    /// lines the marker must *open* the line — a hand-written file that
    /// merely quotes a marker mid-sentence ("its sync writes a
    /// `# Memory Context` header", found by E2E within the first three
    /// lines of a team handbook) must not be mistaken for generated output
    /// and overwritten. Covers all six generator templates: CLAUDE.md and
    /// AGENTS.md heading markers, the `<!-- Auto-generated … -->` comment
    /// (AGENTS.md/copilot line 2), the `# Auto-generated …` heading
    /// (cursorrules/clinerules line 1) and the Memory Index heading.
    fn looks_generated(content: &str) -> bool {
        content
            .lines()
            .map(str::trim_start)
            .filter(|l| !l.trim().is_empty())
            .take(3)
            .any(|l| {
                l.starts_with(CLAUDE_MARKER)
                    || l.starts_with(AGENTS_MARKER)
                    || l.starts_with("<!-- Auto-generated by MemVault")
                    || l.starts_with("# Auto-generated by MemVault")
                    || l.starts_with("# Memory Index (Auto-generated by MemVault)")
            })
    }

    fn backup_file(path: &Path, content: &str) -> Result<PathBuf> {
        let dir = path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join(".memvault-backups");
        std::fs::create_dir_all(&dir).map_err(|e| {
            MemVaultError::Storage(format!(
                "Failed to create backup dir {}: {}",
                dir.display(),
                e
            ))
        })?;
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "file".to_string());
        let stamp = chrono::Utc::now().format("%Y%m%dT%H%M%S%.fZ");
        let backup = dir.join(format!("{name}.{stamp}.bak"));
        std::fs::write(&backup, content).map_err(|e| {
            MemVaultError::Storage(format!(
                "Failed to write backup {}: {}",
                backup.display(),
                e
            ))
        })?;
        Self::prune_backups(&dir, &name);
        Ok(backup)
    }

    /// Keep only the newest [`BACKUPS_TO_KEEP`] backups of `file_name`,
    /// deleting older ones. The `%Y%m%dT%H%M%S%.fZ` timestamp suffix sorts
    /// chronologically as plain text, so a lexicographic sort is enough.
    /// Best-effort: a failed directory scan or delete is logged, not fatal —
    /// pruning must never break the sync that triggered it.
    fn prune_backups(dir: &Path, file_name: &str) {
        let prefix = format!("{file_name}.");
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        let mut backups: Vec<PathBuf> = entries
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .map(|n| {
                        let n = n.to_string_lossy();
                        n.starts_with(&prefix) && n.ends_with(".bak")
                    })
                    .unwrap_or(false)
            })
            .collect();
        if backups.len() <= BACKUPS_TO_KEEP {
            return;
        }
        backups.sort();
        for old in &backups[..backups.len() - BACKUPS_TO_KEEP] {
            match std::fs::remove_file(old) {
                Ok(()) => debug!(path = %old.display(), "pruned old sync backup"),
                Err(e) => {
                    warn!(path = %old.display(), error = %e, "failed to prune old sync backup")
                }
            }
        }
    }

    /// Write one generated target and account for it in the report: written
    /// only when `write_if_changed` actually wrote; preserved-with-reason
    /// files land in `files_skipped` instead of being falsely reported as
    /// generated.
    fn record_write(
        &self,
        target: &str,
        path: &Path,
        content: &str,
        report: &mut SyncReport,
    ) -> Result<()> {
        match self.write_if_changed(path, content)? {
            Some(reason) => report.files_skipped.push(SyncSkip {
                target: target.to_string(),
                reason,
            }),
            None => report.files_written.push(path.to_path_buf()),
        }
        Ok(())
    }

    // --- Format generators ---

    fn generate_claude_md(&self, memories: &[SearchResult]) -> String {
        let mut out = String::from("# Memory Context (Auto-generated by MemVault)\n\n");
        out.push_str(
            "> Do not edit this file manually. Run `memvault-cli sync` to regenerate.\n\n",
        );

        let musts: Vec<_> = memories
            .iter()
            .filter(|r| r.memory.priority == Priority::Must)
            .collect();
        let refs: Vec<_> = memories
            .iter()
            .filter(|r| r.memory.priority != Priority::Must)
            .take(15)
            .collect();

        if !musts.is_empty() {
            out.push_str("## Rules (MUST follow)\n\n");
            for r in &musts {
                let text = r.memory.instruction.as_deref().unwrap_or(&r.memory.content);
                out.push_str(&format!("- {}\n", text));
            }
            out.push('\n');
        }

        if !refs.is_empty() {
            out.push_str("## Context\n\n");
            for r in &refs {
                let text = r.memory.instruction.as_deref().unwrap_or(&r.memory.content);
                out.push_str(&format!("- {}\n", text));
            }
            out.push('\n');
        }

        self.truncate_to(&out, self.config.max_chars_full)
    }

    fn generate_agents_md(&self, memories: &[SearchResult]) -> String {
        let mut out = String::from("# Project Instructions\n\n");
        out.push_str("<!-- Auto-generated by MemVault. Run `memvault-cli sync` to update. -->\n\n");

        let musts: Vec<_> = memories
            .iter()
            .filter(|r| r.memory.priority == Priority::Must)
            .collect();
        let refs: Vec<_> = memories
            .iter()
            .filter(|r| r.memory.priority != Priority::Must)
            .take(12)
            .collect();

        if !musts.is_empty() {
            out.push_str("## Mandatory Rules\n\n");
            for r in &musts {
                let text = r.memory.instruction.as_deref().unwrap_or(&r.memory.content);
                out.push_str(&format!("- {}\n", text));
            }
            out.push('\n');
        }

        if !refs.is_empty() {
            out.push_str("## Project Context\n\n");
            for r in &refs {
                let text = r.memory.instruction.as_deref().unwrap_or(&r.memory.content);
                out.push_str(&format!("- {}\n", text));
            }
        }

        self.truncate_to(&out, self.config.max_chars_full)
    }

    fn generate_copilot_md(&self, memories: &[SearchResult]) -> String {
        // Copilot has ~8000 char limit, keep it concise
        let mut out = String::from("# Copilot Instructions\n\n");
        out.push_str("<!-- Auto-generated by MemVault. Run `memvault-cli sync` to update. -->\n\n");

        for r in memories
            .iter()
            .filter(|r| r.memory.priority == Priority::Must)
        {
            let text = r.memory.instruction.as_deref().unwrap_or(&r.memory.content);
            out.push_str(&format!("- ALWAYS: {}\n", text));
        }

        let refs: Vec<_> = memories
            .iter()
            .filter(|r| r.memory.priority != Priority::Must)
            .take(8)
            .collect();

        if !refs.is_empty() {
            out.push_str("\n## Context\n\n");
            for r in &refs {
                let text = r.memory.instruction.as_deref().unwrap_or(&r.memory.content);
                out.push_str(&format!("- {}\n", text));
            }
        }

        self.truncate_to(&out, 7500)
    }

    fn generate_cursorrules(&self, memories: &[SearchResult]) -> String {
        let mut out = String::new();
        out.push_str("# Auto-generated by MemVault. Run `memvault-cli sync` to update.\n\n");

        for r in memories
            .iter()
            .filter(|r| r.memory.priority == Priority::Must)
        {
            let text = r.memory.instruction.as_deref().unwrap_or(&r.memory.content);
            out.push_str(&format!("- {}\n", text));
        }

        let refs: Vec<_> = memories
            .iter()
            .filter(|r| r.memory.priority != Priority::Must)
            .take(10)
            .collect();

        if !refs.is_empty() {
            out.push_str("\nContext:\n");
            for r in &refs {
                let text = r.memory.instruction.as_deref().unwrap_or(&r.memory.content);
                out.push_str(&format!("- {}\n", text));
            }
        }

        self.truncate_to(&out, self.config.max_chars_full)
    }

    fn generate_clinerules(&self, memories: &[SearchResult]) -> String {
        // Cline sends every turn — keep very compact
        let mut out = String::new();
        out.push_str("# Auto-generated by MemVault. Run `memvault-cli sync` to update.\n\n");

        for r in memories
            .iter()
            .filter(|r| r.memory.priority == Priority::Must)
            .take(5)
        {
            let text = r.memory.instruction.as_deref().unwrap_or(&r.memory.content);
            out.push_str(&format!("ALWAYS: {}\n", text));
        }

        let refs: Vec<_> = memories
            .iter()
            .filter(|r| r.memory.priority != Priority::Must)
            .take(5)
            .collect();

        for r in &refs {
            let text = r.memory.instruction.as_deref().unwrap_or(&r.memory.content);
            out.push_str(&format!("NOTE: {}\n", text));
        }

        self.truncate_to(&out, self.config.max_chars_compact)
    }

    /// Lightweight catalog: one line per memory (type + priority + a
    /// content-derived pseudo-title), no full instruction/content text —
    /// meant as a cheap "scan the map first" artifact a human or low-budget
    /// agent can read before pulling full content via CLAUDE.md/AGENTS.md or
    /// `search_memory`. MemVault has no dedicated title/description field
    /// yet, so v1 derives the pseudo-title from `content`'s first ~80 chars
    /// (deliberate simplification, see docs/PERSONAL-MEMORY-INSPIRATION.md).
    fn generate_index_md(&self, memories: &[SearchResult]) -> String {
        let mut out = String::from("# Memory Index (Auto-generated by MemVault)\n\n");
        out.push_str(
            "> 一行一条，只列类型/优先级/内容摘要，不含正文；完整内容见 CLAUDE.md/AGENTS.md 或 search_memory。\n\n",
        );

        for r in memories {
            let mem = &r.memory;
            let type_str = serde_json::to_string(&mem.memory_type).unwrap_or_default();
            let type_str = type_str.trim_matches('"').to_uppercase();
            let priority_str = match mem.priority {
                Priority::Must => "MUST",
                Priority::Reference => "REFERENCE",
                Priority::Background => "BACKGROUND",
            };
            let char_count = mem.content.chars().count();
            let title: String = mem.content.chars().take(80).collect();
            let title = if char_count > 80 {
                format!("{title}...")
            } else {
                title
            };
            let tags = if mem.tags.is_empty() {
                String::new()
            } else {
                format!(", tags: {}", mem.tags.join(","))
            };
            out.push_str(&format!(
                "- [{type_str}][{priority_str}] {title} (namespace: {}{tags})\n",
                mem.namespace
            ));
        }

        out
    }

    /// Run sync in a polling watch loop. Blocks indefinitely; suitable for daemon mode.
    /// `stop_signal` — set to true to gracefully stop the loop.
    pub async fn sync_with_watch(
        &self,
        project_dir: &Path,
        stop_signal: Arc<AtomicBool>,
    ) -> Result<()> {
        let mut last_hash = self.store.sync_state_hash().await?;

        // Run initial sync immediately
        let report = self.sync(project_dir).await?;
        info!(
            files = report.files_written.len(),
            memories = report.memories_synced,
            "initial sync complete"
        );

        let mut interval = tokio::time::interval(std::time::Duration::from_secs(
            self.config.watch_interval_secs,
        ));

        while !stop_signal.load(Ordering::Relaxed) {
            interval.tick().await;

            match self.store.sync_state_hash().await {
                Ok(hash) => {
                    if hash != last_hash {
                        debug!("change detected, re-syncing");
                        if let Err(e) = self.sync(project_dir).await {
                            warn!(error = %e, "sync failed on change");
                        }
                        last_hash = hash;
                    }
                }
                Err(e) => warn!(error = %e, "failed to check sync state"),
            }
        }

        info!("sync watch loop stopped");
        Ok(())
    }

    fn truncate_to(&self, content: &str, max_chars: usize) -> String {
        if content.len() <= max_chars {
            content.to_string()
        } else {
            let truncated: String = content.chars().take(max_chars - 30).collect();
            format!("{}\n\n<!-- truncated by MemVault -->", truncated)
        }
    }
}

/// A sync target that was NOT written, with the reason. Coverage accounting:
/// "which targets did this sync cover" must be answerable without reading
/// the config, and deliberate omissions must be distinguishable from gaps.
#[derive(Debug, Clone)]
pub struct SyncSkip {
    pub target: String,
    pub reason: String,
}

/// Why memories were held back from the generated instruction files.
///
/// Reported rather than silent, matching `DecayReport`: `sync` writes files that
/// Codex / Cursor / Aider read at session start, so "why isn't this rule in my
/// AGENTS.md" needs an answer that does not require reading the source.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct SyncExclusions {
    /// Superseded by a newer fact — archived knowledge, the *previous* truth.
    pub superseded: usize,
    /// A pending edit proposal (§9.3.1): a change awaiting review, not current truth.
    pub pending_proposal: usize,
    /// Past its `expires_at` valid-time bound (§9.6).
    pub expired: usize,
    /// Dropped by §13.8's review gate (`MEMVAULT_INJECT_REQUIRE_REVIEW`, default on).
    pub unreviewed: usize,
    /// Environment observations are not portable instructions.
    pub environment_scoped: usize,
}

impl SyncExclusions {
    pub fn total(&self) -> usize {
        self.superseded
            + self.pending_proposal
            + self.expired
            + self.unreviewed
            + self.environment_scoped
    }
}

#[derive(Debug)]
pub struct SyncReport {
    pub files_written: Vec<PathBuf>,
    pub memories_synced: usize,
    pub files_skipped: Vec<SyncSkip>,
    /// Memories that existed in the store but were deliberately not written into
    /// any instruction file. See [`SyncExclusions`].
    pub memories_excluded: SyncExclusions,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::sqlite::SqliteStore;

    /// `sync` only writes memories that pass §13.8's review gate, so every
    /// fixture has to be reviewed — otherwise a test about archived namespaces or
    /// low decay would pass for the wrong reason (excluded as unreviewed), and
    /// would keep passing if the behaviour it claims to check were removed.
    fn reviewed(mut m: Memory) -> Memory {
        m.human_reviewed = true;
        m.ai_generated = false;
        m
    }

    async fn setup() -> Arc<SqliteStore> {
        let store = Arc::new(SqliteStore::in_memory().unwrap());
        let agent = SourceAgent {
            id: "test".into(),
            agent_type: "general".into(),
            session_id: None,
        };

        let mut m1 = reviewed(Memory::new(
            MemoryType::Preference,
            "use Python".into(),
            Priority::Must,
            agent.clone(),
        ));
        m1.instruction = Some("Always use Python, never Java".into());
        m1.tags = vec!["coding".into(), "python".into()];

        let mut m2 = reviewed(Memory::new(
            MemoryType::Fact,
            "project uses FastAPI".into(),
            Priority::Reference,
            agent.clone(),
        ));
        m2.tags = vec!["coding".into(), "python".into()];

        let m3 = reviewed(Memory::new(
            MemoryType::Preference,
            "writing style concise".into(),
            Priority::Reference,
            agent,
        ));

        store.save(m1).await.unwrap();
        store.save(m2).await.unwrap();
        store.save(m3).await.unwrap();
        store
    }

    #[test]
    fn test_detect_project_with_cargo() {
        let dir = std::env::temp_dir().join("memvault_test_detect");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("Cargo.toml"), "[package]\nname = \"my-app\"\n").unwrap();

        let ctx = SyncEngine::detect_project(&dir);
        assert_eq!(ctx.name, "my-app");
        assert!(ctx.tech_stack.contains(&"rust".to_string()));

        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn test_select_memories() {
        let store = setup().await;
        let engine = SyncEngine::new(store);

        let ctx = ProjectContext {
            name: "test-project".into(),
            tech_stack: vec!["python".into()],
            root: PathBuf::from("/tmp"),
        };

        let memories = engine.select_memories(&ctx).await.unwrap();
        assert!(!memories.is_empty());
        // MUST should be first
        assert_eq!(memories[0].memory.priority, Priority::Must);
    }

    #[tokio::test]
    async fn test_select_memories_excludes_archived_namespace() {
        let store = Arc::new(SqliteStore::in_memory().unwrap());
        let agent = SourceAgent {
            id: "test".into(),
            agent_type: "general".into(),
            session_id: None,
        };

        let mut archived = reviewed(Memory::new(
            MemoryType::Fact,
            "old archived fact".into(),
            Priority::Reference,
            agent,
        ));
        archived.namespace = "archived:old-project".into();
        store.save(archived).await.unwrap();

        let engine = SyncEngine::new(store);
        let ctx = ProjectContext {
            name: "test-project".into(),
            tech_stack: vec![],
            root: PathBuf::from("/tmp"),
        };

        let memories = engine.select_memories(&ctx).await.unwrap();
        assert!(
            memories
                .iter()
                .all(|m| !m.memory.namespace.starts_with("archived:")),
            "archived-namespace memories must never be selected for sync"
        );
    }

    #[tokio::test]
    async fn test_select_memories_excludes_low_decay_score() {
        let store = Arc::new(SqliteStore::in_memory().unwrap());
        let agent = SourceAgent {
            id: "test".into(),
            agent_type: "general".into(),
            session_id: None,
        };

        let mut decayed = reviewed(Memory::new(
            MemoryType::Fact,
            "faded memory".into(),
            Priority::Reference,
            agent,
        ));
        decayed.decay_score = 0.1; // below the 0.3 relevance threshold
        store.save(decayed).await.unwrap();

        let engine = SyncEngine::new(store);
        let ctx = ProjectContext {
            name: "test-project".into(),
            tech_stack: vec![],
            root: PathBuf::from("/tmp"),
        };

        let memories = engine.select_memories(&ctx).await.unwrap();
        assert!(
            memories.iter().all(|m| m.memory.content != "faded memory"),
            "heavily decayed memories must be excluded from sync selection"
        );
    }

    #[tokio::test]
    async fn test_select_memories_boosts_project_namespace_match() {
        let store = Arc::new(SqliteStore::in_memory().unwrap());
        let agent = SourceAgent {
            id: "test".into(),
            agent_type: "general".into(),
            session_id: None,
        };

        let mut project_mem = reviewed(Memory::new(
            MemoryType::Fact,
            "project-specific detail".into(),
            Priority::Reference,
            agent.clone(),
        ));
        project_mem.namespace = "project:my-app".into();

        let global_mem = reviewed(Memory::new(
            MemoryType::Fact,
            "unrelated global detail".into(),
            Priority::Reference,
            agent,
        ));

        store.save(project_mem).await.unwrap();
        store.save(global_mem).await.unwrap();

        let engine = SyncEngine::new(store);
        let ctx = ProjectContext {
            name: "my-app".into(),
            tech_stack: vec![],
            root: PathBuf::from("/tmp"),
        };

        let memories = engine.select_memories(&ctx).await.unwrap();
        let project_result = memories
            .iter()
            .find(|m| m.memory.content == "project-specific detail")
            .expect("project-namespace memory should be selected");
        let global_result = memories
            .iter()
            .find(|m| m.memory.content == "unrelated global detail")
            .expect("global memory should still be selected at base relevance");

        assert!(
            project_result.score > global_result.score,
            "project-namespace match should score higher than a global-namespace memory"
        );
    }

    #[tokio::test]
    async fn test_generate_claude_md() {
        let store = setup().await;
        let engine = SyncEngine::new(store);

        let ctx = ProjectContext {
            name: "test".into(),
            tech_stack: vec!["python".into()],
            root: PathBuf::from("/tmp"),
        };

        let memories = engine.select_memories(&ctx).await.unwrap();
        let content = engine.generate_claude_md(&memories);

        assert!(content.contains("# Memory Context"));
        assert!(content.contains("Always use Python"));
        assert!(content.contains("## Rules (MUST follow)"));
    }

    #[tokio::test]
    async fn test_generate_agents_md() {
        let store = setup().await;
        let engine = SyncEngine::new(store);

        let ctx = ProjectContext {
            name: "test".into(),
            tech_stack: vec!["python".into()],
            root: PathBuf::from("/tmp"),
        };

        let memories = engine.select_memories(&ctx).await.unwrap();
        let content = engine.generate_agents_md(&memories);

        assert!(content.contains("# Project Instructions"));
        assert!(content.contains("## Mandatory Rules"));
    }

    #[tokio::test]
    async fn test_sync_writes_files() {
        let store = setup().await;
        let engine = SyncEngine::new(store);

        let dir = std::env::temp_dir().join("memvault_test_sync");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("Cargo.toml"), "[package]\nname = \"test-proj\"\n").unwrap();

        let report = engine.sync(&dir).await.unwrap();

        assert!(report.files_written.len() >= 4);
        assert!(dir.join("CLAUDE.md").exists());
        assert!(dir.join("AGENTS.md").exists());
        assert!(dir.join(".clinerules").exists());

        let claude_content = std::fs::read_to_string(dir.join("CLAUDE.md")).unwrap();
        assert!(claude_content.contains("Always use Python"));

        std::fs::remove_dir_all(&dir).ok();
    }

    /// Audit #18 end to end: `--watch` must regenerate when a rule EXPIRES,
    /// with no database write at all. Expiry changes no stored column, so the
    /// old COUNT/MAX(updated_at) hash never moved and the watch loop kept
    /// serving the file it wrote before the bound was crossed — hosts (Claude
    /// Code, Codex, Cursor) read a retired rule forever. The expired-count
    /// hash component trips the regeneration; generation itself already
    /// excludes expired memories.
    #[tokio::test]
    async fn test_watch_regenerates_when_a_rule_expires_without_any_write() {
        let store = Arc::new(SqliteStore::in_memory().unwrap());
        let agent = SourceAgent {
            id: "test".into(),
            agent_type: "general".into(),
            session_id: None,
        };
        let mut rule = reviewed(Memory::new(
            MemoryType::Preference,
            "always run the smoke suite before deploying".into(),
            Priority::Must,
            agent,
        ));
        rule.instruction = Some("Always run the smoke suite before deploying".into());
        rule.expires_at = Some(chrono::Utc::now() + chrono::Duration::milliseconds(1500));
        store.save(rule).await.unwrap();

        let dir = std::env::temp_dir().join(format!(
            "memvault_watch_expiry_{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("Cargo.toml"), "[package]\nname = \"watch-proj\"\n").unwrap();

        let engine = SyncEngine::new(store).with_config(SyncConfig {
            watch_interval_secs: 1,
            ..SyncConfig::default()
        });
        let stop = Arc::new(AtomicBool::new(false));
        let watcher = {
            let dir = dir.clone();
            let stop = stop.clone();
            tokio::spawn(async move { engine.sync_with_watch(&dir, stop).await })
        };

        // The initial sync writes the rule (it is not expired yet).
        let mut present = false;
        for _ in 0..40 {
            if let Ok(body) = std::fs::read_to_string(dir.join("CLAUDE.md"))
                && body.contains("smoke suite")
            {
                present = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert!(
            present,
            "test premise: the rule is in the generated file before expiry"
        );

        // Advance NOTHING but the clock: no store write from here on. The
        // bound crosses at ~1.5s; the 1s-interval poll must notice via the
        // hash and rewrite the file without the rule.
        let mut gone = false;
        for _ in 0..120 {
            if let Ok(body) = std::fs::read_to_string(dir.join("CLAUDE.md"))
                && !body.contains("smoke suite")
            {
                gone = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        watcher.await.unwrap().unwrap();
        assert!(
            gone,
            "the expired rule must disappear from the generated file without any database write"
        );

        std::fs::remove_dir_all(&dir).ok();
    }

    // --- exclusions: sync is an injection channel, not a data dump ---
    //
    // `sync` writes AGENTS.md / CLAUDE.md / .cursor/rules, which Codex, Cursor
    // and Aider read at session start. `list()` filters nothing on purpose (it is
    // the inspection path), so every exclusion that keeps a memory out of an
    // agent's context has to be re-applied here or the file channel silently
    // bypasses all of them.
    //
    // These tests cover the default `MEMVAULT_INJECT_REQUIRE_REVIEW=on`
    // behaviour. The switch-off path is deliberately not exercised here: flipping
    // that variable mutates process-wide state, and other suites (router::format)
    // read it concurrently, so testing it here would make their results depend on
    // test ordering. `format.rs` owns that coverage.

    fn ctx() -> ProjectContext {
        ProjectContext {
            name: "test-project".into(),
            tech_stack: vec![],
            root: PathBuf::from("/tmp"),
        }
    }

    #[tokio::test]
    async fn test_select_memories_excludes_superseded_proposal_and_expired() {
        let store = setup().await;
        let agent = SourceAgent {
            id: "test".into(),
            agent_type: "general".into(),
            session_id: None,
        };

        // Superseded: archived knowledge, i.e. the *previous* truth. Writing it
        // into AGENTS.md would instruct agents to follow a rule that has been
        // replaced.
        let old = reviewed(Memory::new(
            MemoryType::Preference,
            "always deploy on friday".into(),
            Priority::Must,
            agent.clone(),
        ));
        let old_id = old.id.clone();
        let replacement = reviewed(Memory::new(
            MemoryType::Preference,
            "always deploy on tuesday".into(),
            Priority::Must,
            agent.clone(),
        ));
        store.save(old).await.unwrap();
        store.save(replacement.clone()).await.unwrap();
        store.supersede(&old_id, &replacement.id).await.unwrap();

        // Expired: past its valid-time bound (§9.6).
        let mut lapsed = reviewed(Memory::new(
            MemoryType::Fact,
            "the freeze window is closed now".into(),
            Priority::Reference,
            agent.clone(),
        ));
        lapsed.expires_at = Some(chrono::Utc::now() - chrono::Duration::hours(1));
        let lapsed_id = lapsed.id.clone();
        store.save(lapsed).await.unwrap();

        let mut environment = reviewed(Memory::new(
            MemoryType::Fact,
            "the local CLI is installed".into(),
            Priority::Must,
            agent.clone(),
        ));
        environment
            .tags
            .push(crate::extractor::ENVIRONMENT_FACT_TAG.into());
        let environment = store.save(environment).await.unwrap();

        // Pending proposal (§9.3.1): a change awaiting review, not current truth.
        let proposal = crate::proposal::propose_text_edit(
            store.as_ref(),
            &replacement.id,
            "tuesday",
            "wednesday",
            crate::proposal::EditField::Content,
            agent,
        )
        .await
        .unwrap();

        let (selected, excluded) = SyncEngine::new(store.clone())
            .select_memories_reporting(&ctx())
            .await
            .unwrap();
        let ids: Vec<&str> = selected.iter().map(|r| r.memory.id.as_str()).collect();

        assert!(
            !ids.contains(&old_id.as_str()),
            "superseded must not be written"
        );
        assert!(
            !ids.contains(&lapsed_id.as_str()),
            "expired must not be written"
        );
        assert!(
            !ids.contains(&proposal.proposal_id.as_str()),
            "a pending proposal must not be written"
        );
        assert!(
            ids.contains(&replacement.id.as_str()),
            "the live replacement must still be written"
        );

        assert!(!ids.contains(&environment.id.as_str()));
        assert_eq!(excluded.environment_scoped, 1);
        assert_eq!(excluded.superseded, 1);
        assert_eq!(excluded.expired, 1);
        assert_eq!(excluded.pending_proposal, 1);
        assert_eq!(
            excluded.total(),
            excluded.superseded
                + excluded.pending_proposal
                + excluded.expired
                + excluded.unreviewed
                + excluded.environment_scoped
        );
    }

    #[tokio::test]
    async fn test_select_memories_excludes_unreviewed_drafts() {
        let store = setup().await;
        // An auto-extracted draft: `Memory::new` defaults to ai_generated=true,
        // human_reviewed=false, which is exactly what §13.8's gate exists to keep
        // out of a model's context.
        let draft = Memory::new(
            MemoryType::Preference,
            "user seems to dislike semicolons".into(),
            Priority::Must,
            SourceAgent {
                id: "extractor".into(),
                agent_type: "general".into(),
                session_id: None,
            },
        );
        let draft_id = draft.id.clone();
        store.save(draft).await.unwrap();

        let (selected, excluded) = SyncEngine::new(store)
            .select_memories_reporting(&ctx())
            .await
            .unwrap();

        assert!(
            !selected.iter().any(|r| r.memory.id == draft_id),
            "an unreviewed draft must not reach AGENTS.md while the review gate is on"
        );
        assert_eq!(excluded.unreviewed, 1);
    }

    #[tokio::test]
    async fn test_generated_agents_md_omits_superseded_and_expired_rules() {
        // End to end through the file generator, because that is the actual leak:
        // the exclusion has to hold in the bytes written to disk, not only in the
        // selection list.
        let store = setup().await;
        let agent = SourceAgent {
            id: "test".into(),
            agent_type: "general".into(),
            session_id: None,
        };
        let mut lapsed = reviewed(Memory::new(
            MemoryType::Preference,
            "the freeze window ended last month".into(),
            Priority::Must,
            agent,
        ));
        lapsed.instruction = Some("Freeze all deploys until further notice".into());
        lapsed.expires_at = Some(chrono::Utc::now() - chrono::Duration::days(1));
        store.save(lapsed).await.unwrap();

        let dir = temp_dir("sync_exclusions");
        std::fs::write(dir.join("Cargo.toml"), "[package]\nname = \"test-proj\"\n").unwrap();

        let report = SyncEngine::new(store).sync(&dir).await.unwrap();
        assert!(
            report.memories_excluded.expired >= 1,
            "{:?}",
            report.memories_excluded
        );

        for name in ["AGENTS.md", "CLAUDE.md"] {
            let path = dir.join(name);
            if !path.exists() {
                continue;
            }
            let body = std::fs::read_to_string(&path).unwrap();
            assert!(
                !body.contains("Freeze all deploys"),
                "{name} must not carry an expired directive, got:\n{body}"
            );
            // Control: a live reviewed MUST from `setup()` must still be there, or
            // the assertion above would pass because sync wrote nothing at all.
            assert!(
                body.contains("Always use Python"),
                "{name} lost a live rule while excluding the expired one:\n{body}"
            );
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn test_sync_exclusions_total_is_the_sum_of_its_parts() {
        let ex = SyncExclusions {
            superseded: 1,
            pending_proposal: 2,
            expired: 3,
            unreviewed: 4,
            environment_scoped: 5,
        };
        assert_eq!(ex.total(), 15);
        assert_eq!(SyncExclusions::default().total(), 0);
    }

    // --- detect_project across stacks ---

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "memvault_detect_{}_{}",
            name,
            uuid::Uuid::new_v4().as_simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn test_detect_project_package_json_takes_name_priority() {
        let dir = temp_dir("pkgjson");
        std::fs::write(
            dir.join("package.json"),
            r#"{"name": "my-web-app", "version": "1.0.0"}"#,
        )
        .unwrap();
        std::fs::write(dir.join("tsconfig.json"), "{}").unwrap();

        let ctx = SyncEngine::detect_project(&dir);
        assert_eq!(ctx.name, "my-web-app", "package.json name should win");
        assert!(ctx.tech_stack.contains(&"javascript".to_string()));
        assert!(ctx.tech_stack.contains(&"typescript".to_string()));

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn test_detect_project_multi_file_stack() {
        let dir = temp_dir("multistack");
        std::fs::write(dir.join("go.mod"), "module x").unwrap();
        std::fs::write(dir.join("pyproject.toml"), "[project]").unwrap();
        std::fs::write(dir.join("Dockerfile"), "FROM scratch").unwrap();
        std::fs::write(dir.join("Gemfile"), "source :rubygems").unwrap();
        std::fs::write(dir.join("pom.xml"), "<project/>").unwrap();

        let ctx = SyncEngine::detect_project(&dir);
        assert!(ctx.tech_stack.contains(&"go".to_string()));
        assert!(ctx.tech_stack.contains(&"python".to_string()));
        assert!(ctx.tech_stack.contains(&"docker".to_string()));
        assert!(ctx.tech_stack.contains(&"ruby".to_string()));
        assert!(ctx.tech_stack.contains(&"java".to_string()));

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn test_detect_project_cargo_toml_name() {
        let dir = temp_dir("cargoname");
        std::fs::write(dir.join("Cargo.toml"), "[package]\nname = \"some-crate\"\n").unwrap();
        let ctx = SyncEngine::detect_project(&dir);
        assert_eq!(ctx.name, "some-crate");
        assert!(ctx.tech_stack.contains(&"rust".to_string()));

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn test_detect_project_empty_dir_uses_folder_name() {
        let dir = temp_dir("bare");
        let ctx = SyncEngine::detect_project(&dir);
        let folder = dir.file_name().unwrap().to_string_lossy().to_string();
        assert_eq!(ctx.name, folder);
        assert!(ctx.tech_stack.is_empty());

        std::fs::remove_dir_all(&dir).ok();
    }

    // --- config accessors ---

    #[test]
    fn test_with_config_and_accessor() {
        let store = Arc::new(crate::storage::sqlite::SqliteStore::in_memory().unwrap());
        let cfg = SyncConfig {
            generate_copilot: false,
            generate_cursorrules: false,
            generate_clinerules: false,
            max_chars_compact: 100,
            max_chars_full: 200,
            ..SyncConfig::default()
        };
        let engine = SyncEngine::new(store).with_config(cfg.clone());
        assert_eq!(engine.config().max_chars_full, 200);
        assert!(!engine.config().generate_copilot);
    }

    // --- format generators ---

    fn mock_result(content: &str, priority: Priority, agent: &SourceAgent) -> SearchResult {
        SearchResult {
            memory: reviewed(Memory::new(
                MemoryType::Fact,
                content.into(),
                priority,
                agent.clone(),
            )),
            score: 0.9,
            hit_sources: Vec::new(),
            as_of_source: None,
        }
    }

    #[test]
    fn test_generate_copilot_md_empty() {
        let store = Arc::new(crate::storage::sqlite::SqliteStore::in_memory().unwrap());
        let engine = SyncEngine::new(store);
        let content = engine.generate_copilot_md(&[]);
        assert!(content.contains("# Copilot Instructions"));
    }

    #[test]
    fn test_generate_cursorrules_must_only() {
        let store = Arc::new(crate::storage::sqlite::SqliteStore::in_memory().unwrap());
        let engine = SyncEngine::new(store);
        let agent = SourceAgent {
            id: "t".into(),
            agent_type: "g".into(),
            session_id: None,
        };
        let results = vec![mock_result("always do X", Priority::Must, &agent)];
        let content = engine.generate_cursorrules(&results);
        assert!(content.contains("- always"));
    }

    #[test]
    fn test_generate_clinerules_formats() {
        let store = Arc::new(crate::storage::sqlite::SqliteStore::in_memory().unwrap());
        let engine = SyncEngine::new(store);
        let agent = SourceAgent {
            id: "t".into(),
            agent_type: "g".into(),
            session_id: None,
        };
        let must = mock_result("do this", Priority::Must, &agent);
        let mut note = mock_result("remember that", Priority::Reference, &agent);
        note.memory.tags = vec!["coding".into()];

        let content = engine.generate_clinerules(&[must, note]);
        assert!(content.contains("ALWAYS: do this"));
        assert!(content.contains("NOTE: remember that"));
    }

    #[test]
    fn test_truncate_to_keeps_short() {
        let store = Arc::new(crate::storage::sqlite::SqliteStore::in_memory().unwrap());
        let engine = SyncEngine::new(store);
        let out = engine.truncate_to("short", 100);
        assert_eq!(out, "short");
    }

    #[test]
    fn test_truncate_to_truncates_long() {
        let store = Arc::new(crate::storage::sqlite::SqliteStore::in_memory().unwrap());
        let engine = SyncEngine::new(store);
        let long = "a".repeat(500);
        let out = engine.truncate_to(&long, 50);
        assert!(out.ends_with("<!-- truncated by MemVault -->"));
        assert!(out.len() < long.len());
    }

    #[tokio::test]
    async fn test_sync_respects_generate_flags() {
        let store = Arc::new(crate::storage::sqlite::SqliteStore::in_memory().unwrap());
        let agent = SourceAgent {
            id: "t".into(),
            agent_type: "g".into(),
            session_id: None,
        };
        store
            .save(reviewed(Memory::new(
                MemoryType::Preference,
                "use Go for services".into(),
                Priority::Must,
                agent,
            )))
            .await
            .unwrap();

        let cfg = SyncConfig {
            generate_claude_md: true,
            generate_agents_md: false,
            generate_copilot: false,
            generate_cursorrules: false,
            generate_clinerules: false,
            ..SyncConfig::default()
        };
        let engine = SyncEngine::new(store).with_config(cfg);

        let dir = temp_dir("flags");
        let report = engine.sync(&dir).await.unwrap();
        assert!(dir.join("CLAUDE.md").exists());
        assert!(!dir.join("AGENTS.md").exists());
        assert!(
            !report
                .files_written
                .iter()
                .any(|p| p.ends_with("AGENTS.md"))
        );
        assert_eq!(report.memories_synced, 1);

        // Coverage accounting: every disabled target is reported as skipped
        // with a reason — written + skipped must cover all known targets.
        let skipped_targets: Vec<&str> = report
            .files_skipped
            .iter()
            .map(|s| s.target.as_str())
            .collect();
        assert_eq!(skipped_targets.len(), 4);
        assert!(skipped_targets.contains(&"AGENTS.md"));
        assert!(skipped_targets.contains(&".cursorrules"));
        assert!(skipped_targets.contains(&".clinerules"));
        assert!(skipped_targets.contains(&".github/copilot-instructions.md"));
        for skip in &report.files_skipped {
            assert!(!skip.reason.is_empty(), "skips must carry a reason");
        }

        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn test_sync_respects_generate_index_flag() {
        let store = Arc::new(crate::storage::sqlite::SqliteStore::in_memory().unwrap());
        let engine = SyncEngine::new(store).with_config(SyncConfig {
            generate_index: false,
            ..SyncConfig::default()
        });
        let dir = temp_dir("no_index");
        let report = engine.sync(&dir).await.unwrap();
        assert!(
            !dir.join("MEMORY-INDEX.md").exists(),
            "MEMORY-INDEX.md must not be written when generate_index=false"
        );
        assert!(
            report
                .files_skipped
                .iter()
                .any(|s| s.target == "MEMORY-INDEX.md"),
            "disabled index must be reported as skipped"
        );
        std::fs::remove_dir_all(&dir).ok();
    }
    /// All targets enabled → nothing skipped.
    #[tokio::test]
    async fn test_sync_full_coverage_no_skips() {
        let store = Arc::new(crate::storage::sqlite::SqliteStore::in_memory().unwrap());
        let engine = SyncEngine::new(store);
        let dir = temp_dir("full_coverage");
        let report = engine.sync(&dir).await.unwrap();
        assert!(report.files_skipped.is_empty());
        assert_eq!(report.files_written.len(), 6);
        assert!(dir.join("MEMORY-INDEX.md").exists());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn test_generate_index_md_one_line_per_memory_no_full_text() {
        let store = Arc::new(crate::storage::sqlite::SqliteStore::in_memory().unwrap());
        let engine = SyncEngine::new(store);
        let agent = SourceAgent {
            id: "t".into(),
            agent_type: "g".into(),
            session_id: None,
        };

        let mut must = mock_result("always use Python, never Java", Priority::Must, &agent);
        must.memory.memory_type = MemoryType::Preference;
        must.memory.instruction = Some("full instruction text that would bloat an index".into());

        let mut refm = mock_result("project uses FastAPI", Priority::Reference, &agent);
        refm.memory.memory_type = MemoryType::Fact;
        refm.memory.tags = vec!["coding".into(), "python".into()];

        let content = engine.generate_index_md(&[must, refm]);

        assert!(content.contains("[PREFERENCE][MUST]"));
        assert!(content.contains("always use Python, never Java"));
        // Index is a catalog, not the full-text generators — instruction
        // text must never leak in, only the content-derived pseudo-title.
        assert!(!content.contains("full instruction text that would bloat an index"));
        assert!(content.contains("[FACT][REFERENCE]"));
        assert!(content.contains("tags: coding,python"));
    }

    #[test]
    fn test_generate_index_md_must_first_ordering_preserved() {
        // select_memories already sorts MUST-first; the generator must not
        // re-sort or reorder — it just renders whatever order it's given.
        let store = Arc::new(crate::storage::sqlite::SqliteStore::in_memory().unwrap());
        let engine = SyncEngine::new(store);
        let agent = SourceAgent {
            id: "t".into(),
            agent_type: "g".into(),
            session_id: None,
        };
        let must = mock_result("must rule", Priority::Must, &agent);
        let refm = mock_result("ref context", Priority::Reference, &agent);

        let content = engine.generate_index_md(&[must, refm]);
        let must_pos = content.find("must rule").unwrap();
        let ref_pos = content.find("ref context").unwrap();
        assert!(must_pos < ref_pos);
    }

    #[test]
    fn test_generate_index_md_truncates_long_content() {
        let store = Arc::new(crate::storage::sqlite::SqliteStore::in_memory().unwrap());
        let engine = SyncEngine::new(store);
        let agent = SourceAgent {
            id: "t".into(),
            agent_type: "g".into(),
            session_id: None,
        };
        let long = mock_result(&"x".repeat(200), Priority::Reference, &agent);
        let content = engine.generate_index_md(&[long]);
        assert!(content.contains("..."));
    }

    // --- inject_channel gating ---

    fn profile_with_channel(id: &str, channel: Option<InjectChannel>) -> AgentProfile {
        AgentProfile {
            id: id.to_string(),
            agent_type: "general".to_string(),
            description: String::new(),
            inject_rules: InjectRules::default(),
            api_key: None,
            inject_channel: channel,
        }
    }

    #[tokio::test]
    async fn test_sync_skips_target_whose_owner_is_pinned_to_another_channel() {
        let store = setup().await;
        let router = Arc::new(crate::router::MemoryRouter::with_registry(
            store.clone(),
            vec![profile_with_channel(
                "claude-code",
                Some(InjectChannel::Mcp),
            )],
        ));
        let engine = SyncEngine::new(store).with_router(router);

        let dir = temp_dir("channel_gated");
        let report = engine.sync(&dir).await.unwrap();

        assert!(
            !dir.join("CLAUDE.md").exists(),
            "CLAUDE.md must not be written when claude-code is pinned to the mcp channel"
        );
        let skip = report
            .files_skipped
            .iter()
            .find(|s| s.target == "CLAUDE.md")
            .expect("CLAUDE.md must be reported as skipped");
        assert!(skip.reason.contains("claude-code"));
        // Targets with no single owning agent (AGENTS.md) stay ungated.
        assert!(dir.join("AGENTS.md").exists());

        std::fs::remove_dir_all(&dir).ok();
    }

    /// A hand-written CLAUDE.md with no MemVault marker must never be
    /// clobbered — it gets a timestamped backup instead and is left
    /// untouched, reported as skipped-with-reason rather than falsely
    /// "written".
    #[tokio::test]
    async fn test_sync_preserves_hand_written_file_without_marker_and_backs_it_up() {
        let store = setup().await;
        let engine = SyncEngine::new(store);
        let dir = temp_dir("hand_written_claude_md");

        let hand_written = "# My Own Notes\n\nDo not touch this file, I wrote it myself.\n";
        std::fs::write(dir.join("CLAUDE.md"), hand_written).unwrap();

        let report = engine.sync(&dir).await.unwrap();

        let on_disk = std::fs::read_to_string(dir.join("CLAUDE.md")).unwrap();
        assert_eq!(
            on_disk, hand_written,
            "a hand-written CLAUDE.md must never be overwritten"
        );
        assert!(
            !report
                .files_written
                .iter()
                .any(|p| p.ends_with("CLAUDE.md")),
            "a preserved file must not be reported as written"
        );
        let skip = report
            .files_skipped
            .iter()
            .find(|s| s.target == "CLAUDE.md")
            .expect("preserved CLAUDE.md must be reported as skipped with a reason");
        assert!(skip.reason.contains("marker"));

        let backup_dir = dir.join(".memvault-backups");
        let backups: Vec<_> = std::fs::read_dir(&backup_dir)
            .expect("a backup directory must be created")
            .filter_map(|e| e.ok())
            .collect();
        assert_eq!(
            backups.len(),
            1,
            "exactly one backup of the hand-written file must exist"
        );
        let backup_content = std::fs::read_to_string(backups[0].path()).unwrap();
        assert_eq!(backup_content, hand_written);

        std::fs::remove_dir_all(&dir).ok();
    }

    /// A hand-written file that merely *quotes* a MemVault marker deep in
    /// its body (release notes about MemVault, for instance) is still
    /// hand-written: the marker check only inspects the opening lines, so
    /// this file must be preserved, not treated as generated output.
    #[tokio::test]
    async fn test_sync_preserves_file_that_quotes_marker_deeper_in_body() {
        let store = setup().await;
        let engine = SyncEngine::new(store);
        let dir = temp_dir("quoted_marker_body");

        let hand_written = concat!(
            "# My Project README\n",
            "\n",
            "Some intro text.\n",
            "\n",
            "## Tooling\n",
            "\n",
            "We evaluated MemVault; its sync writes a `# Memory Context` header.\n",
        );
        std::fs::write(dir.join("CLAUDE.md"), hand_written).unwrap();

        engine.sync(&dir).await.unwrap();

        let on_disk = std::fs::read_to_string(dir.join("CLAUDE.md")).unwrap();
        assert_eq!(
            on_disk, hand_written,
            "quoting a marker in the body must not mark a file as generated"
        );

        std::fs::remove_dir_all(&dir).ok();
    }

    /// E2E 发现:手册在**前几行内以句中引用**方式提到标记(“its sync
    /// writes a `# Memory Context` header”)仍是手写文件 —— 标记必须
    /// **行首**出现才算生成产物;同时全部六个生成模板的开头必须被识别。
    #[test]
    fn test_looks_generated_requires_marker_at_line_start() {
        // Hand-written, marker quoted mid-line within the first 3 lines.
        let handbook = concat!(
            "# Team Handbook\n",
            "\n",
            "## Tooling notes\n",
            "\n",
            "Its sync writes a `# Memory Context` header at the top,\n",
            "and an \"Auto-generated by MemVault\" comment.\n",
        );
        assert!(
            !SyncEngine::looks_generated(handbook),
            "mid-line quotes of markers must not mark a file as generated"
        );

        // Positive controls — the opening line(s) of every generator template.
        assert!(SyncEngine::looks_generated(
            "# Memory Context (Auto-generated by MemVault)\n\n- rule\n"
        ));
        assert!(SyncEngine::looks_generated(concat!(
            "# Project Instructions\n",
            "\n",
            "<!-- Auto-generated by MemVault. Run `memvault-cli sync` to update. -->\n",
        )));
        assert!(SyncEngine::looks_generated(concat!(
            "# Copilot Instructions\n",
            "\n",
            "<!-- Auto-generated by MemVault. Run `memvault-cli sync` to update. -->\n",
        )));
        assert!(SyncEngine::looks_generated(
            "# Auto-generated by MemVault. Run `memvault-cli sync` to update.\n\n- x\n"
        ));
        assert!(SyncEngine::looks_generated(
            "# Memory Index (Auto-generated by MemVault)\n\n- fact | REF | x\n"
        ));
    }

    /// Repeated syncs against a persisting hand-written file must not grow
    /// `.memvault-backups/` without bound — only the newest
    /// [`BACKUPS_TO_KEEP`] backups per file survive.
    #[tokio::test]
    async fn test_sync_prunes_old_backups_beyond_keep_limit() {
        let store = setup().await;
        let engine = SyncEngine::new(store);
        let dir = temp_dir("backup_pruning");

        std::fs::write(dir.join("CLAUDE.md"), "# hand written\n").unwrap();
        for _ in 0..(BACKUPS_TO_KEEP + 3) {
            engine.sync(&dir).await.unwrap();
        }

        let backups: Vec<_> = std::fs::read_dir(dir.join(".memvault-backups"))
            .expect("a backup directory must exist")
            .filter_map(|e| e.ok())
            .collect();
        assert_eq!(
            backups.len(),
            BACKUPS_TO_KEEP,
            "old backups must be pruned down to the keep limit"
        );

        std::fs::remove_dir_all(&dir).ok();
    }

    /// `prune_backups` is best-effort: a missing backup directory (nothing
    /// was ever backed up) must be a silent no-op, never a panic.
    #[test]
    fn test_prune_backups_missing_dir_is_noop() {
        SyncEngine::prune_backups(
            Path::new("/definitely/not/a/memvault/backup/dir"),
            "CLAUDE.md",
        );
    }

    /// Pruning must only touch timestamped `.bak` files of the one file it
    /// was called for — other files' backups and same-prefix non-backup
    /// files stay put.
    #[test]
    fn test_prune_backups_only_touches_matching_target() {
        let dir = temp_dir("prune_selective");
        for i in 0..BACKUPS_TO_KEEP + 2 {
            std::fs::write(
                dir.join(format!("CLAUDE.md.20260101T00000{i}.000000000Z.bak")),
                "x",
            )
            .unwrap();
        }
        std::fs::write(dir.join("AGENTS.md.20260101T000000.000000000Z.bak"), "y").unwrap();
        std::fs::write(dir.join("CLAUDE.md.notes.txt"), "z").unwrap();

        SyncEngine::prune_backups(&dir, "CLAUDE.md");

        let remaining: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(
            remaining
                .iter()
                .filter(|n| n.starts_with("CLAUDE.md.") && n.ends_with(".bak"))
                .count(),
            BACKUPS_TO_KEEP,
            "only the newest CLAUDE.md backups survive"
        );
        assert!(
            remaining.iter().any(|n| n.starts_with("AGENTS.md.")),
            "another file's backup must not be pruned"
        );
        assert!(
            remaining.iter().any(|n| n == "CLAUDE.md.notes.txt"),
            "a same-prefix non-.bak file must not be pruned"
        );

        std::fs::remove_dir_all(&dir).ok();
    }

    /// Every generated target — not just CLAUDE.md/AGENTS.md — must carry a
    /// MemVault marker so a second `sync()` run recognizes its own prior
    /// output and updates it, instead of mistaking it for a hand-written
    /// file and refusing to touch it forever after the first run.
    #[tokio::test]
    async fn test_sync_second_run_updates_its_own_previously_generated_files() {
        let store = Arc::new(crate::storage::sqlite::SqliteStore::in_memory().unwrap());
        let agent = SourceAgent {
            id: "t".into(),
            agent_type: "g".into(),
            session_id: None,
        };
        let engine = SyncEngine::new(store.clone());
        let dir = temp_dir("resync_own_output");

        engine.sync(&dir).await.unwrap();
        let before =
            [".cursorrules", ".clinerules"].map(|f| std::fs::read_to_string(dir.join(f)).unwrap());
        let before_copilot =
            std::fs::read_to_string(dir.join(".github/copilot-instructions.md")).unwrap();

        store
            .save(reviewed(Memory::new(
                MemoryType::Preference,
                "newly added MUST rule".into(),
                Priority::Must,
                agent,
            )))
            .await
            .unwrap();

        let report = engine.sync(&dir).await.unwrap();
        assert!(
            report.files_skipped.is_empty(),
            "MemVault's own previously generated files must not be treated as hand-written: {:?}",
            report.files_skipped
        );

        let after_cursor = std::fs::read_to_string(dir.join(".cursorrules")).unwrap();
        let after_cline = std::fs::read_to_string(dir.join(".clinerules")).unwrap();
        let after_copilot =
            std::fs::read_to_string(dir.join(".github/copilot-instructions.md")).unwrap();
        assert_ne!(
            before[0], after_cursor,
            ".cursorrules must pick up the new MUST rule"
        );
        assert_ne!(
            before[1], after_cline,
            ".clinerules must pick up the new MUST rule"
        );
        assert_ne!(
            before_copilot, after_copilot,
            "copilot-instructions.md must pick up the new MUST rule"
        );
        assert!(after_cursor.contains("newly added MUST rule"));
        assert!(after_cline.contains("newly added MUST rule"));
        assert!(after_copilot.contains("newly added MUST rule"));

        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn test_sync_without_router_is_unrestricted() {
        // Regression guard: not wiring a router must preserve the
        // pre-existing unconditional-write behavior.
        let store = setup().await;
        let engine = SyncEngine::new(store);
        let dir = temp_dir("channel_no_router");
        let report = engine.sync(&dir).await.unwrap();
        assert!(dir.join("CLAUDE.md").exists());
        assert!(report.files_skipped.is_empty());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn test_sync_writes_memory_index_file() {
        let store = setup().await;
        let engine = SyncEngine::new(store);

        let dir = temp_dir("index_write");
        let report = engine.sync(&dir).await.unwrap();

        assert!(dir.join("MEMORY-INDEX.md").exists());
        assert!(
            report
                .files_written
                .iter()
                .any(|p| p.ends_with("MEMORY-INDEX.md"))
        );
        let content = std::fs::read_to_string(dir.join("MEMORY-INDEX.md")).unwrap();
        assert!(content.contains("Memory Index"));
        assert!(!content.contains("Always use Python, never Java")); // that's the instruction, not content
        std::fs::remove_dir_all(&dir).ok();
    }
}
