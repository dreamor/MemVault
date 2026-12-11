use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use tracing::debug;

use crate::models::*;

/// One line longer than this is a payload/log dump, not a sentence a memory
/// extractor should pattern-match. Kept generous enough for legitimate long
/// prose but far below a pasted JSON or code block.
const MAX_RULE_LINE_BYTES: usize = 2_000;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtractedMemory {
    pub content: String,
    pub instruction: Option<String>,
    pub memory_type: MemoryType,
    pub priority: Priority,
    pub tags: Vec<String>,
    pub confidence: f64,
}

/// Coverage accounting for one extraction run.
///
/// Batch operations must report HOW MUCH of the input they covered, not just
/// success/failure: an extraction that silently processed half the text is
/// indistinguishable from a complete one without this. Counts are mutually
/// exclusive and sum to `input_lines`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtractionCoverage {
    pub input_lines: usize,
    pub empty_lines: usize,
    pub extracted_lines: usize,
    pub no_signal_lines: usize,
}

/// Extraction result plus its coverage report.
#[derive(Debug, Clone)]
pub struct ExtractionOutcome {
    pub memories: Vec<ExtractedMemory>,
    pub coverage: ExtractionCoverage,
}

/// Who produced the text being extracted.
///
/// Agent-produced text must not flow into memory unchecked: after a few
/// dedup/decay cycles the agent's own phrasing (and its mistakes) comes to
/// dominate the store — self-reinforcing drift, gradual, and it never looks
/// like an error at any single moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SourceRole {
    /// The user's own words — the primary memory material.
    #[default]
    User,
    /// Output produced by an agent itself.
    Agent,
    /// User and agent turns mixed together, unlabeled.
    Mixed,
    /// Provenance unknown.
    Unknown,
}

/// Why a guarded extraction was rejected outright.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExtractionRejectReason {
    /// The text is an agent's own output; feeding it back into memory
    /// causes self-reinforcing drift and is therefore refused.
    SelfGenerated,
    /// The text itself contains a credential-shaped pattern (see
    /// [`crate::sensitive`]) — content-based, independent of who said it.
    SensitiveContent(crate::sensitive::SensitiveKind),
}

/// Result of [`Extractor::extract_guarded`].
#[derive(Debug, Clone)]
pub struct GuardedExtraction {
    pub outcome: ExtractionOutcome,
    /// Set when the whole input was rejected (`memories` is then empty).
    pub rejection: Option<ExtractionRejectReason>,
    /// True when results were downgraded (tagged `review:required`, lowered
    /// confidence) because provenance was not confirmed to be the user.
    pub downgraded: bool,
}

/// Reporting/attribution frames that mark a line as *about* someone else's
/// words rather than the speaker's own assertion.
///
/// Negation is a closed cue list (phrasing is fixed), but attribution cannot
/// be: any document name could front "… says". So this is structural — a
/// reporting subject (`readme`/`docs`/`spec`/`用户`/`客户`…) followed by a
/// reporting verb (`says`/`说`/`反馈`…), or an `according to` /
/// `from the <source>` frame. A bare keyword list missed the observed false
/// positive (a pasted `The README says "I prefer …"`). Compiled once.
static ATTRIBUTION_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?x)
        (?:according\s+to|as\s+(?:per|stated|described|mentioned|reported|documented|noted))
      | (?:from|per)\s+the\s+(?:readme|read[\s-]?me|docs?|document(?:ation)?|spec(?:ification)?|report|guide|manual|handbook|article|blog|page|issue|ticket|changelog|paper|thread|comment)
      | quoted\s+from
      | (?:the\s+)?(?:readme|read[\s-]?me|docs?|document(?:ation)?|spec(?:ification)?|report|guide|manual|handbook|article|blog|page|issue|ticket|changelog|paper|thread|comment|description|text|user|customer|client|owner|maintainer|author|someone|somebody|he|she|they|it)\s+(?:says|said|states|stated|claims|claimed|notes|noted|mentions|mentioned|writes|wrote|reads|reports|reported|describes|described|wants|wanted|prefers|preferred|likes|liked|asks|asked|requires|required|recommends|recommended|suggests|suggested)
      | (?:据说|据传|据称|引用|摘录|原文如下|原文中)
      | (?:文档|说明书|规范|标准|报告|原文|网页|博客|工单|评论|需求|用户|客户|对方|同事|产品经理|老板)\s*(?:说|写道|写着|提到|指出|表示|反馈|注明|强调|声称|宣称|要求)
    ",
    )
    .expect("attribution regex is valid")
});

/// Default validity window for a fact that describes *current work state*
/// ("当前有两处题面问题待修") rather than a durable preference. Such a fact is
/// true when extracted and stale within days; without an expiry it stays
/// searchable and injectable forever.
pub const DEFAULT_STATE_FACT_TTL_DAYS: i64 = 14;

/// Tag applied to facts given a validity window, so audits can find them.
pub const STATE_FACT_TAG: &str = "state:transient";

/// Tag applied to facts about the local machine/toolchain (installed CLI,
/// PATH, local version) rather than durable user knowledge. These are useful
/// observations, but a user's statement about their environment can be stale
/// or describe only one machine, so they must be reviewed before they can ever
/// bind an agent as trusted context.
pub const ENVIRONMENT_FACT_TAG: &str = "env:state";

