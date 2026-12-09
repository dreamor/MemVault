use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use chrono::Utc;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct InstallState {
    #[serde(default)]
    pub agents: BTreeMap<String, AgentState>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentState {
    pub installed_at: String,
    pub steps: Vec<String>,
}

pub fn state_path(home: &Path) -> PathBuf {
    home.join(".memvault").join("agents-state.json")
}

pub fn load(home: &Path) -> InstallState {
    let path = state_path(home);
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

pub fn is_installed(home: &Path, agent_id: &str) -> bool {
    load(home).agents.contains_key(agent_id)
}

pub fn record(home: &Path, agent_id: &str, steps: &[String]) -> Result<()> {
    let path = state_path(home);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("cannot create {}", parent.display()))?;
    }
    let mut state = load(home);
    state.agents.insert(
        agent_id.to_string(),
        AgentState {
            installed_at: Utc::now().to_rfc3339(),
            steps: steps.to_vec(),
        },
    );
    let mut text = serde_json::to_string_pretty(&state)?;
    text.push('\n');
    std::fs::write(&path, text).with_context(|| format!("cannot write {}", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_and_reads_back_install_state() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert!(!is_installed(dir.path(), "codex"));
        record(dir.path(), "codex", &["plugin installed".into()]).expect("record");
        assert!(is_installed(dir.path(), "codex"));
        let state = load(dir.path());
        assert_eq!(state.agents["codex"].steps, vec!["plugin installed"]);
    }

    #[test]
    fn malformed_state_is_treated_as_empty() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = state_path(dir.path());
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(path, "{not json").expect("write");
        assert!(load(dir.path()).agents.is_empty());
    }
}
