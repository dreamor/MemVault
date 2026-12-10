use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use chrono::Utc;
use serde::Serialize;

use super::assets::{EmbeddedAsset, EmbeddedFile, EmbeddedTree};
use super::json_merge;
use super::plan::{InstallPlan, InstallStep};

#[derive(Debug, Clone, Serialize)]
pub struct ManualStepReport {
    pub title: String,
    pub instructions: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct InstallReport {
    pub agent_id: String,
    pub agent_name: String,
    pub applied: Vec<String>,
    pub skipped: Vec<String>,
    pub failed: Vec<String>,
    pub manual: Vec<ManualStepReport>,
}

impl InstallReport {
    fn new(plan: &InstallPlan) -> Self {
        Self {
            agent_id: plan.agent_id.to_string(),
            agent_name: plan.agent_name.to_string(),
            applied: Vec::new(),
            skipped: Vec::new(),
            failed: Vec::new(),
            manual: Vec::new(),
        }
    }
}

/// Execute a plan. `dry_run` records every action without touching the disk or
/// spawning a process.
pub fn apply_plan(plan: &InstallPlan, dry_run: bool, force: bool) -> Result<InstallReport> {
    let mut report = InstallReport::new(plan);
    for step in &plan.steps {
        match step {
            InstallStep::CopyFile {
                label,
                asset,
                destination,
            } => apply_copy(*asset, destination, label, dry_run, force, &mut report),
            InstallStep::CopyTree {
                label,
                tree,
                destination_root,
            } => apply_tree(*tree, destination_root, label, dry_run, force, &mut report),
            InstallStep::MergeJson {
                label,
                path,
                patch,
                array_mode,
            } => apply_merge(path, patch, *array_mode, label, dry_run, force, &mut report),
            InstallStep::MergeHooks { label, path, patch } => {
                apply_merge_hooks(path, patch, label, dry_run, force, &mut report)
            }
            InstallStep::RunCommand {
                label,
                program,
                args,
            } => apply_command(program, args, label, dry_run, &mut report),
            InstallStep::Manual {
                title,
                instructions,
            } => {
                report.manual.push(ManualStepReport {
                    title: title.clone(),
                    instructions: instructions.clone(),
                });
            }
        }
    }
    Ok(report)
}

fn apply_copy(
    asset: EmbeddedAsset,
    destination: &Path,
    label: &str,
    dry_run: bool,
    force: bool,
    report: &mut InstallReport,
) {
    let bytes = asset.bytes();
    if !force
        && let Ok(existing) = std::fs::read(destination)
        && existing == bytes
    {
        report.skipped.push(format!("{label}（已是最新）"));
        return;
    }
    if dry_run {
        report
            .applied
            .push(format!("将复制 {label} -> {}", destination.display()));
        return;
    }
    if let Err(err) = write_asset(destination, bytes, false) {
        report.failed.push(format!("{label}: {err:#}"));
    } else {
        report
            .applied
            .push(format!("{label} -> {}", destination.display()));
    }
}

fn apply_tree(
    tree: EmbeddedTree,
    destination_root: &Path,
    label: &str,
    dry_run: bool,
    force: bool,
    report: &mut InstallReport,
) {
    let mut changed = 0usize;
    let mut unchanged = 0usize;
    let mut failed = 0usize;

    for file in tree.files() {
        let destination = destination_root.join(file.path);
        if !force
            && let Ok(existing) = std::fs::read(&destination)
            && existing == file.bytes
        {
            unchanged += 1;
            ensure_executable(&destination, file).ok();
            continue;
        }
        if dry_run {
            changed += 1;
            continue;
        }
        match write_asset(&destination, file.bytes, file.executable) {
            Ok(()) => changed += 1,
            Err(err) => {
                failed += 1;
                report
                    .failed
                    .push(format!("{label} / {}: {err:#}", file.path));
            }
        }
    }

    if failed == 0 {
        if dry_run {
            report.applied.push(format!(
                "将复制 {label} -> {}（{} 个文件）",
                destination_root.display(),
                changed
            ));
        } else if changed > 0 {
            report.applied.push(format!(
                "{label} -> {}（更新 {}，未变 {}）",
                destination_root.display(),
                changed,
                unchanged
            ));
        } else {
            report
                .skipped
                .push(format!("{label}（{} 个文件已是最新）", unchanged));
        }
    }
}

fn write_asset(destination: &Path, bytes: &[u8], executable: bool) -> Result<()> {
    if let Some(parent) = destination.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("cannot create {}", parent.display()))?;
    }
    if destination.exists() {
        backup_file(destination)?;
    }
    std::fs::write(destination, bytes)
        .with_context(|| format!("cannot write {}", destination.display()))?;
    if executable {
        set_executable(destination)
            .with_context(|| format!("cannot mark {} executable", destination.display()))?;
    }
    Ok(())
}

