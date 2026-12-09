use std::path::PathBuf;

use anyhow::Result;
use serde_json::{Value, json};

use super::adapter::{Adapter, Automation, InstallContext, VerifyResult};
use super::assets::EmbeddedAsset;
use super::detect::{self, command_exists};
use super::json_merge::read_or_empty;
use super::plan::{ArrayMode, InstallPlan, InstallStep};

/// Static registry. Order is the order shown by the interactive picker.
pub fn all() -> Vec<Adapter> {
    let mut adapters = vec![
        Adapter::new(
            "claude-code",
            "Claude Code",
            "plugin marketplace + skills + hooks",
            Automation::Manual,
            detect_claude_code,
            plan_claude_code,
            verify_claude_code,
        ),
        Adapter::new(
            "codex",
            "Codex CLI",
            "plugin marketplace; hooks need /hooks approval",
            Automation::Partial,
            detect_codex,
            plan_codex,
            verify_codex,
        ),
        Adapter::new(
            "gemini",
            "Gemini CLI",
            "extension install",
            Automation::Auto,
            detect_gemini,
            plan_gemini,
            verify_gemini,
        ),
        Adapter::new(
            "antigravity",
            "Antigravity",
            "native plugin install (agy plugin)",
            Automation::Partial,
            detect_antigravity,
            plan_antigravity,
            verify_antigravity,
        ),
        Adapter::new(
            "opencode",
            "OpenCode",
            "copy plugin + merge project config",
            Automation::Auto,
            detect_opencode,
            plan_opencode,
            verify_opencode,
        ),
        Adapter::new(
            "claude-desktop",
            "Claude Desktop",
            "merge claude_desktop_config.json",
            Automation::Auto,
            detect_claude_desktop,
            plan_claude_desktop,
            verify_claude_desktop,
        ),
        Adapter::new(
            "cursor",
            "Cursor",
            "merge .cursor/mcp.json",
            Automation::Auto,
            detect_cursor,
            plan_cursor,
            verify_cursor,
        ),
        Adapter::new(
            "vscode",
            "VS Code (Copilot Chat)",
            "merge workspace-root .mcp.json",
            Automation::Auto,
            detect_vscode,
            plan_vscode,
            verify_vscode,
        ),
    ];
    adapters.extend(super::extra::adapters());
    adapters
}

fn mcp_entry(command: &str, agent_id: &str) -> Value {
    json!({
        "command": command,
        "args": ["--transport", "stdio"],
        "env": { "MEMVAULT_AGENT_ID": agent_id }
    })
}

fn mcp_patch(key: &str, command: &str, agent_id: &str) -> Value {
    json!({ (key): { "memvault": mcp_entry(command, agent_id) } })
}

fn manual(title: &str, instructions: &str) -> InstallStep {
    InstallStep::Manual {
        title: title.to_string(),
        instructions: instructions.to_string(),
    }
}

// ───────────────────────────── Claude Code ─────────────────────────────

fn detect_claude_code(ctx: &InstallContext) -> bool {
    detect::path_has_dir(&ctx.home, ".claude") || command_exists("claude")
}

fn plan_claude_code(_ctx: &InstallContext) -> Result<InstallPlan> {
    Ok(InstallPlan::new(
        "claude-code",
        "Claude Code",
        vec![
            manual(
                "添加 marketplace",
                "在 Claude Code 中运行：/plugin marketplace add dreamor/memvault",
            ),
            manual(
                "安装插件",
                "在 Claude Code 中运行：/plugin install memvault@memvault",
            ),
            manual("重启", "重启 Claude Code，并确认 memvault 出现在插件列表中"),
        ],
    ))
}

fn verify_claude_code(ctx: &InstallContext) -> VerifyResult {
    if detect_claude_code(ctx) {
        VerifyResult::unknown("Claude Code 已检测到；插件安装状态只能在会话内确认")
    } else {
        VerifyResult::missing("未检测到 ~/.claude 或 claude 命令")
    }
}

