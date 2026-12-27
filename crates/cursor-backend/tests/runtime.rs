//! What a new turn clears, written out from Go's `handleRunIntent`.

use std::time::{Duration, Instant};

use cursor_backend::control::ProviderAction;
use cursor_backend::recovery::Overflow;
use cursor_backend::runtime::Runtime;
use cursor_backend::turn::PendingCompletion;

#[test]
fn a_new_turn_clears_what_the_last_one_left() {
    let mut runtime = Runtime::<&str, &str>::default();
    runtime.pass.text_delta("hello");
    runtime.pass.tool_invoked();
    runtime.bridges.execs.insert("e".into(), "exec");
    runtime.bridges.interactions.insert("i".into(), "ask");
    runtime.control.request(ProviderAction::Resume);
    runtime
        .control
        .remember_completion(PendingCompletion::default());
    // A narrowed budget: it takes a rejected request to set one.
    let _ = runtime.recovery.context_overflow(
        &Overflow {
            context_window_tokens: 100_000,
            estimated_input_tokens: 120_000,
            max_output_tokens: 4096,
            ..Overflow::default()
        },
        false,
    );
    assert!(runtime.recovery.budget_was_narrowed());

    let now = Instant::now();
    runtime.begin_turn(now);

    assert!(!runtime.pass.has_output());
    assert_eq!(runtime.pass.turn_started, Some(now));
    assert_eq!(runtime.bridges.count(), 0);
    assert!(!runtime.recovery.budget_was_narrowed());
    assert_eq!(runtime.control.action, ProviderAction::None);
    assert!(runtime.control.completion.is_none());
}

#[test]
fn the_pass_count_and_the_watchdog_run_on_across_turns() {
    let mut runtime = Runtime::<u8, u8>::default();
    let start = Instant::now();
    runtime.begin_turn(start);
    runtime.pass.begin_pass(start).unwrap();
    runtime
        .pass
        .begin_pass(start + Duration::from_secs(1))
        .unwrap();
    runtime.watchdog.orphan_deferrals = 3;
    runtime.begin_turn(start + Duration::from_secs(2));
    assert_eq!(runtime.pass.pass_count, 2, "Go keeps the pass count");
    assert_eq!(runtime.watchdog.orphan_deferrals, 3);
}
