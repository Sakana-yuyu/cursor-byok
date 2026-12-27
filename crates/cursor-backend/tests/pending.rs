//! The pending execs and questions against what Go did to a stream, with the
//! age of what was completed made up by hand.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use cursor_backend::pending::{
    Bridges, COMPLETED_RETENTION, Recent, Staleness, is_interaction_tool,
    resumes_after_interaction, tool_for_interaction,
};
use serde_json::{Value, json};
use tokio::sync::watch;

fn sorted<'a>(keys: impl Iterator<Item = &'a String>) -> Vec<String> {
    let mut keys: Vec<String> = keys.cloned().collect();
    keys.sort();
    keys
}

#[test]
fn what_is_pending_and_what_was_just_completed_match_go() {
    let golden = include_str!("golden/bridges.jsonl");
    let now = Instant::now() + Duration::from_secs(3600);
    let (mut steps, mut kinds, mut names) = (0, 0, 0);
    for line in golden.lines() {
        let scenario: Value = serde_json::from_str(line).unwrap();
        if scenario.get("ops").is_none() {
            if scenario.get("kind").is_some() {
                let kind = scenario["kind"].as_str().unwrap();
                assert_eq!(
                    tool_for_interaction(kind),
                    scenario["tool"].as_str().unwrap()
                );
                assert_eq!(
                    resumes_after_interaction(kind),
                    scenario["resume"].as_bool().unwrap()
                );
                kinds += 1;
            } else {
                let name = scenario["name"].as_str().unwrap();
                assert_eq!(
                    is_interaction_tool(name),
                    scenario["interaction"].as_bool().unwrap()
                );
                names += 1;
            }
            continue;
        }
        let mut bridges: Bridges<String, ()> = Bridges::default();
        let mut receivers: BTreeMap<String, watch::Receiver<bool>> = BTreeMap::new();
        for (op, want) in scenario["ops"]
            .as_array()
            .unwrap()
            .iter()
            .zip(scenario["states"].as_array().unwrap())
        {
            let id = op["id"].as_str().unwrap_or("").to_owned();
            let message = u32::try_from(op["msg"].as_u64().unwrap_or(0)).unwrap();
            let pass = i32::try_from(op["pass"].as_i64().unwrap_or(0)).unwrap();
            let current = i32::try_from(op["current"].as_i64().unwrap_or(0)).unwrap();
            let aged = || now - Duration::from_millis(op["age"].as_u64().unwrap_or(0));
            let result: Value = match op["op"].as_str().unwrap() {
                "seed_exec" => {
                    bridges.execs.insert(id.clone(), id);
                    Value::Null
                }
                "seed_interaction" => {
                    bridges.interactions.insert(id, ());
                    Value::Null
                }
                "seed_signal" => {
                    if let Some(receiver) = bridges.watch_completion(&id) {
                        receivers.entry(id).or_insert(receiver);
                    }
                    Value::Null
                }
                "seed_recent_exec" => {
                    bridges.recent_execs.insert_at(message, aged());
                    Value::Null
                }
                "seed_recent_interaction" => {
                    bridges.recent_interactions.insert_at(id, aged());
                    Value::Null
                }
                "mark_exec" => {
                    bridges.exec_completed(&id, message, now);
                    Value::Null
                }
                "mark_interaction" => {
                    bridges.interaction_completed(&id, now);
                    Value::Null
                }
                "recent_exec" => json!(bridges.recently_completed_exec(message, now)),
                "recent_interaction" => json!(bridges.recently_completed_interaction(&id, now)),
                "cleanup" => {
                    let mut ids = bridges.take_execs();
                    ids.sort();
                    json!(ids)
                }
                "stale_exec" => {
                    json!(bridges.exec_staleness(&id, pass, current) == Staleness::Gone)
                }
                "stale_interaction" => {
                    json!(bridges.drop_stale_interaction(&id, pass, current, now))
                }
                other => panic!("{other}"),
            };
            assert_eq!(result, op["out"], "{op} {line}");
            let mut open = Vec::new();
            let mut closed = Vec::new();
            for (key, receiver) in &receivers {
                if bridges.is_watched(key) {
                    open.push(key.clone());
                } else if *receiver.borrow() {
                    closed.push(key.clone());
                }
            }
            let mut recent_execs: Vec<String> = bridges
                .recent_execs
                .keys()
                .map(ToString::to_string)
                .collect();
            recent_execs.sort();
            let mut recent_interactions: Vec<String> =
                bridges.recent_interactions.keys().cloned().collect();
            recent_interactions.sort();
            let got = json!({
                "execs": sorted(bridges.execs.keys()),
                "interactions": sorted(bridges.interactions.keys()),
                "recentExecs": recent_execs,
                "recentInteractions": recent_interactions,
                "open": open, "closed": closed,
                "count": bridges.count(), "bridgeCount": bridges.count(),
            });
            assert_eq!(&got, want, "{op} {line}");
            steps += 1;
        }
    }
    assert_eq!((steps, kinds, names), (120 * 16, 10, 11));
}