// ─────────────────────────────── Codex ────────────────────────────────

fn detect_codex(ctx: &InstallContext) -> bool {
    detect::path_has_dir(&ctx.home, ".codex") || command_exists("codex")
}

fn plan_codex(_ctx: &InstallContext) -> Result<InstallPlan> {
    let mut steps = Vec::new();
    if command_exists("codex") {
        steps.push(InstallStep::RunCommand {
            label: "添加 marketplace".into(),
            program: "codex".into(),
            args: vec![
                "plugin".into(),
                "marketplace".into(),
                "add".into(),
                "dreamor/memvault".into(),
            ],
        });
        steps.push(InstallStep::RunCommand {
            label: "安装插件".into(),
            program: "codex".into(),
            args: vec!["plugin".into(), "add".into(), "memvault@memvault".into()],
        });
    } else {
        steps.push(manual(
            "安装 Codex CLI",
            "先安装 Codex CLI，然后运行 codex plugin marketplace add dreamor/memvault && codex plugin add memvault@memvault",
        ));
    }
    steps.push(manual(
        "信任 Hook",
        "打开 Codex 的 /hooks，批准 SessionStart 和 Stop Hook；升级后可能需要再次批准",
    ));
    steps.push(manual("重启", "重启 Codex，并确认 memvault 插件已启用"));
    Ok(InstallPlan::new("codex", "Codex CLI", steps))
}

fn verify_codex(_ctx: &InstallContext) -> VerifyResult {
    if !command_exists("codex") {
        return VerifyResult::missing("未检测到 codex 命令");
    }
    match std::process::Command::new("codex")
        .args(["plugin", "list"])
        .output()
    {
        Ok(output) if output.status.success() => {
            let text = String::from_utf8_lossy(&output.stdout);
            if text.contains("memvault") {
                VerifyResult::pending("插件已安装；确认 /hooks 已信任 SessionStart / Stop")
            } else {
                VerifyResult::missing("codex plugin list 未包含 memvault")
            }
        }
        Ok(output) => {
            VerifyResult::unknown(format!("codex plugin list exited with {}", output.status))
        }
        Err(err) => VerifyResult::unknown(format!("cannot run codex: {err}")),
    }
}

// ─────────────────────────────── Gemini ───────────────────────────────

fn detect_gemini(ctx: &InstallContext) -> bool {
    detect::path_has_dir(&ctx.home, ".gemini") || command_exists("gemini")
}

fn plan_gemini(_ctx: &InstallContext) -> Result<InstallPlan> {
    let mut steps = Vec::new();
    if command_exists("gemini") {
        steps.push(InstallStep::RunCommand {
            label: "安装 Gemini 扩展".into(),
            program: "gemini".into(),
            args: vec![
                "extensions".into(),
                "install".into(),
                "https://github.com/dreamor/memvault".into(),
            ],
        });
    } else {
        steps.push(manual(
            "安装 Gemini CLI",
            "先安装 Gemini CLI，然后运行 gemini extensions install https://github.com/dreamor/memvault",
        ));
    }
    steps.push(manual("重启", "重启 Gemini CLI，确认 MemVault 扩展已加载"));
    Ok(InstallPlan::new("gemini", "Gemini CLI", steps))
}

fn verify_gemini(_ctx: &InstallContext) -> VerifyResult {
    if !command_exists("gemini") {
        return VerifyResult::missing("未检测到 gemini 命令");
    }
    match std::process::Command::new("gemini")
        .args(["extensions", "list"])
        .output()
    {
        Ok(output) if output.status.success() => {
            let text = String::from_utf8_lossy(&output.stdout);
            if text.contains("memvault") {
                VerifyResult::ok("Gemini 扩展已列出")
            } else {
                VerifyResult::missing("gemini extensions list 未包含 memvault")
            }
        }
        Ok(output) => VerifyResult::unknown(format!(
            "gemini extensions list exited with {}",
            output.status
        )),
        Err(err) => VerifyResult::unknown(format!("cannot run gemini: {err}")),
    }
}

