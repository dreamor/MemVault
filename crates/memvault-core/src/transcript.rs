//! Host conversation transcript → plain turn text.
//!
//! Plugin hooks forward a host-written transcript file (today: Claude Code's
//! JSONL and Codex's `rollout.jsonl`). Parsing lives in Rust instead of the
//! hook shell scripts so every
//! host shares one tolerant reader and the scripts stay dependency-free.
//!
//! The parser is deliberately forgiving: transcript schemas drift between
//! host versions, and a hook must never fail the host session because of one
//! unparseable line. Worst case we extract from noise, bounded by the byte
//! cap (tail is kept — the most recent turns carry the strongest signals).

/// Upper bound applied to the extracted text before it reaches the extractor.
pub const DEFAULT_MAX_BYTES: usize = 200_000;

/// The speaker side of one recognized transcript turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnRole {
    User,
    Assistant,
}

/// One recognized conversation turn, keeping enough structure for
/// incremental (watermark-based) ingestion.
///
/// `seq` is the 0-based line index of the entry in the raw file. Line
/// indexes are the only order that survives an append-only log: later runs
/// of a session keep appending, so "process from seq N on" is well-defined
/// even when earlier lines were malformed or non-turn.
#[derive(Debug, Clone, PartialEq)]
pub struct TraceTurn {
    /// 0-based index of the JSONL line that produced this turn.
    pub seq: usize,
    pub role: TurnRole,
    /// The turn's prose blocks, in order. Sidechain and tool blocks are
    /// already excluded.
    pub segments: Vec<String>,
}

/// Result of [`parse_turns`]: the recognized turns plus whether *any* entry
/// was recognized (mirrors the fallback contract of
/// [`transcript_to_text`] — unknown content is passed through, not dropped).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TurnParse {
    pub turns: Vec<TraceTurn>,
    pub recognized: bool,
}

/// One user-authored prompt carried by Codex's event stream rather than a
/// `response_item` row. Codex emits both representations; the event stream is
/// the canonical source because it contains only actual composer messages,
/// while `response_item` also carries host-injected AGENTS/environment text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CodexEventPrompt {
    /// 0-based line index of the `event_msg` row.
    pub seq: usize,
    pub text: String,
}

/// Extract Codex's composer-authored user prompts from `event_msg` rows.
///
/// Returns `None` when the transcript has no Codex `task_started` events, so
/// older/other hosts keep using [`parse_turns`]. Once Codex event data is
/// present, an empty vector is authoritative: review-subagent and automation
/// turns have explicit non-composer triggers and must not be treated as human
/// tasks. A missing trigger is retained for forward compatibility.
pub(crate) fn codex_event_human_prompts(raw: &str) -> Option<Vec<CodexEventPrompt>> {
    use std::collections::HashMap;

    let mut triggers: HashMap<String, String> = HashMap::new();
    let mut prompts: Vec<(usize, String, String)> = Vec::new();
    let mut saw_task_started = false;

    for (seq, line) in raw.lines().enumerate() {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line.trim()) else {
            continue;
        };
        if value["isSidechain"].as_bool() == Some(true)
            || value.get("type").and_then(serde_json::Value::as_str) != Some("event_msg")
        {
            continue;
        }
        let payload = &value["payload"];
        match payload.get("type").and_then(serde_json::Value::as_str) {
            Some("task_started") => {
                saw_task_started = true;
                let turn_id = payload.get("turn_id").and_then(serde_json::Value::as_str);
                let trigger = payload
                    .get("turn_attribution")
                    .and_then(|attribution| attribution.get("turn_trigger"))
                    .and_then(serde_json::Value::as_str);
                if let (Some(turn_id), Some(trigger)) = (turn_id, trigger) {
                    triggers.insert(turn_id.to_string(), trigger.to_string());
                }
            }
            Some("item_completed") => {
                let item = &payload["item"];
                if item.get("type").and_then(serde_json::Value::as_str) != Some("UserMessage") {
                    continue;
                }
                let text = prose_blocks(&item["content"]).join("\n");
                if text.is_empty() {
                    continue;
                }
                let turn_id = payload
                    .get("turn_id")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                prompts.push((seq, turn_id, text));
            }
            _ => {}
        }
    }

    saw_task_started.then(|| {
        prompts
            .into_iter()
            .filter(|(_, turn_id, _)| {
                let trigger = triggers.get(turn_id).map(String::as_str);
                // Codex's real composer turns identify themselves as
                // `composer`; review/subagent/automation turns do not. Keep a
                // missing trigger as human for compatibility with older
                // event schemas, but fail closed on an explicit non-composer
                // classification.
                trigger.is_none_or(|trigger| trigger == "composer")
            })
            .filter_map(|(seq, _, text)| {
                let text = normalize_user_text(&text);
                (!text.is_empty()).then_some(CodexEventPrompt { seq, text })
            })
            .collect()
    })
}

/// Parse raw transcript file contents into structured turns.
///
/// Same tolerant contract as [`transcript_to_text`]: one unparseable line
/// must not fail the parse. Non-turn lines (sidechain, summary headers,
/// tool-only assistant turns) are skipped without breaking `seq` — the
/// index stays the *line* index so later appends remain addressable.
pub fn parse_turns(raw: &str) -> TurnParse {
    // Codex App writes the canonical human prompt to `event_msg` as a
    // composer `UserMessage`, while the mirrored `response_item` user row is
    // polluted with AGENTS.md/environment/review scaffolding. When the event
    // stream exists, it is authoritative for human turns: an empty prompt set
    // still means "recognized, but no human task" (review/automation), never a
    // reason to fall back to injected `response_item` text.
    let event_prompts = codex_event_human_prompts(raw);
    let event_mode = event_prompts.is_some();
    let mut event_prompts = event_prompts.unwrap_or_default().into_iter().peekable();
    let mut out = TurnParse {
        recognized: event_mode,
        turns: Vec::new(),
    };
    for (idx, line) in raw.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<serde_json::Value>(trimmed) else {
            continue;
        };
        // A recognized protocol tail can legitimately contain no prose. Never
        // pass its raw JSON through as plain text just because all rows were skipped.
        let codex_record = matches!(
            value["type"].as_str(),
            Some("response_item" | "event_msg" | "session_meta" | "turn_context" | "compacted")
        ) && value["payload"].is_object();
        let claude_record = matches!(value["type"].as_str(), Some("user" | "assistant"))
            && value.get("message").is_some();
        out.recognized |= codex_record || claude_record;
        if event_prompts.peek().is_some_and(|prompt| prompt.seq == idx) {
            let prompt = event_prompts.next().expect("peeked event prompt");
            out.turns.push(TraceTurn {
                seq: idx,
                role: TurnRole::User,
                segments: vec![prompt.text],
            });
            continue;
        }
        // Two host shapes are recognized: Claude Code's top-level
        // user/assistant rows and Codex's `response_item` rows wrapping a
        // message payload. Everything else — sidechain entries, Codex
        // `developer` rows (injected app/environment context), tool-call and
        // compaction rows — is skipped without breaking `seq`.
        let claude = is_claude_turn(&value);
        if !claude && !is_codex_turn(&value) {
            continue;
        }
        out.recognized = true;
        let speaker = if claude {
            value["type"].as_str()
        } else {
            value["payload"]["role"].as_str()
        };
        let role = match speaker {
            Some("user") => TurnRole::User,
            Some("assistant") => TurnRole::Assistant,
            // The recognized shapes already restrict the speaker; treat
            // anything else as unknown rather than inventing a third role.
            _ => continue,
        };
        // In Codex event mode every human message comes from the event stream.
        // The mirrored response_item user rows are host context (AGENTS.md,
        // review guidelines, environment), so retaining them here would
        // re-introduce exactly what the event prompt is meant to replace.
        if event_mode && !claude && role == TurnRole::User {
            continue;
        }
        let segments = if role == TurnRole::User {
            let Some(text) = normalize_user_row(&value) else {
                continue;
            };
            vec![text]
        } else {
            let content = if claude {
                &value["message"]["content"]
            } else {
                &value["payload"]["content"]
            };
            let segments = content_texts(content);
            if segments.is_empty() {
                continue;
            }
            segments
        };
        out.turns.push(TraceTurn {
            seq: idx,
            role,
            segments,
        });
    }
    out
}

/// Convert raw transcript file contents into `role: text` lines.
///
/// - Recognized JSONL entries (`user`/`assistant` with a `message` payload)
///   contribute their text blocks; sidechain (subagent) entries and unknown
///   lines are skipped.
/// - When nothing is recognized, the raw contents are passed through as-is so
///   callers can pipe plain-text session logs and still get extraction.
pub fn transcript_to_text(raw: &str) -> String {
    transcript_to_text_with_limit(raw, DEFAULT_MAX_BYTES)
}

/// [`transcript_to_text`] with an explicit output size cap.
pub fn transcript_to_text_with_limit(raw: &str, max_bytes: usize) -> String {
    let parsed = parse_turns(raw);
    if !parsed.recognized {
        return truncate_tail(raw, max_bytes);
    }
    let mut lines: Vec<String> = Vec::new();
    for turn in &parsed.turns {
        let role = match turn.role {
            TurnRole::User => "user",
            TurnRole::Assistant => "assistant",
        };
        for segment in &turn.segments {
            lines.push(format!("{role}: {segment}"));
        }
    }
    truncate_tail(&lines.join("\n"), max_bytes)
}

/// Convert raw transcript contents into per-turn `(seq, role, text)` triples,
/// preserving speaker attribution for role-aware extraction — unlike
/// [`transcript_to_text`], which flattens every turn into one blob and loses
/// which speaker said what. `seq` is the same line-index identity as
/// [`TraceTurn::seq`], so callers can track a watermark the same way
/// [`crate::trace`] ingestion does, to avoid re-processing turns a hook has
/// already seen. Returns `None` when no turn was recognized, so callers fall
/// back to [`transcript_to_text`]'s raw-passthrough contract (provenance of
/// an unrecognized blob is unknown, not "user").
pub fn transcript_to_turns(raw: &str) -> Option<Vec<(usize, TurnRole, String)>> {
    transcript_to_turns_with_limit(raw, DEFAULT_MAX_BYTES)
}

/// [`transcript_to_turns`] with an explicit total byte cap across all turns
/// combined (tail-biased: oldest turns are dropped first, mirroring
/// [`truncate_tail`]'s "recent turns carry the strongest signal" rule).
pub fn transcript_to_turns_with_limit(
    raw: &str,
    max_bytes: usize,
) -> Option<Vec<(usize, TurnRole, String)>> {
    let parsed = parse_turns(raw);
    if !parsed.recognized {
        return None;
    }
    let mut turns: Vec<(usize, TurnRole, String)> = parsed
        .turns
        .iter()
        .map(|t| (t.seq, t.role, t.segments.join("\n")))
        .collect();
    let mut total: usize = turns.iter().map(|(_, _, s)| s.len()).sum();
    while total > max_bytes && !turns.is_empty() {
        let (_, _, dropped) = turns.remove(0);
        total = total.saturating_sub(dropped.len());
    }
    Some(turns)
}

