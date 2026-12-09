use std::fmt::Write as _;
use std::path::PathBuf;

use serde_json::Value;

use super::assets::{EmbeddedAsset, EmbeddedTree};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArrayMode {
    Replace,
    AppendUnique,
}

/// A single declarative install action. Planning never mutates the filesystem;
/// only `apply_plan` executes these steps.
#[derive(Debug, Clone, PartialEq)]
pub enum InstallStep {
    CopyFile {
        label: String,
        asset: EmbeddedAsset,
        destination: PathBuf,
    },
    CopyTree {
        label: String,
        tree: EmbeddedTree,
        destination_root: PathBuf,
    },
    MergeJson {
        label: String,
        path: PathBuf,
        patch: Value,
        array_mode: ArrayMode,
    },
    MergeHooks {
        label: String,
        path: PathBuf,
        patch: Value,
    },
    RunCommand {
        label: String,
        program: String,
        args: Vec<String>,
    },
    Manual {
        title: String,
        instructions: String,
    },
}

/// Everything one agent needs, prepared before the user confirms anything.
#[derive(Debug, Clone)]
pub struct InstallPlan {
    pub agent_id: &'static str,
    pub agent_name: &'static str,
    pub steps: Vec<InstallStep>,
}

impl InstallPlan {
    pub fn new(agent_id: &'static str, agent_name: &'static str, steps: Vec<InstallStep>) -> Self {
        Self {
            agent_id,
            agent_name,
            steps,
        }
    }

    /// Human-readable plan used by the confirmation screen.
    pub fn render(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "\n  {}", self.agent_name);
        for step in &self.steps {
            match step {
                InstallStep::CopyFile {
                    label,
                    asset,
                    destination,
                } => {
                    let _ = writeln!(
                        out,
                        "    - {label}: {} -> {}",
                        asset.source_path(),
                        destination.display()
                    );
                }
                InstallStep::CopyTree {
                    label,
                    tree,
                    destination_root,
                } => {
                    let _ = writeln!(
                        out,
                        "    - {label}: {} -> {}",
                        tree.source_root(),
                        destination_root.display()
                    );
                }
                InstallStep::MergeJson { label, path, .. } => {
                    let _ = writeln!(out, "    - {label}: {}", path.display());
                }
                InstallStep::MergeHooks { label, path, .. } => {
                    let _ = writeln!(out, "    - {label}: {}", path.display());
                }
                InstallStep::RunCommand {
                    label,
                    program,
                    args,
                } => {
                    let _ = writeln!(out, "    - {label}: {} {}", program, args.join(" "));
                }
                InstallStep::Manual {
                    title,
                    instructions,
                } => {
                    let _ = writeln!(out, "    - 手动 / {title}: {instructions}");
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_includes_commands_and_manual_steps() {
        let plan = InstallPlan::new(
            "codex",
            "Codex CLI",
            vec![
                InstallStep::CopyFile {
                    label: "copy plugin".into(),
                    asset: EmbeddedAsset::OpenCodePlugin,
                    destination: PathBuf::from("/tmp/plugin.mjs"),
                },
                InstallStep::MergeJson {
                    label: "merge config".into(),
                    path: PathBuf::from("/tmp/config.json"),
                    patch: serde_json::json!({ "mcpServers": {} }),
                    array_mode: ArrayMode::Replace,
                },
                InstallStep::CopyTree {
                    label: "copy hooks".into(),
                    tree: EmbeddedTree::SharedHooks,
                    destination_root: PathBuf::from("/tmp/hooks"),
                },
                InstallStep::MergeHooks {
                    label: "merge hooks".into(),
                    path: PathBuf::from("/tmp/settings.json"),
                    patch: serde_json::json!({ "hooks": {} }),
                },
                InstallStep::RunCommand {
                    label: "install plugin".into(),
                    program: "codex".into(),
                    args: vec!["plugin".into(), "add".into(), "memvault@memvault".into()],
                },
                InstallStep::Manual {
                    title: "信任 Hook".into(),
                    instructions: "打开 /hooks".into(),
                },
            ],
        );
        let rendered = plan.render();
        assert!(rendered.contains("/tmp/plugin.mjs"));
        assert!(rendered.contains("/tmp/config.json"));
        assert!(rendered.contains("codex plugin add memvault@memvault"));
        assert!(rendered.contains("打开 /hooks"));
        assert!(rendered.contains("/tmp/hooks"));
        assert!(rendered.contains("/tmp/settings.json"));
    }
}
