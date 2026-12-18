/// Embedded integration assets.
///
/// These copies live inside the CLI crate so `cargo install memvault-cli`
/// ships them. `scripts/check-agent-assets.sh` keeps them in sync with the
/// canonical files in the repository.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmbeddedAsset {
    OpenCodePlugin,
    OpenCodePluginPackage,
    OpenCodeReviewCommand,
    OpenCodeSaveCommand,
    AgentRulesSnippet,
}

impl EmbeddedAsset {
    pub fn bytes(self) -> &'static [u8] {
        match self {
            Self::OpenCodePlugin => {
                include_bytes!("../../assets/agents/opencode/plugins/memvault/index.js")
            }
            Self::OpenCodePluginPackage => {
                include_bytes!("../../assets/agents/opencode/plugins/memvault/package.json")
            }
            Self::OpenCodeReviewCommand => {
                include_bytes!("../../assets/agents/opencode/command/memvault-review.md")
            }
            Self::OpenCodeSaveCommand => {
                include_bytes!("../../assets/agents/opencode/command/memvault-save.md")
            }
            Self::AgentRulesSnippet => {
                include_bytes!("../../assets/agents/shared/agents-snippet.md")
            }
        }
    }

    pub fn source_path(self) -> &'static str {
        match self {
            Self::OpenCodePlugin => "integrations/opencode/plugins/memvault/index.js",
            Self::OpenCodePluginPackage => "integrations/opencode/plugins/memvault/package.json",
            Self::OpenCodeReviewCommand => "integrations/opencode/command/memvault-review.md",
            Self::OpenCodeSaveCommand => "integrations/opencode/command/memvault-save.md",
            Self::AgentRulesSnippet => "integrations/rules/agents-snippet.md",
        }
    }
}

/// One file in an embedded directory tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EmbeddedFile {
    /// Path relative to the destination root.
    pub path: &'static str,
    /// Canonical repository path, used in plan output and drift checks.
    pub source_path: &'static str,
    pub bytes: &'static [u8],
    /// Whether POSIX hosts should mark the installed file executable.
    pub executable: bool,
}

/// Directory trees that can be copied by one install step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmbeddedTree {
    SharedHooks,
    QwenWorkPlugin,
    AgentSkills,
}

impl EmbeddedTree {
    pub fn source_root(self) -> &'static str {
        match self {
            Self::SharedHooks => "plugins/memvault/hooks",
            Self::QwenWorkPlugin => "integrations/qwenwork/plugin",
            Self::AgentSkills => "plugins/memvault/skills",
        }
    }

    pub fn files(self) -> &'static [EmbeddedFile] {
        match self {
            Self::SharedHooks => SHARED_HOOKS,
            Self::QwenWorkPlugin => QWENWORK_PLUGIN,
            Self::AgentSkills => AGENT_SKILLS,
        }
    }
}

macro_rules! embedded_file {
    ($path:literal, $source:literal, $bytes:expr, $executable:literal) => {
        EmbeddedFile {
            path: $path,
            source_path: $source,
            bytes: $bytes,
            executable: $executable,
        }
    };
}

pub const SHARED_HOOKS: &[EmbeddedFile] = &[
    embedded_file!(
        "action-hook.sh",
        "plugins/memvault/hooks/action-hook.sh",
        include_bytes!("../../assets/agents/shared/hooks/action-hook.sh"),
        true
    ),
    embedded_file!(
        "lib.sh",
        "plugins/memvault/hooks/lib.sh",
        include_bytes!("../../assets/agents/shared/hooks/lib.sh"),
        true
    ),
    embedded_file!(
        "session-start.sh",
        "plugins/memvault/hooks/session-start.sh",
        include_bytes!("../../assets/agents/shared/hooks/session-start.sh"),
        true
    ),
    embedded_file!(
        "ensure-server.sh",
        "plugins/memvault/hooks/ensure-server.sh",
        include_bytes!("../../assets/agents/shared/hooks/ensure-server.sh"),
        true
    ),
    embedded_file!(
        "session-extract.sh",
        "plugins/memvault/hooks/session-extract.sh",
        include_bytes!("../../assets/agents/shared/hooks/session-extract.sh"),
        true
    ),
    embedded_file!(
        "session-outcome.sh",
        "plugins/memvault/hooks/session-outcome.sh",
        include_bytes!("../../assets/agents/shared/hooks/session-outcome.sh"),
        true
    ),
    embedded_file!(
        "session-compliance-end.sh",
        "plugins/memvault/hooks/session-compliance-end.sh",
        include_bytes!("../../assets/agents/shared/hooks/session-compliance-end.sh"),
        true
    ),
];