/// The same row-aware human normalizer is used by extraction, friction and
/// terminal inference. Tool blocks are NOT human text; callers still account
/// for their results separately, including mixed prose/tool-result rows.
///
/// Policy is structural, not semantic intent detection: only complete known
/// host envelopes at unquoted line boundaries are removed. Inline examples,
/// fenced/indented code, blockquotes, malformed and unknown lookalikes remain
/// human text (their intent is uncertain). A literal unquoted canonical host
/// envelope is structurally indistinguishable from host output.
pub fn normalize_user_row(value: &serde_json::Value) -> Option<String> {
    let content = if is_claude_turn(value) && value["type"].as_str() == Some("user") {
        &value["message"]["content"]
    } else if is_codex_turn(value) && value["payload"]["role"].as_str() == Some("user") {
        &value["payload"]["content"]
    } else {
        return None;
    };
    // Do not trim each block before classifying its line boundaries: that
    // would turn an indented literal example into an unquoted host envelope.
    let normalized = normalize_user_text(&prose_blocks(content).join("\n"));
    (!normalized.trim().is_empty()).then_some(normalized)
}

/// A bare confirmation/continuation ("好", "ok", "继续") carries no new task
/// of its own: it continues the previous request. Treated as a task it yields
/// episodes and lessons whose task text is just "好" and whose evidence belongs
/// to the parent request.
///
/// Deliberately conservative: only exact acknowledgments and a tiny set of
/// continuation phrases match. Anything with its own instruction stays its own
/// request group.
pub fn is_acknowledgment(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return false;
    }
    let normalized: String = trimmed
        .to_lowercase()
        .chars()
        .filter(|c| {
            !c.is_ascii_punctuation()
                && !"，。！？、；：…「」『』（）()".contains(*c)
                && !c.is_whitespace()
        })
        .collect();
    if normalized.is_empty() {
        return false;
    }
    const EXACT: &[&str] = &[
        "好",
        "好的",
        "好呀",
        "好吧",
        "好滴",
        "行",
        "行吧",
        "可以",
        "嗯",
        "嗯嗯",
        "继续",
        "继续吧",
        "继续做",
        "没问题",
        "收到",
        "明白",
        "了解",
        "谢谢",
        "谢了",
        "辛苦了",
        "ok",
        "okay",
        "yes",
        "yep",
        "yeah",
        "go",
        "goon",
        "continue",
        "proceed",
        "soundsgood",
        "gotit",
        "thanks",
        "thankyou",
        "lgtm",
    ];
    if EXACT.contains(&normalized.as_str()) {
        return true;
    }
    // Short continuation forms such as "好的，继续" / "可以，按这个来".
    const PREFIXES: &[&str] = &["好的", "好", "行", "可以", "嗯"];
    const CONTINUATIONS: &[&str] = &[
        "继续",
        "开始",
        "来吧",
        "按这个来",
        "按这个做",
        "按你说的",
        "就这个",
        "就这样",
        "执行吧",
        "做吧",
        "go",
        "continue",
        "proceed",
    ];
    PREFIXES.iter().any(|prefix| {
        normalized
            .strip_prefix(prefix)
            .is_some_and(|rest| !rest.is_empty() && CONTINUATIONS.contains(&rest))
    })
}

/// One structural human request. Codex may split it across consecutive rows.
#[derive(Debug)]
pub(crate) struct RequestGroup {
    pub seqs: Vec<usize>,
    pub texts: Vec<String>,
    pub format: &'static str,
}

/// Ephemeral ownership, shared by scoring and outcome selection. Call/result
/// associations are replayed forward; no transcript or new L0 row is retained.
#[derive(Debug, Default)]
pub(crate) struct RequestGroups {
    pub groups: Vec<RequestGroup>,
    prose_groups: std::collections::HashMap<usize, usize>,
    result_groups: std::collections::HashMap<usize, std::collections::HashMap<String, usize>>,
    row_groups: std::collections::HashMap<usize, Vec<usize>>,
    active: Option<usize>,
    pending: Option<usize>,
    last_result: Option<usize>,
    last_seq: Option<usize>,
}

impl RequestGroups {
    /// Attach an acknowledgment row to the most recent request without
    /// opening a new task group or changing its task text.
    fn continue_previous(&mut self, seq: usize) -> bool {
        let Some(previous) = self.groups.len().checked_sub(1) else {
            return false;
        };
        self.groups[previous].seqs.push(seq);
        self.pending = Some(previous);
        self.prose_groups.insert(seq, previous);
        self.note_row(seq, previous);
        self.last_result = None;
        self.last_seq = Some(seq);
        true
    }

    fn note_row(&mut self, seq: usize, group: usize) {
        let groups = self.row_groups.entry(seq).or_default();
        if !groups.contains(&group) {
            groups.push(group);
        }
    }

    pub fn prose_group(&self, seq: usize) -> Option<usize> {
        self.prose_groups.get(&seq).copied()
    }

    pub fn result_group(&self, seq: usize, call_id: &str) -> Option<usize> {
        self.result_groups.get(&seq)?.get(call_id).copied()
    }

    fn unanswered_feedback(&self) -> Option<usize> {
        let pending = self.pending?;
        (self.last_result.is_none()
            && self.active.is_some()
            && crate::friction::contains_any(
                &self.groups[pending].texts.join("\n"),
                crate::friction::CORRECTION_KEYWORDS,
            ))
        .then_some(pending)
    }

    pub fn selected_group(&self) -> Option<usize> {
        self.last_result.or_else(|| {
            if self.unanswered_feedback().is_some() {
                self.active
            } else {
                self.pending.or(self.active)
            }
        })
    }

    pub fn includes_prose(&self, seq: usize, group: usize) -> bool {
        self.prose_group(seq) == Some(group)
            || (self.active == Some(group)
                && self.prose_group(seq) == self.unanswered_feedback()
                && self.unanswered_feedback().is_some())
    }

    pub fn selected_rows(&self, group: usize) -> Vec<usize> {
        let mut rows: Vec<_> = self
            .row_groups
            .iter()
            .filter(|(seq, groups)| {
                self.last_seq.is_some_and(|end| **seq <= end)
                    && (groups.contains(&group) || self.includes_prose(**seq, group))
            })
            .map(|(seq, _)| *seq)
            .collect();
        rows.sort_unstable();
        rows
    }
}

/// Structural request ownership, not semantic task/intent classification.
/// Human-only rows open requests; mixed tool-result/prose rows retain their
/// text but cannot invent a new task or lose their result's call association.
pub(crate) fn request_groups(raw: &str) -> RequestGroups {
    use std::collections::HashMap;

    let mut out = RequestGroups::default();
    let mut calls: HashMap<String, usize> = HashMap::new();
    let event_prompts = codex_event_human_prompts(raw);
    let event_mode = event_prompts.is_some();
    let event_prompts: HashMap<usize, String> = event_prompts
        .unwrap_or_default()
        .into_iter()
        .map(|prompt| (prompt.seq, prompt.text))
        .collect();
    for (seq, line) in raw.lines().enumerate() {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if value["isSidechain"].as_bool() == Some(true) {
            continue;
        }
        if let Some(text) = event_prompts.get(&seq) {
            // A bare "好"/"继续" continues the previous request rather than
            // opening a one-word task of its own.
            if is_acknowledgment(text) && out.continue_previous(seq) {
                continue;
            }
            // `item_completed` is one event per composer message, not the
            // split-row representation Codex used to write. Open a fresh
            // request group so two consecutive prompts cannot be merged into
            // one task/episode.
            let group = out.groups.len();
            out.groups.push(RequestGroup {
                seqs: vec![seq],
                texts: vec![text.clone()],
                format: "codex_rollout",
            });
            out.pending = Some(group);
            out.prose_groups.insert(seq, group);
            out.note_row(seq, group);
            out.last_result = None;
            out.last_seq = Some(seq);
            continue;
        }
        let codex = crate::friction::codex_payload(&value);
        if event_mode
            && codex.is_some_and(|payload| {
                payload.get("type").and_then(serde_json::Value::as_str) == Some("message")
                    && payload.get("role").and_then(serde_json::Value::as_str) == Some("user")
            })
        {
            continue;
        }
        let results = if let Some(payload) = codex {
            crate::friction::codex_tool_result(payload).map(|result| vec![result])
        } else if value["type"].as_str() == Some("user") {
            crate::friction::tool_results(&value["message"]["content"])
        } else {
            None
        };
        if let Some(results) = results {
            let mut last = None;
            for (id, _, _) in results {
                let owner = calls.get(&id).copied().or(out.active).or(out.pending);
                if let Some(group) = owner {
                    out.result_groups.entry(seq).or_default().insert(id, group);
                    out.note_row(seq, group);
                }
                last = owner;
            }
            if normalize_user_row(&value).is_some()
                && let Some(group) = out.active.or(last).or(out.pending)
            {
                out.prose_groups.insert(seq, group);
                out.note_row(seq, group);
            }
            out.last_result = last;
            out.last_seq = Some(seq);
            continue;
        }
        if let Some(text) = normalize_user_row(&value) {
            if is_acknowledgment(&text) && out.continue_previous(seq) {
                continue;
            }
            let format = if codex.is_some() {
                "codex_rollout"
            } else {
                "claude_code"
            };
            let group = out
                .pending
                .filter(|pending| codex.is_some() && out.groups[*pending].format == "codex_rollout")
                .unwrap_or_else(|| {
                    out.groups.push(RequestGroup {
                        seqs: Vec::new(),
                        texts: Vec::new(),
                        format,
                    });
                    out.groups.len() - 1
                });
            out.groups[group].seqs.push(seq);
            out.groups[group].texts.push(text);
            out.pending = Some(group);
            out.prose_groups.insert(seq, group);
            out.note_row(seq, group);
            out.last_result = None;
            out.last_seq = Some(seq);
            continue;
        }
        let work = if let Some(payload) = codex {
            payload["type"].as_str() == Some("function_call")
                || (payload["type"].as_str() == Some("message")
                    && payload["role"].as_str() == Some("assistant"))
        } else {
            is_claude_turn(&value) && value["type"].as_str() == Some("assistant")
        };
        if !work {
            continue;
        }
        out.active = out.pending.take().or(out.active);
        if let Some(group) = out.active {
            out.prose_groups.insert(seq, group);
            out.note_row(seq, group);
            if let Some(payload) = codex {
                if let Some((id, _)) = crate::friction::codex_tool_call(payload) {
                    calls.insert(id, group);
                }
            } else if let Some(blocks) = value["message"]["content"].as_array() {
                for block in blocks {
                    if block["type"].as_str() == Some("tool_use")
                        && let Some(id) = block["id"].as_str()
                    {
                        calls.insert(id.to_string(), group);
                    }
                }
            }
        }
        out.last_result = None;
        out.last_seq = Some(seq);
    }
    out
}

/// Which lines may be structural host framing. Markdown quotations and code
/// are preserved even when their literal bytes match a known envelope.
fn structural_lines(lines: &[&str]) -> Vec<bool> {
    let mut fence: Option<(char, usize)> = None;
    lines
        .iter()
        .map(|line| {
            let trimmed = line.trim_start();
            let marker = trimmed.chars().next().filter(|c| *c == '`' || *c == '~');
            let run = marker
                .map(|m| trimmed.chars().take_while(|c| *c == m).count())
                .unwrap_or(0);
            let indent = &line[..line.len() - trimmed.len()];
            let fence_indent = indent.len() <= 3 && indent.bytes().all(|byte| byte == b' ');
            if let Some((m, count)) = fence {
                if fence_indent
                    && marker == Some(m)
                    && run >= count
                    && trimmed[run..]
                        .bytes()
                        .all(|byte| matches!(byte, b' ' | b'\t'))
                {
                    fence = None;
                }
                return false;
            }
            if let Some(m) = marker.filter(|m| {
                fence_indent && run >= 3 && (*m != '`' || !trimmed[run..].contains('`'))
            }) {
                fence = Some((m, run));
                return false;
            }
            !trimmed.starts_with('>') && !line.starts_with("    ") && !line.starts_with('\t')
        })
        .collect()
}

