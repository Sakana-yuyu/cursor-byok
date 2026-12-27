//! The Rust port of `internal/localcache/`.
//!
//! Local LLM response-cache statistics. The Go original guards the counters with a
//! `sync.Mutex`; the port uses atomics, which preserves the exact semantics (every
//! update and every snapshot is globally serialized) while removing the lock.

use std::sync::atomic::{AtomicI64, Ordering};

use serde_json::{Value, json};

// The four counters, in the order `Snapshot` reports them.
static HITS: AtomicI64 = AtomicI64::new(0);
static MISSES: AtomicI64 = AtomicI64::new(0);
static SAVED_INPUT_TOKENS: AtomicI64 = AtomicI64::new(0);
static SAVED_OUTPUT_TOKENS: AtomicI64 = AtomicI64::new(0);

/// Port of `RecordHit` (`internal/localcache/stats.go:27`).
///
/// Counts a local cache hit and, only when the argument is positive, adds the
/// estimated saved input/output tokens — mirroring the original's `> 0` guards.
pub fn record_hit(saved_input_tokens: i64, saved_output_tokens: i64) -> Result<(), String> {
    // SeqCst matches the Go mutex's total order across all counters.
    HITS.fetch_add(1, Ordering::SeqCst);
    if saved_input_tokens > 0 {
        SAVED_INPUT_TOKENS.fetch_add(saved_input_tokens, Ordering::SeqCst);
    }
    if saved_output_tokens > 0 {
        SAVED_OUTPUT_TOKENS.fetch_add(saved_output_tokens, Ordering::SeqCst);
    }
    Ok(())
}

/// Port of `RecordMiss` (`internal/localcache/stats.go:40`).
pub fn record_miss() -> Result<(), String> {
    MISSES.fetch_add(1, Ordering::SeqCst);
    Ok(())
}

/// Port of `Snapshot` (`internal/localcache/stats.go:47`).
///
/// Returns the four counters as a copy. The Go struct carries `json` tags, so the
/// snapshot keeps the exact JSON shape the frontend reads.
pub fn snapshot() -> Result<Value, String> {
    Ok(json!({
        "hits": HITS.load(Ordering::SeqCst),
        "misses": MISSES.load(Ordering::SeqCst),
        "savedInputTokens": SAVED_INPUT_TOKENS.load(Ordering::SeqCst),
        "savedOutputTokens": SAVED_OUTPUT_TOKENS.load(Ordering::SeqCst),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hit_accumulates_like_go() {
        let before = snapshot().unwrap();
        record_hit(10, -5).unwrap(); // output tokens ignored: not > 0
        let after = snapshot().unwrap();
        assert_eq!(
            after["hits"].as_i64().unwrap(),
            before["hits"].as_i64().unwrap() + 1
        );
        assert_eq!(
            after["savedInputTokens"].as_i64().unwrap(),
            before["savedInputTokens"].as_i64().unwrap() + 10
        );
        assert_eq!(
            after["savedOutputTokens"].as_i64().unwrap(),
            before["savedOutputTokens"].as_i64().unwrap()
        );
    }

    #[test]
    fn miss_only_counts_misses() {
        let before = snapshot().unwrap();
        record_miss().unwrap();
        let after = snapshot().unwrap();
        assert_eq!(
            after["misses"].as_i64().unwrap(),
            before["misses"].as_i64().unwrap() + 1
        );
    }
}
