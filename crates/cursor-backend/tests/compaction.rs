//! When the context is too large, written out from Go's `compaction.go`
//! (the checks sit in methods that need a whole service).

use cursor_backend::compaction::{
    DEFAULT_CONTEXT_WINDOW, OVERFLOW_TERMINAL_CODE, budget_tokens, forced_recent_tail_turns,
    overflow, overflow_message, pressure_tokens, reserve_tokens, window_size,
};

#[test]
fn the_window_is_the_models_or_sixty_four_thousand() {
    assert_eq!(window_size(200_000), 200_000);
    assert_eq!(window_size(0), 64_000);
    assert_eq!(DEFAULT_CONTEXT_WINDOW, 64_000);
}

#[test]
fn pressure_is_the_largest_of_what_was_estimated_and_counted() {
    assert_eq!(pressure_tokens(100, 50, false, 900), 100);
    assert_eq!(pressure_tokens(100, 150, false, 900), 150);
    assert_eq!(pressure_tokens(100, 50, true, 900), 900);
    assert_eq!(pressure_tokens(1000, 50, true, 900), 1000);
    assert_eq!(pressure_tokens(-5, 0, true, -1), 0);
}

#[test]
fn the_reserve_comes_from_the_first_that_names_one() {
    assert_eq!(reserve_tokens(300, 400), 300);
    assert_eq!(reserve_tokens(0, 400), 400);
    assert_eq!(reserve_tokens(-1, 0), 10_000);
}

#[test]
fn the_budget_is_four_fifths_of_the_window_less_the_reserve() {
    assert_eq!(budget_tokens(100_000, 10_000), 70_000);
    assert_eq!(budget_tokens(64_001, 0), 51_200, "cut, not rounded");
}

#[test]
fn only_a_known_window_and_a_context_over_budget_overflows() {
    assert_eq!(overflow(100_000, 70_001, 10_000), Some(70_000));
    assert_eq!(overflow(100_000, 70_000, 10_000), None);
    assert_eq!(
        overflow(100, 0, 1_000),
        None,
        "nothing counted, though the budget is negative"
    );
    assert_eq!(overflow(0, 1_000_000, 10), None);
    assert_eq!(overflow(-1, 1_000_000, 10), None);
}

#[test]
fn a_forced_compaction_keeps_fewer_turns_each_time_but_one() {
    assert_eq!(forced_recent_tail_turns(0), 4);
    assert_eq!(forced_recent_tail_turns(1), 3);
    assert_eq!(forced_recent_tail_turns(3), 1);
    assert_eq!(forced_recent_tail_turns(9), 1);
}

#[test]
fn the_error_names_what_was_estimated_and_allowed() {
    assert_eq!(
        overflow_message(90_000, 70_000),
        "compiled prompt exceeds context budget before provider request (estimated=90000 budget=70000)"
    );
    assert_eq!(OVERFLOW_TERMINAL_CODE, "context_overflow_after_compaction");
}
