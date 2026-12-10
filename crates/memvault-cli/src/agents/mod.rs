//! Interactive installer for MemVault's agent integrations.
//!
//! The command is deliberately dispatched before the memory store is opened:
//! registering an agent must work even when the database is broken or locked.
//! It only inspects the host, writes configuration, copies embedded assets and
//! invokes host CLIs whose names are fixed in the registry.

mod adapter;
mod apply;
mod assets;
mod detect;
mod extra;
mod json_merge;
mod plan;
mod registry;
mod state;

use std::io::IsTerminal;

use anyhow::{Context, Result, bail};
use clap::Subcommand;
use dialoguer::{Confirm, MultiSelect};
use serde_json::json;

use adapter::{Adapter, InstallContext};
use apply::InstallReport;
use plan::InstallPlan;

/// `memvault-cli agents …` subcommands.
#[derive(Subcommand, Debug)]
pub enum AgentsCommand {
    /// List supported agents, their automation level and detection state
    List {
        #[arg(long)]
        json: bool,
    },
    /// Interactively select agents and install their MemVault integration
    Install {
        /// Show what would happen without writing files or running commands
        #[arg(long)]
        dry_run: bool,
        /// Rewrite files even when they are already up to date
        #[arg(long)]
        force: bool,
        /// Skip the final confirmation prompt
        #[arg(long)]
        yes: bool,
        /// Print the machine-readable install report instead of a summary
        #[arg(long)]
        json: bool,
    },
    /// Check one agent integration
    Verify { agent: String },
}

/// Dispatch `memvault-cli agents …` without opening the memory store.
pub fn dispatch(command: &AgentsCommand) -> Result<()> {
    match command {
        AgentsCommand::List { json } => list(*json),
        AgentsCommand::Install {
            dry_run,
            force,
            yes,
            json,
        } => install(*dry_run, *force, *yes, *json),
        AgentsCommand::Verify { agent } => verify(agent),
    }
}

fn context(force: bool) -> Result<InstallContext> {
    Ok(InstallContext {
        home: detect::home_dir()?,
        cwd: std::env::current_dir().context("cannot determine the current directory")?,
        force,
    })
}

fn list(json_output: bool) -> Result<()> {
    let ctx = context(false)?;
    let adapters = registry::all();

    if json_output {
        let rows: Vec<_> = adapters
            .iter()
            .map(|adapter| {
                json!({
                    "id": adapter.id(),
                    "name": adapter.name(),
                    "description": adapter.description(),
                    "automation": adapter.automation().label(),
                    "detected": adapter.detect(&ctx),
                    "installed": state::is_installed(&ctx.home, adapter.id()),
                })
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&rows)?);
        return Ok(());
    }

    println!(
        "{:<16} {:<18} {:<9} {:<9} NOTES",
        "ID", "AGENT", "AUTOMATION", "DETECTED"
    );
    for adapter in &adapters {
        let detected = if adapter.detect(&ctx) { "yes" } else { "no" };
        let installed = if state::is_installed(&ctx.home, adapter.id()) {
            " [installed]"
        } else {
            ""
        };
        println!(
            "{:<16} {:<18} {:<9} {:<9} {}{}",
            adapter.id(),
            adapter.name(),
            adapter.automation().label(),
            detected,
            adapter.description(),
            installed
        );
    }
    println!();
    println!("Run `memvault-cli agents install` to select agents interactively.");
    Ok(())
}

