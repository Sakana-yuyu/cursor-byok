//! How often a turn may try again, and how it narrows each try (the retry and
//! recovery fields of Go's `ActiveStream`).
//!
//! A provider can refuse a request for being too large, cut a reply short, or
//! drop a stream. Each has a few tries per turn; this keeps the count and the
//! numbers the next try is made with.

use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;

/// How often a request the budget rejected before sending may be narrowed.
pub const CONTEXT_BUDGET_RETRY_LIMIT: u32 = 2;
/// Room kept for the output when the budget is narrowed.
pub const OUTPUT_SAFETY_TOKENS: i64 = 1024;
/// How often a context overflow may be answered by compacting.
pub const CONTEXT_OVERFLOW_COMPACTION_LIMIT: u32 = 2;
/// How often a request the budget still rejects may be compacted by force.
pub const PREFLIGHT_COMPACTION_LIMIT: u32 = 1;
/// How often a rejected `max_tokens` may be narrowed.
pub const MAX_TOKENS_RECOVERY_LIMIT: u32 = 2;
/// How often a stream that broke after output may be continued.
pub const STREAM_RETRY_LIMIT: u32 = 3;
/// How often a reply cut at the output limit may be continued.
pub const OUTPUT_CONTINUATION_LIMIT: u32 = 3;
/// The least `max_tokens` a pass that follows a truncated reply is given.
pub const OUTPUT_RECOVERY_MIN_BUDGET: i64 = 32768;
/// What is kept free for the output when compacting on its own.
pub const COMPACTION_AUTO_RESERVE_TOKENS: i64 = 10_000;
/// A context window is not halved below this.
pub const CONTEXT_WINDOW_HALVE_FLOOR: i64 = 32_000;
/// What a rejected `max_tokens` falls back to when nothing says the limit.
const MAX_TOKENS_FALLBACK: i64 = 2048;

/// A request the budget rejected before it was sent.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Overflow {
    /// The reply had already begun.
    pub output_started: bool,
    /// The stream was interrupted midway.
    pub mid_stream_interrupted: bool,
    pub context_window_tokens: i64,
    pub estimated_input_tokens: i64,
    pub max_output_tokens: i64,
}

/// What came of an overflow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContextRecovery {
    /// Not a case for this: the reply was under way, or there is no window.
    NotApplicable,
    /// No tries left; the rejection stands.
    Exhausted,
    /// Narrow the request and send it again.
    Retry { attempt: u32, ceiling_tokens: i64 },
}

/// The tries a turn has used and what the next one is made with.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Recovery {
    /// The window the request is held to, once a rejection has said it.
    pub context_budget_ceiling_tokens: i64,
    pub context_budget_retries: u32,
    /// Extra room kept for what a narrowed request still carries.
    pub context_budget_retry_reserve_tokens: i64,
    pub context_overflow_compactions: u32,
    pub preflight_compactions: u32,
    /// The `max_tokens` a rejected one is held to; 0 for none.
    pub max_tokens_cap: i64,
    pub max_tokens_attempts: u32,
    /// The least `max_tokens` the next pass is given; 0 for none.
    pub max_output_tokens_floor: i64,
    pub stream_retries: u32,
    pub output_continuations: u32,
    /// The `max_tokens` the last request was sent with.
    pub request_max_tokens: i64,
    /// How large the last request was estimated to be.
    pub estimated_prompt_tokens: i64,
}

impl Recovery {
    /// A new turn is held to no ceiling and keeps no reserve. The counts of
    /// the other recoveries run on for the stream.
    pub fn begin_turn(&mut self) {
        self.context_budget_ceiling_tokens = 0;
        self.context_budget_retries = 0;
        self.context_budget_retry_reserve_tokens = 0;
    }

    /// Whether the request is to be rebuilt through a projection: it was
    /// narrowed before.
    pub fn budget_was_narrowed(&self) -> bool {
        self.context_budget_retries > 0
    }

