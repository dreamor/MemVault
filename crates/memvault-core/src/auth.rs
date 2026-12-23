use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tracing::{info, warn};

use crate::error::{MemVaultError, Result};
use crate::models::AgentProfile;

/// Which tools require an authenticated agent identity when at least one API
/// key is registered.
///
/// `All` is the fail-closed default: once a deployment has any key, every
/// memory call must name a registered agent and prove the key. `Writes` is the
/// explicit opt-in for deployments that treat the key as a write credential
/// only; read-only tools then remain available without it. `Producer` is the
/// capability-scoped mode: ordinary reads and writes stay keyless, while a
/// `fact_write=resolve` call still has to prove the registered producer key.
/// A key that *is* presented is validated in every scope, so `Producer` cannot
/// be used to send a wrong credential and have it silently ignored.
///
/// This policy is about *identity*, not read confidentiality: once a router is
/// in `All` mode, omitting `agent_id` is not an "anonymous read" escape hatch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AuthScope {
    #[default]
    All,
    Writes,
    Producer,
}

impl AuthScope {
    /// Parse `MEMVAULT_AUTH_SCOPE`. Unknown values warn and fall back to
    /// `All`, because silently downgrading auth would be the wrong failure
    /// direction.
    pub fn from_env() -> Self {
        match std::env::var("MEMVAULT_AUTH_SCOPE") {
            Ok(value) => match Self::parse(&value) {
                Some(scope) => scope,
                None => {
                    warn!(value, "unknown MEMVAULT_AUTH_SCOPE; falling back to 'all'");
                    Self::All
                }
            },
            Err(_) => Self::All,
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "" | "all" => Some(Self::All),
            "writes" | "write" => Some(Self::Writes),
            "producer" | "fact" => Some(Self::Producer),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Writes => "writes",
            Self::Producer => "producer",
        }
    }
}

/// Credentials provided by an MCP client to authenticate as an agent.
///
/// - `agent_id`: The agent's unique identifier (e.g. "claude-desktop").
/// - `api_key`: The secret key configured for this agent in `agents.yaml`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentCredentials {
    pub agent_id: String,
    pub api_key: String,
}

impl AgentCredentials {
    pub fn new(agent_id: impl Into<String>, api_key: impl Into<String>) -> Self {
        Self {
            agent_id: agent_id.into(),
            api_key: api_key.into(),
        }
    }
}

/// Agent authentication store.
///
/// Holds a map of agent_id → hashed API key. Agents that have a registered
/// key must provide matching credentials on every tool call. Agents without
/// a registered key are unauthenticated and receive the "default" profile.
///
/// This is a **local-first** auth model — it prevents MCP client
/// impersonation over stdio/SSE/REST, but does not protect against
/// direct database access on the same machine.
#[derive(Debug, Clone)]
pub struct AgentAuth {
    /// (agent_id, hex-encoded SHA-256 of api_key)
    keys: Vec<(String, String)>,
}

impl AgentAuth {
    /// Create an empty auth store — all agents are unauthenticated.
    pub fn empty() -> Self {
        Self { keys: Vec::new() }
    }

    /// Register an agent's API key.
    ///
    /// The key is hashed with SHA-256 and stored as a hex string.
    pub fn register(&mut self, agent_id: &str, api_key: &str) {
        let hash = hash_key(api_key);
        info!(agent_id, "agent registered with API key");
        // Remove any previous entry for this agent, then add the new one
        self.keys.retain(|(id, _)| id != agent_id);
        self.keys.push((agent_id.to_string(), hash));
    }