// ───────────────────────────── Antigravity ────────────────────────────

fn detect_antigravity(_ctx: &InstallContext) -> bool {
    command_exists("agy")
}

fn plan_antigravity(_ctx: &InstallContext) -> Result<InstallPlan> {
    let mut steps = Vec::new();
    if command_exists("agy") {
        steps.push(InstallStep::RunCommand {
            label: "安装 Antigravity 插件".into(),
            program: "agy".into(),
            args: vec![
                "plugin".into(),
                "install".into(),
                "https://github.com/dreamor/memvault".into(),
            ],
        });
        steps.push(InstallStep::RunCommand {
            label: "启用 Antigravity 插件".into(),
            program: "agy".into(),
            args: vec!["plugin".into(), "enable".into(), "memvault".into()],
        });
    } else {
        steps.push(manual(
            "安装 Antigravity CLI",
            "先安装 Antigravity，然后运行 agy plugin install https://github.com/dreamor/memvault && agy plugin enable memvault",
        ));
    }
    steps.push(manual(
        "重启并确认",
        "重启 Antigravity，在 /plugin 里确认 memvault 已启用；Antigravity 只加载插件 rules/AGENTS.md，不读仓库根 AGENTS.md",
    ));
    Ok(InstallPlan::new("antigravity", "Antigravity", steps))
}

fn verify_antigravity(_ctx: &InstallContext) -> VerifyResult {
    if !command_exists("agy") {
        return VerifyResult::missing("未检测到 agy 命令");
    }
    match std::process::Command::new("agy")
        .args(["plugin", "list", "--json"])
        .output()
    {
        Ok(output) if output.status.success() => {
            let text = String::from_utf8_lossy(&output.stdout);
            if text.contains("memvault") {
                VerifyResult::pending("Antigravity 插件已安装；确认 /plugin 中已启用")
            } else {
                VerifyResult::missing("agy plugin list 未包含 memvault")
            }
        }
        Ok(output) => {
            VerifyResult::unknown(format!("agy plugin list exited with {}", output.status))
        }
        Err(err) => VerifyResult::unknown(format!("cannot run agy: {err}")),
    }
}

// ────────────────────────────── OpenCode ──────────────────────────────

fn detect_opencode(ctx: &InstallContext) -> bool {
    ctx.cwd.join("opencode.json").is_file()
        || detect::path_has_dir(&ctx.home, ".config/opencode")
        || command_exists("opencode")
}

fn opencode_plugin_dir(ctx: &InstallContext) -> PathBuf {
    ctx.home
        .join(".memvault")
        .join("agents")
        .join("opencode")
        .join("plugins")
        .join("memvault")
}

fn plan_opencode(ctx: &InstallContext) -> Result<InstallPlan> {
    let plugin_dir = opencode_plugin_dir(ctx);
    let plugin = plugin_dir.join("index.js");
    let plugin_package = plugin_dir.join("package.json");
    let commands = ctx.cwd.join(".opencode").join("command");
    let config = ctx.cwd.join("opencode.json");
    let patch = json!({
        "plugins": [plugin_dir],
        "mcp": {
            "servers": {
                "memvault": {
                    "type": "local",
                    "command": [ctx.mcp_command(), "--transport", "stdio"],
                    "environment": { "MEMVAULT_AGENT_ID": "opencode" }
                }
            }
        }
    });

    Ok(InstallPlan::new(
        "opencode",
        "OpenCode",
        vec![
            InstallStep::CopyFile {
                label: "安装 OpenCode 插件".into(),
                asset: EmbeddedAsset::OpenCodePlugin,
                destination: plugin,
            },
            InstallStep::CopyFile {
                label: "安装 OpenCode 插件 ESM 声明".into(),
                asset: EmbeddedAsset::OpenCodePluginPackage,
                destination: plugin_package,
            },
            InstallStep::CopyFile {
                label: "安装 /memvault-review 命令".into(),
                asset: EmbeddedAsset::OpenCodeReviewCommand,
                destination: commands.join("memvault-review.md"),
            },
            InstallStep::CopyFile {
                label: "安装 /memvault-save 命令".into(),
                asset: EmbeddedAsset::OpenCodeSaveCommand,
                destination: commands.join("memvault-save.md"),
            },
            InstallStep::MergeJson {
                label: "合并 OpenCode 配置".into(),
                path: config,
                patch,
                array_mode: ArrayMode::AppendUnique,
            },
            manual(
                "重启",
                "重启 OpenCode；如需会话结束时自动提取，设置 MEMVAULT_HOOK_EXTRACT=1。若旧配置里还有单数 plugin 键，可删除（OpenCode 2.x 不读取它）",
            ),
        ],
    ))
}