    /// A request the budget rejected. Narrows the ceiling to the window the
    /// rejection named when that is smaller, and reserves room for what the
    /// request carries beyond the text: at least 1024 tokens, and the output.
    ///
    /// `produced_output` is whether the pass has shown anything to the client.
    pub fn context_overflow(
        &mut self,
        overflow: &Overflow,
        produced_output: bool,
    ) -> ContextRecovery {
        if overflow.output_started
            || overflow.mid_stream_interrupted
            || overflow.context_window_tokens <= 0
            || produced_output
        {
            return ContextRecovery::NotApplicable;
        }
        if self.context_budget_retries >= CONTEXT_BUDGET_RETRY_LIMIT {
            return ContextRecovery::Exhausted;
        }
        self.context_budget_retries += 1;
        if self.context_budget_ceiling_tokens <= 0
            || overflow.context_window_tokens < self.context_budget_ceiling_tokens
        {
            self.context_budget_ceiling_tokens = overflow.context_window_tokens;
        }
        let gap =
            (overflow.estimated_input_tokens + overflow.max_output_tokens + OUTPUT_SAFETY_TOKENS
                - self.context_budget_ceiling_tokens)
                .max(1024);
        self.context_budget_retry_reserve_tokens += gap + overflow.max_output_tokens;
        ContextRecovery::Retry {
            attempt: self.context_budget_retries,
            ceiling_tokens: self.context_budget_ceiling_tokens,
        }
    }

    /// What is kept free for the output when compacting on its own: the usual
    /// amount, but not more than a quarter of the window; at least what a
    /// narrowed request asked for, but not more than seven tenths of the
    /// window; never below 1.
    pub fn compaction_reserve_tokens(&self, window: i64) -> i64 {
        let mut reserve = COMPACTION_AUTO_RESERVE_TOKENS;
        if window > 0 && reserve > window / 4 {
            reserve = window / 4;
        }
        reserve = reserve.max(self.context_budget_retry_reserve_tokens);
        if window > 0 && reserve > window * 7 / 10 {
            reserve = window * 7 / 10;
        }
        reserve.max(1)
    }

    /// A provider that refused `max_tokens`. The limit to hold the next try
    /// to, or `None` when the tries are used up. `named_limit` is the limit the
    /// refusal named, 0 when it named none: then the last cap is halved, and
    /// without one 2048 is tried.
    pub fn max_tokens_exceeded(&mut self, named_limit: i64) -> Option<i64> {
        if self.max_tokens_attempts >= MAX_TOKENS_RECOVERY_LIMIT {
            return None;
        }
        let mut limit = named_limit;
        if limit <= 0 {
            limit = if self.max_tokens_cap > 0 {
                self.max_tokens_cap / 2
            } else {
                MAX_TOKENS_FALLBACK
            };
        }
        let limit = limit.max(1);
        self.max_tokens_attempts += 1;
        self.max_tokens_cap = limit;
        Some(limit)
    }

    /// A reply was cut at the output limit with nothing to read. The next
    /// pass is given at least this; asked once, it is used up.
    pub fn arm_output_floor(&mut self) -> i64 {
        self.max_output_tokens_floor = next_output_floor(self.request_max_tokens);
        self.max_output_tokens_floor
    }

    /// The floor for the pass that is about to be sent, which uses it up.
    pub fn take_output_floor(&mut self) -> i64 {
        std::mem::take(&mut self.max_output_tokens_floor)
    }

    /// The `max_tokens` of a request after a rejected one's cap is applied;
    /// whether it was what held it.
    pub fn capped(&self, max_tokens: i64) -> (i64, bool) {
        if self.max_tokens_cap > 0 && self.max_tokens_cap < max_tokens {
            (self.max_tokens_cap, true)
        } else {
            (max_tokens, false)
        }
    }

    /// Whether an overflow may still be answered by compacting. A try is only
    /// counted once the compaction is under way, see
    /// [`Recovery::overflow_compaction_started`].
    pub fn may_compact_overflow(&self) -> bool {
        self.context_overflow_compactions < CONTEXT_OVERFLOW_COMPACTION_LIMIT
    }