fn install(dry_run: bool, force: bool, yes: bool, json_output: bool) -> Result<()> {
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        bail!(
            "`agents install` needs an interactive terminal. Run it from a terminal, \
             or use `memvault-cli agents list` to inspect supported agents."
        );
    }

    let ctx = context(force)?;
    let adapters = registry::all();
    let (items, defaults) = build_picker(&adapters, &ctx);

    let selections = MultiSelect::new()
        .with_prompt("选择要接入的 Agent（↑/↓ 移动，空格选择，回车确认）")
        .items(&items)
        .defaults(&defaults)
        .interact()
        .context("agent selection was interrupted")?;

    if selections.is_empty() {
        println!("未选择任何 Agent，未做任何修改。");
        return Ok(());
    }

    let already_installed = selections
        .iter()
        .filter(|index| state::is_installed(&ctx.home, adapters[**index].id()))
        .count();
    if already_installed > 0 && !ctx.force {
        println!(
            "note: {already_installed} 个 Agent 已有安装记录；重复执行是幂等的，使用 --force 可强制刷新。"
        );
    }

    let (plans, plan_errors) = build_plans(&adapters, &ctx, &selections);

    for error in &plan_errors {
        eprintln!("warning: {error}");
    }
    if plans.is_empty() {
        bail!("no install plan could be prepared");
    }

    if !json_output {
        println!("\n安装计划：");
        for plan in &plans {
            print!("{}", plan.render());
        }
    }

    if !dry_run && !yes {
        let confirmed = Confirm::new()
            .with_prompt("继续执行以上操作？")
            .default(false)
            .interact()
            .context("confirmation prompt was interrupted")?;
        if !confirmed {
            println!("已取消，未做任何修改。");
            return Ok(());
        }
    }

    let reports = apply_plans(&ctx, &plans, dry_run)?;

    if json_output {
        println!("{}", serde_json::to_string_pretty(&reports)?);
    } else {
        print_reports(&reports, dry_run);
    }

    let failed = reports
        .iter()
        .filter(|report| !report.failed.is_empty())
        .count();
    if failed > 0 {
        bail!("{failed} agent integration(s) failed; see the report above");
    }
    Ok(())
}

fn build_picker(adapters: &[Adapter], ctx: &InstallContext) -> (Vec<String>, Vec<bool>) {
    let items = adapters
        .iter()
        .map(|adapter| {
            let installed = if state::is_installed(&ctx.home, adapter.id()) {
                " [installed]"
            } else {
                ""
            };
            format!(
                "{:<16} {:<9} {}{}",
                adapter.id(),
                adapter.automation().label(),
                adapter.description(),
                installed
            )
        })
        .collect();
    let defaults = adapters
        .iter()
        .map(|adapter| adapter.detect(ctx) || state::is_installed(&ctx.home, adapter.id()))
        .collect();
    (items, defaults)
}

fn build_plans(
    adapters: &[Adapter],
    ctx: &InstallContext,
    selections: &[usize],
) -> (Vec<InstallPlan>, Vec<String>) {
    let mut plans = Vec::new();
    let mut errors = Vec::new();
    for index in selections {
        let Some(adapter) = adapters.get(*index) else {
            errors.push(format!("unknown selection index {index}"));
            continue;
        };
        match adapter.plan(ctx) {
            Ok(plan) => plans.push(plan),
            Err(err) => errors.push(format!("{}: {err:#}", adapter.name())),
        }
    }
    (plans, errors)
}

fn apply_plans(
    ctx: &InstallContext,
    plans: &[InstallPlan],
    dry_run: bool,
) -> Result<Vec<InstallReport>> {
    let mut reports = Vec::with_capacity(plans.len());
    for plan in plans {
        let report = apply::apply_plan(plan, dry_run, ctx.force)?;
        if !dry_run
            && report.failed.is_empty()
            && !report.applied.is_empty()
            && let Err(err) = state::record(&ctx.home, &report.agent_id, &report.applied)
        {
            eprintln!("warning: could not record install state: {err:#}");
        }
        reports.push(report);
    }
    Ok(reports)
}

fn print_reports(reports: &[apply::InstallReport], dry_run: bool) {
    for report in reports {
        println!("\n{}", report.agent_name);
        if dry_run {
            println!("  dry-run（未写文件、未执行命令）:");
        }
        for item in &report.applied {
            println!("  ✓ {item}");
        }
        for item in &report.skipped {
            println!("  = {item}");
        }
        for item in &report.failed {
            println!("  ✗ {item}");
        }
        if !report.manual.is_empty() {
            println!("  需要你手动完成:");
            for step in &report.manual {
                println!("    → {}: {}", step.title, step.instructions);
            }
        }
    }
    println!("\n提示：Hook 信任、连接器开关等 GUI 步骤不会被自动完成。");
}