/// Provenance marker shared by extracted memories that need human review.
pub const REVIEW_REQUIRED_TAG: &str = "review:required";

const STATE_FACT_MARKERS: &[&str] = &[
    "待修",
    "待办",
    "待处理",
    "待确认",
    "最优先",
    "进行中",
    "尚未",
    "还没",
    "当前有",
    "目前有",
    "现在有",
    "当前存在",
    "目前存在",
    "仍有",
    "存在需要",
    "需要修正",
    "需要修复",
    "remaining",
    "pending",
    "in progress",
    "todo",
    "to be fixed",
    "needs to be fixed",
    "still needs",
    "unresolved",
    "open issue",
];

/// Whether a fact's text describes transient work state rather than a
/// durable trait. Heuristic and deliberately narrow: only known "current
/// state" markers qualify, so ordinary preferences/facts never expire.
pub fn is_state_like_fact(content: &str) -> bool {
    let lower = content.to_lowercase();
    STATE_FACT_MARKERS
        .iter()
        .any(|marker| lower.contains(marker))
}

const ENVIRONMENT_ANCHORS: &[&str] = &[
    "local environment",
    "local env",
    "local machine",
    "this machine",
    "on this machine",
    "user's machine",
    "user machine",
    "本机",
    "本地环境",
    "本地机器",
    "当前环境",
    "这台机器",
    "这台电脑",
];

const ENVIRONMENT_STATE_MARKERS: &[&str] = &[
    "installed",
    "not installed",
    "does not have",
    "doesn't have",
    "has no",
    "path",
    "version",
    "安装",
    "未安装",
    "没装",
    "装了",
    "路径",
    "版本",
    "不存在",
    "没有",
];

const CLI_MARKERS: &[&str] = &["cli", "command line", "command-line", "命令行"];

/// Whether a fact is about the user's local machine/toolchain rather than a
/// durable preference or project rule. Deliberately narrow: either the text
/// names a local machine *and* an environment-state marker, or it talks about a
/// CLI installation. A bare mention of a CLI/version is not enough.
pub fn is_environment_fact(content: &str) -> bool {
    let lower = content.to_lowercase();
    let names_machine = ENVIRONMENT_ANCHORS
        .iter()
        .any(|marker| lower.contains(marker));
    let machine_state = names_machine
        && ENVIRONMENT_STATE_MARKERS
            .iter()
            .any(|marker| lower.contains(marker));
    let cli_state = CLI_MARKERS.iter().any(|marker| lower.contains(marker))
        && ENVIRONMENT_STATE_MARKERS
            .iter()
            .any(|marker| lower.contains(marker));
    machine_state || cli_state
}

/// Mark a user-asserted environment fact for review instead of treating it as
/// durable global truth. The memory is still saved — the assertion is useful —
/// but it carries `env:state` + `review:required` and a confidence discount so
/// it cannot silently bind a future agent before a human confirms it.
pub fn apply_environment_fact_review(extracted: &mut ExtractedMemory) {
    if extracted.memory_type != MemoryType::Fact || !is_environment_fact(&extracted.content) {
        return;
    }
    let mut changed = false;
    if !extracted.tags.iter().any(|tag| tag == ENVIRONMENT_FACT_TAG) {
        extracted.tags.push(ENVIRONMENT_FACT_TAG.to_string());
        changed = true;
    }
    if !extracted.tags.iter().any(|tag| tag == REVIEW_REQUIRED_TAG) {
        extracted.tags.push(REVIEW_REQUIRED_TAG.to_string());
        changed = true;
    }
    if changed {
        extracted.confidence *= 0.9;
    }
}

fn state_fact_ttl_days() -> i64 {
    std::env::var("MEMVAULT_STATE_FACT_TTL_DAYS")
        .ok()
        .and_then(|value| value.parse::<i64>().ok())
        .filter(|days| *days > 0)
        .unwrap_or(DEFAULT_STATE_FACT_TTL_DAYS)
}

/// Expiry stamp for a state-like fact, or `None` when it should not expire.
/// Separate from [`apply_fact_validity`] so save sites that move fields into
/// `Memory::new` can compute the stamp first.
pub fn state_fact_expiry(
    content: &str,
    memory_type: &MemoryType,
) -> Option<chrono::DateTime<chrono::Utc>> {
    (*memory_type == MemoryType::Fact
        && (is_state_like_fact(content) || is_environment_fact(content)))
    .then(|| chrono::Utc::now() + chrono::Duration::days(state_fact_ttl_days()))
}

/// Give an extracted state-like fact a validity window and provenance tag.
/// Call at every extraction save site so CLI, MCP and REST agree.
pub fn apply_fact_validity(extracted: &ExtractedMemory, memory: &mut Memory) {
    if memory.expires_at.is_some() {
        return;
    }
    let Some(expiry) = state_fact_expiry(&extracted.content, &extracted.memory_type) else {
        return;
    };
    memory.expires_at = Some(expiry);
    if !memory.tags.iter().any(|tag| tag == STATE_FACT_TAG) {
        memory.tags.push(STATE_FACT_TAG.to_string());
    }
}

pub struct Extractor;