    /// An overflow compaction began. Which try it is.
    pub fn overflow_compaction_started(&mut self) -> u32 {
        self.context_overflow_compactions += 1;
        self.context_overflow_compactions
    }

    /// Whether the context window is to be halved for this overflow: only the
    /// first of the turn does.
    pub fn first_overflow(&self) -> bool {
        self.context_overflow_compactions == 0
    }

    /// Whether a request the budget still rejects may be compacted by force,
    /// unless a compaction is already under way.
    pub fn may_compact_preflight(&self, compaction_pending: bool) -> bool {
        !compaction_pending && self.preflight_compactions < PREFLIGHT_COMPACTION_LIMIT
    }

    /// A forced compaction began. Which try it is.
    pub fn preflight_compaction_started(&mut self) -> u32 {
        self.preflight_compactions += 1;
        self.preflight_compactions
    }

    /// How many recent turns a compaction keeps, one fewer for each overflow
    /// it follows, but at least one.
    pub fn recent_tail_turns(&self, base: i64) -> i64 {
        (base - i64::from(self.context_overflow_compactions) - 1).max(1)
    }

    /// A stream broke after it had produced output. How long to wait before
    /// continuing it and which try that is, or `None` when the tries are used
    /// up.
    pub fn stream_retry(&mut self) -> Option<(u32, Duration)> {
        if self.stream_retries >= STREAM_RETRY_LIMIT {
            return None;
        }
        self.stream_retries += 1;
        Some((self.stream_retries, stream_retry_delay(self.stream_retries)))
    }

    /// A reply was cut at the output limit but has text. Which try the
    /// continuation is, or `None` when the tries are used up.
    pub fn output_continuation(&mut self) -> Option<u32> {
        if self.output_continuations >= OUTPUT_CONTINUATION_LIMIT {
            return None;
        }
        self.output_continuations += 1;
        Some(self.output_continuations)
    }
}

/// The least `max_tokens` of the pass after a truncated reply: a fixed amount,
/// and not lower than what the last request had.
pub fn next_output_floor(previous_max_tokens: i64) -> i64 {
    previous_max_tokens.max(OUTPUT_RECOVERY_MIN_BUDGET)
}

/// How long to wait before continuing a broken stream the `attempt`th time.
pub fn stream_retry_delay(attempt: u32) -> Duration {
    Duration::from_secs(match attempt {
        1 => 2,
        2 => 5,
        _ => 10,
    })
}

/// A window halved, but not below the floor; `None` when that would not lower
/// it, as at the floor already.
pub fn halved_context_window(current: i64) -> Option<i64> {
    let halved = (current / 2).max(CONTEXT_WINDOW_HALVE_FLOOR);
    (halved < current).then_some(halved)
}

static LIMIT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"exceeds limit[\t\n\x0C\r ]*\(([0-9]+)\)").expect("the pattern is fixed")
});

/// The limit a provider's refusal names, as in `exceeds limit (4096)`; 0 when
/// it names none. Only the first place that looks like one is read.
pub fn parse_max_tokens_limit(message: &str) -> i64 {
    LIMIT
        .captures(message)
        .and_then(|captures| captures[1].parse::<i64>().ok())
        .unwrap_or(0)
}

/// An HTTP failure of the provider.
#[derive(Clone, Copy, Debug)]
pub struct HttpFailure<'a> {
    pub status: i32,
    pub message: &'a str,
}

/// Whether the provider refused the request for its `max_tokens` being above
/// what the channel allows. `http` is the failure when the error carries one;
/// `text` is the error as text, for the channels that wrap it so it does not.
pub fn is_max_tokens_exceeded(http: Option<HttpFailure<'_>>, text: &str) -> bool {
    if let Some(failure) = http {
        if failure.status != 400 {
            return false;
        }
        let message = failure.message.to_lowercase();
        return message.contains("max_tokens")
            && (message.contains("exceeds limit") || message.contains("max_tokens_too_large"));
    }
    let message = text.to_lowercase();
    message.contains("max_tokens")
        && message.contains("exceeds limit")
        && (message.contains("status=400") || message.contains("max_tokens_too_large"))
}