#[test]
fn a_late_result_of_a_pending_exec_is_accepted_and_one_that_is_gone_is_not() {
    let mut bridges: Bridges<(), ()> = Bridges::default();
    bridges.execs.insert("e1".into(), ());
    assert_eq!(bridges.exec_staleness("e1", 1, 3), Staleness::Late);
    assert_eq!(bridges.exec_staleness("e1", 3, 3), Staleness::Current);
    assert_eq!(bridges.exec_staleness("e1", 0, 3), Staleness::Current);
    assert_eq!(bridges.exec_staleness("e1", 1, 0), Staleness::Current);
    assert_eq!(bridges.exec_staleness("e2", 1, 1), Staleness::Gone);
    assert_eq!(bridges.exec_staleness(" ", 1, 1), Staleness::Current);
}

#[test]
fn a_question_for_an_earlier_pass_is_dropped_and_remembered() {
    let now = Instant::now();
    let mut bridges: Bridges<(), ()> = Bridges::default();
    bridges.interactions.insert("i1".into(), ());
    assert!(!bridges.drop_stale_interaction("i1", 2, 2, now));
    assert!(!bridges.drop_stale_interaction("i1", 0, 2, now));
    assert!(!bridges.drop_stale_interaction("i1", 2, 0, now));
    assert_eq!(bridges.count(), 1);
    assert!(bridges.drop_stale_interaction("i1", 1, 2, now));
    assert_eq!(bridges.count(), 0);
    assert!(bridges.recently_completed_interaction("i1", now));
}

#[test]
fn what_was_completed_is_known_for_fifteen_seconds() {
    let start = Instant::now() + Duration::from_secs(60);
    let mut recent: Recent<u32> = Recent::default();
    recent.mark(Some(7), start);
    let edge = start + COMPLETED_RETENTION;
    assert!(recent.contains(&7, edge), "at the edge it still is");
    assert!(!recent.contains(&7, edge + Duration::from_millis(1)));
    assert_eq!(recent.keys().count(), 0, "and then forgotten");
    // Marking forgets what is old, whatever is marked.
    recent.insert_at(1, start);
    recent.mark(None, edge + Duration::from_secs(1));
    assert_eq!(recent.keys().count(), 0);
}

#[test]
fn a_waiter_is_told_once_when_the_exec_is_completed() {
    let now = Instant::now();
    let mut bridges: Bridges<(), ()> = Bridges::default();
    let receiver = bridges.watch_completion("e1").unwrap();
    assert!(
        bridges.watch_completion("e1").is_none(),
        "already waited for"
    );
    assert!(!*receiver.borrow());
    bridges.exec_completed("e1", 0, now);
    assert!(*receiver.borrow());
    assert!(!bridges.is_watched("e1"));
    // A message of 0 is not remembered, and the new turn forgets the rest.
    assert_eq!(bridges.recent_execs.keys().count(), 0);
    bridges.exec_completed("e2", 5, now);
    assert!(bridges.recently_completed_exec(5, now));
    assert!(!bridges.recently_completed_exec(0, now));
    bridges.begin_turn();
    assert!(!bridges.recently_completed_exec(5, now));
}

#[test]
fn a_new_turn_has_nothing_pending() {
    let now = Instant::now();
    let mut bridges: Bridges<(), ()> = Bridges::default();
    bridges.execs.insert("e".into(), ());
    bridges.interactions.insert("i".into(), ());
    bridges.interaction_completed("done", now);
    assert_eq!(bridges.count(), 2);
    bridges.begin_turn();
    assert_eq!(bridges.count(), 0);
    assert!(!bridges.recently_completed_interaction("done", now));
    assert!(!resumes_after_interaction(" create_plan "));
    assert!(resumes_after_interaction("ask_question"));
}
