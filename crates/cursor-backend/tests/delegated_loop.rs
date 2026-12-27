//! The order of things in a delegated worker's main loop, against a worker
//! that does what a test tells it to and keeps a record of what it was asked.

use cursor_backend::delegated_loop::{
    LoopRequest, PassOutcome, Phase, PrepareStage, Prepared, TaskResult, Worker, execute,
};
use cursor_backend::delegated_pass::{Identity, PassView};
use cursor_backend::delegated_tools::Invocation;
use cursor_backend::model::types::Message;

#[derive(Default)]
struct Script {
    prepare_error: Option<(PrepareStage, String)>,
    cancel_from_call: Option<usize>,
    compact_error_on: Option<usize>,
    passes: Vec<(PassOutcome, Option<String>)>,
    // Record.
    events: Vec<String>,
    histories: Vec<Vec<(String, String)>>,
    ratios: Vec<f64>,
    previous_sent: Vec<i64>,
    executed: Vec<String>,
    learned: Vec<i64>,
    input_tokens: i64,
    run_calls: usize,
    tool_meta: Vec<(String, String)>,
}

impl Worker for Script {
    fn cancelled(&self) -> Option<String> {
        None
    }
    fn checkpoint(
        &mut self,
        phase: Phase,
        step: usize,
        recent: &[String],
        changed: &[String],
        progress: &str,
        blocker: &str,
    ) {
        self.events.push(format!(
            "{phase:?}|{step}|{}|{}|{progress}|{blocker}",
            recent.join(","),
            changed.join(",")
        ));
    }
    fn sanitize(&self, text: &str) -> String {
        format!("<{text}>")
    }
    fn tool_signature(&self, name: &str, args: &str) -> String {
        format!("{name}:{args}")
    }
    fn prepare(&mut self) -> Result<Prepared, (PrepareStage, String)> {
        match self.prepare_error.take() {
            Some(error) => Err(error),
            None => Ok(Prepared {
                messages: vec![Message {
                    role: "system".into(),
                    content: "sys".into(),
                    ..Message::default()
                }],
                tools: vec!["{\"name\":\"Read\"}".into()],
            }),
        }
    }
    fn compact(
        &mut self,
        history: &[Message],
        _tools: &[String],
        pass: usize,
        ratio: f64,
        previous: i64,
    ) -> Result<PassView, String> {
        self.histories.push(
            history
                .iter()
                .map(|m| (m.role.clone(), m.content.clone()))
                .collect(),
        );
        self.tool_meta = history
            .iter()
            .filter(|m| m.role == "tool")
            .map(|m| (m.tool_call_id.clone(), m.name.clone()))
            .collect();
        self.ratios.push(ratio);
        self.previous_sent.push(previous);
        if self.compact_error_on == Some(pass) {
            return Err("cannot shrink".into());
        }
        Ok(PassView {
            history_messages: history.to_vec(),
            messages: history.to_vec(),
            input_tokens: self.input_tokens,
            ..PassView::default()
        })
    }
    fn run_pass(
        &mut self,
        _view: &PassView,
        pass: usize,
        retries: usize,
        _ratio: f64,
    ) -> (PassOutcome, Option<String>) {
        self.events.push(format!("run {pass} retries={retries}"));
        let index = self.run_calls.min(self.passes.len() - 1);
        self.run_calls += 1;
        self.passes[index].clone()
    }
    fn learn_context_window(&mut self, sent: i64) {
        self.learned.push(sent);
    }
    fn execute_tool(&mut self, invocation: &Invocation) -> String {
        self.executed.push(invocation.call_id.clone());
        format!("result of {}", invocation.call_id)
    }
}

fn call(id: &str, tool: &str, args: &str) -> Invocation {
    Invocation {
        call_id: id.into(),
        tool_name: tool.into(),
        args_json: args.into(),
        ..Invocation::default()
    }
}

fn text(text: &str) -> (PassOutcome, Option<String>) {
    (
        PassOutcome {
            text: text.into(),
            invocations: vec![],
        },
        None,
    )
}

fn calls(text: &str, invocations: Vec<Invocation>) -> (PassOutcome, Option<String>) {
    (
        PassOutcome {
            text: text.into(),
            invocations,
        },
        None,
    )
}

