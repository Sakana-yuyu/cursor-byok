//! A stream's timers: the set/clear/stop rules against what Go did, and the
//! firing, which Go leaves to its actor.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cursor_backend::broker::{Broker, Opening, TimerEvent, TimerSpec};
use cursor_backend::turn::TimerKind;
use serde_json::{Value, json};

const KEYS: [&str; 6] = [
    "turn_stale",
    "provider_retry",
    "shell_foreground:e1",
    "shell_foreground:e2",
    "",
    "  ",
];

fn spec(key: &str, delay: Duration) -> TimerSpec<'_> {
    TimerSpec {
        key,
        delay,
        kind: TimerKind::TurnStale,
        exec_id: "e",
        message_id: 0,
        reason: "r",
    }
}

fn broker() -> Broker {
    let broker = Broker::new();
    broker.open(Opening::new("r1")).unwrap();
    broker
}

fn event(key: &str, token: u64) -> TimerEvent {
    TimerEvent {
        key: key.to_owned(),
        kind: TimerKind::TurnStale,
        token,
        exec_id: String::new(),
        message_id: 0,
        reason: String::new(),
    }
}

#[tokio::test]
async fn setting_clearing_and_stopping_timers_matches_go() {
    let golden = include_str!("golden/timers.jsonl");
    let mut steps = 0;
    for line in golden.lines() {
        let scenario: Value = serde_json::from_str(line).unwrap();
        let broker = broker();
        for (op, want) in scenario["ops"]
            .as_array()
            .unwrap()
            .iter()
            .zip(scenario["states"].as_array().unwrap())
        {
            let key = op["key"].as_str().unwrap();
            match op["op"].as_str().unwrap() {
                "schedule" => {
                    broker.schedule_timer("r1", spec(key, Duration::from_secs(3600)), |_| {});
                }
                "clear" => broker.clear_timer("r1", key),
                "stop_all" => broker.stop_timers("r1"),
                other => panic!("{other}"),
            }
            let (mut live, tokens) = broker
                .with("r1", |stream| {
                    (
                        stream.timers.keys().cloned().collect::<Vec<_>>(),
                        stream.timer_tokens.clone(),
                    )
                })
                .unwrap();
            live.sort();
            assert_eq!(json!(live), want["live"], "{line}");
            let tokens: BTreeMap<_, _> = tokens.into_iter().collect();
            assert_eq!(json!(tokens), want["tokens"], "{line}");
            for key in KEYS {
                let matches: Vec<bool> = (0..6)
                    .map(|token| broker.timer_matches("r1", &event(key, token)))
                    .collect();
                assert_eq!(json!(matches), want["matches"][key], "{key} {line}");
            }
            steps += 1;
        }
        broker.stop_timers("r1");
    }
    assert_eq!(steps, 80 * 30);
}

/// Lets what was just set start before time moves, and what ran out finish.
async fn advance(by: Duration) {
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    tokio::time::advance(by).await;
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
}

fn fired() -> (Arc<Mutex<Vec<TimerEvent>>>, impl Fn(TimerEvent) + Clone) {
    let log = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&log);
    (log, move |event| sink.lock().unwrap().push(event))
}

#[tokio::test(start_paused = true)]
async fn a_timer_runs_out_once_and_says_what_it_was_for() {
    let broker = broker();
    let (log, on_fire) = fired();
    broker.schedule_timer(
        "r1",
        TimerSpec {
            key: "shell_foreground:e1",
            delay: Duration::from_millis(100),
            kind: TimerKind::ShellForeground,
            exec_id: " e1 ",
            message_id: 7,
            reason: " too slow ",
        },
        on_fire,
    );
    advance(Duration::from_millis(99)).await;
    assert!(log.lock().unwrap().is_empty());
    advance(Duration::from_millis(1)).await;
    advance(Duration::from_secs(10)).await;
    let log = log.lock().unwrap();
    assert_eq!(
        *log,
        [TimerEvent {
            key: "shell_foreground:e1".into(),
            kind: TimerKind::ShellForeground,
            token: 1,
            exec_id: "e1".into(),
            message_id: 7,
            reason: "too slow".into(),
        }]
    );
    assert!(broker.timer_matches("r1", &log[0]));
}