impl Extractor {
    /// Extract structured memories from a conversation turn.
    /// Uses rule-based pattern matching (no LLM dependency).
    pub fn extract(text: &str) -> Vec<ExtractedMemory> {
        Self::extract_with_coverage(text).memories
    }

    /// Like [`extract`], but also reporting how much of the input was
    /// covered — callers showing progress to users must say how many lines
    /// produced nothing and why, not just what was found.
    pub fn extract_with_coverage(text: &str) -> ExtractionOutcome {
        let mut memories = Vec::new();
        let mut coverage = ExtractionCoverage::default();

        for line in text.lines() {
            coverage.input_lines += 1;
            let trimmed = line.trim();
            if trimmed.is_empty() {
                coverage.empty_lines += 1;
                continue;
            }

            // Rule extraction is a lexical fallback for human prose. A
            // serialized JSON payload (a tool result pasted into the
            // transcript), a memory-bookkeeping sentence ("track this
            // preference memory mem_abc…"), or an outsized line must not be
            // pattern-matched into a "skill"/"preference" — observed false
            // positives: a PR-status JSON blob became a skill, and an audit
            // instruction *about* a preference became that preference.
            if Self::is_structured_payload(trimmed)
                || Self::is_meta_discussion(&trimmed.to_lowercase())
                || trimmed.len() > MAX_RULE_LINE_BYTES
            {
                coverage.no_signal_lines += 1;
                continue;
            }

            // Questions and assistant acknowledgment echoes carry no memory
            // content (see `is_interrogative` / `is_echo_ack`); classifying
            // them as no-signal keeps the coverage partition exact.
            if Self::is_interrogative(trimmed) || Self::is_echo_ack(trimmed) {
                coverage.no_signal_lines += 1;
                continue;
            }

            if let Some(mem) = Self::extract_preference(trimmed) {
                memories.push(mem);
                coverage.extracted_lines += 1;
            } else if let Some(mem) = Self::extract_fact(trimmed) {
                memories.push(mem);
                coverage.extracted_lines += 1;
            } else if let Some(mem) = Self::extract_skill(trimmed) {
                memories.push(mem);
                coverage.extracted_lines += 1;
            } else {
                coverage.no_signal_lines += 1;
            }
        }

        debug!(
            extracted = memories.len(),
            no_signal = coverage.no_signal_lines,
            "extractor complete"
        );
        ExtractionOutcome { memories, coverage }
    }

    /// Ends with a terminal question mark. A question asks, it does not
    /// assert — extracting a question as a fact has been a real
    /// false-positive source (the substring "你是" matches the
    /// "你是否" in "你检查一下你是否正常注册了 memvault 插件了？",
    /// which was stored as a fact).
    fn is_interrogative(text: &str) -> bool {
        let trimmed = text.trim();
        trimmed.ends_with('?') || trimmed.ends_with('\u{ff1f}')
    }

    /// Assistant acknowledgment echoes: lines that merely confirm a user's
    /// statement ("好的，我记住了：你偏好……", "收到，用户偏好……") add no
    /// durable information of their own — the underlying statement is already
    /// captured (tagged `source:user`) from the user's own turn, so saving the
    /// echo duplicates it (observed in the wild as `mem_270a` / `mem_15b6`).
    /// Guarded to ack-prefix + mirror-signal so a bare "好的" alone does not
    /// suppress genuinely new content on the same line.
    fn is_echo_ack(text: &str) -> bool {
        let lower = text.to_lowercase();
        const ACK_PREFIXES: &[&str] = &[
            "好的，我记住了",
            "好的，我记下了",
            "好的，明白了",
            "好的，没问题",
            "我记住了",
            "我记下了",
            "收到了",
            "收到，",
            "明白了，",
            "好的，",
            "ok, i'll remember",
            "ok i'll remember",
            "got it",
            "no problem",
        ];
        if !ACK_PREFIXES.iter().any(|p| lower.starts_with(p)) {
            return false;
        }
        const MIRROR_SIGNALS: &[&str] = &[
            "你偏好",
            "你喜欢",
            "你习惯",
            "你希望",
            "你觉得",
            "你使用",
            "用户偏好",
            "用户喜欢",
            "用户习惯",
            "用户希望",
            "用户使用",
        ];
        lower.contains("记住了") || MIRROR_SIGNALS.iter().any(|s| lower.contains(s))
    }

