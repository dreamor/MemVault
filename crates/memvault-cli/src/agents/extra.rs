//! Additional host adapters kept separate from the first-batch registry.
//!
//! Every adapter follows the same contract: `detect` is read-only, `plan`
//! prepares declarative steps, and `verify` never mutates host state.

use std::path::{Path, PathBuf};

use anyhow::Result;
use serde_json::{Map, Value, json};

use super::adapter::{Adapter, Automation, InstallContext, VerifyResult};
use super::assets::{EmbeddedAsset, EmbeddedTree};
use super::detect::{self, command_exists};
use super::json_merge::read_or_empty;
use super::plan::{ArrayMode, InstallPlan, InstallStep};

pub(super) fn adapters() -> Vec<Adapter> {
    vec![
        Adapter::new(
            "cline",
            "Cline / Roo Code",
            "merge VS Code cline_mcp_settings.json",
            Automation::Auto,
            detect_cline,
            plan_cline,
            verify_cline,
        ),
        Adapter::new(
            "continue",
            "Continue",
            "write .continue/mcpServers drop-in",
            Automation::Auto,
            detect_continue,
            plan_continue,
            verify_continue,
        ),
        Adapter::new(
            "zed",
            "Zed",
            "merge settings.json context_servers",
            Automation::Auto,
            detect_zed,
            plan_zed,
            verify_zed,
        ),
        Adapter::new(
            "jetbrains",
            "JetBrains AI / Junie",
            "add MCP server in the IDE settings UI",
            Automation::Manual,
            detect_jetbrains,
            plan_jetbrains,
            verify_jetbrains,
        ),
        Adapter::new(
            "qwenwork",
            "QwenWork (千问办公)",
            "native plugin + host hooks; connector toggle is manual",
            Automation::Partial,
            detect_qwenwork,
            plan_qwenwork,
            verify_qwenwork,
        ),
        Adapter::new(
            "qoder",
            "Qoder",
            "host hooks; install the repo as a Qoder plugin",
            Automation::Partial,
            detect_qoder,
            plan_qoder,
            verify_qoder,
        ),
        Adapter::new(
            "dsh",
            "DeepSeek Harness (dsh)",
            "install @dreamor/dsh-memvault into a dsh profile",
            Automation::Partial,
            detect_dsh,
            plan_dsh,
            verify_dsh,
        ),
        Adapter::new(
            "obsidian",
            "Obsidian",
            "community plugin / BRAT; REST backend required",
            Automation::Partial,
            detect_obsidian,
            plan_obsidian,
            verify_obsidian,
        ),
        Adapter::new(
            "grok",
            "Grok Build",
            "grok plugin install (trust is host-owned)",
            Automation::Partial,
            detect_grok,
            plan_grok,
            verify_grok,
        ),
        Adapter::new(
            "pi",
            "pi",
            "install the pi extension from the repository",
            Automation::Partial,
            detect_pi,
            plan_pi,
            verify_pi,
        ),
        Adapter::new(
            "hermes",
            "Hermes Agent",
            "native Python plugin over the REST backend",
            Automation::Partial,
            detect_hermes,
            plan_hermes,
            verify_hermes,
        ),
        Adapter::new(
            "openclaw",
            "OpenClaw",
            "copy skills into workspace; MCP registration is manual",
            Automation::Partial,
            detect_openclaw,
            plan_openclaw,
            verify_openclaw,
        ),
        Adapter::new(
            "swival",
            "Swival",
            "add the repository as a skill source",
            Automation::Partial,
            detect_swival,
            plan_swival,
            verify_swival,
        ),
        Adapter::new(
            "devin",
            "Devin",
            "write local MCP + rules; cloud needs a reachable URL",
            Automation::Partial,
            detect_devin,
            plan_devin,
            verify_devin,
        ),
    ]
}

