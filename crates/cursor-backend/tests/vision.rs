//! The image-reading side of a turn, against what Go did.

use cursor_backend::vision::{
    DEFAULT_TITLE, Runs, decode_see_image_args, normalize_mode, run_key, truncate_error,
    truncate_user_context,
};
use serde_json::Value;

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or("")
}

#[test]
fn vision_matches_go() {
    let mut rows = 0;
    for line in include_str!("golden/vision.jsonl").lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        rows += 1;
        match text(&row["op"]) {
            "mode" => assert_eq!(normalize_mode(text(&row["in"])), text(&row["out"]), "{row}"),
            "truncate" => assert_eq!(
                truncate_user_context(text(&row["in"])),
                text(&row["out"]),
                "{row}"
            ),
            "key" => assert_eq!(run_key(text(&row["in"])), text(&row["out"]), "{row}"),
            "trunc_err" => assert_eq!(truncate_error(text(&row["in"])), text(&row["out"]), "{row}"),
            "title_nil" => assert_eq!(DEFAULT_TITLE, text(&row["out"])),
            "args" => match decode_see_image_args(text(&row["in"])) {
                Ok(args) => {
                    assert_eq!(args.image_path, text(&row["path"]), "{row}");
                    assert_eq!(args.mode, text(&row["mode"]), "{row}");
                    assert_eq!(args.question, text(&row["question"]), "{row}");
                }
                Err(message) => {
                    let want = text(&row["err"]);
                    // a syntax error is worded by each parser
                    if want.contains("invalid character") {
                        assert!(
                            message.starts_with("decode see_image args failed: "),
                            "{row}"
                        );
                    } else {
                        assert_eq!(message, want, "{row}");
                    }
                }
            },
            "run" => {
                let mut runs = Runs::default();
                let request = " r9 ";
                for (step, snap) in row["script"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .zip(row["snaps"].as_array().unwrap())
                {
                    let arg = text(&step["arg"]);
                    match text(&step["op"]) {
                        "begin" => runs.begin(
                            request,
                            "vid",
                            "vname",
                            "auto",
                            step["num"].as_i64().unwrap_or(0),
                            arg,
                        ),
                        "done" => runs.image_done(request, (!arg.is_empty()).then_some(arg)),
                        "finish" => runs.finish(request, arg),
                        other => panic!("{other}"),
                    }
                    match runs.get(request) {
                        None => assert!(snap.as_object().unwrap().is_empty(), "{row}"),
                        Some(run) => {
                            assert_eq!(run.id, text(&snap["id"]), "{row}");
                            assert_eq!(run.parent_request_id, text(&snap["parent"]), "{row}");
                            assert_eq!(run.intent, text(&snap["intent"]), "{row}");
                            assert_eq!(run.description, text(&snap["desc"]), "{row}");
                            assert_eq!(run.model_id, text(&snap["model_id"]), "{row}");
                            assert_eq!(run.model_name, text(&snap["model_name"]), "{row}");
                            assert_eq!(run.mode, text(&snap["mode"]), "{row}");
                            assert_eq!(run.status, text(&snap["status"]), "{row}");
                            assert_eq!(run.total, snap["total"].as_i64().unwrap(), "{row}");
                            assert_eq!(run.completed, snap["completed"].as_i64().unwrap(), "{row}");
                            assert_eq!(run.failed, snap["failed"].as_i64().unwrap(), "{row}");
                            assert_eq!(run.progress_summary, text(&snap["summary"]), "{row}");
                            assert_eq!(run.error, text(&snap["error"]), "{row}");
                            assert_eq!(run.title(), text(&snap["title"]), "{row}");
                            assert_eq!(run.finished, snap["finished"].as_bool().unwrap(), "{row}");
                        }
                    }
                }
            }
            other => panic!("unknown op {other}"),
        }
    }
    assert_eq!(rows, 58);
}

#[test]
fn only_web_addresses_are_fetched() {
    use cursor_backend::vision::is_remote_image;
    assert!(is_remote_image("http://a/b.png"));
    assert!(is_remote_image("https://a/b.png"));
    for local in [
        "a.png",
        "C:\\x\\a.png",
        "/tmp/a.png",
        "ftp://a",
        "http:/a",
        "https:/a",
        "HTTP://a",
        " http://a",
    ] {
        assert!(!is_remote_image(local), "{local}");
    }
}