    /// Build from an iterator of (agent_id, optional_api_key) pairs.
    ///
    /// Agents whose api_key is `None` are skipped (unauthenticated).
    pub fn from_profiles<'a>(profiles: impl IntoIterator<Item = &'a AgentProfile>) -> Self {
        let mut auth = Self::empty();
        for p in profiles {
            if let Some(ref key) = p.api_key {
                auth.register(&p.id, key);
            }
        }
        auth
    }

    /// Build auth from profiles whose `api_key` values are **already hashed**
    /// (e.g. a registry normalized by `MemoryRouter::with_registry`, which
    /// hashes keys in place before constructing the auth store). Values are
    /// stored as-is — no second hash, or keyed agents would never authenticate
    /// against their configured plaintext key.
    pub fn from_hashed_profiles<'a>(profiles: impl IntoIterator<Item = &'a AgentProfile>) -> Self {
        let mut auth = Self::empty();
        for p in profiles {
            if let Some(ref key) = p.api_key {
                auth.keys.push((p.id.clone(), key.clone()));
            }
        }
        auth
    }

    /// Authenticate an agent.
    ///
    /// Returns `Ok(())` if:
    /// - The agent has no registered key (unauthenticated mode allowed), OR
    /// - The agent has a registered key and the credentials match.
    ///
    /// Returns `Err` if:
    /// - The agent has a registered key but no credentials were provided, OR
    /// - The agent has a registered key and the credentials don't match.
    pub fn authenticate(&self, agent_id: &str, creds: Option<&AgentCredentials>) -> Result<()> {
        // Check if this agent has a registered key
        let stored_hash = match self.keys.iter().find(|(id, _)| id == agent_id) {
            Some((_, hash)) => hash,
            None => {
                // No key registered for this agent — unauthenticated mode
                return Ok(());
            }
        };

        // Agent requires authentication
        let provided = creds.ok_or_else(|| {
            MemVaultError::Auth(format!(
                "agent '{}' requires api_key but none was provided",
                agent_id
            ))
        })?;

        if provided.agent_id != agent_id {
            return Err(MemVaultError::Auth(format!(
                "agent_id mismatch: credentials are for '{}' but request is for '{}'",
                provided.agent_id, agent_id
            )));
        }

        let provided_hash = hash_key(&provided.api_key);

        // Constant-time comparison to avoid leaking timing information about
        // where the hashes diverge (defense in depth; the practical attack
        // surface here is already small since we compare hashes, not raw keys).
        if stored_hash
            .as_bytes()
            .ct_eq(provided_hash.as_bytes())
            .into()
        {
            Ok(())
        } else {
            Err(MemVaultError::Auth(format!(
                "invalid api_key for agent '{}'",
                agent_id
            )))
        }
    }

    /// Check if an agent has a registered key (requires authentication).
    pub fn requires_auth(&self, agent_id: &str) -> bool {
        self.keys.iter().any(|(id, _)| id == agent_id)
    }

    /// Number of registered agents.
    pub fn registered_count(&self) -> usize {
        self.keys.len()
    }
}

/// Hash an API key with SHA-256, returning a hex-encoded string.
/// Human-only review mode (`MEMVAULT_REVIEW_HUMAN_ONLY`, default **off**).
///
/// The review gate's actor problem: `MemoryRouter::authenticate_admin`
/// accepts any registered agent holding its own key, so the agent that wrote
/// a draft can also approve it — authenticating the producer is not a second
/// actor. With this flag on, the agent-facing MCP review verbs (approve /
/// edit / reject, revert_approval) refuse outright and point at the human
/// surfaces (the dashboard and the interactive CLI). Proposing edits and
/// listing the inbox stay available to agents. Read once at server startup.
pub fn review_human_only() -> bool {
    crate::env_file::parse_bool(&std::env::var("MEMVAULT_REVIEW_HUMAN_ONLY").unwrap_or_default())
        .unwrap_or(false)
}

/// Shared refusal text for the agent-facing review verbs under human-only
/// mode, so MCP and the proxy point at the same human surfaces.
pub const HUMAN_ONLY_REVIEW_REFUSAL: &str = "MEMVAULT_REVIEW_HUMAN_ONLY=1: review decisions are \
     reserved for the human surfaces — the dashboard (http://127.0.0.1:3777) or `memvault-cli \
     review`. Agents may still propose edits (propose_memory_edit) and list the inbox.";

