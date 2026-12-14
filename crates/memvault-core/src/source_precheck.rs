//! Conservative source-known precheck for hook-extracted memories.
//!
//! A hook draft should not enter the review inbox when the same assertion is
//! already written in the project's own readable instructions or docs. This is
//! deliberately lexical and bounded: it scans a few conventional root files
//! plus markdown under `docs/`, never walks the whole repository, and only
//! reports a match when the candidate is a near-exact restatement of one
//! source line. The result is a skip decision, not an approval: no memory is
//! written and no review item is created.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

const ROOT_SOURCE_FILES: &[&str] = &[
    "AGENTS.md",
    "CLAUDE.md",
    "GEMINI.md",
    "README.md",
    "CONTRIBUTING.md",
    ".github/copilot-instructions.md",
];
const MAX_FILES: usize = 64;
const MAX_FILE_BYTES: u64 = 256 * 1024;
const MAX_TOTAL_BYTES: u64 = 4 * 1024 * 1024;
const MAX_CHUNKS: usize = 4096;
const MAX_LINE_CHARS: usize = 4_000;
const MAX_WHOLE_FILE_CHARS: usize = 8_000;
const MIN_MATCH_CHARS: usize = 16;
const MATCH_THRESHOLD: f32 = 0.88;
const SKIP_DIRS: &[&str] = &[".git", ".venv", "build", "dist", "node_modules", "target"];

#[derive(Debug, Clone, PartialEq)]
pub struct SourceMatch {
    pub path: PathBuf,
    pub similarity: f32,
    pub snippet: String,
}

#[derive(Debug, Clone)]
struct SourceChunk {
    path: PathBuf,
    normalized: String,
    snippet: String,
}

#[derive(Debug, Clone, Default)]
pub struct SourcePrecheck {
    chunks: Vec<SourceChunk>,
}

impl SourcePrecheck {
    /// Load the bounded, conventional source set under `root`.
    ///
    /// Missing files and unreadable entries are ignored: this is an optional
    /// precision filter, never a reason to fail a hook.
    pub fn load(root: &Path) -> Self {
        if !root.is_dir() {
            return Self::default();
        }
        let mut paths = Vec::new();
        for relative in ROOT_SOURCE_FILES {
            let path = root.join(relative);
            if path.is_file() {
                paths.push(path);
            }
        }
        collect_markdown(&root.join("docs"), 0, &mut paths);
        paths.sort();
        paths.dedup();
        paths.truncate(MAX_FILES);

        let mut chunks = Vec::new();
        let mut seen = HashSet::new();
        let mut total_bytes = 0u64;
        for path in paths {
            let Ok(metadata) = fs::metadata(&path) else {
                continue;
            };
            if metadata.len() > MAX_FILE_BYTES {
                continue;
            }
            let Some(next_total) = total_bytes.checked_add(metadata.len()) else {
                break;
            };
            if next_total > MAX_TOTAL_BYTES {
                break;
            }
            let Ok(text) = fs::read_to_string(&path) else {
                continue;
            };
            total_bytes = next_total;
            add_chunks(&path, &text, &mut chunks, &mut seen);
            if chunks.len() >= MAX_CHUNKS {
                break;
            }
        }
        Self { chunks }
    }

    pub fn is_empty(&self) -> bool {
        self.chunks.is_empty()
    }

    /// Find a source line that the candidate nearly restates.
    pub fn find(&self, text: &str) -> Option<SourceMatch> {
        let needle = normalize_match(text);
        let needle_len = needle.chars().count();
        if needle_len < MIN_MATCH_CHARS {
            return None;
        }
        let needle_grams = trigrams(&needle);
        let mut best: Option<SourceMatch> = None;
        for chunk in &self.chunks {
            let source_len = chunk.normalized.chars().count();
            if source_len < MIN_MATCH_CHARS {
                continue;
            }
            let exact = chunk.normalized.contains(&needle);
            let similarity = if exact {
                1.0
            } else {
                if source_len.saturating_mul(5) < needle_len.saturating_mul(3)
                    || source_len > needle_len.saturating_mul(2)
                {
                    continue;
                }
                let recall = trigram_recall(&needle_grams, &chunk.normalized);
                if recall < MATCH_THRESHOLD {
                    continue;
                }
                recall
            };
            if best
                .as_ref()
                .is_none_or(|current| similarity > current.similarity)
            {
                best = Some(SourceMatch {
                    path: chunk.path.clone(),
                    similarity,
                    snippet: chunk.snippet.clone(),
                });
            }
        }
        best
    }
}