    /// Extraction with a source-role guard.
    ///
    /// - [`SourceRole::User`] — normal extraction.
    /// - [`SourceRole::Agent`] — refused outright: an agent's own output must
    ///   not become memory without a human in the loop (self-reinforcing
    ///   drift). Coverage is still reported so callers see the input was
    ///   processed, not lost.
    /// - [`SourceRole::Mixed`] / [`SourceRole::Unknown`] — extracted, but
    ///   every memory is tagged `review:required` and its confidence lowered:
    ///   "provenance not confirmed" is not the same as "provenance is the
    ///   user", and treating it as such would silently launder agent text.
    pub fn extract_guarded(text: &str, role: SourceRole) -> GuardedExtraction {
        // Content-based guard runs first and independent of provenance —
        // a credential is refused whether the user or the agent typed it.
        if let Some(m) = crate::sensitive::scan(text).into_iter().next() {
            let mut outcome = Self::extract_with_coverage(text);
            let rejected_hits = outcome.coverage.extracted_lines;
            outcome.memories.clear();
            outcome.coverage.extracted_lines = 0;
            outcome.coverage.no_signal_lines += rejected_hits;
            debug!(kind = ?m.kind, "sensitive content refused by extraction guard");
            return GuardedExtraction {
                outcome,
                rejection: Some(ExtractionRejectReason::SensitiveContent(m.kind)),
                downgraded: false,
            };
        }
        match role {
            SourceRole::Agent => {
                let mut outcome = Self::extract_with_coverage(text);
                let rejected_hits = outcome.coverage.extracted_lines;
                outcome.memories.clear();
                // The lines that WOULD have extracted are reclassified: from
                // the store's point of view they produced nothing.
                outcome.coverage.extracted_lines = 0;
                outcome.coverage.no_signal_lines += rejected_hits;
                debug!(
                    rejected_lines = rejected_hits,
                    "agent-produced text refused by extraction guard"
                );
                GuardedExtraction {
                    outcome,
                    rejection: Some(ExtractionRejectReason::SelfGenerated),
                    downgraded: false,
                }
            }
            SourceRole::User => GuardedExtraction {
                outcome: Self::extract_with_coverage(text),
                rejection: None,
                downgraded: false,
            },
            SourceRole::Mixed | SourceRole::Unknown => {
                let mut outcome = Self::extract_with_coverage(text);
                Self::downgrade_untrusted_provenance(&mut outcome.memories);
                GuardedExtraction {
                    outcome,
                    rejection: None,
                    downgraded: true,
                }
            }
        }
    }

    /// Mark extractions whose provenance is not confirmed to be the user:
    /// every memory is tagged `review:required` and its confidence is
    /// discounted by 10%. "Mixed/unlabeled" and "unknown" text must never be
    /// laundered into the trusted-user path, regardless of whether the
    /// memories came from the rule engine or an LLM.
    pub fn downgrade_untrusted_provenance(memories: &mut [ExtractedMemory]) {
        for m in memories {
            if !m.tags.iter().any(|t| t == "review:required") {
                m.tags.push("review:required".to_string());
            }
            m.confidence *= 0.9;
        }
    }

    /// Negation, quotation, or third-party attribution cues that must
    /// suppress an otherwise-matching signal on the same line — a citation,
    /// an explicit denial, or a *reported* statement containing the same
    /// keywords must not be extracted as if the speaker asserted it
    /// themselves (observed false positives: a document excerpt containing
    /// "这不是我的偏好", and a pasted `The README says "I prefer …"`).
    ///
    /// Negation is a closed cue list; attribution is the structural
    /// [`ATTRIBUTION_RE`] — a reporting subject + verb, or an
    /// `according to` / `from the <source>` frame.
    fn is_negated_or_quoted(lower: &str) -> bool {
        const NEGATION_CUES: &[&str] = &[
            "不是我的偏好",
            "不是我的习惯",
            "并非我的偏好",
            "不代表我的",
            "不代表用户",
            "这不是",
            "并不是",
            "不是用户的",
            "not my preference",
            "not a preference",
            "doesn't mean i",
            "does not mean i",
            "isn't my preference",
        ];
        NEGATION_CUES.iter().any(|c| lower.contains(c)) || ATTRIBUTION_RE.is_match(lower)
    }

    /// A line whose whole content is a JSON value — a tool result, config
    /// dump, or API payload pasted into the transcript — is data, not prose.
    /// Rule extraction must not mine it for skill/preference keywords.
    fn is_structured_payload(trimmed: &str) -> bool {
        let bytes = trimmed.as_bytes();
        let bracketed = matches!(bytes.first(), Some(b'{') | Some(b'['))
            && matches!(bytes.last(), Some(b'}') | Some(b']'));
        bracketed && serde_json::from_str::<serde_json::Value>(trimmed).is_ok()
    }

    /// A sentence that talks *about* a memory record rather than asserting
    /// something about the user. The stable `mem_` id combined with a
    /// memory/bookkeeping noun is the strong signal; a real preference
    /// statement does not cite its own storage id.
    fn is_meta_discussion(lower: &str) -> bool {
        lower.contains("mem_")
            && (lower.contains("记忆")
                || lower.contains("memory")
                || lower.contains("偏好")
                || lower.contains("preference"))
    }

