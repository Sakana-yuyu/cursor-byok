//! The small decisions made as a tool call is sent to the client, written out
//! from Go's `service_tool.go` (they sit in methods that need a whole service).

use std::collections::HashSet;

use cursor_backend::history::Timestamp;
use cursor_backend::tool::{
    Dispatch, exec_dispatch_entry, should_buffer_exec_dispatch, should_suppress_started,
};

#[test]
fn only_quick_reads_are_buffered() {
    for name in ["Read", "Grep", " Glob "] {
        assert!(should_buffer_exec_dispatch(name), "{name}");
    }
    for name in ["", "read", "Shell", "Edit", "ReadLints"] {
        assert!(!should_buffer_exec_dispatch(name), "{name}");
    }
}

#[test]
fn a_start_is_left_out_for_a_plan_or_image_already_shown() {
    let shown: HashSet<String> = ["c1".to_owned()].into();
    assert!(should_suppress_started("CreatePlan", "c1", &shown));
    assert!(should_suppress_started(" GenerateImage ", " c1 ", &shown));
    assert!(!should_suppress_started("Shell", "c1", &shown));
    assert!(!should_suppress_started("CreatePlan", "c2", &shown));
    assert!(!should_suppress_started("CreatePlan", "  ", &shown));
    let blank: HashSet<String> = [String::new()].into();
    assert!(!should_suppress_started("CreatePlan", "", &blank));
    assert!(!should_suppress_started(
        "CreatePlan",
        "c1",
        &HashSet::new()
    ));
}

#[test]
fn the_dispatch_entry_lists_what_was_sent_with_sorted_keys() {
    let entry = exec_dispatch_entry(
        4,
        " r1 ",
        &Dispatch {
            tool_call_id: "t1",
            message_id: 9,
            exec_id: "e1",
            exec_kind: "shell",
            provider_pass: 2,
            tool_name: " Shell ",
            model_call_id: "m1",
            buffered: true,
            started_emitted: false,
            dispatch_order: " request_first ",
            opened_at: Timestamp::default(),
        },
    );
    assert_eq!((entry.turn_seq, entry.request_id.as_str()), (4, "r1"));
    assert_eq!(
        (entry.role.as_str(), entry.kind.as_str()),
        ("system", "metadata")
    );
    assert_eq!(
        entry.payload.unwrap().get(),
        r#"{"type":"exec_dispatch","value":{"buffered":true,"dispatch_order":"request_first","exec_id":"e1","exec_kind":"shell","message_id":9,"model_call_id":"m1","opened_at":"0001-01-01T00:00:00Z","provider_pass":2,"started_emitted":false,"tool_call_id":"t1","tool_name":"Shell"}}"#
    );
}

mod routing {
    use cursor_backend::tool::{
        DOOM_LOOP_HARD_LIMIT, DOOM_LOOP_THRESHOLD, DoomLoop, DoomLoopCounter, Route,
        doom_loop_error, doom_loop_notice, is_exec_tool, is_polling_await_tool, route,
    };

    #[test]
    fn the_exec_tools_are_these() {
        for name in [
            "Read",
            "Write",
            "PatchEdit",
            "Delete",
            "Shell",
            "WriteShellStdin",
            "ForceBackgroundShell",
            "Grep",
            "Glob",
            "Ls",
            "ReadLints",
            "CallMcpTool",
            "FetchMcpResource",
            "Task",
            "Fetch",
            "GitDiff",
            "GetMcpTools",
            "SearchConversations",
            "RecordScreen",
            "ComputerUse",
            "ForceBackgroundSubagent",
            "SubagentAwait",
            " Read ",
        ] {
            assert!(is_exec_tool(name), "{name}");
        }
        for name in ["", "read", "AwaitShell", "TodoWrite", "AskQuestion", "Edit"] {
            assert!(!is_exec_tool(name), "{name}");
        }
    }

    #[test]
    fn a_tool_goes_where_it_is_run() {
        assert_eq!(route("Shell"), Route::Exec);
        assert_eq!(
            route("SubagentAwait"),
            Route::Exec,
            "an exec before a poller"
        );
        assert_eq!(route("AskQuestion"), Route::Interaction);
        assert_eq!(route("TodoWrite"), Route::LocalState);
        assert_eq!(route("AwaitShell"), Route::ImmediateNative);
        assert_eq!(route("GenerateImage"), Route::ImmediateNative);
        assert_eq!(route("Bogus"), Route::Unsupported);
        assert_eq!(route(""), Route::Unsupported);
    }

    #[test]
    fn only_the_two_waiting_tools_poll() {
        assert!(is_polling_await_tool(" AwaitShell ") && is_polling_await_tool("SubagentAwait"));
        assert!(!is_polling_await_tool("Shell"));
    }

    #[test]
    fn the_fifth_identical_call_ends_the_turn_and_the_third_warns() {
        assert_eq!((DOOM_LOOP_THRESHOLD, DOOM_LOOP_HARD_LIMIT), (3, 5));
        let mut counter = DoomLoopCounter::default();
        let seen: Vec<DoomLoop> = (0..7).map(|_| counter.observe("Read", "r#1")).collect();
        assert_eq!(
            seen,
            [
                DoomLoop::None,
                DoomLoop::None,
                DoomLoop::Warn { count: 3 },
                DoomLoop::None,
                DoomLoop::Stop { count: 5 },
                DoomLoop::Stop { count: 6 },
                DoomLoop::Stop { count: 7 },
            ]
        );
    }

    #[test]
    fn a_different_call_starts_the_count_over() {
        let mut counter = DoomLoopCounter::default();
        counter.observe("Read", "a");
        counter.observe("Read", "a");
        counter.observe("Read", "b");
        assert_eq!(counter.observe("Read", "a"), DoomLoop::None);
        assert_eq!(counter.observe("Read", "a"), DoomLoop::None);
        assert_eq!(counter.observe("Read", "a"), DoomLoop::Warn { count: 3 });
    }

    #[test]
    fn polling_is_not_counted_and_does_not_break_a_run() {
        let mut counter = DoomLoopCounter::default();
        counter.observe("Read", "a");
        counter.observe("Read", "a");
        for _ in 0..10 {
            assert_eq!(counter.observe("AwaitShell", "w"), DoomLoop::None);
        }
        assert_eq!(counter.observe("Read", "a"), DoomLoop::Warn { count: 3 });
    }

    #[test]
    fn the_notice_and_error_name_the_tool_and_count() {
        assert_eq!(
            doom_loop_notice(" Read ", 3),
            "[检测到 Read 以相同参数连续调用 3 次，请先阅读上次工具结果并改变策略]"
        );
        assert_eq!(
            doom_loop_error("Read", 5),
            "检测到 Read 以相同参数连续调用 5 次，已中断本轮：请先阅读之前的工具结果并改变策略"
        );
    }
}