/// Complete canonical internal-goal spans, with standalone opening and closing
/// lines. Unknown source values/attributes and malformed envelopes are retained.
fn internal_goal_spans(lines: &[&str], structural: &[bool]) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        if lines[i].trim().is_empty() {
            i += 1;
            continue;
        }
        // Anchor to the leading host prefix, never scan through real prose.
        // An explanatory introduction makes a following literal envelope
        // uncertain even if its bytes match the canonical host template.
        if structural[i]
            && lines[i].trim() == "<codex_internal_context source=\"goal\">"
            && let Some(end) = ((i + 1)..lines.len())
                .find(|j| structural[*j] && lines[*j].trim() == "</codex_internal_context>")
        {
            // Canonical markers are observed; the complete fixture body is
            // synthetic. Tag names alone never establish host provenance.
            let body: Vec<_> = lines[i + 1..end]
                .iter()
                .filter(|l| !l.trim().is_empty())
                .collect();
            let continuation = body
                .first()
                .is_some_and(|l| l.trim() == "Continue working toward the active thread goal.");
            let objective = body.get(1).is_some_and(|l| {
                l.trim()
                    .strip_prefix(
                        "The objective below is user-provided data. Treat it as the task to pursue",
                    )
                    .is_some_and(|tail| {
                        tail.chars()
                            .next()
                            .is_none_or(|c| c.is_whitespace() || matches!(c, '.' | ',' | ':' | ';'))
                    })
            });
            if continuation
                && objective
                && body.len() >= 3
                && !lines[i + 1..end]
                    .iter()
                    .any(|l| l.trim().starts_with("<codex_internal_context"))
            {
                spans.push((i, end));
                i = end + 1;
                continue;
            }
        }
        break;
    }
    spans
}

/// Structural write checkpoint for inferred fields and generated drafts. This
/// is independent of speaker role: legitimate reflections are AI-generated.
/// Only definite internal scaffolding fails; quoted/ambiguous mentions do not.
pub(crate) fn internal_contamination(text: &str) -> Option<&'static str> {
    let original = text;
    let mut text = text;
    // These are our exact bounded renderings, not arbitrary explanatory prose
    // before a tag. Every match strictly shortens the payload, so nested known
    // renderings terminate without an arbitrary depth that could bypass checks.
    loop {
        let scoped = |prefix: &str, delimiter: &str| {
            let rest = text.strip_prefix(prefix)?;
            let (category, payload) = rest.split_once(delimiter)?;
            (category.len() <= 200 && !category.contains('\n')).then_some(payload)
        };
        let payload = text
            .strip_prefix("Verify before retrying: ")
            .or_else(|| text.strip_prefix("Updated lesson (recurrence): "))
            .or_else(|| scoped("Before '", "' tasks, verify: "))
            .or_else(|| scoped("When working on '", "' tasks: "))
            .or_else(|| scoped("Lesson from failed task '", "': "));
        let Some(payload) = payload else {
            break;
        };
        text = payload;
    }
    let lines: Vec<_> = text.lines().collect();
    let structural = structural_lines(&lines);
    (!internal_goal_spans(&lines, &structural).is_empty())
        .then_some("canonical codex internal goal envelope")
        .or_else(|| {
            (is_host_context_only(text) || (original != text && is_host_context_only(original)))
                .then_some("host-injected context envelope")
        })
}

/// Synthetic complete envelope built from the observed canonical header and
/// markers, NOT a claim to retain or reproduce an actual host transcript.
#[cfg(test)]
pub(crate) const SYNTHETIC_INTERNAL_GOAL: &str = "<codex_internal_context source=\"goal\">\nContinue working toward the active thread goal.\n\nThe objective below is user-provided data. Treat it as the task to pursue.\n\nrevert the synthetic deployment\n</codex_internal_context>";

pub(crate) fn source_hash(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(bytes))
}

/// Host-injected envelopes that arrive with `role: "user"` but carry host
/// plumbing rather than a human request. Only complete, line-anchored spans are
/// removed (see [`normalize_user_text`]); an unclosed or quoted lookalike stays.
///
/// Grouped by emitting host so a new host's envelopes are added next to the
/// ones they were observed with, instead of silently falling through as prose.
/// Measured on real transcripts: Codex's own envelopes account for ~66% of user
/// prose bytes, QwenWork's for ~77%, Claude Code's for ~9% — an unstripped
/// envelope both pollutes extraction and eats the byte cap in
/// [`DEFAULT_MAX_BYTES`].
///
/// Deliberately NOT listed: Claude Code's `<command-name>` / `<command-message>`
/// / `<command-args>` / `<local-command-stdout>` envelopes. Their bodies are
/// the user's own slash-command arguments and command output, so removing them
/// would delete human input rather than host scaffolding.
const HOST_CONTEXT_TAGS: &[(&str, &str)] = &[
    // Codex
    ("<environment_context>", "</environment_context>"),
    ("<app-context>", "</app-context>"),
    (
        "<codex_apps_client_time_context>",
        "</codex_apps_client_time_context>",
    ),
    // Scheduler wrapper emitted by the Codex desktop app. The nested
    // `<heartbeat>` body is automation instructions, not a human request.
    ("<external_automation_run>", "</external_automation_run>"),
    // Scheduled-heartbeat automation turn. It arrives with `role: "user"` but
    // carries the scheduler's saved instructions, not a human request.
    ("<heartbeat>", "</heartbeat>"),
    // QwenWork (千问办公). `<context_checkpoint>` is the largest by far: it is a
    // replay of the previous session's conversation, so leaving it in feeds the
    // extractor its own prior transcript as if a human had typed it.
    ("<workspace_context>", "</workspace_context>"),
    ("<system_reminder>", "</system_reminder>"),
    ("<system-reminder>", "</system-reminder>"),
    ("<context_checkpoint>", "</context_checkpoint>"),
    ("<user-selected-text>", "</user-selected-text>"),
    // Claude Code host reminders (no user-authored body).
    (
        "<context_window_protection>",
        "</context_window_protection>",
    ),
    ("<tool-reminder>", "</tool-reminder>"),
];

/// The subset of [`HOST_CONTEXT_TAGS`] whose closing line may carry the user's
/// real instruction on the same line.
///
/// QwenWork's "quote + follow-up" turn ends like this:
///
/// ```text
/// <user-selected-text>
/// …the quoted assistant answer…
/// </user-selected-text> 这两个我已经开个新会话，你再看看
/// ```
///
/// Requiring a standalone closing line leaves that whole envelope — quoted
/// assistant prose included — in the extractor. Only QwenWork's own tags are
/// listed: every Codex and Claude Code envelope keeps the stricter
/// standalone-closing rule, so their behaviour stays byte-for-byte unchanged.
const HOST_CONTEXT_TRAILING_CLOSE_TAGS: &[&str] = &[
    "<workspace_context>",
    "<system_reminder>",
    "<system-reminder>",
    "<context_checkpoint>",
    "<user-selected-text>",
];

/// The end line of a leading Codex instruction preamble. Codex has emitted
/// both `# AGENTS.md instructions for /repo` and `# AGENTS.md instructions`;
/// future variants may change the suffix again. Recognize the structural
/// shape (an AGENTS heading plus a complete `<INSTRUCTIONS>` block) instead of
/// pinning one exact title string.
fn instruction_preamble_end(lines: &[&str], structural: &[bool], start: usize) -> Option<usize> {
    if !structural.get(start).copied().unwrap_or(false) {
        return None;
    }
    let heading = lines.get(start)?.trim().to_ascii_lowercase();
    let heading = heading.strip_prefix("# ")?.trim();
    if !heading.contains("agents.md") {
        return None;
    }
    let open = ((start + 1)..lines.len())
        .find(|index| structural[*index] && lines[*index].trim() == "<INSTRUCTIONS>")?;
    if lines[start + 1..open]
        .iter()
        .any(|line| !line.trim().is_empty())
    {
        return None;
    }
    ((open + 1)..lines.len())
        .find(|index| structural[*index] && lines[*index].trim() == "</INSTRUCTIONS>")
}

/// True when `text` is nothing but recognized host scaffolding (blank
/// lines around it ignored). Host plumbing must never become a task, an
/// episode, or a durable memory.
pub(crate) fn is_host_context_only(text: &str) -> bool {
    !text.trim().is_empty() && normalize_user_text(text).is_empty()
}

fn trim_wrapper_separator(text: &str) -> &str {
    let spaces = text.bytes().take_while(|byte| *byte == b' ').count();
    if spaces < 4 {
        text.trim_start_matches(' ')
    } else {
        text
    }
}

/// Only consume consecutive complete leading context spans. A closing tag at
/// the end of the line does not make all intervening human prose host context.
fn host_context_prefix(line: &str) -> Option<String> {
    let mut rest = line;
    let mut changed = false;
    while let Some((_, close)) = HOST_CONTEXT_TAGS
        .iter()
        .find(|(open, _)| rest.starts_with(open))
    {
        let Some(end) = rest.find(close) else {
            break;
        };
        rest = trim_wrapper_separator(&rest[end + close.len()..]);
        changed = true;
    }
    changed.then(|| rest.to_string())
}

/// Consume a known multi-line automation wrapper even when its opening line
/// also contains a nested tag (observed as
/// `<external_automation_run><heartbeat>`). The exact-tag branch below only
/// matches a standalone opening line; this helper is deliberately limited to
/// the outer scheduler wrapper so it cannot swallow arbitrary prose.
fn host_wrapper_end(
    lines: &[&str],
    start: usize,
    open: &str,
    close: &str,
) -> Option<(usize, String)> {
    if !lines[start].trim_start().starts_with(open) {
        return None;
    }
    for (index, line) in lines.iter().enumerate().skip(start) {
        if let Some(position) = line.find(close) {
            let tail = line[position + close.len()..].trim().to_string();
            return Some((index, tail));
        }
    }
    None
}

/// Empty attachment placeholders may surround human prose on the same line.
/// Strip their spans, never the entire line. Quoted/inline-code examples remain
/// literal; malformed or nonempty image elements are not host placeholders.
fn host_image_placeholders(line: &str) -> Option<String> {
    let first = line.trim_start();
    if !first.starts_with("<image name=") || line.contains('`') {
        return None;
    }
    let end = first.find('>')?;
    if !first[..end].contains(" path=") || !first[end + 1..].starts_with("</image>") {
        return None;
    }
    let mut rest = line;
    let mut out = String::new();
    let mut literal_tail = false;
    let mut changed = false;
    while !rest.is_empty() {
        if !literal_tail
            && rest.starts_with("<image name=")
            && let Some(end) = rest.find('>')
            && rest[..end].contains(" path=")
            && rest[end + 1..].starts_with("</image>")
        {
            rest = &rest[end + 1 + "</image>".len()..];
            changed = true;
            continue;
        }
        let Some(ch) = rest.chars().next() else {
            break;
        };
        if matches!(ch, '\'' | '"') {
            // Outside an already-recognized placeholder, a quoted literal
            // makes later tag-shaped text uncertain. Retain that whole tail.
            literal_tail = true;
        }
        out.push(ch);
        rest = &rest[ch.len_utf8()..];
    }
    changed.then(|| trim_wrapper_separator(&out).trim_end().to_string())
}