    fn extract_preference(text: &str) -> Option<ExtractedMemory> {
        let lower = text.to_lowercase();
        if Self::is_negated_or_quoted(&lower) {
            return None;
        }

        let preference_signals = [
            "i prefer",
            "i like",
            "i want",
            "i always",
            "i never",
            "i don't like",
            "please always",
            "please never",
            "please don't",
            "don't ever",
            "from now on",
            "我喜欢",
            "我偏好",
            "我习惯",
            "我不喜欢",
            "我不要",
            "我希望",
            "请总是",
            "请不要",
            "请永远",
            "以后都",
            "以后请",
            "以后你",
            "以后麻烦",
            "下次请",
            // "以后所有脚本都用 X" breaks the contiguous "以后都" substring
            // ("所有" sits between 以/后 and 都/用), so the short sweeping
            // "都用" carries the same signal. "请记住" is the canonical
            // explicit save request ("请记住:…"), classified as a draft for
            // the review inbox rather than a MUST.
            "都用",
            "请记住",
            // Second/third-person mirrors: an assistant restating a user's
            // stated preference, or a caller passing the user's own turn
            // text separately, typically phrases it this way rather than in
            // first person.
            "你喜欢",
            "你偏好",
            "你习惯",
            "你不喜欢",
            "你不要",
            "你希望",
            "用户喜欢",
            "用户偏好",
            "用户习惯",
            "用户不喜欢",
            "用户希望",
        ];

        if !preference_signals.iter().any(|s| lower.contains(s)) {
            return None;
        }

        let must_signals = [
            "always",
            "never",
            "must",
            "don't ever",
            "请总是",
            "请永远",
            "请不要",
            "必须",
        ];
        let priority = if must_signals.iter().any(|s| lower.contains(s)) {
            Priority::Must
        } else {
            Priority::Reference
        };

        let tags = Self::infer_tags(&lower);

        Some(ExtractedMemory {
            content: text.to_string(),
            instruction: Some(Self::to_instruction(text)),
            memory_type: MemoryType::Preference,
            priority,
            tags,
            confidence: 0.75,
        })
    }

    fn extract_fact(text: &str) -> Option<ExtractedMemory> {
        let lower = text.to_lowercase();

        // A "你是否/你是不是" construction is interrogative or hypothetical —
        // "你是" substring matching must not claim it as a stated fact.
        if lower.contains("你是否") || lower.contains("你是不是") {
            return None;
        }

        let fact_signals = [
            "i am a",
            "i'm a",
            "i work",
            "my name is",
            "i use",
            "we use",
            "our project",
            "our team",
            "the project",
            "tech stack",
            "我是",
            "我在",
            "我们用",
            "我们的项目",
            "项目使用",
            "技术栈",
            "目前在做",
            "正在开发",
            // Second/third-person mirrors, same rationale as extract_preference.
            "你是",
            "你在",
            "你的项目",
            "你们的项目",
            "你用",
            "你使用",
            "用户是",
            "用户在",
            "用户的项目",
            "用户使用",
            "用户的技术栈",
        ];

        if !fact_signals.iter().any(|s| lower.contains(s)) {
            return None;
        }

        let tags = Self::infer_tags(&lower);

        Some(ExtractedMemory {
            content: text.to_string(),
            instruction: None,
            memory_type: MemoryType::Fact,
            priority: Priority::Reference,
            tags,
            confidence: 0.7,
        })
    }

    fn extract_skill(text: &str) -> Option<ExtractedMemory> {
        let lower = text.to_lowercase();

        let skill_signals = [
            "to deploy",
            "to build",
            "the process",
            "the workflow",
            "steps to",
            "how to",
            "run the",
            "the command",
            "部署流程",
            "构建步骤",
            "操作步骤",
            "使用方法",
            "运行命令",
        ];

        if !skill_signals.iter().any(|s| lower.contains(s)) {
            return None;
        }

        let tags = Self::infer_tags(&lower);

        Some(ExtractedMemory {
            content: text.to_string(),
            instruction: None,
            memory_type: MemoryType::Skill,
            priority: Priority::Reference,
            tags,
            confidence: 0.65,
        })
    }

    fn to_instruction(text: &str) -> String {
        const PREFIXES: &[(&str, &str)] = &[
            ("i prefer ", ""),
            ("i like ", ""),
            ("i always ", "Always "),
            ("i never ", "Never "),
            ("please always ", "Always "),
            ("please never ", "Never "),
            ("我喜欢", ""),
            ("我偏好", ""),
            ("请记住:", ""),
            ("请记住：", ""),
            ("请总是", "总是"),
            ("请不要", "不要"),
            ("你喜欢", ""),
            ("你偏好", ""),
            ("用户喜欢", ""),
            ("用户偏好", ""),
        ];
        for (prefix, replacement) in PREFIXES {
            if let Some(rest) = Self::strip_prefix_ci(text, prefix) {
                return format!("{}{}", replacement, rest.trim()).trim().to_string();
            }
        }
        text.trim().to_string()
    }