fn verify_opencode(ctx: &InstallContext) -> VerifyResult {
    let plugin_dir = opencode_plugin_dir(ctx);
    let plugin = plugin_dir.join("index.js");
    let package = plugin_dir.join("package.json");
    if !plugin.is_file() || !package.is_file() {
        return VerifyResult::missing(format!(
            "未找到完整的 OpenCode V2 插件目录（index.js + package.json）: {}",
            plugin_dir.display()
        ));
    }
    let config = ctx.cwd.join("opencode.json");
    if !config.is_file() {
        return VerifyResult::missing("未找到项目 opencode.json");
    }
    match read_or_empty(&config) {
        Ok(value) => {
            let plugin_dir = opencode_plugin_dir(ctx);
            let registered =
                value
                    .get("plugins")
                    .and_then(Value::as_array)
                    .is_some_and(|plugins| {
                        plugins.iter().any(|entry| {
                            entry
                                .as_str()
                                .is_some_and(|path| std::path::Path::new(path) == plugin_dir)
                        })
                    });
            if value.pointer("/mcp/servers/memvault").is_none() {
                VerifyResult::missing("opencode.json 未包含 mcp.servers.memvault")
            } else if !registered {
                VerifyResult::missing("opencode.json 的 plugins 未指向已安装的插件目录")
            } else {
                VerifyResult::ok("opencode.json 已包含 V2 plugins 目录与 mcp.servers.memvault")
            }
        }
        Err(err) => VerifyResult::unknown(format!("cannot parse opencode.json: {err:#}")),
    }
}

// ─────────────────────────── Claude Desktop ───────────────────────────

fn claude_desktop_config(ctx: &InstallContext) -> PathBuf {
    if cfg!(target_os = "macos") {
        ctx.home
            .join("Library")
            .join("Application Support")
            .join("Claude")
            .join("claude_desktop_config.json")
    } else if cfg!(windows) {
        std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| ctx.home.join("AppData").join("Roaming"))
            .join("Claude")
            .join("claude_desktop_config.json")
    } else {
        ctx.home
            .join(".config")
            .join("Claude")
            .join("claude_desktop_config.json")
    }
}

fn detect_claude_desktop(ctx: &InstallContext) -> bool {
    let path = claude_desktop_config(ctx);
    path.is_file() || path.parent().is_some_and(|parent| parent.is_dir())
}

fn plan_claude_desktop(ctx: &InstallContext) -> Result<InstallPlan> {
    Ok(InstallPlan::new(
        "claude-desktop",
        "Claude Desktop",
        vec![
            InstallStep::MergeJson {
                label: "合并 Claude Desktop MCP 配置".into(),
                path: claude_desktop_config(ctx),
                patch: mcp_patch("mcpServers", &ctx.mcp_command(), "claude-desktop"),
                array_mode: ArrayMode::Replace,
            },
            manual("重启", "完全退出并重启 Claude Desktop"),
        ],
    ))
}