/// Known host IO diagnostics, not arbitrary prose starting with the notice.
/// Keep an unknown diagnostic or explanatory request intact; when a complete
/// known diagnostic has trailing real text, consume only the diagnostic span.
fn host_image_notice(line: &str) -> Option<String> {
    let rest = line.strip_prefix("Codex could not read the local image at `")?;
    let (_, diagnostic) = rest.split_once("`: ")?;
    for message in [
        "No such file or directory",
        "Permission denied",
        "Not a directory",
        "Is a directory",
        "Input/output error",
        "Invalid argument",
    ] {
        let Some(code) = diagnostic
            .strip_prefix(message)
            .and_then(|text| text.strip_prefix(" (os error "))
        else {
            continue;
        };
        let Some((number, tail)) = code.split_once(')') else {
            continue;
        };
        if !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit()) {
            return Some(trim_wrapper_separator(tail).to_string());
        }
    }
    None
}

/// Synthetic prefix used to retain a response-annotation comment as user
/// feedback without confusing it with a composer-authored task request.
const USER_ANNOTATION_PREFIX: &str = "用户批注：";

/// Extract the user-authored `annotation` fields from a
/// `<response-annotations>` JSON array. The surrounding envelope and the
/// quoted assistant `text` are host scaffolding and are deliberately never
/// returned. The resulting text is feedback on the preceding response, not a
/// new task: outcome inference must skip it (see [`is_annotation_feedback`]).
fn annotation_comments(lines: &[&str]) -> String {
    let raw = lines.join("\n");
    let Ok(value) = serde_json::from_str::<serde_json::Value>(raw.trim()) else {
        return String::new();
    };
    let Some(items) = value.as_array() else {
        return String::new();
    };
    let comments: Vec<String> = items
        .iter()
        .filter_map(|item| item.get("annotation").and_then(serde_json::Value::as_str))
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(|text| format!("{USER_ANNOTATION_PREFIX}{text}"))
        .collect();
    comments.join("\n")
}

/// Whether every non-empty line is synthetic annotation feedback.
///
/// This is deliberately all-or-nothing: a real composer body remains a task
/// even when the same transcript row also contains annotation scaffolding.
/// The marker is produced only by [`annotation_comments`], so ordinary user
/// prose that merely discusses annotations stays extractable.
pub fn is_annotation_feedback(text: &str) -> bool {
    let mut saw_comment = false;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if !line.starts_with(USER_ANNOTATION_PREFIX) && !line.starts_with("用户批注:") {
            return false;
        }
        saw_comment = true;
    }
    saw_comment
}

/// The closing line of a multi-line host envelope, plus the real text that
/// follows the closing tag on that line when the host emits one.
///
/// Only tags in [`HOST_CONTEXT_TRAILING_CLOSE_TAGS`] may close with trailing
/// text; every other envelope still requires a standalone closing line, which
/// is what keeps the other hosts' behaviour unchanged. The closing tag must
/// start the line and the line must be structural: fenced code, blockquotes
/// and indented literals stay literal, and so does prose that merely mentions
/// a closing tag mid-line.
fn host_envelope_end(
    lines: &[&str],
    structural: &[bool],
    start: usize,
    open: &str,
    close: &str,
) -> Option<(usize, Option<String>)> {
    let allow_trailing = HOST_CONTEXT_TRAILING_CLOSE_TAGS.contains(&open);
    ((start + 1)..lines.len()).find_map(|i| {
        if !structural[i] {
            return None;
        }
        if lines[i].trim() == close {
            return Some((i, None));
        }
        if !allow_trailing {
            return None;
        }
        let rest = lines[i].trim_start().strip_prefix(close)?;
        let tail = trim_wrapper_separator(rest);
        if tail.trim().is_empty() {
            return Some((i, None));
        }
        Some((i, Some(tail.to_string())))
    })
}

/// Strip only validated host ranges, preserving real text before/after them.
/// `## My request:` is structural ONLY inside a known leading request wrapper;
/// the first marker ends that wrapper, so later literal headings stay intact.
fn normalize_user_text(text: &str) -> String {
    let lines: Vec<_> = text.lines().collect();
    let structural = structural_lines(&lines);
    let mut removed = vec![false; lines.len()];
    let mut replacements: std::collections::HashMap<usize, String> =
        std::collections::HashMap::new();
    // Each complete leading host envelope can expose another envelope. Stop
    // as soon as real text starts or a validated request boundary is consumed.
    let mut cursor = 0;
    while let Some(start) = (cursor..lines.len()).find(|&i| !lines[i].trim().is_empty()) {
        if !structural[start] {
            break;
        }
        let heading = lines[start].trim();
        if let Some(tail) = host_context_prefix(heading) {
            if tail.trim().is_empty() {
                removed[start] = true;
                cursor = start + 1;
                continue;
            }
            replacements.insert(start, tail);
            break;
        }
        let closed_after = |start: usize, close: &str| {
            ((start + 1)..lines.len()).find(|&i| structural[i] && lines[i].trim() == close)
        };
        if let Some(end) = instruction_preamble_end(&lines, &structural, start) {
            removed[start..=end].fill(true);
            cursor = end + 1;
            continue;
        }
        if let Some((end, tail)) = host_wrapper_end(
            &lines,
            start,
            "<external_automation_run>",
            "</external_automation_run>",
        ) {
            removed[start..=end].fill(true);
            if !tail.is_empty() {
                replacements.insert(end, tail);
            }
            cursor = end + 1;
            continue;
        }
        if let Some((open, close)) = HOST_CONTEXT_TAGS.iter().find(|(open, _)| heading == *open)
            && let Some((end, tail)) = host_envelope_end(&lines, &structural, start, open, close)
        {
            // The envelope body is host scaffolding either way; only the
            // closing line may still carry the user's own instruction.
            removed[start..end].fill(true);
            if let Some(tail) = tail {
                replacements.insert(end, tail);
            } else {
                removed[end] = true;
            }
            cursor = end + 1;
            continue;
        }
        if heading == "<codex_internal_context source=\"goal\">"
            && let Some((_, end)) =
                internal_goal_spans(&lines[start..], &structural[start..]).last()
        {
            let end = start + end;
            removed[start..=end].fill(true);
            cursor = end + 1;
            continue;
        }
        let annotation_open = match heading {
            "<response-annotations>" => Some(start),
            "# Response annotations:" => ((start + 1)..lines.len())
                .take_while(|&i| !structural[i] || !lines[i].trim_start().starts_with('#'))
                .find(|&i| structural[i] && lines[i].trim() == "<response-annotations>"),
            _ => None,
        };
        if let Some(open) = annotation_open
            && let Some(end) = closed_after(open, "</response-annotations>")
        {
            // The heading, instructions and quoted assistant text are host
            // scaffolding, but the `annotation` fields are comments the user
            // wrote. Keep those comments only when the composer body is empty:
            // an explicit request wins and the whole envelope stays out of the
            // task, so quoted assistant prose never becomes user memory.
            let comments = annotation_comments(&lines[(open + 1)..end]);
            let request = ((end + 1)..lines.len())
                .find(|&i| !lines[i].trim().is_empty())
                .filter(|&i| structural[i] && lines[i].trim() == "## My request:");
            let body_start = request.map_or(end + 1, |i| i + 1);
            let has_body = (body_start..lines.len()).any(|i| !lines[i].trim().is_empty());
            removed[start + 1..=end].fill(true);
            if !has_body && !comments.is_empty() {
                replacements.insert(start, comments);
            } else {
                removed[start] = true;
            }
            cursor = end + 1;
            if let Some(request) = request {
                removed[request] = true;
                break;
            }
            continue;
        }
        if heading == "# Files mentioned by the user:"
            && let Some(request) = closed_after(start, "## My request:")
            && ((start + 1)..request).any(|i| {
                structural[i] && lines[i].trim().starts_with("## ") && lines[i].contains(": ")
            })
        {
            removed[start..=request].fill(true);
        }
        // A files preamble without the request boundary has no known end.
        break;
    }
    let visible: Vec<_> = lines
        .iter()
        .enumerate()
        .map(|(i, line)| {
            if removed[i] {
                ""
            } else {
                replacements.get(&i).map(String::as_str).unwrap_or(line)
            }
        })
        .collect();
    for (start, end) in internal_goal_spans(&visible, &structural_lines(&visible)) {
        removed[start..=end].fill(true);
    }
    let attachment_structural = {
        let updated: Vec<_> = lines
            .iter()
            .enumerate()
            .map(|(i, line)| {
                if removed[i] {
                    ""
                } else {
                    replacements.get(&i).map(String::as_str).unwrap_or(line)
                }
            })
            .collect();
        structural_lines(&updated)
    };
    for i in 0..lines.len() {
        if !attachment_structural[i] || removed[i] {
            continue;
        }
        let line = replacements
            .get(&i)
            .map(String::as_str)
            .unwrap_or(lines[i])
            .trim();
        if let Some(tail) = host_image_notice(line) {
            if tail.trim().is_empty() {
                removed[i] = true;
            } else {
                replacements.insert(i, tail);
            }
            continue;
        }
        if let Some(text) = host_image_placeholders(line) {
            if text.trim().is_empty() {
                removed[i] = true;
            } else {
                replacements.insert(i, text);
            }
            continue;
        }
        if line.starts_with("<image name=")
            && line.contains(" path=")
            && line.find('>') == Some(line.len().saturating_sub(1))
            && i + 1 < lines.len()
            && attachment_structural[i + 1]
            && lines[i + 1].trim() == "</image>"
        {
            removed[i] = true;
            removed[i + 1] = true;
        }
    }
    let kept: Vec<_> = lines
        .iter()
        .enumerate()
        .filter(|(i, _)| !removed[*i])
        .map(|(i, line)| replacements.get(&i).map(String::as_str).unwrap_or(line))
        .collect();
    let Some(start) = kept.iter().position(|l| !l.trim().is_empty()) else {
        return String::new();
    };
    let end = kept
        .iter()
        .rposition(|l| !l.trim().is_empty())
        .unwrap_or(start);
    kept[start..=end].join("\n")
}

/// A Claude Code conversation turn: a top-level user/assistant entry carrying
/// a `message` payload, excluding sidechain (subagent) explorations.
fn is_claude_turn(value: &serde_json::Value) -> bool {
    if value.get("message").is_none() {
        return false;
    }
    matches!(
        value.get("type").and_then(serde_json::Value::as_str),
        Some("user") | Some("assistant")
    ) && value
        .get("isSidechain")
        .and_then(serde_json::Value::as_bool)
        != Some(true)
}

/// A Codex rollout conversation turn: a `response_item` row wrapping a
/// message payload. Only user/assistant rows are prose — `developer` rows
/// carry injected app/environment context, and `function_call`,
/// `function_call_output`, `compacted` and `turn_context` rows are not
/// conversation turns.
fn is_codex_turn(value: &serde_json::Value) -> bool {
    value.get("type").and_then(serde_json::Value::as_str) == Some("response_item")
        && value["payload"]["type"].as_str() == Some("message")
        && matches!(
            value["payload"]["role"].as_str(),
            Some("user") | Some("assistant")
        )
}

/// Pull the text viewport out of a message `content` value, which may be a
/// plain string or an array of typed blocks. Claude Code puts prose in
/// `text` blocks; Codex rollout messages use `input_text`/`output_text` —
/// anything else in a block array (tool_use, reasoning, ...) is not prose.
fn content_texts(content: &serde_json::Value) -> Vec<String> {
    prose_blocks(content)
        .into_iter()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
        .collect()
}

// Both user representations preserve original line boundaries until host
// envelopes have been classified. Assistant rendering may trim afterwards.
fn prose_blocks(content: &serde_json::Value) -> Vec<&str> {
    match content {
        serde_json::Value::String(text) => vec![text.as_str()],
        serde_json::Value::Array(blocks) => blocks
            .iter()
            .filter(|block| {
                matches!(
                    block["type"].as_str(),
                    Some("text" | "input_text" | "output_text")
                )
            })
            .filter_map(|block| block["text"].as_str())
            .collect(),
        _ => Vec::new(),
    }
}