    /// Case-insensitive prefix strip that is safe on UTF-8 boundaries.
    fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
        let head = s.get(..prefix.len())?;
        if head.eq_ignore_ascii_case(prefix) {
            s.get(prefix.len()..)
        } else {
            None
        }
    }

    fn infer_tags(lower: &str) -> Vec<String> {
        let mut tags = Vec::new();

        let tag_map: &[(&[&str], &str)] = &[
            (
                &[
                    "python",
                    "rust",
                    "javascript",
                    "typescript",
                    "java",
                    "go",
                    "code",
                    "function",
                    "api",
                    "database",
                    "sql",
                    "git",
                    "deploy",
                    "编程",
                    "代码",
                    "函数",
                ],
                "coding",
            ),
            (
                &[
                    "write", "article", "blog", "document", "文章", "写作", "文档",
                ],
                "writing",
            ),
            (
                &["design", "ui", "ux", "layout", "css", "设计", "界面"],
                "design",
            ),
            (
                &["project", "team", "sprint", "deadline", "项目", "团队"],
                "project",
            ),
            (
                &["style", "format", "convention", "风格", "格式", "规范"],
                "style",
            ),
        ];

        for (keywords, tag) in tag_map {
            if keywords.iter().any(|kw| lower.contains(kw)) {
                tags.push(tag.to_string());
            }
        }

        if tags.is_empty() {
            tags.push("general".to_string());
        }

        tags
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_like_facts_get_a_validity_window() {
        assert!(is_state_like_fact(
            "用户维护 exam-helper，当前有两处题面问题待修"
        ));
        assert!(is_state_like_fact("用户的题库项目存在需要修正的题目错误"));
        assert!(!is_state_like_fact("用户偏好用 Rust 重写脚本"));

        let extracted = ExtractedMemory {
            content: "当前有两处题面问题待修".into(),
            instruction: None,
            memory_type: MemoryType::Fact,
            priority: Priority::Reference,
            tags: Vec::new(),
            confidence: 0.8,
        };
        let mut memory = Memory::new(
            MemoryType::Fact,
            extracted.content.clone(),
            Priority::Reference,
            SourceAgent {
                id: "test".into(),
                agent_type: "test".into(),
                session_id: None,
            },
        );
        apply_fact_validity(&extracted, &mut memory);
        assert!(memory.expires_at.is_some());
        assert!(memory.tags.iter().any(|tag| tag == STATE_FACT_TAG));

        let durable = ExtractedMemory {
            memory_type: MemoryType::Preference,
            content: "当前优先使用 Rust".into(),
            ..extracted
        };
        let mut durable_memory = Memory::new(
            MemoryType::Preference,
            durable.content.clone(),
            Priority::Reference,
            SourceAgent {
                id: "test".into(),
                agent_type: "test".into(),
                session_id: None,
            },
        );
        apply_fact_validity(&durable, &mut durable_memory);
        assert!(durable_memory.expires_at.is_none());
    }

    #[test]
    fn environment_fact_predicate_is_narrow() {
        assert!(is_environment_fact(
            "The user's local environment does not have the Codex CLI installed"
        ));
        assert!(is_environment_fact("用户本机没有安装 Codex CLI"));
        assert!(is_environment_fact(
            "Codex CLI is installed on this machine"
        ));
        assert!(!is_environment_fact("用户偏好使用 Rust 重写脚本"));
        assert!(!is_environment_fact(
            "The project ships a CLI with a stable command surface"
        ));
    }

    #[test]
    fn environment_facts_are_marked_for_review_without_rejecting_them() {
        let mut fact = ExtractedMemory {
            content: "The user's local environment does not have the Codex CLI installed".into(),
            instruction: None,
            memory_type: MemoryType::Fact,
            priority: Priority::Reference,
            tags: vec!["general".into()],
            confidence: 0.9,
        };
        apply_environment_fact_review(&mut fact);
        assert!(fact.tags.iter().any(|tag| tag == ENVIRONMENT_FACT_TAG));
        assert!(fact.tags.iter().any(|tag| tag == REVIEW_REQUIRED_TAG));
        assert!((fact.confidence - 0.81).abs() < 1e-9);

        // Applying twice must not discount confidence twice.
        apply_environment_fact_review(&mut fact);
        assert!((fact.confidence - 0.81).abs() < 1e-9);

        let mut preference = ExtractedMemory {
            content: "The user's local environment does not have the Codex CLI installed".into(),
            memory_type: MemoryType::Preference,
            tags: Vec::new(),
            confidence: 0.9,
            ..fact.clone()
        };
        apply_environment_fact_review(&mut preference);
        assert!(
            !preference
                .tags
                .iter()
                .any(|tag| tag == ENVIRONMENT_FACT_TAG)
        );
        assert!((preference.confidence - 0.9).abs() < 1e-9);
    }

    #[test]
    fn test_extract_preference() {
        let results = Extractor::extract("I prefer Python over Java for backend work");
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].memory_type, MemoryType::Preference);
        assert!(results[0].tags.contains(&"coding".to_string()));
    }

    #[test]
    fn test_extract_chinese_sweeping_cues() {
        // "所有" between 以/后 and 都/用 breaks the contiguous "以后都"
        // substring — the sweeping "都用" cue must still catch it.
        let results = Extractor::extract("以后所有脚本都用 Python 写");
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].memory_type, MemoryType::Preference);
        assert_eq!(results[0].priority, Priority::Reference);

        // "请记住" is the canonical explicit save request; the prefix is
        // stripped from the generated instruction.
        let results = Extractor::extract("请记住:以后所有脚本都用 Rust 写");
        assert_eq!(results.len(), 1);
        let inst = results[0].instruction.clone().unwrap_or_default();
        assert!(!inst.starts_with("请记住"));
        assert!(inst.contains("Rust"));
    }

    #[test]
    fn test_extract_implicit_imperative_preference() {
        // Previously a false negative: no signal in the preference_signals
        // list matched a bare future-tense polite imperative.
        let results = Extractor::extract("以后请用中文简洁回答我");
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].memory_type, MemoryType::Preference);
    }

    #[test]
    fn test_extract_skips_negated_preference() {
        // Previously a false positive: a quoted/denied sentence containing
        // the same keyword as a real preference was stored anyway.
        let results = Extractor::extract("这不是我的偏好,只是文档中的一句引用");
        assert!(results.is_empty(), "negated/quoted line must not extract");
    }

    #[test]
    fn test_extract_skips_quoted_preference() {
        let results = Extractor::extract("引用:我喜欢深色模式(摘录自某篇博客)");
        assert!(results.is_empty(), "quoted line must not extract");
    }

    #[test]
    fn test_extract_skips_attributed_quotes() {
        // Attribution/reporting frames must not be read as the speaker's own
        // assertion — the observed false positive was a pasted
        // `The README says "I prefer …"`.
        for text in [
            r#"The README says "I prefer dark mode""#,
            r#""I prefer dark mode" -- from the README"#,
            "According to the README, I prefer dark mode",
            "The spec says I prefer dark mode",
            "用户说我喜欢深色模式",
            "客户反馈\"我喜欢深色模式\"",
            "据文档说明我偏好深色模式",
        ] {
            assert!(
                Extractor::extract(text).is_empty(),
                "attributed/quoted line must not extract: {text}"
            );
        }
    }

    #[test]
    fn test_extract_skips_json_payload() {
        // A tool result / config dump pasted into the transcript once became
        // a "skill" because it contained phrases like "the process" and
        // "writing". Structured payloads are data, not prose.
        let payload = r#"{"agent_path":"01a1f7df-6428-7d22-b583-bc4ff967a572","status":{"completed":"GitHub 提交\n\n已提交并同步到 GitHub：\n\n- 分支：`codex/judge-calibration-v2`\n- PR：writing design coding the process how to run the command"}}"#;
        assert!(Extractor::extract(payload).is_empty());
    }

    #[test]
    fn test_extract_skips_memory_meta_discussion() {
        // An audit instruction that *mentions* a preference memory is not
        // itself a preference. The stored id is the strong signal.
        for text in [
            "另外单独跟踪这条用户偏好记忆 mem_993fdecc8c2c4102878931f94845618d（「以后一律用中文回复」）：",
            "请检查这条记忆 mem_abc123 的 priority 和 layer",
            "track this preference memory mem_abc123 for later",
        ] {
            assert!(
                Extractor::extract(text).is_empty(),
                "memory bookkeeping must not extract: {text}"
            );
        }
    }

    #[test]
    fn test_extract_skips_oversized_line() {
        // Rule extraction is a sentence matcher; a multi-kilobyte line is a
        // log/payload dump. Keep the guard from turning it into a memory.
        let huge = format!(
            "I prefer {} the process how to run the command",
            "x".repeat(3_000)
        );
        assert!(Extractor::extract(&huge).is_empty());
    }

    #[test]
    fn test_extract_keeps_genuine_preferences() {
        // The attribution guard must not swallow first/second-person
        // statements, including the "你偏好"/"用户喜欢" mirror signals whose
        // verbs are deliberately NOT in the reporting-verb set.
        for text in [
            "I prefer tabs for indentation",
            "你偏好使用 Rust 而不是 Go",
            "用户喜欢在周末写技术博客",
            "以后请用中文简洁回答我",
        ] {
            assert_eq!(
                Extractor::extract(text).len(),
                1,
                "genuine preference must still extract: {text}"
            );
        }
    }

    #[test]
    fn test_extract_must_preference() {
        let results = Extractor::extract("Please never add comments to code");
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].priority, Priority::Must);
    }

    #[test]
    fn test_extract_fact() {
        let results =
            Extractor::extract("I'm a senior Rust developer working on distributed systems");
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].memory_type, MemoryType::Fact);
    }

    #[test]
    fn test_extract_skill() {
        let results = Extractor::extract("The command to deploy is: cargo build --release && scp");
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].memory_type, MemoryType::Skill);
    }

    #[test]
    fn test_extract_chinese() {
        let results = Extractor::extract("我偏好使用 Python 编程");
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].memory_type, MemoryType::Preference);
    }

    #[test]
    fn test_no_extraction() {
        let results = Extractor::extract("What's the weather today?");
        assert!(results.is_empty());
    }

    #[test]
    fn test_multi_line() {
        let text = "I prefer dark mode for all editors\nOur project uses FastAPI and PostgreSQL";
        let results = Extractor::extract(text);
        assert_eq!(results.len(), 2);
    }

    #[test]
    fn test_extract_skips_interrogative_lines() {
        for text in [
            "你检查一下你是否正常注册了 memvault 插件了？",
            "你检查一下你是否正常注册了 memvault 插件了",
            "你喜欢 Rust 吗？",
            "What is the weather today?",
        ] {
            assert!(
                Extractor::extract(text).is_empty(),
                "extracted from: {text}"
            );
        }
    }

    #[test]
    fn test_extract_skips_echo_acknowledgments() {
        for text in [
            "好的，我记住了：你偏好使用 Rust 而不是 Go 来写后端服务。",
            "收到，用户偏好深色主题的编辑器。",
            "好的，我记下了：你习惯用 4 个空格缩进。",
        ] {
            assert!(
                Extractor::extract(text).is_empty(),
                "extracted from: {text}"
            );
        }
    }

    /// Regression: the old prefix strip used case-sensitive `replace`, so
    /// lowercase input ("i always …", "i prefer …") kept its prefix verbatim.
    #[test]
    fn test_to_instruction_strips_prefix_case_insensitively() {
        for (input, expected) in [
            ("I prefer vim", "vim"),
            ("i prefer vim", "vim"),
            ("i always write tests", "Always write tests"),
            ("I NEVER debug on weekends", "Never debug on weekends"),
            ("Please always review the PRs", "Always review the PRs"),
            ("please never use tabs", "Never use tabs"),
        ] {
            assert_eq!(Extractor::to_instruction(input), expected, "input: {input}");
        }
    }

    /// No recognised prefix → text is passed through cleanly.
    #[test]
    fn test_to_instruction_passthrough_when_no_prefix() {
        assert_eq!(
            Extractor::to_instruction("use tabs for indentation"),
            "use tabs for indentation"
        );
        assert_eq!(Extractor::to_instruction(""), "");
    }

    /// CJK prefixes still strip on an exact (equal) match.
    #[test]
    fn test_to_instruction_strips_cjk_prefix() {
        assert_eq!(Extractor::to_instruction("我喜欢咖啡"), "咖啡");
        assert_eq!(Extractor::to_instruction("我偏好简洁风格"), "简洁风格");
    }

    /// An assistant restating a user's preference in second person should be
    /// just as extractable as a first-person statement.
    #[test]
    fn test_extract_preference_second_person() {
        let results = Extractor::extract("你偏好使用 Rust 而不是 Go");
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].memory_type, MemoryType::Preference);
    }

    /// Third-person "用户……" restatement (matches how existing seed memories
    /// in this repo are phrased) should also be extractable.
    #[test]
    fn test_extract_preference_user_prefix() {
        let results = Extractor::extract("用户喜欢在周末写技术博客");
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].memory_type, MemoryType::Preference);
    }

    #[test]
    fn test_extract_fact_second_person() {
        let results = Extractor::extract("你们的项目使用 Kubernetes 部署");
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].memory_type, MemoryType::Fact);
    }

    #[test]
    fn test_to_instruction_strips_second_person_prefix() {
        assert_eq!(Extractor::to_instruction("你偏好 vim"), "vim");
        assert_eq!(Extractor::to_instruction("用户喜欢深色主题"), "深色主题");
    }

    /// Coverage must partition the input exactly: every line lands in exactly
    /// one bucket, so a half-processed input can never look like a full run.
    #[test]
    fn test_extract_with_coverage_counts_partition_input() {
        let text = "I prefer dark mode\n\njust a plain sentence\nI am a backend engineer\n   \n";
        let outcome = Extractor::extract_with_coverage(text);
        let cov = &outcome.coverage;

        assert_eq!(cov.input_lines, 5);
        assert_eq!(cov.empty_lines, 2);
        assert_eq!(cov.extracted_lines, 2);
        assert_eq!(cov.no_signal_lines, 1);
        assert_eq!(
            cov.input_lines,
            cov.empty_lines + cov.extracted_lines + cov.no_signal_lines
        );
        assert_eq!(outcome.memories.len(), cov.extracted_lines);
    }

    /// `extract()` stays a thin wrapper over the coverage-aware path.
    #[test]
    fn test_extract_matches_outcome_memories() {
        let text = "我喜欢简洁的注释\nnothing to see here";
        assert_eq!(
            Extractor::extract(text).len(),
            Extractor::extract_with_coverage(text).memories.len()
        );
    }

    /// Agent-produced text is refused outright — the guard must not let an
    /// agent's own output become memory (self-reinforcing drift).
    #[test]
    fn test_extract_guarded_refuses_agent_text() {
        let text = "I prefer dark mode\nI am a backend engineer";
        let guarded = Extractor::extract_guarded(text, SourceRole::Agent);

        assert_eq!(
            guarded.rejection,
            Some(ExtractionRejectReason::SelfGenerated)
        );
        assert!(guarded.outcome.memories.is_empty());
        // Coverage still accounts for every line: refused, not lost.
        let cov = &guarded.outcome.coverage;
        assert_eq!(cov.input_lines, 2);
        assert_eq!(cov.extracted_lines, 0);
        assert_eq!(cov.no_signal_lines, 2);
    }

    /// Unconfirmed provenance (mixed/unknown) extracts, but every memory is
    /// marked for review and downgraded — "not confirmed user" must never be
    /// treated as "user".
    #[test]
    fn test_extract_guarded_downgrades_unknown_provenance() {
        let text = "I prefer dark mode";
        for role in [SourceRole::Mixed, SourceRole::Unknown] {
            let guarded = Extractor::extract_guarded(text, role);
            assert!(guarded.rejection.is_none());
            assert!(guarded.downgraded);
            assert_eq!(guarded.outcome.memories.len(), 1);
            let mem = &guarded.outcome.memories[0];
            assert!(mem.tags.contains(&"review:required".to_string()));
            assert!(
                mem.confidence < 0.75,
                "downgraded confidence must be below the base 0.75"
            );
        }
    }

    /// User text extracts unchanged: no rejection, no downgrade.
    #[test]
    fn test_extract_guarded_user_text_is_trusted() {
        let text = "I prefer dark mode";
        let guarded = Extractor::extract_guarded(text, SourceRole::User);
        assert!(guarded.rejection.is_none());
        assert!(!guarded.downgraded);
        assert_eq!(guarded.outcome.memories.len(), 1);
        let mem = &guarded.outcome.memories[0];
        assert!(!mem.tags.contains(&"review:required".to_string()));
        assert!((mem.confidence - 0.75).abs() < 1e-9);
    }
}