pub fn hash_key(key: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(key.as_bytes());
    hex::encode(hasher.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_hash_key_deterministic() {
        let h1 = hash_key("my-secret-key");
        let h2 = hash_key("my-secret-key");
        assert_eq!(h1, h2);
        assert_eq!(h1.len(), 64); // SHA-256 hex = 64 chars
    }

    #[test]
    fn test_hash_key_different() {
        let h1 = hash_key("key-a");
        let h2 = hash_key("key-b");
        assert_ne!(h1, h2);
    }

    #[test]
    fn test_authenticate_no_key_registered() {
        let auth = AgentAuth::empty();
        // No key registered → any agent_id passes
        assert!(auth.authenticate("unknown-agent", None).is_ok());
    }

    #[test]
    fn test_authenticate_with_valid_key() {
        let mut auth = AgentAuth::empty();
        auth.register("claude-desktop", "sk-secret");

        let creds = AgentCredentials::new("claude-desktop", "sk-secret");
        assert!(auth.authenticate("claude-desktop", Some(&creds)).is_ok());
    }

    #[test]
    fn test_authenticate_with_wrong_key() {
        let mut auth = AgentAuth::empty();
        auth.register("claude-desktop", "sk-secret");

        let creds = AgentCredentials::new("claude-desktop", "sk-wrong");
        let result = auth.authenticate("claude-desktop", Some(&creds));
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("invalid api_key"));
    }

    #[test]
    fn test_authenticate_missing_key_when_required() {
        let mut auth = AgentAuth::empty();
        auth.register("claude-desktop", "sk-secret");

        let result = auth.authenticate("claude-desktop", None);
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("requires api_key"));
    }

    #[test]
    fn test_authenticate_agent_id_mismatch() {
        let mut auth = AgentAuth::empty();
        auth.register("claude-desktop", "sk-secret");

        let creds = AgentCredentials::new("claude-code", "sk-secret");
        let result = auth.authenticate("claude-desktop", Some(&creds));
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("agent_id mismatch")
        );
    }

    #[test]
    fn test_from_profiles() {
        use crate::models::InjectRules;

        let profiles = vec![
            AgentProfile {
                id: "agent-a".into(),
                agent_type: "coding-assistant".into(),
                description: "".into(),
                inject_rules: InjectRules::default(),
                api_key: Some("key-a".into()),
                inject_channel: None,
            },
            AgentProfile {
                id: "agent-b".into(),
                agent_type: "assistant".into(),
                description: "".into(),
                inject_rules: InjectRules::default(),
                api_key: None, // no key → unauthenticated
                inject_channel: None,
            },
        ];

        let auth = AgentAuth::from_profiles(&profiles);
        assert_eq!(auth.registered_count(), 1);
        assert!(auth.requires_auth("agent-a"));
        assert!(!auth.requires_auth("agent-b"));
    }

    #[test]
    fn test_register_overwrites() {
        let mut auth = AgentAuth::empty();
        auth.register("agent", "key-v1");
        auth.register("agent", "key-v2");

        assert!(
            auth.authenticate("agent", Some(&AgentCredentials::new("agent", "key-v2")))
                .is_ok()
        );
        assert!(
            auth.authenticate("agent", Some(&AgentCredentials::new("agent", "key-v1")))
                .is_err()
        );
    }

    #[test]
    fn test_requires_auth() {
        let mut auth = AgentAuth::empty();
        assert!(!auth.requires_auth("anyone"));

        auth.register("secured", "key");
        assert!(auth.requires_auth("secured"));
        assert!(!auth.requires_auth("other"));
    }

    #[test]
    fn test_parse_auth_scope_accepts_documented_aliases_and_rejects_unknown() {
        assert_eq!(AuthScope::parse("all"), Some(AuthScope::All));
        assert_eq!(AuthScope::parse(" Writes "), Some(AuthScope::Writes));
        assert_eq!(AuthScope::parse("producer"), Some(AuthScope::Producer));
        assert_eq!(AuthScope::parse("fact"), Some(AuthScope::Producer));
        assert_eq!(AuthScope::parse("everything"), None);
        assert_eq!(AuthScope::All.as_str(), "all");
        assert_eq!(AuthScope::Writes.as_str(), "writes");
        assert_eq!(AuthScope::Producer.as_str(), "producer");
    }
}