#[tokio::test(start_paused = true)]
async fn a_timer_that_was_replaced_cleared_or_stopped_does_not_run_out() {
    let broker = broker();
    let (log, on_fire) = fired();
    let after = Duration::from_millis(100);
    // Replaced: only the second runs out, and it is the second setting.
    broker.schedule_timer("r1", spec("a", after), on_fire.clone());
    broker.schedule_timer("r1", spec("a", after * 2), on_fire.clone());
    broker.schedule_timer("r1", spec("b", after), on_fire.clone());
    broker.clear_timer("r1", "b");
    broker.schedule_timer("r1", spec("c", after), on_fire.clone());
    broker.schedule_timer("r1", spec("d", after * 3), on_fire);
    advance(after).await;
    advance(after).await;
    {
        let log = log.lock().unwrap();
        assert_eq!(
            log.iter()
                .map(|e| (e.key.as_str(), e.token))
                .collect::<Vec<_>>(),
            [("c", 1), ("a", 2)]
        );
    }
    broker.stop_timers("r1");
    advance(after * 5).await;
    assert_eq!(log.lock().unwrap().len(), 2, "stopped timers stay quiet");
}

#[tokio::test(start_paused = true)]
async fn a_timer_that_ran_out_is_outdated_by_the_next_setting() {
    let broker = broker();
    let (log, on_fire) = fired();
    broker.schedule_timer("r1", spec("a", Duration::from_millis(10)), on_fire.clone());
    advance(Duration::from_millis(10)).await;
    let first = log.lock().unwrap()[0].clone();
    assert!(broker.timer_matches("r1", &first));
    broker.schedule_timer("r1", spec("a", Duration::from_millis(10)), on_fire);
    assert!(!broker.timer_matches("r1", &first));
}

#[tokio::test]
async fn a_stream_that_is_not_there_has_no_timers() {
    let broker = Broker::new();
    broker.schedule_timer("nope", spec("a", Duration::from_millis(1)), |_| {
        panic!("nothing to run out")
    });
    broker.clear_timer("nope", "a");
    broker.stop_timers("nope");
    assert!(!broker.timer_matches("nope", &event("a", 1)));
    // A timer without a name is not set.
    let broker = self::broker();
    broker.schedule_timer("r1", spec(" ", Duration::from_millis(1)), |_| {
        panic!("no name")
    });
    assert_eq!(broker.with("r1", |stream| stream.timers.len()), Some(0));
}

/// Outside a runtime a timer is a thread that cannot be called off, so a
/// replaced one has to notice for itself.
#[test]
fn a_replaced_timer_without_a_runtime_stays_quiet() {
    let broker = broker();
    let (log, on_fire) = fired();
    broker.schedule_timer("r1", spec("a", Duration::from_millis(30)), on_fire.clone());
    broker.schedule_timer("r1", spec("a", Duration::from_millis(200)), on_fire);
    std::thread::sleep(Duration::from_millis(100));
    assert!(log.lock().unwrap().is_empty());
    std::thread::sleep(Duration::from_millis(250));
    let log = log.lock().unwrap();
    assert_eq!(log.len(), 1);
    assert_eq!(log[0].token, 2);
}

#[test]
fn clearing_a_timer_without_a_name_touches_nothing() {
    let broker = broker();
    let before = broker.with("r1", |stream| stream.updated_at).unwrap();
    std::thread::sleep(Duration::from_millis(5));
    broker.clear_timer("r1", " ");
    assert_eq!(broker.with("r1", |stream| stream.updated_at), Some(before));
    broker.clear_timer("r1", "a");
    assert_ne!(broker.with("r1", |stream| stream.updated_at), Some(before));
}