fn ensure_executable(path: &Path, file: &EmbeddedFile) -> Result<()> {
    if file.executable {
        set_executable(path)?;
    }
    Ok(())
}

#[cfg(unix)]
fn set_executable(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let mut permissions = std::fs::metadata(path)?.permissions();
    permissions.set_mode(permissions.mode() | 0o111);
    std::fs::set_permissions(path, permissions)?;
    Ok(())
}

#[cfg(not(unix))]
fn set_executable(_path: &Path) -> Result<()> {
    Ok(())
}

fn apply_merge(
    path: &Path,
    patch: &serde_json::Value,
    array_mode: super::plan::ArrayMode,
    label: &str,
    dry_run: bool,
    force: bool,
    report: &mut InstallReport,
) {
    let mut target = match json_merge::read_or_empty(path) {
        Ok(value) => value,
        Err(err) => {
            report.failed.push(format!("{label}: {err:#}"));
            return;
        }
    };
    if let Err(err) = json_merge::ensure_object(&target, path) {
        report.failed.push(format!("{label}: {err:#}"));
        return;
    }
    let changed = json_merge::merge(&mut target, patch, array_mode);
    if !changed && !force {
        report.skipped.push(format!("{label}（配置已存在）"));
        return;
    }
    if dry_run {
        report
            .applied
            .push(format!("将合并 {label} -> {}", path.display()));
        return;
    }
    match json_merge::write_with_backup(path, &target) {
        Ok(backup) => {
            let detail = match backup {
                Some(backup) => {
                    format!("{label} -> {}（备份 {}）", path.display(), backup.display())
                }
                None => format!("{label} -> {}", path.display()),
            };
            report.applied.push(detail);
        }
        Err(err) => report.failed.push(format!("{label}: {err:#}")),
    }
}

fn apply_merge_hooks(
    path: &Path,
    patch: &serde_json::Value,
    label: &str,
    dry_run: bool,
    force: bool,
    report: &mut InstallReport,
) {
    let mut target = match json_merge::read_or_empty(path) {
        Ok(value) => value,
        Err(err) => {
            report.failed.push(format!("{label}: {err:#}"));
            return;
        }
    };
    if let Err(err) = json_merge::ensure_object(&target, path) {
        report.failed.push(format!("{label}: {err:#}"));
        return;
    }

    let changed = match merge_owned_hook_groups(&mut target, patch) {
        Ok(changed) => changed,
        Err(err) => {
            report.failed.push(format!("{label}: {err:#}"));
            return;
        }
    };
    if !changed && !force {
        report.skipped.push(format!("{label}（Hook 已存在）"));
        return;
    }
    if dry_run {
        report
            .applied
            .push(format!("将合并 {label} -> {}", path.display()));
        return;
    }
    match json_merge::write_with_backup(path, &target) {
        Ok(backup) => {
            let detail = match backup {
                Some(backup) => {
                    format!("{label} -> {}（备份 {}）", path.display(), backup.display())
                }
                None => format!("{label} -> {}", path.display()),
            };
            report.applied.push(detail);
        }
        Err(err) => report.failed.push(format!("{label}: {err:#}")),
    }
}

/// Merge lifecycle-hook groups while replacing this installer's own groups.
///
/// Hosts such as QwenWork and Qoder use `_memvault: true` on every hook they
/// own. Repeating the install must replace those groups (for example when a
/// script path or timeout changed) without touching hook groups owned by the
/// user or another plugin.
fn merge_owned_hook_groups(
    target: &mut serde_json::Value,
    patch: &serde_json::Value,
) -> Result<bool> {
    let patch_hooks = patch
        .get("hooks")
        .and_then(serde_json::Value::as_object)
        .context("hook patch has no `hooks` object")?;
    let target_object = target
        .as_object_mut()
        .context("target config is not a JSON object")?;
    let hooks = target_object
        .entry("hooks")
        .or_insert_with(|| serde_json::Value::Object(Default::default()));
    let hooks_object = hooks
        .as_object_mut()
        .context("target config `hooks` is not a JSON object")?;

    let mut changed = false;
    for (event, groups) in patch_hooks {
        let groups = groups
            .as_array()
            .with_context(|| format!("hook patch for `{event}` is not an array"))?;
        let existing = hooks_object
            .entry(event.clone())
            .or_insert_with(|| serde_json::Value::Array(Vec::new()));
        let existing = existing
            .as_array_mut()
            .with_context(|| format!("target config hooks.{event} is not an array"))?;

        let mut desired: Vec<serde_json::Value> = existing
            .iter()
            .filter(|group| !is_owned_hook_group(group))
            .cloned()
            .collect();
        for group in groups {
            if !desired.contains(group) {
                desired.push(group.clone());
            }
        }
        if *existing != desired {
            *existing = desired;
            changed = true;
        }
    }
    Ok(changed)
}

