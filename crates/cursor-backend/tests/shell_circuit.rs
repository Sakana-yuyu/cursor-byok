//! The Shell circuit breaker, against what Go decided.

use cursor_backend::history::HistoryEntry;
use cursor_backend::shell_circuit::{
    Circuit, FINGERPRINT_CLASSES, Terminal, assess, classify, content_hash, fingerprint,
    invocation_hashes, local_block, sanitize_reason, success,
};
use serde_json::{Value, json, value::RawValue};

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or("")
}

fn entry(turn_seq: i64, kind: &str, payload: &str) -> HistoryEntry {
    HistoryEntry {
        turn_seq,
        kind: kind.into(),
        payload: RawValue::from_string(payload.into()).ok(),
        ..HistoryEntry::default()
    }
}

fn fingerprint_entry(fp: &str, class: &str) -> HistoryEntry {
    entry(
        1,
        "metadata",
        &json!({"type": "shell_rejection_fingerprint", "value": {"fingerprint": fp, "rejection_class": class}}).to_string(),
    )
}

#[test]
fn circuit_matches_go() {
    let mut rows = 0;
    for line in include_str!("golden/shell_circuit.jsonl").lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        rows += 1;
        match text(&row["op"]) {
            "classify" => assert_eq!(classify(text(&row["reason"])), text(&row["class"]), "{row}"),
            "sanitize" => assert_eq!(
                sanitize_reason(text(&row["reason"])),
                text(&row["out"]),
                "{row}"
            ),
            "hashes" => {
                let (command, args, cwd) = invocation_hashes(text(&row["args"]));
                assert_eq!(command, text(&row["command"]), "{row}");
                assert_eq!(args, text(&row["args_hash"]), "{row}");
                assert_eq!(cwd, text(&row["cwd"]), "{row}");
            }
            "fingerprint" => assert_eq!(
                fingerprint(
                    text(&row["command"]),
                    text(&row["cwd"]),
                    text(&row["class"])
                ),
                text(&row["out"]),
                "{row}"
            ),
            "content_hash" => {
                assert_eq!(content_hash(text(&row["text"])), text(&row["out"]), "{row}")
            }
            "replay" => {
                let entries: Vec<HistoryEntry> = row["entries"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|e| {
                        entry(
                            e["turn_seq"].as_i64().unwrap(),
                            text(&e["kind"]),
                            &e["payload"].to_string(),
                        )
                    })
                    .collect();
                let state = Circuit::replay(&entries, row["turn_seq"].as_i64().unwrap());
                assert_eq!(state.open, row["open"].as_bool().unwrap(), "{row}");
                assert_eq!(state.rejection_class, text(&row["class"]), "{row}");
                assert_eq!(state.reason, text(&row["reason"]), "{row}");
                assert_eq!(
                    state.parse_rejections,
                    row["parse"].as_i64().unwrap(),
                    "{row}"
                );
                assert_eq!(state.local_blocks, row["blocks"].as_i64().unwrap(), "{row}");
                let hits: Value = serde_json::to_value(&state.fingerprint_hits).unwrap();
                assert_eq!(hits, row["hits"], "{row}");
            }
            "constants" => {
                assert_eq!(fingerprint("c1", "w1", "policy"), text(&row["fp"]));
                assert_eq!(fingerprint("c1", "w1", "permission"), text(&row["fp_perm"]));
            }
            other => panic!("unknown op {other}"),
        }
    }
    assert_eq!(rows, 83);
}

#[test]
fn the_second_rejection_opens_the_circuit() {
    let fp = fingerprint("c", "w", "policy");
    let empty = Circuit::default();
    let first = assess(&empty, "c", "w", "policy");
    assert_eq!((first.count, first.opens), (1, false));
    assert_eq!(first.fingerprint, fp);

    let once = Circuit::replay(&[fingerprint_entry(&fp, "policy")], 1);
    let second = assess(&once, "c", "w", "policy");
    assert_eq!((second.count, second.opens), (2, true));

    // another command is counted on its own
    assert!(!assess(&once, "other", "w", "policy").opens);
    // so is another reason
    assert_eq!(assess(&once, "c", "w", "permission").count, 1);
}

#[test]
fn a_parse_error_never_opens_the_circuit_but_is_counted() {
    let fp = fingerprint("c", "w", "command_parse");
    let twice = Circuit::replay(
        &[
            fingerprint_entry(&fp, "command_parse"),
            fingerprint_entry(&fp, "command_parse"),
        ],
        1,
    );
    let third = assess(&twice, "c", "w", "command_parse");
    assert_eq!(third.count, 3);
    assert!(!third.opens);
    assert_eq!(third.parse_rejections, 3);
    // a rejection of another class does not add to the parse count
    assert_eq!(assess(&twice, "c", "w", "policy").parse_rejections, 2);
}

#[test]
fn an_open_circuit_does_not_open_again() {
    let fp = fingerprint("c", "w", "policy");
    let open = Circuit::replay(
        &[
            fingerprint_entry(&fp, "policy"),
            entry(
                1,
                "metadata",
                r#"{"type":"shell_circuit_open","value":{"rejection_class":"policy"}}"#,
            ),
        ],
        1,
    );
    assert!(!assess(&open, "c", "w", "policy").opens);
    assert!(!open.may_open("policy"));
    assert!(!Circuit::default().may_open(""));
    assert!(!Circuit::default().may_open("  "));
    assert!(Circuit::default().may_open("capability"));
}

