//! Content-based sensitive-info detection.
//!
//! Complements the provenance-based guard in [`crate::extractor`]
//! (`SourceRole::Agent` rejection): that one asks "who produced this text",
//! this one asks "does this text itself contain something that should never
//! be persisted regardless of who said it" — credentials, private keys,
//! bearer tokens. Deliberately minimal: no credit-card/SSN/entropy-based
//! detection, just the patterns that are unambiguous keep-out signals.

use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SensitiveKind {
    AwsAccessKey,
    GitHubToken,
    OpenAiKey,
    SlackToken,
    Jwt,
    PrivateKeyBlock,
    PasswordAssignment,
    SecretAssignment,
    BearerToken,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SensitiveMatch {
    pub kind: SensitiveKind,
    /// Truncated to avoid echoing the full secret into logs/reports.
    pub snippet: String,
}

/// `(kind, pattern)` — adding a new provider's key format later is a single
/// entry here, not a redesign.
static RULES: LazyLock<Vec<(SensitiveKind, Regex)>> = LazyLock::new(|| {
    vec![
        (
            SensitiveKind::AwsAccessKey,
            Regex::new(r"AKIA[0-9A-Z]{16}").unwrap(),
        ),
        (
            SensitiveKind::GitHubToken,
            Regex::new(r"\b(?:gh[pousr]_[A-Za-z0-9]{36,}|github_pat_[A-Za-z0-9_]{22,})\b").unwrap(),
        ),
        (
            SensitiveKind::OpenAiKey,
            Regex::new(r"\bsk-(?:proj-)?[A-Za-z0-9_-]{20,}\b").unwrap(),
        ),
        (
            SensitiveKind::SlackToken,
            Regex::new(r"\bxox[abprs]-[A-Za-z0-9-]{10,}\b").unwrap(),
        ),
        (
            SensitiveKind::Jwt,
            Regex::new(r"\beyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\b")
                .unwrap(),
        ),
        (
            SensitiveKind::PrivateKeyBlock,
            Regex::new(r"-----BEGIN (RSA |EC |OPENSSH |PGP )?PRIVATE KEY-----").unwrap(),
        ),
        (
            SensitiveKind::PasswordAssignment,
            Regex::new(
                r"(?i)(?:\b(password|passwd|pwd)\s*[:=]\s*|(密码|口令|密钥)\s*[:=：]\s*)\S{4,}",
            )
            .unwrap(),
        ),
        (
            SensitiveKind::SecretAssignment,
            Regex::new(r"(?i)(?:\b(secret|api[_-]?key|token)\s*[:=]\s*|(令牌)\s*[:=：]\s*)\S{4,}")
                .unwrap(),
        ),
        (
            SensitiveKind::BearerToken,
            Regex::new(r"Bearer [A-Za-z0-9._-]{20,}").unwrap(),
        ),
    ]
});

const SNIPPET_MAX_LEN: usize = 24;

pub fn scan(text: &str) -> Vec<SensitiveMatch> {
    RULES
        .iter()
        .filter_map(|(kind, re)| {
            re.find(text).map(|m| SensitiveMatch {
                kind: *kind,
                snippet: truncate(m.as_str()),
            })
        })
        .collect()
}

pub fn is_sensitive(text: &str) -> bool {
    RULES.iter().any(|(_, re)| re.is_match(text))
}

fn truncate(s: &str) -> String {
    if s.len() <= SNIPPET_MAX_LEN {
        s.to_string()
    } else {
        // `SNIPPET_MAX_LEN` is a byte budget, but the cut must land on a
        // char boundary: a Chinese password snippet or any multi-byte secret
        // would otherwise panic the extraction guard on a poisoned match.
        let mut end = SNIPPET_MAX_LEN;
        while end > 0 && !s.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}…", &s[..end])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_aws_access_key() {
        let m = scan("prod key is AKIAABCDEFGHIJKLMNOP, keep it safe");
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].kind, SensitiveKind::AwsAccessKey);
    }

    #[test]
    fn detects_provider_tokens_by_shape() {
        // Build fixtures at runtime: hard-coded token-shaped literals trip
        // GitHub's secret scanning even when they are obviously fake.
        let github_classic = format!("ghp_{}", "a".repeat(36));
        let github_fine_grained = format!("github_pat_{}", "b".repeat(30));
        let openai = format!("sk-proj-{}", "c".repeat(30));
        let slack = format!("xoxb-{}-{}", "1".repeat(12), "d".repeat(16));
        let jwt = format!(
            "eyJ{}.eyJ{}.{}",
            "a".repeat(12),
            "b".repeat(12),
            "c".repeat(12)
        );
        for (text, kind) in [
            (github_classic, SensitiveKind::GitHubToken),
            (github_fine_grained, SensitiveKind::GitHubToken),
            (openai, SensitiveKind::OpenAiKey),
            (slack, SensitiveKind::SlackToken),
            (jwt, SensitiveKind::Jwt),
        ] {
            let hits = scan(&text);
            assert!(
                hits.iter().any(|hit| hit.kind == kind),
                "expected {kind:?} in {text:?}, got {hits:?}"
            );
        }
    }

    #[test]
    fn detects_private_key_block() {
        assert!(is_sensitive(
            "-----BEGIN RSA PRIVATE KEY-----\nMIIEow...\n-----END RSA PRIVATE KEY-----"
        ));
    }

    #[test]
    fn detects_password_assignment() {
        assert!(is_sensitive("db password=Sup3rSecret!"));
        assert!(is_sensitive("PWD: hunter2222"));
        assert!(is_sensitive("数据库密码：Sup3rSecret!"));
        assert!(is_sensitive("登录口令: hunter2222"));
    }

    #[test]
    fn detects_secret_and_token_assignment() {
        assert!(is_sensitive("api_key=sk-abcdefghijklmno"));
        assert!(is_sensitive("token: eyJhbGciOi.abcdef"));
        assert!(is_sensitive("服务令牌：abcdef123456"));
    }

    #[test]
    fn detects_bearer_token() {
        assert!(is_sensitive(
            "Authorization: Bearer eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9"
        ));
    }

    #[test]
    fn plain_preference_text_is_not_sensitive() {
        assert!(!is_sensitive("用户偏好 Python，不用 Java"));
        assert!(!is_sensitive("prefers dark mode and terse commit messages"));
        // Near-misses that must not trigger the shape-based rules: a policy
        // discussion, a budget, a library name, and an id prefix.
        assert!(!is_sensitive(
            "the password rotation policy is documented in the runbook"
        ));
        assert!(!is_sensitive("token budget is 2000 per request"));
        assert!(!is_sensitive("scikit-learn was formerly called sklearn"));
        assert!(!is_sensitive("the header starts with eyJ but is not a JWT"));
    }

    #[test]
    fn snippet_is_truncated_not_full_secret() {
        let long_secret = "token=".to_string() + &"a".repeat(200);
        let m = scan(&long_secret);
        assert_eq!(m.len(), 1);
        assert!(m[0].snippet.len() <= SNIPPET_MAX_LEN + 3);
    }

    #[test]
    fn multi_byte_snippet_truncation_does_not_panic_mid_character() {
        // 30 CJK characters are 90 bytes, so a raw byte slice at 24 would
        // panic. The snippet must still be a valid, bounded prefix.
        let text = format!("密码：{}", "很长的中文密钥".repeat(6));
        let hits = scan(&text);
        assert_eq!(hits.len(), 1);
        assert!(hits[0].snippet.len() <= SNIPPET_MAX_LEN + 3);
        assert!(hits[0].snippet.ends_with('…'));
        assert!(std::str::from_utf8(hits[0].snippet.as_bytes()).is_ok());
    }
}