pub const QWENWORK_PLUGIN: &[EmbeddedFile] = &[
    embedded_file!(
        ".claude-plugin/plugin.json",
        "integrations/qwenwork/plugin/.claude-plugin/plugin.json",
        include_bytes!("../../assets/agents/qwenwork/plugin/.claude-plugin/plugin.json"),
        false
    ),
    embedded_file!(
        ".mcp.json",
        "integrations/qwenwork/plugin/.mcp.json",
        include_bytes!("../../assets/agents/qwenwork/plugin/.mcp.json"),
        false
    ),
    embedded_file!(
        ".qwenwork-plugin/plugin.json",
        "integrations/qwenwork/plugin/.qwenwork-plugin/plugin.json",
        include_bytes!("../../assets/agents/qwenwork/plugin/.qwenwork-plugin/plugin.json"),
        false
    ),
    embedded_file!(
        "assets/memvault-logo.png",
        "integrations/qwenwork/plugin/assets/memvault-logo.png",
        include_bytes!("../../assets/agents/qwenwork/plugin/assets/memvault-logo.png"),
        false
    ),
    embedded_file!(
        "bin/memvault-mcp-launcher",
        "integrations/qwenwork/plugin/bin/memvault-mcp-launcher",
        include_bytes!("../../assets/agents/qwenwork/plugin/bin/memvault-mcp-launcher"),
        true
    ),
    embedded_file!(
        "commands/memvault-doctor.md",
        "integrations/qwenwork/plugin/commands/memvault-doctor.md",
        include_bytes!("../../assets/agents/qwenwork/plugin/commands/memvault-doctor.md"),
        false
    ),
    embedded_file!(
        "commands/memvault-review.md",
        "integrations/qwenwork/plugin/commands/memvault-review.md",
        include_bytes!("../../assets/agents/qwenwork/plugin/commands/memvault-review.md"),
        false
    ),
    embedded_file!(
        "commands/memvault-save.md",
        "integrations/qwenwork/plugin/commands/memvault-save.md",
        include_bytes!("../../assets/agents/qwenwork/plugin/commands/memvault-save.md"),
        false
    ),
    embedded_file!(
        "commands/memvault-sync.md",
        "integrations/qwenwork/plugin/commands/memvault-sync.md",
        include_bytes!("../../assets/agents/qwenwork/plugin/commands/memvault-sync.md"),
        false
    ),
    embedded_file!(
        "hooks/ensure-server.sh",
        "integrations/qwenwork/plugin/hooks/ensure-server.sh",
        include_bytes!("../../assets/agents/qwenwork/plugin/hooks/ensure-server.sh"),
        true
    ),
    embedded_file!(
        "hooks/hooks.json",
        "integrations/qwenwork/plugin/hooks/hooks.json",
        include_bytes!("../../assets/agents/qwenwork/plugin/hooks/hooks.json"),
        false
    ),
    embedded_file!(
        "hooks/lib.sh",
        "integrations/qwenwork/plugin/hooks/lib.sh",
        include_bytes!("../../assets/agents/qwenwork/plugin/hooks/lib.sh"),
        true
    ),
    embedded_file!(
        "hooks/session-compliance-end.sh",
        "integrations/qwenwork/plugin/hooks/session-compliance-end.sh",
        include_bytes!("../../assets/agents/qwenwork/plugin/hooks/session-compliance-end.sh"),
        true
    ),
    embedded_file!(
        "hooks/session-extract.sh",
        "integrations/qwenwork/plugin/hooks/session-extract.sh",
        include_bytes!("../../assets/agents/qwenwork/plugin/hooks/session-extract.sh"),
        true
    ),
    embedded_file!(
        "hooks/action-hook.sh",
        "integrations/qwenwork/plugin/hooks/action-hook.sh",
        include_bytes!("../../assets/agents/qwenwork/plugin/hooks/action-hook.sh"),
        true
    ),
    embedded_file!(
        "hooks/session-outcome.sh",
        "integrations/qwenwork/plugin/hooks/session-outcome.sh",
        include_bytes!("../../assets/agents/qwenwork/plugin/hooks/session-outcome.sh"),
        true
    ),
    embedded_file!(
        "hooks/session-start.sh",
        "integrations/qwenwork/plugin/hooks/session-start.sh",
        include_bytes!("../../assets/agents/qwenwork/plugin/hooks/session-start.sh"),
        true
    ),
    embedded_file!(
        "skills/memvault-recall/SKILL.md",
        "integrations/qwenwork/plugin/skills/memvault-recall/SKILL.md",
        include_bytes!("../../assets/agents/qwenwork/plugin/skills/memvault-recall/SKILL.md"),
        false
    ),
    embedded_file!(
        "skills/memvault-review/SKILL.md",
        "integrations/qwenwork/plugin/skills/memvault-review/SKILL.md",
        include_bytes!("../../assets/agents/qwenwork/plugin/skills/memvault-review/SKILL.md"),
        false
    ),
    embedded_file!(
        "skills/memvault-save/SKILL.md",
        "integrations/qwenwork/plugin/skills/memvault-save/SKILL.md",
        include_bytes!("../../assets/agents/qwenwork/plugin/skills/memvault-save/SKILL.md"),
        false
    ),
    embedded_file!(
        "skills/memvault-sync/SKILL.md",
        "integrations/qwenwork/plugin/skills/memvault-sync/SKILL.md",
        include_bytes!("../../assets/agents/qwenwork/plugin/skills/memvault-sync/SKILL.md"),
        false
    ),
];