fn collect_markdown(dir: &Path, depth: usize, paths: &mut Vec<PathBuf>) {
    if depth > 4 || paths.len() >= MAX_FILES {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = entries.flatten().collect();
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        if paths.len() >= MAX_FILES {
            break;
        }
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_symlink() {
            continue;
        }
        let path = entry.path();
        if file_type.is_dir() {
            let name = entry.file_name();
            if !SKIP_DIRS.iter().any(|skip| name == *skip) {
                collect_markdown(&path, depth + 1, paths);
            }
        } else if file_type.is_file()
            && path
                .extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
        {
            paths.push(path);
        }
    }
}

fn add_chunks(path: &Path, text: &str, chunks: &mut Vec<SourceChunk>, seen: &mut HashSet<String>) {
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.chars().count() > MAX_LINE_CHARS {
            continue;
        }
        push_chunk(path, trimmed, chunks, seen);
        if chunks.len() >= MAX_CHUNKS {
            return;
        }
    }
    if text.chars().count() <= MAX_WHOLE_FILE_CHARS {
        push_chunk(path, text.trim(), chunks, seen);
    }
}

fn push_chunk(path: &Path, text: &str, chunks: &mut Vec<SourceChunk>, seen: &mut HashSet<String>) {
    let normalized = normalize_match(text);
    if normalized.chars().count() < MIN_MATCH_CHARS || !seen.insert(normalized.clone()) {
        return;
    }
    chunks.push(SourceChunk {
        path: path.to_path_buf(),
        normalized,
        snippet: truncate_chars(text.trim(), 240),
    });
}

fn normalize_match(text: &str) -> String {
    text.chars()
        .flat_map(char::to_lowercase)
        .filter(|ch| ch.is_alphanumeric() || is_cjk(*ch))
        .collect()
}

fn is_cjk(ch: char) -> bool {
    matches!(
        ch,
        '\u{3400}'..='\u{4dbf}'
            | '\u{4e00}'..='\u{9fff}'
            | '\u{f900}'..='\u{faff}'
            | '\u{20000}'..='\u{2fa1f}'
    )
}

fn trigrams(text: &str) -> Vec<(char, char, char)> {
    let chars: Vec<char> = text.chars().collect();
    chars
        .windows(3)
        .map(|window| (window[0], window[1], window[2]))
        .collect()
}

fn trigram_recall(needle: &[(char, char, char)], source: &str) -> f32 {
    if needle.is_empty() {
        return 0.0;
    }
    let source_grams = trigrams(source);
    let mut counts: HashMap<(char, char, char), usize> = HashMap::new();
    for gram in &source_grams {
        *counts.entry(*gram).or_insert(0) += 1;
    }
    let mut hits = 0usize;
    for gram in needle {
        if let Some(count) = counts.get_mut(gram)
            && *count > 0
        {
            *count -= 1;
            hits += 1;
        }
    }
    hits as f32 / needle.len() as f32
}

fn truncate_chars(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        text.to_string()
    } else {
        format!("{}…", text.chars().take(limit).collect::<String>())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(label: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "memvault-source-precheck-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    #[test]
    fn matches_an_exact_rule_in_agents_md() {
        let root = temp_root("exact");
        fs::create_dir_all(&root).unwrap();
        fs::write(
            root.join("AGENTS.md"),
            "# Rules\n\nAlways run cargo fmt --all before submitting changes.\n",
        )
        .unwrap();

        let precheck = SourcePrecheck::load(&root);
        let matched = precheck
            .find("Always run `cargo fmt --all` before submitting changes")
            .expect("exact rule should match");
        assert!(matched.path.ends_with("AGENTS.md"));
        assert_eq!(matched.similarity, 1.0);

        fs::remove_dir_all(root).ok();
    }

    #[test]
    fn searches_markdown_under_docs() {
        let root = temp_root("docs");
        fs::create_dir_all(root.join("docs")).unwrap();
        fs::write(
            root.join("docs/RUNBOOK.md"),
            "Deploy only after the migration lock is clear.\n",
        )
        .unwrap();

        let precheck = SourcePrecheck::load(&root);
        assert!(
            precheck
                .find("Deploy only after the migration lock is clear")
                .is_some()
        );

        fs::remove_dir_all(root).ok();
    }

    #[test]
    fn ignores_short_or_unrelated_text() {
        let root = temp_root("negative");
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("README.md"), "Use tabs for indentation.\n").unwrap();

        let precheck = SourcePrecheck::load(&root);
        assert!(precheck.find("Use tabs").is_none());
        assert!(
            precheck
                .find("Prefer spaces for indentation in every editor")
                .is_none()
        );

        fs::remove_dir_all(root).ok();
    }
}