fn verify_claude_desktop(ctx: &InstallContext) -> VerifyResult {
    verify_config_pointer(
        &claude_desktop_config(ctx),
        "/mcpServers/memvault",
        "Claude Desktop 配置",
    )
}

// ─────────────────────────────── Cursor ───────────────────────────────

fn detect_cursor(ctx: &InstallContext) -> bool {
    ctx.cwd.join(".cursor").is_dir()
        || detect::path_has_dir(&ctx.home, ".cursor")
        || command_exists("cursor")
}

fn plan_cursor(ctx: &InstallContext) -> Result<InstallPlan> {
    Ok(InstallPlan::new(
        "cursor",
        "Cursor",
        vec![
            InstallStep::MergeJson {
                label: "合并项目 Cursor MCP 配置".into(),
                path: ctx.cwd.join(".cursor").join("mcp.json"),
                patch: mcp_patch("mcpServers", &ctx.mcp_command(), "cursor"),
                array_mode: ArrayMode::Replace,
            },
            manual(
                "重新加载",
                "在 Cursor 中重新加载窗口，并确认 memvault MCP server 已启动",
            ),
        ],
    ))
}

fn verify_cursor(ctx: &InstallContext) -> VerifyResult {
    verify_config_pointer(
        &ctx.cwd.join(".cursor").join("mcp.json"),
        "/mcpServers/memvault",
        "Cursor 配置",
    )
}

// ─────────────────────────────── VS Code ──────────────────────────────

fn detect_vscode(ctx: &InstallContext) -> bool {
    ctx.cwd.join(".mcp.json").is_file()
        || ctx.cwd.join(".vscode").is_dir()
        || command_exists("code")
}

fn plan_vscode(ctx: &InstallContext) -> Result<InstallPlan> {
    let mut entry = mcp_entry(&ctx.mcp_command(), "vscode");
    if let Value::Object(map) = &mut entry {
        map.insert("type".into(), Value::String("stdio".into()));
    }
    Ok(InstallPlan::new(
        "vscode",
        "VS Code (Copilot Chat)",
        vec![
            InstallStep::MergeJson {
                label: "合并项目 VS Code MCP 配置".into(),
                path: ctx.cwd.join(".mcp.json"),
                patch: json!({ "mcpServers": { "memvault": entry } }),
                array_mode: ArrayMode::Replace,
            },
            manual(
                "重新加载",
                "重新加载 VS Code，并在 Copilot Chat 中确认 memvault 工具可用",
            ),
        ],
    ))
}

fn verify_vscode(ctx: &InstallContext) -> VerifyResult {
    verify_config_pointer(
        &ctx.cwd.join(".mcp.json"),
        "/mcpServers/memvault",
        "VS Code 配置",
    )
}