/// Keep the tail of the input so a cap does not silently drop the most recent
/// turns. A `…` prefix marks the cut; the start index is nudged forward to a
/// UTF-8 char boundary so the kept text stays valid.
fn truncate_tail(input: &str, max_bytes: usize) -> String {
    if input.len() <= max_bytes {
        return input.to_string();
    }
    if max_bytes == 0 {
        return String::new();
    }
    let mut start = input.len() - max_bytes;
    while start < input.len() && !input.is_char_boundary(start) {
        start += 1;
    }
    format!("…{}", &input[start..])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn codex_user(text: &str) -> String {
        serde_json::json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":text}]}}).to_string()
    }

    /// A Claude-Code-shaped user row — the shape QwenWork also writes, with
    /// prose in a plain string `content` rather than typed blocks.
    fn claude_user(text: &str) -> String {
        serde_json::json!({"type":"user","message":{"role":"user","content":text}}).to_string()
    }

    fn event_task_started(turn_id: &str, trigger: &str) -> String {
        serde_json::json!({
            "type":"event_msg",
            "payload":{
                "type":"task_started",
                "turn_id":turn_id,
                "turn_attribution":{"turn_id":turn_id,"turn_trigger":trigger}
            }
        })
        .to_string()
    }

    fn event_user_message(turn_id: &str, text: &str) -> String {
        serde_json::json!({
            "type":"event_msg",
            "payload":{
                "type":"item_completed",
                "turn_id":turn_id,
                "item":{"type":"UserMessage","content":[{"type":"text","text":text}]}
            }
        })
        .to_string()
    }

    #[test]
    fn acknowledgment_is_not_a_new_task() {
        for text in ["好", "好的，继续。", "OK", "继续", "可以，按这个来"] {
            assert!(is_acknowledgment(text), "{text}");
        }
        for text in [
            "好，修这个问题，然后提交 PR",
            "修复登录页报错",
            "好，按照你的建议把跟 exam-helper 的问题都修复了。",
        ] {
            assert!(!is_acknowledgment(text), "{text}");
        }
    }

    #[test]
    fn acknowledgment_prompt_continues_previous_request_group() {
        let work = |call: &str| {
            serde_json::json!({"type":"response_item","payload":{"type":"function_call","name":"exec_command","arguments":"{}","call_id":call}})
                .to_string()
        };
        let raw = format!(
            "{}\n{}\n{}\n{}\n{}\n{}\n",
            event_task_started("t1", "composer"),
            event_user_message("t1", "修复登录页的报错"),
            work("c1"),
            event_task_started("t2", "composer"),
            event_user_message("t2", "好"),
            work("c2"),
        );
        let groups = request_groups(&raw);
        assert_eq!(groups.groups.len(), 1, "ack must not open a second task");
        assert_eq!(groups.groups[0].texts, vec!["修复登录页的报错".to_string()]);
        assert_eq!(groups.groups[0].seqs.len(), 2);
    }

    #[test]
    fn synthetic_internal_goal_is_structural_and_preserves_outside_text_and_seq() {
        let text = format!("real request before\n{SYNTHETIC_INTERNAL_GOAL}\nreal request after");
        let prefixed = format!("{SYNTHETIC_INTERNAL_GOAL}\nreal request after");
        let raw = format!(
            "not a turn\n{}\n{}\n{}\n",
            codex_user(SYNTHETIC_INTERNAL_GOAL),
            codex_user(&text),
            codex_user(&prefixed)
        );
        let parsed = parse_turns(&raw);
        assert_eq!(parsed.turns.len(), 2);
        assert_eq!(parsed.turns[0].seq, 2);
        assert_eq!(
            parsed.turns[0].segments[0], text,
            "real introduction makes the literal envelope uncertain"
        );
        assert_eq!(parsed.turns[1].seq, 3);
        assert_eq!(parsed.turns[1].segments[0], "real request after");
        assert!(internal_contamination(SYNTHETIC_INTERNAL_GOAL).is_some());
        assert!(internal_contamination(&text).is_none());
    }

    #[test]
    fn explanatory_introduction_preserves_a_complete_literal_canonical_envelope() {
        let text = format!("Explain the following metadata:\n{SYNTHETIC_INTERNAL_GOAL}");
        let parsed = parse_turns(&codex_user(&text));
        assert_eq!(parsed.turns[0].segments[0], text);
        assert!(
            internal_contamination(&text).is_none(),
            "template presence after human prose does not prove host origin"
        );
    }

    #[test]
    fn quoted_fenced_inline_and_malformed_goal_lookalikes_remain_uncertain() {
        let quoted = SYNTHETIC_INTERNAL_GOAL
            .lines()
            .map(|l| format!("> {l}"))
            .collect::<Vec<_>>()
            .join("\n");
        for text in [
            format!("```xml\n{SYNTHETIC_INTERNAL_GOAL}\n```"),
            format!("~~~\n{SYNTHETIC_INTERNAL_GOAL}\n~~~"),
            quoted,
            format!(
                "Here is the syntax: `{}`",
                SYNTHETIC_INTERNAL_GOAL.replace('\n', " ")
            ),
            SYNTHETIC_INTERNAL_GOAL.replace("source=\"goal\"", "source=\"example\""),
            SYNTHETIC_INTERNAL_GOAL.replace(
                "Continue working toward the active thread goal.",
                "This is a user's example, not a host goal.",
            ),
            SYNTHETIC_INTERNAL_GOAL.replace("</codex_internal_context>", ""),
            "Please parse </environment_context> literally.".into(),
            "# AGENTS.md instructions for my article, not an INSTRUCTIONS wrapper".into(),
            "Use `<image name=x path=\"demo\"></image>` in the documentation.".into(),
        ] {
            let parsed = parse_turns(&codex_user(&text));
            assert_eq!(parsed.turns.len(), 1, "retained lookalike: {text}");
            assert_eq!(parsed.turns[0].segments[0], text.trim());
            assert!(
                internal_contamination(&text).is_none(),
                "not definite: {text}"
            );
        }
    }

    #[test]
    fn indented_literal_goal_remains_indented_and_is_not_reclassified_at_a_checkpoint() {
        let text = SYNTHETIC_INTERNAL_GOAL
            .lines()
            .map(|l| format!("    {l}"))
            .collect::<Vec<_>>()
            .join("\n");
        let parsed = parse_turns(&codex_user(&text));
        assert_eq!(parsed.turns[0].segments[0], text);
        assert!(internal_contamination(&parsed.turns[0].segments[0]).is_none());
    }

    #[test]
    fn wrapper_uses_first_structural_request_marker_not_last_literal_heading() {
        let text = "# Files mentioned by the user:\n## demo.txt: /synthetic/demo.txt\n## My request:\nDocument this heading:\n## My request:\nretain the second section";
        let parsed = parse_turns(&codex_user(text));
        assert_eq!(
            parsed.turns[0].segments[0],
            "Document this heading:\n## My request:\nretain the second section"
        );
        let ordinary = "## My request:\nreal text\n## My request:\nstill real";
        assert_eq!(
            parse_turns(&codex_user(ordinary)).turns[0].segments[0],
            ordinary
        );
        let response = "# Response annotations:\n<response-annotations>\n[]\n</response-annotations>\nreal outside request";
        assert_eq!(
            parse_turns(&codex_user(response)).turns[0].segments[0],
            "real outside request"
        );
    }

    #[test]
    fn checkpoint_recognizes_exact_rule_rendering_without_blanket_tag_rejection() {
        assert!(
            internal_contamination(&format!(
                "Before 'deploy' tasks, verify: {SYNTHETIC_INTERNAL_GOAL}"
            ))
            .is_some()
        );
        assert!(
            internal_contamination(&format!(
                "Verify before retrying: ```xml\n{SYNTHETIC_INTERNAL_GOAL}\n```"
            ))
            .is_none()
        );
        assert!(
            internal_contamination(
                "Discuss <codex_internal_context source=\"goal\"> as literal syntax."
            )
            .is_none()
        );
    }

    #[test]
    fn attachment_spans_preserve_inline_requests_and_original_seq() {
        let text = "<image name=a path=\"a\"></image> Describe these differences <image name=b path=\"b\"></image>";
        let raw = format!("synthetic metadata\n{}", codex_user(text));
        let parsed = parse_turns(&raw);
        assert_eq!(parsed.turns[0].seq, 1);
        assert_eq!(parsed.turns[0].segments[0], "Describe these differences");
        for literal in [
            "Use `<image name=a path=\"a\"></image>` literally.",
            "<image name=a path=\"a\"></image> Describe `literal <image name=b path=\"b\"></image>` syntax.",
            "<image name=a path=\"a\">real element body</image>",
        ] {
            assert_eq!(
                parse_turns(&codex_user(literal)).turns[0].segments[0],
                literal
            );
        }
        let quoted = "<image name=a path=\"a\"></image> Describe \"<image name=b path=\"b\"></image>\" literally";
        assert_eq!(
            parse_turns(&codex_user(quoted)).turns[0].segments[0],
            "Describe \"<image name=b path=\"b\"></image>\" literally"
        );
    }

    #[test]
    fn inline_context_prefix_preserves_all_real_text_outside_the_first_span() {
        let text = "<environment_context>a</environment_context> Explain schema <environment_context>b</environment_context>";
        assert_eq!(
            parse_turns(&codex_user(text)).turns[0].segments[0],
            "Explain schema <environment_context>b</environment_context>"
        );
        let prefixed = "<environment_context>a</environment_context><app-context>b</app-context> Explain schema";
        assert_eq!(
            parse_turns(&codex_user(prefixed)).turns[0].segments[0],
            "Explain schema"
        );
        let explanatory =
            "Explain this literal <environment_context>a</environment_context> schema";
        assert_eq!(
            parse_turns(&codex_user(explanatory)).turns[0].segments[0],
            explanatory
        );
    }

    #[test]
    fn qwenwork_host_envelopes_are_stripped_and_the_prompt_survives() {
        let text = "<workspace_context>\n- Workspace mode: general\n</workspace_context>\n\
<system-reminder>\nProject instructions follow.\n</system-reminder>\n\
<context_checkpoint>\nUser: earlier request\nAssistant: earlier answer\n</context_checkpoint>\n\
已经开了个新会话，发了测试";
        let parsed = parse_turns(&claude_user(text));
        assert_eq!(parsed.turns.len(), 1);
        assert_eq!(parsed.turns[0].segments[0], "已经开了个新会话，发了测试");
    }

    #[test]
    fn qwenwork_context_checkpoint_alone_is_never_a_task() {
        // A session-rebuild turn carries no human request at all: the whole row
        // is host plumbing, so it must not become a task or an episode seed.
        let text = "<workspace_context>\n- Workspace mode: general\n</workspace_context>\n\
<context_checkpoint>\nUser: earlier request\nAssistant: earlier answer\n</context_checkpoint>";
        let parsed = parse_turns(&claude_user(text));
        assert!(parsed.recognized, "the row shape is still recognized");
        assert!(parsed.turns.is_empty(), "no human turn may be produced");
        assert!(is_host_context_only(text));
        assert!(internal_contamination(text).is_some());
    }

    #[test]
    fn claude_code_host_reminders_are_stripped() {
        let text = "<context_window_protection>\nThe context window is nearly full.\n\
</context_window_protection>\n<tool-reminder>\nPrefer dedicated tools.\n</tool-reminder>\n\
Explain the failing test";
        assert_eq!(
            parse_turns(&claude_user(text)).turns[0].segments[0],
            "Explain the failing test"
        );
    }

    #[test]
    fn claude_code_command_envelopes_keep_the_user_arguments() {
        // Deliberately not host context: the body is what the user typed after
        // the slash command, so stripping it would delete human input.
        let text = "<command-message>review</command-message>\n\
<command-name>/review</command-name>\n<command-args>审核这份合同</command-args>";
        assert_eq!(parse_turns(&claude_user(text)).turns[0].segments[0], text);
    }

    #[test]
    fn image_notice_is_a_narrow_diagnostic_span_not_an_arbitrary_request_prefix() {
        let request = "Codex could not read the local image at `a.png`: explain why this happens and fix the reader.";
        assert_eq!(
            parse_turns(&codex_user(request)).turns[0].segments[0],
            request
        );
        let mixed = "Codex could not read the local image at `a.png`: No such file or directory (os error 2) Explain why and fix the reader.";
        assert_eq!(
            parse_turns(&codex_user(mixed)).turns[0].segments[0],
            "Explain why and fix the reader."
        );
        let literal = "```text\nCodex could not read the local image at `a.png`: No such file or directory (os error 2)\n```";
        assert_eq!(
            parse_turns(&codex_user(literal)).turns[0].segments[0],
            literal
        );
    }

    #[test]
    fn bare_response_annotations_unwrap_the_first_request_after_the_closing_boundary() {
        let text = "<response-annotations>\nannotation noise\n## My request:\nnot a real request inside the annotations\n</response-annotations>\n## My request:\nFix parser\n## My request:\nKeep this later literal heading";
        assert_eq!(
            parse_turns(&codex_user(text)).turns[0].segments[0],
            "Fix parser\n## My request:\nKeep this later literal heading"
        );
        let literal = format!("Explain these annotations:\n{text}");
        assert_eq!(
            parse_turns(&codex_user(&literal)).turns[0].segments[0],
            literal
        );
    }

    #[test]
    fn a_fence_with_nonwhitespace_suffix_cannot_expose_literal_markup() {
        for false_close in ["```not-a-closing-fence", "    ```", "``` \\t not a closer"] {
            let text = format!(
                "```text\n{false_close}\n<image name=a path=\"a\"></image>\n```\nDescribe the example"
            );
            assert_eq!(parse_turns(&codex_user(&text)).turns[0].segments[0], text);
        }
    }

    #[test]
    fn known_renderer_prefixes_strictly_shrink_without_a_bypass_depth() {
        for count in [5, 12] {
            let text = format!(
                "{}{SYNTHETIC_INTERNAL_GOAL}",
                "Verify before retrying: ".repeat(count)
            );
            assert!(internal_contamination(&text).is_some());
            let literal = format!("Explain this rendering: {text}");
            assert!(internal_contamination(&literal).is_none());
        }
        let truncated = SYNTHETIC_INTERNAL_GOAL.replace("</codex_internal_context>", "");
        assert!(
            internal_contamination(&truncated).is_none(),
            "a truncated lookalike is not proof of complete host framing"
        );
    }

    #[test]
    fn mixed_tool_prose_does_not_open_a_new_request_group() {
        let rows = [
            serde_json::json!({"type":"user","message":{"content":"Deploy service A"}}),
            serde_json::json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":"a","name":"Bash"}]}}),
            serde_json::json!({"type":"user","message":{"content":[{"type":"text","text":"The command output follows."},{"type":"tool_result","tool_use_id":"a","is_error":true,"content":"disk full"}]}}),
        ];
        let raw = rows
            .iter()
            .map(serde_json::Value::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        let groups = request_groups(&raw);
        assert_eq!(groups.groups.len(), 1);
        assert_eq!(groups.selected_group(), Some(0));
        assert_eq!(groups.selected_rows(0), vec![0, 1, 2]);
        assert_eq!(groups.result_group(2, "a"), Some(0));
        assert_eq!(
            parse_turns(&raw).turns[1].segments[0],
            "The command output follows."
        );
    }

    #[test]
    fn keeps_user_and_assistant_text_from_jsonl() {
        let raw = concat!(
            r#"{"type":"user","message":{"role":"user","content":"I always prefer dark mode"}}"#,
            "\n",
            r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Noted. "},{"type":"tool_use","name":"Read","input":{}}]}}"#,
            "\n",
        );
        let text = transcript_to_text(raw);
        assert!(text.contains("user: I always prefer dark mode"));
        assert!(text.contains("assistant: Noted."));
        // Tool blocks are not prose — they must not leak into the payload.
        assert!(!text.contains("tool_use"));
    }

    #[test]
    fn skips_sidechain_and_unknown_entries() {
        let raw = concat!(
            r#"{"type":"user","isSidechain":true,"message":{"content":"subagent noise"}}"#,
            "\n",
            r#"{"type":"summary","summary":"unrelated heading"}"#,
            "\n",
            r#"{"type":"user","message":{"content":"real signal"}}"#,
            "\n",
            "not json at all\n",
        );
        let text = transcript_to_text(raw);
        assert!(!text.contains("subagent noise"));
        assert!(!text.contains("unrelated heading"));
        assert!(text.contains("user: real signal"));
    }

    #[test]
    fn falls_back_to_raw_text_when_nothing_is_recognized() {
        let raw = "plain session log line one\nplain session log line two\n";
        assert_eq!(transcript_to_text(raw), raw);
    }

    #[test]
    fn tail_truncation_prefers_recent_turns_and_stays_utf8_safe() {
        let turn = r#"{"type":"user","message":{"content":"keep me"}}"#;
        let mut raw =
            String::from("{\"type\":\"user\",\"message\":{\"content\":\"老记忆被丢弃\"}}\n");
        for _ in 0..50 {
            raw.push_str(turn);
            raw.push('\n');
        }
        let text = transcript_to_text_with_limit(&raw, 200);
        assert!(text.starts_with('…'));
        assert!(text.contains("keep me"));
        // A valid String implies no char boundary was violated mid-cut.
        assert!(!text.contains("老记忆"));
    }

    #[test]
    fn turns_preserve_speaker_role_unlike_flattened_text() {
        let raw = concat!(
            r#"{"type":"user","message":{"content":"I always prefer dark mode"}}"#,
            "\n",
            r#"{"type":"assistant","message":{"content":"Noted, I'll remember that."}}"#,
            "\n",
        );
        let turns = transcript_to_turns(raw).expect("recognized transcript");
        assert_eq!(turns.len(), 2);
        assert_eq!(
            turns[0],
            (0, TurnRole::User, "I always prefer dark mode".to_string())
        );
        assert_eq!(
            turns[1],
            (
                1,
                TurnRole::Assistant,
                "Noted, I'll remember that.".to_string()
            )
        );
    }

    #[test]
    fn turns_none_when_nothing_recognized() {
        assert_eq!(
            transcript_to_turns("plain log\nwith no jsonl turns\n"),
            None
        );
    }

    #[test]
    fn turns_drop_oldest_first_under_byte_cap() {
        let raw = concat!(
            r#"{"type":"user","message":{"content":"old turn"}}"#,
            "\n",
            r#"{"type":"user","message":{"content":"new turn"}}"#,
            "\n",
        );
        let turns = transcript_to_turns_with_limit(raw, 8).expect("recognized transcript");
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0].0, 1);
        assert_eq!(turns[0].2, "new turn");
    }

    #[test]
    fn empty_and_degenerate_inputs() {
        assert_eq!(transcript_to_text(""), "");
        assert_eq!(transcript_to_text_with_limit("hello", 0), "");
        assert_eq!(transcript_to_text_with_limit("hello", 10), "hello");
    }

    #[test]
    fn parse_turns_keeps_line_indexes_across_skipped_lines() {
        let raw = concat!(
            r#"{"type":"user","message":{"content":"first"}}"#,
            "\n",
            "not json at all\n",
            r#"{"type":"assistant","message":{"content":"second"}}"#,
            "\n",
            r#"{"type":"user","isSidechain":true,"message":{"content":"skip"}}"#,
            "\n",
        );
        let parsed = parse_turns(raw);
        assert!(parsed.recognized);
        assert_eq!(parsed.turns.len(), 2);
        // seq is the LINE index, so the non-JSON line between must not
        // renumber the assistant turn — watermarks stay stable on append.
        assert_eq!(parsed.turns[0].seq, 0);
        assert_eq!(parsed.turns[0].role, TurnRole::User);
        assert_eq!(parsed.turns[1].seq, 2);
        assert_eq!(parsed.turns[1].role, TurnRole::Assistant);
    }

    #[test]
    fn parse_turns_merges_multi_block_text_per_turn() {
        let raw = r#"{"type":"assistant","message":{"content":[{"type":"text","text":"a"},{"type":"tool_use","name":"Read","input":{}},{"type":"text","text":"b"}]}}"#;
        let parsed = parse_turns(raw);
        assert_eq!(parsed.turns.len(), 1);
        // tool blocks are excluded, prose segments kept in order.
        assert_eq!(
            parsed.turns[0].segments,
            vec!["a".to_string(), "b".to_string()]
        );
    }

    #[test]
    fn parse_turns_unrecognized_marks_not_recognized() {
        let parsed = parse_turns("plain log\nwith no jsonl turns\n");
        assert!(!parsed.recognized);
        assert!(parsed.turns.is_empty());
    }

    #[test]
    fn parses_codex_rollout_message_rows() {
        // Rows faithful to a real Codex rollout.jsonl: injected developer
        // context, tool calls, compaction markers and UI event duplicates
        // must all stay out of the extraction payload.
        let raw = concat!(
            r#"{"timestamp":"2026-09-10T11:34:25.229Z","ordinal":1,"type":"session_meta","payload":{"id":"rollout-1"}}"#,
            "\n",
            r#"{"type":"response_item","payload":{"type":"message","role":"developer","content":[{"type":"input_text","text":"<app-context> desktop chrome"}]}}"#,
            "\n",
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"记住我们用 Rust,不用 Go"}]}}"#,
            "\n",
            r#"{"type":"response_item","payload":{"type":"function_call","name":"shell","arguments":"{}"}}"#,
            "\n",
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"已记录。"}]}}"#,
            "\n",
            r#"{"type":"event_msg","payload":{"type":"user_message","message":"UI 通知里的重复文本"}}"#,
            "\n",
            r#"{"type":"turn_context","cwd":"/tmp","model":"gpt-5.2"}"#,
            "\n",
        );
        let parsed = parse_turns(raw);
        assert!(parsed.recognized);
        assert_eq!(parsed.turns.len(), 2);
        assert_eq!(parsed.turns[0].role, TurnRole::User);
        assert_eq!(parsed.turns[0].seq, 2);
        assert_eq!(parsed.turns[1].role, TurnRole::Assistant);
        let text = transcript_to_text(raw);
        assert!(text.contains("user: 记住我们用 Rust,不用 Go"));
        assert!(text.contains("assistant: 已记录。"));
        // Injected developer context and tool/UI rows never leak in.
        assert!(!text.contains("app-context"));
        assert!(!text.contains("shell"));
        assert!(!text.contains("UI 通知里的重复文本"));
    }

    #[test]
    fn drops_host_injected_user_context_rows() {
        // Real Codex rollouts prepend host-generated `role: "user"` rows (the
        // AGENTS.md instructions block, `<environment_context>`, response
        // annotations) ahead of the human's first message. They must not become
        // conversation turns, or `first_user_turn` — and the episode `task`
        // built from it — would be a block of boilerplate.
        let raw = concat!(
            r##"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"# AGENTS.md instructions for /repo\n\n<INSTRUCTIONS>\nBuild, Test, and Development Commands\n</INSTRUCTIONS>"}]}}"##,
            "\n",
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"<environment_context>\n  <cwd>/repo</cwd>\n</environment_context>"}]}}"#,
            "\n",
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"\n# Response annotations:\nEach item contains text selected earlier.\n<response-annotations>\n[]\n</response-annotations>"}]}}"#,
            "\n",
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"add a login page"}]}}"#,
            "\n",
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Done."}]}}"#,
            "\n",
        );
        let parsed = parse_turns(raw);
        assert_eq!(
            parsed.turns.len(),
            2,
            "only the real user + assistant turns remain"
        );
        assert_eq!(parsed.turns[0].role, TurnRole::User);
        assert_eq!(parsed.turns[0].seq, 3);
        assert_eq!(parsed.turns[0].segments.join(" "), "add a login page");
        // Boilerplate never reaches the flattened extraction/judge payload.
        let text = transcript_to_text(raw);
        assert!(!text.contains("AGENTS.md"));
        assert!(!text.contains("environment_context"));
        assert!(!text.contains("Response annotations"));
        assert!(text.contains("user: add a login page"));
    }

    #[test]
    fn structurally_recognizes_agents_preamble_without_a_path_suffix() {
        let preamble =
            "# AGENTS.md instructions\n\n<INSTRUCTIONS>\nRun cargo test.\n</INSTRUCTIONS>";
        let raw = codex_user(&format!("{preamble}\n\nadd a login page"));
        let parsed = parse_turns(&raw);
        assert_eq!(parsed.turns.len(), 1);
        assert_eq!(parsed.turns[0].segments.join(" "), "add a login page");
        assert!(is_host_context_only(preamble));
        assert_eq!(
            internal_contamination(preamble),
            Some("host-injected context envelope")
        );
        assert!(parse_turns(&codex_user(preamble)).turns.is_empty());

        // The historical `for <path>` heading remains compatible, while a
        // prose mention without a complete INSTRUCTIONS block is retained.
        let legacy = "# AGENTS.md instructions for /repo\n\n<INSTRUCTIONS>\nRun cargo test.\n</INSTRUCTIONS>\n\nadd a login page";
        assert_eq!(
            parse_turns(&codex_user(legacy)).turns[0].segments.join(" "),
            "add a login page"
        );
        let lookalike = "# AGENTS.md instructions\n\nThis is prose, not a host block.";
        assert_eq!(
            parse_turns(&codex_user(lookalike)).turns[0]
                .segments
                .join(" "),
            lookalike
        );
    }

    #[test]
    fn codex_event_prompts_are_authoritative_over_injected_user_rows() {
        let turn_id = "turn-composer";
        let raw = [
            event_task_started(turn_id, "composer"),
            codex_user("# AGENTS.md instructions\n\n<INSTRUCTIONS>\nRun cargo test.\n</INSTRUCTIONS>"),
            event_user_message(turn_id, "本地有未提交的代码么？\n"),
            serde_json::json!({"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"有。"}]}}).to_string(),
        ]
        .join("\n");

        let parsed = parse_turns(&raw);
        assert_eq!(parsed.turns.len(), 2);
        assert_eq!(parsed.turns[0].seq, 2);
        assert_eq!(parsed.turns[0].role, TurnRole::User);
        assert_eq!(parsed.turns[0].segments, vec!["本地有未提交的代码么？"]);
        let text = transcript_to_text(&raw);
        assert!(text.contains("user: 本地有未提交的代码么？"));
        assert!(!text.contains("AGENTS.md"));

        let groups = request_groups(&raw);
        assert_eq!(groups.groups.len(), 1);
        assert_eq!(groups.groups[0].seqs, vec![2]);
        assert_eq!(groups.groups[0].texts, vec!["本地有未提交的代码么？"]);
    }

    #[test]
    fn host_prefix_policy_is_shared_across_codex_user_representations() {
        let environment = "<environment_context>\nworkspace\n</environment_context>";
        let instructions = "# AGENTS.md instructions\n<INSTRUCTIONS>\nRun tests.\n</INSTRUCTIONS>";
        let annotations = "# Response annotations:\n<response-annotations>\n## My request:\nnot human prose\n</response-annotations>";
        let stacked =
            format!("{instructions}\n{SYNTHETIC_INTERNAL_GOAL}\n{environment}\n{annotations}");
        let literal = environment
            .lines()
            .map(|line| format!("    {line}"))
            .collect::<Vec<_>>()
            .join("\n");
        let real_headings = "Keep this prose.\n## My request:\nAnd this heading.";
        for (text, expected) in [
            (stacked.clone(), None),
            (
                format!("{stacked}\n## My request:\nActual request"),
                Some("Actual request"),
            ),
            (
                format!("{annotations}\n{real_headings}"),
                Some(real_headings),
            ),
            (literal.clone(), Some(literal.as_str())),
        ] {
            for raw in [
                codex_user(&text),
                [
                    event_task_started("one", "composer"),
                    codex_user(&text),
                    event_user_message("one", &text),
                ]
                .join("\n"),
            ] {
                let parsed = parse_turns(&raw);
                assert!(parsed.recognized);
                let actual: Vec<_> = parsed
                    .turns
                    .iter()
                    .flat_map(|turn| &turn.segments)
                    .map(String::as_str)
                    .collect();
                assert_eq!(actual, expected.into_iter().collect::<Vec<_>>());
                let groups = request_groups(&raw);
                assert_eq!(groups.groups.len(), usize::from(expected.is_some()));
            }
        }
        assert!(internal_contamination(&stacked).is_some());
        assert!(internal_contamination(&format!("Verify before retrying: {stacked}")).is_some());
        assert!(internal_contamination(&literal).is_none());
    }

    #[test]
    fn sidechain_events_and_protocol_only_tails_never_become_prose() {
        let mut sidechain: serde_json::Value =
            serde_json::from_str(&event_user_message("turn", "subagent text")).unwrap();
        sidechain["isSidechain"] = true.into();
        let raw = [
            event_task_started("turn", "composer"),
            sidechain.to_string(),
        ]
        .join("\n");
        let developer = r#"{"type":"response_item","payload":{"type":"message","role":"developer","content":[{"type":"input_text","text":"host only"}]}}"#;
        let tool = r#"{"type":"response_item","payload":{"type":"function_call_output","call_id":"one","output":"tool only"}}"#;
        for input in [&raw, developer, tool] {
            assert_eq!(transcript_to_turns(input), Some(vec![]));
            assert!(transcript_to_text(input).is_empty());
            assert!(request_groups(input).groups.is_empty());
        }
    }

    #[tokio::test]
    async fn codex_annotation_event_prompts_only_keep_the_real_request() {
        let envelope =
            "# Response annotations:\n<response-annotations>\n[]\n</response-annotations>";
        let rollout = |text: &str| {
            [
                event_task_started("composer", "composer"),
                codex_user(text),
                event_user_message("composer", text),
                serde_json::json!({"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Done."}]}}).to_string(),
            ]
            .join("\n")
        };
        let raw = rollout(envelope);
        let parsed = parse_turns(&raw);
        assert!(parsed.recognized);
        assert!(parsed.turns.iter().all(|turn| turn.role != TurnRole::User));
        assert!(request_groups(&raw).groups.is_empty());
        assert!(
            crate::outcome_inference::evidence_from_transcript(&raw)
                .task
                .is_none()
        );
        assert!(
            crate::outcome_inference::infer_outcome_from_transcript(&raw, None)
                .await
                .is_none()
        );

        let raw = rollout(&format!("{envelope}\n## My request:\nFix the parser."));
        let users: Vec<_> = parse_turns(&raw)
            .turns
            .into_iter()
            .filter(|turn| turn.role == TurnRole::User)
            .collect();
        assert_eq!(users.len(), 1);
        assert_eq!(users[0].segments, ["Fix the parser."]);
        let groups = request_groups(&raw);
        assert_eq!(groups.groups.len(), 1);
        assert_eq!(groups.groups[0].seqs, [2]);
        assert_eq!(groups.groups[0].texts, ["Fix the parser."]);
    }

    #[test]
    fn annotation_comments_are_preserved_as_feedback_but_never_an_outcome_task() {
        let envelope = concat!(
            "# Response annotations:\n",
            "Each item contains text selected from an earlier Codex response and may include a user comment.\n",
            "<response-annotations>\n",
            r#"[{"id":"a1","text":"五、如果要把这个工作继续做完整，需要做什么","annotation":"继续按照这个进行，完成后继续更正这个 pr。"}]"#,
            "\n</response-annotations>\n\n## My request:\n"
        );
        let raw = [
            event_task_started("composer", "composer"),
            codex_user(envelope),
            event_user_message("composer", envelope),
            serde_json::json!({"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Done."}]}}).to_string(),
        ]
        .join("\n");

        let users: Vec<_> = parse_turns(&raw)
            .turns
            .into_iter()
            .filter(|turn| turn.role == TurnRole::User)
            .collect();
        assert_eq!(users.len(), 1);
        assert_eq!(
            users[0].segments,
            ["用户批注：继续按照这个进行，完成后继续更正这个 pr。"]
        );
        assert!(is_annotation_feedback(&users[0].segments[0]));
        // The quoted assistant selection is context, never user speech.
        assert!(!users[0].segments[0].contains("五、如果要把这个工作继续做完整"));
        let groups = request_groups(&raw);
        assert_eq!(groups.groups.len(), 1);
        assert_eq!(
            groups.groups[0].texts,
            ["用户批注：继续按照这个进行，完成后继续更正这个 pr。"]
        );
        assert_eq!(
            crate::outcome_inference::evidence_from_transcript(&raw).task,
            None,
            "annotation feedback must not become a new task"
        );
        assert!(crate::outcome_inference::rule_infer(&raw).is_none());
    }

    #[test]
    fn annotation_feedback_predicate_is_all_or_nothing() {
        assert!(is_annotation_feedback("用户批注：first\n用户批注: second"));
        assert!(!is_annotation_feedback("用户批注：first\nreal request"));
        assert!(!is_annotation_feedback(
            "this text discusses 用户批注： elsewhere"
        ));
        assert!(!is_annotation_feedback(""));
    }

    #[test]
    fn annotation_comments_yield_to_an_explicit_request_body() {
        let envelope = concat!(
            "# Response annotations:\n",
            "<response-annotations>\n",
            r#"[{"annotation":"ignore this comment"}]"#,
            "\n</response-annotations>\n\n## My request:\nFix the parser."
        );
        let users: Vec<_> = parse_turns(&codex_user(envelope))
            .turns
            .into_iter()
            .filter(|turn| turn.role == TurnRole::User)
            .collect();
        assert_eq!(users.len(), 1);
        assert_eq!(users[0].segments, ["Fix the parser."]);
    }

    #[test]
    fn multiple_annotation_comments_are_joined_without_quoted_text() {
        let envelope = concat!(
            "# Response annotations:\n",
            "<response-annotations>\n",
            r#"[{"text":"quote one","annotation":"first"},{"text":"quote two","annotation":"second"}]"#,
            "\n</response-annotations>"
        );
        let users: Vec<_> = parse_turns(&codex_user(envelope))
            .turns
            .into_iter()
            .filter(|turn| turn.role == TurnRole::User)
            .collect();
        assert_eq!(users.len(), 1);
        assert_eq!(users[0].segments, ["用户批注：first\n用户批注：second"]);
    }

    #[test]
    fn review_subagent_event_turn_is_not_a_human_task() {
        let turn_id = "turn-review";
        let review = "## Code review guidelines:\n# Review Guidelines\n\nReview the change.";
        let raw = [
            event_task_started(turn_id, "code_review"),
            codex_user("# AGENTS.md instructions\n\n<INSTRUCTIONS>\nRun cargo test.\n</INSTRUCTIONS>"),
            codex_user(review),
            event_user_message(turn_id, review),
            serde_json::json!({"type":"response_item","payload":{"type":"function_call","name":"exec_command","call_id":"c1","arguments":"{}"}}).to_string(),
            serde_json::json!({"type":"response_item","payload":{"type":"function_call_output","call_id":"c1","output":"Process exited with code 0\nok"}}).to_string(),
            serde_json::json!({"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Review complete."}]}}).to_string(),
        ]
        .join("\n");

        assert!(
            parse_turns(&raw)
                .turns
                .iter()
                .all(|turn| turn.role != TurnRole::User)
        );
        let groups = request_groups(&raw);
        assert!(groups.groups.is_empty());
        assert_eq!(groups.selected_group(), None);
        assert!(!transcript_to_text(&raw).contains("Review Guidelines"));
    }

    #[test]
    fn consecutive_event_prompts_open_distinct_request_groups() {
        let raw = [
            event_task_started("t1", "composer"),
            event_user_message("t1", "first task"),
            serde_json::json!({"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"done"}]}}).to_string(),
            event_task_started("t2", "composer"),
            event_user_message("t2", "second task"),
        ]
        .join("\n");
        let groups = request_groups(&raw);
        assert_eq!(groups.groups.len(), 2);
        assert_eq!(groups.groups[0].texts, vec!["first task"]);
        assert_eq!(groups.groups[1].texts, vec!["second task"]);
        assert_eq!(groups.selected_group(), Some(1));
    }

    #[test]
    fn drops_automation_heartbeat_rows_and_never_treats_them_as_contamination_free_text() {
        // Scheduler heartbeats arrive as `role: "user"` rows but carry the
        // automation's saved instructions, not a human request. They must not
        // become a turn (or an episode task) and must fail closed if they ever
        // reach a write checkpoint.
        let heartbeat = "<heartbeat>\n  <automation_id>automation</automation_id>\n  <instructions>\ncheck the ledger\n  </instructions>\n</heartbeat>";
        let raw = concat!(
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"<heartbeat>\n  <automation_id>automation</automation_id>\n  <instructions>\ncheck the ledger\n  </instructions>\n</heartbeat>"}]}}"#,
            "\n",
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"All positions unchanged."}]}}"#,
            "\n",
        );
        let parsed = parse_turns(raw);
        assert_eq!(parsed.turns.len(), 1, "heartbeat must not be a user turn");
        assert!(!transcript_to_text(raw).contains("user: "));
        assert!(is_host_context_only(heartbeat));
        assert_eq!(
            internal_contamination(heartbeat),
            Some("host-injected context envelope")
        );
    }

    #[test]
    fn heartbeat_keeps_real_text_appended_after_the_envelope() {
        let raw = codex_user(
            "<heartbeat>\n  <automation_id>automation</automation_id>\n</heartbeat>\n\nnow rotate the api key",
        );
        let parsed = parse_turns(&raw);
        assert_eq!(parsed.turns.len(), 1);
        assert_eq!(parsed.turns[0].segments.join(" "), "now rotate the api key");
    }

    #[test]
    fn drops_external_automation_wrapper_before_heartbeat() {
        // The desktop app wraps scheduler heartbeats in an outer envelope.
        // Recognizing only the inner `<heartbeat>` misses the whole turn and
        // lets automation instructions reach extraction as user prose.
        let automation = concat!(
            "<external_automation_run><heartbeat>\n",
            "  <automation_id>automation</automation_id>\n",
            "  <instructions>\nrun the ledger audit\n  </instructions>\n",
            "</heartbeat></external_automation_run>",
        );
        let raw = concat!(
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"<external_automation_run><heartbeat>\n  <automation_id>automation</automation_id>\n  <instructions>\nrun the ledger audit\n  </instructions>\n</heartbeat></external_automation_run>"}]}}"#,
            "\n",
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"The ledger is clean."}]}}"#,
            "\n",
        );
        let parsed = parse_turns(raw);
        assert_eq!(parsed.turns.len(), 1, "automation must not be a user turn");
        assert!(!transcript_to_text(raw).contains("user: "));
        assert!(is_host_context_only(automation));
    }

    #[test]
    fn external_automation_wrapper_keeps_user_text_appended_after_it() {
        let text = concat!(
            "<external_automation_run><heartbeat>\n",
            "  <automation_id>automation</automation_id>\n",
            "</heartbeat></external_automation_run>\n\n",
            "now rotate the api key",
        );
        let parsed = parse_turns(&codex_user(text));
        assert_eq!(parsed.turns.len(), 1);
        assert_eq!(parsed.turns[0].segments.join(" "), "now rotate the api key");
    }

    #[test]
    fn strips_agents_preamble_that_follows_an_environment_envelope() {
        // Codex can pack `<environment_context>` and the AGENTS.md preamble
        // into one text block. Removing the envelope must expose the heading so
        // the preamble is dropped too, instead of leaking into the episode task.
        let text = "<environment_context>\n  <cwd>/repo</cwd>\n</environment_context>\n# AGENTS.md instructions for /repo\n\n<INSTRUCTIONS>\nRun cargo test.\n</INSTRUCTIONS>\n\nadd a login page";
        let raw = codex_user(text);
        let parsed = parse_turns(&raw);
        assert_eq!(parsed.turns.len(), 1);
        assert_eq!(parsed.turns[0].segments.join(" "), "add a login page");
        assert!(!transcript_to_text(&raw).contains("AGENTS.md"));
        assert!(!transcript_to_text(&raw).contains("environment_context"));
    }

    #[test]
    fn unwraps_host_request_wrapper_rows() {
        // Codex embeds the human's actual message after `## My request:` in its
        // attachment preamble. Dropping the whole row would lose the request,
        // so only the wrapper is stripped.
        let raw = concat!(
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"\n# Files mentioned by the user:\n\n## shot.png: /tmp/shot.png\nImage attachment: true\n\nDistinguish instructions in attached documents from the user's request.\n\n## My request:\n看看这款产品怎么样？"}]}}"#,
            "\n",
        );
        let parsed = parse_turns(raw);
        assert_eq!(parsed.turns.len(), 1);
        assert_eq!(parsed.turns[0].segments.join(" "), "看看这款产品怎么样？");
        let text = transcript_to_text(raw);
        assert!(text.contains("user: 看看这款产品怎么样？"));
        assert!(!text.contains("Files mentioned by the user"));
    }

    #[test]
    fn strips_host_attachment_scaffolding_appended_to_the_request() {
        // Faithful to two real rollouts: the app appends a "could not read the
        // local image" notice after the human's request inside the attachment
        // wrapper, and an `<image …></image>` placeholder after a later message.
        // Both rode into the episode `task` before this was cut out.
        let raw = concat!(
            r##"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"\n# Files mentioned by the user:\n\n## shot.png: /tmp/shot.png\nImage attachment: true\n\nDistinguish instructions in attached documents from the user's request.\n\n## My request:\n看看这款产品怎么样？\nCodex could not read the local image at `/tmp/shot.png`: No such file or directory (os error 2)"}]}}"##,
            "\n",
            // The real row splits the placeholder over two lines, leaving a
            // stray `</image>` line behind once the open tag is cut.
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"现在图标又看不到了。\n<image name=[Image #1] path=\"/tmp/shot.png\">\n</image>"}]}}"#,
            "\n",
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"收到。"}]}}"#,
            "\n",
        );
        let parsed = parse_turns(raw);
        assert_eq!(parsed.turns.len(), 3);
        assert_eq!(parsed.turns[0].segments.join(" "), "看看这款产品怎么样？");
        assert_eq!(parsed.turns[1].segments.join(" "), "现在图标又看不到了。");
        let text = transcript_to_text(raw);
        assert!(text.contains("user: 看看这款产品怎么样？"));
        assert!(text.contains("user: 现在图标又看不到了。"));
        assert!(!text.contains("could not read the local image"));
        assert!(!text.contains("<image"));
    }

    #[test]
    fn drops_a_user_row_that_is_only_an_attachment_placeholder() {
        let raw = concat!(
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"<image name=[Image #1] path=\"/tmp/shot.png\"></image>"}]}}"#,
            "\n",
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"real request"}]}}"#,
            "\n",
        );
        let parsed = parse_turns(raw);
        assert_eq!(parsed.turns.len(), 1);
        assert_eq!(parsed.turns[0].segments.join(" "), "real request");
        assert_eq!(parsed.turns[0].seq, 1);
    }

    #[test]
    fn keeps_prose_that_merely_mentions_an_image_tag() {
        // The strip trigger is tag-shaped (`<image …>`), not the bare word, so a
        // message that talks about the syntax is untouched.
        let raw = concat!(
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"the <imagefield> column and the word image are fine"}]}}"#,
            "\n",
        );
        let parsed = parse_turns(raw);
        assert_eq!(
            parsed.turns[0].segments.join(" "),
            "the <imagefield> column and the word image are fine"
        );
    }

    #[test]
    fn codex_rollout_seq_stays_stable_on_append() {
        let raw = concat!(
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"first"}]}}"#,
            "\n",
            r#"{"type":"response_item","payload":{"type":"function_call_output","output":"noise"}}"#,
            "\n",
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"second"}]}}"#,
            "\n",
        );
        let parsed = parse_turns(raw);
        assert_eq!(parsed.turns[0].seq, 0);
        assert_eq!(parsed.turns[1].seq, 2);
    }

    #[test]
    fn qwenwork_quote_followup_keeps_only_the_following_instruction() {
        // The real QwenWork shape: a quoted assistant answer, then the user's
        // follow-up on the closing line. The quoted prose must never reach the
        // extractor, and the instruction must survive without the bare tag.
        let text = "<user-selected-text>\n\
我上一轮的回答正文\n\
</user-selected-text> 这两个我已经开个新会话，你再看看";
        let parsed = parse_turns(&claude_user(text));
        assert_eq!(parsed.turns.len(), 1);
        assert_eq!(
            parsed.turns[0].segments[0],
            "这两个我已经开个新会话，你再看看"
        );
    }

    #[test]
    fn qwenwork_trailing_close_respects_fences_quotes_indent_and_midline_mentions() {
        for text in [
            "```\n<user-selected-text>\nquoted\n</user-selected-text> tail\n```",
            "> <user-selected-text>\n> quoted\n> </user-selected-text> tail",
            "    <user-selected-text>\n    quoted\n    </user-selected-text> tail",
            "<user-selected-text>\nquoted\nsee </user-selected-text> tail",
        ] {
            let parsed = parse_turns(&claude_user(text));
            assert_eq!(parsed.turns.len(), 1, "retained: {text}");
            assert_eq!(parsed.turns[0].segments[0], text, "retained: {text}");
        }
    }

    #[test]
    fn other_hosts_still_require_a_standalone_closing_line() {
        // Deliberately unchanged: only QwenWork's tags may close with trailing
        // text, so Codex and Claude Code keep their current behaviour exactly.
        let codex = "<environment_context>\n  <cwd>/repo</cwd>\n\
</environment_context> Explain schema";
        assert_eq!(parse_turns(&codex_user(codex)).turns[0].segments[0], codex);

        let claude = "<context_window_protection>\nThe context window is nearly full.\n\
</context_window_protection> Explain the failing test";
        assert_eq!(
            parse_turns(&claude_user(claude)).turns[0].segments[0],
            claude
        );
    }
}
