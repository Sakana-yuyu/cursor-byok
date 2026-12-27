//! Replays recorded image URL checks and compares them with Go.

use std::net::IpAddr;

use cursor_backend::vision_url_guard::*;
use serde_json::{Value, json};

fn lookup(mode: i64) -> impl Fn(&str) -> Result<Vec<Option<IpAddr>>, String> {
    move |_| {
        let ip = |s: &str| Some(s.parse::<IpAddr>().unwrap());
        match mode {
            0 => Ok(vec![ip("8.8.8.8")]),
            1 => Ok(vec![ip("8.8.8.8"), ip("10.0.0.1")]),
            2 => Ok(vec![]),
            3 => Err("boom".into()),
            4 => Ok(vec![None]),
            5 => Ok(vec![ip("::ffff:10.0.0.1")]),
            _ => Ok(vec![ip("2606:4700::1111")]),
        }
    }
}

#[test]
fn matches_go() {
    let text = include_str!("golden/vision_url_guard.jsonl");
    let (mut ips, mut urls) = (0, 0);
    for line in text.lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        if row["kind"] == "ip" {
            ips += 1;
            let parsed = row["in"].as_str().unwrap().parse::<IpAddr>();
            assert_eq!(parsed.is_ok(), row["parsed"], "{line}");
            if let Ok(ip) = parsed {
                assert_eq!(json!(is_public_image_ip(ip)), row["public"], "{line}");
            }
        } else {
            urls += 1;
            let f = lookup(row["mode"].as_i64().unwrap());
            let got = validate_raw_url(
                row["raw"].as_str().unwrap(),
                &f,
                row["lit"].as_bool().unwrap(),
            );
            let got = match got {
                Ok(()) => Value::Null,
                Err(e) => json!(e),
            };
            assert_eq!(got, row["err"], "{line}");
        }
    }
    assert!(ips > 30 && urls > 2000);
}

#[test]
fn nil_target_is_refused() {
    let f = lookup(0);
    assert_eq!(
        validate_target(None, &f, false),
        Err("fetch image url failed: nil target".into())
    );
}