fn manual(title: &str, instructions: &str) -> InstallStep {
    InstallStep::Manual {
        title: title.to_string(),
        instructions: instructions.to_string(),
    }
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

fn verify_config_pointer(path: &Path, pointer: &str, label: &str) -> VerifyResult {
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

fn app_data_dir(ctx: &InstallContext, app: &str) -> PathBuf {
    if cfg!(target_os = "macos") {
        ctx.home
            .join("Library")
            .join("Application Support")
            .join(app)
    } else if cfg!(windows) {
        std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| ctx.home.join("AppData").join("Roaming"))
            .join(app)
    } else {
        ctx.home.join(".config").join(app)
    }
}

// ─────────────────────────── Cline / Roo Code ─────────────────────────

fn cline_config(ctx: &InstallContext) -> PathBuf {
    let user_dir = app_data_dir(ctx, "Code").join("User");
    let vscode_cline = user_dir
        .join("globalStorage")
        .join("saoudrizwan.claude-dev")
        .join("settings")
        .join("cline_mcp_settings.json");
    let candidates = [
        // Current Cline CLI builds keep their own settings here; the VS Code
        // extension (Cline or Roo Code) still uses extension global storage.
        ctx.home
            .join(".cline")
            .join("data")
            .join("settings")
            .join("cline_mcp_settings.json"),
        vscode_cline.clone(),
        user_dir
            .join("globalStorage")
            .join("rooveterinaryinc.roo-cline")
            .join("settings")
            .join("cline_mcp_settings.json"),
    ];
    candidates
        .iter()
        .find(|path| path.is_file())
        .or_else(|| {
            candidates
                .iter()
                .find(|path| path.parent().is_some_and(Path::is_dir))
        })
        .cloned()
        .unwrap_or(vscode_cline)
}

fn detect_cline(ctx: &InstallContext) -> bool {
    detect::path_has_dir(&ctx.home, ".cline")
        || cline_config(ctx).parent().is_some_and(Path::is_dir)
        || command_exists("code")
}

fn plan_cline(ctx: &InstallContext) -> Result<InstallPlan> {
    Ok(InstallPlan::new(
        "cline",
        "Cline / Roo Code",
        vec![
            InstallStep::MergeJson {
                label: "合并 Cline MCP 配置".into(),
                path: cline_config(ctx),
                patch: mcp_patch("mcpServers", &ctx.mcp_command(), "cline"),
                array_mode: ArrayMode::Replace,
            },
            manual(
                "重新加载",
                "在 VS Code 中重新加载窗口，打开 Cline / Roo Code 的 MCP Servers 面板确认 memvault 已连接",
            ),
        ],
    ))
}

fn verify_cline(ctx: &InstallContext) -> VerifyResult {
    verify_config_pointer(&cline_config(ctx), "/mcpServers/memvault", "Cline 配置")
}

// ─────────────────────────────── Continue ─────────────────────────────

fn continue_config(ctx: &InstallContext) -> PathBuf {
    ctx.home.join(".continue").join("config.yaml")
}

fn continue_dropin(ctx: &InstallContext) -> PathBuf {
    ctx.cwd
        .join(".continue")
        .join("mcpServers")
        .join("memvault.json")
}

fn detect_continue(ctx: &InstallContext) -> bool {
    detect::path_has_dir(&ctx.home, ".continue") || command_exists("continue")
}

fn plan_continue(ctx: &InstallContext) -> Result<InstallPlan> {
    Ok(InstallPlan::new(
        "continue",
        "Continue",
        vec![
            InstallStep::MergeJson {
                label: "安装 Continue MCP drop-in".into(),
                path: continue_dropin(ctx),
                patch: mcp_patch("mcpServers", &ctx.mcp_command(), "continue"),
                array_mode: ArrayMode::Replace,
            },
            manual(
                "重启或重载",
                "重启 Continue（或重新加载 VS Code 窗口），确认 MCP Servers 中出现 memvault",
            ),
        ],
    ))
}

fn verify_continue(ctx: &InstallContext) -> VerifyResult {
    let dropin = continue_dropin(ctx);
    if dropin.is_file() {
        return verify_config_pointer(&dropin, "/mcpServers/memvault", "Continue drop-in");
    }

    let path = continue_config(ctx);
    if !path.is_file() {
        return VerifyResult::missing(format!(
            "未找到 Continue drop-in ({}) 或 {}",
            dropin.display(),
            path.display()
        ));
    }
    match std::fs::read_to_string(&path) {
        Ok(text) if text.contains("memvault") => VerifyResult::ok("config.yaml 提到 memvault"),
        Ok(_) => VerifyResult::missing("config.yaml 未包含 memvault"),
        Err(err) => VerifyResult::unknown(format!("cannot read {}: {err}", path.display())),
    }
}

// ───────────────────────────────── Zed ────────────────────────────────

fn zed_settings_candidates(ctx: &InstallContext) -> Vec<PathBuf> {
    let mut candidates = vec![ctx.home.join(".config").join("zed").join("settings.json")];
    if cfg!(target_os = "macos") {
        candidates.insert(
            0,
            ctx.home
                .join("Library")
                .join("Application Support")
                .join("Zed")
                .join("settings.json"),
        );
    }
    candidates
}

fn zed_settings(ctx: &InstallContext) -> PathBuf {
    zed_settings_candidates(ctx)
        .into_iter()
        .find(|path| path.is_file())
        .unwrap_or_else(|| zed_settings_candidates(ctx)[0].clone())
}

fn detect_zed(ctx: &InstallContext) -> bool {
    zed_settings_candidates(ctx)
        .iter()
        .any(|path| path.parent().is_some_and(Path::is_dir))
        || command_exists("zed")
}

fn plan_zed(ctx: &InstallContext) -> Result<InstallPlan> {
    Ok(InstallPlan::new(
        "zed",
        "Zed",
        vec![
            InstallStep::MergeJson {
                label: "合并 Zed context_servers".into(),
                path: zed_settings(ctx),
                patch: json!({
                    "context_servers": {
                        "memvault": {
                            "command": ctx.mcp_command(),
                            "args": ["--transport", "stdio"],
                            "env": { "MEMVAULT_AGENT_ID": "zed" }
                        }
                    }
                }),
                array_mode: ArrayMode::Replace,
            },
            manual(
                "重新加载",
                "重启 Zed 或重新打开项目，确认 memvault context server 已加载",
            ),
        ],
    ))
}

fn verify_zed(ctx: &InstallContext) -> VerifyResult {
    verify_config_pointer(&zed_settings(ctx), "/context_servers/memvault", "Zed 配置")
}

// ────────────────────────── JetBrains AI / Junie ───────────────────────

fn detect_jetbrains(ctx: &InstallContext) -> bool {
    let mac = ctx
        .home
        .join("Library")
        .join("Application Support")
        .join("JetBrains");
    let linux = ctx.home.join(".config").join("JetBrains");
    mac.is_dir() || linux.is_dir() || command_exists("idea")
}

fn plan_jetbrains(ctx: &InstallContext) -> Result<InstallPlan> {
    Ok(InstallPlan::new(
        "jetbrains",
        "JetBrains AI / Junie",
        vec![
            manual(
                "添加 MCP Server",
                &format!(
                    "打开 Settings ▸ Tools ▸ AI Assistant ▸ MCP，添加 stdio server：command={}，args=--transport stdio，环境变量 MEMVAULT_AGENT_ID=jetbrains",
                    ctx.mcp_command()
                ),
            ),
            manual(
                "Junie 规则",
                "如使用 Junie，把 integrations/rules/agents-snippet.md 的内容加入项目 .junie/guidelines.md",
            ),
        ],
    ))
}

fn verify_jetbrains(_ctx: &InstallContext) -> VerifyResult {
    VerifyResult::unknown(
        "JetBrains MCP 配置在 IDE 内部，需在 Settings ▸ AI Assistant ▸ MCP 中确认",
    )
}

// ───────────────────────────── QwenWork ───────────────────────────────

type HookScript = (&'static str, u64);
type HookEvent = (&'static str, Option<&'static str>, &'static [HookScript]);

const QWENWORK_HOOKS: &[HookEvent] = &[
    (
        "SessionStart",
        None,
        &[("session-start.sh", 10), ("ensure-server.sh", 10)],
    ),
    (
        "Stop",
        None,
        &[("session-extract.sh", 15), ("session-outcome.sh", 15)],
    ),
    ("SessionEnd", None, &[("session-compliance-end.sh", 10)]),
];

const QODER_HOOKS: &[HookEvent] = &[
    (
        "SessionStart",
        Some("startup|resume|compact"),
        &[("session-start.sh", 10), ("ensure-server.sh", 10)],
    ),
    (
        "Stop",
        Some("*"),
        &[("session-extract.sh", 15), ("session-outcome.sh", 15)],
    ),
    (
        "SessionEnd",
        Some("*"),
        &[("session-compliance-end.sh", 10)],
    ),
];

fn shell_command(path: &Path) -> String {
    format!("sh \"{}\"", path.display().to_string().replace('"', "\\\""))
}

fn hook_patch(hooks_dir: &Path, events: &[HookEvent]) -> Value {
    let mut hooks = Map::new();
    for (event, matcher, scripts) in events {
        let hook_values: Vec<Value> = scripts
            .iter()
            .map(|(script, timeout)| {
                json!({
                    "type": "command",
                    "command": shell_command(&hooks_dir.join(script)),
                    "timeout": timeout,
                    "_memvault": true
                })
            })
            .collect();
        let mut group = Map::new();
        if let Some(matcher) = matcher {
            group.insert("matcher".into(), Value::String((*matcher).to_string()));
        }
        group.insert("hooks".into(), Value::Array(hook_values));
        hooks.insert(
            (*event).to_string(),
            Value::Array(vec![Value::Object(group)]),
        );
    }
    json!({ "hooks": Value::Object(hooks) })
}

fn has_owned_hook(path: &Path, event: &str) -> bool {
    read_or_empty(path)
        .ok()
        .and_then(|value| value.pointer(&format!("/hooks/{event}")).cloned())
        .and_then(|value| value.as_array().cloned())
        .is_some_and(|groups| {
            groups.iter().any(|group| {
                group
                    .get("hooks")
                    .and_then(Value::as_array)
                    .is_some_and(|hooks| {
                        !hooks.is_empty()
                            && hooks.iter().all(|hook| {
                                hook.get("_memvault").and_then(Value::as_bool) == Some(true)
                            })
                    })
            })
        })
}

fn qwenwork_paths(ctx: &InstallContext) -> (PathBuf, PathBuf, PathBuf) {
    (
        ctx.home
            .join(".qwenworkcn")
            .join("plugins-custom")
            .join("memvault"),
        ctx.home.join(".memvault").join("hooks"),
        ctx.home.join(".qwenworkcn").join("settings.json"),
    )
}

fn detect_qwenwork(ctx: &InstallContext) -> bool {
    detect::path_has_dir(&ctx.home, ".qwenworkcn") || command_exists("qwenwork")
}

fn plan_qwenwork(ctx: &InstallContext) -> Result<InstallPlan> {
    let (plugin_root, hooks_dir, settings) = qwenwork_paths(ctx);
    Ok(InstallPlan::new(
        "qwenwork",
        "QwenWork (千问办公)",
        vec![
            InstallStep::CopyTree {
                label: "安装 QwenWork 原生插件".into(),
                tree: EmbeddedTree::QwenWorkPlugin,
                destination_root: plugin_root,
            },
            InstallStep::CopyTree {
                label: "安装共享 Hook 脚本".into(),
                tree: EmbeddedTree::SharedHooks,
                destination_root: hooks_dir.clone(),
            },
            InstallStep::MergeHooks {
                label: "合并 QwenWork Host Hooks".into(),
                path: settings,
                patch: hook_patch(&hooks_dir, QWENWORK_HOOKS),
            },
            manual(
                "启用连接器",
                "打开 设置 → 专家套件 → MemVault → 连接器，手动打开 memvault；插件加载器没有可调用的启用 API",
            ),
            manual(
                "重启并验证",
                "启动新的 QwenWork 会话，确认 skills/commands 与 memvault MCP 工具已出现；抽取需设置 MEMVAULT_HOOK_EXTRACT=1",
            ),
        ],
    ))
}

fn verify_qwenwork(ctx: &InstallContext) -> VerifyResult {
    let (plugin_root, _hooks_dir, settings) = qwenwork_paths(ctx);
    let plugin_ok = plugin_root.join(".mcp.json").is_file()
        && plugin_root
            .join(".qwenwork-plugin")
            .join("plugin.json")
            .is_file();
    let hooks_ok = has_owned_hook(&settings, "SessionStart")
        && has_owned_hook(&settings, "Stop")
        && has_owned_hook(&settings, "SessionEnd");
    match (plugin_ok, hooks_ok) {
        (true, true) => VerifyResult::pending(
            "插件与 Host Hooks 已安装；还需在 设置 → 专家套件 → MemVault → 连接器 中启用",
        ),
        (false, _) => VerifyResult::missing("未找到 QwenWork 插件文件"),
        (_, false) => VerifyResult::missing("QwenWork settings.json 缺少 MemVault Host Hooks"),
    }
}

// ─────────────────────────────── Qoder ────────────────────────────────

fn qoder_paths(ctx: &InstallContext) -> (PathBuf, PathBuf) {
    (
        ctx.home.join(".memvault").join("hooks"),
        ctx.home.join(".qoder").join("settings.json"),
    )
}

fn detect_qoder(ctx: &InstallContext) -> bool {
    detect::path_has_dir(&ctx.home, ".qoder") || command_exists("qoder")
}

fn plan_qoder(ctx: &InstallContext) -> Result<InstallPlan> {
    let (hooks_dir, settings) = qoder_paths(ctx);
    Ok(InstallPlan::new(
        "qoder",
        "Qoder",
        vec![
            InstallStep::CopyTree {
                label: "安装共享 Hook 脚本".into(),
                tree: EmbeddedTree::SharedHooks,
                destination_root: hooks_dir.clone(),
            },
            InstallStep::MergeHooks {
                label: "合并 Qoder Host Hooks".into(),
                path: settings,
                patch: hook_patch(&hooks_dir, QODER_HOOKS),
            },
            manual(
                "安装 Qoder 插件",
                "在 Qoder 中把本仓库（含 .qoder-plugin/plugin.json）安装为插件，或指向本地 clone；随后在插件详情页启用 memvault 连接器",
            ),
            manual(
                "重启并验证",
                "启动新的 Qoder 会话，确认 4 个 skills、4 个命令与 memvault MCP 工具已出现；抽取需设置 MEMVAULT_HOOK_EXTRACT=1",
            ),
        ],
    ))
}

fn verify_qoder(ctx: &InstallContext) -> VerifyResult {
    let (_, settings) = qoder_paths(ctx);
    if has_owned_hook(&settings, "SessionStart")
        && has_owned_hook(&settings, "Stop")
        && has_owned_hook(&settings, "SessionEnd")
    {
        VerifyResult::pending("Host Hooks 已安装；Qoder 插件与连接器状态需在界面确认")
    } else {
        VerifyResult::missing("Qoder settings.json 缺少 MemVault Host Hooks")
    }
}

// ─────────────────────────── DeepSeek Harness ─────────────────────────

fn dsh_home(ctx: &InstallContext) -> PathBuf {
    std::env::var_os("DSH_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| ctx.home.join(".dsh"))
}

fn dsh_profiles(ctx: &InstallContext) -> Vec<String> {
    let profiles = dsh_home(ctx).join("profiles");
    let Ok(entries) = std::fs::read_dir(profiles) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .flatten()
        .filter(|entry| entry.path().is_dir())
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect();
    names.sort();
    names
}

fn dsh_profile(ctx: &InstallContext) -> Option<String> {
    std::env::var("MEMVAULT_DSH_PROFILE")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .or_else(|| {
            let profiles = dsh_profiles(ctx);
            (profiles.len() == 1).then(|| profiles[0].clone())
        })
}

fn detect_dsh(ctx: &InstallContext) -> bool {
    dsh_home(ctx).is_dir() || command_exists("dsh")
}

fn plan_dsh(ctx: &InstallContext) -> Result<InstallPlan> {
    let mut steps = Vec::new();

    match dsh_profile(ctx) {
        Some(profile) if command_exists("dsh") => steps.push(InstallStep::RunCommand {
            label: format!("安装到 dsh profile `{profile}`"),
            program: "dsh".into(),
            args: vec![
                "plugin".into(),
                "--profile".into(),
                profile,
                "add".into(),
                "@dreamor/dsh-memvault".into(),
            ],
        }),
        Some(profile) if command_exists("npx") => steps.push(InstallStep::RunCommand {
            label: format!("安装到 dsh profile `{profile}`"),
            program: "npx".into(),
            args: vec![
                "@deepseek-ai/dsh".into(),
                "plugin".into(),
                "--profile".into(),
                profile,
                "add".into(),
                "@dreamor/dsh-memvault".into(),
            ],
        }),
        Some(profile) => steps.push(manual(
            "安装 dsh 插件",
            &format!("安装 dsh 后运行：dsh plugin --profile {profile} add @dreamor/dsh-memvault"),
        )),
        None => steps.push(manual(
            "选择 dsh profile",
            "未找到唯一的 dsh profile。设置 MEMVAULT_DSH_PROFILE=<name> 后重跑，或手动运行：dsh plugin --profile <name> add @dreamor/dsh-memvault",
        )),
    }

    steps.push(manual(
        "重启 dsh",
        "重启对应 profile 的 dsh 会话；启动时插件会管理 memvault-proxy 并自动注入/抽取记忆",
    ));
    Ok(InstallPlan::new("dsh", "DeepSeek Harness (dsh)", steps))
}

fn verify_dsh(ctx: &InstallContext) -> VerifyResult {
    let Some(profile) = dsh_profile(ctx) else {
        return VerifyResult::unknown("设置 MEMVAULT_DSH_PROFILE 后可验证 dsh profile");
    };
    let command = if command_exists("dsh") {
        ("dsh", vec!["--profile", profile.as_str(), "--dump-config"])
    } else if command_exists("npx") {
        (
            "npx",
            vec![
                "@deepseek-ai/dsh",
                "--profile",
                profile.as_str(),
                "--dump-config",
            ],
        )
    } else {
        return VerifyResult::unknown("找不到 dsh 或 npx，无法检查 profile 配置");
    };
    match std::process::Command::new(command.0)
        .args(command.1)
        .output()
    {
        Ok(output) if output.status.success() => {
            let text = String::from_utf8_lossy(&output.stdout);
            if text.contains("memvault") {
                VerifyResult::ok(format!("dsh profile `{profile}` 已包含 memvault"))
            } else {
                VerifyResult::missing(format!("dsh profile `{profile}` 未包含 memvault"))
            }
        }
        Ok(output) => {
            VerifyResult::unknown(format!("dsh --dump-config exited with {}", output.status))
        }
        Err(err) => VerifyResult::unknown(format!("cannot run dsh: {err}")),
    }
}

// ─────────────────────────────── Obsidian ─────────────────────────────

fn detect_obsidian(ctx: &InstallContext) -> bool {
    app_data_dir(ctx, "obsidian").is_dir()
        || detect::path_has_dir(&ctx.home, ".obsidian")
        || command_exists("obsidian")
}

fn plan_obsidian(_ctx: &InstallContext) -> Result<InstallPlan> {
    Ok(InstallPlan::new(
        "obsidian",
        "Obsidian",
        vec![
            manual(
                "从社区目录安装",
                "在 Obsidian 的 Community plugins 中搜索 MemVault 并安装；BRAT 用户可添加 dreamor/memvault-obsidian",
            ),
            manual(
                "启用插件",
                "打开 Obsidian → Settings → Community plugins，启用 MemVault",
            ),
            manual(
                "启动 REST 后端",
                "Obsidian 插件使用 REST API：运行 memvault-cli dashboard（默认 http://127.0.0.1:3777）",
            ),
        ],
    ))
}

fn verify_obsidian(_ctx: &InstallContext) -> VerifyResult {
    VerifyResult::unknown("Obsidian 的插件启用状态与 vault 路径需在 Obsidian 设置中确认")
}

// ──────────────────────────────── Grok ────────────────────────────────

fn detect_grok(ctx: &InstallContext) -> bool {
    detect::path_has_dir(&ctx.home, ".grok") || command_exists("grok")
}

fn plan_grok(_ctx: &InstallContext) -> Result<InstallPlan> {
    let mut steps = Vec::new();
    if command_exists("grok") {
        steps.push(InstallStep::RunCommand {
            label: "安装 Grok 插件".into(),
            program: "grok".into(),
            args: vec![
                "plugin".into(),
                "install".into(),
                "dreamor/memvault".into(),
                "--trust".into(),
            ],
        });
    } else {
        steps.push(manual(
            "安装 Grok Build 插件",
            "安装 Grok Build 后运行：grok plugin install dreamor/memvault --trust",
        ));
    }
    steps.push(manual(
        "规则召回",
        "Grok 不支持被动注入 Hook；请让它读取仓库 AGENTS.md 或粘贴 integrations/rules/agents-snippet.md",
    ));
    Ok(InstallPlan::new("grok", "Grok Build", steps))
}

fn verify_grok(_ctx: &InstallContext) -> VerifyResult {
    if !command_exists("grok") {
        return VerifyResult::missing("未检测到 grok 命令");
    }
    match std::process::Command::new("grok")
        .args(["plugin", "list"])
        .output()
    {
        Ok(output) if output.status.success() => {
            if String::from_utf8_lossy(&output.stdout).contains("memvault") {
                VerifyResult::ok("Grok 插件列表包含 memvault")
            } else {
                VerifyResult::missing("grok plugin list 未包含 memvault")
            }
        }
        Ok(output) => {
            VerifyResult::unknown(format!("grok plugin list exited with {}", output.status))
        }
        Err(err) => VerifyResult::unknown(format!("cannot run grok: {err}")),
    }
}

// ───────────────────────────────── pi ─────────────────────────────────

fn detect_pi(ctx: &InstallContext) -> bool {
    detect::path_has_dir(&ctx.home, ".pi") || command_exists("pi")
}

fn plan_pi(_ctx: &InstallContext) -> Result<InstallPlan> {
    let mut steps = Vec::new();
    if command_exists("pi") {
        steps.push(InstallStep::RunCommand {
            label: "安装 pi 扩展".into(),
            program: "pi".into(),
            args: vec!["install".into(), "git:github.com/dreamor/memvault".into()],
        });
    } else {
        steps.push(manual(
            "安装 pi",
            "安装 pi 后运行：pi install git:github.com/dreamor/memvault",
        ));
    }
    steps.push(manual(
        "重启",
        "启动新的 pi 会话，确认 SessionStart 召回上下文已注入",
    ));
    Ok(InstallPlan::new("pi", "pi", steps))
}

fn verify_pi(_ctx: &InstallContext) -> VerifyResult {
    if command_exists("pi") {
        VerifyResult::unknown("pi 已检测到；扩展加载状态需在新会话中确认")
    } else {
        VerifyResult::missing("未检测到 pi 命令")
    }
}

// ─────────────────────────────── Hermes ───────────────────────────────

fn detect_hermes(ctx: &InstallContext) -> bool {
    detect::path_has_dir(&ctx.home, ".hermes") || command_exists("hermes")
}

fn plan_hermes(_ctx: &InstallContext) -> Result<InstallPlan> {
    let mut steps = Vec::new();
    if command_exists("hermes") {
        steps.push(InstallStep::RunCommand {
            label: "安装 Hermes 原生插件".into(),
            program: "hermes".into(),
            args: vec![
                "plugins".into(),
                "install".into(),
                "dreamor/memvault/integrations/hermes".into(),
                "--force".into(),
                "--enable".into(),
            ],
        });
    } else {
        steps.push(manual(
            "安装 Hermes Agent",
            "安装 Hermes 0.20+ 后运行：hermes plugins install dreamor/memvault/integrations/hermes --force --enable",
        ));
    }
    steps.push(manual(
        "启动 REST 后端",
        "Hermes 插件走 REST：运行 memvault-cli dashboard（默认 http://127.0.0.1:3777）",
    ));
    steps.push(manual(
        "可选抽取",
        "如需回合结束抽取，在 ~/.hermes/.env 设置 MEMVAULT_HOOK_EXTRACT=1 并重启 Hermes",
    ));
    Ok(InstallPlan::new("hermes", "Hermes Agent", steps))
}

fn verify_hermes(_ctx: &InstallContext) -> VerifyResult {
    if !command_exists("hermes") {
        return VerifyResult::missing("未检测到 hermes 命令");
    }
    match std::process::Command::new("hermes")
        .args(["plugins", "list"])
        .output()
    {
        Ok(output) if output.status.success() => {
            if String::from_utf8_lossy(&output.stdout).contains("memvault") {
                VerifyResult::ok("Hermes 插件列表包含 memvault")
            } else {
                VerifyResult::missing("hermes plugins list 未包含 memvault")
            }
        }
        Ok(output) => {
            VerifyResult::unknown(format!("hermes plugins list exited with {}", output.status))
        }
        Err(err) => VerifyResult::unknown(format!("cannot run hermes: {err}")),
    }
}

// ─────────────────────── OpenClaw / Swival / Devin ─────────────────────

fn detect_openclaw(ctx: &InstallContext) -> bool {
    detect::path_has_dir(&ctx.home, ".openclaw") || command_exists("openclaw")
}

fn openclaw_skills_root(ctx: &InstallContext) -> PathBuf {
    ctx.cwd.join("skills")
}

fn openclaw_skill_files(ctx: &InstallContext) -> [PathBuf; 4] {
    let root = openclaw_skills_root(ctx);
    [
        root.join("memvault-recall").join("SKILL.md"),
        root.join("memvault-review").join("SKILL.md"),
        root.join("memvault-save").join("SKILL.md"),
        root.join("memvault-sync").join("SKILL.md"),
    ]
}

fn plan_openclaw(ctx: &InstallContext) -> Result<InstallPlan> {
    Ok(InstallPlan::new(
        "openclaw",
        "OpenClaw",
        vec![
            InstallStep::CopyTree {
                label: "安装 OpenClaw skills".into(),
                tree: EmbeddedTree::AgentSkills,
                destination_root: openclaw_skills_root(ctx),
            },
            manual(
                "注册 MCP",
                "skills 已复制到 <workspace>/skills；还须按 OpenClaw 的 MCP 客户端格式注册 memvault stdio server，并设置 MEMVAULT_AGENT_ID=openclaw",
            ),
            manual(
                "重启",
                "启动新的 OpenClaw 会话，确认四个 MemVault skills 已加载",
            ),
        ],
    ))
}

fn verify_openclaw(ctx: &InstallContext) -> VerifyResult {
    let missing: Vec<_> = openclaw_skill_files(ctx)
        .into_iter()
        .filter(|path| !path.is_file())
        .collect();
    if missing.is_empty() {
        VerifyResult::pending("skills 已安装；OpenClaw MCP 注册状态需在宿主中确认")
    } else {
        VerifyResult::missing(format!(
            "OpenClaw skills 不完整，缺少 {}",
            missing
                .iter()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        ))
    }
}

fn detect_swival(ctx: &InstallContext) -> bool {
    detect::path_has_dir(&ctx.home, ".config/swival") || command_exists("swival")
}

fn plan_swival(_ctx: &InstallContext) -> Result<InstallPlan> {
    let mut steps = Vec::new();
    if command_exists("swival") {
        steps.push(InstallStep::RunCommand {
            label: "添加 Swival skill 源".into(),
            program: "swival".into(),
            args: vec![
                "skills".into(),
                "add".into(),
                "https://github.com/dreamor/memvault".into(),
            ],
        });
    } else {
        steps.push(manual(
            "安装 Swival",
            "安装 Swival 后运行：swival skills add https://github.com/dreamor/memvault",
        ));
    }
    steps.push(manual(
        "重启",
        "启动新的 Swival 会话，确认 MemVault skills 已加载；`--global` 只把集合下载到 ~/.config/swival/library/skills，属于 staging，不会自动被 agent 加载，仍需 `swival skills add [--global] <collection>` 激活",
    ));
    Ok(InstallPlan::new("swival", "Swival", steps))
}

fn verify_swival(_ctx: &InstallContext) -> VerifyResult {
    if command_exists("swival") {
        VerifyResult::unknown("Swival 已检测到；skill 加载状态需在新会话中确认")
    } else {
        VerifyResult::missing("未检测到 swival 命令")
    }
}

fn detect_devin(ctx: &InstallContext) -> bool {
    app_data_dir(ctx, "Devin").is_dir() || detect::path_has_dir(&ctx.home, ".devin")
}

fn devin_mcp_config(ctx: &InstallContext) -> PathBuf {
    ctx.cwd.join(".devin").join("mcp_config.json")
}

fn devin_rules_path(ctx: &InstallContext) -> PathBuf {
    ctx.cwd.join(".devin").join("rules").join("memvault.md")
}

fn plan_devin(ctx: &InstallContext) -> Result<InstallPlan> {
    Ok(InstallPlan::new(
        "devin",
        "Devin",
        vec![
            InstallStep::MergeJson {
                label: "写入 Devin Local MCP 配置".into(),
                path: devin_mcp_config(ctx),
                patch: mcp_patch("mcpServers", &ctx.mcp_command(), "devin"),
                array_mode: ArrayMode::Replace,
            },
            InstallStep::CopyFile {
                label: "安装 Devin 规则".into(),
                asset: EmbeddedAsset::AgentRulesSnippet,
                destination: devin_rules_path(ctx),
            },
            manual(
                "Devin Cloud：可达的远程 MCP",
                "Customize → MCPs → New MCP 注册远程地址。127.0.0.1 在 Cloud 不可达，需要 tunnel、局域网或公网 URL；远程 MCP 用 memvault-mcp --transport sse --port 3777 的 /mcp。--transport http 是 REST/dashboard，不是 MCP transport",
            ),
            manual(
                "重启",
                "重启 Devin CLI / Devin Local，确认 memvault MCP 与规则已加载",
            ),
        ],
    ))
}

fn verify_devin(ctx: &InstallContext) -> VerifyResult {
    let config = devin_mcp_config(ctx);
    if !config.is_file() {
        return VerifyResult::missing(format!("未找到 {}", config.display()));
    }
    match read_or_empty(&config) {
        Ok(value) if value.pointer("/mcpServers/memvault").is_some() => {
            if devin_rules_path(ctx).is_file() {
                VerifyResult::pending("Devin Local MCP 与规则已安装；Cloud 仍需可达的远程 MCP URL")
            } else {
                VerifyResult::pending("Devin MCP 已配置；规则文件尚未安装")
            }
        }
        Ok(_) => VerifyResult::missing("Devin mcp_config.json 未包含 mcpServers.memvault"),
        Err(err) => VerifyResult::unknown(format!("cannot parse {}: {err:#}", config.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_context() -> InstallContext {
        InstallContext {
            home: PathBuf::from("/tmp/memvault-agents-extra-test-home"),
            cwd: PathBuf::from("/tmp/memvault-agents-extra-test-project"),
            force: false,
        }
    }

    fn temp_context() -> (tempfile::TempDir, InstallContext) {
        let dir = tempfile::tempdir().expect("tempdir");
        let cwd = dir.path().join("project");
        std::fs::create_dir_all(&cwd).expect("project dir");
        let ctx = InstallContext {
            home: dir.path().to_path_buf(),
            cwd,
            force: false,
        };
        (dir, ctx)
    }

    #[test]
    fn extra_registry_ids_are_unique() {
        let adapters = adapters();
        let mut ids: Vec<_> = adapters.iter().map(|adapter| adapter.id()).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), adapters.len());
    }

    #[test]
    fn every_extra_adapter_plans_at_least_one_step() {
        let ctx = test_context();
        for adapter in adapters() {
            let plan = adapter.plan(&ctx).expect("plan");
            assert!(!plan.steps.is_empty(), "{} has no steps", adapter.id());
        }
    }

    #[test]
    fn qwenwork_plan_copies_plugin_hooks_and_marks_gui_step_manual() {
        let ctx = test_context();
        let plan = plan_qwenwork(&ctx).expect("plan");
        assert!(plan.steps.iter().any(|step| matches!(
            step,
            InstallStep::CopyTree {
                tree: EmbeddedTree::QwenWorkPlugin,
                ..
            }
        )));
        assert!(
            plan.steps
                .iter()
                .any(|step| matches!(step, InstallStep::MergeHooks { .. }))
        );
        assert!(plan.steps.iter().any(|step| matches!(
            step,
            InstallStep::Manual { title, .. } if title.contains("连接器")
        )));
    }

    #[test]
    fn qoder_plan_uses_owned_host_hooks() {
        let ctx = test_context();
        let plan = plan_qoder(&ctx).expect("plan");
        let hook_patch = plan
            .steps
            .iter()
            .find_map(|step| match step {
                InstallStep::MergeHooks { patch, .. } => Some(patch),
                _ => None,
            })
            .expect("hook merge");
        assert_eq!(
            hook_patch["hooks"]["SessionStart"][0]["matcher"],
            "startup|resume|compact"
        );
        assert_eq!(
            hook_patch["hooks"]["Stop"][0]["hooks"][0]["_memvault"],
            true
        );
    }

    #[test]
    fn dsh_plan_always_explains_how_to_pick_a_profile_when_ambiguous() {
        let ctx = test_context();
        let plan = plan_dsh(&ctx).expect("plan");
        assert!(plan.steps.iter().any(|step| matches!(
            step,
            InstallStep::Manual { title, .. } if title.contains("profile")
        )));
        assert!(plan.steps.iter().any(|step| matches!(
            step,
            InstallStep::Manual { instructions, .. }
                if instructions.contains("@dreamor/dsh-memvault")
        )));
    }

    #[test]
    fn obsidian_plan_keeps_community_and_backend_steps_manual() {
        let ctx = test_context();
        let plan = plan_obsidian(&ctx).expect("plan");
        assert_eq!(plan.steps.len(), 3);
        assert!(
            plan.steps
                .iter()
                .all(|step| matches!(step, InstallStep::Manual { .. }))
        );
    }

    #[test]
    fn continue_plan_writes_a_project_dropin() {
        let ctx = test_context();
        let plan = plan_continue(&ctx).expect("plan");
        let (path, patch) = plan
            .steps
            .iter()
            .find_map(|step| match step {
                InstallStep::MergeJson { path, patch, .. } => Some((path, patch)),
                _ => None,
            })
            .expect("merge step");
        assert_eq!(path, &continue_dropin(&ctx));
        assert_eq!(
            patch["mcpServers"]["memvault"]["env"]["MEMVAULT_AGENT_ID"],
            "continue"
        );
        assert!(path.ends_with(".continue/mcpServers/memvault.json"));
    }

    #[test]
    fn cline_plan_prefers_the_current_cli_config() {
        let dir = tempfile::tempdir().expect("tempdir");
        let ctx = InstallContext {
            home: dir.path().to_path_buf(),
            cwd: dir.path().to_path_buf(),
            force: false,
        };
        let cli_config = dir
            .path()
            .join(".cline/data/settings/cline_mcp_settings.json");
        std::fs::create_dir_all(cli_config.parent().expect("parent")).expect("mkdir");
        std::fs::write(&cli_config, "{}").expect("write");
        assert_eq!(cline_config(&ctx), cli_config);
    }

    #[test]
    fn openclaw_plan_copies_skills_and_keeps_mcp_manual() {
        let ctx = test_context();
        let plan = plan_openclaw(&ctx).expect("plan");
        assert!(plan.steps.iter().any(|step| matches!(
            step,
            InstallStep::CopyTree {
                tree: EmbeddedTree::AgentSkills,
                ..
            }
        )));
        assert!(plan.steps.iter().any(|step| matches!(
            step,
            InstallStep::Manual { title, .. } if title.contains("MCP")
        )));
    }

    #[test]
    fn devin_plan_writes_local_mcp_and_rules() {
        let ctx = test_context();
        let plan = plan_devin(&ctx).expect("plan");
        assert!(plan.steps.iter().any(|step| matches!(
            step,
            InstallStep::MergeJson { path, .. } if path == &devin_mcp_config(&ctx)
        )));
        assert!(plan.steps.iter().any(|step| matches!(
            step,
            InstallStep::CopyFile {
                asset: EmbeddedAsset::AgentRulesSnippet,
                destination,
                ..
            } if destination == &devin_rules_path(&ctx)
        )));
    }

    #[test]
    fn file_based_plans_apply_and_verify() {
        let dir = tempfile::tempdir().expect("tempdir");
        let ctx = InstallContext {
            home: dir.path().to_path_buf(),
            cwd: dir.path().to_path_buf(),
            force: false,
        };

        let continue_plan = plan_continue(&ctx).expect("continue plan");
        let continue_report =
            crate::agents::apply::apply_plan(&continue_plan, false, false).expect("apply continue");
        assert!(continue_report.failed.is_empty());
        assert_eq!(verify_continue(&ctx).status, "ok");

        let openclaw_plan = plan_openclaw(&ctx).expect("openclaw plan");
        let openclaw_report =
            crate::agents::apply::apply_plan(&openclaw_plan, false, false).expect("apply openclaw");
        assert!(openclaw_report.failed.is_empty());
        assert_eq!(verify_openclaw(&ctx).status, "pending");

        let devin_plan = plan_devin(&ctx).expect("devin plan");
        let devin_report =
            crate::agents::apply::apply_plan(&devin_plan, false, false).expect("apply devin");
        assert!(devin_report.failed.is_empty());
        assert_eq!(verify_devin(&ctx).status, "pending");
    }

    #[test]
    fn qwenwork_and_qoder_plans_apply_and_verify() {
        let (_dir, ctx) = temp_context();

        assert_eq!(verify_qwenwork(&ctx).status, "missing");
        let qwenwork_plan = plan_qwenwork(&ctx).expect("qwenwork plan");
        let qwenwork_report =
            crate::agents::apply::apply_plan(&qwenwork_plan, false, false).expect("apply qwenwork");
        assert!(qwenwork_report.failed.is_empty(), "{qwenwork_report:?}");
        assert_eq!(verify_qwenwork(&ctx).status, "pending");

        assert_eq!(verify_qoder(&ctx).status, "missing");
        let qoder_plan = plan_qoder(&ctx).expect("qoder plan");
        let qoder_report =
            crate::agents::apply::apply_plan(&qoder_plan, false, false).expect("apply qoder");
        assert!(qoder_report.failed.is_empty(), "{qoder_report:?}");
        assert_eq!(verify_qoder(&ctx).status, "pending");
    }

    #[test]
    fn continue_verify_uses_dropin_then_yaml_fallback() {
        let (_dir, ctx) = temp_context();
        assert_eq!(verify_continue(&ctx).status, "missing");

        let yaml = continue_config(&ctx);
        std::fs::create_dir_all(yaml.parent().expect("parent")).expect("mkdir");
        std::fs::write(&yaml, "mcpServers:\n  - name: memvault\n").expect("write yaml");
        assert_eq!(verify_continue(&ctx).status, "ok");

        let dropin = continue_dropin(&ctx);
        std::fs::create_dir_all(dropin.parent().expect("parent")).expect("mkdir");
        std::fs::write(
            &dropin,
            serde_json::json!({"mcpServers": {"memvault": {"command": "memvault-mcp"}}})
                .to_string(),
        )
        .expect("write dropin");
        assert_eq!(verify_continue(&ctx).status, "ok");
    }

    #[test]
    fn zed_and_cline_verify_their_real_config_locations() {
        let (_dir, ctx) = temp_context();
        assert_eq!(verify_zed(&ctx).status, "missing");
        let zed = zed_settings(&ctx);
        std::fs::create_dir_all(zed.parent().expect("parent")).expect("mkdir");
        std::fs::write(
            &zed,
            serde_json::json!({
                "context_servers": {"memvault": {"command": "memvault-mcp"}}
            })
            .to_string(),
        )
        .expect("write zed");
        assert_eq!(verify_zed(&ctx).status, "ok");

        assert_eq!(verify_cline(&ctx).status, "missing");
        let cline = cline_config(&ctx);
        std::fs::create_dir_all(cline.parent().expect("parent")).expect("mkdir");
        std::fs::write(
            &cline,
            serde_json::json!({"mcpServers": {"memvault": {"command": "memvault-mcp"}}})
                .to_string(),
        )
        .expect("write cline");
        assert_eq!(verify_cline(&ctx).status, "ok");
    }

    #[test]
    fn devin_verify_distinguishes_malformed_missing_and_installed() {
        let (_dir, ctx) = temp_context();
        assert_eq!(verify_devin(&ctx).status, "missing");

        let config = devin_mcp_config(&ctx);
        std::fs::create_dir_all(config.parent().expect("parent")).expect("mkdir");
        std::fs::write(&config, "{not json").expect("write malformed");
        assert_eq!(verify_devin(&ctx).status, "unknown");

        std::fs::write(
            &config,
            serde_json::json!({"mcpServers": {"memvault": {"command": "memvault-mcp"}}})
                .to_string(),
        )
        .expect("write config");
        let without_rules = verify_devin(&ctx);
        assert_eq!(without_rules.status, "pending");
        assert!(without_rules.detail.contains("规则文件尚未安装"));

        let rules = devin_rules_path(&ctx);
        std::fs::create_dir_all(rules.parent().expect("parent")).expect("mkdir");
        std::fs::write(rules, "rule").expect("write rule");
        assert_eq!(verify_devin(&ctx).status, "pending");
    }

    #[test]
    fn openclaw_verify_reports_each_missing_skill() {
        let (_dir, ctx) = temp_context();
        let missing = verify_openclaw(&ctx);
        assert_eq!(missing.status, "missing");
        assert!(missing.detail.contains("memvault-recall"));

        for path in openclaw_skill_files(&ctx) {
            std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
            std::fs::write(path, "skill").expect("write skill");
        }
        assert_eq!(verify_openclaw(&ctx).status, "pending");
    }

    #[test]
    fn owned_hook_detection_only_accepts_memvault_groups() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("settings.json");
        std::fs::write(
            &path,
            r#"{"hooks":{"SessionStart":[{"hooks":[{"type":"command","_memvault":true}]}]}}"#,
        )
        .expect("write");
        assert!(has_owned_hook(&path, "SessionStart"));
        std::fs::write(
            &path,
            r#"{"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"other"}]}]}}"#,
        )
        .expect("write");
        assert!(!has_owned_hook(&path, "SessionStart"));
    }
}