#[test]
fn a_success_wipes_what_came_before() {
    let hit = |class: &str| fingerprint_entry(&fingerprint("c", "w", class), class);
    let state = Circuit::replay(&[hit("policy"), hit("permission"), hit("capability")], 1);
    assert_eq!(state.hits_for("c", "w"), 3);
    assert_eq!(state.hits_for("c", "x"), 0);
    let plan = success(&state, "c", "w");
    assert_eq!((plan.reset_hits, plan.reset_parse), (Some(3), None));
    assert_eq!(success(&state, "c", "x").reset_hits, None);
    for class in FINGERPRINT_CLASSES {
        assert_eq!(
            state.hits_for("c", "w") > 0,
            state
                .fingerprint_hits
                .contains_key(&fingerprint("c", "w", class))
        );
    }

    let parse = Circuit::replay(&[fingerprint_entry("", "command_parse")], 1);
    let plan = success(&parse, "c", "w");
    assert_eq!((plan.reset_hits, plan.reset_parse), (None, Some(1)));

    let open = Circuit {
        open: true,
        parse_rejections: 4,
        fingerprint_hits: [(fingerprint("c", "w", "policy"), 2)].into(),
        ..Circuit::default()
    };
    let plan = success(&open, "c", "w");
    assert_eq!((plan.reset_hits, plan.reset_parse), (None, None));
}

#[test]
fn an_open_circuit_turns_shell_away_and_stops_the_loop() {
    let open = Circuit {
        open: true,
        rejection_class: "permission".into(),
        ..Circuit::default()
    };
    let block = local_block(&open);
    assert_eq!(block.block_count, 1);
    assert!(block.stop_provider);
    assert_eq!(
        block.message,
        "Shell is unavailable for the rest of this turn after a permission rejection; use a non-Shell tool or finish with the blocker"
    );
    let later = Circuit {
        local_blocks: 3,
        ..open
    };
    assert_eq!(local_block(&later).block_count, 4);
}

#[test]
fn a_call_is_read_as_succeeded_or_turned_down() {
    use Terminal::*;
    assert!(LegacySuccess.succeeded());
    assert!(StreamExit(Some(0)).succeeded());
    for other in [
        LegacyFailure,
        LegacyTimeout,
        LegacySpawnError,
        LegacyUnknown,
        LegacyRejected(Some("x")),
        StreamExit(Some(1)),
        StreamExit(None),
        StreamBackgrounded,
        StreamUnknown,
        Missing,
    ] {
        assert!(!other.succeeded(), "{other:?}");
    }

    assert_eq!(
        LegacyRejected(Some("Skipped it")).rejection(),
        Some(("Skipped it".into(), "capability"))
    );
    assert_eq!(
        StreamRejected(Some("syntax")).rejection(),
        Some(("syntax".into(), "command_parse"))
    );
    assert_eq!(
        LegacyPermissionDenied(Some("nope")).rejection(),
        Some(("nope".into(), "permission"))
    );
    assert_eq!(
        StreamPermissionDenied(Some("")).rejection(),
        Some((String::new(), "permission"))
    );
    for none in [
        LegacyRejected(None),
        LegacyPermissionDenied(None),
        StreamRejected(None),
        StreamPermissionDenied(None),
        LegacySuccess,
        StreamExit(Some(0)),
        Missing,
    ] {
        assert_eq!(none.rejection(), None, "{none:?}");
    }

    let names = [
        (LegacyRejected(None), "legacy_rejected"),
        (LegacyPermissionDenied(None), "legacy_permission_denied"),
        (LegacySuccess, "legacy_success"),
        (LegacyFailure, "legacy_failure"),
        (LegacyTimeout, "legacy_timeout"),
        (LegacySpawnError, "legacy_spawn_error"),
        (LegacyUnknown, "legacy_unknown"),
        (StreamExit(None), "stream_exit"),
        (StreamRejected(None), "stream_rejected"),
        (StreamPermissionDenied(None), "stream_permission_denied"),
        (StreamBackgrounded, "stream_backgrounded"),
        (StreamUnknown, "stream_unknown"),
        (Missing, "synthetic_protocol_error"),
    ];
    for (terminal, name) in names {
        assert_eq!(terminal.variant(), name);
    }
}

#[test]
fn only_what_looks_like_a_key_is_blanked() {
    assert_eq!(sanitize_reason("skip sky sketch"), "skip sky sketch");
    assert_eq!(sanitize_reason("use sk-abc now"), "use [redacted] now");
}

#[test]
fn an_entry_whose_value_is_not_an_object_is_ignored() {
    let at = |payload: &str| Circuit::replay(&[entry(1, "metadata", payload)], 1);
    assert_eq!(
        at(r#"{"type":"shell_circuit_local_block","value":5}"#).local_blocks,
        0
    );
    assert_eq!(
        at(r#"{"type":"shell_circuit_local_block","value":[1]}"#).local_blocks,
        0
    );
    assert_eq!(
        at(r#"{"type":"shell_circuit_local_block","value":null}"#).local_blocks,
        1
    );
    assert_eq!(at(r#"{"type":7,"value":{}}"#), Circuit::default());
    assert!(!at(r#"{"type":"shell_circuit_open","value":"x"}"#).open);
}
