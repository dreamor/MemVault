//! Property tests for the two guards that sit on untrusted text: sensitive
//! content detection and transcript tail reads. Both receive arbitrary user
//! input, so the invariants here are panic-freedom and output bounds rather
//! than specific detections (the example-based suite covers those).

use std::sync::atomic::{AtomicU64, Ordering};

use memvault_core::sensitive;
use memvault_core::session_transcript::read_tail;
use proptest::prelude::*;

static NEXT_FILE: AtomicU64 = AtomicU64::new(0);

fn arbitrary_text() -> impl Strategy<Value = String> {
    proptest::collection::vec(any::<char>(), 0..256).prop_map(|chars| chars.into_iter().collect())
}

fn temp_path() -> std::path::PathBuf {
    let id = NEXT_FILE.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "memvault-property-{}-{id}.jsonl",
        std::process::id()
    ))
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    /// `scan` runs before any extraction or persistence decision, so it must
    /// never panic on arbitrary Unicode and its snippet must stay a short,
    /// valid UTF-8 prefix (the old byte-slice cut could panic mid-character).
    #[test]
    fn sensitive_scan_is_panic_free_and_snippet_bounded(text in arbitrary_text()) {
        let hits = sensitive::scan(&text);
        let _ = sensitive::is_sensitive(&text);
        for hit in hits {
            prop_assert!(!hit.snippet.is_empty());
            prop_assert!(hit.snippet.len() <= 24 + '…'.len_utf8());
            prop_assert!(std::str::from_utf8(hit.snippet.as_bytes()).is_ok());
            prop_assert!(hit.snippet.is_char_boundary(hit.snippet.len()));
        }
    }

    /// A tail read may return `None` (no complete line survived) but when it
    /// returns text it must be a true suffix of the UTF-8 input and fit the
    /// byte budget. It must never synthesize or reorder content.
    #[test]
    fn transcript_tail_is_a_bounded_suffix(
        content in arbitrary_text(),
        max_bytes in 1usize..4096,
    ) {
        let path = temp_path();
        std::fs::write(&path, &content).expect("write fixture");
        let tail = read_tail(&path, max_bytes);
        std::fs::remove_file(&path).ok();

        if let Some(tail) = tail {
            prop_assert!(!tail.trim().is_empty());
            prop_assert!(tail.len() <= max_bytes);
            prop_assert!(
                content.ends_with(&tail),
                "tail must be a literal suffix: content_len={}, tail_len={}",
                content.len(),
                tail.len()
            );
        }
    }
}

#[test]
fn zero_byte_tail_budget_is_always_none() {
    let path = temp_path();
    std::fs::write(&path, "line one\nline two\n").expect("write fixture");
    assert_eq!(read_tail(&path, 0), None);
    std::fs::remove_file(path).ok();
}