fn verify(agent: &str) -> Result<()> {
    let ctx = context(false)?;
    let adapters = registry::all();
    let adapter = adapters
        .iter()
        .find(|adapter| {
            adapter.id().eq_ignore_ascii_case(agent) || adapter.name().eq_ignore_ascii_case(agent)
        })
        .with_context(|| format!("unknown agent `{agent}`; run `memvault-cli agents list`"))?;

    let result = adapter.verify(&ctx);
    println!("{}: {} — {}", adapter.name(), result.status, result.detail);
    Ok(())
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::*;
    use crate::Cli;
    use crate::agents::assets::EmbeddedAsset;
    use crate::agents::plan::InstallStep;

    #[test]
    fn agents_install_takes_no_positional_agent_list() {
        let parsed = Cli::try_parse_from(["memvault", "agents", "install"]);
        assert!(
            parsed.is_ok(),
            "interactive install must parse without agent args"
        );

        let rejected = Cli::try_parse_from(["memvault", "agents", "install", "codex,gemini"]);
        assert!(
            rejected.is_err(),
            "comma-separated agent arguments are intentionally not supported"
        );
    }

    #[test]
    fn list_and_verify_dispatch_without_the_store() {
        dispatch(&AgentsCommand::List { json: true }).expect("json list");
        dispatch(&AgentsCommand::List { json: false }).expect("text list");
        dispatch(&AgentsCommand::Verify {
            agent: "claude-code".into(),
        })
        .expect("verify");
    }

    #[test]
    fn install_refuses_non_tty_with_actionable_message() {
        let err = install(false, false, false, false).expect_err("non-tty install must fail");
        assert!(err.to_string().contains("interactive terminal"));
    }

    fn test_context(home: &std::path::Path) -> InstallContext {
        InstallContext {
            home: home.to_path_buf(),
            cwd: home.to_path_buf(),
            force: false,
        }
    }

    #[test]
    fn build_picker_and_plans_report_bad_selections() {
        let dir = tempfile::tempdir().expect("tempdir");
        let ctx = test_context(dir.path());
        let adapters = registry::all();
        let (items, defaults) = build_picker(&adapters, &ctx);
        assert_eq!(items.len(), adapters.len());
        assert_eq!(defaults.len(), adapters.len());

        let (plans, errors) = build_plans(&adapters, &ctx, &[0, adapters.len() + 99]);
        assert_eq!(plans.len(), 1);
        assert_eq!(plans[0].agent_id, "claude-code");
        assert_eq!(errors.len(), 1);
        assert!(errors[0].contains("unknown selection index"));
    }

    #[test]
    fn apply_plans_writes_assets_and_records_state() {
        let dir = tempfile::tempdir().expect("tempdir");
        let ctx = test_context(dir.path());
        let destination = dir.path().join("plugin.mjs");
        let plan = InstallPlan::new(
            "opencode",
            "OpenCode",
            vec![InstallStep::CopyFile {
                label: "plugin".into(),
                asset: EmbeddedAsset::OpenCodePlugin,
                destination: destination.clone(),
            }],
        );
        let reports = apply_plans(&ctx, &[plan], false).expect("apply");
        assert_eq!(reports.len(), 1);
        assert!(destination.is_file());
        assert!(state::is_installed(dir.path(), "opencode"));
    }

    #[test]
    fn every_adapter_dry_run_touches_neither_home_nor_project() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path().join("home");
        let cwd = dir.path().join("project");
        std::fs::create_dir_all(&home).expect("home");
        std::fs::create_dir_all(&cwd).expect("project");
        let ctx = InstallContext {
            home: home.clone(),
            cwd: cwd.clone(),
            force: false,
        };

        for adapter in registry::all() {
            let plan = adapter.plan(&ctx).expect("plan");
            let report = apply::apply_plan(&plan, true, false).expect("dry run");
            assert!(
                report.failed.is_empty(),
                "dry-run through {} failed: {:?}",
                adapter.id(),
                report.failed
            );
            assert!(
                std::fs::read_dir(&home)
                    .expect("read home")
                    .next()
                    .is_none(),
                "dry-run for {} wrote into the fake home",
                adapter.id()
            );
            assert!(
                std::fs::read_dir(&cwd).expect("read cwd").next().is_none(),
                "dry-run for {} wrote into the fake project",
                adapter.id()
            );
        }
    }

    #[test]
    fn print_reports_handles_every_outcome() {
        print_reports(
            &[InstallReport {
                agent_id: "test".into(),
                agent_name: "Test Agent".into(),
                applied: vec!["applied".into()],
                skipped: vec!["skipped".into()],
                failed: vec!["failed".into()],
                manual: vec![apply::ManualStepReport {
                    title: "manual".into(),
                    instructions: "do it".into(),
                }],
            }],
            true,
        );
    }
}