fn failed(text: &str, error: &str) -> (PassOutcome, Option<String>) {
    (
        PassOutcome {
            text: text.into(),
            invocations: vec![],
        },
        Some(error.into()),
    )
}

fn run(script: &mut Script, prompt: &str, max_steps: usize, max_passes: usize) -> TaskResult {
    let identity = Identity::new("t1", 7);
    execute(
        script,
        &identity,
        &LoopRequest {
            prompt: prompt.into(),
            max_steps,
            max_passes,
        },
    )
}

fn meta(result: &TaskResult, key: &str) -> String {
    result
        .metadata
        .iter()
        .find(|(k, _)| *k == key)
        .map(|(_, v)| v.clone())
        .unwrap_or_default()
}

#[test]
fn a_pass_without_calls_completes_the_task() {
    let mut script = Script {
        passes: vec![text("  done  ")],
        ..Script::default()
    };
    let result = run(&mut script, "  do it  ", 0, 0);
    assert_eq!(result.output, "done");
    assert_eq!(result.error, None);
    assert_eq!(result.tool_call_count, 0);
    assert_eq!(meta(&result, "provider_pass"), "1");
    assert_eq!(meta(&result, "task_id"), "t1");
    assert_eq!(
        script.events,
        vec![
            "Dispatched|1|||delegated worker dispatched|",
            "Running|1|||delegated worker is running|",
            "run 1 retries=0",
            "Completed|1|||delegated worker completed|",
        ]
    );
    // The prompt joins the compiled messages, trimmed.
    assert_eq!(
        script.histories[0],
        vec![
            ("system".into(), "sys".into()),
            ("user".into(), "do it".into())
        ]
    );
}

#[test]
fn an_empty_prompt_adds_nothing() {
    let mut script = Script {
        passes: vec![text("x")],
        ..Script::default()
    };
    run(&mut script, "  \n ", 0, 0);
    assert_eq!(script.histories[0].len(), 1);
}

#[test]
fn preparing_can_fail_at_each_stage() {
    for (stage, progress) in [
        (
            PrepareStage::Conversation,
            "delegated worker could not initialize",
        ),
        (
            PrepareStage::Compile,
            "delegated worker prompt compilation failed",
        ),
        (
            PrepareStage::McpDiscovery,
            "delegated worker MCP discovery failed",
        ),
        (
            PrepareStage::ToolFiltering,
            "delegated worker tool filtering failed",
        ),
    ] {
        let mut script = Script {
            prepare_error: Some((stage, "boom".into())),
            passes: vec![text("x")],
            ..Script::default()
        };
        let result = run(&mut script, "p", 0, 0);
        assert_eq!(result.error.as_deref(), Some("boom"));
        assert_eq!(meta(&result, "provider_pass"), "");
        assert_eq!(meta(&result, "run_id"), "t1-local-7-run");
        assert_eq!(
            script.events,
            vec![
                "Dispatched|1|||delegated worker dispatched|".to_string(),
                format!("Failed|1|||{progress}|<boom>"),
            ]
        );
    }
}

#[test]
fn tool_calls_run_in_order_and_feed_the_next_pass() {
    let mut script = Script {
        passes: vec![
            calls(
                " thinking ",
                vec![
                    call("", "Read", "{\"path\":\"a\"}"),
                    call(" c2 ", " Write ", "{\"path\":\"b.txt\"}"),
                ],
            ),
            text("final"),
        ],
        ..Script::default()
    };
    let result = run(&mut script, "go", 0, 0);
    assert_eq!(result.output, "final");
    assert_eq!(result.tool_call_count, 2);
    assert_eq!(meta(&result, "provider_pass"), "2");
    assert_eq!(script.executed, vec!["delegated-tool-1", "c2"]);
    let second = &script.histories[1];
    assert_eq!(second.len(), 5);
    assert_eq!(second[2], ("assistant".into(), "thinking".into()));
    assert_eq!(
        second[3],
        ("tool".into(), "result of delegated-tool-1".into())
    );
    assert_eq!(second[4], ("tool".into(), "result of c2".into()));
    assert_eq!(
        script.tool_meta,
        vec![
            ("delegated-tool-1".to_string(), "Read".to_string()),
            ("c2".to_string(), "Write".to_string())
        ]
    );
    assert!(
        script
            .events
            .contains(&"Running|1|Read:{\"path\":\"a\"}||delegated tool is running|".to_string())
    );
    assert!(script.events.contains(
        &"Running|1| Write :{\"path\":\"b.txt\"}|b.txt|delegated tool is running|".to_string()
    ));
}