pub const AGENT_SKILLS: &[EmbeddedFile] = &[
    embedded_file!(
        "memvault-recall/SKILL.md",
        "plugins/memvault/skills/memvault-recall/SKILL.md",
        include_bytes!("../../assets/agents/shared/skills/memvault-recall/SKILL.md"),
        false
    ),
    embedded_file!(
        "memvault-review/SKILL.md",
        "plugins/memvault/skills/memvault-review/SKILL.md",
        include_bytes!("../../assets/agents/shared/skills/memvault-review/SKILL.md"),
        false
    ),
    embedded_file!(
        "memvault-save/SKILL.md",
        "plugins/memvault/skills/memvault-save/SKILL.md",
        include_bytes!("../../assets/agents/shared/skills/memvault-save/SKILL.md"),
        false
    ),
    embedded_file!(
        "memvault-sync/SKILL.md",
        "plugins/memvault/skills/memvault-sync/SKILL.md",
        include_bytes!("../../assets/agents/shared/skills/memvault-sync/SKILL.md"),
        false
    ),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_embedded_asset_is_non_empty() {
        for asset in [
            EmbeddedAsset::OpenCodePlugin,
            EmbeddedAsset::OpenCodePluginPackage,
            EmbeddedAsset::OpenCodeReviewCommand,
            EmbeddedAsset::OpenCodeSaveCommand,
            EmbeddedAsset::AgentRulesSnippet,
        ] {
            assert!(
                !asset.bytes().is_empty(),
                "{} is empty",
                asset.source_path()
            );
            assert!(asset.source_path().starts_with("integrations/"));
        }
    }

    #[test]
    fn every_tree_file_has_a_relative_path_and_content() {
        for tree in [
            EmbeddedTree::SharedHooks,
            EmbeddedTree::QwenWorkPlugin,
            EmbeddedTree::AgentSkills,
        ] {
            assert!(!tree.files().is_empty(), "{} is empty", tree.source_root());
            for file in tree.files() {
                assert!(!file.bytes.is_empty(), "{} is empty", file.source_path);
                assert!(
                    !file.path.starts_with('/'),
                    "{} must be relative",
                    file.path
                );
                assert!(file.source_path.starts_with(tree.source_root()));
            }
        }
    }
}