fn is_owned_hook_group(group: &serde_json::Value) -> bool {
    group
        .get("hooks")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|hooks| {
            !hooks.is_empty()
                && hooks.iter().all(|hook| {
                    hook.get("_memvault").and_then(serde_json::Value::as_bool) == Some(true)
                })
        })
}

fn apply_command(
    program: &str,
    args: &[String],
    label: &str,
    dry_run: bool,
    report: &mut InstallReport,
) {
    let command = format!("{program} {}", args.join(" "));
    if dry_run {
        report.applied.push(format!("将执行 {label}: {command}"));
        return;
    }
    match std::process::Command::new(program).args(args).output() {
        Ok(output) if output.status.success() => {
            report.applied.push(format!("{label}: {command}"));
        }
        Ok(output) => {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let detail = stderr.trim();
            report.failed.push(if detail.is_empty() {
                format!("{label}: `{command}` exited with {}", output.status)
            } else {
                format!("{label}: `{command}` failed: {detail}")
            });
        }
        Err(err) => report
            .failed
            .push(format!("{label}: cannot run `{command}`: {err}")),
    }
}

/// Copy an existing user file aside before the installer modifies it.
pub fn backup_file(path: &Path) -> Result<PathBuf> {
    let file_name = path
        .file_name()
        .and_then(|value| value.to_str())
        .context("config path has no file name")?;
    let backup = path.with_file_name(format!(
        "{file_name}.memvault.bak.{}",
        Utc::now().timestamp_millis()
    ));
    std::fs::copy(path, &backup)
        .with_context(|| format!("cannot back up {} to {}", path.display(), backup.display()))?;
    Ok(backup)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::agents::plan::ArrayMode;

    #[test]
    fn dry_run_does_not_write_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        let dest = dir.path().join("plugin.mjs");
        let plan = InstallPlan::new(
            "opencode",
            "OpenCode",
            vec![InstallStep::CopyFile {
                label: "plugin".into(),
                asset: EmbeddedAsset::OpenCodePlugin,
                destination: dest.clone(),
            }],
        );
        let report = apply_plan(&plan, true, false).expect("dry run");
        assert!(!dest.exists());
        assert_eq!(report.applied.len(), 1);
    }

    #[test]
    fn merge_is_idempotent_and_preserves_other_servers() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("mcp.json");
        std::fs::write(
            &path,
            serde_json::to_string_pretty(&json!({
                "mcpServers": { "other": { "command": "other" } }
            }))
            .expect("serialize"),
        )
        .expect("write");
        let plan = InstallPlan::new(
            "cursor",
            "Cursor",
            vec![InstallStep::MergeJson {
                label: "mcp".into(),
                path: path.clone(),
                patch: json!({
                    "mcpServers": {
                        "memvault": { "command": "memvault-mcp" }
                    }
                }),
                array_mode: ArrayMode::Replace,
            }],
        );
        let first = apply_plan(&plan, false, false).expect("apply");
        assert_eq!(first.applied.len(), 1);
        let second = apply_plan(&plan, false, false).expect("apply again");
        assert_eq!(second.skipped.len(), 1);
        let value: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).expect("read")).expect("json");
        assert_eq!(value["mcpServers"]["other"]["command"], "other");
        assert_eq!(value["mcpServers"]["memvault"]["command"], "memvault-mcp");
    }

    #[test]
    fn copy_writes_asset_and_second_run_skips() {
        let dir = tempfile::tempdir().expect("tempdir");
        let dest = dir.path().join("nested").join("plugin.mjs");
        let plan = InstallPlan::new(
            "opencode",
            "OpenCode",
            vec![InstallStep::CopyFile {
                label: "plugin".into(),
                asset: EmbeddedAsset::OpenCodePlugin,
                destination: dest.clone(),
            }],
        );
        let first = apply_plan(&plan, false, false).expect("first apply");
        assert_eq!(first.applied.len(), 1);
        assert!(dest.is_file());
        let second = apply_plan(&plan, false, false).expect("second apply");
        assert_eq!(second.skipped.len(), 1);
        let forced = apply_plan(&plan, false, true).expect("forced apply");
        assert_eq!(forced.applied.len(), 1);
    }

    #[test]
    fn malformed_config_is_reported_not_overwritten() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("mcp.json");
        std::fs::write(&path, "{not json").expect("write");
        let plan = InstallPlan::new(
            "cursor",
            "Cursor",
            vec![InstallStep::MergeJson {
                label: "mcp".into(),
                path: path.clone(),
                patch: json!({ "mcpServers": {} }),
                array_mode: ArrayMode::Replace,
            }],
        );
        let report = apply_plan(&plan, false, false).expect("report");
        assert_eq!(report.failed.len(), 1);
        assert_eq!(std::fs::read_to_string(path).expect("read"), "{not json");
    }

    #[test]
    fn copy_tree_is_idempotent_and_preserves_executable_bits() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join("hooks");
        let plan = InstallPlan::new(
            "qoder",
            "Qoder",
            vec![InstallStep::CopyTree {
                label: "hooks".into(),
                tree: EmbeddedTree::SharedHooks,
                destination_root: root.clone(),
            }],
        );
        let first = apply_plan(&plan, false, false).expect("first apply");
        assert_eq!(first.applied.len(), 1);
        assert!(root.join("session-start.sh").is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(root.join("session-start.sh"))
                .expect("metadata")
                .permissions()
                .mode();
            assert_ne!(mode & 0o111, 0, "hook script should be executable");
        }
        let second = apply_plan(&plan, false, false).expect("second apply");
        assert_eq!(second.skipped.len(), 1);
    }

    #[test]
    fn merge_hooks_replaces_owned_groups_and_keeps_user_groups() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("settings.json");
        std::fs::write(
            &path,
            serde_json::to_string_pretty(&json!({
                "hooks": {
                    "SessionStart": [
                        { "hooks": [{ "type": "command", "command": "user-hook" }] },
                        { "hooks": [{ "type": "command", "command": "old-memvault", "_memvault": true }] }
                    ]
                }
            }))
            .expect("serialize"),
        )
        .expect("write");
        let patch = json!({
            "hooks": {
                "SessionStart": [{
                    "hooks": [{ "type": "command", "command": "new-memvault", "_memvault": true }]
                }]
            }
        });
        let plan = InstallPlan::new(
            "qoder",
            "Qoder",
            vec![InstallStep::MergeHooks {
                label: "hooks".into(),
                path: path.clone(),
                patch,
            }],
        );
        let report = apply_plan(&plan, false, false).expect("apply");
        assert_eq!(report.applied.len(), 1);
        let value: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).expect("read")).expect("json");
        let groups = value["hooks"]["SessionStart"].as_array().expect("groups");
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0]["hooks"][0]["command"], "user-hook");
        assert_eq!(groups[1]["hooks"][0]["command"], "new-memvault");

        let second = apply_plan(&plan, false, false).expect("second apply");
        assert_eq!(second.skipped.len(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn failing_command_is_reported() {
        let plan = InstallPlan::new(
            "test",
            "Test",
            vec![InstallStep::RunCommand {
                label: "fail".into(),
                program: "/bin/false".into(),
                args: vec![],
            }],
        );
        let report = apply_plan(&plan, false, false).expect("report");
        assert_eq!(report.failed.len(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn successful_command_is_recorded_and_dry_run_never_spawns() {
        let dir = tempfile::tempdir().expect("tempdir");
        let marker = dir.path().join("spawned");
        let plan = InstallPlan::new(
            "test",
            "Test",
            vec![InstallStep::RunCommand {
                label: "mark".into(),
                program: "/bin/sh".into(),
                args: vec!["-c".into(), format!("touch {}", marker.display())],
            }],
        );

        let dry = apply_plan(&plan, true, false).expect("dry run");
        assert_eq!(dry.applied.len(), 1);
        assert!(!marker.exists(), "a dry run must not spawn the command");

        let applied = apply_plan(&plan, false, false).expect("apply");
        assert!(applied.failed.is_empty());
        assert_eq!(applied.applied.len(), 1);
        assert!(marker.is_file(), "a real run must execute the command");
    }
}