#[test]
fn the_step_limit_stops_before_the_call_that_reaches_it() {
    let mut script = Script {
        passes: vec![calls(
            "partial",
            vec![
                call("a", "Read", "{}"),
                call("b", "Read", "{}"),
                call("c", "Read", "{}"),
            ],
        )],
        ..Script::default()
    };
    let result = run(&mut script, "go", 2, 0);
    assert_eq!(result.output, "partial");
    assert_eq!(result.error, None);
    assert_eq!(result.tool_call_count, 2);
    assert_eq!(script.executed, vec!["a"]);
    assert_eq!(
        script.events.last().unwrap(),
        "Completed|1|||delegated worker reached step limit, returning partial results|step limit: 2"
    );
}

#[test]
fn the_pass_limit_hands_back_the_last_text() {
    let mut script = Script {
        passes: vec![calls(" again ", vec![call("a", "Read", "{}")])],
        ..Script::default()
    };
    let result = run(&mut script, "go", 0, 3);
    assert_eq!(result.output, "again");
    assert_eq!(result.error, None);
    assert_eq!(result.tool_call_count, 3);
    assert_eq!(meta(&result, "provider_pass"), "3");
    assert_eq!(
        script.events.last().unwrap(),
        "Completed|3|||delegated worker reached pass limit, returning partial results|provider pass limit: 3"
    );
}

#[test]
fn the_default_pass_limit_is_fifty() {
    let mut script = Script {
        passes: vec![calls("x", vec![call("a", "Read", "{}")])],
        ..Script::default()
    };
    let result = run(&mut script, "go", 0, 0);
    assert_eq!(result.tool_call_count, 50);
    assert_eq!(meta(&result, "provider_pass"), "50");
}

#[test]
fn a_context_overflow_retries_the_same_pass_with_less_room() {
    let overflow = "provider said: context_length_exceeded";
    let mut script = Script {
        input_tokens: 1000,
        passes: vec![failed("", overflow), failed("", overflow), text("ok")],
        ..Script::default()
    };
    let result = run(&mut script, "go", 0, 0);
    assert_eq!(result.output, "ok");
    assert_eq!(result.error, None);
    assert_eq!(meta(&result, "provider_pass"), "1");
    assert_eq!(script.ratios, vec![1.0, 0.8, 0.8 * 0.8]);
    assert_eq!(script.previous_sent, vec![0, 1000, 1000]);
    // Only the first overflow teaches the window.
    assert_eq!(script.learned, vec![1000]);
    assert!(script.events.contains(&"run 1 retries=1".to_string()));
    assert!(script.events.contains(&"run 1 retries=2".to_string()));
}

#[test]
fn a_third_overflow_fails_the_task() {
    let overflow = "context_too_large";
    let mut script = Script {
        passes: vec![failed("  partial ", overflow)],
        ..Script::default()
    };
    let result = run(&mut script, "go", 0, 0);
    // The first try and two retries, no more.
    assert_eq!(script.run_calls, 3);
    assert_eq!(result.error.as_deref(), Some(overflow));
    assert_eq!(result.output, "partial");
    assert_eq!(
        script.events.last().unwrap(),
        "Failed|1|||delegated provider failed|<context_too_large>"
    );
}

#[test]
fn another_error_fails_at_once() {
    let mut script = Script {
        passes: vec![failed("t", "rate limited")],
        ..Script::default()
    };
    let result = run(&mut script, "go", 0, 0);
    assert_eq!(result.error.as_deref(), Some("rate limited"));
    assert_eq!(script.learned, Vec::<i64>::new());
    assert_eq!(script.ratios.len(), 1);
}

