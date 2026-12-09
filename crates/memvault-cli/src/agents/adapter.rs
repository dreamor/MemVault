use std::path::PathBuf;

use anyhow::Result;

use super::plan::InstallPlan;

/// How much of an agent integration can be automated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Automation {
    Auto,
    Partial,
    Manual,
}

impl Automation {
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Partial => "partial",
            Self::Manual => "manual",
        }
    }
}

/// Read-only context shared by detection, planning and verification.
#[derive(Debug, Clone)]
pub struct InstallContext {
    pub home: PathBuf,
    pub cwd: PathBuf,
    pub force: bool,
}

impl InstallContext {
    pub fn mcp_command(&self) -> String {
        super::detect::resolve_binary("memvault-mcp")
            .unwrap_or_else(|| PathBuf::from("memvault-mcp"))
            .display()
            .to_string()
    }
}

/// Result of a host-specific verification probe.
#[derive(Debug, Clone, serde::Serialize)]
pub struct VerifyResult {
    pub status: &'static str,
    pub detail: String,
}

impl VerifyResult {
    pub fn ok(detail: impl Into<String>) -> Self {
        Self {
            status: "ok",
            detail: detail.into(),
        }
    }

    pub fn pending(detail: impl Into<String>) -> Self {
        Self {
            status: "pending",
            detail: detail.into(),
        }
    }

    pub fn missing(detail: impl Into<String>) -> Self {
        Self {
            status: "missing",
            detail: detail.into(),
        }
    }

    pub fn unknown(detail: impl Into<String>) -> Self {
        Self {
            status: "unknown",
            detail: detail.into(),
        }
    }
}

/// One agent integration in the static registry.
#[derive(Clone)]
pub struct Adapter {
    id: &'static str,
    name: &'static str,
    description: &'static str,
    automation: Automation,
    detect: fn(&InstallContext) -> bool,
    plan: fn(&InstallContext) -> Result<InstallPlan>,
    verify: fn(&InstallContext) -> VerifyResult,
}

impl Adapter {
    pub fn new(
        id: &'static str,
        name: &'static str,
        description: &'static str,
        automation: Automation,
        detect: fn(&InstallContext) -> bool,
        plan: fn(&InstallContext) -> Result<InstallPlan>,
        verify: fn(&InstallContext) -> VerifyResult,
    ) -> Self {
        Self {
            id,
            name,
            description,
            automation,
            detect,
            plan,
            verify,
        }
    }

    pub fn id(&self) -> &'static str {
        self.id
    }

    pub fn name(&self) -> &'static str {
        self.name
    }

    pub fn description(&self) -> &'static str {
        self.description
    }

    pub fn automation(&self) -> Automation {
        self.automation
    }

    pub fn detect(&self, ctx: &InstallContext) -> bool {
        (self.detect)(ctx)
    }

    pub fn plan(&self, ctx: &InstallContext) -> Result<InstallPlan> {
        (self.plan)(ctx)
    }

    pub fn verify(&self, ctx: &InstallContext) -> VerifyResult {
        (self.verify)(ctx)
    }
}