fn verify_config_pointer(path: &std::path::Path, pointer: &str, label: &str) -> VerifyResult {
    if !path.is_file() {
        return VerifyResult::missing(format!("未找到 {label}: {}", path.display()));
    }
    match read_or_empty(path) {
        Ok(value) if value.pointer(pointer).is_some() => {
            VerifyResult::ok(format!("{label} 已包含 memvault"))
        }
        Ok(_) => VerifyResult::missing(format!("{label} 未包含 memvault")),
        Err(err) => VerifyResult::unknown(format!("cannot parse {label}: {err:#}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_context() -> InstallContext {
        InstallContext {
            home: PathBuf::from("/tmp/memvault-agents-test-home"),
            cwd: PathBuf::from("/tmp/memvault-agents-test-project"),
            force: false,
        }
    }

    #[test]
    fn registry_ids_are_unique() {
        let adapters = all();
        let mut ids: Vec<_> = adapters.iter().map(|adapter| adapter.id()).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), adapters.len());
    }

    #[test]
    fn every_adapter_produces_a_plan_with_at_least_one_step() {
        let ctx = test_context();
        for adapter in all() {
            let plan = adapter.plan(&ctx).expect("plan");
            assert!(!plan.steps.is_empty(), "{} has no steps", adapter.id());
        }
    }

    #[test]
    fn opencode_plan_copies_assets_and_merges_json() {
        let ctx = test_context();
        let plan = plan_opencode(&ctx).expect("plan");
        assert!(plan.steps.iter().any(|step| matches!(
            step,
            InstallStep::CopyFile {
                asset: EmbeddedAsset::OpenCodePlugin,
                ..
            }
        )));
        assert!(plan.steps.iter().any(|step| matches!(
            step,
            InstallStep::CopyFile {
                asset: EmbeddedAsset::OpenCodePluginPackage,
                ..
            }
        )));
        assert!(
            plan.steps
                .iter()
                .any(|step| matches!(step, InstallStep::MergeJson { .. }))
        );
        let patch = plan
            .steps
            .iter()
            .find_map(|step| match step {
                InstallStep::MergeJson { patch, .. } => Some(patch),
                _ => None,
            })
            .expect("merge step");
        assert_eq!(
            patch["plugins"][0],
            opencode_plugin_dir(&ctx).to_string_lossy().as_ref()
        );
        assert_eq!(patch["mcp"]["servers"]["memvault"]["type"], "local");
    }

    #[test]
    fn codex_plan_always_reports_the_hook_trust_step() {
        let ctx = test_context();
        let plan = plan_codex(&ctx).expect("plan");
        assert!(plan.steps.iter().any(|step| matches!(
            step,
            InstallStep::Manual { title, .. } if title.contains("Hook")
        )));
    }

    #[test]
    fn mcp_entry_carries_identity_and_stdio_args() {
        let entry = mcp_entry("/opt/memvault-mcp", "cursor");
        assert_eq!(entry["command"], "/opt/memvault-mcp");
        assert_eq!(entry["args"], json!(["--transport", "stdio"]));
        assert_eq!(entry["env"]["MEMVAULT_AGENT_ID"], "cursor");
    }

    #[test]
    fn opencode_verify_reports_configured_and_missing_states() {
        let dir = tempfile::tempdir().expect("tempdir");
        let ctx = InstallContext {
            home: dir.path().to_path_buf(),
            cwd: dir.path().to_path_buf(),
            force: false,
        };
        let missing = verify_opencode(&ctx);
        assert_eq!(missing.status, "missing");

        let plugin = opencode_plugin_dir(&ctx);
        std::fs::create_dir_all(&plugin).expect("plugin dir");
        std::fs::write(plugin.join("index.js"), "export default {};").expect("plugin");
        std::fs::write(plugin.join("package.json"), "{\"type\":\"module\"}").expect("package");
        std::fs::write(
            dir.path().join("opencode.json"),
            serde_json::json!({
                "plugins": [plugin],
                "mcp": {"servers": {"memvault": {"type": "local"}}}
            })
            .to_string(),
        )
        .expect("write");
        let ok = verify_opencode(&ctx);
        assert_eq!(ok.status, "ok");
    }

    #[test]
    fn claude_desktop_verify_reads_the_host_config() {
        let dir = tempfile::tempdir().expect("tempdir");
        let ctx = InstallContext {
            home: dir.path().to_path_buf(),
            cwd: dir.path().to_path_buf(),
            force: false,
        };
        let path = claude_desktop_config(&ctx);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(
            &path,
            r#"{"mcpServers":{"memvault":{"command":"memvault-mcp"}}}"#,
        )
        .expect("write");
        assert_eq!(verify_claude_desktop(&ctx).status, "ok");
    }

    #[test]
    fn config_pointer_rejects_missing_files_and_wrong_shapes() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("settings.json");
        assert_eq!(
            verify_config_pointer(&path, "/mcpServers/memvault", "settings").status,
            "missing"
        );
        std::fs::write(&path, r#"{"other":true}"#).expect("write");
        assert_eq!(
            verify_config_pointer(&path, "/mcpServers/memvault", "settings").status,
            "missing"
        );
    }
}