#[test]
fn a_pass_that_goes_through_resets_the_overflow_count() {
    let overflow = "context_too_large";
    let mut script = Script {
        input_tokens: 500,
        passes: vec![
            failed("", overflow),
            calls("", vec![call("a", "Read", "{}")]),
            failed("", overflow),
            failed("", overflow),
            text("end"),
        ],
        ..Script::default()
    };
    let result = run(&mut script, "go", 0, 0);
    assert_eq!(result.output, "end");
    assert_eq!(result.error, None);
    // Pass 2 after the reset starts at the full window again.
    assert_eq!(script.ratios, vec![1.0, 0.8, 1.0, 0.8, 0.8 * 0.8]);
    assert_eq!(script.previous_sent, vec![0, 500, 0, 500, 500]);
    // Each task teaches the window once.
    assert_eq!(script.learned.len(), 2);
}

#[test]
fn a_history_that_cannot_be_made_smaller_fails_the_task() {
    let mut script = Script {
        compact_error_on: Some(1),
        passes: vec![text("x")],
        ..Script::default()
    };
    let result = run(&mut script, "go", 0, 0);
    assert_eq!(result.error.as_deref(), Some("cannot shrink"));
    assert_eq!(script.run_calls, 0);
    assert_eq!(
        script.events.last().unwrap(),
        "Failed|1|||delegated worker context window invalid|<cannot shrink>"
    );
}

struct Cancelling {
    inner: Script,
    after: std::cell::Cell<usize>,
}

impl Worker for Cancelling {
    fn cancelled(&self) -> Option<String> {
        let calls = self.after.get();
        self.after.set(calls + 1);
        (calls >= self.inner.cancel_from_call.unwrap()).then(|| "context canceled".to_string())
    }
    fn checkpoint(&mut self, p: Phase, s: usize, r: &[String], c: &[String], g: &str, b: &str) {
        self.inner.checkpoint(p, s, r, c, g, b)
    }
    fn sanitize(&self, t: &str) -> String {
        self.inner.sanitize(t)
    }
    fn tool_signature(&self, n: &str, a: &str) -> String {
        self.inner.tool_signature(n, a)
    }
    fn prepare(&mut self) -> Result<Prepared, (PrepareStage, String)> {
        self.inner.prepare()
    }
    fn compact(
        &mut self,
        h: &[Message],
        t: &[String],
        p: usize,
        r: f64,
        v: i64,
    ) -> Result<PassView, String> {
        self.inner.compact(h, t, p, r, v)
    }
    fn run_pass(
        &mut self,
        v: &PassView,
        p: usize,
        r: usize,
        x: f64,
    ) -> (PassOutcome, Option<String>) {
        self.inner.run_pass(v, p, r, x)
    }
    fn learn_context_window(&mut self, s: i64) {
        self.inner.learn_context_window(s)
    }
    fn execute_tool(&mut self, i: &Invocation) -> String {
        self.inner.execute_tool(i)
    }
}

#[test]
fn a_task_cancelled_before_it_starts_reports_nothing() {
    let mut worker = Cancelling {
        inner: Script {
            cancel_from_call: Some(0),
            passes: vec![text("x")],
            ..Script::default()
        },
        after: Default::default(),
    };
    let result = execute(&mut worker, &Identity::new("t", 1), &LoopRequest::default());
    assert_eq!(result.error.as_deref(), Some("context canceled"));
    assert!(result.metadata.is_empty());
    assert!(worker.inner.events.is_empty());
}

#[test]
fn a_task_cancelled_between_passes_says_so() {
    let mut worker = Cancelling {
        inner: Script {
            cancel_from_call: Some(2),
            passes: vec![calls("a", vec![call("c", "Read", "{}")])],
            ..Script::default()
        },
        after: Default::default(),
    };
    let result = execute(&mut worker, &Identity::new("t", 1), &LoopRequest::default());
    assert_eq!(result.error.as_deref(), Some("context canceled"));
    assert_eq!(result.tool_call_count, 1);
    assert_eq!(meta(&result, "provider_pass"), "2");
    assert_eq!(
        worker.inner.events.last().unwrap(),
        "Canceled|2|||delegated worker canceled|"
    );
}
